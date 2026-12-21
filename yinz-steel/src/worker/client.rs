#[cfg(test)]
use std::process::ChildStdout;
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
#[cfg(any(test, feature = "test-support"))]
use yinz_types::data::PermissionStatus;

use super::{
    diagnostics::{queued, Diagnostics, Drain, Reporter},
    protocol::{
        self, frame_error, Arm, Encoding, Finished, FinishedError, Logs, Operation, Output, Phase,
        Request, Response, ResultKind, Suffix, STEEL_CODEC,
    },
    Actor, Entry, LifecycleResult, DEADLINE,
};
#[cfg(any(test, feature = "test-support"))]
use super::{protocol::Load, ARG};
#[cfg(any(test, feature = "test-support"))]
use crate::{worker::SourceParams, MAX_SOURCE_BYTES};
use crate::{InterruptHandle, InterruptTarget};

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
pub mod runner;
mod wire;
pub use wire::Initialization;
use yinz_plugin_protocol::v1;
#[cfg(any(test, feature = "test-support"))]
use yinz_runtime::own_binary::VerifiedImage;
#[cfg(any(test, feature = "test-support"))]
pub enum Launch<'a> {
    Strict(&'a Path),
    VerifiedImage(Arc<VerifiedImage>),
}
type Cancellation = [Arc<std::sync::atomic::AtomicBool>; 2];
type Host = Box<dyn FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send>;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
use tests::native_wait::{Cause, Guard};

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
}

impl From<FinishedError> for EvalError {
    fn from(error: FinishedError) -> Self {
        match error {
            FinishedError::Message(message) => Self::Evaluation(anyhow!(message)),
            FinishedError::Setup { setup, causes } => {
                let mut messages = causes.into_iter().rev();
                let Some(cause) = messages.next() else {
                    return Self::Setup(anyhow!(setup));
                };
                let error = messages.fold(anyhow!(cause), |error, message| error.context(message));
                Self::Setup(error.context(setup))
            },
        }
    }
}

/// Test-only observations on one parent. Never copy guest payloads into the trace.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Now,
    Budget(Instant, Instant),
    Stage(&'static str, &'static str),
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

#[cfg(any(test, feature = "test-support"))]
type Trace = Arc<dyn Fn(bool, &[u8]) + Send + Sync>;
#[cfg(any(test, feature = "test-support"))]
type Observer = Arc<dyn Fn(Observation) -> Instant + Send + Sync>;

