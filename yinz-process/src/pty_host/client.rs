//! Server side of the pty-host relationship: spawn a supervisor for a pane, take
//! the pty master it hands back, and translate its lifecycle messages into the
//! same `quit_cb` the in-process waiter thread used to invoke.

use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use yinz_types::agent::theme::DetectedAgentTheme;

type ResolvedTheme = Arc<Mutex<super::ThemeReplies>>;
use std::time::{Duration, Instant};
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::SupervisorId;
use yinz_types::internal_ids::TerminalId;

use nix::sys::signal::{kill, Signal};
use yinz_runtime::errors::prelude::*;
use {yinz_runtime::consts::VERSION, yinz_types::input::command::RunCommand};

use super::fdpass::{clear_cloexec, recv_fd};
use super::protocol::{
    self, read_msg, write_msg, AttachRefusal, HostStatus, HostToServerMsg, ServerToHostMsg,
    SpawnFailureKind, WireTermios, WireWinsize, CONTROL_FD, PROTOCOL_VERSION,
};
use super::remote::session::Owners;
use super::PTY_HOST_FLAG;

pub use yinz_process_api::{
    recovery_command, AgentReportCb, ChildRunState, ChildStateCb, QuitCb, ReleasedPane,
    ReleasedPtyHost, ReleasedRemotePane,
};

/// `spawn_terminal` runs synchronously on the pty thread, which also services
/// pane close, tab close and layout dumps. A supervisor that wedges during its
/// handshake must not take the session with it.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to let a supervisor wind itself down after `Terminate` before we
/// SIGKILL it. It gives its own child a 2s grace period first.
const HOST_EXIT_GRACE: Duration = Duration::from_secs(4);

pub struct SpawnParams<'a> {
    pub host_bin: &'a Path,
    pub terminal_id: TerminalId,
    pub session_name: Option<SessionName>,
    pub cmd: RunCommand,
    pub termios: Option<WireTermios>,
    pub initial_size: Option<WireWinsize>,
    /// See `ServerToHostMsg::Spawn::arg0`. `None` everywhere but the remote
    /// broker, which uses it to start a login shell.
    pub arg0: Option<String>,
    /// Overrides for the inherited environment, including the current local session
    /// identity or the remote broker's composed environment.
    pub env: Vec<(String, String)>,
    /// See `ServerToHostMsg::Spawn::login_session`. Only the remote broker sets
    /// it - a local pane is not a login and must not grow an `SSH_TTY`.
    pub login_session: bool,
    /// See `ServerToHostMsg::Spawn::job_control`. Set by the local server, which
    /// listens for the resulting stops; never by the broker, which does not.
    pub job_control: bool,
    /// See `ServerToHostMsg::Spawn::broker_pane`. `None` everywhere but the remote broker.
    pub broker_pane: Option<String>,
}

/// A supervisor that is up and has handed over its pty, but whose lifecycle
/// messages nobody is listening to yet.
///
/// Split out from `SpawnedHost` so that every fallible step happens *before* the
/// caller commits its `quit_cb`: if starting a supervisor fails, the caller still
/// owns the callback and can fall back to opening the pty in-process. Dropping a
/// `PendingHost` without calling `finish` kills the supervisor.
pub struct PendingHost {
    tracks_orphans: bool,
    control: Option<UnixStream>,
    reader_stream: Option<UnixStream>,
    host_child: Option<Child>,
    host_id: SupervisorId,
    host_pid: ProcessId,
    control_socket: Option<PathBuf>,
    master: Option<OwnedFd>,
    child_pid: ProcessId,
    terminal_id: TerminalId,
    cmd: RunCommand,
}

/// How this server can observe the supervisor process itself.
///
/// Only ever used for reaping. A supervisor's *death* is detected the same way
/// either side of this split: the control channel hits EOF.
enum HostProcess {
    /// We forked it, so we can and must `waitpid` it.
    Spawned(Child),
    /// Adopted over a named socket. Not our child — `waitpid` would return
    /// `ECHILD` — so its exit is observed from outside and the reaping is left to
    /// the process that started it, or to init once that has exited.
    Foreign,
}

impl PendingHost {
    pub fn finish(mut self, quit_cb: QuitCb, child_state_cb: Option<ChildStateCb>) -> SpawnedHost {
        let reported = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let resolved_theme = ResolvedTheme::default();
        let watched = spawn_reader_thread(
            resolved_theme.clone(),
            self.reader_stream
                .take()
                .expect("reader stream taken twice"),
            HostProcess::Spawned(self.host_child.take().expect("host child taken twice")),
            self.host_id.clone(),
            self.host_pid,
            self.terminal_id,
            self.cmd.clone(),
            quit_cb,
            child_state_cb,
            reported.clone(),
            released.clone(),
        );
        SpawnedHost {
            handle: PtyHostHandle {
                resolved_theme,
                host_id: std::mem::take(&mut self.host_id),
                host_pid: self.host_pid,
                child_pid: self.child_pid,
                control_socket: self.control_socket.take(),
                control: self.control.take().expect("control taken twice"),
                reported,
                released,
                watched,
                tracks_orphans: self.tracks_orphans,
            },
            master: self.master.take().expect("master taken twice"),
            child_pid: self.child_pid,
        }
    }
}

