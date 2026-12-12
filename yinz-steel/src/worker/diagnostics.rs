//! Steel's private stderr diagnostic. No stdout frame is possible when
//! allocation of the frame itself failed.
use super::MAX_ERRORS;
use std::{
    fmt::{self, Write},
    io,
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

const START: &str = "\x1eYINZ-STEEL/1 CallbackRequest ";
const ERROR: &str = " EncodeReserve TryReserveError ";
const END: &str = "\x1f\n";
const DETAIL: usize = 256;

#[derive(Clone, Copy)]
pub(super) enum Callback {
    Host,
    Resolver,
    Source,
}

impl Callback {
    fn name(self) -> &'static str {
        match self {
            Self::Host => "HostCall",
            Self::Resolver => "ResolverRequest",
            Self::Source => "SourceRequest",
        }
    }
}

const MAX_RECORD: usize = START.len() + "ResolverRequest".len() + ERROR.len() + DETAIL + END.len();
const _: () = assert!(MAX_RECORD < 512);

pub(super) struct Record {
    bytes: [u8; MAX_RECORD],
    len: usize,
}

impl Record {
    pub(super) fn new(kind: Callback, cause: impl fmt::Display) -> Self {
        let mut record = Self {
            bytes: [0; MAX_RECORD],
            len: 0,
        };
        record.append(START);
        record.append(kind.name());
        record.append(ERROR);
        let start = record.len;
        if write!(record, "{cause}").is_err() || !valid_detail(&record.bytes[start..record.len]) {
            record.len = start;
            record.append("detail unavailable");
        }
        record.append(END);
        record
    }

    fn append(&mut self, text: &str) {
        self.bytes[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
        self.len += text.len();
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Write for Record {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > MAX_RECORD - self.len {
            return Err(fmt::Error);
        }
        self.append(text);
        Ok(())
    }
}

fn valid_detail(bytes: &[u8]) -> bool {
    (1..=DETAIL).contains(&bytes.len()) && bytes.iter().all(|b| (b' '..=b'~').contains(b))
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct Publication {
    pub attempts: usize,
    pub blocked: usize,
    pub poll_ms: i32,
}

// The child owns the write end. Don't lock stderr or wait indefinitely for
// the parent. A single pipe write below PIPE_BUF keeps the record atomic.
pub(super) fn publish(bytes: &[u8], #[cfg(test)] trace: &mut Publication) -> bool {
    let fd = libc::STDERR_FILENO;
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return false;
    }
    let change = flags & libc::O_NONBLOCK == 0;
    if change && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return false;
    }
    let mut sent = false;
    let start = Instant::now();
    let mut budget = 100;
    for attempt in 1..=4 {
        if start.elapsed() >= Duration::from_millis(100) {
            break;
        }
        #[cfg(test)]
        {
            trace.attempts += 1;
        }
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n >= 0 {
            sent = n as usize == bytes.len();
            break;
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => {
                #[cfg(test)]
                {
                    trace.blocked += 1;
                }
            },
            _ => break,
        }
        let left = Duration::from_millis(100).saturating_sub(start.elapsed());
        let wait = budget.min(left.as_millis() as i32);
        if attempt == 4 || wait == 0 {
            break;
        }
        budget -= wait;
        #[cfg(test)]
        {
            trace.poll_ms += wait;
        }
        let mut pipe = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pipe, 1, wait) };
        if ready == 0
            || (ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
        {
            break;
        }
    }
    if change {
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    }
    sent
}

fn parse(bytes: &[u8]) -> Option<(&'static str, &str)> {
    let body = std::str::from_utf8(bytes)
        .ok()?
        .strip_prefix(START)?
        .strip_suffix(END)?;
    for kind in [Callback::Host, Callback::Resolver, Callback::Source] {
        if let Some(detail) = body
            .strip_prefix(kind.name())
            .and_then(|s| s.strip_prefix(ERROR))
            && valid_detail(detail.as_bytes())
        {
            return Some((kind.name(), detail));
        }
    }
    None
}

#[derive(Default)]
pub(super) struct Diagnostics {
    ordinary: Vec<u8>,
    candidate: Vec<u8>,
    prefix: usize,
    terminal: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drain {
    Live,
    Eof,
    Status,
}

pub(super) fn queued(pipe: &impl AsRawFd) -> usize {
    let mut count: libc::c_int = 0;
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut count) } == 0 {
        count.max(0) as usize
    } else {
        0
    }
}

impl Diagnostics {
    pub(super) fn ordinary(&self) -> &[u8] {
        &self.ordinary
    }

    pub(super) fn terminal(&self) -> Option<&str> {
        self.terminal.as_deref()
    }

    fn feed(&mut self, bytes: &[u8]) {
        // Candidates count as ordinary until the complete terminator arrives.
        // RS cannot occur inside a valid record, so it always starts afresh.
        for &byte in bytes {
            if byte == 0x1e {
                self.candidate.clear();
                self.prefix = self.ordinary.len();
            }
            if self.ordinary.len() < MAX_ERRORS {
                self.ordinary.push(byte);
            }
            if byte != 0x1e && self.candidate.is_empty() {
                continue;
            }
            self.candidate.push(byte);
            if byte == b'\n' || self.candidate.len() == MAX_RECORD {
                if let Some((kind, detail)) = parse(&self.candidate) {
                    self.ordinary.truncate(self.prefix);
                    self.terminal.get_or_insert_with(|| format!(
                        "Steel worker CallbackRequest {kind}: serialize Steel worker frame: reserve frame encoding buffer (EncodeReserve): TryReserveError: {detail}"
                    ));
                }
                self.candidate.clear();
            }
        }
    }

    pub(super) fn drain(
        &mut self,
        site: Drain,
        queued: usize,
        mut read: impl FnMut(&mut [u8], &[u8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let mut buffer = [0; 4096];
        let mut remaining = queued.max(MAX_ERRORS);
        let mut attempts = 0;
        let mut interruptions = 0;
        while remaining > 0 && interruptions < 16 {
            if site == Drain::Live && (attempts == 16 || self.terminal.is_some()) {
                break;
            }
            attempts += 1;
            let limit = remaining.min(buffer.len());
            match read(&mut buffer[..limit], &self.ordinary) {
                Ok(0) => break,
                Ok(n) => {
                    self.feed(&buffer[..n]);
                    remaining -= n;
                },
                Err(e) if e.kind() == io::ErrorKind::Interrupted => interruptions += 1,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/worker_diagnostics.rs"]
mod tests;