pub struct WorkerRuntime {
    ordinary: bool,
    #[cfg(any(test, feature = "test-support"))]
    image: Option<Arc<VerifiedImage>>,
    #[cfg(any(test, feature = "test-support"))]
    owner: Option<(std::fs::File, std::fs::File)>,
    #[cfg(any(test, feature = "test-support"))]
    trace: Option<Trace>,
    wire: Option<v1::Session>,
    limits: super::compat::Limits,
    native: bool,
    checkpoint: bool,
    startup_cancel: Option<Cancellation>,
    startup_deadline: Option<Instant>,
    binding: Option<Outcome<LifecycleResult>>,
    #[cfg(any(test, feature = "test-support"))]
    observer: Option<Observer>,
    #[cfg(test)]
    pub(super) frames: Option<Vec<(&'static str, usize)>>,
    group: Option<Charges>,
    failed: bool,
    process: Arc<Process>,
    transport: transport::Transport,

    diagnostics: Diagnostics,
    host: Host,
    #[cfg(test)]
    probe: Option<tests::Probe>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pressure: Option<tests::native_scope::Pressure>,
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

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Outcome<U, E> {
        self.map_result(|result| result.map(f))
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
    escaped: usize,
    raw: usize,
    suffix: usize,
}

type CapturedLogs = (String, Option<(usize, Option<usize>)>);
impl Charges {
    fn charge_logs(&mut self, logs: Logs, limits: super::compat::Limits) -> Result<CapturedLogs> {
        Ok(match logs {
            Logs::Plain(raw) => {
                self.raw += raw.len();
                anyhow::ensure!(
                    self.raw + self.suffix <= limits.ports.log,
                    "oversized Steel logs"
                );
                (raw, None)
            },
            Logs::Web(mut web) => {
                let visible = web.keep.saturating_sub(self.raw);
                self.raw = self
                    .raw
                    .checked_add(web.written)
                    .context("invalid Steel web diagnostic bounds")?;
                anyhow::ensure!(
                    visible >= web.raw.len()
                        && visible - web.raw.len() <= 3
                        && (web.keep < self.raw || web.raw.len() == web.written),
                    "invalid Steel log offset"
                );
                let split = match web.suffix {
                    Suffix::Replace(text) => {
                        self.suffix = text.len();
                        let split = web.raw.len();
                        web.raw.push_str(&text);
                        Some(split)
                    },
                    Suffix::Unchanged => None,
                };
                anyhow::ensure!(
                    self.suffix > 0
                        && self.raw <= limits.ports.log
                        && web.keep <= self.raw
                        && web.keep + self.suffix <= limits.ports.log,
                    "invalid Steel web diagnostic bounds"
                );
                (web.raw, Some((web.keep, split)))
            },
        })
    }

    fn finish(
        &mut self,
        kind: ResultKind,
        prefix: Option<Arm>,
        finished: Finished,
        acting: bool,
    ) -> Result<Outcome<Output, EvalError>> {
        self.finish_inner(
            kind,
            prefix,
            finished,
            acting,
            false,
            super::compat::Limits::DEFAULT,
        )
    }
    fn finish_inner(
        &mut self,
        kind: ResultKind,
        prefix: Option<Arm>,
        finished: Finished,
        acting: bool,
        public: bool,
        limits: super::compat::Limits,
    ) -> Result<Outcome<Output, EvalError>> {
        let Finished {
            result,
            output,
            logs,
        } = finished;
        let paired = prefix.is_some();
        let compact_entry = matches!(result, Arm::CompactEnt(_));
        let result = match (prefix, result) {
            (Some(arm), Arm::Prefixed) => arm,
            (None, result) => result.decode(limits.eval)?,
            _ => bail!("missing Steel result reference"),
        };
        result.validate(kind, paired, limits.eval)?;
        anyhow::ensure!(
            !acting || !matches!(result, Arm::Err(FinishedError::Setup { .. })),
            "unexpected Steel setup response"
        );
        let entry_failed = matches!(result, Arm::Ent(_));
        anyhow::ensure!(!entry_failed || acting, "unsolicited Steel entry failure");
        if kind == ResultKind::Render && !entry_failed {
            self.display = 0;
            self.escaped = 0;
        }
        let output = output.decode(limits.ports.display - self.display)?;
        let layout = protocol::layout_with(&result, self.escaped, &output, &logs, limits)?;
        anyhow::ensure!(
            layout.encoding != Encoding::Limit
                && (public || (layout.encoding == Encoding::Prefix) == paired)
                && (public
                    || !entry_failed
                    || compact_entry == (layout.encoding == Encoding::Compact)),
            "invalid Steel result framing"
        );
        let (logs, web) = self.charge_logs(logs, limits)?;
        let eval_limit = matches!(result, Arm::EvalLimit);
        if eval_limit || matches!(result, Arm::Ok(Output::Eval(_))) {
            self.display = 0;
            self.escaped = 0;
        } else {
            self.display += output.len();
            self.escaped += layout.escaped_output;
        }
        self.completed = true;
        let result = match result {
            Arm::Ok(value) => Ok(value),
            Arm::Ent(message) => Err(EvalError::Evaluation(anyhow!(message))),
            Arm::Err(error) => Err(error.into()),
            Arm::EvalLimit => Err(EvalError::Evaluation(anyhow!(
                protocol::FINISHED_LIMIT_MESSAGE
            ))),
            _ => bail!("invalid Steel result"),
        };
        Ok(Outcome {
            result,
            output,
            logs,
            eval_limit,
            entry_failed,
            web,
        })
    }
}

/// One former drain boundary. Dropping the guard ends the group on every exit.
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
#[cfg(any(test, feature = "test-support"))]
impl Group<'_> {
    pub fn failed(&self) -> bool {
        self.0.failed
    }
}

impl Outcome<Output, EvalError> {
    fn ordinary(self) -> Outcome<Output> {
        self.map_result(|result| result.map_err(EvalError::into_error))
    }

    fn lifecycle(self, status: bool) -> Outcome<LifecycleResult> {
        self.ordinary()
            .map_result(|result| result.and_then(|output| output.into_lifecycle(status)))
    }
}

#[cfg(any(test, feature = "test-support"))]
fn value(output: Output) -> Value {
    let Output::Value(value) = output else {
        unreachable!("validated Steel value")
    };
    value
}

/// Select an attachment for exactly one outer operation. Consuming the
/// selection keeps it out of subsequent pure requests and nested replies.
#[cfg(any(test, feature = "test-support"))]
pub struct Acting<'a> {
    worker: &'a mut WorkerRuntime,
    entry: Entry,
}

