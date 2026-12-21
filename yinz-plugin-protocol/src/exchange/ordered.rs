//! Ordered admission rules. A live error unwinds to send/receive for retirement.
//! Successful transfers and recoverable exits retire in place so they can
//! still deliver the result or continue reading queued output.
use super::*;

impl FrameExchange {
    fn check_time(&self, controls: Controls<'_>) -> Result<(), ExchangeError> {
        if self.now(controls, false) >= controls.deadline {
            return Err(ExchangeError::Deadline);
        }
        Ok(())
    }

    fn check_token(&self, controls: Controls<'_>) -> Result<(), ExchangeError> {
        if self.interrupted(controls) {
            return Err(ExchangeError::Interrupted);
        }
        Ok(())
    }

    fn check_controls(&self, controls: Controls<'_>) -> Result<(), ExchangeError> {
        self.check_time(controls)?;
        self.check_token(controls)
    }

    fn live_drain(&mut self) -> Result<(), ExchangeError> {
        if self.terminal.is_none() {
            #[cfg(test)]
            self.event(Event::Batch);
            self.drain(false);
            if let Some(error) = &self.diagnostic_error {
                return Err(ExchangeError::Diagnostics(error.clone()));
            }
        }
        Ok(())
    }

    fn observe_completion(&mut self) {
        if self.terminal.is_none()
            && let Some(error) = self.status()
        {
            self.stop(error, None);
        }
    }

    pub(super) fn ordered_send(
        &mut self,
        payload: &[u8],
        size: FrameSize,
        controls: Controls<'_>,
    ) -> Result<(), ExchangeError> {
        Raw {
            exchange: self,
            controls,
        }
        .send(payload, size, 0)
    }

