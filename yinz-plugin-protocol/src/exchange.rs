//! One raw frame at a time over the nonblocking pipes of a private runner.
//!
//! Enable `process-supervisor` on Linux or macOS. The caller must arrange
//! nonterminating SIGPIPE handling, preserve private process group setup and
//! give the supervisor exclusive wait authority. Avoid broad waiters and
//! automatic SIGCHLD reaping.
//! The absolute deadline bounds transport admission. Poll ticks are at most
//! 10 ms, rounded up to whole milliseconds. Native retirement can still wait
//! for the kernel to deliver an accepted direct SIGKILL.
//!
//! [`FrameExchange::spawn`] selects the neutral policy. Completed transfers
//! win over racing controls. During unfinished work an interrupt precedes
//! expiry, then exit. At EOF or EPIPE input closes and
//! observable exit precedes controls. The initiating EPIPE or truncation
//! remains primary. A fatal diagnostic read otherwise ends live work but
//! preserves aligned stdout.
//!
//! Both policies drain up to 16 times 4096 bytes per live batch.
//! Final collection fills the remaining 64 KiB prefix through short reads,
//! stopping on no progress or the sixteenth interruption.
//!
//! [`FrameExchange::spawn_ordered`] selects Ordered ordering for the
//! lifetime of the exchange. Set the deadline before staging and adjust it
//! only for host callbacks. Each write checks stderr, deadline, token and
//! child status, then just the token again. Expiry during status cannot veto
//! that write. Even the final write must pass a fresh stderr drain.
//! A clear token admits the first live read even at expiry. Fatal I/O and
//! actual EOF or EPIPE end live work immediately. EOF drains stderr first.
//! Positive reads keep the bytes, drain stderr and check expiry before
//! validating the header. Invalid headers and complete frames then precede
//! interruption. Even a poll skipped for lack of time after a live status
//! check must drain stderr before selecting expiry. Recovery here only serves
//! raw output. Live transfers observe and retire a waitable child before
//! returning a completed result.
//!
//! Process retirement leaves complete replies and unread stdout available.
//! New receive controls bound unfinished reads only. A quiet Pending stream
//! can resume. After reap or lost ownership the first quiet read permanently
//! ends output, with a sticky truncation error for an incomplete frame.
//!
//! [Attaching](FrameExchange::attach) a fresh Ordered exchange instead gives
//! the typed runtime exclusive pipe access, owned errors and synchronous
//! retirement. It reads before probing exit, retains up to 8192 bytes of
//! read-ahead and delegates diagnostics to Ordered. It has no raw recovery path.

mod attached;
mod ordered;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use attached::Transfer;
pub use attached::{
    AttachedError, AttachedExchange, DiagnosticPipe, OrderedHooks, RetirementHandle,
};

use crate::frame::{FrameCodec, FrameError, FrameSize, HEADER_LEN};
use crate::supervisor::{
    NativeExit, PipeStream, ProcessStatus, ProcessSupervisor, Retirement, RetirementOutcome,
    SetupError, WaitFailure, WaitStage,
};
use nix::poll::{PollFd, PollFlags, PollTimeout};
use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;

#[cfg(test)]
#[path = "unit/exchange_fixture.rs"]
mod fixture;
#[cfg(test)]
use fixture::{Action, Event};

const LIMIT: usize = 65536;
const CHUNK: usize = 4096;
const BATCH: usize = 16;

/// A one-way interrupt shared by clones. Use a fresh token for a new operation.
#[derive(Clone, Debug, Default)]
pub struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_interrupted(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug)]
pub enum ExchangeError {
    Frame(Arc<FrameError>),
    Interrupted,
    Deadline,
    Exited(NativeExit),
    Status(WaitFailure),
    Lost(WaitFailure),
    Diagnostics(Arc<io::Error>),
    Poll(Arc<io::Error>),
    /// A positive poll result with POLLNVAL on this stream.
    InvalidDescriptor(PipeStream),
}