#[cfg(any(test, feature = "test-support"))]
impl Acting<'_> {
    fn lifecycle(self, op: Operation) -> Result<Outcome<LifecycleResult>> {
        Ok(self
            .worker
            .scoped_request(op, Some(self.entry))?
            .lifecycle(false))
    }

    pub fn load(
        self,
        configuration: Value,
        initial_render: bool,
    ) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(
            Load {
                configuration,
                initial_render,
            }
            .into(),
        )
    }
    pub fn update(self, event: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Update(event))
    }
    pub fn pipe(self, message: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Pipe(message))
    }
    pub fn palette(self, message: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Palette(message))
    }
    pub fn web(self, request: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Web(request))
    }
    pub fn render(self, rows: usize, columns: usize) -> Result<Outcome<LifecycleResult>> {
        Ok(self
            .worker
            .scoped_request(Operation::Render(rows, columns), Some(self.entry))?
            .ordinary()
            .map_result(|result| result.and_then(Output::into_render)))
    }
    pub fn worker_message(self, name: String, payload: String) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::WorkerMessage { name, payload })
    }
    pub fn worker_event(self, event: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::WorkerEvent(event))
    }
    pub fn tick(self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Tick)
    }
    pub fn permission_result(
        self,
        id: String,
        result: Result<PermissionStatus, String>,
    ) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::PermissionResult { id, result })
    }
    pub fn unload(self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Unload)
    }
    pub fn cancel(self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Cancel)
    }
}

