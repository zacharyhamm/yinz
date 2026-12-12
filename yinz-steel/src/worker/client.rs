use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use yinz_plugin_protocol::frame::{FrameError, HEADER_LEN};

use super::{
    diagnostics::{queued, Diagnostics, Drain},
    protocol::{frame_error, Operation, Output, Phase, Request, Response, STEEL_CODEC},
    ARG, DEADLINE,
};
use crate::{EvalOutput, InterruptHandle, InterruptTarget, MAX_SOURCE_BYTES};

type Host = Box<dyn FnMut(Value) -> Result<Value> + Send>;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
use tests::native_wait::{Cause, Guard};

pub(crate) struct Process(
    Mutex<Child>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] Option<Arc<Guard>>,
);

impl Process {
    pub(crate) fn terminate(&self) {
        let mut child = self.0.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let cause = self
            .1
            .as_ref()
            .map_or(Cause::Terminate, |guard| guard.cause());
        let initial = self.try_wait(
            &mut child,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            cause,
        );
        if !matches!(initial, Ok(Some(_))) {
            let selector = -(child.id() as libc::pid_t);
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            let signal = self
                .1
                .as_ref()
                .is_none_or(|guard| guard.permit(&child) && !guard.suppress());
            #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
            let signal = true;
            if signal {
                // The unreaped leader keeps this process-group ID from being reused.
                let _group = unsafe { libc::kill(selector, libc::SIGKILL) };
                let _direct = child.kill();
                #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
                if let Some(guard) = &self.1 {
                    guard.signals(selector, _group, &_direct);
                }
            }
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if !signal
                && matches!(initial, Ok(None))
                && let Some(guard) = &self.1
            {
                guard.failed_startup(&mut child);
            }
            let mut wait = || child.wait().map(Some);
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let Some(guard) = &self.1 {
                let _ = guard.observe(cause, 0, wait);
                return;
            }
            let _ = wait();
        }
    }

    fn try_wait(
        &self,
        child: &mut Child,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] cause: Cause,
    ) -> io::Result<Option<std::process::ExitStatus>> {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(guard) = &self.1 {
            return guard.observe(cause, libc::WNOHANG, || child.try_wait());
        }
        child.try_wait()
    }

    fn status(&self) -> Result<Option<std::process::ExitStatus>> {
        let mut child = self
            .0
            .lock()
            .map_err(|_| anyhow!("Steel worker process lock poisoned"))?;
        self.try_wait(
            &mut child,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            Cause::Status,
        )
        .context("check Steel worker exit")
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(guard) = &self.1
            && guard.startup
        {
            guard.mark(Cause::Drop);
        }
        self.terminate();
    }
}

