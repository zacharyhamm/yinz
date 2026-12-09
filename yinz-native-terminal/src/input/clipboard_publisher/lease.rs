//! The Linux clipboard publisher lease (#333): one operation-bound transfer of control of the
//! same live publisher across a verified native executable replacement or rollback.
//!
//! The source controller prepares the lease on its private control channel after a strict
//! settlement. The publisher binds a private 0600 endpoint in a fresh 0700 `.yl-*` directory
//! and replies with the [`PublisherLease`] that #361's bound v4 state carries. After
//! `ReleaseForExec` the publisher keeps its offers without a controller until a claimant for
//! #361's current attempt claims and activates it, or the single grace deadline passes.
//!
//! Authority is cooperative and same-user: the peer uid, the nonce from the 0600 record, the
//! current #361 attempt and the [`DesktopIdentity`] of the display server. Nothing here reads
//! or replays desktop text, and nothing here decides launch policy (#257).
use super::protocol::{self, Frame, FrameReader, Kind};
use super::{PublisherHandle, Supervisor};
use crate::input::clipboard::ClipboardTarget;
use crate::input::clipboard_context::DesktopContext;
use nix::{
    errno::Errno,
    fcntl::{open, OFlag},
    sys::stat::{fstat, fstatat, Mode, SFlag},
};
use serde::{Deserialize, Serialize};
use std::{
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use yinz_client::update::resume::AttemptTicket;
use yinz_runtime::errors::prelude::*;
use yinz_types::update_client::NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION;

/// The longest grace a lease may carry.
pub(crate) const MAX_GRACE: Duration = Duration::from_secs(120);
/// The largest lease frame: Claim, Status and their replies.
pub(crate) const LEASE_FRAME_LIMIT: usize = 64 * 1024;
/// Endpoint connections awaiting their first frame; more are closed at once.
pub(crate) const MAX_PENDING: usize = 8;
const NONCE_BYTES: usize = 32;
const ENDPOINT_PREFIX: &str = ".yl-";
const ENDPOINT_SOCKET: &str = "l";

/// A process named by its pid and its start time, so a reused pid never matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Field 22 of `/proc/<pid>/stat`, in clock ticks since boot.
    pub start_time: u64,
}

impl ProcessIdentity {
    pub fn of(pid: u32) -> Result<Self> {
        anyhow::ensure!(pid > 0, "process 0 has no identity");
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .with_context(|| format!("read the start time of process {pid}"))?;
        Ok(Self {
            pid,
            start_time: start_time(&stat).context("parse a process start time")?,
        })
    }

    pub fn current() -> Result<Self> {
        Self::of(std::process::id())
    }

    #[cfg_attr(
        not(any(test, feature = "attachment-test-support")),
        expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
    )]
    /// Whether this process still runs (a zombie still counts).
    pub fn alive(&self) -> bool {
        Self::of(self.pid).is_ok_and(|now| now == *self)
    }
}

/// The start time from a `/proc/<pid>/stat` line. The command name may hold spaces and
/// parentheses, so fields are counted after its last `)`.
pub(crate) fn start_time(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(')')?;
    // Field 3 (state) is the first after the name; field 22 is 19 further.
    rest.split_ascii_whitespace().nth(19)?.parse().ok()
}

/// The device and inode of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

impl FileIdentity {
    fn of(stat: &nix::sys::stat::FileStat) -> Self {
        Self {
            dev: stat.st_dev,
            ino: stat.st_ino,
        }
    }
}

/// The live display server a window or publisher is connected to: the bound context and the
/// server process from `SO_PEERCRED` on the connection itself, computed without protocol
/// round trips.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopIdentity {
    pub context: DesktopContext,
    pub server: ProcessIdentity,
}

/// The lease carried inside #361's bound v4 state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublisherLease {
    pub revision: u32,
    pub operation: uuid::Uuid,
    /// The absolute path of the lease socket.
    pub endpoint: PathBuf,
    pub endpoint_dir: FileIdentity,
    pub endpoint_socket: FileIdentity,
    pub publisher: ProcessIdentity,
    pub desktop: DesktopIdentity,
    /// 32 random bytes as lowercase hex.
    pub nonce: String,
    pub grace_ms: u64,
}