impl fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frame(error) => error.fmt(f),
            Self::Interrupted => f.write_str("runner exchange interrupted"),
            Self::Deadline => f.write_str("runner exchange deadline reached"),
            Self::Exited(exit) => write!(f, "runner exited: {exit:?}"),
            Self::Status(_) => f.write_str("observe runner status"),
            Self::Lost(_) => f.write_str("lost runner wait authority"),
            Self::Diagnostics(_) => f.write_str("read runner diagnostics"),
            Self::Poll(_) => f.write_str("poll runner pipes"),
            Self::InvalidDescriptor(stream) => write!(f, "poll runner {stream:?}: POLLNVAL"),
        }
    }
}

impl Error for ExchangeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Frame(error) => Some(error.as_ref()),
            Self::Status(failure) | Self::Lost(failure) => Some(failure.error.as_ref()),
            Self::Diagnostics(error) | Self::Poll(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<FrameError> for ExchangeError {
    fn from(error: FrameError) -> Self {
        Self::Frame(Arc::new(error))
    }
}

/// The primary result and the independent outcome of any neutral EOF/EPIPE wait.
/// Only explicit cleanup retry can update the retirement report.
#[derive(Debug)]
pub struct Terminal {
    pub primary: ExchangeError,
    pub closure: Option<ExchangeError>,
    pub retirement: Retirement,
}

#[derive(Default)]
struct Cursor {
    header: [u8; HEADER_LEN],
    used: usize,
    length: Option<usize>,
    body: Vec<u8>,
}

impl Cursor {
    fn ready(&self) -> bool {
        self.length == Some(self.body.len())
    }

    fn failure(&self, error: io::Error) -> ExchangeError {
        if self.length.is_some() {
            FrameError::ReadBody(error)
        } else {
            FrameError::ReadHeader(error)
        }
        .into()
    }
}

#[derive(Clone, Copy)]
struct Controls<'a> {
    deadline: Instant,
    token: &'a Interrupt,
}

impl Controls<'_> {
    fn due(self) -> Option<ExchangeError> {
        if self.token.is_interrupted() {
            Some(ExchangeError::Interrupted)
        } else if Instant::now() >= self.deadline {
            Some(ExchangeError::Deadline)
        } else {
            None
        }
    }
}

enum Progress {
    Continue,
    Blocked,
    Eof,
}

#[derive(PartialEq, Eq)]
enum Policy {
    Neutral,
    Ordered,
}

/// The pipes precede the supervisor so Drop closes them before cleanup.
pub struct FrameExchange {
    policy: Policy,
    fresh: bool,
    stdout_eof: bool,
    broken_input: bool,
    codec: FrameCodec,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    owner: RetirementHandle,
    cursor: Cursor,
    inbound: Option<ExchangeError>,
    diagnostics: Vec<u8>,
    diagnostic_error: Option<Arc<io::Error>>,
    final_interrupts: usize,
    final_attempts_left: Option<usize>,
    terminal: Option<Terminal>,
    #[cfg(test)]
    hook: fixture::Hook,
}

impl FrameExchange {
    /// Start a runner with the neutral exchange policy.
    pub fn spawn(command: Command, codec: FrameCodec) -> Result<Self, SetupError> {
        Self::spawn_with(command, codec, Policy::Neutral)
    }

    /// Start a runner with Ordered-compatible admission and error ordering.
    /// See the [module documentation](crate::exchange) for host and deadline requirements.
    pub fn spawn_ordered(command: Command, codec: FrameCodec) -> Result<Self, SetupError> {
        Self::spawn_with(command, codec, Policy::Ordered)
    }

    fn spawn_with(command: Command, codec: FrameCodec, policy: Policy) -> Result<Self, SetupError> {
        let runner = ProcessSupervisor::spawn(command)?;
        Ok(Self::from_runner(runner, codec, policy))
    }

