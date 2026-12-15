//! Steel's private stderr diagnostic. No stdout frame is possible when
//! allocation of the frame itself failed.
use super::MAX_ERRORS;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::borrow::Cow;
use std::{
    fmt::{self, Write},
    io,
    os::fd::AsRawFd,
    panic::{catch_unwind, AssertUnwindSafe},
    time::{Duration, Instant},
};

const START: &str = "\x1eYINZ-STEEL/1 CallbackRequest ";
const ERROR: &str = " EncodeReserve TryReserveError ";
const END: &str = "\x1f\n";
const DETAIL: usize = 256;

const HOST: &str = "HostCall";
const MAX_RECORD: usize = START.len() + HOST.len() + ERROR.len() + DETAIL + END.len();
const _: () = assert!(MAX_RECORD < 512);

pub(super) struct Record {
    bytes: [u8; MAX_RECORD],
    len: usize,
}

impl Record {
    pub(super) fn new(cause: impl fmt::Display) -> Self {
        let mut record = Self {
            bytes: [0; MAX_RECORD],
            len: 0,
        };
        record.append(START);
        record.append(HOST);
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
    let detail = body.strip_prefix(HOST)?.strip_prefix(ERROR)?;
    valid_detail(detail.as_bytes()).then_some((HOST, detail))
}

type Sink = Box<dyn FnMut(&[u8]) -> io::Result<()> + Send>;

/// Neither a reporter nor its destructor may unwind through worker cleanup.
#[derive(Default)]
pub(super) struct Reporter(Option<Sink>);

fn best_effort(f: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(payload) => {
            // A user panic payload can itself panic in Drop.
            if let Err(secondary) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                std::mem::forget(secondary);
            }
            false
        },
    }
}

impl Reporter {
    pub(super) fn new(sink: Sink) -> Self {
        Self(Some(sink))
    }

    fn close(&mut self) {
        if let Some(sink) = self.0.take() {
            best_effort(|| drop(sink));
        }
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.close();
    }
}

// Late stderr can complete a provisional record or introduce a new terminal.
// Refused calls must still see the diagnostic as it was before retirement.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Admission {
    stable: usize,
    provisional: Vec<u8>,
    had_terminal: bool,
}

#[derive(Default)]
pub(super) struct Diagnostics {
    pub(super) raw: bool,
    truncated: bool,
    finalized: bool,
    ordinary: Vec<u8>,
    candidate: Vec<u8>,
    prefix: usize,
    terminal: Option<String>,
    attempted: usize,
    raw_line_end: usize,
    reporter: Reporter,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    admission: Option<Admission>,
    retiring: bool,
    eof: bool,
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
    pub(super) fn retained(&self) -> String {
        if self.ordinary.is_empty() {
            return "<empty>".into();
        }
        let bytes = self.ordinary.escape_ascii();
        let suffix = if self.truncated { " (truncated)" } else { "" };
        format!("\"{bytes}\"{suffix}")
    }
    pub(super) fn ordinary(&self) -> &[u8] {
        &self.ordinary
    }

    pub(super) fn terminal(&self) -> Option<&str> {
        self.terminal.as_deref()
    }

    pub(super) fn new(reporter: Reporter) -> Self {
        Self {
            reporter,
            ..Self::default()
        }
    }

    fn stable(&self) -> usize {
        if self.candidate.is_empty() {
            self.ordinary.len()
        } else {
            self.prefix
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn admission(&self) -> (Cow<'_, [u8]>, Option<&str>) {
        let Some(saved) = &self.admission else {
            return (Cow::Borrowed(self.ordinary()), self.terminal());
        };
        let mut bytes = Cow::Borrowed(&self.ordinary[..saved.stable]);
        if !saved.provisional.is_empty() {
            bytes.to_mut().extend_from_slice(&saved.provisional);
        }
        (
            bytes,
            if saved.had_terminal {
                self.terminal()
            } else {
                None
            },
        )
    }

    pub(super) fn offer(&mut self) {
        if !self.retiring {
            self.report(self.eof);
        }
    }

    // Ordinary runners can split a line (even a UTF-8 code point) across
    // responses. Leave its suffix in the bounded capture until LF or retirement.
    pub(super) fn offer_lines(&mut self) {
        if self.eof {
            self.offer();
        } else if !self.retiring {
            self.report_through(self.raw_line_end);
        }
    }

    fn report(&mut self, final_input: bool) {
        if final_input {
            self.candidate.clear();
        }
        self.report_through(self.stable());
        if final_input {
            self.reporter.close();
        }
    }

    fn report_through(&mut self, end: usize) {
        if let Some(sink) = &mut self.reporter.0
            && self.attempted < end
        {
            let bytes = &self.ordinary[self.attempted..end];
            self.attempted = end;
            if !best_effort(|| drop(sink(bytes))) {
                self.reporter.close();
            }
        }
    }

    pub(super) fn retire(&mut self, pipe: &mut std::process::ChildStderr, last: bool) {
        if self.finalized || (!self.raw && self.reporter.0.is_none()) || (!last && self.retiring) {
            return;
        }
        let available = if self.eof { 0 } else { queued(pipe) };
        self.retire_with(last, available, |buffer| io::Read::read(pipe, buffer));
    }

    fn retire_with(
        &mut self,
        last: bool,
        available: usize,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) {
        self.retiring = true;
        self.finalized = last;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if !last {
            let stable = self.stable();
            self.admission = Some(Admission {
                stable,
                provisional: self.ordinary[stable..].to_vec(),
                had_terminal: self.terminal.is_some(),
            });
        }
        if !self.eof {
            // The initiating fault has already been selected. Keep any progress.
            let _ = self.drain(Drain::Status, available, |buffer, _| read(buffer));
        }
        self.report(last || self.eof);
    }

    // Only a prefix that can still pass parse may delay publication. Check
    // even bytes beyond retention, where a mismatch releases the capped overlap.
    fn accepts(&self, byte: u8) -> bool {
        let mut at = self.candidate.len();
        for field in [START, HOST, ERROR] {
            if let Some(expected) = field.as_bytes().get(at) {
                return byte == *expected;
            }
            at -= field.len();
        }
        if self.candidate.last() == Some(&0x1f) {
            return byte == b'\n';
        }
        (at < DETAIL && (b' '..=b'~').contains(&byte)) || (at > 0 && byte == 0x1f)
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.raw {
            let count = bytes.len().min(MAX_ERRORS - self.ordinary.len());
            if let Some(last) = bytes[..count].iter().rposition(|&b| b == b'\n') {
                self.raw_line_end = self.ordinary.len() + last + 1;
            }
            self.ordinary.extend_from_slice(&bytes[..count]);
            self.truncated |= count < bytes.len();
            return;
        }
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
            if !self.accepts(byte) {
                self.candidate.clear();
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
                Ok(0) => {
                    self.eof = true;
                    break;
                },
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