impl WorkerRuntime {
    #[cfg(any(test, feature = "test-support"))]
    pub fn trace_wire(&mut self, trace: impl Fn(bool, &[u8]) + Send + Sync + 'static) {
        self.trace = Some(Arc::new(trace))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn acting(&mut self, entry: Entry) -> Acting<'_> {
        Acting {
            worker: self,
            entry,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new(
        binary: &Path,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
    ) -> Result<Self> {
        Self::start(binary, Box::new(host), Reporter::default(), true)
    }

    /// Report newly retained ordinary stderr on failure and retirement.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_with_stderr(
        binary: &Path,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        Self::start(binary, Box::new(host), Reporter::new(Box::new(sink)), true)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn historical(
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
    ) -> Result<Self> {
        let binary =
            std::env::var_os("YINZ_STEEL_HISTORY").context("missing retained steel_history")?;
        Self::start(
            Path::new(&binary),
            Box::new(host),
            Reporter::default(),
            false,
        )
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn historical_with_stderr(
        binary: &Path,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        Self::start(binary, Box::new(host), Reporter::new(Box::new(sink)), false)
    }
    #[cfg(any(test, feature = "test-support"))]
    fn start(binary: &Path, host: Host, reporter: Reporter, public: bool) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg(ARG);
        Self::spawn_mode(
            command,
            host,
            reporter,
            public,
            false,
            None,
            None,
            super::compat::Limits::DEFAULT,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            transport::Fixture::Normal,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            None,
        )
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn launch(
        launch: Launch<'_>,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        runner::SteelLaunch::prepare(launch)?.start(cancel, host, sink)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn launch_command(
        mut command: Command,
        native: bool,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        command.arg(ARG);
        Self::launch_exact(command, native, None, cancel, host, sink)
    }

    fn launch_exact(
        command: Command,
        native: bool,
        ordinary: Option<&str>,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let host = Box::new(host);
        let reporter = Reporter::new(Box::new(sink));
        Self::spawn_mode(
            command,
            host,
            reporter,
            true,
            native,
            ordinary,
            Some(cancel),
            super::compat::Limits::DEFAULT,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            transport::Fixture::Normal,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            None,
        )
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn spawn(
        command: Command,
        host: Host,
        private: transport::Fixture,
        startup: Option<&mut tests::native_startup::Launch>,
    ) -> Result<Self> {
        Self::spawn_reporting(command, host, Reporter::default(), false, private, startup)
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn spawn_reporting(
        command: Command,
        host: Host,
        reporter: Reporter,
        public: bool,
        private: transport::Fixture,
        startup: Option<&mut tests::native_startup::Launch>,
    ) -> Result<Self> {
        Self::spawn_mode(
            command,
            host,
            reporter,
            public,
            false,
            None,
            None,
            super::compat::Limits::DEFAULT,
            private,
            startup,
        )
    }

    fn spawn_mode(
        command: Command,
        host: Host,
        reporter: Reporter,
        public: bool,
        native: bool,
        ordinary: Option<&str>,
        cancel: Option<Cancellation>,
        limits: super::compat::Limits,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        private: transport::Fixture,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] mut startup: Option<
            &mut tests::native_startup::Launch,
        >,
    ) -> Result<Self> {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let spawned = transport::Transport::spawn_fixture(
            command,
            private,
            ordinary.is_some(),
            startup.as_deref_mut(),
        );
        #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
        let spawned = transport::Transport::spawn_mode(command, ordinary.is_some());
        let (process, transport) = spawned.map_err(|error| {
            let Some(tag) = ordinary else { return error };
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
        let mut diagnostics = Diagnostics::new(reporter);
        diagnostics.raw = ordinary.is_some();
        let mut runtime = Self {
            #[cfg(any(test, feature = "test-support"))]
            owner: None,
            ordinary: ordinary.is_some(),
            #[cfg(any(test, feature = "test-support"))]
            image: None,
            #[cfg(test)]
            trace: tests::START_TRACE.take(),
            #[cfg(all(not(test), feature = "test-support"))]
            trace: None,
            wire: None,
            binding: None,
            native,
            limits,
            checkpoint: false,
            startup_cancel: None,
            startup_deadline: None,
            #[cfg(any(test, feature = "test-support"))]
            observer: None,
            #[cfg(test)]
            frames: None,
            group: None,
            failed: false,
            process,
            transport,
            diagnostics,
            host,
            #[cfg(test)]
            probe: None,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            pressure: None,
        };
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(launch) = startup.as_deref_mut() {
            launch.receiving(&mut runtime);
        }
        if public {
            runtime.startup_cancel = cancel;
            let started = Instant::now();
            let deadline = started + DEADLINE;
            #[cfg(feature = "test-support")]
            let probe =
                ordinary.and_then(|_| runner::startup_probe(&mut runtime, started, deadline));
            if let Err(error) = runtime.negotiate(deadline, native) {
                let Some(tag) = ordinary else {
                    return Err(error);
                };
                runtime.process.terminate();
                runtime.diagnostics.retire(runtime.transport.stderr(), true);
                #[cfg(feature = "test-support")]
                if let Some(probe) = probe {
                    probe(&runtime);
                }
                let phase = if error.is::<RunnerExit>() {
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
            return Ok(runtime);
        }
        let response = runtime.receive(Instant::now() + DEADLINE);
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(launch) = startup {
            launch.received(&runtime);
        }
        match response? {
            Response::Finished(Finished {
                result: Arm::Ok(Output::Ready),
                output: protocol::Field::Plain(output),
                logs: Logs::Plain(logs),
            }) if output.is_empty() && logs.is_empty() => Ok(runtime),
            Response::Finished(Finished {
                result: Arm::Err(error),
                ..
            }) => bail!(
                "initializing Steel worker: {}",
                EvalError::from(error).into_error()
            ),
            _ => bail!("unexpected Steel worker startup response"),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_server_metadata(&mut self, metadata: crate::ServerMetadata) -> Result<Outcome<()>> {
        self.unit(Operation::Metadata(metadata))
    }

    pub fn interruption_handle(&self) -> InterruptHandle {
        InterruptHandle(InterruptTarget::Process(self.process.clone()))
    }

    #[cfg(test)]
    pub(super) fn process_id(&self) -> u32 {
        self.process.pid()
    }

    pub fn group(&mut self) -> Group<'_> {
        self.group = Some(Charges::default());
        Group(self)
    }

    /// Only the historical endpoint evaluates source outside Initialize.
    #[cfg(any(test, feature = "test-support"))]
    pub fn eval(&mut self, source: &str) -> Result<Outcome<Vec<String>>> {
        self.eval_with_path(source, None)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn eval_with_path(
        &mut self,
        source: &str,
        path: Option<&Path>,
    ) -> Result<Outcome<Vec<String>>> {
        self.eval_request(source, path, None)
            .map(|outcome| outcome.map_result(|result| result.map_err(EvalError::into_error)))
    }

    /// Install the source root once, then evaluate the exact host-scanned entry.
    #[cfg(any(test, feature = "test-support"))]
    pub fn eval_with_source_root(
        &mut self,
        source: &str,
        path: Option<&Path>,
        root: SourceParams,
    ) -> Result<Outcome<Vec<String>, EvalError>> {
        self.eval_request(source, path, Some(Box::new(root)))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn eval_request(
        &mut self,
        source: &str,
        path: Option<&Path>,
        root: Option<Box<SourceParams>>,
    ) -> Result<Outcome<Vec<String>, EvalError>> {
        let source_len = source.len();
        #[cfg(test)]
        let source_len = self
            .probe
            .as_ref()
            .and_then(|p| p.source_len)
            .unwrap_or(source_len);
        if source_len > MAX_SOURCE_BYTES {
            self.diagnostics.offer();
            bail!("Steel source exceeds 8 MiB");
        }
        Ok(self
            .request(Operation::Eval {
                source: source.to_owned(),
                path: path.map(Path::to_owned),
                root,
            })?
            .map(|output| {
                let Output::Eval(eval) = output else {
                    unreachable!("validated Steel Eval")
                };
                eval.values
            }))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn value(&mut self, name: &str) -> Result<Outcome<Value>> {
        Ok(self.call(Operation::Value(name.to_owned()))?.map(value))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn invoke(&mut self, name: &str, arguments: Vec<Value>) -> Result<Outcome<Value>> {
        Ok(self
            .call(Operation::Invoke(name.to_owned(), arguments))?
            .map(value))
    }
}
#[cfg(any(test, feature = "test-support"))]
impl WorkerRuntime {
    /// Seal the evaluated declaration. The host checks the report before discovery.
    pub fn describe(&mut self, configuration: Value) -> Result<Outcome<bool>> {
        self.description(
            Operation::Describe { configuration },
            "reading the Steel pane declaration",
        )
    }

    /// Also used independently when the host has no scan to compare.
    pub fn describe_names(&mut self) -> Result<Outcome<Vec<String>>> {
        self.description(Operation::DescribeNames, "reading Steel worker names")
    }

    // Admit the complete Value first. Even a type diagnostic too large for
    // a frame stays local, alongside the captures from this stage.
    fn description<T: serde::de::DeserializeOwned>(
        &mut self,
        operation: Operation,
        context: &'static str,
    ) -> Result<Outcome<T>> {
        Ok(self
            .call(operation)?
            .map_result(|result| serde_json::from_value(value(result?)).context(context)))
    }
}
impl WorkerRuntime {
    pub fn bind_worker(&mut self, name: String) -> Result<Outcome<LifecycleResult>> {
        if std::mem::take(&mut self.checkpoint) {
            return self.continue_binding();
        }
        if self.wire.is_some() {
            return self.binding.take().context("missing Initialize binding");
        }
        self.lifecycle(Operation::BindWorker(name))
    }
}
#[cfg(any(test, feature = "test-support"))]
impl WorkerRuntime {
    pub fn worker_message(
        &mut self,
        name: String,
        payload: String,
    ) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::WorkerMessage { name, payload })
    }

    pub fn worker_event(&mut self, event: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::WorkerEvent(event))
    }

    pub fn load(
        &mut self,
        configuration: Value,
        initial_render: bool,
    ) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(
            Load {
                configuration,
                initial_render,
            }
            .into(),
        )
    }
    pub fn update(&mut self, event: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Update(event))
    }
    pub fn pipe(&mut self, message: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Pipe(message))
    }
    pub fn palette(&mut self, message: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Palette(message))
    }
    /// Delivers one web request; the guest answers with an `HttpRespond` host command.
    pub fn web(&mut self, request: Value) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Web(request))
    }
    pub fn render(&mut self, rows: usize, columns: usize) -> Result<Outcome<LifecycleResult>> {
        Ok(self
            .call(Operation::Render(rows, columns))?
            .map_result(|result| result.and_then(Output::into_render)))
    }
    pub fn tick(&mut self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Tick)
    }
    pub fn retire_client(&mut self, actor: Actor) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::RetireClient(actor))
    }
    pub fn permission_result(
        &mut self,
        id: String,
        result: Result<PermissionStatus, String>,
    ) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::PermissionResult { id, result })
    }
    pub fn unload(&mut self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Unload)
    }
    pub fn unload_status(&mut self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::UnloadStatus)
    }
    pub fn cancel(&mut self) -> Result<Outcome<LifecycleResult>> {
        self.lifecycle(Operation::Cancel)
    }
    #[cfg(any(test, feature = "test-support"))]
    fn unit(&mut self, operation: Operation) -> Result<Outcome<()>> {
        Ok(self.call(operation)?.map(|_| ()))
    }
}
impl WorkerRuntime {
    fn lifecycle(&mut self, operation: Operation) -> Result<Outcome<LifecycleResult>> {
        let status = matches!(operation, Operation::UnloadStatus);
        Ok(self.request(operation)?.lifecycle(status))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn call(&mut self, operation: Operation) -> Result<Outcome<Output>> {
        Ok(self.request(operation)?.ordinary())
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn observe(&mut self, observer: impl Fn(Observation) -> Instant + Send + Sync + 'static) {
        self.observer = Some(Arc::new(observer));
    }

    fn now(&self) -> Instant {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            return observer(Observation::Now);
        }
        Instant::now()
    }

    fn request(&mut self, operation: Operation) -> Result<Outcome<Output, EvalError>> {
        self.scoped_request(operation, None)
    }

    fn scoped_request(
        &mut self,
        operation: Operation,
        entry: Option<Entry>,
    ) -> Result<Outcome<Output, EvalError>> {
        let now = self.now();
        #[cfg(test)]
        let now = self
            .probe
            .as_ref()
            .and_then(tests::Probe::call_time)
            .unwrap_or(now);
        let deadline = now + DEADLINE;
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.call_deadline(now, deadline);
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            observer(Observation::Budget(now, deadline));
        }
        self.request_before(operation, deadline, entry)
    }

