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
use yinz_types::data::PermissionStatus;

use super::{
    diagnostics::{queued, Diagnostics, Drain},
    protocol::{
        frame_error, FinishedError, Load, Operation, Output, Phase, Request, Response,
        SourceParams, STEEL_CODEC,
    },
    Actor, LifecycleResult, ARG, DEADLINE,
};
use crate::{EvalOutput, InterruptHandle, InterruptTarget, MAX_SOURCE_BYTES};

type Host = Box<dyn FnMut(Value) -> Result<Value> + Send>;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
use tests::native_wait::{Cause, Guard};

#[derive(Debug)]
pub enum EvalError {
    Setup(anyhow::Error),
    Evaluation(anyhow::Error),
}

impl EvalError {
    fn into_error(self) -> anyhow::Error {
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

pub struct WorkerRuntime {
    process: Arc<Process>,
    transport: transport::Transport,

    diagnostics: Diagnostics,
    host: Host,
    #[cfg(test)]
    probe: Option<tests::Probe>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pressure: Option<tests::native_scope::Pressure>,
}

impl WorkerRuntime {
    pub fn new(
        binary: &Path,
        host: impl FnMut(Value) -> Result<Value> + Send + 'static,
    ) -> Result<Self> {
        let mut command = Command::new(binary);
        command.arg(ARG);
        Self::spawn(
            command,
            Box::new(host),
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            transport::Fixture::Normal,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            None,
        )
    }

    fn spawn(
        command: Command,
        host: Host,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        private: transport::Fixture,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] mut startup: Option<
            &mut tests::native_startup::Launch,
        >,
    ) -> Result<Self> {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let (process, transport) =
            transport::Transport::spawn_fixture(command, private, startup.as_deref_mut())?;
        #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
        let (process, transport) = transport::Transport::spawn(command)?;
        let mut runtime = Self {
            process,
            transport,
            diagnostics: Diagnostics::default(),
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
        let response = runtime.receive(Instant::now() + DEADLINE);
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(launch) = startup {
            launch.received(&runtime);
        }
        match response? {
            Response::Finished(Ok(Output::Ready)) => Ok(runtime),
            Response::Finished(Err(error)) => bail!(
                "initializing Steel worker: {}",
                EvalError::from(error).into_error()
            ),
            _ => bail!("unexpected Steel worker startup response"),
        }
    }

    pub fn set_server_metadata(&mut self, metadata: crate::ServerMetadata) -> Result<()> {
        self.unit(Operation::Metadata(metadata))
    }

    pub fn interruption_handle(&self) -> InterruptHandle {
        InterruptHandle(InterruptTarget::Process(self.process.clone()))
    }

    #[cfg(test)]
    pub(super) fn process_id(&self) -> u32 {
        self.process.pid()
    }

    pub fn eval(&mut self, source: &str) -> Result<EvalOutput> {
        self.eval_with_path(source, None)
    }

    pub fn eval_with_path(&mut self, source: &str, path: Option<&Path>) -> Result<EvalOutput> {
        self.eval_request(source, path, None)
            .map_err(EvalError::into_error)
    }

    /// Install the source root once, then evaluate the exact host-scanned entry.
    pub fn eval_with_source_root(
        &mut self,
        source: &str,
        path: Option<&Path>,
        root: SourceParams,
    ) -> Result<EvalOutput, EvalError> {
        self.eval_request(source, path, Some(Box::new(root)))
    }

    fn eval_request(
        &mut self,
        source: &str,
        path: Option<&Path>,
        root: Option<Box<SourceParams>>,
    ) -> Result<EvalOutput, EvalError> {
        if source.len() > MAX_SOURCE_BYTES {
            return Err(EvalError::Evaluation(anyhow!("Steel source exceeds 8 MiB")));
        }
        match self.call_typed(Operation::Eval {
            source: source.to_owned(),
            path: path.map(Path::to_owned),
            root,
        })? {
            Output::Eval(result) => Ok(result),
            _ => Err(EvalError::Evaluation(anyhow!(
                "unexpected Steel evaluation response"
            ))),
        }
    }

    pub fn value(&mut self, name: &str) -> Result<Value> {
        match self.call(Operation::Value(name.to_owned()))? {
            Output::Value(value) => Ok(value),
            _ => bail!("unexpected Steel value response"),
        }
    }

    pub fn invoke(&mut self, name: &str, arguments: Vec<Value>) -> Result<Value> {
        match self.call(Operation::Invoke(name.to_owned(), arguments))? {
            Output::Value(value) => Ok(value),
            _ => bail!("unexpected Steel invocation response"),
        }
    }

    pub fn load(&mut self, configuration: Value, initial_render: bool) -> Result<LifecycleResult> {
        self.lifecycle(
            Load {
                configuration,
                initial_render,
            }
            .into(),
        )
    }
    pub fn update(&mut self, event: Value) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Update(event))
    }
    pub fn pipe(&mut self, message: Value) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Pipe(message))
    }
    pub fn palette(&mut self, message: Value) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Palette(message))
    }
    /// Delivers one web request; the guest answers with an `HttpRespond` host command.
    pub fn web(&mut self, request: Value) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Web(request))
    }
    pub fn render(&mut self, rows: usize, columns: usize) -> Result<LifecycleResult> {
        self.call(Operation::Render(rows, columns))?.into_render()
    }
    pub fn tick(&mut self) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Tick)
    }
    pub fn retire_client(&mut self, actor: Actor) -> Result<LifecycleResult> {
        self.lifecycle(Operation::RetireClient(actor))
    }
    pub fn permission_result(
        &mut self,
        id: String,
        result: Result<PermissionStatus, String>,
    ) -> Result<LifecycleResult> {
        self.lifecycle(Operation::PermissionResult { id, result })
    }
    pub fn unload(&mut self) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Unload)
    }
    pub fn unload_status(&mut self) -> Result<LifecycleResult> {
        self.lifecycle(Operation::UnloadStatus)
    }
    pub fn cancel(&mut self) -> Result<LifecycleResult> {
        self.lifecycle(Operation::Cancel)
    }
    pub fn take_output(&mut self) -> Result<String> {
        self.text(Operation::Output)
    }
    pub fn take_logs(&mut self) -> Result<String> {
        self.text(Operation::Logs)
    }

    fn unit(&mut self, operation: Operation) -> Result<()> {
        match self.call(operation)? {
            Output::Unit => Ok(()),
            _ => bail!("unexpected Steel lifecycle response"),
        }
    }
    fn lifecycle(&mut self, operation: Operation) -> Result<LifecycleResult> {
        let status = matches!(operation, Operation::UnloadStatus);
        self.call(operation)?.into_lifecycle(status)
    }
    fn text(&mut self, operation: Operation) -> Result<String> {
        match self.call(operation)? {
            Output::Text(text) => Ok(text),
            _ => bail!("unexpected Steel output response"),
        }
    }

    fn call(&mut self, operation: Operation) -> Result<Output> {
        self.call_typed(operation).map_err(EvalError::into_error)
    }

    fn call_typed(&mut self, operation: Operation) -> Result<Output, EvalError> {
        let now = Instant::now();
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
        self.dispatch_before(operation, deadline)
            .map_err(EvalError::Evaluation)?
            .map_err(EvalError::from)
    }

    #[cfg(test)]
    pub(super) fn call_before(
        &mut self,
        operation: Operation,
        deadline: Instant,
    ) -> Result<Output> {
        self.dispatch_before(operation, deadline)?
            .map_err(|error| EvalError::from(error).into_error())
    }

    fn dispatch_before(
        &mut self,
        operation: Operation,
        deadline: Instant,
    ) -> Result<Result<Output, FinishedError>> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.process.admit(&self.diagnostics)?;
        // Encoding failed before any request bytes were sent; the worker is still synchronized.
        let frame = self
            .stage(&Request::Call(operation))
            .map_err(|error| frame_error(error, Phase::ParentRequest))?;
        match self.exchange(frame, deadline) {
            Ok(result) => Ok(result),
            Err(error) => {
                self.process.terminate();
                Err(error)
            },
        }
    }

    fn exchange(
        &mut self,
        frame: Vec<u8>,
        mut deadline: Instant,
    ) -> Result<Result<Output, FinishedError>> {
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.exchange(deadline);
        }
        self.send_frame(&frame, deadline)?;
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.call_sent = Some(probe.io);
        }
        loop {
            let response = self.receive(deadline)?;
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
                w.dispatch(&response);
            }
            match response {
                Response::Finished(result) => return Ok(result),
                Response::HostCall(command) => {
                    let started = Instant::now();
                    let reply = (self.host)(command).map_err(|error| format!("{error:#}"));
                    // The worker is waiting on host I/O, not spending its execution budget.
                    deadline += started.elapsed();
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
                },
            }
        }
    }

    fn stage(&mut self, request: &Request) -> std::result::Result<Vec<u8>, FrameError> {
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            return probe.stage(request);
        }
        STEEL_CODEC.encode_json(request)
    }

    fn split(&mut self) -> (&mut transport::Transport, Session<'_>) {
        (
            &mut self.transport,
            Session {
                process: &self.process,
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
        serde_json::from_slice(&payload).context("decode Steel worker response")
    }
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn diagnostic(&self) -> String {
        String::from_utf8_lossy(self.diagnostics.ordinary()).into_owned()
    }
}

struct Session<'a, P = Process> {
    process: &'a P,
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
    }
}

#[cfg(test)]
#[path = "../unit/worker_transport.rs"]
mod tests;
