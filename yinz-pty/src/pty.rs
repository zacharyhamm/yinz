use crate::global_async_runtime::get_tokio_runtime as async_runtime;
use crate::os_input_output::{ChildRunState, ChildSignal, TerminalProcesses};
use crate::plugins::{PluginId, PluginInstruction};
use crate::route::NotificationEnd;
use crate::screen::{NewPaneRequest, ReplacePaneRequest, ScreenInstruction};
use crate::terminal_bytes::TerminalBytes;
use crate::thread_bus::{Bus, ThreadSenders};
use crate::ClientId;
use layouts::SpawnedPane;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::task::JoinHandle;
use yinz_bus::pty_writer::PtyWriteInstruction;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::launch::LaunchReason;
use yinz_types::command::PaneTarget;
use yinz_types::data::{Event, NewPanePlacement, OriginatingPlugin};
use yinz_types::input::command::{OpenFilePayload, RunCommand, TerminalAction};
use yinz_types::input::layout::Run;
use yinz_types::internal_ids::{ProcessId, TabId, TerminalId};
use yinz_types::pane_id::PaneId;
use yinz_types::pane_size::TerminalSize;

mod layout_saves;
mod layouts;
mod metadata;
mod migration;
mod thread_main;
mod warp;
pub use thread_main::pty_thread_main;

pub use yinz_bus::pty::*;

fn finish_command_rerun(
    pty: &mut Pty,
    pane_id: PaneId,
    run_command: RunCommand,
    result: Result<()>,
    mut completion_tx: Option<NotificationEnd>,
) -> Result<()> {
    let err_context = move || format!("failed to rerun command in pane {pane_id}");
    if let Err(error) = result.with_context(err_context) {
        if let Some(completion) = completion_tx.as_mut() {
            completion.set_error_message(format!("{error:#}"));
        }
        match pane_start_failure(&error) {
            Some((terminal_id, message)) if run_command.shows_start_failure() => {
                pty.report_command_failure(terminal_id, message, run_command)
                    .with_context(err_context)?;
            },
            Some(_) => {},
            None => Err::<(), _>(error).non_fatal(),
        }
    } else if let Some(completion) = completion_tx.as_mut() {
        completion.clear_exit_status();
        completion.confirm();
    }
    Ok(())
}

/// Placement requested by the caller, before a terminal ID has been reserved.
struct PendingPaneSpawn {
    pane_title: Option<String>,
    client_or_tab_index: ClientTabIndexOrPaneId,
    completion_tx: Option<NotificationEnd>,
    placement: PanePlacement,
}

/// Where a finished spawn goes on screen.
#[derive(Clone, Debug)]
enum PanePlacement {
    /// A pane of its own: `ScreenInstruction::NewPane`.
    New {
        new_pane_placement: NewPanePlacement,
        start_suppressed: bool,
        set_blocking: bool,
    },
    /// The pane it was asked to take over: `ScreenInstruction::ReplacePane`.
    InPlace { replaced: ReplacedPane },
}

impl PendingPaneSpawn {
    fn screen_instruction(
        self,
        terminal_id: TerminalId,
        invoked_with: Option<Run>,
        starts_held: bool,
    ) -> ScreenInstruction {
        let hold_for_command = match &invoked_with {
            Some(Run::Command(command)) if starts_held => Some(command.clone()),
            _ => None,
        };
        match self.placement {
            PanePlacement::New {
                new_pane_placement,
                start_suppressed,
                set_blocking,
            } => ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                pane_id: PaneId::Terminal(terminal_id),
                initial_pane_title: self.pane_title,
                hold_for_command,
                invoked_with,
                new_pane_placement,
                start_suppressed,
                client_or_tab_index: self.client_or_tab_index,
                completion_tx: self.completion_tx,
                set_blocking,
            })),
            PanePlacement::InPlace { replaced } => {
                ScreenInstruction::ReplacePane(Box::new(ReplacePaneRequest {
                    new_pane_id: PaneId::Terminal(terminal_id),
                    hold_for_command,
                    pane_title: self.pane_title,
                    invoked_with,
                    replaced,
                    client_id_tab_index_or_pane_id: self.client_or_tab_index,
                    completion_tx: self.completion_tx,
                }))
            },
        }
    }
}

/// What a spawn worker was asked to do.
enum SpawnJob {
    Terminal(PendingTerminalSpawn),
    Rerun(Box<PendingRerun>),
}

/// A pane's active launch generation and the reruns queued behind it. Initial
/// starts and reruns share this queue, so two launches cannot stream into one pane.
#[derive(Debug, Default)]
struct RerunState {
    generation: u64,
    queued: VecDeque<(RunCommand, Option<NotificationEnd>)>,
}

/// Placement and cancellation belong to one launch generation. Keep cancellation
/// alive after acknowledging placement, while target resolution may still run.
struct PendingPlacement {
    generation: u64,
    sender: Option<std::sync::mpsc::Sender<TerminalSize>>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

/// Delete a scrollback dump under the session's tmp dir.
fn remove_dump(senders: &ThreadSenders, path: &std::path::Path) -> Result<()> {
    let context = senders.context().context("delete scrollback dump")?;
    yinz_bus::scrollback_dump::remove_scrollback_dump(context.paths.tmp_dir(), path)
}

/// A coding agent's hook event from a remote pane, arrived on the pane's
/// broker channel. Queue state, lifecycle observation, and plugin delivery
/// together, the way `agent-report` does for a local pane.
fn handle_remote_agent_report(
    senders: &ThreadSenders,
    terminal_id: TerminalId,
    kind: &str,
    json: String,
) -> Result<()> {
    use yinz_agent_runtime::report::ReportTrace;
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    use {yinz_types::agent, yinz_types::agent::AgentHook, yinz_types::agent::HookOutcome};
    let accepted_at = Instant::now();
    if json.len() > agent::HOOK_BROADCAST_MAX_BYTES {
        return Err(anyhow!("agent hook event exceeds the broadcast limit"));
    }
    let event = AgentHook::from_json(&json).context("invalid remote agent report")?;
    let state = match agent::hook_outcome(kind, &event) {
        HookOutcome::Ended => AgentReportState::Clear,
        HookOutcome::Reported(agent) => AgentReportState::Set(agent),
        HookOutcome::Nothing => AgentReportState::Unchanged,
    };
    let trace = ReportTrace::new(
        accepted_at,
        Some(senders.context()?.paths.agent_environment().report_log()),
    );
    let queued = senders.send_to_screen(ScreenInstruction::AgentReport(
        AgentReport {
            report_id: trace.report_id,
            pane_id: PaneId::Terminal(terminal_id),
            state,
            event: Some(agent::AgentEvent::from_hook(
                kind,
                terminal_id,
                &event,
                json,
            )),
            trace: trace.enabled,
            process_id: trace.process_id,
            kind: kind.to_owned(),
        },
        accepted_at,
    ));
    match queued {
        // An agent report is delivered as required so the client router acknowledges a report
        // only once it is queued. This producer acknowledges nothing and cleans up nothing, so a
        // report that arrives after the screen has exited during shutdown is dropped quietly, as
        // a best-effort instruction would be. A lost report outside shutdown is still an error.
        Err(_)
            if senders
                .to_screen
                .as_ref()
                .is_some_and(|sender| sender.is_shutting_down()) =>
        {
            log::debug!("dropped a remote agent report from pane {terminal_id} during shutdown");
            Ok(())
        },
        queued => queued.context("failed to queue remote agent report"),
    }
}

/// A spawn worker could not hand its result back to the pty thread, so the pane it
/// started has to be closed by the worker itself: nobody else knows the id.
const LOST_SPAWN_HANDBACK: &str =
    "a pane was started but could not be handed back to the pty thread; \
     the pane has been dropped";

fn terminal_safe(text: &str) -> String {
    text.chars().flat_map(char::escape_default).collect()
}

/// What a deferred spawn is waiting on before its command can start.
fn resolving_status(target: &PaneTarget) -> &'static str {
    match target {
        PaneTarget::Bubblewrap { .. } => "checking the Bubblewrap environment",
        PaneTarget::Ssh { .. } | PaneTarget::Local => "connecting to the remote host",
    }
}

/// What a deferred spawn does once its target is resolved.
fn starting_status(target: &PaneTarget) -> &'static str {
    match target {
        PaneTarget::Bubblewrap { .. } => "entering the Bubblewrap environment",
        PaneTarget::Ssh { .. } | PaneTarget::Local => "starting the remote command",
    }
}

fn remote_loading_screen(command: &RunCommand, status: &str) -> Vec<u8> {
    let status = terminal_safe(status);
    let body = match &command.target {
        PaneTarget::Ssh { host } => format!(
            "\u{1b}[H\u{1b}[2J\u{1b}[1mConnecting to remote host\u{1b}[0m\r\n\r\nHost: {}\r\n\r\nStatus: {}",
            terminal_safe(host),
            status,
        ),
        PaneTarget::Bubblewrap { root } => format!(
            "\u{1b}[H\u{1b}[2J\u{1b}[1mStarting Bubblewrap environment\u{1b}[0m\r\n\r\nCheckout: {}\r\n\r\nStatus: {}",
            terminal_safe(&root.display().to_string()),
            status,
        ),
        PaneTarget::Local => return vec![],
    };
    body.into_bytes()
}

fn send_remote_status(
    senders: &ThreadSenders,
    terminal_id: TerminalId,
    command: &RunCommand,
    status: &str,
) -> Result<()> {
    if command.target == PaneTarget::Local {
        return Ok(());
    }
    senders.send_to_screen(ScreenInstruction::PtyBytes(
        terminal_id,
        remote_loading_screen(command, status),
    ))
}

