use super::*;
use yinz_plugin_protocol::{
    exchange::{
        AttachedError, AttachedExchange, DiagnosticPipe, FrameExchange, RetirementHandle,
        SteelHooks,
    },
    supervisor::{PipeOperation, PipeStream, SetupError},
};

pub(crate) struct Process(
    pub(super) RetirementHandle,
    #[cfg(test)] pub(super) Option<Arc<Guard>>,
);
impl Process {
    pub(crate) fn stopped(&self) -> bool {
        self.0.stopped()
    }
    pub(super) fn admit(&self, diagnostics: &Diagnostics) -> Result<()> {
        if !self.0.stopped() {
            return Ok(());
        }
        if diagnostics.raw {
            bail!("runner interrupted")
        }
        let (ordinary, terminal) = diagnostics.admission();
        let stderr = String::from_utf8_lossy(&ordinary);
        if let Some(cause) = terminal {
            bail!("{cause}\nstderr: {stderr}");
        }
        if let Some(status) = self.0.reaped_status() {
            bail!("Steel worker exited with {status}: {stderr}");
        }
        bail!("Steel worker interrupted")
    }
    pub(super) fn reaped_status(&self) -> Option<std::process::ExitStatus> {
        self.0.reaped_status()
    }
    pub(crate) fn terminate(&self) {
        let _ = self.0.retire();
    }
    #[cfg(test)]
    pub(super) fn pid(&self) -> u32 {
        self.0.inspect(|child| child.id())
    }
    #[cfg(test)]
    pub(super) fn status(&self) -> Result<Option<std::process::ExitStatus>> {
        self.0.running().context("check Steel worker exit")
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(guard) = &self.1
            && guard.startup
        {
            guard.mark(Cause::Drop);
        }
        self.terminate();
    }
}

fn setup_error(error: SetupError) -> anyhow::Error {
    match error {
        SetupError::Spawn(e) => anyhow::Error::new(e).context("spawn Steel worker"),
        SetupError::Pipe(e) if e.stage.operation == PipeOperation::Take => {
            anyhow!(match e.stage.stream {
                PipeStream::Stdin => "Steel worker stdin",
                PipeStream::Stdout => "Steel worker stdout",
                PipeStream::Stderr => "Steel worker stderr",
            })
        },
        SetupError::Pipe(e) => {
            anyhow::Error::new(e.source).context("set Steel worker pipe nonblocking")
        },
    }
}

pub(super) struct Transport(pub(super) AttachedExchange);
impl Transport {
    pub(super) fn stderr(&mut self) -> &mut ChildStderr {
        self.0.diagnostics().stderr
    }

    pub(super) fn spawn_mode(command: Command, ordinary: bool) -> Result<(Arc<Process>, Self)> {
        let exchange =
            FrameExchange::spawn_steel_compatible(command, STEEL_CODEC).map_err(|error| {
                if !ordinary {
                    return setup_error(error);
                }
                match error {
                    SetupError::Spawn(e) => anyhow::Error::new(e),
                    SetupError::Pipe(e) => anyhow::Error::new(e.source)
                        .context(format!("runner pipe setup {:?}", e.stage)),
                }
            })?;
        Self::attach(
            exchange,
            ordinary,
            #[cfg(test)]
            None,
        )
    }
    fn attach(
        exchange: FrameExchange,
        ordinary: bool,
        #[cfg(test)] guard: Option<Arc<Guard>>,
    ) -> Result<(Arc<Process>, Self)> {
        let (exchange, handle) = exchange.attach().map_err(|_| {
            anyhow!(if ordinary {
                "expected a fresh runner exchange"
            } else {
                "expected a fresh Steel worker exchange"
            })
        })?;
        Ok((
            Arc::new(Process(
                handle,
                #[cfg(test)]
                guard,
            )),
            Self(exchange),
        ))
    }

    pub(super) fn send_native(
        &mut self,
        io: &mut Session<'_>,
        header: &[u8; 20],
        actor: Option<&[u8; 25]>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let result = self.0.send_native(header, actor, &frame[4..], deadline, io);
        self.finish(io, result)
    }
    pub(super) fn receive_native(
        &mut self,
        io: &mut Session<'_>,
        deadline: Instant,
    ) -> Result<(Option<[u8; 20]>, Vec<u8>)> {
        let result = self.0.receive_native(deadline, io);
        self.finish(io, result)
    }
    pub(super) fn boundary(&mut self, io: &mut Session<'_>, deadline: Instant) -> Result<()> {
        let result = self.0.boundary(deadline, io);
        self.finish(io, result)
    }
    pub(super) fn send(
        &mut self,
        io: &mut Session<'_>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let result = self.0.send(&frame[HEADER_LEN..], deadline, io);
        self.finish(io, result)
    }
    pub(super) fn send_forbidden_reply(
        &mut self,
        io: &mut Session<'_>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let result = self
            .0
            .send_forbidden_reply(&frame[HEADER_LEN..], deadline, io);
        self.finish(io, result)
    }