    #[cfg(test)]
    pub(super) fn call_before(
        &mut self,
        operation: Operation,
        deadline: Instant,
    ) -> Result<Outcome<Output>> {
        Ok(self.request_before(operation, deadline, None)?.ordinary())
    }

    fn request_before(
        &mut self,
        operation: Operation,
        deadline: Instant,
        entry: Option<Entry>,
    ) -> Result<Outcome<Output, EvalError>> {
        self.admit_process()?;
        // Encoding failed before any request bytes were sent; the worker is still synchronized.
        let kind = operation.kind();
        let mut charges = self.group.unwrap_or_default();
        let request = if charges.completed {
            Request::Next(operation)
        } else {
            Request::Call(operation)
        };
        let exchange = if let Some(state) = self.wire.clone() {
            #[cfg(test)]
            if let Some(probe) = &mut self.probe {
                probe
                    .stage(&request)
                    .map_err(|e| frame_error(e, Phase::ParentRequest))?;
            }
            #[cfg(any(test, feature = "test-support"))]
            self.observe_stage(&request);
            self.limits.admit(&request)?;

            let id = state.next_id().inspect_err(|_| self.poison())?;
            let call = super::compat::call(
                request,
                entry,
                id,
                state.generation().context("runner has not initialized")?,
            )?;
            return self.submit_call(state, call, deadline, kind, charges);
        } else {
            let frame = self
                .stage(&request)
                .inspect_err(|_| self.diagnostics.offer())
                .map_err(|error| frame_error(error, Phase::ParentRequest))?;
            let prelude = entry
                .map(|entry| entry.encode(&request, frame.len()))
                .transpose()
                .inspect_err(|_| self.diagnostics.offer())?;
            drop(request);
            self.exchange(prelude, frame, deadline, kind, &mut charges)
        };
        self.complete(exchange, charges)
    }