    // An exit or loss changes the remaining work to terminal reads. A status
    // failure on unfinished live work must reach the caller immediately.
    fn observe_reader(&mut self) -> Result<(), ExchangeError> {
        match self.status() {
            Some(error @ (ExchangeError::Exited(_) | ExchangeError::Lost(_))) => {
                self.stop(error, None);
                Ok(())
            },
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn take_reply(&mut self) -> Vec<u8> {
        self.observe_completion();
        std::mem::take(&mut self.cursor).body
    }

    pub(super) fn ordered_receive(
        &mut self,
        controls: Controls<'_>,
    ) -> Result<Vec<u8>, ExchangeError> {
        if let Some(error) = &self.inbound {
            return Err(error.clone());
        }
        // A previous drain or deadline may have deferred interpretation.
        self.decode_header()?;
        if self.cursor.ready() {
            return Ok(self.take_reply());
        }
        if let Some(terminal) = &self.terminal
            && self.output.is_none()
        {
            return Err(terminal.primary.clone());
        }
        if self.terminal.is_none() && self.cursor.used == 0 {
            self.check_token(controls)?;
        } else {
            self.check_controls(controls)?;
        }

        Raw {
            exchange: self,
            controls,
        }
        .receive()
    }
}

// Both policies use the same admission points. The standalone raw policy
// also probes on completion and can continue reading after retirement.
pub(super) trait OrderedIo {
    type Failure;
    fn pre_write(&mut self) -> Result<(), Self::Failure>;
    fn write_part(&mut self, header: &[u8], payload: &[u8], offset: usize) -> io::Result<usize>;
    fn write_error(&self, error: Option<io::Error>) -> Self::Failure;
    fn wait_write(&mut self) -> Result<(), Self::Failure>;
    fn drain(&mut self) -> Result<(), Self::Failure>;
    fn complete(&mut self) {}
    fn send(
        &mut self,
        payload: &[u8],
        size: FrameSize,
        offset: usize,
    ) -> Result<(), Self::Failure> {
        self.send_parts(&size.header(), payload, offset)
    }

    fn send_parts(
        &mut self,
        header: &[u8],
        payload: &[u8],
        mut offset: usize,
    ) -> Result<(), Self::Failure> {
        while offset < header.len() + payload.len() {
            self.pre_write()?;
            match self.write_part(header, payload, offset) {
                Ok(0) => return Err(self.write_error(None)),
                Ok(n) => offset += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.wait_write()?,
                Err(e) => return Err(self.write_error(Some(e))),
            }
            self.drain()?;
        }
        self.complete();
        Ok(())
    }

    fn read(&mut self) -> Result<Progress, Self::Failure>;
    fn eof(&mut self) -> Self::Failure;
    fn blocked(&mut self) -> Result<bool, Self::Failure>;
    fn checkpoint(&mut self) -> Result<Option<Vec<u8>>, Self::Failure>;
    fn receive(&mut self) -> Result<Vec<u8>, Self::Failure> {
        loop {
            match self.read()? {
                Progress::Eof => return Err(self.eof()),
                Progress::Blocked if !self.blocked()? => continue,
                _ => {},
            }
            if let Some(reply) = self.checkpoint()? {
                return Ok(reply);
            }
        }
    }
}

struct Raw<'a> {
    exchange: &'a mut FrameExchange,
    controls: Controls<'a>,
}
impl OrderedIo for Raw<'_> {
    type Failure = ExchangeError;
    fn pre_write(&mut self) -> Result<(), ExchangeError> {
        let x = &mut self.exchange;
        x.live_drain()?;
        x.check_controls(self.controls)?;
        if let Some(error) = x.status() {
            return Err(error);
        }
        x.check_token(self.controls)
    }
    fn write_part(&mut self, header: &[u8], payload: &[u8], offset: usize) -> io::Result<usize> {
        self.exchange.write_part(header, payload, offset)
    }
    fn write_error(&self, error: Option<io::Error>) -> ExchangeError {
        FrameError::Write(error.unwrap_or_else(|| io::ErrorKind::WriteZero.into())).into()
    }
    fn wait_write(&mut self) -> Result<(), ExchangeError> {
        self.exchange.wait(self.controls, true)
    }
    fn drain(&mut self) -> Result<(), ExchangeError> {
        self.exchange.live_drain()
    }
    fn complete(&mut self) {
        self.exchange.observe_completion();
    }
    fn read(&mut self) -> Result<Progress, ExchangeError> {
        if self.exchange.reserve_body()? {
            self.exchange.check_controls(self.controls)?;
        }
        self.exchange.read_frame()
    }
    fn eof(&mut self) -> ExchangeError {
        let x = &mut self.exchange;
        if let Err(error) = x.live_drain() {
            return error;
        }
        x.inbound
            .clone()
            .or_else(|| x.terminal.as_ref().map(|t| t.primary.clone()))
            .unwrap_or_else(|| FrameError::ReadHeader(io::ErrorKind::UnexpectedEof.into()).into())
    }
    fn blocked(&mut self) -> Result<bool, ExchangeError> {
        let x = &mut self.exchange;
        if let Some(terminal) = &x.terminal {
            let primary = terminal.primary.clone();
            if !x.pending() {
                x.exhaust();
            }
            return Err(x.inbound.clone().unwrap_or(primary));
        }
        x.live_drain()?;
        x.check_controls(self.controls)?;
        x.observe_reader()?;
        if x.terminal.is_some() {
            x.check_controls(self.controls)?;
            return Ok(false);
        }
        x.wait(self.controls, false)?;
        Ok(true)
    }
    fn checkpoint(&mut self) -> Result<Option<Vec<u8>>, ExchangeError> {
        let x = &mut self.exchange;
        x.live_drain()?;
        x.check_time(self.controls)?;
        x.decode_header()?;
        if x.cursor.ready() {
            return Ok(Some(x.take_reply()));
        }
        x.check_token(self.controls)?;
        if x.terminal.is_none() {
            x.observe_reader()?;
            x.check_controls(self.controls)?;
        }
        Ok(None)
    }
}
