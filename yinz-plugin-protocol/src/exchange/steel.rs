//! Steel admission rules. A live error unwinds to send/receive for retirement.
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

    pub(super) fn steel_send(
        &mut self,
        payload: &[u8],
        size: FrameSize,
        controls: Controls<'_>,
    ) -> Result<(), ExchangeError> {
        let header = size.header();
        let mut offset = 0;
        while offset < size.frame_len() {
            self.live_drain()?;
            self.check_controls(controls)?;
            if let Some(error) = self.status() {
                return Err(error);
            }
            // Status can take us past the deadline. Only cancellation can
            // still withdraw admission for this particular write.
            self.check_token(controls)?;
            match self.write_part(&header, payload, offset) {
                Ok(0) => return Err(FrameError::Write(io::ErrorKind::WriteZero.into()).into()),
                Ok(n) => offset += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.wait(controls, true)?
                },
                Err(error) => return Err(FrameError::Write(error).into()),
            }
            // This batch is independent of the next attempt's precheck.
            self.live_drain()?;
        }
        self.observe_completion();
        Ok(())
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

    pub(super) fn steel_receive(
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

        loop {
            if self.reserve_body()? {
                self.check_controls(controls)?;
            }
            match self.read_frame()? {
                Progress::Eof => {
                    self.live_drain()?;
                    return Err(self
                        .inbound
                        .clone()
                        .or_else(|| self.terminal.as_ref().map(|t| t.primary.clone()))
                        .unwrap_or_else(|| {
                            FrameError::ReadHeader(io::ErrorKind::UnexpectedEof.into()).into()
                        }));
                },
                Progress::Blocked => {
                    if let Some(terminal) = &self.terminal {
                        let primary = terminal.primary.clone();
                        if !self.pending() {
                            self.exhaust();
                        }
                        return Err(self.inbound.clone().unwrap_or(primary));
                    }
                    self.live_drain()?;
                    self.check_controls(controls)?;
                    self.observe_reader()?;
                    if self.terminal.is_some() {
                        self.check_controls(controls)?;
                        continue;
                    }
                    // The remaining budget only decides whether to poll.
                    // Even a zero budget must reach the live drain below.
                    self.wait(controls, false)?;
                },
                Progress::Continue => {},
            }

            // Positive reads have retained their bytes. EINTR and nonfatal
            // poll returns pass through the same checkpoint without new data.
            self.live_drain()?;
            self.check_time(controls)?;
            self.decode_header()?;
            if self.cursor.ready() {
                return Ok(self.take_reply());
            }
            self.check_token(controls)?;
            if self.terminal.is_none() {
                self.observe_reader()?;
                self.check_controls(controls)?;
            }
        }
    }
}
