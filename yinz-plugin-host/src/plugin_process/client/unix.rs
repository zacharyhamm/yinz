//! Existing transport for Unix targets without the shared process supervisor.
use super::*;
use std::{
    io::{self, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::Mutex,
    time::Duration,
};

pub(crate) struct Process(Mutex<Owner>);

struct Owner {
    child: Child,
    group: libc::pid_t,
    phase: Retirement,
    #[cfg(test)]
    history: Arc<Mutex<Vec<&'static str>>>,
}
#[derive(Clone, Copy)]
enum Retirement {
    Live,
    Reaping,
    Done(std::process::ExitStatus),
    Lost,
}

// Observe only this owned leader. Its unreaped PID pins the group identity.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "illumos",
    target_os = "solaris",
    target_os = "android"
))]
fn exited(pid: libc::pid_t) -> io::Result<Option<bool>> {
    loop {
        // SAFETY: waitid fills the zeroed result for the specified child only.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                pid as _,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        } == 0
        {
            return Ok(Some(info.si_signo != 0 && unsafe { info.si_pid() } == pid));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "illumos",
    target_os = "solaris",
    target_os = "android"
)))]
fn exited(_: libc::pid_t) -> io::Result<Option<bool>> {
    Ok(None)
}

impl Owner {
    fn retire(&mut self, probe: bool) -> io::Result<Option<std::process::ExitStatus>> {
        let group = self.group;
        match self.phase {
            Retirement::Done(status) => return Ok(Some(status)),
            Retirement::Lost => return Err(io::Error::from_raw_os_error(libc::ECHILD)),
            Retirement::Live => {
                let observed = exited(group)?;
                if probe && observed != Some(true) {
                    return Ok(None);
                }
                if observed != Some(true) {
                    // SAFETY: group is our unreaped process-group leader.
                    let _ = unsafe { libc::kill(-group, libc::SIGKILL) };
                    let _ = self.child.kill();
                    if observed.is_some() {
                        let until = Instant::now() + Duration::from_secs(2);
                        while exited(group)? == Some(false) {
                            if Instant::now() >= until {
                                return Err(io::ErrorKind::TimedOut.into());
                            }
                            std::thread::park_timeout(Duration::from_millis(1));
                        }
                    }
                }
                // A natural exit leaves the rest of the group alive. Never signal
                // after initiating the first consuming wait, even on retry.
                let _ = unsafe { libc::kill(-group, libc::SIGKILL) };
                #[cfg(test)]
                self.history.lock().unwrap().push("group");
                self.phase = Retirement::Reaping;
            },
            Retirement::Reaping => {},
        }
        loop {
            #[cfg(test)]
            self.history.lock().unwrap().push("wait");
            match self.child.wait() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(status) => {
                    self.phase = Retirement::Done(status);
                    return Ok(Some(status));
                },
            }
        }
    }
}
impl Process {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn stopped(&self) -> bool {
        !matches!(
            self.0.lock().unwrap_or_else(|e| e.into_inner()).phase,
            Retirement::Live
        )
    }
    fn poll(&self, probe: bool) -> io::Result<Option<std::process::ExitStatus>> {
        let mut owner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let result = owner.retire(probe);
        if result
            .as_ref()
            .is_err_and(|e| e.raw_os_error() == Some(libc::ECHILD))
        {
            owner.phase = Retirement::Lost;
        }
        result
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn reaped_status(&self) -> Option<std::process::ExitStatus> {
        match self.0.lock().unwrap_or_else(|e| e.into_inner()).phase {
            Retirement::Done(status) => Some(status),
            _ => None,
        }
    }
    pub(crate) fn terminate(&self) {
        let _ = self.poll(false);
    }
    pub(super) fn status(&self) -> Result<Option<std::process::ExitStatus>> {
        self.poll(true).context("check worker exit")
    }
    #[cfg(test)]
    pub(super) fn pid(&self) -> u32 {
        self.0.lock().unwrap().child.id()
    }
    #[cfg(test)]
    pub(super) fn history(&self) -> Arc<Mutex<Vec<&'static str>>> {
        self.0.lock().unwrap().history.clone()
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg_attr(
    any(target_os = "linux", target_os = "macos"),
    expect(
        dead_code,
        reason = "group retirement tests exercise only fallback process ownership"
    )
)]
pub(super) struct Transport {
    input: ChildStdin,
    output: ChildStdout,
    errors: ChildStderr,
    received: Vec<u8>,
    guarded: bool,
}
#[cfg_attr(
    any(target_os = "linux", target_os = "macos"),
    expect(
        dead_code,
        reason = "group retirement tests exercise only fallback process ownership"
    )
)]
impl Transport {
    pub(super) fn stderr(&mut self) -> &mut ChildStderr {
        &mut self.errors
    }

