use super::observe;
use anyhow::{ensure, Context, Result};
use libc::{c_int, pid_t};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use yinz_plugin_protocol::supervisor::{NativeExit, RunnerPipes};

pub(super) const EXIT: i32 = 37;
const CLEANUP: Duration = Duration::from_secs(5);
const CHILD_LIFETIME: libc::c_uint = 45;

// Use single-digit shell descriptors after exec so pre_exec cannot overwrite
// a descriptor reserved by Command. All commands in the fixture are builtins.
pub(super) const SCRIPT: &str = r#"
exec 8<"$YINZ_NATIVE_CONTROL" 9>"$YINZ_NATIVE_READY"
printf '%s\n' "$$" >&9 || exit 94
if [ "$1" = leader ]; then
    printf 'runner diagnostic\n' >&2 || exit 94
    if IFS= read -r request; then
        [ "$request" = ping ] || exit 94
        printf 'runner pong\n' || exit 94
    fi
fi
while IFS= read -r request <&8; do
    case "$request" in
        ping) printf 'pong\n' >&9 || exit 94 ;;
        exit) exit 37 ;;
        *) exit 94 ;;
    esac
done
exit 93
"#;

fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn dup_for_child(fd: &impl AsRawFd) -> io::Result<OwnedFd> {
    let duplicate = check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) })?;
    // SAFETY: fcntl returned a new descriptor owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

fn poll(fd: &impl AsRawFd, events: libc::c_short, deadline: Instant) -> io::Result<()> {
    let mut descriptor = libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for fixture pipe",
            ));
        }
        match check(unsafe {
            libc::poll(&mut descriptor, 1, remaining.as_millis().max(1) as c_int)
        }) {
            Ok(0) => {},
            Ok(_) => return Ok(()), // Read or write also detects EOF and broken pipes.
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error),
        }
    }
}

fn read_exact(
    reader: &mut (impl AsRawFd + Read),
    mut bytes: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        poll(reader, libc::POLLIN, deadline)?;
        match reader.read(bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => bytes = &mut bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {},
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn send(writer: &mut (impl AsRawFd + Write), message: &[u8], deadline: Instant) -> io::Result<()> {
    // Each request fits into PIPE_BUF, and the writer is nonblocking.
    loop {
        poll(writer, libc::POLLOUT, deadline)?;
        match writer.write(message) {
            Ok(n) if n == message.len() => return Ok(()),
            Ok(_) => return Err(io::Error::other("partial fixture request")),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {},
            Err(error) => return Err(error),
        }
    }
}

fn flags(fd: &(impl AsRawFd + ?Sized)) -> io::Result<c_int> {
    check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })
}

pub(super) fn exchange(pipes: &mut RunnerPipes, deadline: Instant) -> Result<()> {
    for fd in [&pipes.stdin as &dyn AsRawFd, &pipes.stdout, &pipes.stderr] {
        let flags = flags(fd).context("read public pipe flags")?;
        ensure!(flags & libc::O_NONBLOCK != 0, "public pipe is blocking");
    }
    send(&mut pipes.stdin, b"ping\n", deadline).context("send public stdin request")?;
    let mut stdout = [0; b"runner pong\n".len()];
    read_exact(&mut pipes.stdout, &mut stdout, deadline).context("read public stdout reply")?;
    ensure!(&stdout == b"runner pong\n", "unexpected stdout {stdout:?}");
    let mut stderr = [0; b"runner diagnostic\n".len()];
    read_exact(&mut pipes.stderr, &mut stderr, deadline)
        .context("read public stderr diagnostic")?;
    ensure!(
        &stderr == b"runner diagnostic\n",
        "unexpected stderr {stderr:?}"
    );
    Ok(())
}

struct Gates {
    control: Option<PipeWriter>,
    ready: PipeReader,
    for_child: Option<(OwnedFd, OwnedFd)>,
}