impl Drop for PendingHost {
    fn drop(&mut self) {
        if let Some(mut child) = self.host_child.take() {
            // Never consumed, so no reader thread will ever reap it.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub struct SpawnedHost {
    pub handle: PtyHostHandle,
    pub master: OwnedFd,
    pub child_pid: ProcessId,
}

/// The server's end of one supervisor. Dropping it does **not** kill the pane —
/// that is the whole point. Only `terminate()` does.
pub struct PtyHostHandle {
    pub(super) resolved_theme: ResolvedTheme,
    pub child_pid: ProcessId,
    pub host_id: SupervisorId,
    pub host_pid: ProcessId,
    pub control_socket: Option<PathBuf>,
    control: UnixStream,
    /// Set once the pane's exit has been reported, so `ChildExited` and an
    /// unexpected supervisor death cannot both fire `quit_cb`.
    reported: Arc<AtomicBool>,
    /// Set when the pane is being handed to someone else rather than closed, so
    /// the reader thread winds itself down instead of reaping the supervisor.
    released: Arc<AtomicBool>,
    /// Whether a thread is reading the supervisor's messages. Without one, nobody hears of the
    /// child's exit.
    watched: bool,
    tracks_orphans: bool,
}

#[cfg(test)]
impl PtyHostHandle {
    /// A handle with a socketpair where a supervisor would be, so a test can
    /// build the things that own one — `PaneSession`, mostly — without forking
    /// anything.
    ///
    /// The caller must keep the peer end alive for as long as the handle. A
    /// failed write in `terminate()` falls back to signalling `host_pid`, and
    /// this handle's is not a real supervisor's.
    pub(crate) fn for_test(control: UnixStream) -> Self {
        Self {
            resolved_theme: Default::default(),
            host_id: SupervisorId::new("test"),
            host_pid: ProcessId::new(std::process::id()),
            child_pid: ProcessId::new(std::process::id()),
            control_socket: None,
            control,
            reported: Arc::new(AtomicBool::new(false)),
            released: Arc::new(AtomicBool::new(false)),
            watched: true,
            tracks_orphans: false,
        }
    }
}

impl PtyHostHandle {
    pub fn take_resolved_theme(&self) -> Option<DetectedAgentTheme> {
        self.resolved_theme.lock().ok()?.take()
    }

    pub(super) fn broker_session(&mut self, attached: bool, owners: Owners) -> Result<()> {
        if !self.tracks_orphans {
            return Ok(());
        }
        self.control
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("bound broker session update")?;
        write_msg(
            &mut self.control,
            &ServerToHostMsg::BrokerSession {
                attached,
                owners: Some(owners),
            },
        )
        .context("report remote session ownership to supervisor")
    }

    pub fn is_watched(&self) -> bool {
        self.watched
    }

    /// Enrich the active launch without starting or ending a launch. The
    /// supervisor consumes this before EOF if the owning server crashes.
    pub fn retain_agent_theme(
        &mut self,
        event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> Result<()> {
        if !event.valid() {
            bail!("invalid agent palette update");
        }
        if event.snapshot.is_none()
            && !event
                .launch_id
                .starts_with(yinz_types::agent::theme::DETECTED_LAUNCH_PREFIX)
        {
            // The grid retires a remote subscription. Only the launcher
            // ends a managed palette on the supervisor's named socket.
            return Ok(());
        }
        if serde_json::to_vec(&event)
            .context("encode learned agent palette")?
            .len()
            > yinz_types::agent::theme::MAX_SNAPSHOT_BYTES
        {
            bail!("agent palette update exceeds metadata limit");
        }
        self.control
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("bound agent palette update")?;
        write_msg(&mut self.control, &ServerToHostMsg::AgentTheme(event))
            .context("send learned palette to supervisor")
    }

    /// Kill the pane's process and shut the supervisor down.
    ///
    /// Deliberately synchronous and deliberately not a channel send: this runs on
    /// paths that end with the server process exiting, and a queued message would
    /// die with it. A blocking `write` lands the bytes in the kernel socket
    /// buffer, and the supervisor reads them before it observes EOF — which is
    /// what makes "the server asked me to stop" distinguishable from "the server
    /// crashed" at all.
    pub fn terminate(&mut self) {
        // Suppress the synthesized close from the reader thread: this exit is
        // expected and the pane is already being torn down.
        self.reported.store(true, Ordering::SeqCst);
        let _ = self.control.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
        if let Err(e) = write_msg(&mut self.control, &ServerToHostMsg::Terminate) {
            log::warn!(
                "could not ask pty-host {} to terminate ({e:#}); killing it",
                self.host_id
            );
            super::process_pid(self.host_pid)
                .and_then(|pid| kill(pid, Some(Signal::SIGKILL)).context("failed to kill pty host"))
                .non_fatal();
        }
        // Unblocks the reader thread so it can reap the supervisor and exit.
        let _ = self.control.shutdown(Shutdown::Both);
    }

    /// Hand this pane's supervisor to someone else.
    ///
    /// The opposite of `terminate` in every way that matters: the supervisor and
    /// its child keep running, and the next owner picks them up with
    /// `attach()`. Two flags have to be set first, and both are load-bearing:
    ///
    /// * `reported`, so the reader thread's "the supervisor died without telling
    ///   us" fallback does not fire `quit_cb` and close the pane on its way out.
    ///   The pane is leaving, not dying.
    /// * `released`, so the reader thread skips `reap_host`, which waits
    ///   `HOST_EXIT_GRACE` for an exit that is never coming and then `SIGKILL`s.
    ///   Without it a warp would work, and four seconds later the pane would die
    ///   in the session that just adopted it.
    pub fn release(mut self) -> ReleasedPtyHost {
        self.let_go();
        ReleasedPtyHost {
            host_id: std::mem::take(&mut self.host_id),
            host_pid: self.host_pid,
            control_socket: self.control_socket.take(),
        }
    }

    /// What [`Self::release`] does to the supervisor, for an owner that cannot give the handle up.
    pub(super) fn let_go(&mut self) {
        self.reported.store(true, Ordering::SeqCst);
        self.released.store(true, Ordering::SeqCst);
        let _ = self.control.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
        if let Err(e) = write_msg(&mut self.control, &ServerToHostMsg::Release) {
            // Not fatal: the shutdown below detaches it anyway, just without the
            // ordering guarantee that makes a hand-off race-free.
            log::warn!(
                "could not tell pty-host {} it was released ({e:#}); \
                 it will notice when the channel closes",
                self.host_id
            );
        }
        // Acts on the socket rather than one descriptor, so the reader thread's
        // `try_clone` sees EOF too. Without this the supervisor keeps one live
        // dup, never leaves `Attached`, and refuses every attempt to attach.
        let _ = self.control.shutdown(Shutdown::Both);
    }
}

/// Spawn a supervisor for one pane and take the pty master back from it.
///
/// Any failure leaves nothing behind: the half-started supervisor is killed and
/// the caller is free to fall back to opening the pty in-process.
pub fn spawn(mut params: SpawnParams<'_>) -> Result<PendingHost> {
    let err_context = || {
        format!(
            "failed to start a pty-host for '{}'",
            params.cmd.command.to_string_lossy()
        )
    };

    let (server_end, host_end) = UnixStream::pair().with_context(err_context)?;

    let label = match params.session_name.as_ref().map(|name| name.as_str()) {
        Some(session) => format!("{session}/{}", params.terminal_id),
        None => format!("{}", params.terminal_id),
    };

    let host_raw = host_end.as_raw_fd();
    let mut command = Command::new(params.host_bin);
    command
        .arg(PTY_HOST_FLAG)
        .arg(&label)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if params.broker_pane.is_some() {
        command.arg(super::BROKER_PANE_FLAG);
    }
    unsafe {
        command.pre_exec(move || -> std::io::Result<()> {
            place_control_fd(host_raw)?;
            Ok(())
        });
    }
    let host_child = command.spawn().with_context(err_context)?;
    // The parent must not keep the supervisor's end open, or our own reads would
    // never see EOF when it dies.
    drop(host_end);

    let mut guard = HostGuard {
        child: Some(host_child),
    };

    let (child_pid, master, host_id, host_pid, control_socket, tracks_orphans) =
        handshake_and_spawn(&server_end, &params).with_context(err_context)?;
    params.cmd.project_directory = None;

    // Back to blocking reads now the handshake is done; the reader thread should
    // sit on this socket indefinitely.
    let _ = server_end.set_read_timeout(None);
    let _ = server_end.set_write_timeout(None);
    let reader_stream = server_end.try_clone().with_context(err_context)?;

    Ok(PendingHost {
        tracks_orphans,
        control: Some(server_end),
        reader_stream: Some(reader_stream),
        host_child: Some(guard.take()),
        host_id,
        host_pid,
        control_socket,
        master: Some(master),
        child_pid,
        terminal_id: params.terminal_id,
        cmd: params.cmd,
    })
}

/// Kills a half-started supervisor if we bail out before handing it over to the
/// reader thread.
struct HostGuard {
    child: Option<Child>,
}

impl HostGuard {
    fn take(&mut self) -> Child {
        self.child.take().expect("host child taken twice")
    }
}

impl Drop for HostGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn handshake_and_spawn(
    control: &UnixStream,
    params: &SpawnParams<'_>,
) -> Result<(
    ProcessId,
    OwnedFd,
    SupervisorId,
    ProcessId,
    Option<PathBuf>,
    bool,
)> {
    control
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("failed to bound the handshake")?;
    control
        .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("failed to bound the handshake")?;

    let mut stream = control;
    write_msg(
        &mut stream,
        &ServerToHostMsg::Hello {
            theme_replies: true,
            protocol_version: PROTOCOL_VERSION,
            yinz_version: VERSION.to_owned(),
        },
    )
    .context("failed to send Hello")?;

    let ack: HostToServerMsg = read_msg(&mut stream)
        .context("failed to read HelloAck")?
        .ok_or_else(|| anyhow!("pty-host closed the control channel during the handshake"))?;
    let HostToServerMsg::HelloAck {
        protocol_version,
        host_id,
        host_pid,
        control_socket,
        control_socket_error,
        ..
    } = ack
    else {
        return Err(anyhow!("expected HelloAck, got {ack:?}"));
    };
    if protocol_version != PROTOCOL_VERSION {
        // `current_exe()` re-execs whatever is on disk now, so a package upgrade
        // mid-session lands here. Not an error worth failing a pane over: the
        // caller falls back to opening the pty in-process.
        return Err(anyhow!(
            "pty-host speaks protocol v{protocol_version}, we speak v{PROTOCOL_VERSION}"
        ));
    }

    if params.broker_pane.is_some() && control_socket.is_none() {
        bail!(
            "cannot start a remote pane without a supervisor control socket. Check YINZ_SOCKET_DIR on the host. {}",
            control_socket_error.as_deref().unwrap_or("The supervisor could not bind its socket.")
        );
    }

    if let Some(directory) = &params.cmd.project_directory {
        write_msg(&mut stream, &ServerToHostMsg::ProjectDirectory)
            .context("announce project directory")?;
        super::fdpass::send_fd(control, directory.0.as_raw_fd())
            .context("send project directory")?;
    }
    write_msg(
        &mut stream,
        &ServerToHostMsg::Spawn {
            terminal_id: params.terminal_id.get(),
            session_name: params.session_name.clone(),
            cmd: params.cmd.clone(),
            termios: params.termios.clone(),
            initial_size: params.initial_size,
            arg0: params.arg0.clone(),
            env: params.env.clone(),
            login_session: params.login_session,
            job_control: params.job_control,
            broker_pane: params.broker_pane.clone(),
        },
    )
    .context("failed to send Spawn")?;

    let reply: HostToServerMsg = read_msg(&mut stream)
        .context("failed to read the spawn result")?
        .ok_or_else(|| anyhow!("pty-host closed the control channel during spawn"))?;
    match reply {
        HostToServerMsg::Spawned {
            child_pid,
            tracks_orphans,
        } => {
            let master = recv_fd(control).context("failed to take the pty master")?;
            Ok((
                child_pid,
                master,
                host_id,
                host_pid,
                control_socket,
                tracks_orphans,
            ))
        },
        HostToServerMsg::SpawnFailed { kind, message } => match kind {
            // Preserves the exact error eight call sites in pty.rs downcast for.
            // The server checks this before spawning a supervisor at all, so
            // reaching it means the command vanished in between.
            SpawnFailureKind::CommandNotFound => Err(YinzError::CommandNotFound {
                terminal_id: params.terminal_id,
                command: params.cmd.command.to_string_lossy().to_string(),
            }
            .into()),
            SpawnFailureKind::Other if params.cmd.project_directory.is_some() => {
                Err(YinzError::PaneStartFailed {
                    terminal_id: params.terminal_id,
                    message,
                }
                .into())
            },
            SpawnFailureKind::Other => Err(anyhow!("pty-host failed to spawn: {message}")),
        },
        other => Err(anyhow!("expected Spawned, got {other:?}")),
    }
}

/// How long to keep retrying an attach that is refused because someone is still
/// attached. A server that was `kill -9`'d leaves its supervisor holding a socket
/// it has not yet noticed is dead, and that takes a scheduling quantum, not a
/// human timescale.
const ATTACH_RETRY_WINDOW: Duration = Duration::from_millis(1000);
const ATTACH_RETRY_INTERVAL: Duration = Duration::from_millis(50);

pub struct AttachParams<'a> {
    pub control_socket: &'a Path,
    /// The terminal id this pane will have in the *adopting* session. Ids are
    /// per-server, so the one it had before means nothing here.
    pub terminal_id: TerminalId,
    pub session_name: Option<SessionName>,
    /// See `ServerToHostMsg::Attach::broker_pane`. `None` everywhere but the remote broker.
    pub broker_pane: Option<String>,
}

/// A supervisor that has handed its pty over to us, but whose lifecycle messages
/// nobody is listening to yet. The attach-side mirror of `PendingHost`.
pub struct PendingAttach {
    owners: Option<Owners>,
    orphaned_since: Option<Instant>,
    control: Option<UnixStream>,
    reader_stream: Option<UnixStream>,
    host_id: SupervisorId,
    host_pid: ProcessId,
    control_socket: PathBuf,
    master: Option<OwnedFd>,
    child_pid: ProcessId,
    terminal_id: TerminalId,
    cmd: RunCommand,
    buffered: Vec<u8>,
    dropped_bytes: u64,
    status: HostStatus,
}

impl PendingAttach {
    /// The command the supervisor reported, for rebuilding a `quit_cb` that holds
    /// or closes the pane the way the original did.
    pub fn cmd(&self) -> &RunCommand {
        &self.cmd
    }

    pub fn status(&self) -> &HostStatus {
        &self.status
    }

    pub fn finish(mut self, quit_cb: QuitCb, child_state_cb: Option<ChildStateCb>) -> AttachedHost {
        let reported = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let resolved_theme = ResolvedTheme::default();
        let watched = spawn_reader_thread(
            resolved_theme.clone(),
            self.reader_stream
                .take()
                .expect("reader stream taken twice"),
            HostProcess::Foreign,
            self.host_id.clone(),
            self.host_pid,
            self.terminal_id,
            self.cmd.clone(),
            quit_cb,
            child_state_cb,
            reported.clone(),
            released.clone(),
        );
        AttachedHost {
            owners: self.owners.take(),
            orphaned_since: self.orphaned_since,
            handle: PtyHostHandle {
                resolved_theme,
                tracks_orphans: self.orphaned_since.is_some(),
                host_id: std::mem::take(&mut self.host_id),
                host_pid: self.host_pid,
                child_pid: self.child_pid,
                control_socket: Some(std::mem::take(&mut self.control_socket)),
                control: self.control.take().expect("control taken twice"),
                reported,
                released,
                watched,
            },
            master: self.master.take().expect("master taken twice"),
            child_pid: self.child_pid,
            cmd: std::mem::take(&mut self.cmd),
            buffered: std::mem::take(&mut self.buffered),
            dropped_bytes: self.dropped_bytes,
            status: self.status.clone(),
        }
    }
}

/// Deliberately *not* a mirror of `Drop for PendingHost`, which kills the
/// supervisor it half-started. An attach that falls over halfway has not created
/// anything: the supervisor belonged to someone before us and, if we walk away,
/// belongs to whoever attaches next. Closing the socket is the whole job — that
/// puts it straight back to draining into its ring.
impl Drop for PendingAttach {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.shutdown(Shutdown::Both);
        }
    }
}

