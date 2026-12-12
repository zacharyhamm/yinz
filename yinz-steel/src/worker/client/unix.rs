//! Existing transport for Unix targets without the shared process supervisor.
use super::*;
use std::{
    io::{self, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, ChildStdin, Stdio},
    sync::Mutex,
    time::Duration,
};

pub(crate) struct Process(Mutex<Child>);
impl Process {
    pub(crate) fn terminate(&self) {
        let mut child = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(child.try_wait(), Ok(Some(_))) {
            // The unreaped leader keeps this process-group ID from being reused.
            let _ = unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    pub(super) fn status(&self) -> Result<Option<std::process::ExitStatus>> {
        self.0
            .lock()
            .map_err(|_| anyhow!("Steel worker process lock poisoned"))?
            .try_wait()
            .context("check Steel worker exit")
    }
    #[cfg(test)]
    pub(super) fn pid(&self) -> u32 {
        self.0.lock().unwrap().id()
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}

pub(super) struct Transport {
    input: ChildStdin,
    output: ChildStdout,
    errors: ChildStderr,
    received: Vec<u8>,
    guarded: bool,
}
impl Transport {
    pub(super) fn stderr(&mut self) -> &mut ChildStderr {
        &mut self.errors
    }

    pub(super) fn spawn(mut command: Command) -> Result<(Arc<Process>, Self)> {
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .context("spawn Steel worker")?;
        let process = Arc::new(Process(Mutex::new(child)));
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

        Ok((
            process,
            Self {
                input,
                output,
                errors,
                received: Vec::new(),
                guarded: false,
            },
        ))
    }
    #[cfg(all(test, not(any(target_os = "linux", target_os = "macos"))))]
    pub(super) fn pending(&self) -> &Vec<u8> {
        &self.received
    }
    #[cfg(all(test, not(any(target_os = "linux", target_os = "macos"))))]
    pub(super) fn seed(&mut self, bytes: &[u8]) {
        self.received.clear();
        self.received.extend_from_slice(bytes);
    }
    #[cfg(all(test, not(any(target_os = "linux", target_os = "macos"))))]
    pub(super) fn pipes(&mut self) -> (&mut ChildStdin, &mut ChildStdout, &mut ChildStderr) {
        (&mut self.input, &mut self.output, &mut self.errors)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn send_native(
        &mut self,
        io: &mut Session<'_, Process>,
        header: &[u8; 20],
        actor: Option<&[u8; 25]>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let mut prefix = header.to_vec();
        if let Some(a) = actor {
            prefix.extend_from_slice(a)
        }
        self.send_parts(io, &prefix, frame, deadline)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn receive_native(
        &mut self,
        io: &mut Session<'_, Process>,
        deadline: Instant,
    ) -> Result<(Option<[u8; 20]>, Vec<u8>)> {
        let mut prefix = None;
        let bytes = self.receive_record(io, deadline, Some(&mut prefix))?;
        Ok((prefix, bytes))
    }
    pub(super) fn boundary(
        &mut self,
        io: &mut Session<'_, Process>,
        deadline: Instant,
    ) -> Result<()> {
        self.guarded = true;
        self.check_alive(io, deadline)?;
        anyhow::ensure!(self.received.is_empty(), "unexpected retained worker bytes");
        match self.output.read(&mut [0; 1]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e).context("check worker output"),
            Ok(0) => bail!("Steel worker exited"),
            Ok(_) => bail!("unexpected worker output"),
        }
    }
    pub(super) fn send(
        &mut self,
        io: &mut Session<'_, Process>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        self.send_parts(io, &[], frame, deadline)
    }

    pub(super) fn send_forbidden_reply(
        &mut self,
        io: &mut Session<'_, Process>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let guarded = std::mem::replace(&mut self.guarded, false);
        let result = self.send(io, frame, deadline);
        self.guarded = guarded;
        result
    }

    pub(super) fn send_acting(
        &mut self,
        io: &mut Session<'_, Process>,
        prelude: &[u8; 25],
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        self.send_parts(io, prelude, frame, deadline)
    }

    fn send_parts(
        &mut self,
        io: &mut Session<'_, Process>,
        prelude: &[u8],
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        for mut remaining in [prelude, frame] {
            while !remaining.is_empty() {
                #[cfg(test)]
                if let Some(probe) = io.probe {
                    probe.send_check(deadline);
                }
                if self.guarded {
                    self.boundary(io, deadline)?;
                } else {
                    self.check_alive(io, deadline)?;
                }
                let written = self.input.write(remaining);
                #[cfg(any(test, feature = "test-support"))]
                if let (Some(trace), Ok(n)) = (io.trace, &written) {
                    trace(true, &remaining[..*n]);
                }
                #[cfg(test)]
                if let Some(probe) = io.probe {
                    probe.write(remaining, &written);
                }
                match written {
                    Ok(0) => bail!("Steel worker closed input"),
                    Ok(count) => remaining = &remaining[count..],
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        self.poll(io, deadline, true)?
                    },
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                    Err(error) => return Err(error).context("write Steel worker request"),
                }
                io.drain_errors(
                    &mut self.errors,
                    #[cfg(test)]
                    &mut self.output,
                    Drain::Live,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        io: &mut Session<'_, Process>,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        self.receive_record(io, deadline, None)
    }
    fn receive_record(
        &mut self,
        io: &mut Session<'_, Process>,
        deadline: Instant,
        mut prefix: Option<&mut Option<[u8; 20]>>,
    ) -> Result<Vec<u8>> {
        loop {
            if let Some(slot) = prefix.as_mut()
                && slot.is_none()
                && self.received.starts_with(b"YZC1")
            {
                if let Some(&header) = self.received.first_chunk::<20>() {
                    **slot = Some(header);
                    self.received.drain(..20);
                    continue;
                }
            } else if let Some(&header) = self.received.first_chunk::<HEADER_LEN>() {
                let size = match STEEL_CODEC.decode_header(header) {
                    Ok(size) => size,
                    Err(error) => {
                        io.process.terminate();
                        return Err(frame_error(error, Phase::ParentResponse));
                    },
                };
                #[cfg(test)]
                if let Some(probe) = io.probe {
                    probe.receive_size = Some(size);
                }
                let frame_len = size.frame_len();
                if self.received.len() >= frame_len {
                    let following = self.received.split_off(frame_len);
                    let mut payload = std::mem::replace(&mut self.received, following);
                    payload.drain(..HEADER_LEN);
                    return Ok(payload);
                }
            }
            let mut buffer = [0; 8192];
            let read = self.output.read(&mut buffer);
            #[cfg(test)]
            if let Some(probe) = io.probe {
                probe.read(&read);
            }
            match read {
                Ok(0) => {
                    io.drain_errors(
                        &mut self.errors,
                        #[cfg(test)]
                        &mut self.output,
                        Drain::Eof,
                    )?;
                    bail!("Steel worker exited: {}", io.diagnostic());
                },
                Ok(count) => {
                    #[cfg(test)]
                    if let Some(probe) = io.probe {
                        probe.body_appends += 1;
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some(trace) = io.trace {
                        trace(false, &buffer[..count]);
                    }
                    self.received.extend_from_slice(&buffer[..count]);
                },
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.check_alive(io, deadline)?;
                    self.poll(io, deadline, false)?;
                    #[cfg(test)]
                    if let Some(probe) = io.probe {
                        probe.after_receive_poll()?;
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("read Steel worker response"),
            }
            io.drain_errors(
                &mut self.errors,
                #[cfg(test)]
                &mut self.output,
                Drain::Live,
            )?;
            if Instant::now() >= deadline {
                io.process.terminate();
                bail!("Steel worker exceeded 30 second deadline");
            }
        }
    }

    fn check_alive(&mut self, io: &mut Session<'_, Process>, deadline: Instant) -> Result<()> {
        io.drain_errors(
            &mut self.errors,
            #[cfg(test)]
            &mut self.output,
            Drain::Live,
        )?;
        if Instant::now() >= deadline {
            io.process.terminate();
            bail!("Steel worker exceeded 30 second deadline");
        }
        if let Some(status) = io.process.status()? {
            // A final write can land between the last empty read and try_wait.
            io.drain_errors(
                &mut self.errors,
                #[cfg(test)]
                &mut self.output,
                Drain::Status,
            )?;
            if let Some(cause) = io.diagnostics.terminal() {
                bail!(
                    "{cause}\nstderr: {}\nSteel worker exited with {status}",
                    io.diagnostic()
                );
            }
            bail!("Steel worker exited with {status}: {}", io.diagnostic());
        }
        Ok(())
    }

    fn poll(
        &mut self,
        _io: &mut Session<'_, Process>,
        deadline: Instant,
        writing: bool,
    ) -> Result<()> {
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
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                timeout,
            )
        };
        let error = (result < 0).then(io::Error::last_os_error);
        #[cfg(test)]
        if let Some(probe) = _io.probe {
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

pub(super) fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error()).context("set Steel worker pipe nonblocking");
    }
    Ok(())
}