/// Resolve where one command runs and start it there, off the pty thread.
fn spawn_placed_terminal(
    os_input: &dyn TerminalProcesses,
    senders: &ThreadSenders,
    pending: &PendingTerminalSpawn,
    default_editor: Option<PathBuf>,
    placement: &std::sync::mpsc::Receiver<TerminalSize>,
    cancelled: &std::sync::atomic::AtomicBool,
    quit_cb: TerminalQuitCallback,
) -> Result<SpawnedTerminal> {
    let terminal_action = pending.terminal_action.clone();
    if matches!(&terminal_action, TerminalAction::RunCommand(command) if command.target.is_remote())
        && let Some(gate) = senders.launches.gate(pending.terminal_id)
    {
        gate.remote();
    }
    let mut report_progress = |phase: &str| {
        if let TerminalAction::RunCommand(command) = &terminal_action {
            send_remote_status(senders, pending.terminal_id, command, phase).non_fatal();
        }
    };
    os_input
        .resolve_spawn(
            pending.terminal_id,
            terminal_action.clone(),
            default_editor,
            &mut report_progress,
        )
        .and_then(|mut resolved| {
            resolved.initial_size = Some(placement.recv().context("pane closed before placement")?);
            anyhow::ensure!(
                !cancelled.load(std::sync::atomic::Ordering::Acquire),
                "pane closed before command startup"
            );
            if let TerminalAction::RunCommand(command) = &terminal_action {
                if let Some(directory) = &command.project_directory {
                    use std::os::unix::fs::MetadataExt;
                    let expected = directory.0.metadata().context("inspect selected project")?;
                    let cwd = command.cwd.as_ref().context("missing project path")?;
                    anyhow::ensure!(
                        cwd.symlink_metadata()
                            .is_ok_and(|current| current.dev() == expected.dev()
                                && current.ino() == expected.ino()),
                        "Project folder changed. Select the project again."
                    );
                }
                send_remote_status(
                    senders,
                    pending.terminal_id,
                    command,
                    starting_status(&command.target),
                )
                .non_fatal();
            }
            if let Some(gate) = senders.launches.gate(pending.terminal_id) {
                let TerminalAction::RunCommand(command) = &terminal_action else {
                    anyhow::bail!("managed launch must be a command");
                };
                let (reply, receiver) = std::sync::mpsc::channel();
                senders
                    .send_to_screen(ScreenInstruction::ClaimAgentLaunch {
                        terminal_id: pending.terminal_id,
                        command: command.clone(),
                        reply,
                    })
                    .context("revalidate launch at execution boundary")?;
                resolved.initial_size = Some(
                    receiver
                        .recv()
                        .context("launch gate unavailable")?
                        .context("launch reservation revoked")?,
                );
                anyhow::ensure!(gate.claim(), "launch permit revoked or already claimed");
            }
            os_input.spawn_resolved(resolved, quit_cb)
        })
        .map(|(terminal_id, reader, child_pid)| {
            if let Some(gate) = senders.launches.gate(terminal_id) {
                gate.started(child_pid);
            }
            SpawnedTerminal {
                terminal_id,
                reader,
                child_pid,
            }
        })
        .inspect_err(|error| {
            if matches!(
                error.downcast_ref::<YinzError>(),
                Some(YinzError::CommandNotFound { .. })
            ) && let Some(gate) = senders.launches.gate(pending.terminal_id)
            {
                gate.non_execution();
            }
        })
}

/// Do a spawn job's off-thread work. Returns what to hand back and the ids of
/// every terminal the job reserved, so a handback that fails can close them.
fn run_spawn_job(
    os_input: &dyn TerminalProcesses,
    senders: &ThreadSenders,
    job: SpawnJob,
    default_editor: Option<PathBuf>,
    placement: std::sync::mpsc::Receiver<TerminalSize>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    quit_cb: TerminalQuitCallback,
) -> (PendingSpawn, Vec<TerminalId>) {
    match job {
        SpawnJob::Terminal(pending) => {
            let spawned = spawn_placed_terminal(
                os_input,
                senders,
                &pending,
                default_editor,
                &placement,
                &cancelled,
                quit_cb,
            );
            let started = vec![pending.terminal_id];
            (PendingSpawn::Terminal(pending, spawned), started)
        },
        SpawnJob::Rerun(pending) => {
            let spawned = match pending.pane_id {
                PaneId::Terminal(terminal_id) => {
                    let mut report_progress = |phase: &str| {
                        send_remote_status(senders, terminal_id, &pending.run_command, phase)
                            .non_fatal()
                    };
                    os_input
                        .resolve_rerun(
                            terminal_id,
                            pending.run_command.clone(),
                            &mut report_progress,
                        )
                        .and_then(|mut resolved| {
                            anyhow::ensure!(
                                senders.launches.gate(terminal_id).is_none_or(|gate| gate.snapshot().finished),
                                "a pending managed reservation can only start through its launch permit"
                            );
                            resolved.initial_size = Some(
                                placement
                                    .recv()
                                    .context("pane closed before rerun placement")?,
                            );
                            anyhow::ensure!(
                                !cancelled.load(std::sync::atomic::Ordering::Acquire),
                                "pane closed before command restart"
                            );
                            send_remote_status(
                                senders,
                                terminal_id,
                                &pending.run_command,
                                starting_status(&pending.run_command.target),
                            )
                            .non_fatal();
                            os_input.rerun_resolved(resolved, quit_cb)
                        })
                        .map(|(reader, child_pid)| SpawnedRerun { reader, child_pid })
                },
                PaneId::Plugin(_) => Err(anyhow!("cannot respawn plugin panes")),
            };
            let started = match (&spawned, pending.pane_id) {
                (Ok(_), PaneId::Terminal(terminal_id)) => vec![terminal_id],
                _ => vec![],
            };
            (PendingSpawn::Rerun(pending, spawned), started)
        },
    }
}

type TerminalQuitCallback = Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>;

/// A child can exit inside spawn_resolved. Its notifications must wait until
/// SpawnResolved is enqueued, so Screen's ClosePane cannot overtake startup.
struct SpawnExitGate {
    callback: TerminalQuitCallback,
    launch: Option<Arc<yinz_bus::agent_launch::LaunchGate>>,
    handback: Option<bool>,
    pending: Option<(PaneId, Option<i32>, RunCommand)>,
}

impl SpawnExitGate {
    fn callback(gate: &Arc<std::sync::Mutex<Self>>) -> TerminalQuitCallback {
        let gate = gate.clone();
        Box::new(move |pane, status, command| {
            let result = (|| -> Result<()> {
                let mut gate = gate.lock().to_anyhow()?;
                if let Some(launch) = &gate.launch {
                    if launch.snapshot().remote && status.is_none() {
                        launch.cleanup_unknown();
                    } else {
                        launch.exited();
                    }
                }
                match gate.handback {
                    Some(true) => (gate.callback)(pane, status, command),
                    Some(false) => {},
                    None => gate.pending = Some((pane, status, command)),
                }
                Ok(())
            })();
            result
                .context("defer terminal exit until spawn handback")
                .non_fatal();
        })
    }

    fn release(&mut self, handed_back: bool) {
        self.handback = Some(handed_back);
        if let Some((pane, status, command)) = self.pending.take()
            && handed_back
        {
            (self.callback)(pane, status, command);
        }
    }
}

fn terminal_quit_callback(
    senders: ThreadSenders,
    terminal_action: &TerminalAction,
) -> TerminalQuitCallback {
    let (hold_on_close, command_plugin, edit_plugin) = match terminal_action {
        TerminalAction::RunCommand(command) => (
            command.hold_on_close,
            command.originating_plugin.clone(),
            None,
        ),
        TerminalAction::OpenFile(payload) => (false, None, payload.originating_plugin.clone()),
    };
    let restoring_agent = matches!(terminal_action, TerminalAction::RunCommand(command) if command.resume_agent.is_some());
    Box::new(move |pane_id, exit_status, command| {
        // Says only what is known: this exit may follow hours of work in the resumed session.
        if restoring_agent
            && let Some(status) = exit_status.filter(|status| *status != 0)
            && let PaneId::Terminal(id) = pane_id
        {
            let _ = senders.send_to_screen(ScreenInstruction::PtyBytes(
                id,
                format!("\r\nResumed agent exited with status {status}.\r\n").into_bytes(),
            ));
        }

        if let PaneId::Terminal(terminal_id) = pane_id
            && let Some(plugin) = edit_plugin.as_ref()
        {
            let _ = senders.send_plugin_event(
                plugin.plugin_id,
                plugin.client_id,
                plugin.generation,
                Event::EditPaneExited(terminal_id, exit_status, plugin.context.clone()),
            );
        }
        let _ = senders.send_to_screen(terminal_exit_instruction(
            pane_id,
            exit_status,
            command,
            hold_on_close,
        ));
        if let PaneId::Terminal(terminal_id) = pane_id
            && let Some(plugin) = command_plugin.as_ref()
        {
            let _ = senders.send_plugin_event(
                plugin.plugin_id,
                plugin.client_id,
                plugin.generation,
                Event::CommandPaneExited(terminal_id, exit_status, plugin.context.clone()),
            );
        }
    })
}