pub struct WorkerRuntime {
    process: Arc<Process>,
    input: ChildStdin,
    output: ChildStdout,
    errors: ChildStderr,
    received: Vec<u8>,
    diagnostics: Diagnostics,
    host: Host,
    sources: Option<crate::modules::SourceRoot>,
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
            false,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            None,
        )
    }

    fn spawn(
        mut command: Command,
        host: Host,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] private: bool,
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))] mut startup: Option<
            &mut tests::native_startup::Launch,
        >,
    ) -> Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let child = match startup.as_deref_mut() {
            Some(launch) => launch.spawn(&mut command),
            None => command.process_group(0).spawn(),
        };
        #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
        let child = command.process_group(0).spawn();
        let child = child.context("spawn Steel worker")?;
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let guard = private.then(|| Arc::new(Guard::new(child.id(), startup.is_some())));
        let process = Arc::new(Process(
            Mutex::new(child),
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            guard,
        ));
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if let Some(launch) = startup.as_deref_mut() {
            launch.owned(&process)?;
        }
        let (input, output, errors) = {
            let mut child = process
                .0
                .lock()
                .map_err(|_| anyhow!("Steel worker process lock poisoned"))?;
            (
                child.stdin.take().context("Steel worker stdin")?,
                child.stdout.take().context("Steel worker stdout")?,
                child.stderr.take().context("Steel worker stderr")?,
            )
        };
        nonblocking(&input)?;
        nonblocking(&output)?;
        nonblocking(&errors)?;
        let mut runtime = Self {
            process,
            input,
            output,
            errors,
            received: Vec::new(),
            diagnostics: Diagnostics::default(),
            host,
            sources: None,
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
            Response::Finished(Err(error)) => bail!("initializing Steel worker: {error}"),
            _ => bail!("unexpected Steel worker startup response"),
        }
    }

    pub fn set_server_metadata(&mut self, metadata: crate::ServerMetadata) -> Result<()> {
        self.unit(Operation::Metadata(metadata))
    }

    pub fn interruption_handle(&self) -> InterruptHandle {
        InterruptHandle(InterruptTarget::Process(self.process.clone()))
    }

    pub fn set_source_root(&mut self, root: crate::modules::SourceRoot) {
        self.sources = Some(root);
    }

    #[cfg(test)]
    pub(super) fn process_id(&self) -> u32 {
        self.process.0.lock().unwrap().id()
    }

    pub fn eval(&mut self, source: &str) -> Result<EvalOutput> {
        self.eval_with_path(source, None)
    }

    pub fn eval_with_path(&mut self, source: &str, path: Option<&Path>) -> Result<EvalOutput> {
        anyhow::ensure!(
            source.len() <= MAX_SOURCE_BYTES,
            "Steel source exceeds 8 MiB"
        );
        let origin = self
            .sources
            .as_mut()
            .map(|root| {
                root.begin(source.len())?;
                Ok::<_, anyhow::Error>(root.entry_id().to_owned())
            })
            .transpose()?;
        match self.call(Operation::Eval {
            source: source.to_owned(),
            path: path.map(Path::to_owned),
            origin,
        })? {
            Output::Eval(result) => Ok(result),
            _ => bail!("unexpected Steel evaluation response"),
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

    pub fn load(&mut self, configuration: Value) -> Result<()> {
        self.unit(Operation::Load(configuration))
    }
    pub fn update(&mut self, event: Value) -> Result<bool> {
        self.changed(Operation::Update(event))
    }
    pub fn pipe(&mut self, message: Value) -> Result<bool> {
        self.changed(Operation::Pipe(message))
    }
    pub fn palette(&mut self, message: Value) -> Result<bool> {
        self.changed(Operation::Palette(message))
    }
    /// Delivers one web request; the guest answers with an `HttpRespond` host command.
    pub fn web(&mut self, request: Value) -> Result<bool> {
        self.changed(Operation::Web(request))
    }
    pub fn render(&mut self, rows: usize, columns: usize) -> Result<String> {
        self.text(Operation::Render(rows, columns))
    }
    pub fn unload(&mut self) -> Result<()> {
        self.unit(Operation::Unload)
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
    fn changed(&mut self, operation: Operation) -> Result<bool> {
        match self.call(operation)? {
            Output::Changed(changed) => Ok(changed),
            _ => bail!("unexpected Steel event response"),
        }
    }
    fn text(&mut self, operation: Operation) -> Result<String> {
        match self.call(operation)? {
            Output::Text(text) => Ok(text),
            _ => bail!("unexpected Steel output response"),
        }
    }

    fn call(&mut self, operation: Operation) -> Result<Output> {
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
        self.call_before(operation, deadline)
    }

    pub(super) fn call_before(
        &mut self,
        operation: Operation,
        deadline: Instant,
    ) -> Result<Output> {
        // Encoding failed before any request bytes were sent; the worker is still synchronized.
        let frame = self
            .stage(&Request::Call(operation))
            .map_err(|error| frame_error(error, Phase::ParentRequest))?;
        match self.exchange(frame, deadline) {
            Ok(result) => result.map_err(|error| anyhow!(error)),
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
    ) -> Result<std::result::Result<Output, String>> {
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
            match self.receive(deadline)? {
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
                Response::SourceRequest { origin, specifier } => {
                    let source = self
                        .sources
                        .as_mut()
                        .context("Steel plugin has no source root")
                        .and_then(|root| root.load(&origin, &specifier))
                        .map_err(|error| format!("{error:#}"));
                    self.send(&Request::SourceReply(source), deadline)?;
                },
                Response::ResolverRequest(specifier) => {
                    let location = self
                        .sources
                        .as_ref()
                        .context("Steel plugin has no source root")
                        .and_then(|root| match specifier {
                            Some(path) => root.resolve(&path),
                            None => root.location(),
                        })
                        .map_err(|error| format!("{error:#}"));
                    self.send(&Request::ResolverReply(location), deadline)?;
                },
            }
        }
    }

    fn send(&mut self, request: &Request, deadline: Instant) -> Result<()> {
        let frame = self
            .stage(request)
            .map_err(|error| frame_error(error, Phase::ParentRequest))?;
        self.send_frame(&frame, deadline)
    }

    fn stage(&mut self, request: &Request) -> std::result::Result<Vec<u8>, FrameError> {
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            return probe.stage(request);
        }
        STEEL_CODEC.encode_json(request)
    }

    fn send_frame(&mut self, frame: &[u8], deadline: Instant) -> Result<()> {
        let mut remaining = frame;
        while !remaining.is_empty() {
            #[cfg(test)]
            if let Some(probe) = &mut self.probe {
                probe.send_check(deadline);
            }
            self.check_alive(deadline)?;
            let written = self.input.write(remaining);
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let Some(pressure) = &mut self.pressure {
                pressure.write(self.input.as_raw_fd(), remaining.len(), &written);
            }
            #[cfg(test)]
            if let Some(probe) = &mut self.probe {
                probe.write(remaining, &written);
            }
            match written {
                Ok(0) => bail!("Steel worker closed input"),
                Ok(count) => remaining = &remaining[count..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.poll(deadline, true)?
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("write Steel worker request"),
            }
            self.drain_errors(Drain::Live)?;
        }
        Ok(())
    }

    fn receive(&mut self, deadline: Instant) -> Result<Response> {
        loop {
            if let Some(&header) = self.received.first_chunk::<HEADER_LEN>() {
                let size = match STEEL_CODEC.decode_header(header) {
                    Ok(size) => size,
                    Err(error) => {
                        self.process.terminate();
                        return Err(frame_error(error, Phase::ParentResponse));
                    },
                };
                #[cfg(test)]
                if let Some(probe) = &mut self.probe {
                    probe.receive_size = Some(size);
                }
                let frame_len = size.frame_len();
                if self.received.len() >= frame_len {
                    #[cfg(test)]
                    if let Some(probe) = &mut self.probe {
                        probe.decodes += 1;
                    }
                    let response = serde_json::from_slice(&self.received[HEADER_LEN..frame_len])
                        .context("decode Steel worker response");
                    self.received.drain(..frame_len);
                    return response;
                }
            }
            let mut buffer = [0; 8192];
            let read = self.output.read(&mut buffer);
            #[cfg(test)]
            if let Some(probe) = &mut self.probe {
                probe.read(&read);
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let Some(witness) = &mut probe.diagnostic {
                    witness.stdout(&read, &self.errors, self.diagnostics.ordinary());
                }
            }
            match read {
                Ok(0) => {
                    self.drain_errors(Drain::Eof)?;
                    bail!("Steel worker exited: {}", self.diagnostic());
                },
                Ok(count) => {
                    #[cfg(test)]
                    if let Some(probe) = &mut self.probe {
                        probe.body_appends += 1;
                    }
                    self.received.extend_from_slice(&buffer[..count]);
                },
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.check_alive(deadline)?;
                    self.poll(deadline, false)?;
                    #[cfg(test)]
                    if let Some(probe) = &mut self.probe {
                        probe.after_receive_poll()?;
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("read Steel worker response"),
            }
            self.drain_errors(Drain::Live)?;
            if Instant::now() >= deadline {
                #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
                if let Some(guard) = &self.process.1 {
                    guard.mark(Cause::Deadline);
                }
                self.process.terminate();
                bail!("Steel worker exceeded 30 second deadline");
            }
        }
    }

    fn check_alive(&mut self, deadline: Instant) -> Result<()> {
        self.drain_errors(Drain::Live)?;
        if Instant::now() >= deadline {
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            if let Some(guard) = &self.process.1 {
                guard.mark(Cause::Deadline);
            }
            self.process.terminate();
            bail!("Steel worker exceeded 30 second deadline");
        }
        if let Some(status) = self.process.status()? {
            // A final write can land between the last empty read and try_wait.
            self.drain_errors(Drain::Status)?;
            if let Some(cause) = self.diagnostics.terminal() {
                bail!(
                    "{cause}\nstderr: {}\nSteel worker exited with {status}",
                    self.diagnostic()
                );
            }
            bail!("Steel worker exited with {status}: {}", self.diagnostic());
        }
        Ok(())
    }

    fn diagnostic(&self) -> String {
        String::from_utf8_lossy(self.diagnostics.ordinary()).into_owned()
    }

    fn drain_errors(&mut self, site: Drain) -> Result<()> {
        let available = if site == Drain::Live {
            0
        } else {
            queued(&self.errors)
        };
        let result = self
            .diagnostics
            .drain(site, available, |buffer, _ordinary| {
                #[cfg(test)]
                if let Some(probe) = &mut self.probe {
                    probe.io.stderr_reads += 1;
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if let Some(witness) = &mut probe.diagnostic {
                        return witness.read(
                            site,
                            &mut self.output,
                            &mut self.errors,
                            buffer,
                            _ordinary,
                        );
                    }
                }
                self.errors.read(buffer)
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

    fn poll(&mut self, deadline: Instant, writing: bool) -> Result<()> {
        let mut descriptors = [
            libc::pollfd {
                fd: if writing { self.input.as_raw_fd() } else { -1 },
                events: libc::POLLOUT,
                revents: 0,
            },
            libc::pollfd {
                fd: self.output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.errors.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(10));
        let timeout = wait.as_millis() as libc::c_int;
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let started = Instant::now();
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                timeout,
            )
        };
        let error = (result < 0).then(io::Error::last_os_error);
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        if writing && let Some(pressure) = &mut self.pressure {
            pressure.poll(&descriptors, timeout, result, started, deadline);
        }
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.poll(&descriptors, timeout, result);
        }
        if let Some(error) = error
            && error.kind() != io::ErrorKind::Interrupted
        {
            return Err(error).context("poll Steel worker pipes");
        }
        Ok(())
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

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error()).context("set Steel worker pipe nonblocking");
    }
    Ok(())
}

#[cfg(test)]
#[path = "../unit/worker_transport.rs"]
mod tests;
