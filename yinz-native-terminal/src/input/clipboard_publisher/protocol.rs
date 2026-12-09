//! Private control frames between a window and its clipboard publisher:
//! `[kind u8][target u8][id u32][len u32][payload]`, big-endian, payload at most
//! [`OFFER_LIMIT`]. The inherited socket pair carries them, and so does an activated lease
//! stream (#333). Lease frames carry JSON payloads of at most
//! [`super::lease::LEASE_FRAME_LIMIT`].
use crate::input::clipboard::ClipboardTarget;
use std::{
    io::{self, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    time::{Duration, Instant},
};
use yinz_client::update::resume::MAX_RESUME_BYTES;
use yinz_runtime::errors::prelude::*;

/// Protocol version carried by [`Kind::Ready`].
pub(crate) const PROTOCOL: u32 = 1;
/// The largest offer, matching the capture and resume record limit.
pub(crate) const OFFER_LIMIT: usize = MAX_RESUME_BYTES;
/// A frame that does not complete within this long after its first byte is canceled.
pub(crate) const FRAME_DEADLINE: Duration = Duration::from_secs(2);
pub(crate) const HEADER: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    // Requests from the controller.
    Hello = 1,
    Write = 2,
    Settle = 3,
    // 4 and 5 were the raw Handoff and Adopt frames, replaced by the lease; never reused.
    Release = 6,
    Shutdown = 7,
    /// Lease requests on the source controller's channel (#333).
    Prepare = 8,
    Cancel = 9,
    ReleaseForExec = 10,
    /// The first frame on a lease endpoint connection.
    Claim = 11,
    /// The only frame a provisional claimant may send.
    Activate = 12,
    /// On the activated controller's channel: end the lease.
    CloseRecovery = 13,
    /// The first frame on a lease endpoint connection.
    Status = 14,
    // Replies from the publisher.
    Ready = 0x81,
    Written = 0x82,
    Lost = 0x83,
    Settled = 0x84,
    Idle = 0x85,
    /// The publisher could not serve the context named by Hello; the payload is the reason.
    Refused = 0x86,
    Prepared = 0x87,
    Cancelled = 0x88,
    Released = 0x89,
    Claimed = 0x8a,
    /// A lease step was refused; the payload is the JSON [`super::lease::Refusal`].
    LeaseRefused = 0x8b,
    Closed = 0x8c,
    LeaseStatus = 0x8d,
}

impl Kind {
    fn decode(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::Hello,
            2 => Self::Write,
            3 => Self::Settle,
            6 => Self::Release,
            7 => Self::Shutdown,
            8 => Self::Prepare,
            9 => Self::Cancel,
            10 => Self::ReleaseForExec,
            11 => Self::Claim,
            12 => Self::Activate,
            13 => Self::CloseRecovery,
            14 => Self::Status,
            0x81 => Self::Ready,
            0x82 => Self::Written,
            0x83 => Self::Lost,
            0x84 => Self::Settled,
            0x85 => Self::Idle,
            0x86 => Self::Refused,
            0x87 => Self::Prepared,
            0x88 => Self::Cancelled,
            0x89 => Self::Released,
            0x8a => Self::Claimed,
            0x8b => Self::LeaseRefused,
            0x8c => Self::Closed,
            0x8d => Self::LeaseStatus,
            _ => return None,
        })
    }
}

/// How a write ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Outcome {
    Owned = 0,
    /// The desktop has no such selection (PRIMARY without compositor support).
    Unsupported = 1,
    Failed = 2,
}

impl Outcome {
    pub(crate) fn decode(byte: u8) -> Self {
        match byte {
            0 => Self::Owned,
            1 => Self::Unsupported,
            _ => Self::Failed,
        }
    }
}

pub(crate) fn target_byte(target: ClipboardTarget) -> u8 {
    match target {
        ClipboardTarget::Regular => 0,
        ClipboardTarget::Primary => 1,
    }
}

pub(crate) fn decode_target(byte: u8) -> Option<ClipboardTarget> {
    match byte {
        0 => Some(ClipboardTarget::Regular),
        1 => Some(ClipboardTarget::Primary),
        _ => None,
    }
}

/// A set of targets as a bit mask.
pub(crate) fn mask(targets: impl IntoIterator<Item = ClipboardTarget>) -> u8 {
    targets
        .into_iter()
        .fold(0, |mask, target| mask | 1 << target_byte(target))
}

pub(crate) fn targets(mask: u8) -> Vec<ClipboardTarget> {
    [ClipboardTarget::Regular, ClipboardTarget::Primary]
        .into_iter()
        .filter(|target| mask & 1 << target_byte(*target) != 0)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub kind: Kind,
    pub target: u8,
    pub id: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub(crate) fn new(kind: Kind, target: u8, id: u32, payload: Vec<u8>) -> Self {
        Self {
            kind,
            target,
            id,
            payload,
        }
    }

    pub(crate) fn encode_header(&self) -> [u8; HEADER] {
        encode_header(self.kind, self.target, self.id, self.payload.len())
    }
}

pub(crate) fn encode_header(kind: Kind, target: u8, id: u32, len: usize) -> [u8; HEADER] {
    let mut header = [0; HEADER];
    header[0] = kind as u8;
    header[1] = target;
    header[2..6].copy_from_slice(&id.to_be_bytes());
    header[6..10].copy_from_slice(&(len as u32).to_be_bytes());
    header
}