pub struct AttachedHost {
    pub(super) owners: Option<Owners>,
    pub(super) orphaned_since: Option<Instant>,
    pub handle: PtyHostHandle,
    pub master: OwnedFd,
    pub child_pid: ProcessId,
    pub cmd: RunCommand,
    /// What the child wrote while nobody was attached, as far as the supervisor kept it.
    pub buffered: Vec<u8>,
    /// How much of it, before `buffered`, the supervisor could not keep.
    pub dropped_bytes: u64,
    pub status: HostStatus,
}

impl AttachedHost {
    /// What to show in the new pane before any live output, so that the hand-off costs no bytes.
    /// If some were lost, it says so first.
    pub fn take_replay(&mut self) -> Vec<u8> {
        let mut buffered = std::mem::take(&mut self.buffered);
        if self.dropped_bytes == 0 {
            return buffered;
        }
        // Retain the loss notice with the replay itself, so migration journals
        // and rollback carry it too. CAN leaves an interrupted escape sequence
        // before printing the warning; preserve every byte the ring retained.
        let mut replay = format!(
            "\x18\x1b[0m\r\n\x1b[33m── {} bytes of output were lost while this pane was detached ──\x1b[0m\r\n",
            self.dropped_bytes
        )
        .into_bytes();
        replay.append(&mut buffered);
        replay
    }
}