impl Gates {
    fn prepare(command: &mut Command, notice_fd: Option<c_int>) -> Result<Self> {
        let (child_control, control) = io::pipe().context("create fixture control pipe")?;
        let (ready, child_ready) = io::pipe().context("create fixture readiness pipe")?;
        let control_flags = flags(&control).context("read fixture control flags")?;
        check(unsafe {
            libc::fcntl(
                control.as_raw_fd(),
                libc::F_SETFL,
                control_flags | libc::O_NONBLOCK,
            )
        })
        .context("make fixture requests nonblocking")?;

        let for_child = (
            dup_for_child(&child_control).context("reserve child control descriptor")?,
            dup_for_child(&child_ready).context("reserve child readiness descriptor")?,
        );
        let control_fd = for_child.0.as_raw_fd();
        let ready_fd = for_child.1.as_raw_fd();
        let directory = if cfg!(target_os = "linux") && !Path::new("/dev/fd").is_dir() {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        command
            .env("YINZ_NATIVE_CONTROL", format!("{directory}/{control_fd}"))
            .env("YINZ_NATIVE_READY", format!("{directory}/{ready_fd}"));
        // SAFETY: the closure uses only child-local, async-signal-safe calls.
        // The owning fixture keeps the referenced descriptors through spawn.
        unsafe {
            command.pre_exec(move || {
                install_alarm()?;
                check(libc::fcntl(control_fd, libc::F_SETFD, 0))?;
                check(libc::fcntl(ready_fd, libc::F_SETFD, 0))?;
                if let Some(fd) = notice_fd {
                    announce_pid(fd)?;
                }
                Ok(())
            });
        }
        Ok(Self {
            control: Some(control),
            ready,
            for_child: Some(for_child),
        })
    }

    fn request(&mut self, message: &[u8], deadline: Instant) -> Result<()> {
        let control = self
            .control
            .as_mut()
            .context("fixture control pipe is closed")?;
        send(control, message, deadline).context("send fixture gate request")
    }

    fn verify_ready(&mut self, pid: pid_t, group: pid_t, deadline: Instant) -> Result<()> {
        let mut line = [0; 20];
        for index in 0..line.len() {
            read_exact(&mut self.ready, &mut line[index..=index], deadline)
                .context("read the child's readiness PID")?;
            if line[index] == b'\n' {
                let reported = std::str::from_utf8(&line[..index])
                    .context("decode readiness PID")?
                    .parse::<pid_t>()
                    .context("parse readiness PID")?;
                ensure!(
                    pid > 1 && reported == pid,
                    "fixture PID {reported} differs from {pid}"
                );
                ensure!(observe::peek(pid) == Ok(None), "fixture {pid} is not live");
                let actual_group = observe::group_of(pid)
                    .map_err(io::Error::from_raw_os_error)
                    .context("query live fixture group")?;
                ensure!(
                    actual_group == group && group > 1 && group != unsafe { libc::getpgrp() },
                    "fixture {pid} group {actual_group} differs from isolated group {group}"
                );
                return Ok(());
            }
        }
        anyhow::bail!("fixture returned an invalid readiness PID")
    }

    fn close(&mut self) {
        self.control.take();
        self.for_child.take();
    }
}

// Reset and unblock the child-side lifetime alarm as in the owner fixtures.
unsafe fn install_alarm() -> io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        check(libc::sigemptyset(&mut action.sa_mask))?;
        check(libc::sigaction(
            libc::SIGALRM,
            &action,
            std::ptr::null_mut(),
        ))?;
        let mut set: libc::sigset_t = std::mem::zeroed();
        check(libc::sigemptyset(&mut set))?;
        check(libc::sigaddset(&mut set, libc::SIGALRM))?;
        let result = libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        libc::alarm(CHILD_LIFETIME);
    }
    Ok(())
}

