//! The server OS boundary shared by the real backend and test fakes.
//! The backend in `yinz-server-os` implements ptys, supervisors, and client socket writers.

use crate::{ClientId, PaneId};
use yinz_types::internal_ids::TerminalId;
use yinz_types::internal_ids::{ProcessId, SessionName, SupervisorId};

use interprocess::local_socket::Stream as LocalSocketStream;

pub use yinz_process_api::{
    AgentReportCb, AsyncReader, ChildRunState, ChildSignal, ChildStateCb, ReleasedPane,
    ReleasedPtyHost, ReleasedRemotePane, RemoteGitProbe, RemoteStatus, SshOptions,
};
use yinz_types::data::RemotePaneHandoff;

use yinz_runtime::errors::prelude::*;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::ServerToClientMsg, yinz_types::data::Palette,
    yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction,
};

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub use async_trait::async_trait;

/// How far behind a client's writer is: what the screen consults before rendering
/// another frame for it. See `ClientTransport::client_render_backlog_and_notify`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderBacklog {
    /// Full `Render` frames and coalesced pane snapshots queued behind the message
    /// being written, if any. Both are produced by the screen's render pass.
    pub queued_renders: usize,
}

/// Called when a client's render queue drains below the threshold it was armed at, or closes.
/// Shared, so one notifier serves every client a render pass arms.
pub type RenderReady = std::sync::Arc<dyn Fn() + Send + Sync>;

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct ResolvedSpawn {
    pub terminal_id: TerminalId,
    pub initial_size: Option<yinz_types::pane_size::TerminalSize>,
    pub command: RunCommand,
    pub rerun_command: RunCommand,
    /// `None` for a command that runs on this machine once resolved.
    pub endpoint: Option<RemoteEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEndpoint {
    pub host: String,
    pub ssh_options: SshOptions,
}

/// A supervisor this server has just taken over, and everything the caller needs
/// to give it a pane.
pub struct AdoptedTerminal {
    pub terminal_id: TerminalId,
    pub reader: Box<dyn AsyncReader>,
    /// `None` for a pane adopted from another machine. Its child's pid is
    /// meaningful only there, and recording one here would put it in
    /// `id_to_child_pid`, where every consumer would act on it locally.
    pub child_pid: Option<ProcessId>,
    /// The command the supervisor is running, for rebuilding a `quit_cb` that
    /// holds or closes the pane the way the original did.
    pub cmd: RunCommand,
    /// Output produced while nobody was attached, to be replayed into the pane
    /// before any live bytes.
    pub buffered: Vec<u8>,
    /// `Some` if the child has already exited — the pane should arrive held.
    pub child_exit_status: Option<Option<i32>>,
}

/// A null `AsyncReader` for held panes (produces EOF immediately).
pub struct NullAsyncReader;

#[async_trait]
impl AsyncReader for NullAsyncReader {
    async fn read(&mut self, _buf: &mut [u8]) -> Result<usize, io::Error> {
        Ok(0) // EOF
    }
}

/// Reading, writing, and resizing an existing terminal.
pub trait TerminalIo: Send + Sync {
    fn set_terminal_size_using_terminal_id(
        &self,
        id: TerminalId,
        cols: u16,
        rows: u16,
        width_in_pixels: Option<u16>,
        height_in_pixels: Option<u16>,
    ) -> Result<()>;
    /// Write bytes to the standard input of the virtual terminal referred to by `terminal_id`.
    fn write_to_tty_stdin(&self, terminal_id: TerminalId, buf: &[u8]) -> Result<usize>;
    /// Wait until all output written to the terminal has been transmitted.
    fn tcdrain(&self, terminal_id: TerminalId) -> Result<()>;
    fn cache_resizes(&mut self) {}
    fn apply_cached_resizes(&mut self) -> Vec<(TerminalId, u16, u16)> {
        Vec::new()
    }
}

/// Allocating terminals and controlling their child processes.
pub trait TerminalProcesses: Send + Sync {
    /// Spawn a new terminal, with a terminal action. The returned tuple contains:
    /// - the terminal identity
    /// - an async reader for the PTY output
    /// - the child process identity, if available
    fn spawn_terminal(
        &self,
        terminal_action: TerminalAction,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        default_editor: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)>;
    fn resolve_spawn(
        &self,
        _terminal_id: TerminalId,
        _terminal_action: TerminalAction,
        _default_editor: Option<PathBuf>,
        _report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        Err(anyhow!("this backend does not support remote panes"))
    }
    fn spawn_resolved(
        &self,
        _resolved: ResolvedSpawn,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        Err(anyhow!("this backend does not support remote panes"))
    }
    /// Reserve an identity without opening a terminal.
    fn reserve_terminal_id(&self) -> Result<TerminalId> {
        Err(anyhow!(
            "this backend does not support reserving terminal IDs"
        ))
    }
    /// Give a reserved identity to an app of a client. Nothing can start in it any more, and what
    /// is written to it is dropped.
    fn give_terminal_to_app(&self, _terminal_id: TerminalId) -> Result<()> {
        Err(anyhow!("this backend does not support panes for apps"))
    }
    /// Terminate the process with process ID `pid`. (SIGHUP)
    fn kill(&self, pid: ProcessId) -> Result<()>;
    /// Terminate the process with process ID `pid`. (SIGKILL)
    fn force_kill(&self, pid: ProcessId) -> Result<()>;
    /// Send SIGINT to the process with process ID `pid`
    fn send_sigint(&self, pid: ProcessId) -> Result<()>;
    /// Continue a stopped process group, the way a shell's `fg` does.
    fn send_sigcont(&self, pid: ProcessId) -> Result<()>;
    fn re_run_command_in_terminal(
        &self,
        terminal_id: TerminalId,
        run_command: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)>;
    fn resolve_rerun(
        &self,
        _terminal_id: TerminalId,
        _run_command: RunCommand,
        _report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        Err(anyhow!("this backend does not support remote panes"))
    }
    fn rerun_resolved(
        &self,
        _resolved: ResolvedSpawn,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        Err(anyhow!("this backend does not support remote panes"))
    }
    fn clear_terminal_id(&self, terminal_id: TerminalId) -> Result<()>;
    /// Managed-launch cleanup runs off the PTY loop. True requires confirmed process exit;
    /// sending a terminate request alone is insufficient evidence.
    fn clear_terminal_id_confirmed(
        &self,
        terminal_id: TerminalId,
        _child: Option<yinz_types::internal_ids::ProcessId>,
    ) -> Result<bool> {
        self.clear_terminal_id(terminal_id)
            .context("request managed terminal teardown")?;
        Ok(false)
    }
}

/// The identity of a registered pane transport for source-based agent launches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalSourceRef {
    Supervisor(SupervisorId),
    Opaque(uuid::Uuid),
}