pub struct Pty {
    pub(crate) active_panes: HashMap<ClientId, PaneId>,
    pub(crate) bus: Bus<PtyInstruction>,
    pub(crate) id_to_child_pid: HashMap<TerminalId, ProcessId>, // terminal_id => child pid
    originating_plugins: HashMap<TerminalId, OriginatingPlugin>,
    /// Retained for restart commands and for reading argv inside Bubblewrap sandboxes.
    terminal_launch_commands: HashMap<TerminalId, RunCommand>,
    debug_to_file: bool,
    /// Supplied by the server so snapshot decoding stays outside the PTY dependency boundary.
    validate_terminal_states: fn(&[&str]) -> Result<()>,
    task_handles: HashMap<TerminalId, JoinHandle<()>>, // terminal_id to join-handle
    reader_controls: HashMap<TerminalId, crate::terminal_bytes::ReaderControl>,
    migration_readers_paused: bool,
    warp_recovery: HashMap<TerminalId, yinz_types::data::WarpReplay>,
    migration_owned: Option<(String, Vec<(TerminalId, bool)>)>,
    migration_released: Option<migration::ReleasedTerminals>,
    migration_recovery_snapshot: Option<(
        PathBuf,
        yinz_types::session_migration::SessionMigrationSnapshot,
    )>,
    default_editor: Option<PathBuf>,
    /// Filters the commands a saved layout records.
    post_command_discovery_hook: Option<String>,
    plugin_cwds: HashMap<PluginId, PathBuf>, // plugin_id -> cwd
    /// Delivers layout dumps and saves. Started by the first of them.
    layout_worker: Option<layout_saves::LayoutWorker>,
    process_serial: u64,
    replaced: std::collections::HashSet<TerminalId>,
    terminal_cwds: HashMap<TerminalId, PathBuf>, // terminal_id -> cwd
    pane_activity_flags: HashMap<TerminalId, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    terminal_cmds: HashMap<TerminalId, Vec<String>>,
    /// Missing entries have not reported yet; stored `None` has reported no agent.
    terminal_detected_themes:
        HashMap<TerminalId, Option<yinz_types::agent::theme::DetectedAgentTheme>>,
    terminal_reported_commands: HashMap<TerminalId, (Vec<String>, Vec<String>)>,
    /// Terminals adopted for a tab that is about to be built, waiting for the
    /// `NewTab` that will place them, keyed by the tab incarnation.
    ///
    /// Keyed rather than kept as a single slot because the `NewTab` this is
    /// waiting for goes out through the plugin thread and comes back, and any
    /// tab the user opens in the meantime arrives on this channel too. An
    /// unkeyed queue would hand a warped tab's panes to whichever `NewTab`
    /// happened to be first, which is a race a user could lose a tab to.
    ///
    /// Screen claims an entry before sending that `NewTab`, so it is always here
    /// by the time the tab comes round: the claim is enqueued first, and the
    /// plugin thread cannot forward a `NewTab` it has not yet been sent.
    adopted_tabs: HashMap<String, AdoptedTabTerminals>,
    /// Workers resolve targets without blocking other panes, then wait for placement.
    /// Reaped as new launches start; closing a pane cancels its placement wait.
    spawn_workers: Vec<std::thread::JoinHandle<()>>,
    /// Reserved panes whose worker has not handed a
    /// transport back yet. Closing the pane removes its id, so a late result
    /// can only be torn down, never bring the pane back.
    pending_terminal_spawns: HashMap<TerminalId, u64>,
    /// Placement replies and cancellation for each unresolved launch.
    awaiting_placement: HashMap<TerminalId, PendingPlacement>,
    /// Actions that wait for process startup as well as placement.
    pending_start_completions: HashMap<TerminalId, NotificationEnd>,
    /// Scrollback dumps opened in an in-place editor, keyed by that editor's pane. Each is
    /// deleted when its pane closes or fails to start. A pane handed to another session is
    /// forgotten here without deleting its file, and the session that takes it claims the dump
    /// from the editor's command (`claim_scrollback_dump`).
    scrollback_dumps: HashMap<TerminalId, PathBuf>,
    /// Failed launches keep reruns queued until the writer discards old input.
    pending_write_cancellations: HashMap<TerminalId, u64>,
    /// Per pane, the rerun off-thread now and the ones waiting behind it.
    reruns: HashMap<TerminalId, RerunState>,
    next_rerun_generation: u64,
}

impl Pty {
    fn start_terminal_reader(
        &mut self,
        terminal_id: TerminalId,
        reader: Box<dyn crate::os_input_output::AsyncReader>,
    ) {
        self.start_terminal_reader_paused(terminal_id, reader, false);
    }

    /// Abort a pane's reader and move on. It stops at its next await point, which drops its hold on
    /// the pty. Forgetting the handle instead would detach it, and a process that outlived its run
    /// would keep writing to the pane. A chunk already on its way to the screen still arrives.
    fn stop_terminal_reader(&mut self, terminal_id: TerminalId) -> Option<JoinHandle<()>> {
        self.reader_controls.remove(&terminal_id);
        let reader = self.task_handles.remove(&terminal_id)?;
        reader.abort();
        Some(reader)
    }

    fn start_terminal_reader_paused(
        &mut self,
        terminal_id: TerminalId,
        reader: Box<dyn crate::os_input_output::AsyncReader>,
        paused: bool,
    ) {
        let activity_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut bytes = TerminalBytes::new(
            terminal_id,
            reader,
            self.bus.senders.clone(),
            self.debug_to_file,
            activity_flag.clone(),
        );
        let control = bytes.control();
        if paused || self.migration_readers_paused {
            control.pause();
        }
        self.reader_controls.insert(terminal_id, control);
        let handle = async_runtime().spawn(async move {
            bytes
                .listen()
                .await
                .with_context(|| format!("read terminal {terminal_id} output"))
                .fatal();
        });
        self.task_handles.insert(terminal_id, handle);
        self.pane_activity_flags.insert(terminal_id, activity_flag);
    }