/// Take over a detached supervisor and get its pty master.
///
/// The counterpart of `spawn`, and the same shape once the process exists:
/// handshake, then a descriptor over `SCM_RIGHTS`. Failure leaves the supervisor
/// exactly as it was found — running, detached, and available to the next caller.
pub fn attach(params: AttachParams<'_>) -> Result<PendingAttach> {
    let err_context = || {
        format!(
            "failed to attach to the pty-host at {}",
            params.control_socket.display()
        )
    };
    let deadline = Instant::now() + ATTACH_RETRY_WINDOW;
    loop {
        let control = connect_for_attach(params.control_socket).with_context(err_context)?;
        match attach_on(&params, control) {
            Ok(pending) => return Ok(pending),
            Err(e) => {
                let still_attached = matches!(
                    e.downcast_ref::<AttachRefusedError>(),
                    Some(AttachRefusedError {
                        reason: AttachRefusal::AlreadyAttached,
                        ..
                    })
                );
                if !still_attached || Instant::now() >= deadline {
                    return Err(e).with_context(err_context);
                }
                // The previous owner is on its way out but the supervisor has not
                // processed the closed channel yet. Give it a moment.
                std::thread::sleep(ATTACH_RETRY_INTERVAL);
            },
        }
    }
}

/// A refusal from the supervisor, kept typed so `attach` can tell "try again in a
/// moment" apart from "this will never work".
#[derive(Debug)]
struct AttachRefusedError {
    reason: AttachRefusal,
    message: String,
}