/// Incremental frame decoding with the frame deadline. A frame cut by its deadline is
/// canceled: its bytes are discarded and the reader stops, because the stream can no
/// longer be resynchronized.
pub(crate) struct FrameReader {
    buffer: Vec<u8>,
    started: Option<Instant>,
    /// The largest payload this reader accepts.
    limit: usize,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::with_limit(OFFER_LIMIT)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Frame(Frame),
    /// No complete frame yet.
    Partial,
    /// The peer closed the channel; a partial frame, if any, is canceled.
    Closed,
}

impl FrameReader {
    /// A reader that refuses payloads above `limit` and never buffers more than one such frame.
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            buffer: Vec::new(),
            started: None,
            limit: limit.min(OFFER_LIMIT),
        }
    }

    /// Change the payload limit, for a lease stream that becomes a controller channel.
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit.min(OFFER_LIMIT);
    }

    /// When the frame in progress is canceled, if one is in progress.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.started.map(|started| started + FRAME_DEADLINE)
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| now >= deadline)
    }

    fn take(&mut self) -> Result<Option<Frame>> {
        if self.buffer.len() < HEADER {
            return Ok(None);
        }
        let kind = Kind::decode(self.buffer[0]).context("unknown clipboard control frame")?;
        let target = self.buffer[1];
        let id = u32::from_be_bytes(self.buffer[2..6].try_into().context("frame id")?);
        let len =
            u32::from_be_bytes(self.buffer[6..10].try_into().context("frame length")?) as usize;
        anyhow::ensure!(
            len <= self.limit,
            "clipboard control frame exceeds its limit"
        );
        if self.buffer.len() < HEADER + len {
            return Ok(None);
        }
        let payload = self.buffer[HEADER..HEADER + len].to_vec();
        self.buffer.drain(..HEADER + len);
        self.started = (!self.buffer.is_empty()).then(Instant::now);
        Ok(Some(Frame::new(kind, target, id, payload)))
    }

    /// Read what is available and return the next complete frame. `stream` must be
    /// nonblocking: reading continues until it would block.
    pub(crate) fn poll(&mut self, stream: &mut impl io::Read, now: Instant) -> Result<Next> {
        if let Some(frame) = self.take()? {
            return Ok(Next::Frame(frame));
        }
        let mut chunk = [0u8; 64 * 1024];
        loop {
            // Never buffer beyond the largest frame.
            let room = (HEADER + self.limit).saturating_sub(self.buffer.len());
            if room == 0 {
                return Ok(Next::Partial);
            }
            let limit = room.min(chunk.len());
            match stream.read(&mut chunk[..limit]) {
                Ok(0) => {
                    self.buffer.clear();
                    self.started = None;
                    return Ok(Next::Closed);
                },
                Ok(count) => {
                    if self.buffer.is_empty() {
                        self.started = Some(now);
                    }
                    self.buffer.extend_from_slice(&chunk[..count]);
                    if let Some(frame) = self.take()? {
                        return Ok(Next::Frame(frame));
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return Ok(Next::Partial)
                },
                Err(error) => return Err(error).context("read clipboard control"),
            }
        }
    }

    /// Discard a canceled frame.
    pub(crate) fn cancel(&mut self) {
        self.buffer.clear();
        self.started = None;
    }
}

pub(crate) fn wait(fd: &impl AsFd, events: nix::poll::PollFlags, until: Instant) -> Result<bool> {
    use nix::poll::{poll, PollFd, PollTimeout};
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(false);
    }
    let timeout =
        PollTimeout::try_from(remaining.max(Duration::from_millis(1))).unwrap_or(PollTimeout::MAX);
    let mut fds = [PollFd::new(fd.as_fd(), events)];
    match poll(&mut fds, timeout) {
        Ok(count) => Ok(count > 0),
        Err(nix::errno::Errno::EINTR) => Ok(false),
        Err(error) => Err(error).context("wait on clipboard control"),
    }
}

/// Write a whole frame before `until`, whether the socket blocks or not.
pub(crate) fn write_frame(stream: &mut UnixStream, frame: &Frame, until: Instant) -> Result<()> {
    write_parts(stream, &[&frame.encode_header(), &frame.payload], until)
}

pub(crate) fn write_parts(stream: &mut UnixStream, parts: &[&[u8]], until: Instant) -> Result<()> {
    for part in parts {
        let mut data = *part;
        while !data.is_empty() {
            match stream.write(data) {
                Ok(0) => bail!("clipboard control closed during a write"),
                Ok(written) => data = &data[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= until {
                        bail!("clipboard control write deadline elapsed");
                    }
                    wait(stream, nix::poll::PollFlags::POLLOUT, until)?;
                },
                Err(error) => return Err(error).context("write clipboard control"),
            }
        }
    }
    Ok(())
}

/// Read one whole frame before `until` from a blocking or nonblocking socket.
pub(crate) fn read_frame(
    stream: &mut UnixStream,
    reader: &mut FrameReader,
    until: Instant,
) -> Result<Frame> {
    loop {
        match reader.poll(stream, Instant::now())? {
            Next::Frame(frame) => return Ok(frame),
            Next::Closed => bail!("clipboard control closed"),
            Next::Partial => {
                if Instant::now() >= until {
                    bail!("clipboard control reply deadline elapsed");
                }
                wait(stream, nix::poll::PollFlags::POLLIN, until)?;
            },
        }
    }
}

/// Encode Hello's context.
pub(crate) fn hello(context: &crate::input::clipboard_context::DesktopContext) -> Result<Frame> {
    let payload = serde_json::to_vec(context).context("encode clipboard publisher context")?;
    Ok(Frame::new(Kind::Hello, 0, 0, payload))
}

/// Read a `u32` payload.
pub(crate) fn payload_u32(frame: &Frame) -> Option<u32> {
    Some(u32::from_be_bytes(frame.payload.get(..4)?.try_into().ok()?))
}