    fn from_runner(
        runner: crate::supervisor::SpawnedRunner,
        codec: FrameCodec,
        policy: Policy,
    ) -> Self {
        Self {
            policy,
            fresh: true,
            stdout_eof: false,
            broken_input: false,
            codec,
            input: Some(runner.pipes.stdin),
            output: Some(runner.pipes.stdout),
            stderr: Some(runner.pipes.stderr),
            owner: RetirementHandle::new(runner.supervisor),
            cursor: Cursor::default(),
            inbound: None,
            diagnostics: Vec::new(),
            diagnostic_error: None,
            final_interrupts: 0,
            final_attempts_left: None,
            terminal: None,
            #[cfg(test)]
            hook: fixture::Hook::default(),
        }
    }

    /// True only after an actual zero-byte stdout read, including during recovery.
    pub fn stdout_eof(&self) -> bool {
        self.stdout_eof
    }

    /// True only after a write reported a broken pipe.
    pub fn broken_input(&self) -> bool {
        self.broken_input
    }

    pub fn terminal(&self) -> Option<&Terminal> {
        self.terminal.as_ref()
    }

    pub fn inbound_error(&self) -> Option<&ExchangeError> {
        self.inbound.as_ref()
    }

    pub fn diagnostics(&self) -> &[u8] {
        &self.diagnostics
    }

    pub fn diagnostic_error(&self) -> Option<&io::Error> {
        self.diagnostic_error.as_deref()
    }

    /// Retry only Pending native cleanup. Returns None while live.
    pub fn retry_cleanup(&mut self) -> Option<&Retirement> {
        if self.pending() {
            #[cfg(test)]
            self.event(Event::Retry);
            let report = self.owner.lock().retire();
            if let Some(terminal) = self.terminal.as_mut() {
                terminal.retirement = report;
            }
            self.collect();
        }
        self.terminal.as_ref().map(|t| &t.retirement)
    }