impl std::fmt::Display for AttachRefusedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the pty-host refused to hand the pane over: {}",
            self.message
        )
    }
}

impl std::error::Error for AttachRefusedError {}

/// Released hosts process one named connection per poll. Queue the attach behind a fresh
/// ownership query, then check the actual transfer too: a local adopter could have queued
/// between the two connects. No reader or orphan timer may start until both checks pass.
pub(super) fn attach_legacy(
    params: &AttachParams<'_>,
    expected: &HostStatus,
) -> Result<PendingAttach> {
    let token = params
        .broker_pane
        .as_deref()
        .context("missing broker token")?;
    let same_pane = |status: &HostStatus| {
        status.host_id == expected.host_id
            && status.host_pid == expected.host_pid
            && status.child_pid == expected.child_pid
    };
    let mut buffered = Vec::new();
    let mut dropped = 0u64;
    // Each transfer can contribute a 256 KiB ring. Bound both work and storage if a
    // continuously writing child keeps racing the handoff. A later scan can try again.
    for _ in 0..4 {
        let mut probe = connect_for_attach(params.control_socket)?;
        let control = connect_for_attach(params.control_socket)?;
        let before = query_on(&mut probe)?;
        anyhow::ensure!(
            same_pane(&before) && !before.attached && super::remote::owns_pane(&before, token),
            "legacy pane ownership changed before attach"
        );
        let mut pending = attach_on(params, control)?;
        let ack = pending.status();
        // Both releases include the displaced name here even though session_name now
        // describes the proposed owner. Dropping the pending attach returns the master.
        anyhow::ensure!(
            same_pane(ack)
                && ack.session_name.is_none()
                && ack.previous_sessions.as_deref() == Some(&[]),
            "legacy pane changed owners during attach"
        );
        let settled = if let Some(label) = &ack.broker_pane {
            anyhow::ensure!(label == token, "unexpected broker token after attach");
            true
        } else {
            // v0.1.2/3 may drain one last Master event after sending the fd. A Query in
            // the next poll observes that drain before we read anything off the master.
            let after = query(params.control_socket)?;
            anyhow::ensure!(
                same_pane(&after) && after.attached,
                "lost legacy pane after attach"
            );
            after.buffered_bytes == 0
        };
        buffered.append(&mut pending.buffered);
        dropped = dropped.saturating_add(pending.dropped_bytes);
        if settled {
            pending.buffered = buffered;
            pending.dropped_bytes = dropped;
            return Ok(pending);
        }
        // Closing the control channel detaches. The next Attach returns the late bytes.
    }
    bail!("legacy supervisor kept buffering output during attach")
}