    pub(super) fn spawn_mode(command: Command) -> Result<(Arc<Process>, Self)> {
        Self::acquire(command, |_| {})
    }
    fn acquire(
        mut command: Command,
        before_pipes: impl FnOnce(&Process),
    ) -> Result<(Arc<Process>, Self)> {
        let label = "runner";
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .with_context(|| format!("spawn {label}"))?;
        let group = child.id() as libc::pid_t;
        let process = Arc::new(Process(Mutex::new(Owner {
            child,
            group,
            phase: Retirement::Live,
            #[cfg(test)]
            history: Default::default(),
        })));
        before_pipes(&process);
        let (input, output, errors) = {
            let mut owner = process
                .0
                .lock()
                .map_err(|_| anyhow!("{label} process lock poisoned"))?;
            let child = &mut owner.child;
            (
                child
                    .stdin
                    .take()
                    .with_context(|| format!("{label} stdin"))?,
                child
                    .stdout
                    .take()
                    .with_context(|| format!("{label} stdout"))?,
                child
                    .stderr
                    .take()
                    .with_context(|| format!("{label} stderr"))?,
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
            Ok(0) => Err(RunnerExit::Eof.into()),
            Ok(_) => bail!("unexpected worker output"),
        }
    }
    pub(super) fn send(
        &mut self,
        io: &mut Session<'_, Process>,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<()> {
        let mut remaining = frame;
        while !remaining.is_empty() {
            if self.guarded {
                self.boundary(io, deadline)?;
            } else {
                self.check_alive(io, deadline)?;
            }
            let written = self.input.write(remaining);
            #[cfg(test)]
            if let (Some(trace), Ok(n)) = (io.trace, &written) {
                trace(true, &remaining[..*n]);
            }

            match written {
                Ok(0) => bail!("runner closed input"),
                Ok(count) => remaining = &remaining[count..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.poll(io, deadline, true)?
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("write runner request"),
            }
            io.drain_errors(&mut self.errors, Drain::Live)?;
        }
        Ok(())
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

    pub(super) fn receive(
        &mut self,
        io: &mut Session<'_, Process>,
        deadline: Instant,
        codec: v1::FrameCodec,
    ) -> Result<Vec<u8>> {
        loop {
            if let Some(&header) = self.received.first_chunk::<HEADER_LEN>() {
                let size = match codec.decode_header(header) {
                    Ok(size) => size,
                    Err(error) => {
                        io.process.terminate();
                        return Err(error).context("runner frame");
                    },
                };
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

            match read {
                Ok(0) => {
                    io.drain_errors(&mut self.errors, Drain::Status)?;
                    return Err(RunnerExit::Eof.into());
                },
                Ok(count) => {
                    #[cfg(test)]
                    if let Some(trace) = io.trace {
                        trace(false, &buffer[..count]);
                    }
                    self.received.extend_from_slice(&buffer[..count]);
                },
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.check_alive(io, deadline)?;
                    self.poll(io, deadline, false)?;
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error).context("read runner response"),
            }
            io.drain_errors(&mut self.errors, Drain::Live)?;
            if Instant::now() >= deadline {
                io.process.terminate();
                bail!("runner exceeded 30 second deadline");
            }
        }
    }

    fn check_alive(&mut self, io: &mut Session<'_, Process>, deadline: Instant) -> Result<()> {
        io.drain_errors(&mut self.errors, Drain::Live)?;
        if Instant::now() >= deadline {
            io.process.terminate();
            bail!("runner exceeded 30 second deadline");
        }
        if let Some(status) = io.process.status()? {
            // A final write can land between the last empty read and try_wait.
            io.drain_errors(&mut self.errors, Drain::Status)?;
            return Err(RunnerExit::Status(status).into());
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

        if let Some(error) = error
            && error.kind() != io::ErrorKind::Interrupted
        {
            return Err(error).context("poll runner pipes");
        }
        Ok(())
    }
}

pub(super) fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error()).context("set runner pipe nonblocking");
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn plugin_runners_unix_group_after_exit() {
    use std::{io::BufRead, os::unix::process::ExitStatusExt};
    struct Member(Child);
    impl Drop for Member {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let peer = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
    let mut broken = Command::new(&peer);
    broken.arg("registry-leader");
    let mut setup = None;
    assert!(Transport::acquire(broken, |process| {
        setup = Some(process.history());
        process.0.lock().unwrap().child.stderr.take();
    })
    .is_err());
    assert_eq!(*setup.unwrap().lock().unwrap(), ["group", "wait"]);
    for case in ["status", "terminate", "drop", "live"] {
        let mut command = Command::new(&peer);
        command.arg("registry-leader");
        let (process, mut transport) = Transport::spawn_mode(command).unwrap();
        let group = process.pid() as i32;
        assert_ne!(group, unsafe { libc::getpgrp() });
        let ack = |pipe: &mut ChildStdout| {
            let mut line = String::new();
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut reader = io::BufReader::new(pipe);
            loop {
                let mut fd = libc::pollfd {
                    fd: reader.get_ref().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let timeout = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as i32;
                let result = unsafe { libc::poll(&mut fd, 1, timeout) };
                if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                assert!(result > 0, "timed out waiting for group membership");
                match reader.read_line(&mut line) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    result => {
                        assert!(result.unwrap() > 0);
                        break;
                    },
                }
            }
            assert_eq!(line.trim(), group.to_string());
        };
        ack(&mut transport.output);
        let mut member = Member(
            Command::new(&peer)
                .arg("registry-member")
                .process_group(group)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        ack(member.0.stdout.as_mut().unwrap());
        let history = process.history();
        if !matches!(case, "live") {
            transport.input.write_all(b"x").unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            while exited(group).unwrap() != Some(true) {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(member.0.try_wait().unwrap().is_none());
        }
        if case == "status" {
            assert_eq!(process.status().unwrap().unwrap().code(), Some(23));
        }
        if !matches!(case, "drop") {
            process.terminate();
            let status = process.status().unwrap().unwrap();
            if case == "live" {
                assert_eq!(status.signal(), Some(libc::SIGKILL));
            } else {
                assert_eq!(status.code(), Some(23));
            }
            process.terminate();
        }
        drop(process);
        assert_eq!(*history.lock().unwrap(), ["group", "wait"]);
        assert_eq!(member.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    }
}
