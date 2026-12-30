use super::*;
use yinz_plugin_protocol::{
    exchange::{
        AttachedError, AttachedExchange, DiagnosticPipe, FrameExchange, OrderedHooks,
        RetirementHandle,
    },
    supervisor::SetupError,
};

pub(crate) struct Process(pub(super) RetirementHandle);
impl Process {
    pub(crate) fn stopped(&self) -> bool {
        self.0.stopped()
    }
    pub(super) fn admit(&self) -> Result<()> {
        anyhow::ensure!(!self.stopped(), "runner interrupted");
        Ok(())
    }
    pub(super) fn reaped_status(&self) -> Option<std::process::ExitStatus> {
        self.0.reaped_status()
    }
    pub(crate) fn terminate(&self) {
        let _ = self.0.retire();
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}

pub(super) struct Transport(pub(super) AttachedExchange);
impl Transport {
    pub(super) fn stderr(&mut self) -> &mut ChildStderr {
        self.0.diagnostics().stderr
    }

    pub(super) fn spawn_mode(command: Command) -> Result<(Arc<Process>, Self)> {
        let exchange =
            FrameExchange::spawn_ordered(command, v1::CODEC).map_err(|error| match error {
                SetupError::Spawn(e) => anyhow::Error::new(e),
                SetupError::Pipe(e) => {
                    anyhow::Error::new(e.source).context(format!("runner pipe setup {:?}", e.stage))
                },
            })?;

        let (exchange, handle) = exchange
            .attach()
            .map_err(|_| anyhow!("expected a fresh runner exchange"))?;
        Ok((Arc::new(Process(handle)), Self(exchange)))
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

    pub(super) fn receive(
        &mut self,
        io: &mut Session<'_>,
        deadline: Instant,
        codec: v1::FrameCodec,
    ) -> Result<Vec<u8>> {
        let result = self.0.receive_limited(deadline, io, Some(codec));
        self.finish(io, result)
    }

    fn finish<T>(&mut self, io: &mut Session<'_>, result: Result<T, AttachedError>) -> Result<T> {
        use AttachedError::*;
        match result {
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
        }
    }
}
impl OrderedHooks for Session<'_> {
    fn live(&mut self, pipe: DiagnosticPipe<'_>) -> Result<()> {
        self.drain_errors(pipe.stderr, Drain::Live)
    }

    #[cfg(test)]
    fn now(&self) -> Instant {
        if let Some(observer) = self.observer {
            return observer(Observation::Now);
        }
        Instant::now()
    }
    #[cfg(test)]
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
        Ok(())
    }
}
#[cfg(test)]
use yinz_plugin_protocol::exchange::Transfer;