fn connect_for_attach(socket: &Path) -> Result<UnixStream> {
    let control = UnixStream::connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    control
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("failed to bound the attach handshake")?;
    control
        .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("failed to bound the attach handshake")?;

    Ok(control)
}

fn attach_on(params: &AttachParams<'_>, control: UnixStream) -> Result<PendingAttach> {
    let mut stream = &control;
    write_msg(
        &mut stream,
        &ServerToHostMsg::Attach {
            theme_replies: true,
            protocol_version: PROTOCOL_VERSION,
            yinz_version: VERSION.to_owned(),
            terminal_id: params.terminal_id.get(),
            session_name: params.session_name.clone(),
            broker_pane: params.broker_pane.clone(),
        },
    )
    .context("failed to send Attach")?;

    let reply: HostToServerMsg = read_msg(&mut stream)
        .context("failed to read the attach result")?
        .ok_or_else(|| anyhow!("pty-host closed the connection during the attach"))?;
    let HostToServerMsg::AttachAck {
        protocol_version,
        host_id,
        host_pid,
        child_pid,
        cmd,
        status,
        buffered_base64,
        dropped_bytes,
        orphaned_for,
        owners,
        ..
    } = reply
    else {
        if let HostToServerMsg::AttachRefused { reason, message } = reply {
            return Err(AttachRefusedError { reason, message }.into());
        }
        return Err(anyhow!("expected AttachAck from the pty-host"));
    };
    if protocol_version != PROTOCOL_VERSION {
        return Err(anyhow!(
            "pty-host speaks protocol v{protocol_version}, we speak v{PROTOCOL_VERSION}"
        ));
    }
    let orphaned_since = orphaned_for.and_then(|age| Instant::now().checked_sub(age));

    let master = recv_fd(&control).context("failed to take the pty master")?;
    let buffered = protocol::decode_buffered(&buffered_base64)?;
    if dropped_bytes > 0 {
        log::warn!(
            "pty-host {host_id} dropped {dropped_bytes} bytes while it was detached; \
             this pane is missing part of its output"
        );
    }

    // Back to blocking reads now the handshake is done; the reader thread should
    // sit on this socket indefinitely.
    let _ = control.set_read_timeout(None);
    let _ = control.set_write_timeout(None);
    let reader_stream = control
        .try_clone()
        .context("failed to clone the control channel")?;

    Ok(PendingAttach {
        owners,
        orphaned_since,
        control: Some(control),
        reader_stream: Some(reader_stream),
        host_id,
        host_pid,
        control_socket: params.control_socket.to_path_buf(),
        master: Some(master),
        child_pid,
        terminal_id: params.terminal_id,
        cmd,
        buffered,
        dropped_bytes,
        status,
    })
}

