use super::{lifetime, observe};
use anyhow::{ensure, Context, Result};
use libc::pid_t;
use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, OFlag},
    poll::{PollFd, PollFlags, PollTimeout},
};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yinz_plugin_protocol::supervisor::{NativeExit, RunnerPipes};
use yinz_sys::child::{ChildSetup, SharedFd, Step};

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

fn dup_for_child(fd: &impl AsFd) -> io::Result<SharedFd> {
    Ok(Arc::new(rustix::io::fcntl_dupfd_cloexec(fd, 10)?))
}

fn poll(fd: BorrowedFd<'_>, events: PollFlags, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for fixture pipe",
            ));
        }
        let timeout = PollTimeout::try_from(remaining.max(Duration::from_millis(1)))
            .map_err(io::Error::other)?;
        match nix::poll::poll(&mut [PollFd::new(fd, events)], timeout) {
            Ok(0) | Err(Errno::EINTR) => {},
            Ok(_) => return Ok(()), // Read or write also detects EOF and broken pipes.
            Err(error) => return Err(error.into()),
        }
    }
}

fn read_exact(
    reader: &mut (impl AsFd + Read),
    mut bytes: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        poll(reader.as_fd(), PollFlags::POLLIN, deadline)?;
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

fn send(writer: &mut (impl AsFd + Write), message: &[u8], deadline: Instant) -> io::Result<()> {
    // Each request fits into PIPE_BUF, and the writer is nonblocking.
    loop {
        poll(writer.as_fd(), PollFlags::POLLOUT, deadline)?;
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

fn flags(fd: impl AsFd) -> io::Result<OFlag> {
    Ok(OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?))
}

pub(super) fn exchange(pipes: &mut RunnerPipes, deadline: Instant) -> Result<()> {
    for fd in [
        pipes.stdin.as_fd(),
        pipes.stdout.as_fd(),
        pipes.stderr.as_fd(),
    ] {
        let flags = flags(fd).context("read public pipe flags")?;
        ensure!(flags.contains(OFlag::O_NONBLOCK), "public pipe is blocking");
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
}

impl Gates {
    fn prepare(command: &mut Command, notice: Option<PipeWriter>) -> Result<Self> {
        let (child_control, control) = io::pipe().context("create fixture control pipe")?;
        let (ready, child_ready) = io::pipe().context("create fixture readiness pipe")?;
        let control_flags = flags(&control).context("read fixture control flags")?;
        fcntl(
            &control,
            FcntlArg::F_SETFL(control_flags | OFlag::O_NONBLOCK),
        )
        .context("make fixture requests nonblocking")?;

        let child_control =
            dup_for_child(&child_control).context("reserve child control descriptor")?;
        let child_ready =
            dup_for_child(&child_ready).context("reserve child readiness descriptor")?;
        let control_fd = child_control.as_raw_fd();
        let ready_fd = child_ready.as_raw_fd();
        let directory = if cfg!(target_os = "linux") && !Path::new("/dev/fd").is_dir() {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        command
            .env("YINZ_NATIVE_CONTROL", format!("{directory}/{control_fd}"))
            .env("YINZ_NATIVE_READY", format!("{directory}/{ready_fd}"));
        lifetime::end_after(command, CHILD_LIFETIME);
        // The command keeps the child's descriptors until its owner drops it.
        command.child_setup([child_control, child_ready].map(Step::Inherit));
        if let Some(notice) = notice {
            announce_pid(command, notice);
        }
        Ok(Self {
            control: Some(control),
            ready,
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
                    actual_group == group && group > 1 && group != nix::unistd::getpgrp().as_raw(),
                    "fixture {pid} group {actual_group} differs from isolated group {group}"
                );
                return Ok(());
            }
        }
        anyhow::bail!("fixture returned an invalid readiness PID")
    }

    fn close(&mut self) {
        self.control.take();
    }
}

/// Reports the child's PID before exec, independently of the supervisor.
#[expect(unsafe_code, reason = "yinz-sys has no step that reports the PID")]
fn announce_pid(command: &mut Command, notice: PipeWriter) {
    // SAFETY: the closure only makes async-signal-safe system calls. It neither allocates nor
    // locks, and its errors are plain errno values.
    unsafe {
        command.pre_exec(move || {
            let bytes = nix::unistd::getpid().as_raw().to_ne_bytes();
            // The private CLOEXEC pipe is empty and holds this one atomic record.
            loop {
                match nix::unistd::write(&notice, &bytes) {
                    Ok(written) if written == bytes.len() => return Ok(()),
                    Ok(_) => return Err(io::Error::from_raw_os_error(libc::EIO)),
                    Err(Errno::EINTR) => {},
                    Err(error) => return Err(error.into()),
                }
            }
        });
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
    pid: Option<pid_t>,
    reaped: bool,
}

impl Leader {
    pub fn prepare(command: &mut Command) -> Result<Self> {
        let (notice, notice_writer) = io::pipe().context("create CLOEXEC PID notice pipe")?;
        let gates = Gates::prepare(command, Some(notice_writer))?;
        Ok(Self {
            gates,
            notice,
            pid: None,
            reaped: false,
        })
    }

    fn read_pid(&mut self, deadline: Instant) -> Result<pid_t> {
        let mut bytes = [0; size_of::<pid_t>()];
        read_exact(&mut self.notice, &mut bytes, deadline).context("read pre_exec PID notice")?;
        let pid = pid_t::from_ne_bytes(bytes);
        ensure!(
            pid > 1 && pid != nix::unistd::getpid().as_raw(),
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
        Ok(Self {
            child,
            gates,
            reaped: false,
        })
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