    pub(super) fn send_acting(
        &mut self,
        io: &mut Session<'_>,
        prelude: &[u8; 25],
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let result = self
            .0
            .send_acting(prelude, &frame[HEADER_LEN..], deadline, io);
        self.finish(io, result)
    }

    pub(super) fn receive(&mut self, io: &mut Session<'_>, deadline: Instant) -> Result<Vec<u8>> {
        let result = self.0.receive(deadline, io);
        self.finish(io, result)
    }

    fn finish<T>(&mut self, io: &mut Session<'_>, result: Result<T, AttachedError>) -> Result<T> {
        use AttachedError::*;
        if io.diagnostics.raw {
            return match result {
                Ok(value) => Ok(value),
                Err(Diagnostic(e)) => Err(e),
                Err(Eof) => Err(RunnerExit::Eof.into()),
                Err(Exited(status)) => Err(RunnerExit::Status(status).into()),
                Err(Closed) => bail!("runner closed input"),
                Err(Interrupted) => bail!("runner interrupted"),
                Err(Deadline) => {
                    io.process.terminate();
                    bail!("runner exceeded 30 second deadline")
                },
                Err(Frame(FrameError::Write(e))) => Err(e).context("write runner request"),
                Err(Frame(e)) => Err(e).context("runner frame"),
                Err(Poll(e)) => Err(e).context("poll runner pipes"),
                Err(Status(e)) => Err(e).context("check runner exit"),
                Err(Poisoned) => bail!("runner process lock poisoned"),
            };
        }
        match result {
            Ok(value) => Ok(value),
            Err(Diagnostic(e)) => Err(e),
            Err(Frame(FrameError::ReadHeader(e) | FrameError::ReadBody(e))) => {
                Err(e).context("read Steel worker response")
            },
            Err(Frame(FrameError::Write(e))) => Err(e).context("write Steel worker request"),
            Err(Frame(e)) => {
                io.process.terminate();
                Err(frame_error(e, Phase::ParentResponse))
            },
            Err(Poll(e)) => Err(e).context("poll Steel worker pipes"),
            Err(Status(e)) => Err(e).context("check Steel worker exit"),
            Err(Poisoned) => bail!("Steel worker process lock poisoned"),
            Err(Closed) => bail!("Steel worker closed input"),
            Err(Interrupted) => bail!("Steel worker interrupted"),
            Err(Deadline) => {
                #[cfg(test)]
                if let Some(guard) = &io.process.1 {
                    guard.mark(Cause::Deadline);
                }
                io.process.terminate();
                bail!("Steel worker exceeded 30 second deadline")
            },
            Err(Eof) => {
                io.drain(self.0.diagnostics(), Drain::Eof)?;
                bail!("Steel worker exited: {}", io.diagnostic())
            },
            Err(Exited(status)) => {
                io.drain(self.0.diagnostics(), Drain::Status)?;
                if let Some(cause) = io.diagnostics.terminal() {
                    bail!(
                        "{cause}\nstderr: {}\nSteel worker exited with {status}",
                        io.diagnostic()
                    );
                }
                bail!("Steel worker exited with {status}: {}", io.diagnostic())
            },
        }
    }
}

impl Session<'_> {
    fn drain(&mut self, pipe: DiagnosticPipe<'_>, site: Drain) -> Result<()> {
        self.drain_errors(
            pipe.stderr,
            #[cfg(test)]
            pipe.stdout,
            site,
        )
    }
}

