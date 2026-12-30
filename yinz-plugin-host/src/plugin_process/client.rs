use std::{
    io::Read,
    path::Path,
    process::{ChildStderr, Command},
    sync::Arc,
    time::Instant,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod attached;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use attached as transport;
#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
mod unix;
pub(crate) use transport::Process;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use unix as transport;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use yinz_plugin_protocol::frame::{FrameError, HEADER_LEN};
use yinz_plugin_protocol::postcard::{Granted, PendingCommand};

mod diagnostics;
use diagnostics::{Diagnostics, Drain, Reporter};
pub use yinz_plugin_protocol::v1::{Actor, Suffix, MAX_FRAME};
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
#[derive(Clone)]
pub struct InterruptHandle(Arc<Process>);
impl InterruptHandle {
    pub fn interrupt(&self) {
        self.0.terminate();
    }
    pub fn process_stopped(&self) -> bool {
        self.0.stopped()
    }
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum ResultKind {
    Initialize,
    Render,
    Lifecycle,
    Value,
}
#[derive(Debug)]
enum Output {
    Value(v1::Value),
    Lifecycle(LifecycleResult),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Enter(Actor),
    Restore(Actor),
}
/// State at the end of a successful lifecycle operation, without an extra poll.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LifecycleResult {
    pub render_requested: bool,
    pub loaded: bool,
    /// A named worker still has an active SDK job.
    pub busy: bool,
    /// Present only for an unload status query.
    pub unloaded: Option<bool>,
    /// Present for every render, including empty frames.
    pub frame: Option<String>,
}
// The count excludes quotes, so adjacent display fragments share one wrapper.
pub(super) fn escaped(text: &str) -> usize {
    text.as_bytes().iter().fold(0usize, |n, b| {
        n.saturating_add(match b {
            b'"' | b'\\' | 8 | 9 | 10 | 12 | 13 => 2,
            0..=31 => 6,
            _ => 1,
        })
    })
}

/// Whether `text` fits in one frame as a JSON string, with 1 MiB left for the rest of the message.
pub(crate) fn fits_in_frame(text: &str) -> bool {
    const LIMIT: usize = MAX_FRAME - (1 << 20);
    text.len() <= LIMIT / 6 || escaped(text) <= LIMIT
}

/// Apply the pre-bundling Text frame limit once to a complete display drain.
pub fn check_output(text: &str) -> anyhow::Result<()> {
    if text.len() > (MAX_FRAME - 31) / 6 {
        anyhow::ensure!(escaped(text) <= MAX_FRAME - 31, v1::EVAL_LIMIT);
    }
    Ok(())
}
#[derive(Debug)]
enum RunnerExit {
    Eof,
    Status(std::process::ExitStatus),
}
impl std::fmt::Display for RunnerExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => f.write_str("runner stdout EOF"),
            Self::Status(status) => write!(f, "runner exited with {status}"),
        }
    }
}
impl std::error::Error for RunnerExit {}
/// A call that does not fit in a frame. No byte of it was sent, so the runner is still usable.
/// A bare [`FrameError`] can also come from a reply, after the runner has seen its call.
#[derive(Debug)]
pub struct NotSent(anyhow::Error);
impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stage runner call")
    }
}
impl std::error::Error for NotSent {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}
pub mod runner;
mod wire;
pub use wire::Initialization;
use yinz_plugin_protocol::{postcard, v1};
type Cancellation = [Arc<std::sync::atomic::AtomicBool>; 2];
type Host =
    Box<dyn FnMut(Option<Actor>, Option<String>, PendingCommand<'_>) -> Result<Granted> + Send>;
#[derive(Debug)]
pub enum EvalError {
    Setup(anyhow::Error),
    Evaluation(anyhow::Error),
}

impl EvalError {
    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Setup(error) | Self::Evaluation(error) => error,
        }
    }

    fn setup(setup: String, causes: Vec<String>) -> Self {
        let mut messages = causes.into_iter().rev();
        let Some(cause) = messages.next() else {
            return Self::Setup(anyhow!(setup));
        };
        let error = messages.fold(anyhow!(cause), |error, message| error.context(message));
        Self::Setup(error.context(setup))
    }
}
/// Test-only observations on one parent. Never copy guest payloads into the trace.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Now,
    Encoded,
    Send(Instant),
    Receive(Instant),
    Time(Instant, Instant),
    Read,
    Blocked,
    HostStart(Instant),
    HostEnd(Instant),
    Validated,
}