    fn admit_process(&mut self) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Err(error) = self.process.admit(&self.diagnostics) {
            self.failed = true;
            if self.ordinary {
                self.diagnostics.retire(self.transport.stderr(), false);
                return Err(self.retired_error(error));
            }
            self.diagnostics.offer();
            return Err(error);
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
        let acting = call.actor.is_some();
        state.call(&call)?;
        let frame = self.stage_call(call)?;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            observer(Observation::Encoded);
        }
        let exchange = self.public_exchange(state, frame, deadline, kind, &mut charges, acting);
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
        if self.ordinary {
            let details = self.retirement_details(&error);
            error.context(details)
        } else {
            error
        }
    }

    fn complete(
        &mut self,
        exchange: Result<Outcome<Output, EvalError>>,
        charges: Charges,
    ) -> Result<Outcome<Output, EvalError>> {
        match exchange {
            Ok(result) => {
                #[cfg(any(test, feature = "test-support"))]
                if let Some(observer) = &self.observer {
                    observer(Observation::Validated);
                }
                if let Some(group) = &mut self.group {
                    *group = charges;
                }
                if result.result.is_err() {
                    self.diagnostics.offer();
                } else if self.ordinary {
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

    fn exchange(
        &mut self,
        prelude: Option<protocol::Prelude>,
        frame: Vec<u8>,
        mut deadline: Instant,
        kind: ResultKind,
        charges: &mut Charges,
    ) -> Result<Outcome<Output, EvalError>> {
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.exchange(deadline);
        }
        #[cfg(test)]
        if let Some(frames) = &mut self.frames {
            assert_eq!(frame[..4], ((frame.len() - 4) as u32).to_be_bytes());
            frames.push(("call", frame.len() - 4));
        }
        if let Some(header) = &prelude {
            let (x, mut io) = self.split();
            x.send_acting(&mut io, header, &frame, deadline)?;
        } else {
            self.send_frame(&frame, deadline)?;
        }
        drop(frame);
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.call_sent = Some(probe.io);
        }
        loop {
            let response = self.receive(deadline)?;
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
                w.dispatch(&response, self.diagnostics.ordinary());
            }
            let (actor, permission_id, command) = match response {
                Response::BareHostCall(command) => (None, None, command),
                Response::HostCall {
                    actor,
                    permission_id,
                    command,
                } => (actor, permission_id, command),
                Response::Finished(finished) => {
                    return charges.finish(kind, None, finished, prelude.is_some())
                },
                Response::Prefix(result) => {
                    result.validate(kind, true, self.limits.eval)?;
                    anyhow::ensure!(
                        !matches!(result, Arm::Ent(_)) || prelude.is_some(),
                        "unsolicited Steel entry failure"
                    );
                    // No new admission, callback dispatch or deadline between the pair.
                    let Response::Finished(finished) = self.receive(deadline)? else {
                        bail!("expected terminal Steel result reference")
                    };
                    return charges.finish(kind, Some(result), finished, prelude.is_some());
                },
            };
            let started = self.now();
            #[cfg(any(test, feature = "test-support"))]
            if let Some(observer) = &self.observer {
                observer(Observation::HostStart(started));
            }
            let reply =
                (self.host)(actor, permission_id, command).map_err(|error| format!("{error:#}"));
            // The worker is waiting on host I/O, not spending its execution budget.
            let ended = self.now();
            deadline += ended.duration_since(started);
            #[cfg(any(test, feature = "test-support"))]
            if let Some(observer) = &self.observer {
                observer(Observation::HostEnd(ended));
            }
            // Drop the primary reply before encoding the small fallback.
            let primary = self.stage(&Request::HostReply(reply));
            let frame = match primary {
                Err(error @ FrameError::PayloadTooLarge { .. }) => {
                    let error = frame_error(error, Phase::ParentRequest);
                    self.stage(&Request::HostReply(Err(format!(
                        "host reply exceeds worker transport limit: {error:#}"
                    ))))
                },
                result => result,
            }
            .map_err(|error| frame_error(error, Phase::ParentRequest))?;
            self.send_frame(&frame, deadline)?;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn observe_stage(&self, request: &Request) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            let (form, operation) = match request {
                Request::Call(op) => ("Call", Some(op)),
                Request::Next(op) => ("Next", Some(op)),
                Request::HostReply(_) => ("HostReply", None),
            };
            let name = match operation {
                Some(Operation::Describe { .. }) => "Describe",
                Some(Operation::DescribeNames) => "DescribeNames",
                Some(Operation::Invoke(name, _)) if name == "yinz-pane-declared?" => "pane Invoke",
                Some(Operation::Invoke(name, _)) if name == "yinz-worker-names" => "names Invoke",
                Some(Operation::Invoke(name, _)) if name == "yinz-async-enter" => "entry Invoke",
                Some(Operation::Load(_) | Operation::LoadWithRender(_)) => "Load",
                Some(Operation::Unload) => "Unload",
                _ => "other",
            };
            observer(Observation::Stage(form, name));
        }
    }
    fn stage(&mut self, request: &Request) -> std::result::Result<Vec<u8>, FrameError> {
        #[cfg(any(test, feature = "test-support"))]
        self.observe_stage(request);
        #[cfg(test)]
        let result = match &mut self.probe {
            Some(probe) => probe.stage(request),
            None => STEEL_CODEC.encode_json(request),
        };
        #[cfg(not(test))]
        let result = STEEL_CODEC.encode_json(request);
        #[cfg(any(test, feature = "test-support"))]
        if result.is_ok()
            && let Some(observer) = &self.observer
        {
            observer(Observation::Encoded);
        }
        result
    }

    fn split(&mut self) -> (&mut transport::Transport, Session<'_>) {
        (
            &mut self.transport,
            Session {
                process: &self.process,
                #[cfg(any(test, feature = "test-support"))]
                trace: self.trace.as_ref(),
                cancel: self.startup_cancel.as_ref(),
                #[cfg(any(test, feature = "test-support"))]
                observer: self.observer.as_ref(),
                diagnostics: &mut self.diagnostics,
                #[cfg(test)]
                probe: &mut self.probe,
                #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
                pressure: &mut self.pressure,
            },
        )
    }
    fn send_frame(&mut self, frame: &[u8], deadline: Instant) -> Result<()> {
        let (x, mut io) = self.split();
        x.send(&mut io, frame, deadline)
    }
    fn receive(&mut self, deadline: Instant) -> Result<Response> {
        let (x, mut io) = self.split();
        let payload = x.receive(&mut io, deadline)?;
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.decodes += 1;
        }
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
            w.decode(&payload);
        }
        let response = serde_json::from_slice(&payload).context("decode Steel worker response")?;
        #[cfg(test)]
        if let Some(frames) = &mut self.frames {
            let tag = match &response {
                Response::Prefix(_) => "prefix",
                Response::Finished(Finished {
                    result: Arm::Prefixed,
                    ..
                }) => "reference",
                Response::Finished(Finished {
                    result:
                        Arm::CompactErr(_)
                        | Arm::CompactEnt(_)
                        | Arm::Ok(
                            Output::CompactEval(_)
                            | Output::CompactRld0(_)
                            | Output::CompactRld1(_)
                            | Output::CompactValueString(_),
                        ),
                    ..
                }) => "compact",
                Response::Finished(Finished {
                    output: protocol::Field::Compact(_),
                    ..
                }) => "display",
                Response::Finished(_) => "finished",
                _ => "callback",
            };
            frames.push((tag, payload.len()));
        }
        Ok(response)
    }
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn diagnostic(&self) -> String {
        String::from_utf8_lossy(self.diagnostics.ordinary()).into_owned()
    }
}