    fn pending(&self) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|t| matches!(t.retirement.outcome, RetirementOutcome::Pending(_)))
    }

    /// Size rejection leaves the stream untouched. Any failed transfer closes
    /// input permanently, even if the peer accepted only part of the header.
    pub fn send(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        token: &Interrupt,
    ) -> Result<(), ExchangeError> {
        let size = self.codec.checked_size(payload.len())?;
        if let Some(terminal) = &self.terminal {
            return Err(terminal.primary.clone());
        }
        self.fresh = false;
        let controls = Controls { deadline, token };
        if self.policy == Policy::Ordered {
            return self
                .ordered_send(payload, size, controls)
                .map_err(|error| self.stop(error, None));
        }
        let header = size.header();
        let mut offset = 0;
        let mut blocked = false;
        loop {
            let complete = offset == size.frame_len();
            self.checkpoint(controls, complete)?;
            if complete {
                return Ok(());
            }
            if blocked {
                self.wait(controls, true)
                    .map_err(|error| self.stop(error, None))?;
                blocked = false;
                continue;
            }
            let result = self.write_part(&header, payload, offset);
            match result {
                Ok(n) if n > 0 => offset += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => blocked = true,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                    return Err(self.close(controls, Some(FrameError::Write(error).into())));
                },
                other => {
                    let error = other
                        .err()
                        .unwrap_or_else(|| io::ErrorKind::WriteZero.into());
                    return Err(self.stop(FrameError::Write(error).into(), None));
                },
            }
        }
    }

    fn part<'a>(header: &'a [u8], payload: &'a [u8], offset: usize) -> &'a [u8] {
        if offset < header.len() {
            &header[offset..]
        } else {
            &payload[offset - header.len()..]
        }
    }

    fn write_part(&mut self, header: &[u8], payload: &[u8], offset: usize) -> io::Result<usize> {
        let bytes = Self::part(header, payload, offset);
        let result = self.write(bytes, offset);
        #[cfg(test)]
        self.event(Event::Written(offset, fixture::outcome(&result)));
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::BrokenPipe) {
            self.broken_input = true;
        }
        result
    }

    fn write(&mut self, bytes: &[u8], _offset: usize) -> io::Result<usize> {
        #[cfg(test)]
        let bytes = match self.event(Event::Write(_offset, bytes)) {
            Action::WriteZero => return Ok(0),
            action => &bytes[..action.limit(bytes.len())?],
        };
        self.input
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(bytes)
    }

    /// Deliver a complete checked payload or the stream's stored failure.
    /// A terminal receive never retries native cleanup.
    pub fn receive(
        &mut self,
        deadline: Instant,
        token: &Interrupt,
    ) -> Result<Vec<u8>, ExchangeError> {
        self.fresh = false;
        let controls = Controls { deadline, token };
        if self.policy == Policy::Ordered {
            return self.ordered_receive(controls).map_err(|error| {
                if self.terminal.is_some() {
                    error
                } else {
                    self.stop(error, None)
                }
            });
        }
        let mut blocked = false;
        loop {
            let complete = self.cursor.ready();
            if let Some(terminal) = &self.terminal {
                if let Some(error) = &self.inbound {
                    return Err(error.clone());
                }
                if !complete {
                    if self.output.is_none() {
                        return Err(terminal.primary.clone());
                    }
                    if let Some(error) = controls.due() {
                        return Err(error);
                    }
                }
            } else if let Err(error) = self.checkpoint(controls, complete) {
                if matches!(error, ExchangeError::Exited(_) | ExchangeError::Lost(_)) {
                    continue;
                }
                return Err(error);
            }
            if complete {
                return Ok(std::mem::take(&mut self.cursor).body);
            }
            if blocked && self.terminal.is_none() {
                self.wait(controls, false)
                    .map_err(|error| self.stop(error, None))?;
                blocked = false;
                continue;
            }
            match self.read_frame() {
                Ok(Progress::Continue) => {},
                Ok(Progress::Blocked) => {
                    if let Some(terminal) = &self.terminal {
                        if self.pending() {
                            return Err(terminal.primary.clone());
                        }
                        self.exhaust();
                    } else {
                        blocked = true;
                    }
                },
                Ok(Progress::Eof) => {
                    if self.terminal.is_none() {
                        return Err(self.close(controls, self.inbound.clone()));
                    }
                },
                Err(error) if self.terminal.is_none() => return Err(self.stop(error, None)),
                Err(error) => return Err(error),
            }
        }
    }

    fn invalidate(&mut self, error: ExchangeError) -> ExchangeError {
        self.inbound = Some(error.clone());
        self.output = None;
        self.cursor = Cursor::default();
        error
    }

    fn exhaust(&mut self) {
        if self.cursor.used > 0 {
            self.invalidate(self.cursor.failure(io::ErrorKind::UnexpectedEof.into()));
        }
        self.output = None;
    }

    fn read_stdout(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.output
            .as_mut()
            .ok_or(io::ErrorKind::UnexpectedEof)?
            .read(buffer)
    }

    // Exactly one native attempt. The next frame remains in the pipe even
    // when its entire wire representation is already readable.
    fn read_frame(&mut self) -> Result<Progress, ExchangeError> {
        let remaining = match self.cursor.length {
            None => HEADER_LEN - self.cursor.used,
            Some(len) => (len - self.cursor.body.len()).min(CHUNK),
        };
        #[cfg(test)]
        let admission = self.event(Event::Read(remaining));
        let mut bytes = [0; CHUNK];
        #[cfg(test)]
        let result = admission
            .limit(remaining)
            .and_then(|n| self.read_stdout(&mut bytes[..n]));
        #[cfg(not(test))]
        let result = self.read_stdout(&mut bytes[..remaining]);
        #[cfg(test)]
        self.event(Event::ReadResult(fixture::outcome(&result)));
        match result {
            Ok(0) => {
                self.stdout_eof = true;
                self.exhaust();
                Ok(Progress::Eof)
            },
            Ok(n) => {
                self.retain(&bytes[..n]);
                if self.policy == Policy::Neutral {
                    self.decode_header()?;
                    self.reserve_body()?;
                }
                #[cfg(test)]
                self.event(Event::Committed(n));
                Ok(Progress::Continue)
            },
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(Progress::Blocked),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(Progress::Continue),
            Err(error) => Err(self.invalidate(self.cursor.failure(error))),
        }
    }

    // A full header can survive a failed Ordered checkpoint undecoded. Once
    // checked, the body capacity separately records whether we reserved it.
    fn retain(&mut self, bytes: &[u8]) {
        if self.cursor.length.is_some() {
            debug_assert!(self.cursor.body.len() + bytes.len() <= self.cursor.body.capacity());
            self.cursor.body.extend_from_slice(bytes);
        } else {
            let end = self.cursor.used + bytes.len();
            self.cursor.header[self.cursor.used..end].copy_from_slice(bytes);
            self.cursor.used = end;
        }
    }

    fn decode_header(&mut self) -> Result<(), ExchangeError> {
        if self.cursor.used == HEADER_LEN && self.cursor.length.is_none() {
            #[cfg(test)]
            self.event(Event::Decode);
            let size = self
                .codec
                .decode_header(self.cursor.header)
                .map_err(|error| self.invalidate(error.into()))?;
            self.cursor.length = Some(size.payload_len());
        }
        Ok(())
    }

    // Return whether an allocation took place before the next read.
    fn reserve_body(&mut self) -> Result<bool, ExchangeError> {
        if let Some(len) = self.cursor.length
            && self.cursor.body.capacity() < len
        {
            #[cfg(test)]
            let len = if matches!(self.event(Event::Reserve(len)), Action::Overflow) {
                usize::MAX
            } else {
                len
            };
            self.cursor
                .body
                .try_reserve_exact(len)
                .map_err(|error| self.invalidate(FrameError::ReadReserve(error).into()))?;
            return Ok(true);
        }
        Ok(false)
    }

    fn status(&mut self) -> Option<ExchangeError> {
        #[cfg(test)]
        self.event(Event::Status);
        let status = self.owner.lock().status();
        #[cfg(test)]
        self.event(Event::Observed(&status));
        match status {
            Ok(ProcessStatus::Running) => None,
            Ok(ProcessStatus::Exited(observation)) => Some(ExchangeError::Exited(observation.exit)),
            Ok(ProcessStatus::Retired(report)) => {
                use std::os::unix::process::ExitStatusExt;
                match report.outcome {
                    RetirementOutcome::Lost(failure) => Some(ExchangeError::Lost(failure)),
                    RetirementOutcome::Reaped(status) => {
                        Some(ExchangeError::Exited(status.code().map_or_else(
                            || NativeExit::Signaled(status.signal().unwrap_or_default()),
                            NativeExit::Exited,
                        )))
                    },
                    RetirementOutcome::Pending(_) => None,
                }
            },
            Err(error) => Some(ExchangeError::Status(WaitFailure {
                stage: WaitStage::Status,
                error: Arc::new(error),
            })),
        }
    }

    fn checkpoint(&mut self, controls: Controls<'_>, complete: bool) -> Result<(), ExchangeError> {
        let status = self.status();
        let control = if complete { None } else { controls.due() };
        if let Some(error) = control.or(status) {
            let primary = self.stop(error, None);
            return if complete { Ok(()) } else { Err(primary) };
        }
        self.drain(false);
        if let Some(error) = self.diagnostic_error.clone() {
            let primary = self.stop(ExchangeError::Diagnostics(error), None);
            if !complete {
                return Err(primary);
            }
        } else if !complete && let Some(error) = controls.due() {
            return Err(self.stop(error, None));
        }
        Ok(())
    }

    fn stop(&mut self, primary: ExchangeError, closure: Option<ExchangeError>) -> ExchangeError {
        self.input = None;
        #[cfg(test)]
        self.event(Event::Retire(&primary, closure.as_ref()));
        let retirement = self.owner.lock().retire();
        self.terminal = Some(Terminal {
            primary: primary.clone(),
            closure,
            retirement,
        });
        self.collect();
        primary
    }

    fn close(&mut self, controls: Controls<'_>, cause: Option<ExchangeError>) -> ExchangeError {
        self.input = None;
        #[cfg(test)]
        self.event(Event::Closure);
        let selection = self.closure_wait(controls);
        self.stop(cause.unwrap_or_else(|| selection.clone()), Some(selection))
    }

    // Unlike ordinary unfinished work, observable exit wins over a control.
    // A later exit during retirement cannot change this selection.
    fn closure_wait(&mut self, controls: Controls<'_>) -> ExchangeError {
        let mut blocked = false;
        loop {
            self.drain(false);
            if let Some(error) = self.status().or_else(|| {
                let due = controls.due();
                #[cfg(test)]
                self.hook
                    .control
                    .set(Some((controls.deadline, due.clone())));
                due
            }) {
                return error;
            }
            if let Some(error) = &self.diagnostic_error {
                return ExchangeError::Diagnostics(error.clone());
            }
            if self.output.is_some() && !self.cursor.ready() && !blocked {
                match self.read_frame() {
                    Ok(Progress::Blocked) => blocked = true,
                    Ok(_) => {},
                    Err(error) => return error,
                }
            } else {
                if let Err(error) = self.wait(controls, false) {
                    return error;
                }
                blocked = false;
            }
        }
    }

    fn collect(&mut self) {
        let pending = self.pending();
        let observed = self
            .terminal
            .as_ref()
            .is_some_and(|t| t.retirement.observation.is_some());
        self.drain(!pending || observed);
        if !pending {
            self.stderr = None;
        }
    }

    fn drain(&mut self, final_pass: bool) {
        let mut bytes = [0; CHUNK];
        // A Pending owner may collect again on explicit retry. Even
        // WouldBlock spends an attempt from the original allowance.
        let attempts = if final_pass {
            *self
                .final_attempts_left
                .get_or_insert(LIMIT - self.diagnostics.len() + BATCH)
        } else {
            BATCH
        };
        for _ in 0..attempts {
            if self.stderr.is_none() {
                break;
            }
            let room = LIMIT - self.diagnostics.len();
            if final_pass && (room == 0 || self.final_interrupts == BATCH) {
                self.stderr = None;
                break;
            }
            let offer = if final_pass {
                if let Some(attempts) = &mut self.final_attempts_left {
                    *attempts -= 1;
                }
                CHUNK.min(room)
            } else {
                CHUNK
            };
            #[cfg(test)]
            let offer = if final_pass {
                offer.min(self.hook.final_chunk.get())
            } else {
                offer
            };
            #[cfg(test)]
            let offer = self
                .event(Event::Diagnostic(final_pass, offer))
                .limit(offer);
            #[cfg(not(test))]
            let offer = Ok(offer);
            let Some(pipe) = &mut self.stderr else { break };
            let result = offer.and_then(|len| pipe.read(&mut bytes[..len]));
            #[cfg(test)]
            let outcome = fixture::outcome(&result);
            let more = match result {
                Ok(0) => {
                    self.stderr = None;
                    false
                },
                Ok(n) => {
                    self.diagnostics.extend_from_slice(&bytes[..n.min(room)]);
                    true
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    if final_pass {
                        self.final_interrupts += 1;
                    }
                    true
                },
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
                Err(error) => {
                    self.diagnostic_error = Some(Arc::new(error));
                    self.stderr = None;
                    false
                },
            };
            #[cfg(test)]
            self.event(Event::DiagnosticResult(final_pass, outcome));
            if !more {
                break;
            }
        }
        if final_pass
            && (self.diagnostics.len() == LIMIT
                || self.final_interrupts == BATCH
                || self.final_attempts_left == Some(0))
        {
            self.stderr = None;
        }
    }

    fn now(&self, _controls: Controls<'_>, _budget: bool) -> Instant {
        #[cfg(test)]
        if self.policy == Policy::Ordered {
            let now = self.hook.clock.get().unwrap_or_else(Instant::now);
            self.event(Event::Time(_controls.deadline, now, _budget));
            return now;
        }
        Instant::now()
    }

    fn interrupted(&self, controls: Controls<'_>) -> bool {
        let set = controls.token.is_interrupted();
        #[cfg(test)]
        if self.policy == Policy::Ordered {
            self.event(Event::Token(controls.token, set));
        }
        set
    }

    fn wait(&mut self, controls: Controls<'_>, writing: bool) -> Result<(), ExchangeError> {
        let mut fds = [libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        }; 2];
        let mut streams = [PipeStream::Stderr; 2];
        let mut count = 0;
        let mut add = |fd, events, stream| {
            fds[count] = libc::pollfd {
                fd,
                events,
                revents: 0,
            };
            streams[count] = stream;
            count += 1;
        };
        if writing {
            if let Some(pipe) = &self.input {
                add(pipe.as_raw_fd(), libc::POLLOUT, PipeStream::Stdin);
            }
        } else if !self.cursor.ready()
            && let Some(pipe) = &self.output
        {
            add(pipe.as_raw_fd(), libc::POLLIN, PipeStream::Stdout);
        }
        if let Some(pipe) = &self.stderr {
            add(pipe.as_raw_fd(), libc::POLLIN, PipeStream::Stderr);
        }
        let fds = &mut fds[..count];
        let streams = &streams[..count];
        let remaining = controls
            .deadline
            .saturating_duration_since(self.now(controls, true));
        if remaining.is_zero() || self.interrupted(controls) {
            return Ok(());
        }
        let timeout = remaining.as_nanos().div_ceil(1_000_000).min(10) as i32;
        let result = self.poll(fds, streams, timeout, controls.deadline);
        #[cfg(test)]
        self.event(Event::Polled(streams, fds, fixture::outcome(&result)));
        match result {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(error) => return Err(ExchangeError::Poll(Arc::new(error))),
            Ok(_) => {},
        }
        for (fd, stream) in fds.iter().zip(streams) {
            if fd.revents & libc::POLLNVAL != 0 {
                let error = ExchangeError::InvalidDescriptor(*stream);
                match stream {
                    PipeStream::Stdin => self.input = None,
                    PipeStream::Stdout => return Err(self.invalidate(error)),
                    PipeStream::Stderr => self.stderr = None,
                }
                return Err(error);
            }
        }
        // Timeout, readiness and HUP/ERR all re-enter the checkpoint.
        // Only actual directional I/O establishes EOF or BrokenPipe.
        Ok(())
    }
    fn poll(
        &self,
        fds: &mut [libc::pollfd],
        streams: &[PipeStream],
        timeout: i32,
        _deadline: Instant,
    ) -> io::Result<usize> {
        #[cfg(test)]
        if let Some(result) = self
            .event(Event::Poll(streams, fds, timeout, _deadline))
            .poll(fds, streams)
        {
            return result;
        }
        // An empty set uses the same bounded tick to observe child exit. As in poll(2), an
        // entry with a negative descriptor is not watched: waiting for a reply must not end
        // because the guest's stdin is writable, which it almost always is.
        let mut ready = Vec::with_capacity(fds.len());
        let mut results = Vec::with_capacity(fds.len());
        for (fd, stream) in fds.iter_mut().zip(streams) {
            fd.revents = 0;
            let pipe = match stream {
                PipeStream::Stdin => self.input.as_ref().map(AsFd::as_fd),
                PipeStream::Stdout => self.output.as_ref().map(AsFd::as_fd),
                PipeStream::Stderr => self.stderr.as_ref().map(AsFd::as_fd),
            };
            if let Some(pipe) = pipe.filter(|_| fd.fd >= 0) {
                ready.push(PollFd::new(pipe, PollFlags::from_bits_retain(fd.events)));
                results.push(&mut fd.revents);
            }
        }
        let timeout = PollTimeout::try_from(timeout).map_err(io::Error::other)?;
        let n = nix::poll::poll(&mut ready, timeout)?;
        for (revents, ready) in results.into_iter().zip(&ready) {
            *revents = ready.revents().map_or(0, |events| events.bits());
        }
        Ok(n as usize)
    }
}

#[cfg(test)]
#[path = "unit/exchange.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/exchange_ordered.rs"]
mod ordered_tests;