impl TerminalSourceRef {
    pub fn new_opaque() -> Self {
        Self::Opaque(uuid::Uuid::new_v4())
    }

    /// Decode the reference carried in builtin plugin configuration.
    pub fn parse(reference: &str) -> Option<Self> {
        if reference.len() == 12 && reference.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            // Supervisor IDs are lowercase; compare a hand-written reference the same way.
            Some(Self::Supervisor(SupervisorId::new(
                reference.to_ascii_lowercase(),
            )))
        } else {
            uuid::Uuid::parse_str(reference).ok().map(Self::Opaque)
        }
    }
}

impl std::fmt::Display for TerminalSourceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Supervisor(id) => id.fmt(f),
            Self::Opaque(id) => id.fmt(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSource {
    pub terminal_id: TerminalId,
    pub reference: TerminalSourceRef,
}

impl TerminalSource {
    pub fn pane_id(&self) -> PaneId {
        PaneId::Terminal(self.terminal_id)
    }
}

/// Supervised terminal lifecycle, callbacks, and ownership transfers.
pub trait TerminalSupervision: Send + Sync {
    /// The source reference for the transport currently registered to this terminal.
    fn terminal_source_ref(&self, _terminal_id: TerminalId) -> Option<TerminalSourceRef> {
        None
    }
    /// The terminal this server currently owns for an exact local pane reference.
    fn terminal_for_pane_ref(
        &self,
        _reference: &yinz_types::internal_ids::SupervisorId,
    ) -> Result<Option<TerminalId>> {
        Ok(None)
    }
    /// Register the callback told whenever a pane's root process stops or
    /// resumes.
    ///
    /// A default no-op rather than a required method: only the real Unix backend
    /// can observe this, and no test fake has anything to say about it.
    fn set_child_state_callback(&self, _cb: ChildStateCb) {}
    /// Register the callback told whenever a coding agent's hook in a remote
    /// pane reports an event. A default no-op for the same reason as
    /// `set_child_state_callback`.
    fn set_agent_report_callback(&self, _cb: AgentReportCb) {}
    /// Stable local supervisor identity for provider question endpoints.
    fn question_supervisor(&self, _id: TerminalId) -> Option<String> {
        None
    }
    /// Where the open questions of this pane can be looked up and answered. That is its local
    /// supervisor, or for a pane on another machine an endpoint of this server.
    fn question_endpoint(&self, id: TerminalId) -> Option<String> {
        self.question_supervisor(id)
    }
    /// Whether new panes get a detachable pty-host supervisor. Config only
    /// arrives with the first client, long after the backend is built, so this is
    /// set once at session init. Defaulted so mock implementations are unaffected.
    fn set_pty_host_enabled(&self, _enabled: bool) {}
    /// This server's absolute data directory, exported to local panes so their agent hooks
    /// can find its live update journal. Set once at session init, before any pane exists.
    fn set_session_data_dir(&self, _dir: PathBuf) {}
    /// The session's paths and host identity, for spawns that read either. Set once at session
    /// init, before any pane exists.
    fn set_runtime_context(&self, _context: std::sync::Arc<yinz_runtime::RuntimeContext>) {}
    /// Terminate every pty-host supervisor this server owns, on the way out.
    fn shutdown_pty_hosts(&self) {}
    fn begin_confirmed_pty_host_shutdown(&self) -> Result<()> {
        Ok(())
    }
    fn confirm_pty_host_shutdown(&self) -> Result<()> {
        Ok(())
    }
    /// Install this server's identity before workers clone the backend.
    fn set_session_state(&mut self, _state: yinz_runtime::envs::SessionState) {}
    /// Relabel local supervisors before publishing a session rename.
    fn rename_pty_host_session(&self, _old: &SessionName, _new: &SessionName) -> Result<()> {
        Ok(())
    }
    /// Terminate the unattached supervisors labelled with `session`, on the way
    /// out of a `KillSession` only. They are what an earlier incarnation of this
    /// session left behind when it died without shutting down; killing the
    /// session by name is the user saying those panes are done too.
    fn terminate_orphaned_pty_hosts(
        &self,
        _session: &str,
        _progress: &mut dyn FnMut(),
    ) -> Result<()> {
        Ok(())
    }
    /// Hand a pane's supervisor over without killing it, so another session can
    /// take the running process. Defaulted to an error rather than a no-op: a
    /// backend that cannot do this must refuse the warp, not silently succeed and
    /// lose the pane.
    ///
    /// `budget` is how long this may block. It is not advisory: it is what is
    /// left of the warp caller's own timeout, and a release that runs past it
    /// completes into a channel nobody is reading, leaving the pane's process
    /// running with nothing watching it. A backend that cannot finish inside the
    /// budget must return an error saying so rather than take longer.
    fn release_terminal_for_warp(
        &self,
        _terminal_id: TerminalId,
        _budget: Duration,
    ) -> Result<ReleasedPane> {
        Err(anyhow!(
            "this backend does not support moving panes between sessions"
        ))
    }
    /// Whether [`Self::release_terminal_for_warp`] would work, asked before
    /// anything has been let go.
    ///
    /// Everything the release can refuse for is knowable in advance, and it has
    /// to be asked in advance: by the time the release runs, the pane's reader
    /// task has been aborted and this server's dup of its master closed, so a
    /// refusal after that point leaves a pane on screen that no longer has a
    /// process to talk to. Must not change anything — it is asked precisely so
    /// that a "no" costs the user nothing. Only a disconnected remote pane that
    /// had stopped reconnecting tries again, so that a later answer can be "yes".
    fn check_terminal_can_be_warped(&self, _terminal_id: TerminalId) -> Result<()> {
        Err(anyhow!(
            "this backend does not support moving panes between sessions"
        ))
    }
    /// Recovery address without releasing ownership. The caller pauses its
    /// output reader first when it needs a stable remote replay offset.
    fn terminal_migration_address(&self, _terminal_id: TerminalId) -> Result<ReleasedPane> {
        Err(anyhow!(
            "this backend does not support durable session migration"
        ))
    }
    /// Whether this process still holds a supervisor/remote transport. Errors
    /// are distinct from absence: recovery must never infer release from a
    /// failed status query or from human-readable error text.
    fn owns_terminal_for_migration(&self, _terminal_id: TerminalId) -> Result<bool> {
        Err(anyhow!("this backend cannot reconcile migration ownership"))
    }
    /// Whether the supervisor process that a release named has exited. A process that was given
    /// the same pid since counts as the supervisor, so only `true` proves anything.
    fn released_supervisor_exited(&self, _host_pid: ProcessId) -> Result<bool> {
        Err(anyhow!("this backend cannot inspect a released supervisor"))
    }
    /// What tells this process from a later one with the same pid. An error if it has exited.
    fn process_incarnation(
        &self,
        _pid: ProcessId,
    ) -> Result<yinz_types::session_migration::ProcessIncarnation> {
        Err(anyhow!("this backend cannot identify a process"))
    }
    fn reserve_terminal_id_for_migration(&self, _terminal_id: TerminalId) -> Result<()> {
        Err(anyhow!(
            "this backend cannot preserve migration terminal identities"
        ))
    }
    fn adopt_terminal_for_migration(
        &self,
        _terminal_id: TerminalId,
        _control_socket: &Path,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        Err(anyhow!(
            "this backend cannot adopt a preserved terminal identity"
        ))
    }
    fn adopt_remote_terminal_for_migration(
        &self,
        _terminal_id: TerminalId,
        _handoff: &RemotePaneHandoff,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        Err(anyhow!(
            "this backend cannot adopt a preserved remote terminal identity"
        ))
    }
    /// Take a detached supervisor over into this session under a fresh terminal id.
    fn adopt_terminal(
        &self,
        _control_socket: &Path,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        Err(anyhow!(
            "this backend does not support adopting panes from another session"
        ))
    }
    /// Take a released *remote* pane over into this session under a fresh
    /// terminal id, by resuming it on the broker that has been holding it.
    fn adopt_remote_terminal(
        &self,
        _handoff: &RemotePaneHandoff,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        Err(anyhow!(
            "this backend does not support adopting remote panes from another session"
        ))
    }
}

/// Queries and signals for processes running on another machine.
pub trait RemotePanes: Send + Sync {
    /// Whether this pane's process lives on another machine.
    ///
    /// The question every pid-shaped operation has to ask first. `id_to_child_pid`
    /// holds nothing usable for a remote pane, and a pid from another machine is
    /// worse than no pid: it will happily name an unrelated *local* process, so
    /// a `kill` meant for a pane lands somewhere else entirely.
    fn is_remote_pane(&self, _terminal_id: TerminalId) -> bool {
        false
    }
    /// What the far side last reported about a remote pane: the cwd and
    /// foreground command the local `sysinfo` and `tcgetpgrp` cannot see.
    fn remote_pane_status(&self, _terminal_id: TerminalId) -> Option<RemoteStatus> {
        None
    }
    /// Signal a remote pane's child, by name rather than by pid.
    fn signal_remote_child(&self, _terminal_id: TerminalId, _signal: ChildSignal) -> Result<()> {
        Err(anyhow!("this backend does not support remote panes"))
    }
    /// Every pane whose process lives on another machine.
    ///
    /// The backend's transport table is the one place that knows, so this is the
    /// single source of truth rather than a second list kept in step by hand.
    fn remote_pane_ids(&self) -> Vec<TerminalId> {
        Vec::new()
    }
    /// What git last said about a remote pane's working directory, unparsed.
    ///
    /// Raw on purpose: `agent-service`'s `poll::repository` already turns exactly
    /// this into a checkout identity, including the awkward part where a
    /// repository with no commits writes its identity to stdout and *then* exits
    /// 128. Parsing here would duplicate that and drift from it.
    fn remote_pane_git_probe(
        &self,
        _terminal_id: TerminalId,
        _cwd: &str,
        _refresh_token: Option<&str>,
    ) -> Result<Option<RemoteGitProbe>, String> {
        Err("pane is not remote".into())
    }
    /// The machine a pane runs on, or `None` if it runs on this one.
    fn remote_pane_host(&self, _terminal_id: TerminalId) -> Option<String> {
        None
    }
}

/// Server-side client connections and ordered output delivery.
pub trait ClientTransport: Send + Sync {
    fn send_to_client(&self, client_id: ClientId, msg: ServerToClientMsg) -> Result<()>;
    fn classify_provisional(&self, _client: ClientId) -> Result<crate::native_update::Transport> {
        Err(anyhow!("provisional transport is unavailable"))
    }
    fn write_provisional(&self, _work: crate::native_update::WriteWork) -> bool {
        false
    }
    fn set_native_refusal_wake(&self, _client: ClientId, _wake: RenderReady) {}
    fn native_drain(&self, _client: ClientId) -> Option<(u64, std::time::Instant)> {
        None
    }
    fn accept_native_ack(&self, _client: ClientId, _seq: u64) -> bool {
        true
    }
    /// Abort both socket directions only if no progress has superseded this observation.
    /// A missing timestamp requests unconditional server shutdown.
    fn abort_native_drain(&self, _client: ClientId, _observed: Option<std::time::Instant>) -> bool {
        false
    }
    fn new_client(
        &mut self,
        client_id: ClientId,
        stream: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>>;
    fn remove_client(&mut self, client_id: ClientId) -> Result<()>;
    /// A connected client's render backlog. The screen skips a frame while every
    /// client is behind, so dirty state accumulates into one later frame instead
    /// of queueing diffs the clients cannot drain.
    ///
    /// Atomically inspect the queue and, if it is at or above `threshold`, arm `ready` to be
    /// called once. Clone it only when arming: most clients are not behind. Invoke the callback
    /// after draining below the threshold or closing, outside locks.
    ///
    /// A default of none: test fakes have no writers to fall behind. Implementations must also
    /// return none after logging a failed backlog query; writer failure must not panic the screen.
    fn client_render_backlog_and_notify(
        &self,
        _client_id: ClientId,
        _threshold: usize,
        _ready: &RenderReady,
    ) -> Option<RenderBacklog> {
        None
    }
    /// Wait for queued client messages to reach their sockets, on the way out.
    ///
    /// `send_to_client` only queues; a per-client writer thread does the actual
    /// write. Those threads are detached, so without this the process can exit
    /// between "queued the `Exit`" and "wrote the `Exit`", and the client sees
    /// a bare hangup instead of being told why the session ended.
    fn flush_client_writers(&self, _deadline: Duration) {}
}

/// Process metadata, palette, and file access used by the server.
pub trait ServerEnvironment: Send + Sync {
    fn load_palette(&self) -> Palette;
    /// Whether this server runs inside a test process, so SDK builtins have to start from the
    /// test run's server binary. Production backends must keep the default: their servers run
    /// SDK builtins only from their own verified executable.
    #[doc(hidden)]
    fn uses_test_companion(&self) -> bool {
        false
    }
    /// Returns the current working directory for a given pid
    fn get_cwd(&self, pid: ProcessId) -> Option<PathBuf>;
    /// Returns the current working directory for multiple pids
    fn get_cwds(
        &self,
        _pids: Vec<ProcessId>,
    ) -> (HashMap<ProcessId, PathBuf>, HashMap<ProcessId, Vec<String>>) {
        (HashMap::new(), HashMap::new())
    }
    /// Get a list of all running commands by their parent process id
    fn get_all_cmds_by_ppid(&self, _post_hook: &Option<String>) -> HashMap<String, Vec<String>> {
        HashMap::new()
    }
    /// For each `(terminal_id, shell_pid)` pane, return the foreground command running in its
    /// controlling terminal, keyed by `terminal_id`.
    fn get_foreground_cmds(
        &self,
        _panes: &[(TerminalId, ProcessId)],
    ) -> HashMap<TerminalId, Vec<String>> {
        HashMap::new()
    }
    /// Replace each command with what the user's shell command `hook` prints for it. A command
    /// stays as it is if the hook fails for it or has not finished at `deadline`.
    ///
    /// Waits for the hook, so this is not for a thread that panes wait for.
    fn filter_saved_commands(
        &self,
        commands: HashMap<TerminalId, Vec<String>>,
        _hook: &str,
        _deadline: std::time::Instant,
    ) -> HashMap<TerminalId, Vec<String>> {
        commands
    }
    /// Writes the given buffer to a string
    fn write_to_file(&mut self, buf: String, file: Option<String>) -> Result<()>;
    /// Write `buf` to a new file at `path` that only this user can read, inside a private
    /// folder, refusing to replace or follow anything already there.
    ///
    /// The real backend overrides this with [`crate::scrollback_dump::write_private_file`].
    /// The default records the write through [`Self::write_to_file`] so in-process test
    /// backends can capture it like any other dump; production backends must not keep it.
    fn write_private_file(&mut self, buf: String, path: &Path) -> Result<()> {
        self.write_to_file(buf, Some(path.to_string_lossy().into_owned()))
    }
}

/// Agent palette observations retained by pane supervisors.
pub trait SupervisorThemeHooks: Send + Sync {
    /// Persist observations for the active launch; unsupervised backends have
    /// no retained launch metadata to update.
    fn retain_agent_theme(
        &self,
        _terminal_id: TerminalId,
        _event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> Result<()> {
        Ok(())
    }
    /// Cheap check between full command scans. None skips this tick.
    fn poll_agent_theme(
        &self,
        _terminal_id: TerminalId,
        _child_pid: Option<ProcessId>,
    ) -> Option<Option<yinz_types::agent::theme::DetectedAgentTheme>> {
        None
    }
    /// Execution-host detection state, including pending asynchronous resolution.
    fn detected_agent_theme(
        &self,
        _terminal_id: TerminalId,
        _child_pid: ProcessId,
    ) -> Option<yinz_types::agent::theme::DetectedAgentTheme> {
        None
    }
}

/// The complete server OS boundary. Consumers use a capability trait when they need only one part.
pub trait ServerOsApi:
    TerminalIo
    + TerminalProcesses
    + TerminalSupervision
    + RemotePanes
    + ClientTransport
    + ServerEnvironment
    + SupervisorThemeHooks
{
    /// Returns a [`Box`] pointer to this [`ServerOsApi`] struct.
    fn box_clone(&self) -> Box<dyn ServerOsApi>;
}

/// Every cloneable backend that provides each capability is the complete boundary.
impl<T> ServerOsApi for T
where
    T: TerminalIo
        + TerminalProcesses
        + TerminalSupervision
        + RemotePanes
        + ClientTransport
        + ServerEnvironment
        + SupervisorThemeHooks
        + Clone
        + 'static,
{
    fn box_clone(&self) -> Box<dyn ServerOsApi> {
        Box::new(self.clone())
    }
}

impl Clone for Box<dyn ServerOsApi> {
    fn clone(&self) -> Box<dyn ServerOsApi> {
        self.box_clone()
    }
}

use crate::pty_writer::PtyWriteInstruction;
use crate::thread_bus::ThreadSenders;

type Writer = yinz_runtime::channels::SenderWithContext<PtyWriteInstruction>;

struct ResizeTransaction {
    writer: Writer,
    opened: bool,
}

thread_local! {
    static TRANSACTION: std::cell::RefCell<Option<ResizeTransaction>> = const { std::cell::RefCell::new(None) };
}

/// Batches resizes from the screen and all its tabs through placement confirmation.
#[must_use = "hold the resize cache until the screen turn finishes"]
pub struct ResizeCache {
    senders: ThreadSenders,
    previous: Option<ResizeTransaction>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl ResizeCache {
    pub fn new(senders: ThreadSenders) -> Self {
        let transaction = senders
            .to_pty_writer
            .clone()
            .map(|writer| ResizeTransaction {
                writer,
                opened: false,
            });
        let previous = TRANSACTION.replace(transaction);
        Self {
            senders,
            previous,
            _thread_bound: Default::default(),
        }
    }

    pub(crate) fn prepare(
        senders: &ThreadSenders,
        instruction: &PtyWriteInstruction,
    ) -> Result<bool> {
        use PtyWriteInstruction::*;
        if !matches!(
            instruction,
            ResizePty(..)
                | TerminalPlaced { .. }
                | ManagedTerminalPlaced { .. }
                | StartCachingResizes
        ) {
            return Ok(true);
        }
        TRANSACTION.with_borrow_mut(|transaction| {
            let Some(batch) = transaction.as_mut().filter(|batch| {
                senders
                    .to_pty_writer
                    .as_ref()
                    .is_some_and(|writer| writer.same_channel(&batch.writer))
            }) else {
                // No screen transaction on this thread will send `ApplyCachedResizes` for
                // this writer, so a bare layout hint would leave it caching resizes and
                // holding placement acknowledgements until some later turn happens to
                // resize. Drop the hint; a missing writer still reports its send failure.
                return Ok(!(matches!(instruction, StartCachingResizes)
                    && senders.to_pty_writer.is_some()));
            };
            // Layout code also hints that subsequent resizes should be coalesced.
            // The first actual resize or placement opens our transaction.
            if matches!(instruction, StartCachingResizes) {
                return Ok(false);
            }
            if !batch.opened {
                senders.send_pty_writer_instruction(StartCachingResizes)?;
                batch.opened = true;
            }
            Ok(true)
        })
    }
}

impl Drop for ResizeCache {
    fn drop(&mut self) {
        let transaction = TRANSACTION.replace(self.previous.take());
        if transaction.is_some_and(|batch| batch.opened) {
            self.senders
                .send_pty_writer_instruction(PtyWriteInstruction::ApplyCachedResizes)
                .context("finish screen resize transaction")
                .non_fatal();
        }
    }
}