    pub fn new(
        bus: Bus<PtyInstruction>,
        debug_to_file: bool,
        default_editor: Option<PathBuf>,
        post_command_discovery_hook: Option<String>,
        validate_terminal_states: fn(&[&str]) -> Result<()>,
    ) -> Self {
        Pty {
            active_panes: HashMap::new(),
            bus,
            id_to_child_pid: HashMap::new(),
            debug_to_file,
            validate_terminal_states,
            task_handles: HashMap::new(),
            reader_controls: HashMap::new(),
            migration_readers_paused: false,
            warp_recovery: HashMap::new(),
            migration_owned: None,
            migration_released: None,
            migration_recovery_snapshot: None,
            default_editor,
            originating_plugins: HashMap::new(),
            terminal_launch_commands: HashMap::new(),
            post_command_discovery_hook,
            plugin_cwds: HashMap::new(),
            layout_worker: None,
            process_serial: 0,
            replaced: Default::default(),
            terminal_cwds: HashMap::new(),
            pane_activity_flags: HashMap::new(),
            terminal_cmds: HashMap::new(),
            terminal_detected_themes: HashMap::new(),
            terminal_reported_commands: HashMap::new(),
            adopted_tabs: HashMap::new(),
            spawn_workers: vec![],
            pending_terminal_spawns: HashMap::new(),
            awaiting_placement: HashMap::new(),
            pending_start_completions: HashMap::new(),
            scrollback_dumps: HashMap::new(),
            pending_write_cancellations: HashMap::new(),
            reruns: HashMap::new(),
            next_rerun_generation: 0,
        }
    }
    pub(crate) fn get_default_terminal(
        &self,
        cwd: Option<PathBuf>,
        default_shell: Option<TerminalAction>,
    ) -> TerminalAction {
        match default_shell {
            Some(mut default_shell) => {
                if let Some(cwd) = cwd {
                    match default_shell {
                        TerminalAction::RunCommand(ref mut command) => {
                            command.cwd = Some(cwd);
                        },
                        TerminalAction::OpenFile(ref mut payload) => {
                            match payload.cwd.as_mut() {
                                Some(edit_cwd) => {
                                    *edit_cwd = cwd.join(&edit_cwd);
                                },
                                None => {
                                    let _ = payload.cwd.insert(cwd.clone());
                                },
                            };
                        },
                    }
                }
                default_shell
            },
            None => {
                let shell = get_default_shell();
                TerminalAction::RunCommand(RunCommand {
                    args: vec![],
                    command: shell,
                    cwd, // note: this might also be filled by the calling function, eg. spawn_terminal
                    hold_on_close: false,
                    hold_on_start: false,
                    ..Default::default()
                })
            },
        }
    }
    fn prepare_terminal_action(
        &mut self,
        terminal_action: Option<TerminalAction>,
        client_or_tab_index: ClientTabIndexOrPaneId,
    ) -> TerminalAction {
        let mut action = terminal_action.unwrap_or_else(|| self.get_default_terminal(None, None));
        match client_or_tab_index {
            ClientTabIndexOrPaneId::ClientId(client_id)
            | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                self.fill_cwd(&mut action, client_id);
            },
            ClientTabIndexOrPaneId::TabIndex(_)
            | ClientTabIndexOrPaneId::TabIndexNoFocus(_)
            | ClientTabIndexOrPaneId::TabIndexForClient(_, _) => {},
            ClientTabIndexOrPaneId::PaneId(pane_id)
            | ClientTabIndexOrPaneId::PaneIdNoFocus(pane_id)
            | ClientTabIndexOrPaneId::PaneIdOrClient(pane_id, _) => {
                self.fill_cwd_from_pane_id(&mut action, &pane_id);
            },
        }
        action
    }

    /// Hand a spawn to a worker thread. Reaching an SSH host and starting it there can take minutes, and
    /// the pty thread has every other pane's input to serve meanwhile; the
    /// worker sends `SpawnResolved` back when it is done.
    fn defer_spawn(&mut self, mut job: SpawnJob) -> Result<()> {
        let (terminal_id, generation) = match &mut job {
            SpawnJob::Terminal(pending) => {
                pending.generation = self.next_rerun_generation;
                self.next_rerun_generation = self.next_rerun_generation.wrapping_add(1);
                (pending.terminal_id, pending.generation)
            },
            SpawnJob::Rerun(pending) => {
                let PaneId::Terminal(id) = pending.pane_id else {
                    anyhow::bail!("cannot rerun a plugin");
                };
                (id, pending.generation)
            },
        };
        let action = match &job {
            SpawnJob::Terminal(pending) => pending.terminal_action.clone(),
            SpawnJob::Rerun(pending) => TerminalAction::RunCommand(pending.run_command.clone()),
        };
        let mut fail = |pty: &mut Self, error: &anyhow::Error| {
            if let SpawnJob::Rerun(pending) = &mut job
                && let Some(completion) = pending.completion_tx.as_mut()
            {
                completion.set_error_message(format!("{error:#}"));
            }
            pty.fail_start(terminal_id, error);
        };
        let os_input = self
            .bus
            .os_input
            .as_ref()
            .map(|os| os.box_clone())
            .context("no OS I/O interface found")
            .inspect_err(|error| fail(self, error))?;
        let default_editor = self.default_editor.clone();
        let senders = self.bus.senders.clone();
        let (placement_tx, placement_rx) = std::sync::mpsc::channel();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.awaiting_placement.insert(
            terminal_id,
            PendingPlacement {
                generation,
                sender: Some(placement_tx),
                cancelled: cancelled.clone(),
            },
        );
        let placement = senders
            .send_to_screen(ScreenInstruction::ConfirmTerminalPlacement(
                terminal_id,
                generation,
            ))
            .context("request terminal placement dimensions");
        // Shutdown joins Screen before stopping PTY. A queued start may reach us
        // after Screen has exited, including while this bounded send was waiting.
        if placement.is_err()
            && senders
                .to_screen
                .as_ref()
                .is_some_and(|sender| sender.is_shutting_down())
        {
            self.close_pane(PaneId::Terminal(terminal_id))
                .context("release unplaced terminal")?;
            log::debug!("cancelled terminal {terminal_id} placement during session shutdown");
            return Ok(());
        }
        let ready = placement.and_then(|()| match &action {
            TerminalAction::RunCommand(command) => send_remote_status(
                &senders,
                terminal_id,
                command,
                resolving_status(&command.target),
            ),
            TerminalAction::OpenFile(_) => Ok(()),
        });
        ready.inspect_err(|error| fail(self, error))?;
        if matches!(job, SpawnJob::Terminal(_)) {
            self.pending_terminal_spawns.insert(terminal_id, generation);
            self.reruns.insert(
                terminal_id,
                RerunState {
                    generation,
                    queued: VecDeque::new(),
                },
            );
        }
        let launch = match &job {
            SpawnJob::Terminal(_) => senders.launches.gate(terminal_id),
            SpawnJob::Rerun(_) => None,
        };
        let exit_gate = Arc::new(std::sync::Mutex::new(SpawnExitGate {
            callback: terminal_quit_callback(senders.clone(), &action),
            launch: launch.clone(),
            handback: None,
            pending: None,
        }));
        if let Some(gate) = &launch {
            gate.worker_pending(true);
        }
        self.reap_spawn_workers();
        self.spawn_workers.push(std::thread::spawn(move || {
            let (resolved, started) = run_spawn_job(
                &*os_input,
                &senders,
                job,
                default_editor,
                placement_rx,
                cancelled,
                SpawnExitGate::callback(&exit_gate),
            );
            if let Some(gate) = &launch {
                gate.worker_pending(false);
            }
            let handed_back = senders
                .send_to_pty(PtyInstruction::SpawnResolved(resolved))
                .is_ok();
            match exit_gate
                .lock()
                .to_anyhow()
                .context("release spawn exit callback")
            {
                Ok(mut gate) => gate.release(handed_back),
                Err(error) => Err::<(), _>(error).non_fatal(),
            }
            if !handed_back {
                Err::<(), _>(anyhow!(LOST_SPAWN_HANDBACK)).non_fatal();
                for terminal_id in started {
                    if let Some(gate) = senders
                        .launches
                        .gate(terminal_id)
                        .filter(|gate| !gate.snapshot().finished)
                    {
                        let state = gate.snapshot();
                        let result = if !state.claimed || state.non_execution_proven {
                            os_input.clear_terminal_id(terminal_id).map(|()| true)
                        } else {
                            os_input.clear_terminal_id_confirmed(terminal_id, state.child_pid)
                        };
                        if matches!(result, Ok(true)) {
                            gate.cleaned();
                        } else {
                            gate.cleanup_unknown();
                        }
                        result
                            .context("confirm lost launch handback cleanup")
                            .non_fatal();
                        continue;
                    }
                    let cleanup = os_input.clear_terminal_id(terminal_id);
                    cleanup.non_fatal();
                }
            }
        }));
        Ok(())
    }

    /// An ordinary rerun cannot consume a pending transaction's reserved terminal.
    fn authorize_ordinary_rerun(&self, terminal: TerminalId) -> Result<()> {
        if let Some(gate) = self.bus.senders.launches.gate(terminal) {
            anyhow::ensure!(
                gate.snapshot().finished,
                "a pending managed reservation can only start through its launch permit"
            );
            gate.supersede();
        }
        Ok(())
    }

    /// Queue behind an active rerun, or resolve on a worker and wait for current dimensions.
    fn request_rerun(
        &mut self,
        pane_id: PaneId,
        mut run_command: RunCommand,
        mut completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        // A pane can close with the request still queued or on a worker.
        if let Some(completion) = completion_tx.as_mut() {
            completion.set_exit_status(1);
            completion.require_confirmation(format!(
                "Pane {pane_id} closed or rerun cancelled before startup"
            ));
        }
        run_command.hold_on_start = false;
        let PaneId::Terminal(terminal_id) = pane_id else {
            let result = self.rerun_command_in_pane(pane_id, run_command.clone());
            return finish_command_rerun(self, pane_id, run_command, result, completion_tx);
        };
        if let Err(error) = self.authorize_ordinary_rerun(terminal_id) {
            if let Some(completion) = completion_tx.as_mut() {
                completion.set_error_message(error.to_string());
            }
            return Ok(());
        }
        if let Some(state) = self.reruns.get_mut(&terminal_id) {
            state.queued.push_back((run_command, completion_tx));
            return Ok(());
        }
        // The bookkeeping `rerun_command_in_pane` does before spawning, done
        // here for the same reason: what the pane knew is captured before
        // anything about it changes.
        match run_command.originating_plugin.as_ref() {
            Some(plugin) => {
                self.originating_plugins.insert(terminal_id, plugin.clone());
            },
            None => {
                run_command.originating_plugin =
                    self.originating_plugins.get(&terminal_id).cloned();
            },
        }
        self.track_launch(terminal_id, &run_command);
        self.stop_terminal_reader(terminal_id);
        self.warp_recovery.remove(&terminal_id);
        let _ = self.id_to_child_pid.remove(&terminal_id);
        let generation = self.next_rerun_generation;
        self.next_rerun_generation = self.next_rerun_generation.wrapping_add(1);
        let pending = PendingRerun {
            pane_id,
            previous_host: self.host_of_pane(&pane_id),
            requested_cwd: run_command.cwd.clone(),
            run_command,
            completion_tx,
            generation,
        };
        self.reruns.insert(
            terminal_id,
            RerunState {
                generation,
                queued: VecDeque::new(),
            },
        );
        self.defer_spawn(SpawnJob::Rerun(Box::new(pending)))
    }

    fn handle_terminal_spawned(
        &mut self,
        mut pending: PendingTerminalSpawn,
        spawned: Result<SpawnedTerminal>,
    ) -> Result<()> {
        if let TerminalAction::RunCommand(command) = &mut pending.terminal_action {
            command.project_directory = None;
        }
        let terminal_id = pending.terminal_id;
        if let Some(gate) = self.bus.senders.launches.gate(terminal_id) {
            if spawned.as_ref().err().is_some_and(|error| {
                matches!(
                    error.downcast_ref::<YinzError>(),
                    Some(YinzError::CommandNotFound { .. })
                )
            }) {
                gate.non_execution();
            }
            if spawned.is_err() {
                gate.revoke(yinz_types::agent::launch::LaunchReason::ExecFailed);
            }
            if self.pending_terminal_spawns.get(&terminal_id) != Some(&pending.generation)
                || gate.snapshot().revoked.is_some()
            {
                let failure = spawned.err();
                let close = self
                    .bus
                    .senders
                    .send_to_screen(ScreenInstruction::ClosePane(
                        PaneId::Terminal(terminal_id),
                        None,
                        None,
                        None,
                    ));
                if let Some(error) = failure {
                    self.fail_start(terminal_id, &error.context("command failed to start"));
                } else {
                    self.close_pane(PaneId::Terminal(terminal_id))?;
                }
                return close.context("close revoked agent pane");
            }
        } else if self.pending_terminal_spawns.get(&terminal_id) != Some(&pending.generation) {
            if spawned.is_ok() {
                self.bus
                    .os_input
                    .as_ref()
                    .context("no OS I/O interface found")?
                    .clear_terminal_id(terminal_id)
                    .context("tear down stale launch handback")
                    .non_fatal();
            }
            return Ok(());
        }
        self.pending_terminal_spawns.remove(&terminal_id);
        self.awaiting_placement.remove(&terminal_id);
        let mut queued = self
            .reruns
            .remove(&terminal_id)
            .map(|state| state.queued)
            .unwrap_or_default();
        let mut keep_pane = true;
        match spawned {
            Ok(spawned) => {
                let deferred = matches!(&pending.terminal_action,
                    TerminalAction::RunCommand(command) if command.defers_spawn());
                if deferred {
                    self.bus
                        .senders
                        .send_to_screen(ScreenInstruction::RemotePaneReady(terminal_id))
                        .inspect_err(|error| self.fail_start(terminal_id, error))?;
                }
                self.start_spawned_terminal(&pending.terminal_action, spawned);
                let mut completion = self.pending_start_completions.remove(&terminal_id);
                if !deferred {
                    self.announce_pane_opened(terminal_id, &pending.terminal_action)
                        .inspect_err(|error| {
                            if let Some(completion) = completion.as_mut() {
                                completion.set_exit_status(1);
                                completion.set_error_message(format!("{error:#}"));
                            }
                        })?;
                }
                if let Some(completion) = completion.as_mut() {
                    completion.confirm();
                }
            },
            Err(error) => {
                let mut completion = self.pending_start_completions.remove(&terminal_id);
                if let Some(completion) = completion.as_mut() {
                    completion.set_exit_status(1);
                    completion.set_error_message(format!("command failed to start: {error:#}"));
                }
                if let TerminalAction::RunCommand(command) = pending.terminal_action
                    && (command.shows_start_failure() || command.defers_spawn())
                {
                    self.cancel_failed_startup_writes(
                        terminal_id,
                        pending.generation,
                        std::mem::take(&mut queued),
                    )?;
                    self.bus
                        .senders
                        .send_to_screen(ScreenInstruction::PtyBytes(
                            terminal_id,
                            b"\x1b[3J\x1b[2J\x1b[H".to_vec(),
                        ))?;
                    let message = pane_start_failure(&error)
                        .map(|(_, message)| message)
                        .unwrap_or_else(|| format!("{error:#}"));
                    self.report_command_failure(terminal_id, message, command)?;
                } else {
                    Err::<(), _>(error)
                        .context("failed to start placed terminal")
                        .non_fatal();
                    self.bus
                        .senders
                        .send_to_screen(ScreenInstruction::ClosePane(
                            PaneId::Terminal(terminal_id),
                            None,
                            None,
                            None,
                        ))
                        .inspect_err(|error| self.fail_start(terminal_id, error))?;
                    self.close_pane(PaneId::Terminal(terminal_id))?;
                    keep_pane = false;
                }
            },
        }
        if keep_pane && !self.pending_write_cancellations.contains_key(&terminal_id) {
            self.run_queued_reruns(PaneId::Terminal(terminal_id), queued)?;
        }
        Ok(())
    }

    /// Release the failed reservation and retain retries until the writer has
    /// discarded its buffered input and completed the pending write requests.
    fn cancel_failed_startup_writes(
        &mut self,
        terminal_id: TerminalId,
        generation: u64,
        queued: VecDeque<(RunCommand, Option<NotificationEnd>)>,
    ) -> Result<()> {
        self.bus
            .os_input
            .as_ref()
            .context("no OS I/O interface found")?
            .clear_terminal_id(terminal_id)
            .context("release failed terminal startup")
            .non_fatal();
        self.bus
            .senders
            .send_to_pty_writer(PtyWriteInstruction::CancelWrites {
                terminal_id,
                generation,
            })
            .context("cancel writes for failed terminal startup")?;
        self.pending_write_cancellations
            .insert(terminal_id, generation);
        self.reruns
            .insert(terminal_id, RerunState { generation, queued });
        Ok(())
    }

    fn startup_writes_cancelled(&mut self, terminal_id: TerminalId, generation: u64) -> Result<()> {
        if self.pending_write_cancellations.get(&terminal_id) != Some(&generation) {
            return Ok(());
        }
        self.pending_write_cancellations.remove(&terminal_id);
        let queued = self
            .reruns
            .remove(&terminal_id)
            .map(|state| state.queued)
            .unwrap_or_default();
        self.run_queued_reruns(PaneId::Terminal(terminal_id), queued)
    }

    /// The second half of a deferred rerun, once the worker has the command
    /// running.
    ///
    /// A missing or different generation means the pane was closed while the
    /// spawn was off-thread: `close_pane` dropped its entry, but the worker had
    /// by then registered the transport and started the command, so the id
    /// must still go through the teardown funnel or both outlive the pane.
    /// Terminal ids come from a counter and are never reused, so a stale spawn
    /// cannot name anyone else's pane.
    ///
    /// Leave a stale request unconfirmed so its waiter hears about the closure.
    pub(crate) fn handle_rerun_spawned(
        &mut self,
        pending: PendingRerun,
        spawned: Result<SpawnedRerun>,
    ) -> Result<()> {
        let PaneId::Terminal(terminal_id) = pending.pane_id else {
            return Ok(());
        };
        let current = self.reruns.get(&terminal_id).map(|state| state.generation);
        if current != Some(pending.generation) {
            match spawned {
                Ok(_) => self
                    .bus
                    .os_input
                    .as_ref()
                    .context("no OS I/O interface found")
                    .and_then(|os_input| os_input.clear_terminal_id(terminal_id))
                    .with_context(|| {
                        format!("failed to tear down the late rerun of closed pane {terminal_id}")
                    })
                    .non_fatal(),
                Err(err) => Err::<(), _>(err)
                    .with_context(|| {
                        format!(
                            "the late rerun of closed pane {terminal_id} could not be completed"
                        )
                    })
                    .non_fatal(),
            }
            return Ok(());
        }
        self.awaiting_placement.remove(&terminal_id);
        let mut queued = self
            .reruns
            .remove(&terminal_id)
            .map(|state| state.queued)
            .unwrap_or_default();
        if spawned.is_err() {
            self.cancel_failed_startup_writes(
                terminal_id,
                pending.generation,
                std::mem::take(&mut queued),
            )?;
        }
        if pending.run_command.defers_spawn() {
            if spawned.is_ok() {
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::RemotePaneReady(terminal_id))?;
            } else {
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::PtyBytes(
                        terminal_id,
                        b"\x1b[3J\x1b[2J\x1b[H".to_vec(),
                    ))?;
            }
        }
        // Screen has already cleared the pane for this run. A failure without a pane would only be
        // logged, and the pane would stay empty and could not run again.
        let spawned = match spawned {
            Err(error)
                if pending.run_command.shows_start_failure()
                    && pane_start_failure(&error).is_none() =>
            {
                Err(YinzError::PaneStartFailed {
                    terminal_id,
                    message: format!("{error:#}"),
                }
                .into())
            },
            spawned => spawned,
        };
        let result = self.finish_rerun(
            pending.pane_id,
            pending.previous_host,
            pending.requested_cwd,
            spawned,
        );
        finish_command_rerun(
            self,
            pending.pane_id,
            pending.run_command,
            result,
            pending.completion_tx,
        )?;
        if !self.pending_write_cancellations.contains_key(&terminal_id) {
            self.run_queued_reruns(pending.pane_id, queued)?;
        }
        Ok(())
    }

    /// Each terminal rerun takes the remaining queue with it. If placement closes
    /// the pane, the remaining requests must drop unconfirmed too.
    fn run_queued_reruns(
        &mut self,
        pane_id: PaneId,
        mut queued: VecDeque<(RunCommand, Option<NotificationEnd>)>,
    ) -> Result<()> {
        let PaneId::Terminal(terminal_id) = pane_id else {
            return Ok(());
        };
        if let Some((run_command, completion_tx)) = queued.pop_front() {
            self.request_rerun(pane_id, run_command, completion_tx)?;
            if let Some(state) = self.reruns.get_mut(&terminal_id) {
                state.queued.append(&mut queued);
            }
        }
        Ok(())
    }

    fn reap_spawn_workers(&mut self) {
        let mut pending = vec![];
        for worker in self.spawn_workers.drain(..) {
            if worker.is_finished() {
                if worker.join().is_err() {
                    Err::<(), _>(anyhow!("a spawn worker panicked")).non_fatal();
                }
            } else {
                pending.push(worker);
            }
        }
        self.spawn_workers = pending;
    }

    fn reserve_terminal_id(&mut self) -> Result<TerminalId> {
        self.bus
            .os_input
            .as_mut()
            .context("no OS I/O interface found")?
            .reserve_terminal_id()
    }

    /// A terminal in which nothing starts and which drops its input.
    fn reserve_app_terminal(&mut self) -> Result<TerminalId> {
        let terminal = self
            .reserve_terminal_id()
            .context("reserve a terminal for an app")?;
        self.bus
            .os_input
            .as_ref()
            .context("no OS I/O interface found")?
            .give_terminal_to_app(terminal)?;
        Ok(terminal)
    }

    fn managed_terminal_placed(
        &mut self,
        terminal: TerminalId,
        generation: u64,
        decision: yinz_bus::route::ManagedPlacementDecision,
    ) -> Result<()> {
        use yinz_bus::route::ManagedPlacementDecision;
        let Some(gate) = self.bus.senders.launches.gate(terminal) else {
            return Ok(());
        };
        if self.awaiting_placement.get(&terminal).map(|p| p.generation) != Some(generation) {
            return Ok(());
        }
        let placement = match decision {
            ManagedPlacementDecision::Accepted {
                launch_id,
                slot,
                size,
            } => {
                if launch_id != gate.launch_id
                    || gate.snapshot().slot.as_ref() != Some(&slot)
                    || gate.snapshot().revoked.is_some()
                {
                    return Ok(());
                }
                Some((size, slot.tab_id))
            },
            ManagedPlacementDecision::Rejected { launch_id, reason } => {
                if launch_id != gate.launch_id {
                    return Ok(());
                }
                gate.revoke(reason);
                None
            },
        };
        self.accept_terminal_placement(terminal, generation, placement)
    }

    fn terminal_placed(
        &mut self,
        terminal_id: TerminalId,
        generation: u64,
        placement: Option<(TerminalSize, TabId)>,
    ) -> Result<()> {
        if self
            .bus
            .senders
            .launches
            .gate(terminal_id)
            .is_some_and(|gate| !gate.snapshot().finished)
        {
            return Ok(());
        }
        self.accept_terminal_placement(terminal_id, generation, placement)
    }

    fn accept_terminal_placement(
        &mut self,
        terminal_id: TerminalId,
        generation: u64,
        placement: Option<(TerminalSize, TabId)>,
    ) -> Result<()> {
        if self
            .awaiting_placement
            .get(&terminal_id)
            .map(|placement| placement.generation)
            != Some(generation)
        {
            return Ok(());
        }
        let Some((size, tab_id)) = placement.filter(|(size, _)| size.is_positive()) else {
            self.bus
                .senders
                .send_to_screen(ScreenInstruction::ClosePane(
                    PaneId::Terminal(terminal_id),
                    None,
                    None,
                    None,
                ))
                .context("close rejected terminal placement")
                .inspect_err(|error| self.fail_start(terminal_id, error))?;
            return self.close_pane(PaneId::Terminal(terminal_id));
        };
        if let Some(completion) = self.pending_start_completions.get_mut(&terminal_id) {
            completion.complete_pane_placement(tab_id);
        }
        if let Some(sender) = self
            .awaiting_placement
            .get_mut(&terminal_id)
            .and_then(|placement| placement.sender.take())
        {
            // A failed resolution may already have dropped its receiver.
            let _ = sender.send(size);
        }
        Ok(())
    }

    fn start_spawned_terminal(
        &mut self,
        terminal_action: &TerminalAction,
        spawned: SpawnedTerminal,
    ) {
        // `fill_cwd` has already resolved this, so it is the answer when the
        // child has not forked far enough to be asked.
        let requested_cwd = Self::action_cwd(terminal_action);
        let SpawnedTerminal {
            terminal_id,
            reader,
            child_pid,
        } = spawned;
        if let TerminalAction::RunCommand(command) = terminal_action {
            self.track_launch(terminal_id, command);
        }
        self.start_terminal_reader(terminal_id, reader);
        self.report_terminal_host(terminal_id);
        if let Some(child_pid) = child_pid {
            self.id_to_child_pid.insert(terminal_id, child_pid);
            self.capture_initial_cwd(terminal_id, child_pid, requested_cwd);
        }
    }

    /// Register a command pane as its plugin's, so a later rerun keeps the
    /// plugin's context, and tell the plugin it is open.
    fn inform_originating_plugin_of_open(
        &mut self,
        terminal_id: TerminalId,
        originating_plugin: OriginatingPlugin,
    ) -> Result<()> {
        self.originating_plugins
            .insert(terminal_id, originating_plugin.clone());
        let update_event = Event::CommandPaneOpened(terminal_id, originating_plugin.context);
        self.bus.senders.send_plugin_event(
            originating_plugin.plugin_id,
            originating_plugin.client_id,
            originating_plugin.generation,
            update_event,
        )
    }

    fn announce_pane_opened(
        &mut self,
        terminal_id: TerminalId,
        action: &TerminalAction,
    ) -> Result<()> {
        match action {
            TerminalAction::RunCommand(command) => {
                if let Some(plugin) = &command.originating_plugin {
                    self.inform_originating_plugin_of_open(terminal_id, plugin.clone())?;
                }
            },
            TerminalAction::OpenFile(payload) => {
                if let Some(plugin) = &payload.originating_plugin {
                    self.bus.senders.send_plugin_event(
                        plugin.plugin_id,
                        plugin.client_id,
                        plugin.generation,
                        Event::EditPaneOpened(terminal_id, plugin.context.clone()),
                    )?;
                }
            },
        }
        Ok(())
    }

    fn report_command_failure(
        &self,
        terminal_id: TerminalId,
        message: String,
        command: RunCommand,
    ) -> Result<()> {
        if let Some(plugin) = &command.originating_plugin {
            self.bus
                .senders
                .send_plugin_event(
                    plugin.plugin_id,
                    plugin.client_id,
                    plugin.generation,
                    Event::CommandPaneExited(terminal_id, Some(2), plugin.context.clone()),
                )
                .context("notify plugin of command failure")?;
        }
        send_pane_error_to_screen(&self.bus.senders, terminal_id, message, command)
    }

    /// Take the startup reply before close_pane can replace the cause with a cancellation.
    fn fail_start(&mut self, terminal_id: TerminalId, error: &anyhow::Error) {
        let completion = self.pending_start_completions.remove(&terminal_id);
        self.close_pane(PaneId::Terminal(terminal_id))
            .context("release failed terminal reservation")
            .non_fatal();
        if let Some(mut completion) = completion {
            completion.set_exit_status(1);
            completion.set_error_message(format!("{error:#}"));
        }
    }

    fn start_agent_reservation(
        &mut self,
        terminal_id: TerminalId,
        command: RunCommand,
        mut completion: NotificationEnd,
    ) -> Result<()> {
        let Some(gate) = self.bus.senders.launches.gate(terminal_id) else {
            completion.set_exit_status(1);
            completion.set_error_message("launch reservation does not exist".into());
            return Ok(());
        };
        if !gate.request_start() {
            completion.set_exit_status(1);
            completion.set_error_message("launch reservation revoked or already started".into());
            return Ok(());
        }
        self.pending_start_completions
            .insert(terminal_id, completion);
        self.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
            terminal_id,
            terminal_action: TerminalAction::RunCommand(command),
            generation: 0,
        }))
    }

    fn spawn_pane(
        &mut self,
        terminal_action: Option<TerminalAction>,
        mut pending: PendingPaneSpawn,
    ) -> Result<()> {
        // Retain the requested invocation before applying a default shell or inherited cwd.
        let mut invoked_with = terminal_action.as_ref().map(|action| match action {
            TerminalAction::RunCommand(command) => Run::Command(command.clone()),
            TerminalAction::OpenFile(payload) => Run::EditFile(
                payload.path.clone(),
                payload.line_number,
                payload.cwd.clone(),
            ),
        });
        let client_or_tab_index = pending.client_or_tab_index;
        let terminal_action = self.prepare_terminal_action(terminal_action, client_or_tab_index);
        let terminal_id = self.reserve_terminal_id().inspect_err(|error| {
            // Managed launches already carry tab metadata, so answer_after leaves them alone.
            if let Some(completion) = pending.completion_tx.as_mut()
                && let Some(gate) = &completion.launch
            {
                gate.revoke(LaunchReason::PlacementRevoked);
                gate.cleaned();
                completion.set_exit_status(1);
                completion.set_error_message(format!("{error:#}"));
            }
        })?;
        let starts_held = matches!(&terminal_action, TerminalAction::RunCommand(command) if command.hold_on_start);
        let completes_after_start = !starts_held
            && match &terminal_action {
                TerminalAction::RunCommand(command) => !command.defers_spawn(),
                TerminalAction::OpenFile(_) => true,
            };
        let wait_for_start = !starts_held
            && pending
                .completion_tx
                .as_ref()
                .is_some_and(|completion| completes_after_start || completion.wait_for_agent_start);
        if completes_after_start && let Some(Run::Command(command)) = &mut invoked_with {
            command.project_directory = None;
        }
        // Placement carries a pane ID, so even an undelivered placement can look
        // successful. Keep our half through the handoff, or through startup if requested.
        if let Some(completion) = pending.completion_tx.take() {
            let (placement, startup) = completion.split_for_startup();
            pending.completion_tx = Some(placement);
            self.pending_start_completions.insert(terminal_id, startup);
        }
        if let Some(gate) = pending
            .completion_tx
            .as_ref()
            .and_then(|c| c.launch.clone())
        {
            gate.allocated(terminal_id);
            self.bus
                .senders
                .launches
                .gates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(terminal_id, gate);
        }
        if let Some(completion) = pending.completion_tx.as_mut() {
            completion.set_affected_pane_id(PaneId::Terminal(terminal_id));
        }
        let err_context = || format!("failed to spawn terminal for {client_or_tab_index:?}");
        // Held and deferred commands open at placement. Local commands and editors
        // notify their originating plugin only once the worker has started them.
        if !completes_after_start && invoked_with.is_some() {
            self.announce_pane_opened(terminal_id, &terminal_action)
                .with_context(err_context)
                .inspect_err(|error| self.fail_start(terminal_id, error))?;
        }
        self.bus
            .senders
            .send_to_screen(pending.screen_instruction(terminal_id, invoked_with, starts_held))
            .with_context(err_context)
            .inspect_err(|error| self.fail_start(terminal_id, error))?;
        if !starts_held {
            self.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
                terminal_id,
                terminal_action,
                generation: 0,
            }))?;
        }
        if !wait_for_start {
            self.pending_start_completions.remove(&terminal_id);
        }
        Ok(())
    }

    fn apply_run_instruction(
        &mut self,
        run_instruction: Option<Run>,
        default_shell: TerminalAction,
        deferred_spawns: &mut Vec<PendingTerminalSpawn>,
    ) -> Result<Option<SpawnedPane>> {
        let (action, command) = match run_instruction {
            Some(Run::Plugin(_)) => return Ok(None),
            Some(Run::Command(mut command)) => {
                if command.cwd.is_none()
                    && !command.target.is_remote()
                    && let TerminalAction::RunCommand(default) = &default_shell
                {
                    command.cwd = default.cwd.clone();
                }
                (TerminalAction::RunCommand(command.clone()), Some(command))
            },
            Some(Run::Cwd(cwd)) => (
                self.get_default_terminal(Some(cwd), Some(default_shell)),
                None,
            ),
            Some(Run::EditFile(path, line, cwd)) => (
                TerminalAction::OpenFile(OpenFilePayload::new(
                    Run::edit_argument(&path, cwd.as_deref()).to_path_buf(),
                    line,
                    cwd,
                )),
                None,
            ),
            None => (default_shell, None),
        };
        let terminal_id = self.reserve_terminal_id()?;
        let held = matches!(&action, TerminalAction::RunCommand(command) if command.hold_on_start);
        if !held {
            deferred_spawns.push(PendingTerminalSpawn {
                terminal_id,
                terminal_action: action,
                generation: 0,
            });
        }
        Ok(Some((terminal_id, held, command, None)))
    }
    /// Record what a pane's command says about the pane itself, each time one starts in it.
    fn track_launch(&mut self, terminal_id: TerminalId, command: &RunCommand) {
        self.claim_scrollback_dump(terminal_id, command);
        self.terminal_launch_commands
            .insert(terminal_id, command.clone());
    }

    /// Take ownership of the scrollback dump an editor command was opened on.
    ///
    /// A dump moves with its editor's command, so a pane adopted from another session (or
    /// rerun after being stranded) names its own dump; from here this session deletes it when
    /// the pane closes. The session it came from forgot it when it let the pane go.
    pub(crate) fn claim_scrollback_dump(&mut self, terminal_id: TerminalId, command: &RunCommand) {
        let tmp_dir = match self.bus.senders.context() {
            Ok(context) => context.paths.tmp_dir().to_path_buf(),
            Err(error) => {
                Err::<(), _>(error)
                    .context("claim scrollback dump")
                    .non_fatal();
                return;
            },
        };
        if let Some(dump) = yinz_bus::scrollback_dump::scrollback_dump_in_command(&tmp_dir, command)
        {
            // A pane rerun on another dump no longer shows the one it had, and nothing else
            // would delete that one now that its entry is replaced.
            if let Some(previous) = self.scrollback_dumps.insert(terminal_id, dump.clone())
                && previous != dump
            {
                yinz_bus::scrollback_dump::remove_scrollback_dump(&tmp_dir, &previous).non_fatal();
            }
        }
    }

    /// Close a held pane that has moved to another session. Its dump went with it, so it is
    /// forgotten rather than deleted.
    pub(crate) fn close_departed_pane(&mut self, id: PaneId) -> Result<()> {
        if let PaneId::Terminal(terminal_id) = id {
            self.scrollback_dumps.remove(&terminal_id);
        }
        self.close_pane(id)
    }

    /// The remote check comes first, and deliberately so. For a remote pane
    /// `id_to_child_pid` holds nothing usable, and a pid from another machine is
    /// worse than no pid at all: pid spaces are per-machine, so it names some
    /// unrelated *local* process, and a `SIGKILL` meant for a pane lands on it.
    /// Asking "is this pane remote" before "what is its pid" is what keeps that
    /// from being possible.
    fn signal_pane_child(&self, terminal_id: TerminalId, signal: ChildSignal) {
        let err_context = || format!("failed to send {signal:?} to pane {terminal_id}");
        let os_input = match self.bus.os_input.as_ref() {
            Some(os_input) => os_input,
            None => return,
        };
        if os_input.is_remote_pane(terminal_id) {
            os_input
                .signal_remote_child(terminal_id, signal)
                .with_context(err_context)
                .non_fatal();
            return;
        }
        match self.id_to_child_pid.get(&terminal_id) {
            Some(&child_pid) => {
                let result = match signal {
                    ChildSignal::Hup => os_input.kill(child_pid),
                    ChildSignal::Int => os_input.send_sigint(child_pid),
                    ChildSignal::Kill => os_input.force_kill(child_pid),
                    ChildSignal::Cont => os_input.send_sigcont(child_pid),
                };
                result.with_context(err_context).non_fatal();
            },
            None => {
                log::warn!("Terminal pane {terminal_id} not found or not running");
            },
        }
    }

    /// Open a scrollback dump in an editor pane that replaces the target pane in place.
    ///
    /// From here the dump belongs to that editor pane: it is deleted when the pane closes,
    /// including after a failed start, or right away if the pane cannot be set up at all.
    pub(crate) fn open_scrollback_editor(
        &mut self,
        scrollback_dump: PathBuf,
        line_number: Option<usize>,
        client_tab_index_or_pane_id: ClientTabIndexOrPaneId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        let err_context = || "failed to open in-place editor for client".to_string();

        let terminal_action = self.prepare_terminal_action(
            Some(TerminalAction::OpenFile(OpenFilePayload::new(
                scrollback_dump.clone(),
                line_number,
                None,
            ))),
            client_tab_index_or_pane_id,
        );
        let terminal_id = match self.reserve_terminal_id() {
            Ok(terminal_id) => terminal_id,
            Err(error) => {
                remove_dump(&self.bus.senders, &scrollback_dump).non_fatal();
                return Err(error).with_context(err_context);
            },
        };
        self.scrollback_dumps.insert(terminal_id, scrollback_dump);
        if let Some(completion) = completion_tx {
            self.pending_start_completions
                .insert(terminal_id, completion);
        }
        self.bus
            .senders
            .send_to_screen(ScreenInstruction::OpenInPlaceEditor(
                PaneId::Terminal(terminal_id),
                client_tab_index_or_pane_id,
            ))
            .with_context(err_context)
            .inspect_err(|error| self.fail_start(terminal_id, error))?;
        self.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
            terminal_id,
            terminal_action,
            generation: 0,
        }))
        .with_context(err_context)
    }

    /// Delete the scrollback dump the editor in this pane was opened on, if it has one.
    fn remove_scrollback_dump(&mut self, terminal_id: TerminalId) {
        if let Some(path) = self.scrollback_dumps.remove(&terminal_id) {
            remove_dump(&self.bus.senders, &path).non_fatal();
        }
    }

    fn cleanup_managed_terminal(
        &mut self,
        terminal: TerminalId,
        reader: Option<tokio::task::JoinHandle<()>>,
    ) -> Result<()> {
        let os = self
            .bus
            .os_input
            .as_ref()
            .context("no OS I/O interface found")?
            .box_clone();
        let gate = self
            .bus
            .senders
            .launches
            .gate(terminal)
            .context("managed cleanup lost its launch")?;
        let state = gate.snapshot();
        if state.cleanup_started {
            return Ok(());
        }
        if !state.claimed || state.non_execution_proven {
            if !gate.request_cleanup() {
                return Ok(());
            }
            match os.clear_terminal_id(terminal) {
                Ok(()) => {
                    gate.cleaned();
                    return Ok(());
                },
                Err(error) => {
                    gate.cleanup_unknown();
                    return Err(error).context("release never-started launch allocation");
                },
            }
        }
        if state.worker_pending {
            // The off-thread exec still owns its eventual child. Its handback captures the
            // complete supervisor identity before requesting and confirming teardown.
            return Ok(());
        }
        if !gate.request_cleanup() {
            return Ok(());
        }
        self.spawn_workers.push(std::thread::spawn(move || {
            let confirmed = os.clear_terminal_id_confirmed(terminal, state.child_pid);
            if let Some(reader) = reader {
                let _ = yinz_bus::global_async_runtime::get_tokio_runtime().block_on(reader);
            }
            match confirmed {
                Ok(true) => gate.cleaned(),
                Ok(false) => gate.cleanup_unknown(),
                Err(error) => {
                    gate.cleanup_unknown();
                    Err::<(), _>(error)
                        .context("confirm owned launch teardown")
                        .non_fatal();
                },
            }
        }));
        Ok(())
    }

    pub(crate) fn close_pane(&mut self, id: PaneId) -> Result<()> {
        let err_context = || format!("failed to close for pane {id:?}");
        match id {
            PaneId::Terminal(id) => {
                self.pending_terminal_spawns.remove(&id);
                let launch_gate = self.bus.senders.launches.gate(id);
                if let Some(gate) = &launch_gate {
                    gate.revoke(LaunchReason::PlacementRevoked);
                }

                self.pending_write_cancellations.remove(&id);
                if let Some(placement) = self.awaiting_placement.remove(&id) {
                    placement
                        .cancelled
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                if let Some(mut completion) = self.pending_start_completions.remove(&id) {
                    let message = match launch_gate
                        .as_ref()
                        .and_then(|gate| gate.snapshot().revoked)
                    {
                        Some(LaunchReason::SourceChanged) => {
                            "source pane changed or is no longer available in this session"
                        },
                        _ => "pane closed during command startup",
                    };
                    completion.set_exit_status(1);
                    completion.set_error_message(message.into());
                }
                // Queued requests drop unconfirmed, as do late worker results.
                self.reruns.remove(&id);
                // Nothing here reuses the reader's socket, so there is nothing to wait
                // for (the warp path, which does reuse it, waits in
                // `stop_readers_for_warp`).
                let reader = self.stop_terminal_reader(id);
                // Signal before forgetting the pid: the helper needs it, and for
                // a remote pane there is no pid to forget in the first place.
                self.signal_pane_child(id, ChildSignal::Hup);
                self.id_to_child_pid.remove(&id);
                self.terminal_launch_commands.remove(&id);
                self.remove_scrollback_dump(id);
                self.pane_activity_flags.remove(&id);
                self.forget_terminal_cwd(id);
                self.forget_terminal_host(id);
                self.terminal_cmds.remove(&id);
                self.forget_terminal_foreground(id);
                if launch_gate.is_some() {
                    self.cleanup_managed_terminal(id, reader)
                        .with_context(err_context)
                        .non_fatal();
                } else {
                    self.bus
                        .os_input
                        .as_ref()
                        .context("no OS I/O interface found")?
                        .clear_terminal_id(id)
                        .with_context(err_context)
                        .non_fatal();
                }
            },
            PaneId::Plugin(pid) => drop(
                self.bus
                    .senders
                    .send_to_plugin(PluginInstruction::Unload(pid)),
            ),
        }
        Ok(())
    }
    pub(crate) fn close_tab(&mut self, ids: Vec<PaneId>) -> Result<()> {
        for id in ids {
            self.close_pane(id)
                .with_context(|| format!("failed to close tab for pane {id:?}"))?;
        }
        Ok(())
    }

    pub(crate) fn set_active_pane(&mut self, pane_id: Option<PaneId>, client_id: ClientId) {
        if let Some(pane_id) = pane_id {
            self.active_panes.insert(client_id, pane_id);
        }
    }
    /// A departed client is focused nowhere: its pane no longer gives new panes their cwd, and
    /// it is no longer among the clients a cwd or command change concerns.
    pub(crate) fn remove_client(&mut self, client_id: ClientId) {
        self.active_panes.remove(&client_id);
    }
    pub(crate) fn rerun_command_in_pane(
        &mut self,
        pane_id: PaneId,
        mut run_command: RunCommand,
    ) -> Result<()> {
        let err_context = || format!("failed to rerun command in pane {:?}", pane_id);
        match pane_id {
            PaneId::Terminal(id) => {
                self.authorize_ordinary_rerun(id)?;
                match run_command.originating_plugin.as_ref() {
                    // A per-step context set by the caller wins over the pane's original one,
                    // and becomes the answer for later reruns of this pane too.
                    Some(originating_plugin) => {
                        self.originating_plugins
                            .insert(id, originating_plugin.clone());
                    },
                    None => {
                        if let Some(originating_plugins) = self.originating_plugins.get(&id) {
                            run_command.originating_plugin = Some(originating_plugins.clone());
                        }
                    },
                }
                self.track_launch(id, &run_command);
                self.stop_terminal_reader(id);
                let _ = self.id_to_child_pid.remove(&id); // if all is wlel, this shouldn't be here
                let previous_host = self.host_of_pane(&PaneId::Terminal(id));
                let requested_cwd = run_command.cwd.clone();
                let rerun = self
                    .bus
                    .os_input
                    .as_mut()
                    .context("no OS I/O interface found")
                    .and_then(|os_input| {
                        os_input.re_run_command_in_terminal(
                            id,
                            run_command.clone(),
                            terminal_quit_callback(
                                self.bus.senders.clone(),
                                &TerminalAction::RunCommand(run_command),
                            ),
                        )
                    })
                    .map(|(reader, child_pid)| SpawnedRerun { reader, child_pid });
                self.finish_rerun(pane_id, previous_host, requested_cwd, rerun)
                    .with_context(err_context)
            },
            _ => Err(anyhow!("cannot respawn plugin panes")).with_context(err_context),
        }
    }

    fn finish_rerun(
        &mut self,
        pane_id: PaneId,
        previous_host: Option<String>,
        requested_cwd: Option<PathBuf>,
        spawned: Result<SpawnedRerun>,
    ) -> Result<()> {
        let PaneId::Terminal(id) = pane_id else {
            return Err(anyhow!("cannot respawn plugin panes"));
        };
        if spawned.is_err() {
            if previous_host != self.host_of_pane(&pane_id) {
                self.forget_terminal_cwd(id);
            }
            self.re_report_terminal_host(id);
        }
        let SpawnedRerun { reader, child_pid } = spawned?;
        self.process_serial += 1;
        self.replaced.insert(id);
        self.terminal_cmds.remove(&id);
        self.terminal_cwds.remove(&id);
        self.terminal_reported_commands.remove(&id);
        self.terminal_detected_themes.remove(&id);
        self.id_to_child_pid.remove(&id);
        self.bus
            .senders
            .send_to_screen(ScreenInstruction::PaneReplaced(
                id,
                self.host_of_pane(&pane_id),
                self.process_serial,
            ))?;
        self.start_terminal_reader(id, reader);
        if let Some(child_pid) = child_pid {
            self.id_to_child_pid.insert(id, child_pid);
            self.capture_initial_cwd(id, child_pid, requested_cwd);
        }
        if let Some(flag) = self.pane_activity_flags.get(&id) {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.update_and_report_cwds();
        if let Some(plugin) = self.originating_plugins.get(&id) {
            self.bus.senders.send_plugin_event(
                plugin.plugin_id,
                plugin.client_id,
                plugin.generation,
                Event::CommandPaneReRun(id, plugin.context.clone()),
            )?;
        }
        Ok(())
    }

    pub(crate) fn reconfigure(
        &mut self,
        default_editor: Option<PathBuf>,
        post_command_discovery_hook: Option<String>,
    ) {
        self.default_editor = default_editor;
        self.post_command_discovery_hook = post_command_discovery_hook;
    }

    pub(crate) fn send_sigint_to_pane(&self, pane_id: PaneId) {
        match pane_id {
            PaneId::Terminal(terminal_id) => {
                self.signal_pane_child(terminal_id, ChildSignal::Int);
            },
            PaneId::Plugin(plugin_id) => {
                log::warn!("Cannot send SIGINT to plugin pane {}", plugin_id);
            },
        }
    }

    /// Tell the OS layer where to send suspend/resume news.
    ///
    /// Registered once for the whole session rather than per pane: unlike
    /// `quit_cb` this carries no per-pane policy, so one closure serves every
    /// pane and no spawn signature has to grow a parameter for it.
    pub(crate) fn register_child_state_callback(&self) {
        let Some(os_input) = self.bus.os_input.as_ref() else {
            return;
        };
        let senders = self.bus.senders.clone();
        os_input.set_child_state_callback(Arc::new(move |terminal_id, state| {
            let suspended = matches!(state, ChildRunState::Stopped);
            let _ = senders.send_to_screen(ScreenInstruction::SetPaneSuspended(
                PaneId::Terminal(terminal_id),
                suspended,
            ));
        }));
    }

    /// Tell the OS layer where a remote pane's agent hook reports go: the same
    /// place `yinz action agent-report` takes a local pane's, minus the
    /// action. Registered once, like the child state callback.
    pub(crate) fn register_agent_report_callback(&self) {
        let Some(os_input) = self.bus.os_input.as_ref() else {
            return;
        };
        let senders = self.bus.senders.clone();
        os_input.set_agent_report_callback(Arc::new(move |terminal_id, kind, json| {
            handle_remote_agent_report(&senders, terminal_id, &kind, json)
                .with_context(|| format!("failed to apply an agent report from pane {terminal_id}"))
                .non_fatal();
        }));
    }

    /// Wake a pane whose root process was stopped by `^Z`.
    ///
    /// The pane's own `SIGCONT` can never come from inside it: the process is
    /// stopped, and a command pane has no shell above it to run `fg`.
    pub(crate) fn resume_suspended_pane(&self, pane_id: PaneId) {
        match pane_id {
            PaneId::Terminal(terminal_id) => {
                self.signal_pane_child(terminal_id, ChildSignal::Cont);
            },
            PaneId::Plugin(plugin_id) => {
                log::warn!("Cannot resume plugin pane {}", plugin_id);
            },
        }
    }

    pub(crate) fn send_sigkill_to_pane(&self, pane_id: PaneId) {
        match pane_id {
            PaneId::Terminal(terminal_id) => {
                self.signal_pane_child(terminal_id, ChildSignal::Kill);
            },
            PaneId::Plugin(plugin_id) => {
                log::warn!("Cannot send SIGKILL to plugin pane {}", plugin_id);
            },
        }
    }
}

impl Drop for Pty {
    // SSH brokers keep their processes available for later adoption.
    fn drop(&mut self) {
        let child_ids: HashSet<TerminalId> = self
            .id_to_child_pid
            .keys()
            .chain(self.pending_terminal_spawns.keys())
            .chain(self.awaiting_placement.keys())
            .copied()
            .collect();
        for id in child_ids {
            self.close_pane(PaneId::Terminal(id))
                .with_context(|| format!("failed to close pane {id}"))
                .non_fatal();
        }
        // Editors whose process this session no longer tracks still leave no dump behind.
        for path in std::mem::take(&mut self.scrollback_dumps).into_values() {
            remove_dump(&self.bus.senders, &path).non_fatal();
        }
        // The layout the session ends with may still be on its way to the disk.
        if let Some(worker) = self.layout_worker.take() {
            worker.finish();
        }
    }
}

/// Startup failures that identify the pane where their message belongs.
fn pane_start_failure(err: &anyhow::Error) -> Option<(TerminalId, String)> {
    match err.downcast_ref::<YinzError>()? {
        YinzError::CommandNotFound {
            terminal_id,
            command,
        } => Some((
            *terminal_id,
            format!(
                "Command not found: {command}\n\rIf you were including arguments as part of \
                 the command, try including them as 'args' instead."
            ),
        )),
        YinzError::PaneStartFailed {
            terminal_id,
            message,
        } => Some((*terminal_id, message.clone())),
        _ => None,
    }
}

fn send_pane_error_to_screen(
    senders: &ThreadSenders,
    terminal_id: TerminalId,
    message: String,
    run_command: RunCommand,
) -> Result<()> {
    let err_context = || format!("failed to report a failed start for terminal {terminal_id}");
    senders
        .send_to_screen(ScreenInstruction::PtyBytes(
            terminal_id,
            message.into_bytes(),
        ))
        .with_context(err_context)?;
    senders
        .send_to_screen(ScreenInstruction::HoldPane(
            PaneId::Terminal(terminal_id),
            Some(2),
            run_command,
        ))
        .with_context(err_context)?;
    Ok(())
}

#[cfg(test)]
#[path = "./unit/pty_tests.rs"]
mod pty_tests;
