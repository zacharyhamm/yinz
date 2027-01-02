use crate::os_input_output::command_exists;
use crate::PaneId;
use yinz_bus::os_input_output::{AdoptedTerminal, AsyncReader, TerminalSourceRef};
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::TerminalSize;

use nix::{
    fcntl::{fcntl, FcntlArg, OFlag},
    pty::{OpenptyResult, Winsize},
    sys::{
        signal::{kill, Signal},
        termios,
        wait::{waitpid, WaitPidFlag, WaitStatus},
    },
    unistd,
};
use tokio::io::unix::AsyncFd;

use std::{
    collections::BTreeMap,
    io,
    os::fd::{AsFd, OwnedFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};

use yinz_runtime::envs::SessionState;
use yinz_runtime::errors::prelude::*;
use yinz_types::input::command::RunCommand;

use crate::pty_host::remote::{
    conn::RemoteGitProbe, protocol::ChildSignal, RemoteConn, RemoteStatus,
};
use crate::pty_host::{
    client::{
        self as pty_host_client, AgentReportCb, ChildRunState, ChildStateCb, PtyHostHandle,
        ReleasedPane, ReleasedRemotePane, SpawnParams,
    },
    host::STOPPED_POLL_INTERVAL,
    protocol::WireTermios,
};

pub use async_trait::async_trait;

/// The longest one round trip to a broker may take, whatever budget is left.
///
/// Shorter than `warp::WARP_TIMEOUT`, and deliberately: this is one leg of a
/// warp that the pty thread is blocked on, and the leg after it — the far
/// session attaching — needs budget left over. A broker that has not answered in
/// this long is not about to.
///
/// A ceiling only. What a release actually gets is the smaller of this and what
/// remains of the caller's deadline, which is the number that matters when a
/// tab is releasing several panes at once — see
/// `Self::release_remote_terminal_for_warp`.
const REMOTE_RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// An `AsyncReader` sharing the master descriptor with the transport and writes.
///
/// Construction sets O_NONBLOCK but defers `AsyncFd` registration to the first
/// `read()` call, because `AsyncFd::new()` requires a live Tokio reactor and
/// `spawn_terminal` runs on the plain PTY thread (outside the runtime).
enum RawFdAsyncReader {
    Pending(Arc<OwnedFd>),
    Registered(AsyncFd<Arc<OwnedFd>>),
}

impl RawFdAsyncReader {
    fn new(fd: Arc<OwnedFd>) -> io::Result<Self> {
        // Set O_NONBLOCK so AsyncFd can use epoll correctly
        let flags =
            fcntl(&fd, FcntlArg::F_GETFL).map_err(|e| io::Error::from_raw_os_error(e as i32))?;
        let mut oflags = OFlag::from_bits_truncate(flags);
        oflags.insert(OFlag::O_NONBLOCK);
        fcntl(&fd, FcntlArg::F_SETFL(oflags))
            .map_err(|e| io::Error::from_raw_os_error(e as i32))?;

        Ok(Self::Pending(fd))
    }

    fn get_async_fd(&mut self) -> io::Result<&AsyncFd<Arc<OwnedFd>>> {
        loop {
            match self {
                // Keep the pending descriptor until the reactor accepts it. A
                // failed registration leaves the reader usable for a retry.
                Self::Pending(fd) => *self = Self::Registered(AsyncFd::new(fd.clone())?),
                Self::Registered(fd) => return Ok(fd),
            }
        }
    }
}

#[async_trait]
impl AsyncReader for RawFdAsyncReader {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, io::Error> {
        let async_fd = self.get_async_fd()?;
        loop {
            let mut guard = async_fd.readable().await?;
            // PTYs can return a few KiB at a time. Drain only what's ready, with no
            // await after the first byte: migration can cancel a pending read.
            let mut filled = 0;
            while let Ok(result) = guard.try_io(|inner| {
                unistd::read(inner.get_ref(), &mut buf[filled..]).map_err(io::Error::from)
            }) {
                match result {
                    Ok(0) => return Ok(filled),
                    Ok(n) => filled += n,
                    // Linux PTY masters report EIO when the last slave closes.
                    #[cfg(target_os = "linux")]
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(filled),
                    Err(e) if filled == 0 => return Err(e),
                    Err(e) => {
                        Err::<(), _>(e)
                            .with_context(|| format!("PTY read failed after {filled} bytes"))
                            .non_fatal();
                        return Ok(filled);
                    },
                }
                if filled == buf.len() {
                    return Ok(filled);
                }
            }
            if filled > 0 {
                return Ok(filled);
            }
        }
    }
}

/// Block until the child exits, reporting every stop and continue on the way.
///
/// `nix`'s `waitpid` reaps, so the caller's `Child` must not be waited on again.
///
/// The mirror of `pty_host::host::spawn_child_waiter`, polling while stopped for
/// the same reason: on XNU nothing wakes a blocking wait for a continue, so the
/// pane would never learn it had resumed. See that function for the detail.
fn wait_reporting_stops(
    child_pid: ProcessId,
    terminal_id: TerminalId,
    child_state_cb: Option<&ChildStateCb>,
) -> Option<i32> {
    let pid = crate::pty_host::process_pid(child_pid).ok()?;
    let flags = WaitPidFlag::WUNTRACED | WaitPidFlag::WCONTINUED;
    let mut stopped = false;
    loop {
        let flags = if stopped {
            flags | WaitPidFlag::WNOHANG
        } else {
            flags
        };
        let state = match waitpid(pid, Some(flags)) {
            Ok(WaitStatus::Exited(_, code)) => return Some(code),
            Ok(WaitStatus::Signaled(_, _, _)) => return None,
            Ok(WaitStatus::Stopped(_, _)) => ChildRunState::Stopped,
            Ok(WaitStatus::Continued(_)) => ChildRunState::Continued,
            // Only reachable while polling, and the only arm that sleeps.
            Ok(WaitStatus::StillAlive) => {
                std::thread::sleep(STOPPED_POLL_INTERVAL);
                continue;
            },
            // The ptrace statuses, which exist only on Linux — so on every
            // other platform the arms above are already exhaustive.
            #[allow(unreachable_patterns)]
            Ok(_) => continue,
            Err(nix::errno::Errno::EINTR) => continue,
            // Nothing left to wait for. Returning is the only safe answer: a
            // waiter that spun here would leave the pane open forever.
            Err(_) => return None,
        };
        stopped = matches!(state, ChildRunState::Stopped);
        if let Some(cb) = child_state_cb {
            cb(terminal_id, state);
        }
    }
}

fn handle_openpty(
    open_pty_res: OpenptyResult,
    mut cmd: RunCommand,
    quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    child_state_cb: Option<ChildStateCb>,
    terminal_id: TerminalId,
    child_env: &[(String, String)],
) -> Result<(OwnedFd, ProcessId)> {
    let err_context = |cmd: &RunCommand| {
        format!(
            "failed to open PTY for command '{}'",
            cmd.command.to_string_lossy()
        )
    };

    // primary side of pty and child fd
    let master = open_pty_res.master;
    let slave = open_pty_res.slave;

    if !command_exists(&cmd) {
        return Err(YinzError::CommandNotFound {
            terminal_id,
            command: cmd.command.to_string_lossy().to_string(),
        })
        .with_context(|| err_context(&cmd));
    }

    let mut command =
        yinz_process::command::prepare_command(&cmd).with_context(|| err_context(&cmd))?;
    command
        // The server may itself be running in a supervised pane. This
        // in-process fallback has no stable supervisor reference of its own,
        // and no broker token either: a server running inside a remote pane
        // would otherwise hand every pane the outer pane's token, and a hook
        // reads that before the pane id.
        .env_remove(crate::pty_host::PANE_REF_ENV_KEY)
        .env_remove("YINZ_AGENT_THEME_REF")
        .env_remove("YINZ_AGENT_THEME_HOST_PID")
        .env_remove(crate::pty_host::remote::broker::PANE_TOKEN_ENV)
        // Structured launches set this again through their env wrapper.
        .env_remove("YINZ_CLAUDE_INLINE_HOOKS")
        .envs(child_env.iter().map(|(name, value)| (name, value)))
        .env("YINZ_PANE_ID", format!("{}", terminal_id));
    let child = crate::pty_host::terminal::attach(&mut command, &slave, false)
        .and_then(|()| command.spawn())
        .map_err(|err| YinzError::PaneStartFailed {
            terminal_id,
            message: format!("failed to spawn command '{}': {err}", cmd.command.display()),
        })
        .with_context(|| err_context(&cmd))?;
    // It holds another copy of the slave, which would suppress the pane's EOF.
    drop(command);

    cmd.project_directory = None;
    let child_id = ProcessId::new(child.id());
    thread::spawn(move || {
        // `Child::wait` is `waitpid` without `WUNTRACED`, so it cannot tell a
        // stopped child from a busy one — and a `^Z`'d command pane looks
        // exactly like a hang. This waiter reaps the child and owns its exit status.
        let exit_status = wait_reporting_stops(child_id, terminal_id, child_state_cb.as_ref());
        drop(slave);
        quit_cb(PaneId::Terminal(terminal_id), exit_status, cmd);
    });

    Ok((master, child_id))
}

/// Spawns a new terminal from the parent terminal with [`termios`](termios::Termios)
/// `orig_termios`.
fn handle_terminal(
    cmd: RunCommand,
    orig_termios: Option<termios::Termios>,
    quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    child_state_cb: Option<ChildStateCb>,
    terminal_id: TerminalId,
    child_env: &[(String, String)],
    initial_size: Option<TerminalSize>,
) -> Result<(OwnedFd, ProcessId)> {
    let initial_size = initial_size.map(|size| Winsize {
        ws_col: size.cols,
        ws_row: size.rows,
        ws_xpixel: size.width_in_pixels.unwrap_or(0),
        ws_ypixel: size.height_in_pixels.unwrap_or(0),
    });
    let open_pty_res =
        crate::pty_host::terminal::open(initial_size.as_ref(), orig_termios.as_ref())
            .with_context(|| format!("failed to open PTY for command '{}'", cmd.command.display()))
            .context("failed to start pty")
            .context("failed to spawn child terminal")
            .to_log()?;
    handle_openpty(
        open_pty_res,
        cmd,
        quit_cb,
        child_state_cb,
        terminal_id,
        child_env,
    )
}

/// How a pane's pty is reached.
///
/// Deliberately an enum rather than an `Option<RawFd>`: a pane whose process
/// lives on another machine has no local descriptor, and every operation that
/// used to dereference one has to answer for that case. Keeping the arms
/// exhaustive means a new transport is a compile error at each site that must
/// handle it, rather than a silent fall-through to "no fd found" — or, worse, to
/// a descriptor or pid that belongs to something else entirely.
pub(crate) enum PaneTransport {
    /// The id is allocated but nothing is spawned yet (`reserve_terminal_id`).
    /// A pane sits here between being reserved and being started, and `hold_on_start`
    /// panes sit here indefinitely.
    /// Writes accept no bytes until a local or remote transport is registered,
    /// so the PTY writer retains input and retries after startup.
    Reserved,
    /// A pane that shows an app of a client. Nothing ever runs in it on this side, so what is
    /// written to it is dropped, and not kept for a later start.
    App,
    /// A pty master this server holds directly, whether it came from an
    /// in-process `openpty` or over `SCM_RIGHTS` from a local supervisor.
    /// Shared with the reader and in-flight writes so aborting a reader cannot
    /// leave a recycled descriptor number in the transport table.
    Local(Arc<OwnedFd>, TerminalSourceRef),
    /// A pty owned by a broker on another machine. There is no descriptor and no
    /// usable pid on this side; every operation is a frame on the connection.
    Remote(Arc<RemoteConn>, TerminalSourceRef),
}

impl PaneTransport {
    /// An owning reference to the local master descriptor, if this pane has one.
    ///
    /// Only for operations that are genuinely fd-shaped and have no meaning
    /// otherwise. Prefer matching exhaustively where a non-local pane needs its
    /// own answer rather than "no fd".
    fn local_fd(&self) -> Option<Arc<OwnedFd>> {
        match self {
            PaneTransport::Reserved | PaneTransport::App | PaneTransport::Remote(..) => None,
            PaneTransport::Local(fd, _) => Some(fd.clone()),
        }
    }

    fn remote(&self) -> Option<&Arc<RemoteConn>> {
        match self {
            PaneTransport::Reserved | PaneTransport::App | PaneTransport::Local(..) => None,
            PaneTransport::Remote(conn, _) => Some(conn),
        }
    }

    fn source_ref(&self) -> Option<&TerminalSourceRef> {
        match self {
            Self::Reserved | Self::App => None,
            Self::Local(_, reference) | Self::Remote(_, reference) => Some(reference),
        }
    }
}

/// The Unix PTY backend. Manages native PTY file descriptors and signals.
#[derive(Clone)]
pub(crate) struct UnixPtyBackend {
    // Serialize ownership changes through publication of a renamed session.
    ownership: Arc<Mutex<()>>,
    session_state: SessionState,
    orig_termios: Arc<Mutex<Option<termios::Termios>>>,
    terminal_id_to_transport: Arc<Mutex<BTreeMap<TerminalId, PaneTransport>>>,
    /// Latest content geometry, including while a transport is opening.
    /// Always lock the transport table before this map when changing either.
    terminal_sizes: Arc<Mutex<BTreeMap<TerminalId, TerminalSize>>>,
    next_terminal_id_counter: Arc<AtomicU32>,
    /// Whether panes are spawned under a detachable pty-host supervisor. Set once
    /// per session from config; see `ServerOsApi::set_pty_host_enabled`.
    pty_host_enabled: Arc<AtomicBool>,
    /// The binary to re-exec as a supervisor, resolved once here rather than per
    /// pane: `current_exe()` starts failing after the binary is replaced on disk
    /// (a package upgrade mid-session), and resolving it repeatedly would turn
    /// that into "no new panes" instead of one stale path.
    host_bin: Option<PathBuf>,
    /// Original client settings (or stdin's for direct server startup), converted
    /// once for local supervisors, which have no controlling terminal to sample.
    wire_termios: Option<WireTermios>,
    terminal_id_to_host: Arc<Mutex<BTreeMap<TerminalId, PtyHostHandle>>>,
    /// Populated only during an acknowledged shutdown, then consumed by its waiter.
    shutdown_processes: Arc<Mutex<Option<Vec<ProcessId>>>>,
    /// Told when any pane's root process stops or resumes. Registered once by the
    /// pty thread rather than passed per pane — see `ChildStateCb`.
    child_state_cb: Arc<Mutex<Option<ChildStateCb>>>,
    /// Told when a coding agent's hook in any remote pane reports an event.
    /// Registered once, like `child_state_cb`; handed to every remote reader.
    agent_report_cb: Arc<Mutex<Option<AgentReportCb>>>,
    /// This server's absolute data directory, exported to every local pane so its hooks can
    /// find the server's live update journal. Set once at session init.
    session_data_dir: Arc<OnceLock<PathBuf>>,
}

/// Try to write as many bytes from `buf` as possible to `fd` without blocking.
///
/// Loops on successful short writes and EINTR to drain as much as the kernel
/// will accept. On EAGAIN (fd buffer full), stops and returns how many bytes
/// were written so far (which may be 0). The caller is expected to re-queue
/// any unwritten remainder.
fn try_write_to_fd(fd: &impl AsFd, buf: &[u8]) -> Result<usize> {
    write_available(buf, |remaining| unistd::write(fd, remaining))
}

fn write_available(
    buf: &[u8],
    mut write: impl FnMut(&[u8]) -> nix::Result<usize>,
) -> Result<usize> {
    let mut written = 0;
    while written < buf.len() {
        match write(&buf[written..]) {
            Ok(0) => break, // fd returned 0 on non-empty buf; treat like EAGAIN
            Ok(n) => written += n,
            Err(nix::errno::Errno::EINTR) => continue,
            Err(nix::errno::Errno::EAGAIN) => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(written)
}

use yinz_runtime::own_binary::server_binary;

impl UnixPtyBackend {
    pub fn new() -> Result<Self, io::Error> {
        Self::with_termios(termios::tcgetattr(io::stdin()).ok())
    }

    /// The client terminal settings this backend hands to every local pane.
    #[cfg(test)]
    pub(crate) fn configured_termios(&self) -> Option<WireTermios> {
        self.wire_termios.clone()
    }

    pub fn with_termios(current_termios: Option<termios::Termios>) -> Result<Self, io::Error> {
        if current_termios.is_none() {
            log::warn!("Starting a server without a controlling terminal, using the default termios configuration.");
        }
        let wire_termios = current_termios.as_ref().map(WireTermios::from_termios);
        let host_bin = server_binary().cloned();
        Ok(Self {
            ownership: Arc::new(Mutex::new(())),
            session_state: SessionState::new(
                yinz_runtime::envs::get_session_name().unwrap_or_default(),
            ),
            orig_termios: Arc::new(Mutex::new(current_termios)),
            terminal_id_to_transport: Arc::new(Mutex::new(BTreeMap::new())),
            terminal_sizes: Arc::new(Mutex::new(BTreeMap::new())),
            next_terminal_id_counter: Arc::new(AtomicU32::new(0)),
            pty_host_enabled: Arc::new(AtomicBool::new(false)),
            host_bin,
            wire_termios,
            terminal_id_to_host: Arc::new(Mutex::new(BTreeMap::new())),
            shutdown_processes: Arc::new(Mutex::new(None)),
            child_state_cb: Arc::new(Mutex::new(None)),
            agent_report_cb: Arc::new(Mutex::new(None)),
            session_data_dir: Arc::new(OnceLock::new()),
        })
    }

    pub fn set_session_state(&mut self, session_state: SessionState) {
        self.session_state = session_state;
    }

    pub fn session_name(&self) -> yinz_types::internal_ids::SessionName {
        self.session_state.current()
    }

    /// Called once at session init, before any pane exists.
    pub fn set_session_data_dir(&self, dir: PathBuf) {
        if self.session_data_dir.set(dir).is_err() {
            log::warn!("session data directory was already set; keeping the first");
        }
    }

    /// Overrides for a local pane's inherited environment, under one read of the session name.
    fn pane_env(
        &self,
        session_name: &yinz_types::internal_ids::SessionName,
    ) -> Vec<(String, String)> {
        let mut env: Vec<_> = yinz_runtime::envs::child_session_env(session_name).into();
        // Always set, and empty when unknown, so a server running inside a pane never passes
        // on the outer session's directory. Reporters ignore an empty value.
        env.push((
            yinz_runtime::envs::SESSION_DATA_DIR_ENV_KEY.to_owned(),
            self.session_data_dir
                .get()
                .and_then(|dir| dir.to_str())
                .unwrap_or_default()
                .to_owned(),
        ));
        env
    }

    /// Called once at session init, when config is finally available. Env
    /// overrides win, because the config path needs a live session and is
    /// therefore useless for bisecting a startup problem.
    pub fn set_pty_host_enabled(&self, enabled: bool) {
        let enabled = if std::env::var_os("YINZ_DISABLE_PTY_HOST").is_some() {
            false
        } else if std::env::var_os("YINZ_ENABLE_PTY_HOST").is_some() {
            true
        } else {
            enabled
        };
        self.pty_host_enabled.store(enabled, Ordering::SeqCst);
    }

    /// Shut down the supervisor for a pane, if it has one.
    ///
    /// The lock is released before `terminate()` runs: that does a blocking write
    /// and we are usually on the pty thread, which must not stall behind another
    /// pane's teardown.
    fn terminate_host(&self, terminal_id: TerminalId) {
        let handle = self
            .terminal_id_to_host
            .lock()
            .ok()
            .and_then(|mut hosts| hosts.remove(&terminal_id));
        if let Some(mut handle) = handle {
            self.record_shutdown_processes(&handle).non_fatal();
            handle.terminate();
        }
    }

    /// Track only this shutdown, including panes still being spawned during teardown.
    pub fn begin_confirmed_pty_host_shutdown(&self) -> Result<()> {
        let hosts = self.terminal_id_to_host.lock().to_anyhow()?;
        *self.shutdown_processes.lock().to_anyhow()? = Some(
            hosts
                .values()
                .flat_map(|host| [host.host_pid, host.child_pid])
                .collect(),
        );
        Ok(())
    }

    fn record_shutdown_processes(&self, handle: &PtyHostHandle) -> Result<()> {
        if let Some(processes) = self.shutdown_processes.lock().to_anyhow()?.as_mut() {
            processes.extend([handle.host_pid, handle.child_pid]);
        }
        Ok(())
    }

    pub fn confirm_pty_host_shutdown(&self) -> Result<()> {
        let mut pending = self
            .shutdown_processes
            .lock()
            .to_anyhow()?
            .take()
            .unwrap_or_default();
        pending.sort_unstable();
        pending.dedup();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !pending.is_empty() {
            // A process that has exited can stay a zombie for as long as its parent, or init for
            // an adopted supervisor, takes to reap it. One that cannot be read stays pending.
            pending
                .retain(|pid| !matches!(yinz_process::liveness::has_exited(pid.get()), Ok(true)));
            if pending.is_empty() {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                bail!("owned pane teardown unconfirmed for processes {pending:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    pub fn question_supervisor(&self, id: TerminalId) -> Option<String> {
        Some(
            self.terminal_id_to_host
                .lock()
                .ok()?
                .get(&id)?
                .host_id
                .to_string(),
        )
    }

    pub fn remote_conn(&self, id: TerminalId) -> Option<Arc<RemoteConn>> {
        self.terminal_id_to_transport
            .lock()
            .ok()?
            .get(&id)?
            .remote()
            .cloned()
    }

    pub fn terminal_source_ref(&self, id: TerminalId) -> Option<TerminalSourceRef> {
        self.terminal_id_to_transport
            .lock()
            .ok()?
            .get(&id)?
            .source_ref()
            .cloned()
    }

    /// Terminate every supervisor this server still owns after pane teardown.
    pub fn shutdown_pty_hosts(&self) {
        let Ok(_ownership) = self.ownership.lock() else {
            return;
        };
        let handles = match self.terminal_id_to_host.lock() {
            Ok(mut hosts) => std::mem::take(&mut *hosts),
            Err(_) => return,
        };
        for (id, mut handle) in handles {
            self.forget_reserved_terminal_id(id);
            self.record_shutdown_processes(&handle).non_fatal();
            handle.terminate();
        }
    }

    /// Relabel this session's supervisors under `sockets`, the local socket dir.
    pub fn rename_pty_host_session(
        &self,
        sockets: &std::path::Path,
        old: &yinz_types::internal_ids::SessionName,
        new: &yinz_types::internal_ids::SessionName,
    ) -> Result<()> {
        self.rename_pty_host_session_in(&crate::pty_host::protocol::socket_dir(sockets), old, new)
    }

    fn rename_pty_host_session_in(
        &self,
        dir: &std::path::Path,
        old: &yinz_types::internal_ids::SessionName,
        new: &yinz_types::internal_ids::SessionName,
    ) -> Result<()> {
        let _ownership = self.ownership.lock().to_anyhow()?;
        let owned = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()?
            .values()
            .map(|handle| {
                handle.control_socket.clone().with_context(|| {
                    format!("supervisor {} has no socket for relabeling", handle.host_id)
                })
            })
            .collect::<Result<Vec<_>>>()?;
        crate::pty_host::cli::relabel_session_in(dir, &owned, old, new)?;
        // Spawn and adoption read this under the same lock. Publishing later on
        // the screen thread would leave a gap for a pane with the old name.
        self.session_state.set(new.clone());
        Ok(())
    }

    fn spawn_via_pty_host(
        &self,
        host_bin: &std::path::Path,
        cmd: &RunCommand,
        terminal_id: TerminalId,
        initial_size: Option<TerminalSize>,
    ) -> Result<pty_host_client::PendingHost> {
        // Kept here rather than left to the supervisor so that a mistyped command
        // still produces a synchronous `YinzError::CommandNotFound` — which is
        // what `pane_start_failure` in pty.rs shows the user inside the pane
        // rather than dying on — without paying for a process spawn.
        if !command_exists(cmd) {
            return Err(YinzError::CommandNotFound {
                terminal_id,
                command: cmd.command.to_string_lossy().to_string(),
            }
            .into());
        }
        // One read, so a rename cannot label the supervisor and the pane's env differently.
        let session_name = self.session_name();
        let env = self.pane_env(&session_name);
        pty_host_client::spawn(SpawnParams {
            host_bin,
            terminal_id,
            session_name: Some(session_name),
            cmd: cmd.clone(),
            termios: self.wire_termios.clone(),
            initial_size: initial_size.map(Into::into),
            // A local pane execs its command under its own name, as it always
            // has. Only the remote broker asks for a login shell's argv[0].
            arg0: None,
            // The inherited environment keeps its startup name after a rename.
            env,
            login_session: false,
            // This server listens for the stops job control makes possible and
            // can send `SIGCONT` back, so a pane that suspends is recoverable.
            job_control: true,
            broker_pane: None,
        })
    }

    /// Register the one callback that hears about every pane's suspend/resume.
    pub fn set_child_state_callback(&self, cb: ChildStateCb) {
        if let Ok(mut guard) = self.child_state_cb.lock() {
            *guard = Some(cb);
        }
    }

    fn child_state_cb(&self) -> Option<ChildStateCb> {
        self.child_state_cb.lock().ok()?.clone()
    }

    /// Register the one callback that hears every remote pane's agent reports.
    pub fn set_agent_report_callback(&self, cb: AgentReportCb) {
        if let Ok(mut guard) = self.agent_report_cb.lock() {
            *guard = Some(cb);
        }
    }

    fn agent_report_cb(&self) -> Option<AgentReportCb> {
        self.agent_report_cb.lock().ok()?.clone()
    }

    pub fn spawn_terminal(
        &self,
        cmd: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        terminal_id: TerminalId,
        initial_size: Option<TerminalSize>,
    ) -> Result<(Box<dyn AsyncReader>, ProcessId)> {
        let _ownership = self.ownership.lock().to_anyhow()?;
        // A re-run reuses the terminal_id, so an earlier supervisor for it would
        // otherwise be orphaned with nobody left holding its control channel.
        self.terminal_id_to_transport
            .lock()
            .to_anyhow()
            .context("reserve terminal transport for spawn")?
            .insert(terminal_id, PaneTransport::Reserved);
        self.terminate_host(terminal_id);
        let initial_size = self.terminal_size(terminal_id)?.or(initial_size);
        if let Some(size) = initial_size {
            anyhow::ensure!(
                size.is_positive(),
                "terminal startup requires positive rows and columns"
            );
        }

        if self.pty_host_enabled.load(Ordering::Relaxed)
            && let Some(host_bin) = self.host_bin.as_ref()
        {
            match self.spawn_via_pty_host(host_bin, &cmd, terminal_id, initial_size) {
                Ok(pending) => {
                    let spawned =
                        pending.finish(terminal_exit_callback(quit_cb), self.child_state_cb());
                    let master_fd = Arc::new(spawned.master);
                    let async_reader = Box::new(
                        RawFdAsyncReader::new(master_fd.clone())
                            .map_err(|e| anyhow!("failed to create async reader: {}", e))?,
                    ) as Box<dyn AsyncReader>;
                    let reference = TerminalSourceRef::Supervisor(spawned.handle.host_id.clone());
                    self.register_transport(
                        terminal_id,
                        PaneTransport::Local(master_fd, reference),
                    )?;
                    self.terminal_id_to_host
                        .lock()
                        .to_anyhow()?
                        .insert(terminal_id, spawned.handle);
                    return Ok((async_reader, spawned.child_pid));
                },
                Err(e) => {
                    if e.downcast_ref::<YinzError>().is_some() {
                        // CommandNotFound and friends are real answers, not
                        // supervisor trouble; do not paper over them.
                        return Err(e);
                    }
                    // Anything else — an upgraded binary, a protocol mismatch,
                    // a supervisor that would not start — should cost the user
                    // detachability, not the pane.
                    log::warn!(
                        "could not start a pty-host for pane {terminal_id} ({e:#}); \
                             falling back to an in-process pty"
                    );
                },
            }
        }

        let orig_termios = self
            .orig_termios
            .lock()
            .to_anyhow()
            .context("failed to lock orig_termios")?;
        let (pid_primary, child_pid) = handle_terminal(
            cmd,
            orig_termios.clone(),
            quit_cb,
            self.child_state_cb(),
            terminal_id,
            &self.pane_env(&self.session_name()),
            initial_size,
        )?;
        let pid_primary = Arc::new(pid_primary);
        let async_reader = Box::new(
            RawFdAsyncReader::new(pid_primary.clone())
                .map_err(|e| anyhow::anyhow!("failed to create async reader: {}", e))?,
        ) as Box<dyn AsyncReader>;
        self.register_transport(
            terminal_id,
            PaneTransport::Local(pid_primary, TerminalSourceRef::new_opaque()),
        )?;
        Ok((async_reader, child_pid))
    }

    /// Tell the pane's pty its new size, whichever transport holds it.
    ///
    /// Return transport failures, including panes with no pty yet (reserved or unknown).
    pub fn set_terminal_size(
        &self,
        terminal_id: TerminalId,
        cols: u16,
        rows: u16,
        width_in_pixels: Option<u16>,
        height_in_pixels: Option<u16>,
    ) -> Result<()> {
        let err_context = || {
            format!(
                "failed to set terminal id {} to size ({}, {})",
                terminal_id, rows, cols
            )
        };
        let transports = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .with_context(err_context)?;
        let transport = transports.get(&terminal_id).with_context(err_context)?;
        let size = TerminalSize {
            cols,
            rows,
            width_in_pixels,
            height_in_pixels,
        };
        if size.is_positive() {
            self.terminal_sizes
                .lock()
                .to_anyhow()?
                .insert(terminal_id, size);
            if let PaneTransport::Remote(conn, _) = transport {
                let conn = conn.clone();
                // Sending over a slow link must not hold every other pane's I/O.
                drop(transports);
                conn.resize(size.into())
                    .context("resize remote terminal")
                    .with_context(err_context)?;
            } else {
                Self::resize_transport(transport, size).with_context(err_context)?;
            }
        }
        Ok(())
    }

    pub fn terminal_size(&self, terminal_id: TerminalId) -> Result<Option<TerminalSize>> {
        Ok(self
            .terminal_sizes
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .copied())
    }

    fn resize_transport(transport: &PaneTransport, size: TerminalSize) -> Result<()> {
        match transport {
            PaneTransport::Reserved | PaneTransport::App => Ok(()),
            PaneTransport::Local(fd, _) => crate::pty_host::terminal::resize(
                fd,
                &Winsize {
                    ws_col: size.cols,
                    ws_row: size.rows,
                    ws_xpixel: size.width_in_pixels.unwrap_or(0),
                    ws_ypixel: size.height_in_pixels.unwrap_or(0),
                },
            )
            .context("resize local terminal"),
            PaneTransport::Remote(conn, _) => {
                conn.resize(size.into()).context("resize remote terminal")
            },
        }
    }

    fn register_transport(&self, terminal_id: TerminalId, transport: PaneTransport) -> Result<()> {
        let mut transports = self.terminal_id_to_transport.lock().to_anyhow()?;
        if let Some(size) = self.terminal_size(terminal_id)? {
            Self::resize_transport(&transport, size)
                .context("apply size received during terminal launch")?;
        }
        transports.insert(terminal_id, transport);
        Ok(())
    }

    pub fn take_remote_theme_change(
        &self,
        terminal_id: TerminalId,
    ) -> Option<Option<yinz_types::agent::theme::DetectedAgentTheme>> {
        self.terminal_id_to_transport
            .lock()
            .ok()?
            .get(&terminal_id)?
            .remote()?
            .take_theme_change()
    }

    pub fn take_resolved_theme(
        &self,
        terminal_id: TerminalId,
    ) -> Option<yinz_types::agent::theme::DetectedAgentTheme> {
        self.terminal_id_to_host
            .try_lock()
            .ok()?
            .get(&terminal_id)?
            .take_resolved_theme()
    }

    pub fn retain_agent_theme(
        &self,
        terminal_id: TerminalId,
        event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> Result<()> {
        let remote = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .and_then(|transport| transport.remote())
            .cloned();
        if let Some(conn) = remote {
            return conn.retain_agent_theme(event);
        }
        if let Some(host) = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()
            .context("lock pane supervisors for palette update")?
            .get_mut(&terminal_id)
        {
            host.retain_agent_theme(event)
                .context("update supervised pane palette")?;
        }
        Ok(())
    }

    pub fn write_to_tty_stdin(&self, terminal_id: TerminalId, buf: &[u8]) -> Result<usize> {
        let err_context = || format!("failed to write to stdin of TTY ID {}", terminal_id);

        // Resolved to a target before any I/O so the map lock is not held across
        // a write. Both arms honour the same contract `pty_writer` relies on:
        // the return is how many bytes were *accepted*, and a short count means
        // "ask again", never "written".
        enum Target {
            Local(Arc<OwnedFd>),
            Remote(Arc<RemoteConn>),
        }
        let target = match self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .with_context(err_context)?
            .get(&terminal_id)
        {
            Some(PaneTransport::Local(fd, _)) => Target::Local(fd.clone()),
            Some(PaneTransport::Remote(conn, _)) => Target::Remote(conn.clone()),
            // Local and remote panes can receive input before startup finishes.
            // Apply backpressure so the PTY writer retains it until registration.
            Some(PaneTransport::Reserved) => return Ok(0),
            Some(PaneTransport::App) => return Ok(buf.len()),
            None => {
                return Err(anyhow!("could not find raw file descriptor")).with_context(err_context)
            },
        };

        match target {
            Target::Local(fd) => try_write_to_fd(fd.as_ref(), buf).with_context(err_context),
            Target::Remote(conn) => conn.write_input(buf).with_context(err_context),
        }
    }

    pub fn tcdrain(&self, terminal_id: TerminalId) -> Result<()> {
        let err_context = || format!("failed to tcdrain to TTY ID {}", terminal_id);

        match self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .with_context(err_context)?
            .get(&terminal_id)
        {
            Some(PaneTransport::Local(fd, _)) => termios::tcdrain(fd).with_context(err_context),
            // "Wait until the kernel has handed every queued byte to the
            // terminal" does not survive the trip: the queue that matters is on
            // the far side, and answering would cost a round trip on the pty
            // thread to tell the caller something it cannot act on. Nothing
            // calls this today; a remote pane says "drained" rather than
            // pretending to a synchronisation it cannot provide.
            Some(PaneTransport::Remote(..)) => Ok(()),
            Some(PaneTransport::Reserved | PaneTransport::App) => Ok(()),
            None => Err(anyhow!("could not find raw file descriptor")).with_context(err_context),
        }
    }

    pub fn tcgetpgrp(&self, terminal_id: TerminalId) -> Option<i32> {
        let fd = self
            .terminal_id_to_transport
            .lock()
            .ok()?
            .get(&terminal_id)?
            .local_fd()?;
        unistd::tcgetpgrp(fd).ok().map(|pgid| pgid.as_raw())
    }

    pub fn kill(&self, pid: ProcessId) -> Result<()> {
        let _ = kill(crate::pty_host::process_pid(pid)?, Some(Signal::SIGHUP));
        Ok(())
    }

    pub fn force_kill(&self, pid: ProcessId) -> Result<()> {
        crate::pty_host::terminal::signal_group_or_leader(pid, Signal::SIGKILL)
    }

    pub fn send_sigint(&self, pid: ProcessId) -> Result<()> {
        crate::pty_host::terminal::signal_group_or_leader(pid, Signal::SIGINT)
    }

    /// Continue a stopped pane, the way a shell's `fg` does.
    ///
    /// Aimed at the *process group*, not the pid: `login_tty` made the child a
    /// session leader with `pgid == pid`, and `^Z` stopped everything in its
    /// foreground group, not just the leader. Continuing only the leader would
    /// leave the rest of a pipeline asleep. The bare pid is a fallback for the
    /// case where the child never got a group of its own.
    pub fn send_sigcont(&self, pid: ProcessId) -> Result<()> {
        crate::pty_host::terminal::signal_group_or_leader(pid, Signal::SIGCONT)
    }

    /// Adopt an already-connected remote pane: record its transport and hand
    /// back the reader `TerminalBytes` will drive.
    ///
    /// The handshake and `Spawn` exchange happen before this — by the time a
    /// pane exists, the far end has already confirmed the child is running, so
    /// there is no window in which a pane is on screen but unspawned.
    pub fn register_remote_terminal(
        &self,
        terminal_id: TerminalId,
        conn: Arc<RemoteConn>,
        read_socket: std::os::unix::net::UnixStream,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        cmd: RunCommand,
    ) -> Result<Box<dyn AsyncReader>> {
        let mut reader = crate::pty_host::remote::RemoteReader::new(conn.clone(), read_socket)
            .map_err(|e| anyhow!("failed to create a remote async reader: {e}"))?
            // The remote counterpart of the supervisor's reader thread: the
            // one thing that will tell the pty thread this pane has ended.
            .on_exit(terminal_id, cmd, terminal_exit_callback(quit_cb));
        if let Some(cb) = self.agent_report_cb() {
            reader = reader.on_agent_report(cb);
        }
        let reader = Box::new(reader) as Box<dyn AsyncReader>;
        // Reconnect replaces the sockets inside this connection, leaving this reference intact.
        let _ownership = self
            .ownership
            .lock()
            .to_anyhow()
            .context("lock remote pane registration")?;
        self.register_transport(
            terminal_id,
            PaneTransport::Remote(conn, TerminalSourceRef::new_opaque()),
        )?;
        Ok(reader)
    }

    /// Whether this pane's process lives on another machine.
    ///
    /// The question every pid-shaped operation has to ask first: `id_to_child_pid`
    /// holds nothing usable for a remote pane, and a pid from another machine
    /// names an unrelated local process rather than nothing at all.
    pub fn is_remote(&self, terminal_id: TerminalId) -> bool {
        self.terminal_id_to_transport
            .lock()
            .ok()
            .and_then(|t| t.get(&terminal_id).map(|t| t.remote().is_some()))
            .unwrap_or(false)
    }

    /// The last thing the broker reported about a remote pane, or `None` for a
    /// local one.
    ///
    /// Cached rather than queried: the caller is `update_and_report_cwds` on the
    /// pty thread, and a round trip over a link that may be dead is not
    /// something that thread can afford.
    pub fn remote_status(&self, terminal_id: TerminalId) -> Option<RemoteStatus> {
        self.terminal_id_to_transport
            .lock()
            .ok()?
            .get(&terminal_id)?
            .remote()
            .map(|conn| conn.status())
    }

    /// Every pane whose process lives on another machine.
    pub fn remote_pane_ids(&self) -> Vec<TerminalId> {
        self.terminal_id_to_transport
            .lock()
            .map(|t| {
                t.iter()
                    .filter(|(_, transport)| transport.remote().is_some())
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What git last said about a remote pane's working directory.
    pub fn remote_git_probe(
        &self,
        terminal_id: TerminalId,
        cwd: &str,
        refresh_token: Option<&str>,
    ) -> Result<Option<RemoteGitProbe>, String> {
        let conn = self
            .terminal_id_to_transport
            .lock()
            .map_err(|e| e.to_string())?
            .get(&terminal_id)
            .and_then(|transport| transport.remote())
            .cloned()
            .ok_or_else(|| format!("terminal pane {terminal_id} is not remote"))?;
        let mut probe = conn
            .git_probe_with_refresh(cwd, refresh_token)
            .map_err(|e| e.to_string())?;
        if let (Some(probe), Some(host)) = (&mut probe, conn.cmd().display_host()) {
            probe.host = host;
        }
        Ok(probe)
    }

    /// The machine a pane runs on, or `None` if it runs on this one.
    pub fn remote_host(&self, terminal_id: TerminalId) -> Option<String> {
        self.terminal_id_to_transport
            .lock()
            .ok()?
            .get(&terminal_id)?
            .remote()
            .and_then(|conn| conn.cmd().display_host())
    }

    /// Deliver a signal to a remote pane's child, by name rather than by pid.
    pub fn signal_remote_child(&self, terminal_id: TerminalId, signal: ChildSignal) -> Result<()> {
        let conn = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .and_then(|t| t.remote().cloned())
            .ok_or_else(|| anyhow!("pane {terminal_id} is not a remote pane"))?;
        conn.signal_child(signal)
    }

    pub fn reserve_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        let mut transports = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .context("reserve terminal identity")?;
        anyhow::ensure!(
            matches!(
                transports.get(&terminal_id),
                None | Some(PaneTransport::Reserved)
            ),
            "terminal_{terminal_id} already owns a transport"
        );
        transports.insert(terminal_id, PaneTransport::Reserved);
        Ok(())
    }

    /// Give a reserved terminal to an app of a client, so that nothing can start in it.
    pub fn give_terminal_to_app(&self, terminal_id: TerminalId) -> Result<()> {
        let mut transports = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .context("give a terminal to an app")?;
        match transports.get_mut(&terminal_id) {
            Some(transport @ PaneTransport::Reserved) => *transport = PaneTransport::App,
            _ => anyhow::bail!("terminal_{terminal_id} is not reserved"),
        }
        Ok(())
    }

    /// Only the quiescent migration PTY thread may request an existing identity.
    /// Preserve inherited YINZ_PANE_ID and durable plugin/agent references, while
    /// keeping subsequent ordinary allocation above every restored identifier.
    pub fn reserve_terminal_id_for_migration(&self, terminal_id: TerminalId) -> Result<()> {
        let _ownership = self
            .ownership
            .lock()
            .to_anyhow()
            .context("lock migration terminal reservation")?;
        let next = terminal_id
            .get()
            .checked_add(1)
            .context("migration terminal ID space exhausted")?;
        let mut transports = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .context("reserve migration terminal identity")?;
        anyhow::ensure!(
            !transports.contains_key(&terminal_id),
            "terminal_{terminal_id} is already reserved or owned by this session"
        );
        self.next_terminal_id_counter
            .fetch_max(next, Ordering::Relaxed);
        transports.insert(terminal_id, PaneTransport::Reserved);
        Ok(())
    }

    /// Give a reservation back without terminating anything.
    ///
    /// Deliberately not `clear_terminal_id`, which is the teardown funnel and
    /// would end whatever the id names. This is for an adoption that failed
    /// before it recorded a transport: the pane it was reaching for is still
    /// running somewhere, and must stay that way for the caller's rollback.
    pub fn forget_reserved_terminal_id(&self, terminal_id: TerminalId) {
        self.terminal_id_to_transport
            .lock()
            .to_anyhow()
            .map(|mut transports| {
                transports.remove(&terminal_id);
            })
            .context("forget terminal transport")
            .non_fatal();
        self.terminal_sizes
            .lock()
            .to_anyhow()
            .map(|mut sizes| {
                sizes.remove(&terminal_id);
            })
            .context("forget terminal dimensions")
            .non_fatal();
    }

    pub fn clear_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        self.remove_terminal(terminal_id, false)
    }

    /// Called only by an off-thread managed-launch cleanup owner. PID reuse is conservative:
    /// a still-live replacement cannot prove that the original processes exited.
    pub fn clear_terminal_id_confirmed(
        &self,
        terminal_id: TerminalId,
        child: Option<ProcessId>,
    ) -> Result<bool> {
        let remote = self.is_remote(terminal_id);
        let mut processes: Vec<_> = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .map(|host| vec![host.host_pid, host.child_pid])
            .unwrap_or_default();
        if let Some(child) = child {
            processes.push(child);
        }
        self.clear_terminal_id(terminal_id)
            .context("terminate owned launch transport")?;
        // The existing remote terminate message confirms sending, not reaping. Preserve
        // uncertainty rather than treating local transport removal as remote process exit.
        if remote || processes.is_empty() {
            return Ok(false);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut all_exited = true;
            for process in &processes {
                all_exited &= yinz_process::liveness::has_exited(process.get())
                    .context("confirm launch process exit")?;
            }
            if all_exited {
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            // These are external OS processes, without a shared condition variable.
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }

    /// Replace a held transport while preserving resizes for the next launch.
    pub fn reset_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        self.remove_terminal(terminal_id, true)
    }

    fn remove_terminal(&self, terminal_id: TerminalId, rerun: bool) -> Result<()> {
        let _ownership = self.ownership.lock().to_anyhow()?;
        // The single funnel for pane teardown: `Pty::close_pane` calls this, and
        // every path that closes a pane — ClosePane, CloseTab, spawn failures,
        // `Drop for Pty` at session shutdown — goes through it. Terminating here
        // means no changes are needed in pty.rs or screen.rs.
        let removed = {
            let mut transports = self.terminal_id_to_transport.lock().to_anyhow()?;
            if rerun {
                anyhow::ensure!(
                    !matches!(transports.get(&terminal_id), Some(PaneTransport::App)),
                    "terminal_{terminal_id} shows an app of a client, and nothing can start in it"
                );
                transports.insert(terminal_id, PaneTransport::Reserved)
            } else {
                self.terminal_sizes.lock().to_anyhow()?.remove(&terminal_id);
                transports.remove(&terminal_id)
            }
        };
        self.terminate_host(terminal_id);
        // A remote pane's supervisor is on the far machine, so `terminate_host`
        // above cannot reach it. Without this the pane would leave a live
        // process and a live broker behind on every ordinary close.
        if let Some(PaneTransport::Remote(conn, _)) = removed {
            conn.terminate()
                .with_context(|| format!("failed to terminate remote pane {terminal_id}"))?;
        }
        Ok(())
    }

    pub fn next_terminal_id(&self) -> Option<TerminalId> {
        self.next_terminal_id_counter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .ok()
            .map(TerminalId::new)
    }

    /// Give a pane's supervisor up without killing it, so another server can take
    /// it over. `clear_terminal_id` minus the `terminate_host`.
    ///
    /// The reader and transport share ownership of the master. Removing the
    /// transport closes it only after all in-flight reads and writes release it.
    pub fn release_terminal_for_warp(
        &self,
        terminal_id: TerminalId,
        budget: Duration,
    ) -> Result<ReleasedPane> {
        let ownership = self.ownership.lock().to_anyhow()?;
        // A remote pane is asked about first, because the miss below is not the
        // truth about one: its supervisor exists, it is simply on the far side
        // of a broker and was never going to be in this map.
        //
        // Bound to a `let` rather than matched in place, and not for style: the
        // guard on `terminal_id_to_transport` is a temporary of the expression
        // it is created in, and as an `if let` scrutinee it would live through
        // the whole body — including the release below, which takes the same
        // lock again to remove the pane. `std::sync::Mutex` is not reentrant,
        // so that was a deadlock on the pty thread for every remote pane ever
        // released. The `let` ends the guard's statement, and its life, here.
        let remote = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .and_then(|transport| transport.remote())
            .cloned();
        if let Some(conn) = remote {
            self.forget_reserved_terminal_id(terminal_id);
            drop(ownership);
            return self.release_remote_terminal_for_warp(terminal_id, conn, budget);
        }

        let handle = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()?
            .remove(&terminal_id)
            .ok_or_else(|| {
                anyhow!(
                    "terminal_{terminal_id} has no transferable pty-host supervisor; its process cannot be safely moved"
                )
            })?;
        self.forget_reserved_terminal_id(terminal_id);
        Ok(ReleasedPane::Local(handle.release()))
    }

    /// Whether [`Self::release_terminal_for_warp`] would work, asked while the
    /// pane is still whole.
    ///
    /// Deliberately every refusal that the release and `Screen::warp_address`
    /// between them can produce, in the same words, and deliberately nothing
    /// else: the release aborts the pane's reader task before it gets far enough
    /// to refuse, so a "no" raised there leaves a pane on screen with no process
    /// left to talk to. Asked here it costs the user an error message and nothing
    /// more.
    ///
    /// A remote pane mostly can only answer yes. Its supervisor is on the far
    /// side of a broker reached by ssh and a token, and whether that broker will
    /// confirm the handoff is not knowable without asking it — which is the
    /// release itself. That residual case is why callers still have to cope with
    /// a release that fails.
    ///
    /// The one thing that *is* knowable here is whether there is currently a
    /// path to that broker at all. A pane whose transport has been lost is in the
    /// hands of its reader, which reconnects it, and the release would abort that
    /// reader — killing a recovery that was working — only to fail on the same
    /// broken socket a moment later, leaving the pane stranded. Refusing while
    /// the pane is still whole costs the user a message and a retry; not
    /// refusing costs them the pane.
    pub fn check_terminal_can_be_warped(&self, terminal_id: TerminalId) -> Result<()> {
        let remote = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .and_then(|transport| transport.remote())
            .cloned();
        if let Some(conn) = remote {
            return conn.check_can_be_released();
        }

        let hosts = self.terminal_id_to_host.lock().to_anyhow()?;
        let handle = hosts.get(&terminal_id).ok_or_else(|| {
            anyhow!(
                "terminal_{terminal_id} has no transferable pty-host supervisor; its process cannot be safely moved"
            )
        })?;
        if handle.control_socket.is_none() {
            return Err(anyhow!(
                "the supervisor for this pane ({}) never bound a socket, so no other session \
                 can reach it — this usually means the runtime directory path is too long",
                handle.host_id
            ));
        }
        Ok(())
    }

    pub fn terminal_for_pane_ref(
        &self,
        reference: &yinz_types::internal_ids::SupervisorId,
    ) -> Result<Option<TerminalId>> {
        let hosts = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()
            .context("lock local pane supervisors")?;
        Ok(hosts
            .iter()
            .find_map(|(id, host)| (&host.host_id == reference).then_some(*id)))
    }

    pub fn terminal_migration_address(&self, terminal_id: TerminalId) -> Result<ReleasedPane> {
        self.check_terminal_can_be_warped(terminal_id)
            .context("preflight migration address")?;
        if let Some(conn) = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .get(&terminal_id)
            .and_then(PaneTransport::remote)
            .cloned()
        {
            return Ok(ReleasedPane::Remote(ReleasedRemotePane {
                host: conn.host().to_owned(),
                pane_token: conn.pane_token().to_owned(),
                received: conn.received(),
                discarded_input: 0,
                cmd: conn.cmd().clone(),
            }));
        }
        let hosts = self.terminal_id_to_host.lock().to_anyhow()?;
        let handle = hosts
            .get(&terminal_id)
            .context("terminal supervisor vanished during migration preflight")?;
        Ok(ReleasedPane::Local(
            yinz_process::pty_host::client::ReleasedPtyHost {
                host_id: handle.host_id.clone(),
                host_pid: handle.host_pid,
                control_socket: handle.control_socket.clone(),
            },
        ))
    }

    pub fn owns_terminal_for_migration(&self, terminal_id: TerminalId) -> Result<bool> {
        let _ownership = self
            .ownership
            .lock()
            .to_anyhow()
            .context("lock migration ownership")?;
        let local = self
            .terminal_id_to_host
            .lock()
            .to_anyhow()
            .context("inspect local migration ownership")?
            .contains_key(&terminal_id);
        let remote = self
            .terminal_id_to_transport
            .lock()
            .to_anyhow()
            .context("inspect remote migration ownership")?
            .get(&terminal_id)
            .and_then(PaneTransport::remote)
            .is_some();
        Ok(local || remote)
    }

    /// Hand a remote pane back to its broker for someone else to resume.
    ///
    /// `received` is sampled *before* the release rather than after, and that
    /// ordering is load-bearing. The broker replays from this number, and the
    /// pane's screen is serialized separately from the grid this side already
    /// filled; a byte has to be in exactly one of the two. The caller has
    /// already stopped the reader, so nothing can be counted between the sample
    /// and the release, and everything the pane produces after it is buffered on
    /// the broker for the replay.
    ///
    /// The pane leaves the transport table whether or not the release succeeded.
    /// A failure here means the broker did not confirm, so the pane may or may
    /// not be free — but this session has stopped reading it either way, and
    /// keeping a connection nothing drives would leave a pane that looks live
    /// and is not.
    fn release_remote_terminal_for_warp(
        &self,
        terminal_id: TerminalId,
        conn: Arc<RemoteConn>,
        budget: Duration,
    ) -> Result<ReleasedPane> {
        let received = conn.received();
        // Whichever is shorter. `REMOTE_RELEASE_TIMEOUT` is what one round trip
        // to a broker should ever need; the budget is what the caller is still
        // prepared to wait. Spending longer than the second would answer a
        // question nobody is listening for any more.
        let discarded_input = conn
            .release_for_warp(budget.min(REMOTE_RELEASE_TIMEOUT))
            .with_context(|| format!("failed to hand remote pane {terminal_id} over"))?;
        Ok(ReleasedPane::Remote(ReleasedRemotePane {
            host: conn.host().to_owned(),
            pane_token: conn.pane_token().to_owned(),
            received,
            discarded_input,
            cmd: conn.cmd().clone(),
        }))
    }

    /// Take a detached supervisor over into this session under a fresh terminal
    /// id — ids are per-server, so whatever the pane was called in the session it
    /// came from means nothing here.
    pub fn adopt_terminal(
        &self,
        control_socket: &std::path::Path,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let terminal_id = self
            .next_terminal_id()
            .ok_or_else(|| anyhow!("failed to allocate a terminal id"))?;
        self.reserve_terminal_id(terminal_id)?;
        match self.adopt_into_terminal_id(control_socket, terminal_id, quit_cb) {
            Ok(adopted) => Ok(adopted),
            Err(e) => {
                // Undo the reservation, but *not* through `clear_terminal_id` —
                // that terminates the supervisor, and a failed adoption must leave
                // it running for the next caller.
                self.forget_reserved_terminal_id(terminal_id);
                Err(e)
            },
        }
    }

    pub fn adopt_terminal_for_migration(
        &self,
        terminal_id: TerminalId,
        control_socket: &std::path::Path,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        self.reserve_terminal_id_for_migration(terminal_id)?;
        match self.adopt_into_terminal_id(control_socket, terminal_id, quit_cb) {
            Ok(adopted) => Ok(adopted),
            Err(error) => {
                self.forget_reserved_terminal_id(terminal_id);
                Err(error)
            },
        }
    }

    fn adopt_into_terminal_id(
        &self,
        control_socket: &std::path::Path,
        terminal_id: TerminalId,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let _ownership = self.ownership.lock().to_anyhow()?;
        let pending = pty_host_client::attach(pty_host_client::AttachParams {
            control_socket,
            terminal_id,
            session_name: Some(self.session_name()),
            broker_pane: None,
        })?;
        let mut attached = pending.finish(terminal_exit_callback(quit_cb), self.child_state_cb());
        let buffered = attached.take_replay();
        let master_fd = Arc::new(attached.master);
        let reader = Box::new(
            RawFdAsyncReader::new(master_fd.clone())
                .map_err(|e| anyhow!("failed to create async reader: {}", e))?,
        ) as Box<dyn AsyncReader>;
        let reference = TerminalSourceRef::Supervisor(attached.handle.host_id.clone());
        self.terminal_id_to_transport
            .lock()
            .to_anyhow()?
            .insert(terminal_id, PaneTransport::Local(master_fd, reference));
        self.terminal_id_to_host
            .lock()
            .to_anyhow()?
            .insert(terminal_id, attached.handle);
        Ok(AdoptedTerminal {
            terminal_id,
            reader,
            child_pid: Some(attached.child_pid),
            cmd: attached.cmd,
            buffered,
            child_exit_status: attached.status.child_exit_status,
        })
    }
}

#[cfg(test)]
#[path = "unit/pty_descriptor_tests.rs"]
mod pty_descriptor_tests;

#[cfg(test)]
#[path = "unit/os_input_output_unix_tests.rs"]
mod tests;

/// Adapt process terminal IDs at the server boundary.
fn terminal_exit_callback(
    callback: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
) -> crate::pty_host::client::QuitCb {
    Box::new(move |terminal_id, status, command| {
        callback(PaneId::Terminal(terminal_id), status, command);
    })
}

#[cfg(test)]
#[path = "unit/terminal_exit_callback_tests.rs"]
mod callback_tests;