impl PublisherLease {
    /// The lease's shape, for a state of `operation`.
    pub fn validate(&self, operation: uuid::Uuid) -> Result<()> {
        anyhow::ensure!(
            self.revision == NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION,
            "unsupported clipboard publisher lease revision"
        );
        anyhow::ensure!(
            !self.operation.is_nil() && self.operation == operation,
            "the clipboard publisher lease names another operation"
        );
        anyhow::ensure!(
            valid_nonce(&self.nonce),
            "invalid clipboard publisher nonce"
        );
        anyhow::ensure!(
            self.grace_ms > 0 && u128::from(self.grace_ms) <= MAX_GRACE.as_millis(),
            "invalid clipboard publisher lease grace"
        );
        anyhow::ensure!(
            self.endpoint.is_absolute()
                && self.endpoint.file_name() == Some(std::ffi::OsStr::new(ENDPOINT_SOCKET))
                && self.endpoint.parent().is_some_and(|dir| {
                    dir.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(ENDPOINT_PREFIX))
                }),
            "invalid clipboard publisher lease endpoint"
        );
        anyhow::ensure!(
            self.publisher.pid > 0 && self.desktop.server.pid > 0,
            "invalid clipboard publisher lease process"
        );
        Ok(())
    }
}

pub(crate) fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == NONCE_BYTES * 2
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// A fresh random nonce for a lease.
pub(crate) fn new_nonce() -> Result<String> {
    let mut bytes = [0u8; NONCE_BYTES];
    let mut filled = 0;
    while filled < bytes.len() {
        // SAFETY: the pointer and length name the unfilled tail of `bytes`.
        let count = unsafe {
            libc::getrandom(bytes[filled..].as_mut_ptr().cast(), bytes.len() - filled, 0)
        };
        match count {
            count if count > 0 => filled += count as usize,
            _ if Errno::last() == Errno::EINTR => {},
            _ => return Err(Errno::last()).context("generate a clipboard publisher nonce"),
        }
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Compare nonces without an early exit.
pub(crate) fn nonce_matches(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

// ---------------------------------------------------------------------------------------
// Frames

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareRequest {
    pub operation: uuid::Uuid,
    pub nonce: String,
    pub grace_ms: u64,
    /// The source's private runtime tmp directory.
    pub endpoint_root: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseRequest {
    /// The original record path of #361's bound record for the lease operation.
    pub original_record: PathBuf,
    pub source_client: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRequest {
    pub operation: uuid::Uuid,
    pub nonce: String,
    pub ticket: AttemptTicket,
    pub desktop: DesktopIdentity,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusRequest {
    pub operation: uuid::Uuid,
    pub nonce: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimedReply {
    pub pid: u32,
    pub owned: u8,
}

/// Why the publisher, or the source controller, refused a lease step. A refusal never changes
/// the publisher's lease state or its deadline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The claim or activation names an attempt that is not #361's current one.
    Stale,
    /// The claimant's window is connected to another display server.
    DesktopMismatch,
    /// Another claimant or controller holds the lease, or the step is out of order.
    Busy,
    /// The operation or nonce does not match the lease.
    Mismatch,
    /// A copy made during preparation is still held; cancel to deliver it.
    NewerWrite,
    /// No publisher runs, or it owns nothing and serves no transfer.
    NothingToTransfer,
    /// The publisher stopped, or answered for another process, before it settled.
    Unavailable,
    /// The step did not finish before its deadline. The publisher was neither killed nor
    /// asked to retry a copy.
    TimedOut,
    /// The lease cannot be served here, for the reason given.
    Unsupported(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale => f.write_str("the lease attempt is no longer current"),
            Self::DesktopMismatch => f.write_str("the claimant is on another desktop"),
            Self::Busy => f.write_str("the clipboard publisher lease is busy"),
            Self::Mismatch => f.write_str("the request does not match the lease"),
            Self::NewerWrite => f.write_str("a copy made during preparation is still held"),
            Self::NothingToTransfer => {
                f.write_str("the clipboard publisher has nothing to hand off")
            },
            Self::Unavailable => f.write_str("the clipboard publisher is unavailable"),
            Self::TimedOut => f.write_str("the clipboard publisher did not answer in time"),
            Self::Unsupported(reason) => {
                write!(f, "the clipboard publisher lease is unsupported: {reason}")
            },
        }
    }
}

impl std::error::Error for Refusal {}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// The typed refusal anywhere in `error`'s chain.
pub fn refusal(error: &anyhow::Error) -> Option<&Refusal> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<Refusal>())
}

/// Where the publisher's lease stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Prepared,
    Released,
    Provisional(AttemptTicket),
    Active(AttemptTicket),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseStatus {
    pub state: LeaseState,
    /// Until the grace deadline, once released; `None` before.
    pub remaining_ms: Option<u64>,
}

pub(crate) fn json_frame(kind: Kind, value: &impl Serialize) -> Result<Frame> {
    let payload = serde_json::to_vec(value).context("encode a clipboard lease frame")?;
    anyhow::ensure!(
        payload.len() <= LEASE_FRAME_LIMIT,
        "clipboard lease frame exceeds its limit"
    );
    Ok(Frame::new(kind, 0, 0, payload))
}

pub(crate) fn refused_frame(refusal: &Refusal) -> Frame {
    json_frame(Kind::LeaseRefused, refusal)
        .unwrap_or_else(|_| Frame::new(Kind::LeaseRefused, 0, 0, b"\"busy\"".to_vec()))
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(frame: &Frame) -> Result<T> {
    anyhow::ensure!(
        frame.payload.len() <= LEASE_FRAME_LIMIT,
        "clipboard lease frame exceeds its limit"
    );
    serde_json::from_slice(&frame.payload).context("decode a clipboard lease frame")
}

pub(crate) fn decode_refusal(frame: &Frame) -> Refusal {
    decode(frame).unwrap_or(Refusal::Unavailable)
}

// ---------------------------------------------------------------------------------------
// Endpoint

/// The publisher's lease endpoint: a 0600 listener named `l` in a fresh 0700 `.yl-*`
/// directory. Dropping it removes the socket and the directory, each only after verifying its
/// recorded identity.
pub(crate) struct Endpoint {
    pub listener: UnixListener,
    dir: OwnedFd,
    pub path: PathBuf,
    pub dir_id: FileIdentity,
    pub socket_id: FileIdentity,
}

impl Endpoint {
    /// Create the endpoint under `root`, which must be an existing directory owned by this
    /// user and not group- or world-writable, as for #361's record directories.
    pub fn create(root: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let root = root
            .canonicalize()
            .context("resolve the clipboard lease root")?;
        let metadata = root
            .metadata()
            .context("inspect the clipboard lease root")?;
        anyhow::ensure!(
            metadata.is_dir()
                && metadata.uid() == nix::unistd::geteuid().as_raw()
                && metadata.mode() & 0o022 == 0,
            "unsafe clipboard lease root"
        );
        let directory = nix::unistd::mkdtemp(&root.join(format!("{ENDPOINT_PREFIX}XXXXXX")))
            .context("create the clipboard lease directory")?;
        let created = (|| -> Result<Self> {
            let dir = open(
                &directory,
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .context("pin the clipboard lease directory")?;
            let stat = fstat(&dir).context("inspect the clipboard lease directory")?;
            anyhow::ensure!(
                stat.st_mode & 0o7777 == 0o700,
                "the clipboard lease directory is not private"
            );
            let dir_id = FileIdentity::of(&stat);
            // Through the pinned descriptor, so a long valid root still fits sun_path.
            let listener = UnixListener::bind(format!(
                "/proc/self/fd/{}/{ENDPOINT_SOCKET}",
                dir.as_raw_fd()
            ))
            .context("bind the clipboard lease endpoint")?;
            nix::sys::stat::fchmodat(
                &dir,
                ENDPOINT_SOCKET,
                Mode::S_IRUSR | Mode::S_IWUSR,
                nix::sys::stat::FchmodatFlags::FollowSymlink,
            )
            .context("restrict the clipboard lease endpoint")?;
            listener
                .set_nonblocking(true)
                .context("make the clipboard lease endpoint nonblocking")?;
            let socket = fstatat(
                &dir,
                ENDPOINT_SOCKET,
                nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
            )
            .context("inspect the clipboard lease endpoint")?;
            Ok(Self {
                listener,
                dir,
                path: directory.join(ENDPOINT_SOCKET),
                dir_id,
                socket_id: FileIdentity::of(&socket),
            })
        })();
        if created.is_err() {
            let _ = std::fs::remove_file(directory.join(ENDPOINT_SOCKET));
            let _ = std::fs::remove_dir(&directory);
        }
        created
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let socket = fstatat(
            &self.dir,
            ENDPOINT_SOCKET,
            nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
        );
        if socket.is_ok_and(|socket| FileIdentity::of(&socket) == self.socket_id) {
            let _ = nix::unistd::unlinkat(
                &self.dir,
                ENDPOINT_SOCKET,
                nix::unistd::UnlinkatFlags::NoRemoveDir,
            );
        }
        if let Some(directory) = self.path.parent()
            && nix::sys::stat::lstat(directory)
                .is_ok_and(|stat| FileIdentity::of(&stat) == self.dir_id)
        {
            let _ = std::fs::remove_dir(directory);
        }
    }
}

/// The uid and pid of the peer of `stream`.
pub(crate) fn peer_credentials(fd: BorrowedFd<'_>) -> Result<(u32, u32)> {
    let credentials = nix::sys::socket::getsockopt(&fd, nix::sys::socket::sockopt::PeerCredentials)
        .context("read the peer credentials")?;
    Ok((
        credentials.uid(),
        u32::try_from(credentials.pid()).unwrap_or(0),
    ))
}

/// A pidfd for the peer of `stream`, from `SO_PEERPIDFD` (Linux 6.5 or newer).
pub(crate) fn peer_pidfd(fd: BorrowedFd<'_>) -> Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    let mut pidfd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the out pointers name a c_int and its length, as SO_PEERPIDFD writes.
    let result = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            (&raw mut pidfd).cast(),
            &raw mut len,
        )
    };
    if result != 0 || pidfd < 0 {
        return Err(Errno::last()).context("read the peer pidfd (SO_PEERPIDFD)");
    }
    // SAFETY: the kernel returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(pidfd) })
}

// ---------------------------------------------------------------------------------------
// Claimant

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// Connect to the lease endpoint after verifying the directory and socket identities, and
/// check that the peer is the leased publisher process.
fn connect(lease: &PublisherLease) -> Result<(UnixStream, OwnedFd)> {
    let directory = lease
        .endpoint
        .parent()
        .context("the lease endpoint has no directory")?;
    let dir = open(
        directory,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Refusal::Unavailable)
    .context("open the clipboard lease directory")?;
    let stat = fstat(&dir).context("inspect the clipboard lease directory")?;
    anyhow::ensure!(
        FileIdentity::of(&stat) == lease.endpoint_dir
            && stat.st_uid == nix::unistd::geteuid().as_raw()
            && stat.st_mode & 0o7777 == 0o700,
        Refusal::Mismatch
    );
    let socket = fstatat(
        &dir,
        ENDPOINT_SOCKET,
        nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
    )
    .map_err(|_| Refusal::Unavailable)
    .context("inspect the clipboard lease endpoint")?;
    anyhow::ensure!(
        FileIdentity::of(&socket) == lease.endpoint_socket
            && SFlag::from_bits_truncate(socket.st_mode & SFlag::S_IFMT.bits()) == SFlag::S_IFSOCK,
        Refusal::Mismatch
    );
    let stream = UnixStream::connect(format!(
        "/proc/self/fd/{}/{ENDPOINT_SOCKET}",
        dir.as_raw_fd()
    ))
    .map_err(|_| Refusal::Unavailable)
    .context("connect the clipboard lease endpoint")?;
    let (uid, pid) = peer_credentials(stream.as_fd())?;
    anyhow::ensure!(
        uid == nix::unistd::geteuid().as_raw()
            && pid == lease.publisher.pid
            && ProcessIdentity::of(pid).is_ok_and(|identity| identity == lease.publisher),
        Refusal::Mismatch
    );
    let pidfd =
        peer_pidfd(stream.as_fd()).map_err(|error| Refusal::Unsupported(format!("{error:#}")))?;
    stream
        .set_nonblocking(true)
        .context("make the clipboard lease stream nonblocking")?;
    Ok((stream, pidfd))
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// Send `frame` and read one reply within the frame deadline.
fn exchange(stream: &mut UnixStream, reader: &mut FrameReader, frame: &Frame) -> Result<Frame> {
    let until = Instant::now() + protocol::FRAME_DEADLINE;
    protocol::write_frame(stream, frame, until).map_err(|_| Refusal::Unavailable)?;
    protocol::read_frame(stream, reader, until).map_err(|_| anyhow!(Refusal::Unavailable))
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// The lease's state as the publisher reports it. A source that lost the reply to
/// `ReleaseForExec` resolves it here, while the endpoint exists.
pub fn status(lease: &PublisherLease) -> Result<LeaseStatus> {
    let (mut stream, _) = connect(lease)?;
    let mut reader = FrameReader::with_limit(LEASE_FRAME_LIMIT);
    let reply = exchange(
        &mut stream,
        &mut reader,
        &json_frame(
            Kind::Status,
            &StatusRequest {
                operation: lease.operation,
                nonce: lease.nonce.clone(),
            },
        )?,
    )?;
    match reply.kind {
        Kind::LeaseStatus => decode(&reply),
        Kind::LeaseRefused => Err(decode_refusal(&reply).into()),
        other => bail!("unexpected clipboard lease reply {other:?}"),
    }
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// A claimant that holds the lease provisionally. It may only activate or drop, and must drop
/// (and relinquish its #361 input or admission) once fenced or once its attempt is no longer
/// current.
pub struct Provisional {
    stream: UnixStream,
    reader: FrameReader,
    pid: u32,
    owned: u8,
    pidfd: OwnedFd,
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// Claim `lease` for #361's current attempt `ticket` from a window connected to `desktop`.
/// Runs a bounded exchange: call it from a controller worker thread, never the event loop.
pub fn claim(
    lease: &PublisherLease,
    ticket: &AttemptTicket,
    desktop: &DesktopIdentity,
) -> Result<Provisional> {
    anyhow::ensure!(*desktop == lease.desktop, Refusal::DesktopMismatch);
    let (mut stream, pidfd) = connect(lease)?;
    let mut reader = FrameReader::with_limit(LEASE_FRAME_LIMIT);
    let reply = exchange(
        &mut stream,
        &mut reader,
        &json_frame(
            Kind::Claim,
            &ClaimRequest {
                operation: lease.operation,
                nonce: lease.nonce.clone(),
                ticket: ticket.clone(),
                desktop: desktop.clone(),
            },
        )?,
    )?;
    match reply.kind {
        Kind::Claimed => {
            let claimed: ClaimedReply = decode(&reply)?;
            anyhow::ensure!(claimed.pid == lease.publisher.pid, Refusal::Mismatch);
            Ok(Provisional {
                stream,
                reader,
                pid: claimed.pid,
                owned: claimed.owned,
                pidfd,
            })
        },
        Kind::LeaseRefused => Err(decode_refusal(&reply).into()),
        other => bail!("unexpected clipboard lease reply {other:?}"),
    }
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
impl Provisional {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// What the publisher owned when it accepted the claim.
    pub fn owned(&self) -> Vec<ClipboardTarget> {
        protocol::targets(self.owned)
    }

    /// Become the publisher's controller. The publisher re-checks that the claim's attempt is
    /// still current in the same turn, and refuses a stale one as [`Refusal::Stale`].
    pub(crate) fn activate(mut self, context: DesktopContext) -> Result<PublisherHandle> {
        let until = Instant::now() + protocol::FRAME_DEADLINE;
        protocol::write_frame(
            &mut self.stream,
            &Frame::new(Kind::Activate, 0, 0, vec![]),
            until,
        )
        .map_err(|_| Refusal::Unavailable)?;
        // After Activate the stream is the controller channel: offers may follow.
        self.reader.set_limit(protocol::OFFER_LIMIT);
        let reply = protocol::read_frame(&mut self.stream, &mut self.reader, until)
            .map_err(|_| anyhow!(Refusal::Unavailable))?;
        match reply.kind {
            Kind::Ready => {
                anyhow::ensure!(
                    reply.id == self.pid
                        && protocol::payload_u32(&reply) == Some(protocol::PROTOCOL),
                    Refusal::Mismatch
                );
                let owned = reply.payload.get(4).copied().unwrap_or(0);
                PublisherHandle::adopted(
                    context,
                    self.stream,
                    self.reader,
                    self.pid,
                    Supervisor::Pidfd {
                        pid: nix::unistd::Pid::from_raw(self.pid as i32),
                        pidfd: self.pidfd,
                    },
                    owned,
                )
            },
            Kind::LeaseRefused => Err(decode_refusal(&reply).into()),
            other => bail!("unexpected clipboard lease reply {other:?}"),
        }
    }
}

#[cfg_attr(
    not(any(test, feature = "attachment-test-support")),
    expect(dead_code, reason = "claimant seam for the #257 restart coordinator")
)]
/// Seconds-resolution grace for a lease, clamped to [`MAX_GRACE`].
pub(crate) fn grace_ms(grace: Duration) -> u64 {
    u64::try_from(grace.min(MAX_GRACE).as_millis())
        .unwrap_or(u64::MAX)
        .max(1)
}

#[cfg(test)]
#[path = "../unit/clipboard_lease_tests.rs"]
mod tests;