#[cfg(test)]
type Trace = Arc<dyn Fn(bool, &[u8]) + Send + Sync>;
#[cfg(test)]
type Observer = Arc<dyn Fn(Observation) -> Instant + Send + Sync>;

pub struct WorkerRuntime {
    #[cfg(test)]
    trace: Option<Trace>,
    wire: Option<v1::Session>,
    codec: postcard::Codec,
    startup_cancel: Option<Cancellation>,
    startup_deadline: Option<Instant>,
    binding: Option<Outcome<LifecycleResult>>,
    #[cfg(test)]
    observer: Option<Observer>,
    group: Option<Charges>,
    failed: bool,
    process: Arc<Process>,
    transport: transport::Transport,

    diagnostics: Diagnostics,
    host: Host,
}

/// A completed guest operation. Transport failures have no outcome.
#[derive(Debug)]
#[must_use]
pub struct Outcome<T, E = anyhow::Error> {
    pub result: Result<T, E>,
    pub output: String,
    pub logs: String,
    /// Module evaluation took display before the legacy result exceeded its limit.
    pub eval_limit: bool,
    /// Entry stopped before the operation (in particular Render) began.
    pub entry_failed: bool,
    web: Option<(usize, Option<usize>)>,
}

/// Deferred web diagnostics follow all raw writes at the callback boundary.
#[derive(Default)]
pub struct LogBuffer {
    raw: String,
    suffix: String,
}

impl LogBuffer {
    pub fn finish(mut self) -> String {
        self.raw.push_str(&self.suffix);
        self.raw
    }
}

impl<T, E> Outcome<T, E> {
    pub(super) fn map_result<U, F>(
        self,
        f: impl FnOnce(Result<T, E>) -> Result<U, F>,
    ) -> Outcome<U, F> {
        Outcome {
            result: f(self.result),
            output: self.output,
            logs: self.logs,
            eval_limit: self.eval_limit,
            entry_failed: self.entry_failed,
            web: self.web,
        }
    }