/// Put the control socket on fd 3 for the supervisor to find after exec.
///
/// Runs between fork and exec, so it must stay to raw syscalls.
fn place_control_fd(host_raw: RawFd) -> std::io::Result<()> {
    if host_raw == CONTROL_FD {
        // `dup2(fd, fd)` is a no-op that does *not* clear FD_CLOEXEC, so the
        // supervisor would exec with fd 3 already closed and then block forever
        // on a read. Clear it explicitly instead.
        clear_cloexec(host_raw).map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        return Ok(());
    }
    if unsafe { libc::dup2(host_raw, CONTROL_FD) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn spawn_reader_thread(
    resolved_theme: ResolvedTheme,
    mut stream: UnixStream,
    host_process: HostProcess,
    host_id: SupervisorId,
    host_pid: ProcessId,
    terminal_id: TerminalId,
    cmd: RunCommand,
    quit_cb: QuitCb,
    child_state_cb: Option<ChildStateCb>,
    reported: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
) -> bool {
    std::thread::Builder::new()
        .name(format!("pty-host-{host_id}"))
        .spawn(move || {
            loop {
                match read_msg::<HostToServerMsg, _>(&mut stream) {
                    Ok(Some(HostToServerMsg::ChildExited { status })) => {
                        if !reported.swap(true, Ordering::SeqCst) {
                            quit_cb(terminal_id, status, cmd.clone());
                        }
                        // Keep reading: the supervisor lingers until it is told to
                        // go, and its EOF is what tells us the pane is finished.
                    },
                    Ok(Some(HostToServerMsg::ResolvedAgentTheme(launch))) => {
                        if let Ok(mut slot) = resolved_theme.lock() {
                            slot.remember(launch);
                        }
                    },
                    Ok(Some(HostToServerMsg::ChildStopped { .. })) => {
                        if let Some(cb) = child_state_cb.as_ref() {
                            cb(terminal_id, ChildRunState::Stopped);
                        }
                    },
                    Ok(Some(HostToServerMsg::ChildContinued)) => {
                        if let Some(cb) = child_state_cb.as_ref() {
                            cb(terminal_id, ChildRunState::Continued);
                        }
                    },
                    Ok(Some(other)) => {
                        log::debug!("pty-host {host_id} sent an unexpected {other:?}");
                    },
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("pty-host {host_id} control channel error: {e:#}");
                        break;
                    },
                }
            }
            if released.load(Ordering::SeqCst) {
                // Not a death: we handed this pane to another server, and the
                // supervisor is meant to outlive us. So no synthesized close and
                // emphatically no `reap_host` — its grace-then-SIGKILL would kill
                // the pane the new owner just adopted. Still wait, so it does not
                // zombie here when that owner eventually terminates it. The cost
                // is one parked thread per warped pane.
                if let HostProcess::Spawned(mut child) = host_process {
                    let _ = child.wait();
                }
                return;
            }
            // The supervisor is gone. If it died without reporting an exit, the
            // pane's child is now unsupervised and nobody will ever `waitpid` it,
            // so the pane would hang open forever. Close it out with an unknown
            // status rather than leaving a dead-looking live pane on screen.
            if !reported.swap(true, Ordering::SeqCst) {
                log::warn!("pty-host {host_id} died without reporting an exit status");
                quit_cb(terminal_id, None, cmd.clone());
            }
            reap_host(host_process, host_pid, &host_id);
        })
        .inspect_err(|e| log::error!("could not start the pty-host reader thread: {e}"))
        .is_ok()
}

/// Reap the supervisor so it does not become a zombie. A supervisor we spawned is
/// a direct child of ours, which is exactly what lets us do this — and why no
/// double fork.
///
/// An *adopted* supervisor is not our child, so `waitpid` would only return
/// `ECHILD`. It still has to be held to the same deadline, since this runs on the
/// paths where the pane really is finished. Its exit is observed from outside, and
/// counts even while its parent, or init, has yet to reap it: a zombie still
/// answers a null signal, and how soon it is reaped is not up to us.
fn reap_host(host_process: HostProcess, host_pid: ProcessId, host_id: &SupervisorId) {
    let Some(pid) = super::process_pid(host_pid).to_log().ok() else {
        return;
    };
    let mut host_process = host_process;
    let deadline = Instant::now() + HOST_EXIT_GRACE;
    loop {
        match &mut host_process {
            HostProcess::Spawned(child) => match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {},
                Err(e) => {
                    log::warn!("could not wait on pty-host {host_id}: {e}");
                    return;
                },
            },
            HostProcess::Foreign => {
                // An error leaves its state unknown, so it stays held to the deadline.
                if matches!(crate::liveness::has_exited(host_pid.get()), Ok(true)) {
                    return;
                }
            },
        }
        if Instant::now() >= deadline {
            log::warn!("pty-host {host_id} did not exit in time; killing it");
            let _ = kill(pid, Some(Signal::SIGKILL));
            if let HostProcess::Spawned(child) = &mut host_process {
                let _ = child.wait();
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether a socket file is left over from a supervisor that is gone.
///
/// Only a refused (or absent) connect proves that: anything else — a timeout, a
/// full backlog — can happen to a perfectly healthy supervisor, and treating that
/// as death would unlink the socket of a live pane.
pub fn socket_is_dead(socket: &Path) -> bool {
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => false,
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
        ),
    }
}

/// Ask a supervisor for its status over its named socket. Used by
/// `yinz pty-host list`.
pub fn query(socket: &Path) -> Result<super::protocol::HostStatus> {
    query_within(socket, HANDSHAKE_TIMEOUT)
}

/// [`query`], for a caller that cannot wait as long. `timeout` bounds each step of it.
pub(super) fn query_within(
    socket: &Path,
    timeout: Duration,
) -> Result<super::protocol::HostStatus> {
    use interprocess::local_socket::traits::Stream;
    let mut stream = yinz_ipc::consts::ipc_connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    stream
        .set_recv_timeout(Some(timeout))
        .context("bound supervisor query read")?;
    stream
        .set_send_timeout(Some(timeout))
        .context("bound supervisor query write")?;
    query_on(&mut stream)
}

fn query_on(stream: &mut (impl std::io::Read + std::io::Write)) -> Result<HostStatus> {
    write_msg(stream, &ServerToHostMsg::Query).context("failed to send Query")?;
    match read_msg::<HostToServerMsg, _>(stream).context("failed to read Status")? {
        Some(HostToServerMsg::Status(status)) => Ok(status),
        Some(_) => Err(anyhow!("expected Status from the pty-host")),
        None => Err(anyhow!("pty-host closed the connection without replying")),
    }
}

/// Relabel on a separate connection so the lifecycle reader cannot consume the ack.
/// The caller must preflight `supports_relabel` before sending this message.
pub fn relabel_via_socket(
    socket: &Path,
    expected_session: &SessionName,
    session_name: &SessionName,
    detached_only: bool,
) -> Result<()> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("relabel read timeout")?;
    stream
        .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("relabel write timeout")?;
    write_msg(
        &mut stream,
        &ServerToHostMsg::Relabel {
            expected_session: expected_session.clone(),
            session_name: session_name.clone(),
            detached_only,
        },
    )
    .context("failed to send Relabel")?;
    match read_msg::<HostToServerMsg, _>(&mut stream)
        .context("failed to read relabel acknowledgement; ownership may have changed")?
    {
        Some(HostToServerMsg::Relabelled) => Ok(()),
        Some(HostToServerMsg::RelabelRefused { message }) => Err(anyhow!(message)),
        other => Err(anyhow!(
            "expected relabel acknowledgement, got {other:?}; ownership may have changed"
        )),
    }
}

/// Ask a supervisor to shut down over its named socket. Used by
/// `yinz pty-host kill`.
pub fn terminate_via_socket(socket: &Path) -> Result<super::protocol::HostStatus> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("bound supervisor termination reply")?;
    stream
        .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
        .context("bound supervisor termination request")?;
    write_msg(&mut stream, &ServerToHostMsg::Terminate).context("failed to send Terminate")?;
    match read_msg::<HostToServerMsg, _>(&mut stream).context("failed to read Status")? {
        Some(HostToServerMsg::Status(status)) => Ok(status),
        Some(other) => Err(anyhow!("expected Status, got {other:?}")),
        None => Err(anyhow!("pty-host closed the connection without replying")),
    }
}

#[cfg(test)]
#[path = "../unit/pty_host_client_tests.rs"]
pub(in crate::pty_host) mod pty_host_client_tests;