impl SteelHooks for Session<'_> {
    fn live(&mut self, pipe: DiagnosticPipe<'_>) -> Result<()> {
        self.drain(pipe, Drain::Live)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn now(&self) -> Instant {
        if let Some(observer) = self.observer {
            return observer(Observation::Now);
        }
        #[cfg(test)]
        if let Some(now) = self
            .probe
            .as_ref()
            .and_then(|p| p.watch.as_ref())
            .and_then(|w| w.now)
        {
            return now;
        }
        Instant::now()
    }
    #[cfg(test)]
    fn write_limit(&self) -> usize {
        if self.probe.as_ref().is_some_and(|p| p.short_write) {
            1
        } else {
            usize::MAX
        }
    }
    #[cfg(test)]
    fn fault(&mut self, stream: Option<PipeStream>) -> std::io::Result<()> {
        if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
            w.before(stream)?;
        }
        Ok(())
    }
    #[cfg(test)]
    fn reserve(
        &mut self,
        len: usize,
        n: usize,
        cap: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
            w.reserve(len, n, cap)?;
        }
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    fn observe(&mut self, event: Transfer<'_>) -> Result<()> {
        if let Some(trace) = self.trace {
            match &event {
                Transfer::Write(_, bytes, Ok(n)) => trace(true, &bytes[..*n]),
                Transfer::Retained(bytes, ..) => trace(false, bytes),
                _ => {},
            }
        }
        if let Some(observer) = self.observer {
            let observation = match &event {
                Transfer::Send(d) => Some(Observation::Send(*d)),
                Transfer::Receive(d) => Some(Observation::Receive(*d)),
                Transfer::Time(now, d) => Some(Observation::Time(*now, *d)),
                Transfer::Read(_, Ok(n), _) if *n > 0 => Some(Observation::Read),
                Transfer::Read(_, Err(e), _) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    Some(Observation::Blocked)
                },
                _ => None,
            };
            if let Some(observation) = observation {
                observer(observation);
            }
        }
        #[cfg(test)]
        if let Some(w) = self.probe.as_mut().and_then(|p| p.watch.as_mut()) {
            w.observe(&event);
        }
        #[cfg(test)]
        match event {
            Transfer::Send(deadline) => {
                if let Some(p) = self.probe {
                    p.send_check(deadline);
                }
            },
            Transfer::Write(fd, bytes, result) => {
                if let Some(p) = self.pressure {
                    p.write(fd, bytes.len(), result);
                }
                if let Some(p) = self.probe {
                    p.write(bytes, result);
                }
            },
            Transfer::Read(_, result, stderr) => {
                if let Some(p) = self.probe {
                    p.read(result);
                    if let Some(witness) = &mut p.diagnostic {
                        witness.stdout(result, stderr, self.diagnostics.ordinary());
                    }
                }
            },
            Transfer::Retained(..) => {
                if let Some(p) = self.probe {
                    p.body_appends += 1;
                }
            },
            Transfer::Header(size) => {
                if let Some(p) = self.probe {
                    p.receive_size = Some(size);
                }
            },
            Transfer::Poll(writing, fds, timeout, result, start, deadline) => {
                if writing && let Some(p) = self.pressure {
                    p.poll(fds, timeout, result, start, deadline);
                }
                if let Some(p) = self.probe {
                    p.poll(fds, timeout, result);
                    if !writing {
                        p.after_receive_poll()?;
                    }
                }
            },
            _ => {},
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
use yinz_plugin_protocol::exchange::Transfer;
#[cfg(test)]
pub(super) enum Fixture {
    Normal,
    Guarded,
    Observed(Arc<tests::adapter::Peer>),
}

#[cfg(test)]
impl Transport {
    pub(super) fn spawn_fixture(
        command: Command,
        fixture: Fixture,
        ordinary: bool,
        mut startup: Option<&mut tests::native_startup::Launch>,
    ) -> Result<(Arc<Process>, Self)> {
        use std::os::unix::process::CommandExt;
        if matches!(fixture, Fixture::Normal) {
            return Self::spawn_mode(command, ordinary);
        }
        let guarded_startup = startup.is_some();
        let peer = if let Fixture::Observed(peer) = &fixture {
            Some(peer.clone())
        } else {
            None
        };
        let mut guard = None;
        let exchange = FrameExchange::spawn_observed(
            command,
            STEEL_CODEC,
            |cmd| match startup.as_deref_mut() {
                Some(launch) => launch.spawn(cmd),
                None => cmd.process_group(0).spawn(),
            },
            |pid| match fixture {
                Fixture::Guarded => {
                    let g = Arc::new(Guard::new(pid, guarded_startup));
                    guard = Some(g.clone());
                    g
                },
                Fixture::Observed(o) => o,
                Fixture::Normal => unreachable!(),
            },
        )
        .map_err(setup_error)?;
        let (process, transport) = Self::attach(exchange, false, guard)?;
        if let Some(p) = peer {
            p.ready();
        }
        if let Some(launch) = startup {
            launch.owned(&process)?;
        }
        Ok((process, transport))
    }
    pub(super) fn resume(
        &mut self,
        io: &mut Session<'_>,
        frame: &[u8],
        sent: usize,
        deadline: Instant,
    ) -> Result<()> {
        let result = self.0.resume_send(&frame[HEADER_LEN..], deadline, io, sent);
        self.finish(io, result)
    }
    pub(super) fn pipes(
        &mut self,
    ) -> (
        &mut std::process::ChildStdin,
        &mut ChildStdout,
        &mut ChildStderr,
    ) {
        self.0.pipes()
    }
    pub(super) fn pending(&self) -> &Vec<u8> {
        self.0.pending()
    }
    pub(super) fn seed(&mut self, bytes: &[u8]) {
        self.0.seed(bytes);
    }
}