struct Session<'a, P = Process> {
    #[cfg(any(test, feature = "test-support"))]
    trace: Option<&'a Trace>,
    cancel: Option<&'a Cancellation>,
    process: &'a P,
    #[cfg(any(test, feature = "test-support"))]
    observer: Option<&'a Observer>,
    diagnostics: &'a mut Diagnostics,
    #[cfg(test)]
    probe: &'a mut Option<tests::Probe>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pressure: &'a mut Option<tests::native_scope::Pressure>,
}
impl<P> Session<'_, P> {
    fn diagnostic(&self) -> String {
        String::from_utf8_lossy(self.diagnostics.ordinary()).into_owned()
    }

    fn drain_errors(
        &mut self,
        errors: &mut ChildStderr,
        #[cfg(test)] _output: &mut ChildStdout,
        site: Drain,
    ) -> Result<()> {
        if self.cancel.is_some_and(|tokens| {
            tokens
                .iter()
                .any(|t| t.load(std::sync::atomic::Ordering::Acquire))
        }) {
            if self.diagnostics.raw {
                bail!("runner startup cancelled")
            }
            bail!("Steel worker interrupted during startup")
        }
        let available = if site == Drain::Live {
            0
        } else {
            queued(errors)
        };
        let result = self
            .diagnostics
            .drain(site, available, |buffer, _ordinary| {
                #[cfg(test)]
                if let Some(probe) = self.probe {
                    probe.io.stderr_reads += 1;
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if let Some(w) = &mut probe.watch {
                        return w.diagnostic(site, errors, buffer);
                    }
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if let Some(witness) = &mut probe.diagnostic {
                        return witness.read(site, _output, errors, buffer, _ordinary);
                    }
                }
                errors.read(buffer)
            });
        // The extra post-wait read cannot supersede an observed exit.
        if site == Drain::Status {
            return Ok(());
        }
        if let Some(cause) = self.diagnostics.terminal() {
            let end = if site == Drain::Eof {
                "\nSteel worker stdout EOF"
            } else {
                ""
            };
            bail!("{cause}\nstderr: {}{end}", self.diagnostic());
        }
        result.context("read Steel worker diagnostics")
    }
}
impl Drop for WorkerRuntime {
    fn drop(&mut self) {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(guard) = &self.process.1 {
            guard.mark(Cause::Drop);
        }
        self.process.terminate();
        self.diagnostics.retire(self.transport.stderr(), true);
    }
}

#[cfg(test)]
#[path = "../unit/worker_transport.rs"]
pub(super) mod tests;