    pub fn collect_logs(&mut self, buffer: &mut LogBuffer) {
        if let Some((keep, split)) = self.web {
            if let Some(split) = split {
                buffer.suffix = self.logs.split_off(split);
            }
            buffer.raw.push_str(&self.logs);
            buffer
                .raw
                .truncate(buffer.raw.floor_char_boundary(keep.min(buffer.raw.len())));
        } else {
            buffer.raw.push_str(&self.logs);
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Charges {
    completed: bool,
    display: usize,
    raw: usize,
    suffix: usize,
}

type CapturedLogs = (String, Option<(usize, Option<usize>)>);
impl Charges {
    fn charge_logs(&mut self, mut raw: String, edit: Option<v1::Edit>) -> Result<CapturedLogs> {
        Ok(match edit {
            None => {
                self.raw += raw.len();
                anyhow::ensure!(self.raw + self.suffix <= v1::PORTS.log, "oversized logs");
                (raw, None)
            },
            Some(web) => {
                let visible = web.keep.saturating_sub(self.raw);
                self.raw = self
                    .raw
                    .checked_add(web.written)
                    .context("invalid web diagnostic bounds")?;
                anyhow::ensure!(
                    visible >= raw.len()
                        && visible - raw.len() <= 3
                        && (web.keep < self.raw || raw.len() == web.written),
                    "invalid log offset"
                );
                let split = match web.suffix {
                    Suffix::Replace(text) => {
                        self.suffix = text.len();
                        let split = raw.len();
                        raw.push_str(&text);
                        Some(split)
                    },
                    Suffix::Unchanged => None,
                };
                anyhow::ensure!(
                    self.suffix > 0
                        && self.raw <= v1::PORTS.log
                        && web.keep <= self.raw
                        && web.keep + self.suffix <= v1::PORTS.log,
                    "invalid web diagnostic bounds"
                );
                (raw, Some((web.keep, split)))
            },
        })
    }
}
pub struct Group<'a>(&'a mut WorkerRuntime);

impl std::ops::Deref for Group<'_> {
    type Target = WorkerRuntime;
    fn deref(&self) -> &WorkerRuntime {
        self.0
    }
}
impl std::ops::DerefMut for Group<'_> {
    fn deref_mut(&mut self) -> &mut WorkerRuntime {
        self.0
    }
}
impl Drop for Group<'_> {
    fn drop(&mut self) {
        self.0.group = None;
    }
}
impl Outcome<Output, EvalError> {
    fn ordinary(self) -> Outcome<Output> {
        self.map_result(|result| result.map_err(EvalError::into_error))
    }
}
impl WorkerRuntime {
    #[cfg(test)]
    pub fn trace_wire(&mut self, trace: impl Fn(bool, &[u8]) + Send + Sync + 'static) {
        self.trace = Some(Arc::new(trace))
    }
    fn launch_exact(
        command: Command,
        tag: &str,
        postcard: runner::PostcardPolicy,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, PendingCommand<'_>) -> Result<Granted>
            + Send
            + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let host = Box::new(host);
        let reporter = Reporter::new(Box::new(sink));
        let spawned = transport::Transport::spawn_mode(command);
        let (process, transport) = spawned.map_err(|error| {
            let cause = error.root_cause();
            let code = match cause
                .downcast_ref::<std::io::Error>()
                .and_then(|e| e.raw_os_error())
            {
                Some(libc::ENOENT) => "ENOENT, ",
                Some(libc::ENOTDIR) => "ENOTDIR, ",
                Some(libc::EACCES) => "EACCES, ",
                Some(libc::ENOEXEC) => "ENOEXEC, ",
                _ => "",
            };
            let message = format!("{tag} failed to spawn ({code}{cause}), stderr=<unavailable>");
            if let Ok(io) = error.downcast::<std::io::Error>() {
                anyhow::Error::new(io).context(message)
            } else {
                anyhow!(message)
            }
        })?;
        let diagnostics = Diagnostics::new(reporter);
        let mut runtime = Self {
            #[cfg(test)]
            trace: None,
            wire: None,
            codec: postcard::Codec::Json,
            binding: None,
            startup_cancel: None,
            startup_deadline: None,
            #[cfg(test)]
            observer: None,
            group: None,
            failed: false,
            process,
            transport,
            diagnostics,
            host,
        };
        runtime.startup_cancel = Some(cancel);
        let started = Instant::now();
        let deadline = started + DEADLINE;
        #[cfg(test)]
        let probe = runner::startup_probe(&mut runtime, started, deadline);
        if let Err(error) = runtime.negotiate(deadline, postcard) {
            runtime.process.terminate();
            runtime.diagnostics.retire(runtime.transport.stderr(), true);
            #[cfg(test)]
            if let Some(probe) = probe {
                probe(&runtime);
            }
            let phase = if runtime.ready().is_some() {
                "failed during Postcard negotiation"
            } else if error.is::<RunnerExit>() {
                "exited before Ready"
            } else {
                "failed before Ready"
            };
            bail!(
                "{tag} {phase} ({error:#}), {}",
                runtime.retirement_details(&error)
            );
        }
        runtime.startup_deadline = Some(deadline);
        runtime.startup_cancel = None;
        Ok(runtime)
    }
    #[cfg(test)]
    pub(crate) fn selected_revisions(&self) -> Vec<(u16, u16)> {
        match &self.codec {
            postcard::Codec::Json => vec![],
            postcard::Codec::Postcard(n) => n.entries().map(|e| (e.id, e.revision)).collect(),
        }
    }
    pub fn codec(&self) -> &'static str {
        self.codec.name()
    }
    pub fn interruption_handle(&self) -> InterruptHandle {
        InterruptHandle(self.process.clone())
    }
    pub fn group(&mut self) -> Group<'_> {
        self.group = Some(Charges::default());
        Group(self)
    }
    #[cfg(test)]
    #[doc(hidden)]
    pub fn observe(&mut self, observer: impl Fn(Observation) -> Instant + Send + Sync + 'static) {
        self.observer = Some(Arc::new(observer));
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(observer) = &self.observer {
            return observer(Observation::Now);
        }
        Instant::now()
    }

    fn admit_process(&mut self) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Err(error) = self.process.admit() {
            self.failed = true;
            self.diagnostics.retire(self.transport.stderr(), false);
            return Err(self.retired_error(error));
        }
        Ok(())
    }

    fn submit_call(
        &mut self,
        mut state: v1::Session,
        call: v1::Call,
        deadline: Instant,
        kind: ResultKind,
        mut charges: Charges,
    ) -> Result<Outcome<Output, EvalError>> {
        state.call(&call)?;
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let _codec = crate::delivery::probe::time(crate::delivery::Phase::Codec);
        let frame = self.stage_call(call).map_err(NotSent)?;
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        drop(_codec);
        #[cfg(test)]
        if let Some(observer) = &self.observer {
            observer(Observation::Encoded);
        }
        let exchange = self.public_exchange(state, frame, deadline, kind, &mut charges);
        self.complete(exchange, charges)
    }

    // Read the completed wait only. EOF and broken pipes can win the race
    // against the transport's status check, and retirement may force a kill.
    fn retirement_details(&self, error: &anyhow::Error) -> String {
        use std::os::unix::process::ExitStatusExt;
        let status = match self.process.reaped_status() {
            Some(_)
                if matches!(
                    error.downcast_ref::<RunnerExit>(),
                    Some(RunnerExit::Status(_))
                ) =>
            {
                String::new()
            },
            Some(status) if status.signal() == Some(libc::SIGKILL) => {
                format!("runner exited by forced termination ({status}), ")
            },
            Some(status) => format!("runner exited with {status}, "),
            None => "runner exit status unavailable, ".into(),
        };
        format!("{status}stderr={}", self.diagnostics.retained())
    }

    fn retired_error(&self, error: anyhow::Error) -> anyhow::Error {
        let details = self.retirement_details(&error);
        error.context(details)
    }

    fn complete(
        &mut self,
        exchange: Result<Outcome<Output, EvalError>>,
        charges: Charges,
    ) -> Result<Outcome<Output, EvalError>> {
        match exchange {
            Ok(result) => {
                #[cfg(test)]
                if let Some(observer) = &self.observer {
                    observer(Observation::Validated);
                }
                if let Some(group) = &mut self.group {
                    *group = charges;
                }
                if result.result.is_err() {
                    self.diagnostics.offer();
                } else {
                    self.diagnostics.offer_lines();
                }
                Ok(result)
            },
            Err(error) => {
                self.failed = true;
                self.process.terminate();
                self.diagnostics.retire(self.transport.stderr(), false);
                Err(self.retired_error(error))
            },
        }
    }
    fn split(&mut self) -> (&mut transport::Transport, Session<'_>) {
        (
            &mut self.transport,
            Session {
                process: &self.process,
                #[cfg(test)]
                trace: self.trace.as_ref(),
                cancel: self.startup_cancel.as_ref(),
                #[cfg(test)]
                observer: self.observer.as_ref(),
                diagnostics: &mut self.diagnostics,
            },
        )
    }
    fn send_frame(&mut self, frame: &[u8], deadline: Instant) -> Result<()> {
        let (x, mut io) = self.split();
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let _send = crate::delivery::send(frame.len());
        x.send(&mut io, frame, deadline)
    }
}
struct Session<'a, P = Process> {
    #[cfg(test)]
    trace: Option<&'a Trace>,
    cancel: Option<&'a Cancellation>,
    process: &'a P,
    #[cfg(test)]
    observer: Option<&'a Observer>,
    diagnostics: &'a mut Diagnostics,
}
impl<P> Session<'_, P> {
    fn drain_errors(&mut self, errors: &mut ChildStderr, site: Drain) -> Result<()> {
        if self.cancel.is_some_and(|tokens| {
            tokens
                .iter()
                .any(|t| t.load(std::sync::atomic::Ordering::Acquire))
        }) {
            bail!("runner startup cancelled")
        }
        let available = if site == Drain::Live {
            0
        } else {
            diagnostics::queued(errors)
        };
        self.diagnostics
            .drain(site, available, |buffer| errors.read(buffer))
            .context("read runner diagnostics")
    }
}
impl Drop for WorkerRuntime {
    fn drop(&mut self) {
        self.process.terminate();
        self.diagnostics.retire(self.transport.stderr(), true);
    }
}