unsafe fn announce_pid(fd: c_int) -> io::Result<()> {
    let bytes = unsafe { libc::getpid() }.to_ne_bytes();
    // The private CLOEXEC pipe is empty and holds this one atomic record.
    loop {
        let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written == bytes.len() as isize {
            return Ok(());
        }
        if written != -1 {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub(super) fn await_terminal(pid: pid_t, deadline: Instant) -> io::Result<NativeExit> {
    // There is no portable timed waitid with WNOWAIT. Poll the condition on
    // the test thread without introducing another waiter.
    loop {
        if let Some(exit) = observe::peek(pid).map_err(io::Error::from_raw_os_error)? {
            return Ok(exit);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for fixture exit",
            ));
        }
        std::thread::yield_now();
    }
}

pub(super) struct Leader {
    gates: Gates,
    notice: PipeReader,
    notice_writer: Option<PipeWriter>,
    pid: Option<pid_t>,
    reaped: bool,
}

impl Leader {
    pub fn prepare(command: &mut Command) -> Result<Self> {
        let (notice, notice_writer) = io::pipe().context("create CLOEXEC PID notice pipe")?;
        let gates = Gates::prepare(command, Some(notice_writer.as_raw_fd()))?;
        Ok(Self {
            gates,
            notice,
            notice_writer: Some(notice_writer),
            pid: None,
            reaped: false,
        })
    }

    pub fn spawn_returned(&mut self) {
        self.notice_writer.take();
        self.gates.for_child.take();
    }

    fn read_pid(&mut self, deadline: Instant) -> Result<pid_t> {
        let mut bytes = [0; size_of::<pid_t>()];
        read_exact(&mut self.notice, &mut bytes, deadline).context("read pre_exec PID notice")?;
        let pid = pid_t::from_ne_bytes(bytes);
        ensure!(
            pid > 1 && pid != unsafe { libc::getpid() },
            "invalid child PID {pid}"
        );
        self.pid = Some(pid);
        Ok(pid)
    }

    pub fn ready(&mut self, deadline: Instant) -> Result<pid_t> {
        let pid = self.read_pid(deadline)?;
        self.gates.verify_ready(pid, pid, deadline)?;
        Ok(pid)
    }

    pub fn request_exit(&mut self, deadline: Instant) -> Result<()> {
        self.gates.request(b"exit\n", deadline)
    }

    pub fn verify_reaped(&mut self, pid: pid_t) {
        assert_eq!(self.pid, Some(pid));
        assert_eq!(
            observe::peek(pid),
            Err(libc::ECHILD),
            "leader remains waitable after retirement"
        );
        self.reaped = true;
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        self.spawn_returned();
        self.gates.close();
        if self.reaped {
            return;
        }
        let deadline = Instant::now() + CLEANUP;
        let pid = self.pid.or_else(|| self.read_pid(deadline).ok());
        if let Some(pid) = pid
            && await_terminal(pid, deadline).is_ok()
        {
            let _ = observe::consume(pid);
        }
    }
}

pub(super) struct Independent {
    child: Child,
    gates: Gates,
    reaped: bool,
}

impl Independent {
    pub fn spawn(path: &Path, group: Option<pid_t>) -> Result<Self> {
        let mut command = Command::new(path);
        let gates = Gates::prepare(&mut command, None)?;
        let child = command
            .process_group(group.unwrap_or(0))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn independent fixture child")?;
        let mut fixture = Self {
            child,
            gates,
            reaped: false,
        };
        fixture.gates.for_child.take();
        Ok(fixture)
    }

    pub fn verify_ready(&mut self, group: Option<pid_t>, deadline: Instant) -> Result<()> {
        let pid = self.pid();
        self.gates.verify_ready(pid, group.unwrap_or(pid), deadline)
    }

    pub fn pid(&self) -> pid_t {
        self.child.id() as pid_t
    }

    pub fn ping(&mut self, deadline: Instant) -> Result<()> {
        self.gates.request(b"ping\n", deadline)?;
        let mut reply = [0; 5];
        read_exact(&mut self.gates.ready, &mut reply, deadline)
            .context("read independent ping reply")?;
        ensure!(&reply == b"pong\n", "independent fixture sent {reply:?}");
        Ok(())
    }

    pub fn request_exit(&mut self, deadline: Instant) -> Result<()> {
        self.gates.request(b"exit\n", deadline)
    }

    pub fn reap(&mut self, deadline: Instant) -> Result<ExitStatus> {
        await_terminal(self.pid(), deadline).context("observe independent child terminal")?;
        let status = observe::consume(self.pid()).context("reap independent child")?;
        self.reaped = true;
        Ok(status)
    }
}

impl Drop for Independent {
    fn drop(&mut self) {
        self.gates.close();
        if !self.reaped && await_terminal(self.pid(), Instant::now() + CLEANUP).is_ok() {
            let _ = observe::consume(self.pid());
        }
    }
}
