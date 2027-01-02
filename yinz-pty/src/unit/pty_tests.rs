use super::layouts::PendingLayoutOverride;
use super::warp::release_pane_for_warp;
use super::warp::release_tab_for_warp;
use super::warp::release_tab_with_held_for_warp;
use super::warp::strand_pane_after_warp;
use super::warp::warp_restart_command;
use super::warp::READER_SHUTDOWN_TIMEOUT;
use crate::os_input_output::AsyncReader;
use crate::os_input_output::ReleasedPane;
use crate::ServerInstruction;
use std::time::Duration;
use yinz_bus::os_input_output::{
    ClientTransport, RemotePanes, ServerEnvironment, SupervisorThemeHooks, TerminalIo,
    TerminalProcesses, TerminalSourceRef, TerminalSupervision,
};
use yinz_bus::screen::ApplyLayoutRequest;
use yinz_types::data::GetPaneCwdResponse;
use yinz_types::data::GetPaneGitProbeResponse;
use yinz_types::data::GetPanePidResponse;
use yinz_types::data::GetPaneRunningCommandResponse;
use yinz_types::data::PaneProcessMetadata;
use yinz_types::data::WarpedPane;
use yinz_types::data::WarpedTab;
use yinz_types::input::layout::FloatingPaneLayout;
use yinz_types::input::layout::RunPluginOrAlias;
use yinz_types::input::layout::TabLayoutInfo;
use yinz_types::input::layout::TiledPaneLayout;
#[cfg(test)]
const CLIENT_1: yinz_types::internal_ids::ClientId = yinz_types::internal_ids::ClientId::new(1);
#[cfg(test)]
const TERMINAL_3: yinz_types::internal_ids::TerminalId =
    yinz_types::internal_ids::TerminalId::new(3);
#[cfg(test)]
const TERMINAL_41: yinz_types::internal_ids::TerminalId =
    yinz_types::internal_ids::TerminalId::new(41);

use super::*;
use crate::background_jobs::BackgroundJob;
use crate::os_input_output::{RemoteGitProbe, RemoteStatus};
use crate::plugins::PluginInstruction;
use crate::session_layout_metadata::SessionLayoutMetadata;
use crate::thread_bus::Bus;
use interprocess::local_socket::Stream as LocalSocketStream;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use yinz_runtime::channels::{self, SenderWithContext, Shutdown};
use yinz_types::agent::report::AgentReportState;
use yinz_types::agent::{AgentSource, AgentState, HOOK_BROADCAST_MAX_BYTES};
use yinz_types::command::PaneTarget;
use yinz_types::data::Event;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::input::command::RunCommand;
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::SupervisorId;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabPosition;
use yinz_types::style::Palette;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::ServerToClientMsg,
};

/// The plugin thread's end of the bus a test pty sends on.
type PluginReceiver = channels::Receiver<(PluginInstruction, ErrorContext)>;
/// The screen thread's end of the bus a test pty sends on.
type ScreenReceiver = channels::Receiver<(ScreenInstruction, ErrorContext)>;

struct HookGate {
    entered: channels::Sender<()>,
    release: channels::Receiver<()>,
}

#[derive(Clone)]
struct MockOsApi {
    cwds: Arc<Mutex<HashMap<ProcessId, PathBuf>>>,
    terminal_source_refs: Arc<Mutex<HashMap<TerminalId, TerminalSourceRef>>>,
    cmds: Arc<Mutex<HashMap<ProcessId, Vec<String>>>>,
    cmds_by_ppid: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// The saved-command filters that were run, in order.
    saved_command_hooks: Arc<Mutex<Vec<String>>>,
    /// Makes each run of the filter announce itself, then wait for its turn.
    saved_command_gate: Arc<Mutex<Option<HookGate>>>,
    /// Every pid-addressed signal, recorded so a test can assert one was never
    /// sent. This is the whole point for remote panes: the failure being guarded
    /// against is a signal that *is* delivered, to the wrong process.
    local_signals: Arc<Mutex<Vec<(ProcessId, &'static str)>>>,
    remote_panes: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    remote_signals: Arc<Mutex<Vec<(TerminalId, ChildSignal)>>>,
    remote_status: Arc<Mutex<HashMap<TerminalId, RemoteStatus>>>,
    remote_hosts: Arc<Mutex<HashMap<TerminalId, String>>>,
    /// What each remote pane's machine last said about its folder, as the
    /// broker's `GitProbe` arrives.
    remote_git_probes: Arc<Mutex<HashMap<TerminalId, RemoteGitProbe>>>,
    /// Panes this backend will refuse to warp, and why.
    ///
    /// Absent means yes. A real backend answers out of the maps the release
    /// would use; this one answers out of what a test put here.
    warp_refusals: Arc<Mutex<HashMap<TerminalId, String>>>,
    /// Panes that were asked whether they can go, in order.
    warp_checks: Arc<Mutex<Vec<TerminalId>>>,
    /// Panes whose release fails *after* the check said yes — the shape of a
    /// remote broker that will not confirm a handoff, and the only case where a
    /// pane really is cut loose.
    unreleasable: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    /// Remote panes that give up input on their release, and how much.
    discarded_input: Arc<Mutex<HashMap<TerminalId, u64>>>,
    /// Every id the release was actually attempted for, so a test can assert it
    /// was never attempted at all.
    release_attempts: yinz_test_support::Watched<Vec<TerminalId>>,
    /// The budget each release was handed, so a test can assert the caller's
    /// deadline reached this far down rather than stopping at a constant.
    release_budgets: Arc<Mutex<Vec<std::time::Duration>>>,
    /// Hold each reply until this many panes have requested a release.
    release_group_size: usize,
    /// Every command handed to `re_run_command_in_terminal`, so a test can see what a respawn
    /// actually asked the OS to run - the `originating_plugin` it carried included.
    rerun_commands: Arc<Mutex<Vec<RunCommand>>>,
    rerun_failures: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    clear_failures: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    /// Every id handed to `clear_terminal_id`, the teardown funnel, so a test can assert a
    /// pane that was closed out from under a worker still went through it.
    cleared_terminal_ids: Arc<Mutex<Vec<TerminalId>>>,
    spawn_started: Arc<Barrier>,
    spawn_release: Arc<Barrier>,
    transport_started: Arc<Barrier>,
    transport_release: Arc<Barrier>,
    next_terminal_id: Arc<AtomicU32>,
    resolved_spawns: Arc<Mutex<Vec<TerminalId>>>,
    initial_sizes: Arc<Mutex<Vec<TerminalSize>>>,
    exit_during_spawn: bool,
    fail_reservations: Arc<Mutex<bool>>,
    /// How many local spawns still succeed before they start failing the way
    /// `fail_local_spawns` makes them fail, so a test can spawn a pane for real
    /// and then break the one after it.
    reservations_to_allow: Arc<Mutex<usize>>,
    adopted_command: Arc<Mutex<Option<RunCommand>>>,
    adopted_buffered: Arc<Mutex<Vec<u8>>>,
    migration_owned: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    /// Every identity a session migration reserved, in order.
    migration_reservations: Arc<Mutex<Vec<TerminalId>>>,
    /// The terminals that were given to apps of clients.
    app_terminals: Arc<Mutex<Vec<TerminalId>>>,
    /// The supervisor process of each terminal whose migration address is known.
    migration_supervisors: Arc<Mutex<HashMap<TerminalId, ProcessId>>>,
    /// Terminals whose supervisor accepts a migration's attachment.
    migration_reachable: Arc<Mutex<std::collections::HashSet<TerminalId>>>,
    /// Whether each supervisor process has exited. One that is absent cannot be inspected.
    supervisor_exits: Arc<Mutex<HashMap<ProcessId, bool>>>,
}

impl MockOsApi {
    fn new() -> Self {
        MockOsApi {
            cwds: Arc::new(Mutex::new(HashMap::new())),
            terminal_source_refs: Default::default(),
            migration_owned: Default::default(),
            migration_reservations: Default::default(),
            app_terminals: Default::default(),
            migration_supervisors: Default::default(),
            migration_reachable: Default::default(),
            supervisor_exits: Default::default(),
            cmds: Arc::new(Mutex::new(HashMap::new())),
            cmds_by_ppid: Arc::new(Mutex::new(HashMap::new())),
            saved_command_hooks: Default::default(),
            saved_command_gate: Default::default(),
            local_signals: Arc::new(Mutex::new(Vec::new())),
            remote_panes: Arc::new(Mutex::new(std::collections::HashSet::new())),
            remote_signals: Arc::new(Mutex::new(Vec::new())),
            remote_status: Arc::new(Mutex::new(HashMap::new())),
            remote_hosts: Arc::new(Mutex::new(HashMap::new())),
            remote_git_probes: Arc::new(Mutex::new(HashMap::new())),
            warp_refusals: Arc::new(Mutex::new(HashMap::new())),
            warp_checks: Arc::new(Mutex::new(Vec::new())),
            unreleasable: Arc::new(Mutex::new(std::collections::HashSet::new())),
            discarded_input: Default::default(),
            release_attempts: Default::default(),
            release_budgets: Arc::new(Mutex::new(Vec::new())),
            release_group_size: 1,
            rerun_commands: Arc::new(Mutex::new(Vec::new())),
            rerun_failures: Arc::new(Mutex::new(std::collections::HashSet::new())),
            clear_failures: Arc::new(Mutex::new(std::collections::HashSet::new())),
            cleared_terminal_ids: Arc::new(Mutex::new(Vec::new())),
            spawn_started: Arc::new(Barrier::new(1)),
            spawn_release: Arc::new(Barrier::new(1)),
            transport_started: Arc::new(Barrier::new(1)),
            transport_release: Arc::new(Barrier::new(1)),
            next_terminal_id: Arc::new(AtomicU32::new(0)),
            resolved_spawns: Arc::new(Mutex::new(vec![])),
            initial_sizes: Arc::new(Mutex::new(vec![])),
            exit_during_spawn: false,
            fail_reservations: Arc::new(Mutex::new(false)),
            reservations_to_allow: Arc::new(Mutex::new(0)),
            adopted_command: Arc::new(Mutex::new(None)),
            adopted_buffered: Default::default(),
        }
    }
    fn rerun_commands(&self) -> Vec<RunCommand> {
        self.rerun_commands.lock().unwrap().clone()
    }
    fn fail_rerun_of(&self, terminal_id: TerminalId) {
        self.rerun_failures.lock().unwrap().insert(terminal_id);
    }
    fn fail_clear_of(&self, terminal_id: TerminalId) {
        self.clear_failures.lock().unwrap().insert(terminal_id);
    }
    fn refuse_to_warp(&self, terminal_id: TerminalId, why: &str) {
        self.warp_refusals
            .lock()
            .unwrap()
            .insert(terminal_id, why.to_owned());
    }
    fn fail_the_release_of(&self, terminal_id: TerminalId) {
        self.unreleasable.lock().unwrap().insert(terminal_id);
    }
    fn release_attempts(&self) -> Vec<TerminalId> {
        self.release_attempts.get()
    }
    fn release_budgets(&self) -> Vec<std::time::Duration> {
        self.release_budgets.lock().unwrap().clone()
    }
    fn set_remote_host(&self, terminal_id: TerminalId, host: &str) {
        self.remote_panes.lock().unwrap().insert(terminal_id);
        self.remote_hosts
            .lock()
            .unwrap()
            .insert(terminal_id, host.to_owned());
    }
    fn set_remote_git_probe(&self, terminal_id: TerminalId, probe: RemoteGitProbe) {
        self.remote_panes.lock().unwrap().insert(terminal_id);
        self.remote_git_probes
            .lock()
            .unwrap()
            .insert(terminal_id, probe);
    }
    fn set_remote_status(&self, terminal_id: TerminalId, status: RemoteStatus) {
        self.remote_panes.lock().unwrap().insert(terminal_id);
        self.remote_status
            .lock()
            .unwrap()
            .insert(terminal_id, status);
    }
    fn mark_remote(&self, terminal_id: TerminalId) {
        self.remote_panes.lock().unwrap().insert(terminal_id);
    }
    fn local_signals(&self) -> Vec<(ProcessId, &'static str)> {
        self.local_signals.lock().unwrap().clone()
    }
    fn remote_signals(&self) -> Vec<(TerminalId, ChildSignal)> {
        self.remote_signals.lock().unwrap().clone()
    }
    fn set_cwd(&self, pid: ProcessId, path: PathBuf) {
        self.cwds.lock().unwrap().insert(pid, path);
    }
    fn set_cmd(&self, pid: ProcessId, cmd: Vec<String>) {
        self.cmds.lock().unwrap().insert(pid, cmd);
    }
    fn set_foreground_cmd(&self, ppid: ProcessId, cmd: Vec<String>) {
        self.cmds_by_ppid
            .lock()
            .unwrap()
            .insert(ppid.to_string(), cmd);
    }
    fn clear_foreground_cmd(&self, ppid: ProcessId) {
        self.cmds_by_ppid.lock().unwrap().remove(&ppid.to_string());
    }
}

impl SupervisorThemeHooks for MockOsApi {}

impl TerminalIo for MockOsApi {
    fn set_terminal_size_using_terminal_id(
        &self,
        _: TerminalId,
        _: u16,
        _: u16,
        _: Option<u16>,
        _: Option<u16>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn write_to_tty_stdin(&self, _: TerminalId, buf: &[u8]) -> anyhow::Result<usize> {
        Ok(buf.len())
    }
    fn tcdrain(&self, _: TerminalId) -> anyhow::Result<()> {
        Ok(())
    }
}

impl TerminalProcesses for MockOsApi {
    fn spawn_terminal(
        &self,
        _: TerminalAction,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to spawn_terminal in test")
    }
    fn resolve_spawn(
        &self,
        terminal_id: TerminalId,
        terminal_action: TerminalAction,
        _default_editor: Option<PathBuf>,
        _report_progress: &mut dyn FnMut(&str),
    ) -> anyhow::Result<crate::os_input_output::ResolvedSpawn> {
        let command = match terminal_action {
            TerminalAction::RunCommand(command) => command,
            TerminalAction::OpenFile(payload) => RunCommand {
                command: "editor".into(),
                cwd: payload.cwd,
                ..Default::default()
            },
        };
        if command.defers_spawn() {
            self.spawn_started.wait();
            self.spawn_release.wait();
        }
        if self.rerun_failures.lock().unwrap().contains(&terminal_id) {
            return Err(YinzError::CommandNotFound {
                terminal_id,
                command: command.command.to_string_lossy().into_owned(),
            }
            .into());
        }
        let rerun_command = command.clone();
        Ok(crate::os_input_output::ResolvedSpawn {
            terminal_id,
            initial_size: None,
            command,
            rerun_command,
            endpoint: Some(crate::os_input_output::RemoteEndpoint {
                host: "resolved-host".to_owned(),
                ssh_options: Default::default(),
            }),
        })
    }
    fn spawn_resolved(
        &self,
        resolved: crate::os_input_output::ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        self.initial_sizes.lock().unwrap().push(
            resolved
                .initial_size
                .expect("launch must have a placed size"),
        );
        if self.exit_during_spawn {
            quit_cb(
                PaneId::Terminal(resolved.terminal_id),
                Some(0),
                resolved.command.clone(),
            );
        }
        self.transport_started.wait();
        self.transport_release.wait();
        self.resolved_spawns
            .lock()
            .unwrap()
            .push(resolved.terminal_id);
        Ok((
            resolved.terminal_id,
            Box::new(crate::os_input_output::NullAsyncReader),
            None,
        ))
    }
    fn resolve_rerun(
        &self,
        terminal_id: TerminalId,
        command: RunCommand,
        _report_progress: &mut dyn FnMut(&str),
    ) -> anyhow::Result<crate::os_input_output::ResolvedSpawn> {
        if command.defers_spawn() {
            self.spawn_started.wait();
            self.spawn_release.wait();
        }
        if self.rerun_failures.lock().unwrap().contains(&terminal_id) {
            return Err(anyhow!("injected rerun failure"));
        }
        let rerun_command = command.clone();
        Ok(crate::os_input_output::ResolvedSpawn {
            terminal_id,
            initial_size: None,
            command,
            rerun_command,
            endpoint: Some(crate::os_input_output::RemoteEndpoint {
                host: "resolved-host".to_owned(),
                ssh_options: Default::default(),
            }),
        })
    }
    fn give_terminal_to_app(&self, terminal_id: TerminalId) -> Result<()> {
        self.app_terminals.lock().unwrap().push(terminal_id);
        Ok(())
    }
    fn reserve_terminal_id(&self) -> std::result::Result<TerminalId, anyhow::Error> {
        let mut allowed = self.reservations_to_allow.lock().unwrap();
        if *self.fail_reservations.lock().unwrap() {
            if *allowed == 0 {
                return Err(anyhow!("injected reservation failure"));
            }
            *allowed -= 1;
        }
        Ok(crate::TerminalId::new(
            self.next_terminal_id.fetch_add(1, Ordering::SeqCst),
        ))
    }
    fn rerun_resolved(
        &self,
        resolved: crate::os_input_output::ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> anyhow::Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        if !resolved.command.defers_spawn() {
            return self.re_run_command_in_terminal(
                resolved.terminal_id,
                resolved.command,
                quit_cb,
            );
        }
        self.initial_sizes.lock().unwrap().push(
            resolved
                .initial_size
                .expect("launch must have a placed size"),
        );
        self.transport_started.wait();
        self.transport_release.wait();
        self.resolved_spawns
            .lock()
            .unwrap()
            .push(resolved.terminal_id);
        Ok((Box::new(crate::os_input_output::NullAsyncReader), None))
    }
    fn kill(&self, pid: ProcessId) -> anyhow::Result<()> {
        self.local_signals.lock().unwrap().push((pid, "SIGHUP"));
        Ok(())
    }
    fn force_kill(&self, pid: ProcessId) -> anyhow::Result<()> {
        self.local_signals.lock().unwrap().push((pid, "SIGKILL"));
        Ok(())
    }
    fn send_sigint(&self, pid: ProcessId) -> anyhow::Result<()> {
        self.local_signals.lock().unwrap().push((pid, "SIGINT"));
        Ok(())
    }
    fn send_sigcont(&self, pid: ProcessId) -> anyhow::Result<()> {
        self.local_signals.lock().unwrap().push((pid, "SIGCONT"));
        Ok(())
    }
    fn re_run_command_in_terminal(
        &self,
        terminal_id: TerminalId,
        run_command: RunCommand,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> anyhow::Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        let next_host = run_command.target.display();
        self.rerun_commands.lock().unwrap().push(run_command);
        if self.rerun_failures.lock().unwrap().contains(&terminal_id) {
            self.remote_panes.lock().unwrap().remove(&terminal_id);
            self.remote_hosts.lock().unwrap().remove(&terminal_id);
            return Err(anyhow::anyhow!("replacement failed"));
        }
        match next_host {
            Some(host) => {
                self.remote_panes.lock().unwrap().insert(terminal_id);
                self.remote_hosts.lock().unwrap().insert(terminal_id, host);
            },
            None => {
                self.remote_panes.lock().unwrap().remove(&terminal_id);
                self.remote_hosts.lock().unwrap().remove(&terminal_id);
            },
        }
        Ok((Box::new(crate::os_input_output::NullAsyncReader), None))
    }
    fn clear_terminal_id_confirmed(
        &self,
        terminal_id: TerminalId,
        _child: Option<ProcessId>,
    ) -> anyhow::Result<bool> {
        self.clear_terminal_id(terminal_id).map(|()| true)
    }
    fn clear_terminal_id(&self, terminal_id: TerminalId) -> anyhow::Result<()> {
        self.cleared_terminal_ids.lock().unwrap().push(terminal_id);
        (!self.clear_failures.lock().unwrap().contains(&terminal_id))
            .then_some(())
            .context("injected clear failure")
    }
}

impl TerminalSupervision for MockOsApi {
    fn terminal_source_ref(&self, terminal_id: TerminalId) -> Option<TerminalSourceRef> {
        self.terminal_source_refs
            .lock()
            .unwrap()
            .get(&terminal_id)
            .cloned()
    }

    fn owns_terminal_for_migration(&self, terminal_id: TerminalId) -> Result<bool> {
        Ok(self.migration_owned.lock().unwrap().contains(&terminal_id))
    }
    fn reserve_terminal_id_for_migration(&self, terminal_id: TerminalId) -> Result<()> {
        self.migration_reservations
            .lock()
            .unwrap()
            .push(terminal_id);
        Ok(())
    }
    fn adopt_terminal(
        &self,
        _: &std::path::Path,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<crate::os_input_output::AdoptedTerminal> {
        Ok(crate::os_input_output::AdoptedTerminal {
            terminal_id: TerminalId::new(7),
            reader: Box::new(crate::os_input_output::NullAsyncReader),
            child_pid: Some(ProcessId::new(4242)),
            cmd: self.adopted_command.lock().unwrap().take().unwrap(),
            buffered: std::mem::take(&mut *self.adopted_buffered.lock().unwrap()),
            child_exit_status: None,
        })
    }
    fn terminal_migration_address(&self, terminal_id: TerminalId) -> anyhow::Result<ReleasedPane> {
        self.check_terminal_can_be_warped(terminal_id)?;
        let supervisors = self.migration_supervisors.lock().unwrap();
        let host_pid = supervisors
            .get(&terminal_id)
            .context("this backend gives no addresses")?;
        Ok(ReleasedPane::Local(
            crate::os_input_output::ReleasedPtyHost {
                host_id: SupervisorId::new(format!("host-{terminal_id}")),
                host_pid: *host_pid,
                control_socket: Some(PathBuf::from("/tmp/migration-test.sock")),
            },
        ))
    }
    fn released_supervisor_exited(&self, host_pid: ProcessId) -> Result<bool> {
        self.supervisor_exits
            .lock()
            .unwrap()
            .get(&host_pid)
            .copied()
            .context("this supervisor cannot be inspected")
    }
    fn adopt_terminal_for_migration(
        &self,
        terminal_id: TerminalId,
        _: &std::path::Path,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<crate::os_input_output::AdoptedTerminal> {
        anyhow::ensure!(
            self.migration_reachable
                .lock()
                .unwrap()
                .contains(&terminal_id),
            "the supervisor cannot be reached"
        );
        self.migration_owned.lock().unwrap().insert(terminal_id);
        Ok(crate::os_input_output::AdoptedTerminal {
            terminal_id,
            reader: Box::new(crate::os_input_output::NullAsyncReader),
            child_pid: None,
            cmd: RunCommand::default(),
            buffered: vec![],
            child_exit_status: None,
        })
    }
    fn check_terminal_can_be_warped(&self, terminal_id: TerminalId) -> anyhow::Result<()> {
        self.warp_checks.lock().unwrap().push(terminal_id);
        match self.warp_refusals.lock().unwrap().get(&terminal_id) {
            Some(why) => Err(anyhow::anyhow!("{why}")),
            None => Ok(()),
        }
    }
    fn release_terminal_for_warp(
        &self,
        terminal_id: TerminalId,
        budget: std::time::Duration,
    ) -> anyhow::Result<ReleasedPane> {
        self.release_attempts.lock().push(terminal_id);
        self.release_budgets.lock().unwrap().push(budget);
        if self.release_group_size > 1 {
            self.release_attempts.wait_until(
                "all panes in the tab to request release before any broker replies",
                yinz_test_support::default_timeout(),
                |attempts| (attempts.len() >= self.release_group_size).then_some(()),
            );
        }
        if self.unreleasable.lock().unwrap().contains(&terminal_id) {
            return Err(anyhow::anyhow!(
                "the supervisor did not confirm the handoff"
            ));
        }
        self.migration_owned.lock().unwrap().remove(&terminal_id);
        if let Some(bytes) = self.discarded_input.lock().unwrap().get(&terminal_id) {
            return Ok(ReleasedPane::Remote(
                crate::os_input_output::ReleasedRemotePane {
                    host: "build-box".to_owned(),
                    pane_token: "token".to_owned(),
                    received: 0,
                    discarded_input: *bytes,
                    cmd: RunCommand::new(PathBuf::from("vim")),
                },
            ));
        }
        Ok(ReleasedPane::Local(
            crate::os_input_output::ReleasedPtyHost {
                host_id: SupervisorId::new(format!("host-{terminal_id}")),
                host_pid: ProcessId::new(1),
                control_socket: Some(PathBuf::from("/tmp/warp-test.sock")),
            },
        ))
    }
}

impl RemotePanes for MockOsApi {
    fn is_remote_pane(&self, terminal_id: TerminalId) -> bool {
        self.remote_panes.lock().unwrap().contains(&terminal_id)
    }
    fn signal_remote_child(
        &self,
        terminal_id: TerminalId,
        signal: ChildSignal,
    ) -> anyhow::Result<()> {
        self.remote_signals
            .lock()
            .unwrap()
            .push((terminal_id, signal));
        Ok(())
    }
    fn remote_pane_ids(&self) -> Vec<TerminalId> {
        self.remote_panes.lock().unwrap().iter().copied().collect()
    }
    fn remote_pane_status(&self, terminal_id: TerminalId) -> Option<RemoteStatus> {
        self.remote_status
            .lock()
            .unwrap()
            .get(&terminal_id)
            .cloned()
    }
    fn remote_pane_host(&self, terminal_id: TerminalId) -> Option<String> {
        self.remote_hosts.lock().unwrap().get(&terminal_id).cloned()
    }
    fn remote_pane_git_probe(
        &self,
        terminal_id: TerminalId,
        cwd: &str,
        _refresh_token: Option<&str>,
    ) -> Result<Option<RemoteGitProbe>, String> {
        self.remote_git_probes
            .lock()
            .unwrap()
            .get(&terminal_id)
            .cloned()
            .map(|probe| Some(probe).filter(|probe| probe.cwd == cwd))
            .ok_or_else(|| "pane is not remote".into())
    }
}

impl ClientTransport for MockOsApi {
    fn send_to_client(&self, _: ClientId, _: ServerToClientMsg) -> anyhow::Result<()> {
        Ok(())
    }
    fn new_client(
        &mut self,
        _: ClientId,
        _: LocalSocketStream,
    ) -> anyhow::Result<IpcReceiverWithContext<ClientToServerMsg>> {
        panic!("unexpected call to new_client in test")
    }
    fn remove_client(&mut self, _: ClientId) -> anyhow::Result<()> {
        Ok(())
    }
}

impl ServerEnvironment for MockOsApi {
    fn load_palette(&self) -> Palette {
        Palette::default()
    }
    fn get_cwd(&self, pid: ProcessId) -> Option<PathBuf> {
        self.cwds.lock().unwrap().get(&pid).cloned()
    }
    fn get_cwds(
        &self,
        pids: Vec<ProcessId>,
    ) -> (HashMap<ProcessId, PathBuf>, HashMap<ProcessId, Vec<String>>) {
        let cwds_lock = self.cwds.lock().unwrap();
        let cmds_lock = self.cmds.lock().unwrap();
        let cwds = pids
            .iter()
            .filter_map(|pid| cwds_lock.get(pid).map(|cwd| (*pid, cwd.clone())))
            .collect();
        let cmds = pids
            .iter()
            .filter_map(|pid| cmds_lock.get(pid).map(|cmd| (*pid, cmd.clone())))
            .collect();
        (cwds, cmds)
    }
    fn get_all_cmds_by_ppid(&self, _: &Option<String>) -> HashMap<String, Vec<String>> {
        self.cmds_by_ppid.lock().unwrap().clone()
    }
    fn get_foreground_cmds(
        &self,
        panes: &[(TerminalId, ProcessId)],
    ) -> HashMap<TerminalId, Vec<String>> {
        let cmds_by_ppid = self.cmds_by_ppid.lock().unwrap();
        panes
            .iter()
            .filter_map(|(terminal_id, shell_pid)| {
                cmds_by_ppid
                    .get(&shell_pid.to_string())
                    .map(|cmd| (*terminal_id, cmd.clone()))
            })
            .collect()
    }
    fn filter_saved_commands(
        &self,
        commands: HashMap<TerminalId, Vec<String>>,
        hook: &str,
        _: Instant,
    ) -> HashMap<TerminalId, Vec<String>> {
        self.saved_command_hooks.lock().unwrap().push(hook.into());
        if let Some(gate) = &*self.saved_command_gate.lock().unwrap() {
            gate.entered.send(()).unwrap();
            gate.release
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
        }
        commands
            .into_keys()
            .map(|id| (id, vec!["filtered".into(), hook.into()]))
            .collect()
    }
    fn write_to_file(&mut self, _: String, _: Option<String>) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The process's own paths, which the tests' scrollback dumps are created under, and a fixed
/// host id.
fn test_context() -> std::sync::Arc<yinz_runtime::RuntimeContext> {
    std::sync::Arc::new(yinz_runtime::RuntimeContext::new(
        std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap()),
        yinz_types::internal_ids::HostId::new("test-host"),
    ))
}

fn make_pty_with_plugin_receiver(mock: MockOsApi) -> (Pty, PluginReceiver) {
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let plugin_sender = SenderWithContext::new(plugin_tx);
    let mut bus: Bus<PtyInstruction> = Bus::empty();
    bus.senders.context = Some(test_context());
    bus.os_input = Some(Box::new(mock));
    bus.senders.to_plugin = Some(plugin_sender);
    let pty = Pty::new(bus, false, None, None, |states| {
        yinz_terminal::panes::grid::Grid::validate_terminal_states(states.iter().copied())
    });
    (pty, plugin_rx)
}

fn make_pty_with_screen_receiver(mock: MockOsApi) -> (Pty, PluginReceiver, ScreenReceiver) {
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let (screen_tx, screen_rx) = channels::unbounded();
    let mut bus: Bus<PtyInstruction> = Bus::empty();
    bus.senders.context = Some(test_context());
    bus.os_input = Some(Box::new(mock));
    bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
    bus.senders.to_screen = Some(SenderWithContext::new(screen_tx));
    let pty = Pty::new(bus, false, None, None, |states| {
        yinz_terminal::panes::grid::Grid::validate_terminal_states(states.iter().copied())
    });
    (pty, plugin_rx, screen_rx)
}

fn collect_pane_host_instructions(rx: &ScreenReceiver) -> Vec<(TerminalId, Option<String>)> {
    let mut updates = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let ScreenInstruction::UpdatePaneHost(terminal_id, host)
        | ScreenInstruction::PaneReplaced(terminal_id, host, _) = instruction
        {
            updates.push((terminal_id, host));
        }
    }
    updates
}

fn collect_pane_cwd_instructions(rx: &ScreenReceiver) -> Vec<(TerminalId, Option<PathBuf>)> {
    let mut updates = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let ScreenInstruction::UpdatePaneCwd(terminal_id, cwd) = instruction {
            updates.push((terminal_id, cwd));
        }
    }
    updates
}

fn set_active_terminal(pty: &mut Pty, terminal_id: TerminalId, child_pid: ProcessId) {
    let flag = Arc::new(AtomicBool::new(true));
    pty.id_to_child_pid.insert(terminal_id, child_pid);
    pty.pane_activity_flags.insert(terminal_id, flag);
}

fn collect_cwd_changed_events(rx: &PluginReceiver) -> Vec<(PaneId, PathBuf)> {
    let mut events = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let PluginInstruction::Update(updates) = instruction {
            for (_, _, event) in updates {
                if let Event::CwdChanged(pane_id, cwd, _) = event {
                    events.push((pane_id, cwd));
                }
            }
        }
    }
    events
}

fn collect_command_changed_events(rx: &PluginReceiver) -> Vec<(PaneId, Vec<String>, bool)> {
    let mut events = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let PluginInstruction::Update(updates) = instruction {
            for (_, _, event) in updates {
                if let Event::CommandChanged(pane_id, cmd, is_foreground, _) = event {
                    events.push((pane_id, cmd, is_foreground));
                }
            }
        }
    }
    events
}

#[test]
fn closing_plugin_panes_sends_one_unload_per_instance() {
    let (mut pty, plugins) = make_pty_with_plugin_receiver(MockOsApi::new());
    let panes = [PluginId::new(3), PluginId::new(5), PluginId::new(8)];
    pty.close_pane(PaneId::Plugin(panes[0])).unwrap();
    pty.close_tab(panes[1..].iter().copied().map(PaneId::Plugin).collect())
        .unwrap();
    let unloaded: Vec<_> = plugins
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Unload(id) => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(unloaded, panes);
}

#[test]
fn screen_gets_effective_program_changes_even_without_foreground_argv() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    let terminal_id = TerminalId::new(1);
    let (mut pty, plugins, screen) = make_pty_with_screen_receiver(mock.clone());
    for (shell, foreground, expected) in [
        (vec![], vec![], None),
        (vec!["/bin/zsh"], vec![], Some("/bin/zsh")),
        (vec!["-bash"], vec![], Some("-bash")),
        (
            vec!["-bash"],
            vec!["/usr/bin/vim", "main.rs"],
            Some("/usr/bin/vim"),
        ),
        (vec!["-bash"], vec![], Some("-bash")),
    ] {
        mock.set_cmd(child_pid, shell.into_iter().map(str::to_owned).collect());
        let foreground: Vec<String> = foreground.into_iter().map(str::to_owned).collect();
        mock.set_foreground_cmd(child_pid, foreground.clone());
        set_active_terminal(&mut pty, terminal_id, child_pid);
        pty.update_and_report_cwds();
        let updates: Vec<_> = screen
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::UpdatePaneForegroundCommand(id, argv, program) => {
                    Some((id, argv, program))
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            updates,
            vec![(terminal_id, foreground, expected.map(str::to_owned))]
        );
        assert_eq!(collect_command_changed_events(&plugins).len(), 1);
    }
    pty.forget_terminal_foreground(terminal_id);
    assert!(matches!(screen.recv().unwrap().0,
        ScreenInstruction::UpdatePaneForegroundCommand(_, argv, None) if argv.is_empty()));
}

#[test]
fn foreground_command_emitted_with_is_foreground_true() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_foreground_cmd(child_pid, vec!["vim".into(), "file.rs".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();

    let events = collect_command_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, vec!["vim", "file.rs"]);
    assert!(events[0].2, "expected is_foreground=true");
}

#[test]
fn empty_foreground_falls_back_to_shell_command() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cmd(child_pid, vec!["/bin/bash".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();

    let events = collect_command_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, vec!["/bin/bash"]);
    assert!(!events[0].2, "expected is_foreground=false");
}

#[test]
fn saved_panes_prefer_the_foreground_command_and_keep_the_child_directory() {
    use yinz_bus::session_layout_metadata::{PaneLayoutMetadata, SessionLayoutMetadata};
    use yinz_types::input::layout::Run;
    use yinz_types::session_manifest::GlobalLayoutManifest;

    let mock = MockOsApi::new();
    let pid = ProcessId::new(100);
    let id = TerminalId::new(1);
    mock.set_cwd(pid, "/project/source".into());
    mock.set_cmd(pid, vec!["launcher".into()]);
    mock.set_foreground_cmd(pid, vec!["build".into(), "--fast".into()]);
    let (mut pty, _rx) = make_pty_with_plugin_receiver(mock.clone());
    set_active_terminal(&mut pty, id, pid);
    pty.default_editor = Some("/bin/editor".into());
    for (program, args) in [("build", vec!["--fast"]), ("launcher", vec![])] {
        let mut session = SessionLayoutMetadata::default();
        let pane = PaneLayoutMetadata::new(
            PaneId::Terminal(id),
            Default::default(),
            false,
            None,
            None,
            false,
            None,
            vec![],
            None,
            None,
        );
        session.add_tab("work".into(), true, false, false, vec![pane], vec![]);
        pty.populate_session_layout_metadata(&mut session);
        let manifest = GlobalLayoutManifest::from(session);
        let pane = &manifest.tabs[0].1.tiled_panes[0];
        let Some(Run::Command(command)) = &pane.run else {
            panic!("{pane:?}")
        };
        assert_eq!(command.command, std::path::Path::new(program));
        assert_eq!(command.args, args);
        let cwd = manifest
            .global_cwd
            .unwrap_or_default()
            .join(pane.cwd.as_deref().unwrap());
        assert_eq!(cwd, std::path::Path::new("/project/source"));
        mock.clear_foreground_cmd(pid);
    }
}

/// A pty thread with one pane, which runs `cargo build` in the foreground of a shell, and the far
/// ends of its bus.
struct LayoutSession {
    mock: MockOsApi,
    to_pty: SenderWithContext<PtyInstruction>,
    thread: std::thread::JoinHandle<()>,
    server: channels::Receiver<(ServerInstruction, ErrorContext)>,
    plugins: PluginReceiver,
    background: channels::Receiver<(BackgroundJob, ErrorContext)>,
    cache: tempfile::TempDir,
}

impl LayoutSession {
    const PANE: TerminalId = TerminalId::new(1);

    fn start(hook: &str) -> Self {
        let mock = MockOsApi::new();
        let pid = ProcessId::new(100);
        mock.set_cmd(pid, vec!["/bin/zsh".into()]);
        mock.set_cwd(pid, "/project".into());
        mock.set_foreground_cmd(pid, vec!["cargo".into(), "build".into()]);
        let cache = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let (mut pty, plugins) = make_pty_with_plugin_receiver(mock.clone());
        set_active_terminal(&mut pty, Self::PANE, pid);
        pty.reconfigure(None, Some(hook.into()));
        let (to_pty, pty_rx) = channels::unbounded();
        let (to_server, server) = channels::unbounded();
        let (to_background, background) = channels::unbounded();
        let os_input = pty.bus.os_input.take();
        let mut bus = Bus::new(vec![pty_rx], None, None, None, None, None, None, os_input);
        bus.senders = pty.bus.senders.clone();
        bus.senders.to_server = Some(SenderWithContext::new(to_server));
        bus.senders.to_background_jobs = Some(SenderWithContext::new(to_background));
        bus.senders.session_checkpoint = Arc::new(
            yinz_bus::background_jobs::SessionCheckpointWriter::new(cache.path().into()),
        );
        pty.bus = bus;
        Self {
            mock,
            to_pty: SenderWithContext::new(to_pty),
            thread: std::thread::spawn(move || pty_thread_main(pty, Box::default()).unwrap()),
            server,
            plugins,
            background,
            cache,
        }
    }

    /// Hold up every run of the hook. Returns what announces a run and what ends one.
    fn gate_the_hook(&self) -> (channels::Receiver<()>, channels::Sender<()>) {
        let (entered, started) = channels::unbounded();
        let (finish, release) = channels::unbounded();
        *self.mock.saved_command_gate.lock().unwrap() = Some(HookGate { entered, release });
        (started, finish)
    }

    fn layout(client: Option<ClientId>) -> SessionLayoutMetadata {
        let pane = yinz_bus::session_layout_metadata::PaneLayoutMetadata::new(
            PaneId::Terminal(Self::PANE),
            Default::default(),
            false,
            None,
            None,
            true,
            None,
            client.into_iter().collect(),
            None,
            None,
        );
        let mut layout = SessionLayoutMetadata::default();
        layout.add_tab("work".into(), true, true, false, vec![pane], vec![]);
        layout
    }

    fn send(&self, instruction: PtyInstruction) {
        self.to_pty.send(instruction).unwrap();
    }

    fn save(&self, ending: bool) {
        self.send(PtyInstruction::SaveSessionToDisk {
            session_name: SessionName::new("saved"),
            session_info: Default::default(),
            session_layout_metadata: Self::layout(None),
            ending,
            completion_tx: None,
        });
    }

    fn use_hook(&self, hook: &str) {
        self.send(PtyInstruction::Reconfigure {
            client_id: CLIENT_1,
            default_editor: None,
            post_command_discovery_hook: Some(hook.into()),
        });
    }

    fn logged(&self) -> String {
        match receive(&self.server) {
            ServerInstruction::Log(lines, ..) => lines.join("\n"),
            _ => panic!("expected a log"),
        }
    }

    fn reported_layout(&self) -> String {
        layout_of(
            self.background
                .recv_timeout(yinz_test_support::default_timeout())
                .expect("the layout is reported"),
        )
    }
}

fn layout_of((job, _): (BackgroundJob, ErrorContext)) -> String {
    match job {
        BackgroundJob::ReportLayoutInfo((layout, _)) => layout,
        job => panic!("expected a layout, got {job:?}"),
    }
}

fn receive<T>(receiver: &channels::Receiver<(T, ErrorContext)>) -> T {
    let received = receiver.recv_timeout(yinz_test_support::default_timeout());
    received.expect("the pty thread delivers it").0
}

/// What the hook prints is the command to save, not the one that is running.
#[test]
fn only_layout_dumps_and_saves_run_the_saved_command_hook() {
    let session = LayoutSession::start("hook");
    let pane = PaneId::Terminal(LayoutSession::PANE);
    let hooks_run = || std::mem::take(&mut *session.mock.saved_command_hooks.lock().unwrap());

    session.send(PtyInstruction::UpdateAndReportCwds);
    let (response_channel, running) = channels::bounded(1);
    session.send(PtyInstruction::GetPaneRunningCommand {
        pane_id: pane,
        response_channel,
    });
    running
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    session.send(PtyInstruction::ListClientsMetadata(
        LayoutSession::layout(Some(CLIENT_1)),
        CLIENT_1,
        None,
    ));
    let clients = session.logged();
    assert!(clients.contains("cargo build"), "{clients}");
    session.send(PtyInstruction::ListClientsToPlugin(
        LayoutSession::layout(Some(CLIENT_1)),
        PluginId::new(1),
        CLIENT_1,
        None,
    ));
    loop {
        if let PluginInstruction::ListClientsToPlugin(layout, ..) = receive(&session.plugins) {
            let clients = layout.list_clients_metadata();
            assert!(clients.contains("cargo build"), "{clients}");
            break;
        }
    }
    assert_eq!(hooks_run(), [""; 0], "what is running now");

    session.send(PtyInstruction::DumpLayout(
        LayoutSession::layout(None),
        CLIENT_1,
        None,
    ));
    let dumped = session.logged();
    assert!(dumped.contains("filtered"), "{dumped}");
    let (response_channel, _response) = channels::bounded(1);
    session.send(PtyInstruction::DumpLayoutToPlugin {
        session_layout_metadata: LayoutSession::layout(Some(CLIENT_1)),
        plugin_id: PluginId::new(1),
        response_channel,
        trace: Default::default(),
    });
    loop {
        if let PluginInstruction::DumpLayoutToPlugin {
            session_layout_metadata,
            ..
        } = receive(&session.plugins)
        {
            let dumped = session_layout_metadata.list_clients_metadata();
            assert!(dumped.contains("filtered"), "{dumped}");
            break;
        }
    }
    session.send(PtyInstruction::LogLayoutToHd(LayoutSession::layout(None)));
    assert!(session.reported_layout().contains("filtered"));
    session.save(false);
    assert!(session.reported_layout().contains("filtered"));
    assert_eq!(hooks_run(), ["hook"; 4], "each dump and save");
    session.send(PtyInstruction::Exit);
    session.thread.join().unwrap();
}

/// A slow hook holds up the saves behind it and nothing else. They keep their order, and the one
/// a session ends with is on disk before the pty thread is gone.
#[test]
fn a_slow_saved_command_hook_leaves_the_pty_thread_free_and_keeps_the_order_of_saves() {
    let session = LayoutSession::start("first");
    let (hook_started, finish_hook) = session.gate_the_hook();
    let wait_for_hook = || {
        hook_started
            .recv_timeout(yinz_test_support::default_timeout())
            .expect("the hook runs")
    };

    session.send(PtyInstruction::LogLayoutToHd(LayoutSession::layout(None)));
    wait_for_hook();
    let (response_channel, cwd) = channels::bounded(1);
    session.send(PtyInstruction::GetPaneCwd {
        pane_id: PaneId::Terminal(LayoutSession::PANE),
        response_channel,
    });
    let cwd = cwd
        .recv_timeout(yinz_test_support::default_timeout())
        .expect("the pty thread answers while the hook runs");
    assert!(matches!(cwd, GetPaneCwdResponse::Ok(cwd) if cwd == Path::new("/project")));

    session.use_hook("second");
    session.save(false);
    session.use_hook("last");
    session.save(true);
    session.send(PtyInstruction::Exit);
    assert!(session.background.try_recv().is_err());
    for _ in 0..3 {
        finish_hook.send(()).unwrap();
    }
    session.thread.join().unwrap();
    let reported: Vec<_> = session.background.try_iter().map(layout_of).collect();
    assert_eq!(reported.len(), 3);
    for (hook, layout) in ["first", "second", "last"].iter().zip(&reported) {
        assert!(layout.contains(hook), "{hook}: {layout}");
    }
    let saved = session.cache.path().join("saved");
    let saved = yinz_runtime::session_checkpoint::SessionCheckpoint::read(&saved).unwrap();
    let saved = std::fs::read_to_string(saved.layout_path()).unwrap();
    assert_eq!(saved, reported[2]);
}

#[test]
fn foreground_clearing_emits_shell_fallback() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cmd(child_pid, vec!["/bin/zsh".into()]);
    mock.set_foreground_cmd(child_pid, vec!["cargo".into(), "build".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock.clone());
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(events[0].2, "first event should be foreground");
    assert_eq!(events[0].1, vec!["cargo", "build"]);

    mock.clear_foreground_cmd(child_pid);
    pty.pane_activity_flags
        .get(&TerminalId::new(1))
        .unwrap()
        .store(true, Ordering::Relaxed);

    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1, vec!["/bin/zsh"]);
    assert!(
        !events[0].2,
        "after clearing foreground, should fall back to shell"
    );
}

#[test]
fn no_event_when_foreground_unchanged() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_foreground_cmd(child_pid, vec!["htop".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();
    let _ = collect_command_changed_events(&rx);

    pty.pane_activity_flags
        .get(&TerminalId::new(1))
        .unwrap()
        .store(true, Ordering::Relaxed);
    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert!(
        events.is_empty(),
        "no event expected when command unchanged"
    );
}

#[test]
fn no_event_for_inactive_terminal() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_foreground_cmd(child_pid, vec!["vim".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);
    pty.pane_activity_flags
        .get(&TerminalId::new(1))
        .unwrap()
        .store(false, Ordering::Relaxed);

    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert!(
        events.is_empty(),
        "inactive terminal should produce no events"
    );
}

#[test]
fn foreground_change_between_two_commands() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_foreground_cmd(child_pid, vec!["vim".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock.clone());
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert_eq!(events[0].1, vec!["vim"]);
    assert!(events[0].2);

    mock.set_foreground_cmd(child_pid, vec!["cargo".into(), "test".into()]);
    pty.pane_activity_flags
        .get(&TerminalId::new(1))
        .unwrap()
        .store(true, Ordering::Relaxed);

    pty.update_and_report_cwds();
    let events = collect_command_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1, vec!["cargo", "test"]);
    assert!(events[0].2);
}

// --- Activity flag gating ---

#[test]
fn activity_flag_reset_after_poll() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    let (mut pty, _rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);
    assert!(pty
        .pane_activity_flags
        .get(&TerminalId::new(1))
        .unwrap()
        .load(Ordering::Relaxed));

    pty.update_and_report_cwds();

    assert!(
        !pty.pane_activity_flags
            .get(&TerminalId::new(1))
            .unwrap()
            .load(Ordering::Relaxed),
        "activity flag should be reset to false after poll"
    );
}

#[test]
fn multiple_terminals_only_active_ones_polled() {
    let mock = MockOsApi::new();
    let pid_active = ProcessId::new(100);
    let pid_inactive = ProcessId::new(200);
    mock.set_cwd(pid_active, PathBuf::from("/active"));
    mock.set_cwd(pid_inactive, PathBuf::from("/inactive"));
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), pid_active);
    set_active_terminal(&mut pty, crate::TerminalId::new(2), pid_inactive);
    pty.pane_activity_flags
        .get(&TerminalId::new(2))
        .unwrap()
        .store(false, Ordering::Relaxed);

    pty.update_and_report_cwds();

    let events = collect_cwd_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, PathBuf::from("/active"));
}

// --- CWD change events ---

#[test]
fn cwd_changed_event_emitted_on_change() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/home/user"));
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.update_and_report_cwds();

    let events = collect_cwd_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, PathBuf::from("/home/user"));
}

#[test]
fn no_cwd_event_when_unchanged() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/home/user"));
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);
    pty.terminal_cwds
        .insert(crate::TerminalId::new(1), PathBuf::from("/home/user"));

    pty.update_and_report_cwds();

    let events = collect_cwd_changed_events(&rx);
    assert!(events.is_empty(), "no event expected when cwd unchanged");
}

// --- initial CWD capture ---

/// The regression. The initial folder used to be recorded silently, and the
/// ticker above only reports a folder that *differs* from the recorded one — so
/// a pane whose process never left the folder it started in told nobody where it
/// was, ever.
#[test]
fn a_pane_that_never_leaves_its_launch_folder_still_reports_it() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/work/agent"));
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);

    pty.capture_initial_cwd(crate::TerminalId::new(1), child_pid, None);

    let events = collect_cwd_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, PathBuf::from("/work/agent"));
}

/// Why it was a race rather than a certainty: with the child not yet forked far
/// enough to be asked, nothing was recorded and the ticker reported it after
/// all. The caller has already resolved the folder it asked for, so use it.
#[test]
fn an_initial_cwd_the_os_cannot_answer_falls_back_to_the_requested_one() {
    let (mut pty, rx) = make_pty_with_plugin_receiver(MockOsApi::new());

    pty.capture_initial_cwd(
        crate::TerminalId::new(1),
        ProcessId::new(100),
        Some(PathBuf::from("/work/agent")),
    );

    let events = collect_cwd_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1, PathBuf::from("/work/agent"));
    assert_eq!(
        pty.terminal_cwds.get(&TerminalId::new(1)),
        Some(&PathBuf::from("/work/agent"))
    );
}

#[test]
fn an_initial_cwd_with_nothing_to_go_on_reports_nothing() {
    let (mut pty, rx) = make_pty_with_plugin_receiver(MockOsApi::new());

    pty.capture_initial_cwd(crate::TerminalId::new(1), ProcessId::new(100), None);

    assert!(collect_cwd_changed_events(&rx).is_empty());
    assert!(pty.terminal_cwds.is_empty());
}

/// Both writers go through one place, so the ticker must not say again what the
/// capture already said.
#[test]
fn an_initial_cwd_reports_once_and_the_ticker_stays_quiet() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/work/agent"));
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.capture_initial_cwd(crate::TerminalId::new(1), child_pid, None);
    pty.update_and_report_cwds();

    assert_eq!(collect_cwd_changed_events(&rx).len(), 1);
}

/// Screen holds the folder too, so that every pane manifest can carry it and a
/// plugin that missed the event above is put right by the next update.
#[test]
fn an_initial_cwd_reaches_screen() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/work/agent"));
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    pty.capture_initial_cwd(crate::TerminalId::new(1), child_pid, None);

    assert_eq!(
        collect_pane_cwd_instructions(&screen_rx),
        vec![(TerminalId::new(1), Some(PathBuf::from("/work/agent")))]
    );
}

/// A terminal id is handed out again after its pane closes, so a folder left
/// behind on screen is the wrong answer for whichever pane inherits the id.
#[test]
fn a_closed_pane_takes_its_folder_with_it() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/work/agent"));
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);
    pty.capture_initial_cwd(crate::TerminalId::new(1), child_pid, None);
    let _ = collect_pane_cwd_instructions(&screen_rx);

    pty.forget_terminal_cwd(crate::TerminalId::new(1));

    assert_eq!(
        collect_pane_cwd_instructions(&screen_rx),
        vec![(TerminalId::new(1), None)]
    );
    assert!(pty.terminal_cwds.is_empty());
}

// --- OSC7 CWD notification ---

#[test]
fn osc7_emits_cwd_changed() {
    let mock = MockOsApi::new();
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    pty.id_to_child_pid
        .insert(crate::TerminalId::new(1), ProcessId::new(100));

    pty.notify_cwd_from_osc7(crate::TerminalId::new(1), PathBuf::from("/tmp/new"));

    let events = collect_cwd_changed_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(1)));
    assert_eq!(events[0].1, PathBuf::from("/tmp/new"));
    assert_eq!(
        pty.terminal_cwds.get(&TerminalId::new(1)),
        Some(&PathBuf::from("/tmp/new")),
        "cache should be updated"
    );
}

#[test]
fn osc7_no_event_when_unchanged() {
    let mock = MockOsApi::new();
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    pty.id_to_child_pid
        .insert(crate::TerminalId::new(1), ProcessId::new(100));
    pty.terminal_cwds
        .insert(crate::TerminalId::new(1), PathBuf::from("/same"));

    pty.notify_cwd_from_osc7(crate::TerminalId::new(1), PathBuf::from("/same"));

    let events = collect_cwd_changed_events(&rx);
    assert!(events.is_empty(), "no event when osc7 path matches cache");
}

#[test]
fn osc7_clears_activity_flag() {
    let mock = MockOsApi::new();
    let (mut pty, _rx) = make_pty_with_plugin_receiver(mock);
    let flag = Arc::new(AtomicBool::new(true));
    pty.id_to_child_pid
        .insert(crate::TerminalId::new(1), ProcessId::new(100));
    pty.pane_activity_flags
        .insert(crate::TerminalId::new(1), flag.clone());

    pty.notify_cwd_from_osc7(crate::TerminalId::new(1), PathBuf::from("/new"));

    assert!(
        !flag.load(Ordering::Relaxed),
        "osc7 should clear the activity flag"
    );
}

#[test]
fn osc7_then_poll_skips_terminal() {
    let mock = MockOsApi::new();
    let child_pid = ProcessId::new(100);
    mock.set_cwd(child_pid, PathBuf::from("/from-proc"));
    mock.set_foreground_cmd(child_pid, vec!["vim".into()]);
    let (mut pty, rx) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, crate::TerminalId::new(1), child_pid);

    pty.notify_cwd_from_osc7(crate::TerminalId::new(1), PathBuf::from("/from-osc7"));
    let osc7_events = collect_cwd_changed_events(&rx);
    assert_eq!(osc7_events.len(), 1);

    pty.update_and_report_cwds();
    let cwd_events = collect_cwd_changed_events(&rx);
    let cmd_events = collect_command_changed_events(&rx);
    assert!(
        cwd_events.is_empty() && cmd_events.is_empty(),
        "poll after osc7 should skip terminal since flag was cleared"
    );
}

// ---- remote panes must never signal a local process ----
//
// pid spaces are per-machine. A remote pane's child pid, used locally, does not
// fail — it names whatever local process happens to hold that number, so a
// `SIGKILL` aimed at a pane lands on something unrelated. These pin that the
// remote check happens before the pid lookup, at every site that signals.

/// Build a pty holding a pane whose recorded pid is one that must never be
/// signalled, and mark that pane remote.
fn pty_with_remote_pane(terminal_id: TerminalId, bystander_pid: ProcessId) -> (Pty, MockOsApi) {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    // A stale pid in the map is exactly the hazard: something has to be there
    // for the wrong branch to find.
    pty.id_to_child_pid.insert(terminal_id, bystander_pid);
    os_api.mark_remote(terminal_id);
    (pty, os_api)
}

#[test]
fn closing_a_remote_pane_does_not_signal_a_local_process() {
    let (mut pty, os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    let _ = pty.close_pane(PaneId::Terminal(crate::TerminalId::new(7)));

    assert!(
        os_api.local_signals().is_empty(),
        "a remote pane's close signalled local pids {:?}",
        os_api.local_signals()
    );
    assert_eq!(
        os_api.remote_signals(),
        vec![(TerminalId::new(7), ChildSignal::Hup)]
    );
}

#[test]
fn a_failed_remote_termination_does_not_fail_the_close() {
    let (mut pty, os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    os_api.fail_clear_of(crate::TerminalId::new(7));

    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(7)))
        .is_ok());
}

#[test]
fn layout_override_completion_reports_failed_tabs_alongside_successes() {
    for successful_tabs in [0, 1] {
        let os_api = MockOsApi::new();
        *os_api.reservations_to_allow.lock().unwrap() = successful_tabs;
        *os_api.fail_reservations.lock().unwrap() = true;
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api);
        pty.finish_layout_override(PendingLayoutOverride {
            cwd: None,
            default_shell: Some(TerminalAction::RunCommand(RunCommand::default())),
            tab_cleanup: yinz_bus::screen::OverrideTabCleanup {
                surplus: vec![TabId::new(9)],
                reserved: vec![TabId::new(10)],
                ..Default::default()
            },
            tabs: (0..2)
                .map(|id| {
                    (
                        TabId::new(id + 7),
                        TabLayoutInfo {
                            tab_index: TabPosition::new(id),
                            tab_name: None,
                            tiled_layout: TiledPaneLayout::default(),
                            floating_layouts: vec![],
                            swap_tiled_layouts: None,
                            swap_floating_layouts: None,
                        },
                        HashMap::new(),
                    )
                })
                .collect(),
            retain_existing_terminal_panes: false,
            retain_existing_plugin_panes: false,
            client_id: CLIENT_1,
            completion_tx: None,
        })
        .unwrap();
        let (tabs, failed_tabs, tabs_to_close) = screen_rx
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::OverrideLayoutComplete(request)
                    if !request.retain_existing_terminal_panes
                        && !request.retain_existing_plugin_panes
                        && request.client_id == CLIENT_1 =>
                {
                    Some((
                        request.tab_results,
                        request.failed_tabs,
                        request.tab_cleanup,
                    ))
                },
                _ => None,
            })
            .expect("completion is sent even when every tab fails");
        assert_eq!(tabs.len(), successful_tabs);
        assert_eq!(tabs_to_close.surplus, vec![TabId::new(9)]);
        assert_eq!(tabs_to_close.reserved, vec![TabId::new(10)]);
        if successful_tabs == 1 {
            assert_eq!(tabs[0].tab_index, TabId::new(7));
            assert_eq!(tabs[0].new_terminal_pids, vec![(TerminalId::new(0), None)]);
        }
        assert_eq!(
            failed_tabs,
            (successful_tabs..2)
                .map(|id| TabId::new(id + 7))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn remote_loading_details_cannot_write_terminal_control_sequences() {
    let command = RunCommand {
        target: PaneTarget::Ssh {
            host: "host\x1b[2J".to_owned(),
        },
        ..Default::default()
    };
    let screen = String::from_utf8(remote_loading_screen(&command, "connecting\x1b[H")).unwrap();

    assert!(!screen.contains("host\x1b[2J"));
    assert!(screen.contains(r"host\u{1b}[2J"));
    assert!(screen.contains(r"connecting\u{1b}[H"));
}

fn place_launches(pty: &mut Pty) {
    let launches: Vec<_> = pty
        .awaiting_placement
        .iter()
        .filter(|(_, placement)| placement.sender.is_some())
        .map(|(&id, placement)| (id, placement.generation))
        .collect();
    for (id, generation) in launches {
        pty.terminal_placed(
            id,
            generation,
            Some((
                TerminalSize {
                    cols: 80,
                    rows: 24,
                    width_in_pixels: Some(800),
                    height_in_pixels: Some(480),
                },
                TabId::new(7),
            )),
        )
        .unwrap();
    }
}

fn resolved_terminal(
    rx: &channels::Receiver<(PtyInstruction, ErrorContext)>,
) -> (PendingTerminalSpawn, Result<SpawnedTerminal>) {
    let (instruction, _) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let PtyInstruction::SpawnResolved(PendingSpawn::Terminal(pending, spawned)) = instruction
    else {
        panic!("expected a resolved terminal, got {instruction:?}")
    };
    (pending, spawned)
}

/// Take the one `SpawnResolved(Rerun)` a worker sent back.
fn resolved_rerun(
    pty_rx: &channels::Receiver<(PtyInstruction, ErrorContext)>,
) -> (PendingRerun, Result<SpawnedRerun>) {
    let (instruction, _) = pty_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    let PtyInstruction::SpawnResolved(PendingSpawn::Rerun(pending, spawned)) = instruction else {
        panic!("expected a resolved rerun, got {instruction:?}")
    };
    (*pending, spawned)
}

#[test]
fn suspended_bubblewrap_creation_only_reserves_the_pane() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let command = RunCommand {
        command: "claude".into(),
        target: PaneTarget::Bubblewrap {
            root: "/repo".into(),
        },
        hold_on_start: true,
        ..Default::default()
    };
    let mut deferred = vec![];
    let (_, held, _, _) = pty
        .apply_run_instruction(
            Some(Run::Command(command)),
            TerminalAction::RunCommand(RunCommand::default()),
            &mut deferred,
        )
        .unwrap()
        .unwrap();
    assert!(deferred.is_empty());
    assert!(held);
    assert!(os_api.resolved_spawns.lock().unwrap().is_empty());
}

#[test]
fn suspended_sandbox_and_remote_reruns_use_the_worker() {
    for target in [
        PaneTarget::Bubblewrap {
            root: "/repo".into(),
        },
        ssh_command().target,
    ] {
        let mut os_api = MockOsApi::new();
        os_api.spawn_started = Arc::new(Barrier::new(2));
        os_api.spawn_release = Arc::new(Barrier::new(2));
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
        let (pty_tx, pty_rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let command = RunCommand {
            target,
            hold_on_start: true,
            ..ssh_command()
        };
        assert!(
            !command.defers_spawn(),
            "initial suspended creation must not launch"
        );
        pty.request_rerun(PaneId::Terminal(TerminalId::new(41)), command, None)
            .unwrap();
        place_launches(&mut pty);
        os_api.spawn_started.wait();
        assert!(pty.close_pane(PaneId::Terminal(TerminalId::new(7))).is_ok());
        assert!(pty_rx.try_recv().is_err());
        os_api.spawn_release.wait();
        let (pending, spawned) = resolved_rerun(&pty_rx);
        assert!(!pending.run_command.hold_on_start);
        pty.handle_rerun_spawned(pending, spawned).unwrap();
    }
}

/// A process that outlives its run keeps the old pty open, so the old reader never sees EOF.
#[test]
fn a_rerun_stops_the_previous_runs_reader() {
    struct Survivor(tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>);
    #[async_trait::async_trait]
    impl AsyncReader for Survivor {
        async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let bytes = self.0.recv().await.unwrap_or_default();
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }
    type Rerun = fn(&mut Pty) -> Result<()>;
    let reruns: [(&str, Rerun); 2] = [
        ("on the pty thread", |pty| {
            pty.rerun_command_in_pane(PaneId::Terminal(TERMINAL_41), RunCommand::default())
        }),
        ("on a worker", |pty| {
            pty.request_rerun(PaneId::Terminal(TERMINAL_41), RunCommand::default(), None)
        }),
    ];
    for (name, rerun) in reruns {
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
        let (pty_tx, _pty_rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let (output, survivor) = tokio::sync::mpsc::unbounded_channel();
        pty.start_terminal_reader(TERMINAL_41, Box::new(Survivor(survivor)));
        output.send(b"first run".to_vec()).unwrap();
        let (event, _) = screen_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert!(
            matches!(&event, ScreenInstruction::PtyBytes(TERMINAL_41, bytes) if bytes == b"first run"),
            "{event:?}"
        );

        rerun(&mut pty).unwrap();

        async_runtime()
            .block_on(async {
                tokio::time::timeout(yinz_test_support::default_timeout(), output.closed()).await
            })
            .unwrap_or_else(|_| panic!("rerun {name}: the old reader still feeds the pane"));
    }
}

fn request_completion() -> (
    Option<NotificationEnd>,
    tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    (Some(NotificationEnd::new(tx)), rx)
}

fn assert_request_failed(result: yinz_bus::route::ActionCompletionResult, reason: &str) {
    assert_eq!(result.exit_status, Some(1), "{result:?}");
    assert!(
        result
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains(reason)),
        "{result:?}"
    );
}

/// The worker has already registered the remote transport and started the guest command by
/// the time its result is sent back, so a pane closed in the meantime still has to go through
/// `clear_terminal_id` when that message lands — otherwise the guest command and the transport
/// entry outlive the pane. A rerun queued behind it goes with the pane too.
#[test]
fn closing_a_pane_mid_transport_tears_down_the_late_spawn() {
    let mut os_api = MockOsApi::new();
    os_api.transport_started = Arc::new(Barrier::new(2));
    os_api.transport_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));

    let (completion, mut active) = request_completion();
    pty.request_rerun(PaneId::Terminal(TERMINAL_41), ssh_command(), completion)
        .unwrap();
    place_launches(&mut pty);
    os_api.transport_started.wait();
    // A rerun asked for while the spawn is off-thread is parked behind it; it must go
    // with the pane rather than being started against a closed one.
    let (completion, mut queued) = request_completion();
    pty.request_rerun(PaneId::Terminal(TERMINAL_41), ssh_command(), completion)
        .unwrap();
    assert_eq!(pty.reruns[&TerminalId::new(41)].queued.len(), 1);
    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(41)))
        .is_ok());
    let closed_at = os_api.cleared_terminal_ids.lock().unwrap().len();
    assert_request_failed(queued.try_recv().unwrap(), "closed");
    os_api.transport_release.wait();

    let (pending, spawned) = resolved_rerun(&pty_rx);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    assert_request_failed(active.try_recv().unwrap(), "closed");

    assert_eq!(
        os_api.cleared_terminal_ids.lock().unwrap()[closed_at..],
        [TerminalId::new(41)],
        "the late spawn must be torn down through the funnel"
    );
    assert!(!pty.reruns.contains_key(&TerminalId::new(41)));
    assert!(
        pty_rx.try_recv().is_err(),
        "no rerun may be started for a closed pane"
    );
}

/// A stale failure still has a waiter, even though the pane is gone.
#[test]
fn a_failed_spawn_for_a_closed_pane_does_not_fail_the_pty_thread() {
    let mut os_api = MockOsApi::new();
    os_api.spawn_started = Arc::new(Barrier::new(2));
    os_api.spawn_release = Arc::new(Barrier::new(2));
    os_api.fail_rerun_of(crate::TerminalId::new(41));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));

    let (completion, mut late) = request_completion();
    pty.request_rerun(PaneId::Terminal(TERMINAL_41), ssh_command(), completion)
        .unwrap();
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(41)))
        .is_ok());
    let closed_at = os_api.cleared_terminal_ids.lock().unwrap().len();
    os_api.spawn_release.wait();

    let (pending, spawned) = resolved_rerun(&pty_rx);
    pty.handle_rerun_spawned(pending, spawned)
        .expect("a stale failure must not reach the pty thread");
    assert_request_failed(late.try_recv().unwrap(), "closed");

    assert!(
        os_api.cleared_terminal_ids.lock().unwrap()[closed_at..].is_empty(),
        "nothing started, so there is nothing to tear down"
    );
    assert!(!pty.reruns.contains_key(&TerminalId::new(41)));
    assert!(
        pty_rx.try_recv().is_err(),
        "no rerun may be started for a closed pane"
    );
}

/// A local rerun (a plugin's `run_command_in_pane`, or the user dropping to a
/// shell) asked for while a remote one is off-thread waits its turn: running
/// it at once would put a second reader and a second process on the pane, and
/// the late remote result would then land on top of the new local one.
#[test]
fn a_local_rerun_during_a_deferred_one_is_queued_not_run_twice() {
    let mut os_api = MockOsApi::new();
    os_api.spawn_started = Arc::new(Barrier::new(2));
    os_api.spawn_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    os_api.mark_remote(crate::TerminalId::new(41));

    pty.request_rerun(
        PaneId::Terminal(crate::TerminalId::new(41)),
        ssh_command(),
        None,
    )
    .unwrap();
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    let local = RunCommand {
        command: PathBuf::from("sh"),
        ..Default::default()
    };
    pty.request_rerun(PaneId::Terminal(TERMINAL_41), local, None)
        .unwrap();
    assert_eq!(pty.reruns[&TERMINAL_41].queued.len(), 1);
    assert!(os_api.rerun_commands().is_empty());
    os_api.spawn_release.wait();

    let (pending, spawned) = resolved_rerun(&pty_rx);
    pty.handle_rerun_spawned(pending, spawned).unwrap();

    place_launches(&mut pty);
    let (pending, spawned) = resolved_rerun(&pty_rx);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    let reruns = os_api.rerun_commands();
    assert_eq!(reruns.len(), 1, "the queued local rerun runs once, after");
    assert_eq!(reruns[0].command, PathBuf::from("sh"));
    assert!(!pty.reruns.contains_key(&TerminalId::new(41)));
    assert!(os_api.cleared_terminal_ids.lock().unwrap().is_empty());
}

/// A second remote rerun while the first is resolving does not discard the
/// first (its VM boot, its reserved id and its waiter); it runs after it.
#[test]
fn a_second_deferred_rerun_is_queued_and_the_first_result_is_kept() {
    let mut os_api = MockOsApi::new();
    os_api.spawn_started = Arc::new(Barrier::new(2));
    os_api.spawn_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));

    pty.request_rerun(
        PaneId::Terminal(crate::TerminalId::new(41)),
        ssh_command(),
        None,
    )
    .unwrap();
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    let mut second = ssh_command();
    second.args = vec!["--second".to_owned()];
    pty.request_rerun(PaneId::Terminal(crate::TerminalId::new(41)), second, None)
        .unwrap();
    assert_eq!(pty.process_serial, 0);
    os_api.spawn_release.wait();

    let (pending, spawned) = resolved_rerun(&pty_rx);
    assert!(
        pending.run_command.args.is_empty(),
        "the first request lands first"
    );
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    assert!(
        pty.reruns.contains_key(&TerminalId::new(41)),
        "the second is off-thread now"
    );

    assert_eq!(pty.process_serial, 1);
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    os_api.spawn_release.wait();
    let (pending, spawned) = resolved_rerun(&pty_rx);
    assert_eq!(pending.run_command.args, vec!["--second".to_owned()]);
    pty.handle_rerun_spawned(pending, spawned).unwrap();

    assert_eq!(pty.process_serial, 2);
    assert!(!pty.reruns.contains_key(&TerminalId::new(41)));
    assert_eq!(
        *os_api.resolved_spawns.lock().unwrap(),
        vec![TerminalId::new(41), TerminalId::new(41)]
    );
    assert!(
        os_api.cleared_terminal_ids.lock().unwrap().is_empty(),
        "neither result was thrown away"
    );
}

/// An ssh pane's connect and bootstrap take as long as the network does, and
/// they now run where an SSH connection does: on a worker, with the pty thread free.
#[test]
fn an_ssh_spawn_does_not_block_the_pty_thread() {
    let mut os_api = MockOsApi::new();
    os_api.spawn_started = Arc::new(Barrier::new(2));
    os_api.spawn_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let command = RunCommand {
        command: PathBuf::from("htop"),
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    };
    assert!(command.defers_spawn());
    pty.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
        generation: 0,
        terminal_id: crate::TerminalId::new(41),
        terminal_action: TerminalAction::RunCommand(command),
    }))
    .unwrap();
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(7)))
        .is_ok());
    assert!(pty_rx.try_recv().is_err());
    os_api.spawn_release.wait();

    let (instruction, _) = pty_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    assert!(matches!(
        instruction,
        PtyInstruction::SpawnResolved(PendingSpawn::Terminal(..))
    ));
    assert_eq!(
        *os_api.resolved_spawns.lock().unwrap(),
        vec![TerminalId::new(41)]
    );
}

#[test]
fn layout_handoffs_after_screen_shutdown_close_panes_without_starting_remote_commands() {
    for override_layout in [false, true] {
        let os_api = MockOsApi::new();
        *os_api.reservations_to_allow.lock().unwrap() = 1;
        let (mut pty, plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
        let shutdown = Shutdown::default();
        let (screen_tx, screen_rx) = channels::unbounded();
        let (pty_tx, _pty_rx) = channels::unbounded();
        pty.bus.senders.to_screen = Some(shutdown.sender(screen_tx));
        pty.bus.senders.to_pty = Some(shutdown.sender(pty_tx));
        shutdown.begin();
        drop(screen_rx);

        // Ordinary updates still tolerate an exited screen.
        pty.bus
            .senders
            .send_to_screen(ScreenInstruction::Render)
            .unwrap();
        let local = RunCommand {
            command: PathBuf::from("sh"),
            ..Default::default()
        };
        let layout = TiledPaneLayout {
            run: Some(Run::Command(local.clone())),
            ..Default::default()
        };
        let floating_layouts = vec![FloatingPaneLayout {
            run: Some(Run::Command(RunCommand {
                command: PathBuf::from("sh"),
                target: PaneTarget::Ssh {
                    host: "remote-host".to_owned(),
                },
                ..Default::default()
            })),
            ..Default::default()
        }];
        let default_shell = Some(TerminalAction::RunCommand(local));
        let plugin_ids = HashMap::from([(
            RunPluginOrAlias::default(),
            vec![PluginId::new(100), PluginId::new(101)],
        )]);
        let result = if override_layout {
            pty.finish_layout_override(PendingLayoutOverride {
                cwd: None,
                default_shell,
                tab_cleanup: Default::default(),
                tabs: vec![(
                    TabId::new(0),
                    TabLayoutInfo {
                        tab_index: TabPosition::new(0),
                        tab_name: None,
                        tiled_layout: layout,
                        floating_layouts,
                        swap_tiled_layouts: None,
                        swap_floating_layouts: None,
                    },
                    plugin_ids,
                )],
                retain_existing_terminal_panes: false,
                retain_existing_plugin_panes: false,
                client_id: CLIENT_1,
                completion_tx: None,
            })
        } else {
            pty.spawn_terminals_for_layout(
                None,
                layout,
                floating_layouts,
                default_shell,
                plugin_ids
                    .into_iter()
                    .map(|(run, ids)| (run, ids.into_iter().map(|id| (id, CLIENT_1)).collect()))
                    .collect(),
                None,
                TabId::new(0),
                false,
                true,
                CLIENT_1,
                None,
            )
        };

        let error = result.expect_err("the layout handoff must fail after the screen exits");
        assert!(format!("{error:#}").contains("failed to send message to screen"));
        let mut cleared = os_api.cleared_terminal_ids.lock().unwrap().clone();
        cleared.sort_unstable();
        assert_eq!(cleared, vec![TerminalId::new(0), TerminalId::new(1)]);
        assert_eq!(os_api.local_signals(), vec![]);
        assert!(pty.id_to_child_pid.is_empty());
        assert!(pty.task_handles.is_empty());
        assert!(pty.pending_terminal_spawns.is_empty());
        assert!(pty.spawn_workers.is_empty());
        assert!(os_api.resolved_spawns.lock().unwrap().is_empty());
        let unloaded: Vec<_> = plugin_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::Unload(plugin_id) => Some(plugin_id),
                _ => None,
            })
            .collect();
        assert_eq!(unloaded, vec![PluginId::new(100), PluginId::new(101)]);
    }
}

#[test]
fn losing_screen_after_layout_handoff_releases_all_unstarted_terminals() {
    let os = MockOsApi::new();
    let (mut pty, _plugins, _) = make_pty_with_screen_receiver(os.clone());
    // Accept the layout, then disconnect before accepting the first placement request.
    let (tx, rx) = channels::bounded(0);
    pty.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let screen = std::thread::spawn(move || {
        let (instruction, _) = rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert!(matches!(instruction, ScreenInstruction::ApplyLayout(_)));
    });
    let result = pty.spawn_terminals_for_layout(
        None,
        failing_three_slot_layout(),
        vec![],
        Some(TerminalAction::RunCommand(RunCommand::default())),
        HashMap::new(),
        None,
        TabId::new(0),
        false,
        true,
        CLIENT_1,
        None,
    );
    screen.join().unwrap();
    assert!(yinz_bus::thread_bus::WorkerGone::caused(
        &result.unwrap_err()
    ));
    assert_eq!(
        *os.cleared_terminal_ids.lock().unwrap(),
        [TerminalId::new(0), TerminalId::new(1), TerminalId::new(2)]
    );
    assert!(pty.awaiting_placement.is_empty());
    assert!(pty.spawn_workers.is_empty());
}

/// A layout that fails part-way through must not leave the panes it already
/// started running with nobody to close them: Screen never hears of a layout
/// that does not reach `ApplyLayout`.
#[test]
fn a_failing_layout_closes_the_panes_it_already_spawned() {
    let os_api = MockOsApi::new();
    let (mut pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, _pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let (server_tx, server_rx) = channels::unbounded();
    pty.bus.senders.to_server = Some(SenderWithContext::new(server_tx));
    let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
    let layout = failing_three_slot_layout();
    // The first local pane starts for real, the second one fails.
    *os_api.reservations_to_allow.lock().unwrap() = 1;
    *os_api.fail_reservations.lock().unwrap() = true;

    let result = pty.spawn_terminals_for_layout(
        None,
        layout,
        vec![],
        Some(TerminalAction::RunCommand(RunCommand::default())),
        HashMap::from([(
            RunPluginOrAlias::default(),
            vec![
                (PluginId::new(100), CLIENT_1),
                (PluginId::new(101), CLIENT_1),
            ],
        )]),
        None,
        TabId::new(0),
        false,
        true,
        crate::ClientId::new(1),
        Some(NotificationEnd::new(completion_tx)),
    );

    assert!(result.is_err(), "the local failure is still reported");
    let completion = completion_rx
        .try_recv()
        .expect("failed spawn releases its caller");
    assert_eq!(completion.exit_status, Some(1));
    assert!(completion
        .error_message
        .as_ref()
        .unwrap()
        .contains("Failed to spawn layout"));
    assert!(server_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ServerInstruction::LogError(messages, CLIENT_1, None)
            if messages == vec![completion.error_message.clone().unwrap()]
    )));
    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::LayoutSpawnFailed(id, _) if id == TabId::new(0)
    )));
    let mut cleared = os_api.cleared_terminal_ids.lock().unwrap().clone();
    cleared.sort_unstable();
    assert_eq!(
        cleared,
        vec![TerminalId::new(0)],
        "all reserved panes are released"
    );
    assert_eq!(
        os_api.local_signals(),
        vec![],
        "no command starts before layout placement"
    );
    assert!(pty.id_to_child_pid.is_empty());
    assert!(pty.task_handles.is_empty());
    let unloaded: Vec<_> = plugin_rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Unload(plugin_id) => Some(plugin_id),
            _ => None,
        })
        .collect();
    assert_eq!(unloaded, vec![PluginId::new(100), PluginId::new(101)]);
}

#[test]
fn initial_ssh_commands_keep_their_remote_directory_in_a_local_slot() {
    use yinz_types::data::CommandOrPlugin;
    use yinz_types::input::command::RunCommandAction;

    let ssh = PaneTarget::ssh("builder").unwrap();
    for (target, program, cwd, expected) in [
        (ssh.clone(), "pwd", None, None),
        (ssh.clone(), "", None, None),
        (ssh, "pwd", Some("remote-src"), Some("remote-src")),
        (PaneTarget::Local, "pwd", None, Some("/local/repo")),
        (PaneTarget::Local, "pwd", Some("/other"), Some("/other")),
    ] {
        let (mut pty, _plugins, screen) = make_pty_with_screen_receiver(MockOsApi::new());
        let mut layout = TiledPaneLayout::with_one_pane();
        layout.children[0].run = Some(Run::Cwd("/local/repo".into()));
        let command = RunCommandAction {
            command: program.into(),
            target: target.clone(),
            remote_default_shell: program.is_empty(),
            cwd: cwd.map(PathBuf::from),
            originating_plugin: Some(step_origin("new-tab")),
            ..Default::default()
        };
        pty.spawn_terminals_for_layout(
            None,
            layout,
            vec![],
            Some(TerminalAction::RunCommand(RunCommand::default())),
            HashMap::new(),
            Some(vec![CommandOrPlugin::Command(command)]),
            TabId::new(0),
            false,
            true,
            CLIENT_1,
            None,
        )
        .unwrap();
        let applied = drain_screen(&screen)
            .into_iter()
            .find_map(|instruction| match instruction {
                ScreenInstruction::ApplyLayout(request) => Some(request),
                _ => None,
            })
            .unwrap();
        let Some(Run::Command(placed)) = &applied.layout.children[0].run else {
            panic!("expected a command in the empty slot");
        };
        assert_eq!(placed.target, target);
        assert_eq!(placed.remote_default_shell, program.is_empty());
        assert_eq!(placed.cwd.as_deref(), expected.map(Path::new));
    }
}

/// A blocking new tab waits for the command it was given. The command goes to the first empty slot
/// that the layout has, wherever that is among its panes.
#[test]
fn a_blocking_new_tab_waits_for_the_pane_that_received_its_command() {
    use yinz_types::data::CommandOrPlugin;
    use yinz_types::input::command::RunCommandAction;

    let pane = |run: Option<Run>| TiledPaneLayout {
        run,
        ..Default::default()
    };
    let command = |name: &str| {
        pane(Some(Run::Command(RunCommand {
            command: PathBuf::from(name),
            ..Default::default()
        })))
    };
    let plugin = || pane(Some(Run::Plugin(RunPluginOrAlias::default())));
    let split = |children: Vec<TiledPaneLayout>| TiledPaneLayout {
        children,
        ..Default::default()
    };
    // Each layout with the position of the requested command among its terminals.
    for (what, layout, expected) in [
        ("the only slot", pane(None), Some(0)),
        (
            "a slot with a directory",
            pane(Some(Run::Cwd("/".into()))),
            Some(0),
        ),
        (
            "after a command",
            split(vec![command("server"), pane(None), pane(None)]),
            Some(1),
        ),
        (
            "after a plugin and a command",
            split(vec![plugin(), command("server"), pane(None)]),
            Some(1),
        ),
        // Terminals are spawned in the order server, outer, inner, requested: the first pane of
        // every split comes before the rest of any.
        (
            "nested",
            split(vec![
                split(vec![command("server"), command("inner"), pane(None)]),
                command("outer"),
            ]),
            Some(3),
        ),
        // The search for an empty slot takes a pane of the outer split first, although the nested
        // one is spawned before it.
        (
            "beside a nested empty slot",
            split(vec![split(vec![pane(None), command("server")]), pane(None)]),
            Some(1),
        ),
        (
            "no empty slot",
            split(vec![plugin(), command("server")]),
            None,
        ),
    ] {
        let os_api = MockOsApi::new();
        let first_terminal = os_api.next_terminal_id.load(Ordering::SeqCst);
        let (mut pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api.clone());
        let (server_tx, _server_rx) = channels::unbounded();
        pty.bus.senders.to_server = Some(SenderWithContext::new(server_tx));
        let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
        let result = pty.spawn_terminals_for_layout(
            None,
            layout,
            vec![],
            Some(TerminalAction::RunCommand(RunCommand::default())),
            HashMap::from([(
                RunPluginOrAlias::default(),
                vec![(PluginId::new(100), CLIENT_1)],
            )]),
            Some(vec![CommandOrPlugin::Command(RunCommandAction {
                command: PathBuf::from("requested"),
                ..Default::default()
            })]),
            TabId::new(0),
            true,
            true,
            CLIENT_1,
            Some(NotificationEnd::new(completion_tx)),
        );
        let instructions = drain_screen(&screen_rx);
        let applied = instructions
            .iter()
            .find_map(|instruction| match instruction {
                ScreenInstruction::ApplyLayout(request) => Some(request),
                _ => None,
            });
        let Some(expected) = expected else {
            assert!(result.is_err(), "{what}");
            assert!(applied.is_none(), "{what}");
            assert!(instructions.iter().any(|instruction| matches!(
                instruction,
                ScreenInstruction::LayoutSpawnFailed(id, _) if *id == TabId::new(0)
            )));
            let error = completion_rx.try_recv().unwrap().error_message.unwrap();
            assert!(
                error.contains("the layout has no empty pane for the command"),
                "{error}"
            );
            assert_eq!(
                os_api.next_terminal_id.load(Ordering::SeqCst),
                first_terminal,
                "no terminal is reserved for a refused layout"
            );
            assert!(pty.id_to_child_pid.is_empty());
            assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
                instruction,
                PluginInstruction::Unload(id) if id == PluginId::new(100)
            )));
            continue;
        };
        result.unwrap();
        let request = applied.unwrap_or_else(|| panic!("{what}: no layout was applied"));
        let (waited_for, _) = request
            .blocking_terminal
            .as_ref()
            .unwrap_or_else(|| panic!("{what}: nothing is waited for"));
        assert_eq!(*waited_for, request.new_pane_pids[expected].0, "{what}");
        assert!(request.completion_tx.is_none(), "{what}");
        assert!(completion_rx.try_recv().is_err(), "{what}: answered early");
    }
}

/// The same, for the layout-override path - whose caller logs the failure and
/// carries on, so nothing else would ever notice the orphans.
#[test]
fn a_failing_layout_override_closes_the_panes_it_already_spawned() {
    let os_api = MockOsApi::new();
    let (mut pty, plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, _pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let layout = failing_three_slot_layout();
    *os_api.reservations_to_allow.lock().unwrap() = 1;
    *os_api.fail_reservations.lock().unwrap() = true;

    let result = pty.spawn_terminals_for_layout_override(
        None,
        layout,
        vec![],
        Some(TerminalAction::RunCommand(RunCommand::default())),
        HashMap::from([(
            RunPluginOrAlias::default(),
            vec![PluginId::new(100), PluginId::new(101)],
        )]),
        TabId::new(0),
        None,
        crate::ClientId::new(1),
        None,
        None,
    );

    assert!(result.is_err(), "the local failure is still reported");
    let mut cleared = os_api.cleared_terminal_ids.lock().unwrap().clone();
    cleared.sort_unstable();
    assert_eq!(cleared, vec![TerminalId::new(0)]);
    assert_eq!(os_api.local_signals(), vec![]);
    assert!(pty.id_to_child_pid.is_empty());
    assert!(pty.task_handles.is_empty());
    let unloaded: Vec<_> = plugin_rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Unload(plugin_id) => Some(plugin_id),
            _ => None,
        })
        .collect();
    assert_eq!(unloaded, vec![PluginId::new(100), PluginId::new(101)]);
}

/// An ssh pane's process is the point: it survives the session on its broker,
/// where `yinz pty-host adopt --host` can find it, so teardown leaves it be.
#[test]
fn pty_teardown_leaves_ssh_panes_adoptable() {
    let os_api = MockOsApi::new();
    let (pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    os_api.mark_remote(crate::TerminalId::new(7));

    drop(pty);

    assert!(os_api.remote_signals().is_empty());
    assert!(os_api.cleared_terminal_ids.lock().unwrap().is_empty());
}

/// Closing a remote pane aborts its reader and moves on. The wait for the
/// reader to actually stop belongs to the warp path, which reuses the socket;
/// a close does not, and the pty thread must not spend the reader's shutdown
/// timeout on every remote pane of a closing tab.
#[test]
fn closing_a_remote_pane_does_not_wait_for_its_reader() {
    let (mut pty, os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    let (started_tx, started_rx) = channels::bounded(1);
    let (release_tx, release_rx) = channels::bounded::<()>(1);
    // A reader that never reaches an await point until released, so an abort
    // alone cannot end it within the shutdown timeout.
    pty.task_handles.insert(
        crate::TerminalId::new(7),
        async_runtime().spawn(async move {
            let _ = started_tx.send(());
            let _ = tokio::task::spawn_blocking(move || release_rx.recv()).await;
        }),
    );
    started_rx.recv().unwrap();

    let start = std::time::Instant::now();
    pty.close_pane(PaneId::Terminal(crate::TerminalId::new(7)))
        .unwrap();
    let took = start.elapsed();
    let _ = release_tx.send(());

    assert!(
        took < READER_SHUTDOWN_TIMEOUT,
        "close_pane waited {took:?} for a reader it only had to abort"
    );
    assert_eq!(
        os_api.remote_signals(),
        vec![(TerminalId::new(7), ChildSignal::Hup)]
    );
}

#[test]
fn sigint_to_a_remote_pane_does_not_signal_a_local_process() {
    let (pty, os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    pty.send_sigint_to_pane(PaneId::Terminal(crate::TerminalId::new(7)));

    assert!(
        os_api.local_signals().is_empty(),
        "a remote pane's SIGINT signalled local pids {:?}",
        os_api.local_signals()
    );
    assert_eq!(
        os_api.remote_signals(),
        vec![(TerminalId::new(7), ChildSignal::Int)]
    );
}

#[test]
fn sigkill_to_a_remote_pane_does_not_signal_a_local_process() {
    let (pty, os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    pty.send_sigkill_to_pane(PaneId::Terminal(crate::TerminalId::new(7)));

    assert!(
        os_api.local_signals().is_empty(),
        "a remote pane's SIGKILL signalled local pids {:?}",
        os_api.local_signals()
    );
    assert_eq!(
        os_api.remote_signals(),
        vec![(TerminalId::new(7), ChildSignal::Kill)]
    );
}

/// The same refactor must leave local panes exactly as they were.
#[test]
fn a_local_pane_is_still_signalled_by_pid() {
    let os_api = MockOsApi::new();
    let (pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let mut pty = pty;
    pty.id_to_child_pid
        .insert(crate::TerminalId::new(3), ProcessId::new(909));

    pty.send_sigint_to_pane(PaneId::Terminal(crate::TerminalId::new(3)));
    pty.send_sigkill_to_pane(PaneId::Terminal(crate::TerminalId::new(3)));
    let _ = pty.close_pane(PaneId::Terminal(crate::TerminalId::new(3)));

    assert_eq!(
        os_api.local_signals(),
        vec![
            (ProcessId::new(909), "SIGINT"),
            (ProcessId::new(909), "SIGKILL"),
            (ProcessId::new(909), "SIGHUP")
        ]
    );
    assert!(os_api.remote_signals().is_empty());
}

/// Handing a remote pid to a plugin invites the same mistake one layer out.
#[test]
fn a_remote_panes_pid_is_not_handed_to_plugins() {
    let (pty, _os_api) = pty_with_remote_pane(
        crate::TerminalId::new(7),
        yinz_types::internal_ids::ProcessId::new(4242),
    );
    match pty.get_pane_pid(PaneId::Terminal(crate::TerminalId::new(7))) {
        GetPanePidResponse::Err(msg) => {
            assert!(
                msg.contains("another machine"),
                "the refusal should say why, got: {msg}"
            );
        },
        GetPanePidResponse::Ok(pid) => {
            panic!("a remote pane handed out local pid {pid}");
        },
    }
}

// ---- remote panes report from the broker, not from this machine ----

/// A pane whose process is on another machine, holding the status its broker
/// last reported.
fn remote_pane(
    terminal_id: TerminalId,
    status: RemoteStatus,
) -> (Pty, MockOsApi, PluginReceiver, ScreenReceiver) {
    let mock = MockOsApi::new();
    mock.set_remote_status(terminal_id, status);
    let (pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
    (pty, mock, plugin_rx, screen_rx)
}

#[test]
fn deferred_rerun_hides_new_transport_until_completion() {
    let id = TerminalId::new(41);
    let pane = PaneId::Terminal(id);
    let (mut pty, os, _plugins, _screen) = remote_pane(
        id,
        RemoteStatus {
            cwd: Some("/alpha".into()),
            foreground_argv: Some(vec!["claude".into()]),
            ..Default::default()
        },
    );
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    pty.update_and_report_cwds();
    pty.request_rerun(pane, ssh_command(), None).unwrap();
    place_launches(&mut pty);
    let (pending, spawned) = resolved_rerun(&rx);
    os.set_remote_status(
        id,
        RemoteStatus {
            cwd: Some("/beta".into()),
            foreground_argv: Some(vec!["codex".into()]),
            ..Default::default()
        },
    );
    pty.update_and_report_cwds();
    assert_eq!(pty.terminal_cwds[&id], PathBuf::from("/alpha"));
    assert_eq!(pty.terminal_reported_commands[&id].0, ["claude"]);
    assert!(matches!(pty.get_pane_cwd(pane), GetPaneCwdResponse::Err(_)));
    assert!(matches!(
        pty.get_pane_running_command(pane),
        GetPaneRunningCommandResponse::Err(_)
    ));
    assert!(pty.get_panes_metadata(&[pane]).is_empty());
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    pty.update_and_report_cwds();
    assert_eq!(pty.terminal_cwds[&id], PathBuf::from("/beta"));
    assert_eq!(pty.terminal_reported_commands[&id].0, ["codex"]);
}

#[test]
fn remote_agent_hooks_queue_state_and_event_together() {
    let (pty, _, plugin_rx, screen_rx) = remote_pane(TerminalId::new(7), RemoteStatus::default());
    for kind in ["claude", "codex"] {
        for (hook, expected_state) in [
            ("SessionStart", Some(AgentState::Idle)),
            ("UserPromptSubmit", Some(AgentState::Busy)),
            (
                "Stop",
                Some(if kind == "claude" {
                    AgentState::Busy
                } else {
                    AgentState::Idle
                }),
            ),
            ("SessionEnd", None),
            ("UnknownHook", None),
        ] {
            let json = serde_json::to_string_pretty(&serde_json::json!({
                "hook_event_name": hook, "session_id": "parent", "source": "startup",
                "cwd": "/remote/work", "prompt": "review", "extra": {"preserved": true},
            }))
            .unwrap();
            let received_at = Instant::now();
            handle_remote_agent_report(&pty.bus.senders, TerminalId::new(7), kind, json.clone())
                .unwrap();
            let (ScreenInstruction::AgentReport(report, accepted_at), _) =
                screen_rx.try_recv().unwrap()
            else {
                panic!("expected a queued agent report");
            };
            assert!(received_at <= accepted_at && accepted_at <= Instant::now());
            yinz_agent_runtime::report::validate_report(&report).unwrap();
            assert_eq!(report.pane_id, PaneId::Terminal(TerminalId::new(7)));
            assert_eq!(report.kind, kind);
            assert_eq!(report.process_id, ProcessId::new(std::process::id()));
            if let Some(state) = expected_state {
                let AgentReportState::Set(agent) = report.state else {
                    panic!("expected state from {hook}");
                };
                assert_eq!(agent.state, state);
                assert_eq!(agent.kind, kind);
                assert_eq!(agent.source, AgentSource::Reported);
                assert_eq!(agent.session_id.as_deref(), Some("parent"));
                assert_eq!(agent.cwd.as_deref(), Some("/remote/work"));
            } else {
                assert_eq!(
                    report.state,
                    if hook == "SessionEnd" {
                        AgentReportState::Clear
                    } else {
                        AgentReportState::Unchanged
                    }
                );
            }
            let event = report.event.unwrap();
            assert_eq!(event.pane_id, TerminalId::new(7));
            assert_eq!(event.state, expected_state);
            assert_eq!(event.hook, hook);
            assert_eq!(event.kind, kind);
            assert_eq!(event.raw, json);
            assert!(screen_rx.try_recv().is_err(), "only one report is queued");
            assert!(
                plugin_rx.try_recv().is_err(),
                "screen must broadcast the event"
            );
        }
    }
}

#[test]
fn remote_subagent_hooks_queue_events_without_writing_parent_state() {
    let (pty, _, plugin_rx, screen_rx) = remote_pane(TerminalId::new(7), RemoteStatus::default());
    for kind in ["claude", "codex"] {
        for hook in ["SubagentStart", "SubagentStop"] {
            let json = serde_json::json!({
                "hook_event_name": hook, "session_id": "parent", "agent_id": "recap",
                "last_assistant_message": "Recap completed",
            })
            .to_string();
            handle_remote_agent_report(&pty.bus.senders, TerminalId::new(7), kind, json.clone())
                .unwrap();
            let (ScreenInstruction::AgentReport(report, _), _) = screen_rx.try_recv().unwrap()
            else {
                panic!("expected a queued agent report");
            };
            assert_eq!(report.pane_id, PaneId::Terminal(TerminalId::new(7)));
            assert_eq!(report.state, AgentReportState::Unchanged);
            let event = report.event.unwrap();
            assert_eq!(event.state, None);
            assert_eq!(event.hook, hook);
            assert_eq!(event.kind, kind);
            assert_eq!(event.raw, json);
            assert!(screen_rx.try_recv().is_err(), "only one report is queued");
            assert!(
                plugin_rx.try_recv().is_err(),
                "screen must broadcast the event"
            );
        }
    }
}

#[test]
fn invalid_remote_agent_reports_are_rejected_without_queueing() {
    let (pty, _, plugin_rx, screen_rx) = remote_pane(TerminalId::new(7), RemoteStatus::default());
    let oversized = serde_json::json!({
        "hook_event_name": "SessionStart", "session_id": "parent", "source": "startup",
        "prompt": "x".repeat(HOOK_BROADCAST_MAX_BYTES),
    })
    .to_string();
    for (json, message) in [
        ("{".to_owned(), "invalid remote agent report"),
        (oversized, "agent hook event exceeds the broadcast limit"),
    ] {
        let error = handle_remote_agent_report(&pty.bus.senders, TerminalId::new(7), "codex", json)
            .unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(screen_rx.try_recv().is_err());
        assert!(plugin_rx.try_recv().is_err());
    }
}

/// An agent report is required delivery for the client router's acknowledgement, but the remote
/// hook path acknowledges nothing: once the session is shutting down, a report the exited screen
/// cannot receive is dropped as a best-effort send would be, while a lost report outside shutdown
/// is still an error.
#[test]
fn remote_agent_reports_lost_during_shutdown_are_dropped_quietly() {
    let (mut pty, _, plugin_rx, _screen_rx) =
        remote_pane(TerminalId::new(7), RemoteStatus::default());
    let json = serde_json::json!({
        "hook_event_name": "SessionStart", "session_id": "parent", "source": "startup",
    })
    .to_string();
    let shutdown = Shutdown::default();
    let (sender, receiver) = channels::unbounded();
    drop(receiver);
    pty.bus.senders.to_screen = Some(shutdown.sender(sender));

    let error =
        handle_remote_agent_report(&pty.bus.senders, TerminalId::new(7), "codex", json.clone())
            .unwrap_err();
    assert_eq!(error.to_string(), "failed to queue remote agent report");

    shutdown.begin();
    handle_remote_agent_report(&pty.bus.senders, TerminalId::new(7), "codex", json).unwrap();
    assert!(plugin_rx.try_recv().is_err());
}

/// The whole point of Phase 3: argv the broker read on its own machine reaches
/// the same event a local pane's argv would. Agent classification is pure string
/// matching over that argv, so this is what makes a remote agent detectable at
/// all — with nothing in the detection layer aware of the difference.
#[test]
fn a_remote_panes_foreground_command_is_reported_like_any_other() {
    let (mut pty, _mock, plugin_rx, _screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned(), "--resume".to_owned()]),
        },
    );

    pty.update_and_report_cwds();

    let events = collect_command_changed_events(&plugin_rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, PaneId::Terminal(crate::TerminalId::new(7)));
    assert_eq!(events[0].1, vec!["claude", "--resume"]);
    assert!(
        events[0].2,
        "a foreground command must be flagged as one, or it reads as the shell"
    );
}

/// The process holding a sandboxed pane's pty is this binary's launcher and then `bwrap`.
/// Reporting either would unlatch a live agent, so the pane reports the command inside -
/// and only a pane launched into a sandbox does: a shell that runs `bwrap` by hand is
/// reported as it is.
#[test]
fn a_bubblewrap_pane_reports_the_command_inside_its_sandbox() {
    let sandboxed = TerminalId::new(1);
    let shell = TerminalId::new(2);
    let bwrap: Vec<String> = [
        "bwrap",
        "--unshare-all",
        "--chdir",
        "/repo",
        "--",
        "env",
        "YINZ_AGENT_PANE=1",
        "claude",
    ]
    .map(str::to_owned)
    .to_vec();
    let mock = MockOsApi::new();
    let (mut pty, plugin_rx) = make_pty_with_plugin_receiver(mock.clone());
    for (terminal_id, pid) in [(sandboxed, 100), (shell, 200)] {
        set_active_terminal(&mut pty, terminal_id, ProcessId::new(pid));
        mock.cmds
            .lock()
            .unwrap()
            .insert(ProcessId::new(pid), bwrap.clone());
    }
    pty.track_launch(
        sandboxed,
        &RunCommand {
            command: "env".into(),
            target: PaneTarget::Bubblewrap {
                root: "/repo".into(),
            },
            ..Default::default()
        },
    );
    pty.track_launch(shell, &RunCommand::default());

    pty.update_and_report_cwds();

    let mut events = collect_command_changed_events(&plugin_rx);
    events.sort_by_key(|(pane_id, _, _)| *pane_id);
    assert_eq!(
        events,
        vec![
            (
                PaneId::Terminal(sandboxed),
                vec![
                    "env".to_owned(),
                    "YINZ_AGENT_PANE=1".to_owned(),
                    "claude".to_owned()
                ],
                false
            ),
            (PaneId::Terminal(shell), bwrap.clone(), false),
        ]
    );
    assert_eq!(
        pty.get_pane_running_command(PaneId::Terminal(sandboxed)),
        GetPaneRunningCommandResponse::Ok(vec![
            "env".to_owned(),
            "YINZ_AGENT_PANE=1".to_owned(),
            "claude".to_owned()
        ])
    );
    // A rerun as a plain command stops reading through.
    pty.track_launch(sandboxed, &RunCommand::default());
    assert_eq!(
        pty.get_pane_running_command(PaneId::Terminal(sandboxed)),
        GetPaneRunningCommandResponse::Ok(bwrap)
    );
}

/// With nothing in the foreground, the pane's own command is reported and
/// flagged as not-foreground — exactly as for a local pane.
#[test]
fn a_remote_pane_with_no_foreground_falls_back_to_its_own_command() {
    let (mut pty, _mock, plugin_rx, _screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: None,
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: None,
        },
    );

    pty.update_and_report_cwds();

    let events = collect_command_changed_events(&plugin_rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1, vec!["/bin/zsh"]);
    assert!(!events[0].2);
}

/// A remote pane's cwd is a path on its own machine, and travels unchanged.
#[test]
fn a_remote_panes_cwd_is_reported_unchanged() {
    let (mut pty, _mock, _plugin_rx, screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/srv/build/project".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: None,
        },
    );

    pty.update_and_report_cwds();

    let cwds = collect_pane_cwd_instructions(&screen_rx);
    assert_eq!(
        cwds,
        vec![(
            TerminalId::new(7),
            Some(PathBuf::from("/srv/build/project"))
        )],
        "a remote cwd must be reported as-is"
    );
}

/// The activity flag exists because inspecting a *local* pane costs a `sysinfo`
/// refresh. A remote pane's status is already cached locally, so it is read
/// every tick — otherwise an agent sitting silently at its prompt, which is
/// precisely the state worth seeing, would never be re-polled.
#[test]
fn a_silent_remote_pane_is_still_polled() {
    let (mut pty, mock, plugin_rx, _screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned()]),
        },
    );

    // No activity flag is ever set: this pane has produced no output at all.
    pty.update_and_report_cwds();
    let first = collect_command_changed_events(&plugin_rx);
    assert_eq!(first.len(), 1, "a silent remote pane was skipped entirely");

    mock.set_remote_status(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["vim".to_owned()]),
        },
    );
    pty.update_and_report_cwds();
    let second = collect_command_changed_events(&plugin_rx);
    assert_eq!(second.len(), 1, "a change on a silent pane went unreported");
    assert_eq!(second[0].1, vec!["vim"]);
}

/// Unchanged status must not re-emit, or every tick would wake every plugin.
#[test]
fn an_unchanged_remote_pane_emits_nothing_further() {
    let (mut pty, _mock, plugin_rx, _screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned()]),
        },
    );

    pty.update_and_report_cwds();
    assert_eq!(collect_command_changed_events(&plugin_rx).len(), 1);
    pty.update_and_report_cwds();
    assert!(
        collect_command_changed_events(&plugin_rx).is_empty(),
        "an unchanged pane should stay quiet"
    );
}

/// Plugins ask directly when the poll missed something (`agent-service` repairs
/// panes this way). A remote pane has to answer from its cache rather than
/// reporting itself as not running.
#[test]
fn a_remote_pane_answers_the_plugin_facing_accessors() {
    let (pty, _mock, _plugin_rx, _screen_rx) = remote_pane(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/srv/build/project".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned()]),
        },
    );

    match pty.get_pane_running_command(PaneId::Terminal(crate::TerminalId::new(7))) {
        GetPaneRunningCommandResponse::Ok(argv) => assert_eq!(argv, vec!["claude".to_owned()]),
        other => panic!("expected the running command, got {other:?}"),
    }
    match pty.get_pane_cwd(PaneId::Terminal(crate::TerminalId::new(7))) {
        GetPaneCwdResponse::Ok(cwd) => assert_eq!(cwd, PathBuf::from("/srv/build/project")),
        other => panic!("expected the cwd, got {other:?}"),
    }
}

/// `list-panes` asks for every pane at once. Each pane's answer has to match what
/// the single-pane accessors say, whether it is local, sandboxed, remote or a plugin.
#[test]
fn batched_pane_metadata_matches_the_single_pane_accessors() {
    let remote = TerminalId::new(7);
    let foreground = TerminalId::new(1);
    let sandboxed = TerminalId::new(2);
    let not_running = TerminalId::new(3);
    let (mut pty, mock, _plugin_rx, _screen_rx) = remote_pane(
        remote,
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/srv/build/project".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned()]),
        },
    );
    set_active_terminal(&mut pty, foreground, ProcessId::new(100));
    mock.set_cwd(ProcessId::new(100), PathBuf::from("/work/one"));
    mock.set_cmd(ProcessId::new(100), vec!["/bin/bash".to_owned()]);
    mock.set_foreground_cmd(ProcessId::new(100), vec!["nvim".to_owned()]);
    set_active_terminal(&mut pty, sandboxed, ProcessId::new(200));
    mock.set_cwd(ProcessId::new(200), PathBuf::from("/repo"));
    mock.set_cmd(
        ProcessId::new(200),
        ["bwrap", "--chdir", "/repo", "--", "codex"]
            .map(str::to_owned)
            .to_vec(),
    );
    pty.track_launch(
        sandboxed,
        &RunCommand {
            command: "codex".into(),
            target: PaneTarget::Bubblewrap {
                root: "/repo".into(),
            },
            ..Default::default()
        },
    );
    let plugin = PaneId::Plugin(PluginId::new(4));

    let pane_ids: Vec<PaneId> = [remote, foreground, sandboxed, not_running]
        .map(PaneId::Terminal)
        .into_iter()
        .chain([plugin])
        .collect();
    let metadata = pty.get_panes_metadata(&pane_ids);

    for terminal_id in [remote, foreground, sandboxed] {
        let pane_id = PaneId::Terminal(terminal_id);
        let GetPaneRunningCommandResponse::Ok(command) = pty.get_pane_running_command(pane_id)
        else {
            panic!("{pane_id:?} should have a running command");
        };
        let GetPaneCwdResponse::Ok(cwd) = pty.get_pane_cwd(pane_id) else {
            panic!("{pane_id:?} should have a cwd");
        };
        assert_eq!(
            metadata.get(&pane_id),
            Some(&PaneProcessMetadata {
                running_command: Some(command),
                cwd: Some(cwd),
            }),
            "{pane_id:?}"
        );
    }
    assert_eq!(
        metadata[&PaneId::Terminal(sandboxed)].running_command,
        Some(vec!["codex".to_owned()]),
        "a sandboxed pane reports the command inside its sandbox"
    );
    assert!(!metadata.contains_key(&PaneId::Terminal(not_running)));
    assert!(!metadata.contains_key(&plugin));
}

/// The far machine ran Git in the pane's folder, and the answer is handed to the
/// plugins raw. Raw is the point: a repository with no commits writes its
/// identity to stdout and *then* exits 128, so a parse that gated on the exit
/// code would record a real checkout as an ordinary folder — and the parser that
/// knows this already exists in `agent-service`, for local panes.
#[test]
fn a_remote_pane_hands_its_git_probe_to_the_plugins() {
    let mock = MockOsApi::new();
    mock.set_remote_git_probe(
        crate::TerminalId::new(7),
        RemoteGitProbe {
            refresh_token: None,
            host: "build-box".to_owned(),
            cwd: "/srv/build/project".to_owned(),
            exit_code: Some(128),
            metadata: b"/srv/build/project\n/srv/build/project/.git\n".to_vec(),
            config: b"remote.origin.url\ngit@example.com:me/project\0".to_vec(),
        },
    );
    let (pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);

    assert_eq!(
        pty.get_pane_git_probe(PaneId::Terminal(crate::TerminalId::new(7)), "/agent", None),
        GetPaneGitProbeResponse::Pending
    );
    match pty.get_pane_git_probe(
        PaneId::Terminal(crate::TerminalId::new(7)),
        "/srv/build/project",
        None,
    ) {
        GetPaneGitProbeResponse::Ok(probe) => {
            assert_eq!(
                probe.host, "build-box",
                "without the machine, two checkouts at the same path would merge"
            );
            assert_eq!(probe.cwd, "/srv/build/project");
            assert_eq!(probe.exit_code, Some(128));
            assert!(String::from_utf8_lossy(&probe.metadata).contains("/srv/build/project/.git"));
            assert!(probe.config.contains(&0), "git's --null output, unmangled");
        },
        other => panic!("expected the git probe, got {other:?}"),
    }
}

/// A local pane has no cached probe, and the pty thread will not spawn Git to
/// make one — every pane in the session is waiting on that thread. Saying so is
/// not the same as answering "not a repository", which is what an empty probe
/// would read as.
#[test]
fn a_local_pane_has_no_git_probe_to_give() {
    let mock = MockOsApi::new();
    let (pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);

    match pty.get_pane_git_probe(
        PaneId::Terminal(crate::TerminalId::new(7)),
        "/srv/build/project",
        None,
    ) {
        GetPaneGitProbeResponse::Err(message) => assert!(
            message.contains("not remote"),
            "the reason has to be readable: {message}"
        ),
        other => panic!("expected an error for a local pane, got {other:?}"),
    }
}

/// A pane's host reaches Screen, which is what puts it on `PaneInfo` for the
/// plugins that decide which project a pane belongs to.
#[test]
fn a_remote_panes_host_is_announced_to_screen() {
    let mock = MockOsApi::new();
    mock.set_remote_status(
        crate::TerminalId::new(7),
        RemoteStatus {
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: None,
        },
    );
    mock.set_remote_host(crate::TerminalId::new(7), "build-box");
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    pty.report_terminal_host(crate::TerminalId::new(7));

    let hosts = collect_pane_host_instructions(&screen_rx);
    assert_eq!(
        hosts,
        vec![(TerminalId::new(7), Some("build-box".to_owned()))]
    );
}

/// Local panes are the overwhelming majority, and must stay silent — an
/// announcement per pane would be noise, and a `Some` on a local pane would make
/// every consumer treat it as elsewhere.
#[test]
fn a_local_pane_announces_no_host() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    pty.report_terminal_host(crate::TerminalId::new(3));

    assert!(
        collect_pane_host_instructions(&screen_rx).is_empty(),
        "a local pane should say nothing about a host"
    );
}

/// A respawn is the one moment a pane's host can change, so unlike the first report it has to
/// be able to say `None` — a workflow step that moves from a remote host back to this machine
/// would otherwise leave the pane attributed to the host it left.
#[test]
fn a_respawn_back_onto_this_machine_retracts_the_panes_host() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(7)),
        RunCommand {
            command: PathBuf::from("step2"),
            hold_on_close: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        collect_pane_host_instructions(&screen_rx),
        vec![(TerminalId::new(7), None)],
        "the pane's host should be retracted, exactly once"
    );
}

/// And a respawn that stays put says so in a single update. A `forget` followed by a `report`
/// would be two, and a plugin reading the pair would see the pane briefly claim to be local.
#[test]
fn a_respawn_on_the_same_host_reports_it_once_and_never_blips() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(7), "build-box");
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(7)),
        RunCommand {
            command: PathBuf::from("step2"),
            hold_on_close: true,
            target: PaneTarget::Ssh {
                host: "build-box".to_owned(),
            },
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        collect_pane_host_instructions(&screen_rx),
        vec![(TerminalId::new(7), Some("build-box".to_owned()))],
        "one update naming the host, with no host-less one before it"
    );
}

#[test]
fn a_respawn_onto_another_host_clears_the_old_hosts_cwd() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(7), "old-box");
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds
        .insert(crate::TerminalId::new(7), PathBuf::from("/srv/on-old-box"));

    pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(7)),
        RunCommand {
            command: PathBuf::from("step2"),
            hold_on_close: true,
            target: PaneTarget::Ssh {
                host: "new-box".to_owned(),
            },
            ..Default::default()
        },
    )
    .unwrap();

    assert!(pty.terminal_cwds.is_empty());
    assert_eq!(
        collect_pane_host_instructions(&screen_rx),
        vec![(TerminalId::new(7), Some("new-box".into()))]
    );
}

#[test]
fn a_same_host_rerun_invalidates_its_cwd() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(7), "build-box");
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds.insert(
        crate::TerminalId::new(7),
        PathBuf::from("/srv/on-build-box"),
    );

    pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(7)),
        RunCommand {
            command: PathBuf::from("step2"),
            hold_on_close: true,
            target: PaneTarget::Ssh {
                host: "build-box".to_owned(),
            },
            ..Default::default()
        },
    )
    .unwrap();

    assert!(pty.terminal_cwds.is_empty());
    assert_eq!(pty.process_serial, 1);
    assert_eq!(
        collect_pane_host_instructions(&screen_rx),
        vec![(TerminalId::new(7), Some("build-box".into()))]
    );
}

#[test]
fn a_failed_host_change_retracts_the_old_host_and_cwd() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(7), "old-box");
    mock.fail_rerun_of(crate::TerminalId::new(7));
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds
        .insert(crate::TerminalId::new(7), PathBuf::from("/srv/on-old-box"));

    let result = pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(7)),
        RunCommand {
            command: PathBuf::from("step2"),
            hold_on_close: true,
            target: PaneTarget::Ssh {
                host: "new-box".to_owned(),
            },
            ..Default::default()
        },
    );

    assert!(result.is_err());
    assert!(pty.terminal_cwds.is_empty());
    let mut cwd_updates = Vec::new();
    let mut host_updates = Vec::new();
    for (instruction, _) in screen_rx.try_iter() {
        match instruction {
            ScreenInstruction::UpdatePaneCwd(id, cwd) => cwd_updates.push((id, cwd)),
            ScreenInstruction::UpdatePaneHost(id, host) => host_updates.push((id, host)),
            _ => {},
        }
    }
    assert_eq!(cwd_updates, vec![(TerminalId::new(7), None)]);
    assert_eq!(host_updates, vec![(TerminalId::new(7), None)]);
}

/// A cwd is a path on one machine. Handing a local pane's cwd to a pane that
/// runs elsewhere names a directory that need not exist there — and for a pane
/// that asked for a login shell it is worse than useless: an unset cwd is
/// precisely what lands it in the remote home directory, the way ssh does.
#[test]
fn a_remote_pane_does_not_inherit_a_local_panes_cwd() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds.insert(
        crate::TerminalId::new(3),
        PathBuf::from("/home/me/on-this-machine"),
    );

    let mut action = TerminalAction::RunCommand(RunCommand {
        remote_default_shell: true,
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    });
    pty.fill_cwd_from_pane_id(&mut action, &PaneId::Terminal(crate::TerminalId::new(3)));

    match action {
        TerminalAction::RunCommand(command) => assert_eq!(command.cwd, None),
        other => panic!("expected a RunCommand, got {other:?}"),
    }
}

/// A pane on the *same* machine is a different matter: its cwd is a path the new
/// pane can actually use, so opening a pane from a remote pane keeps landing in
/// that pane's directory.
#[test]
fn a_remote_pane_inherits_the_cwd_of_a_pane_on_its_own_machine() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(3), "build-box");
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds.insert(
        crate::TerminalId::new(3),
        PathBuf::from("/srv/on-the-far-machine"),
    );

    let mut action = TerminalAction::RunCommand(RunCommand {
        remote_default_shell: true,
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    });
    pty.fill_cwd_from_pane_id(&mut action, &PaneId::Terminal(crate::TerminalId::new(3)));

    match action {
        TerminalAction::RunCommand(command) => {
            assert_eq!(command.cwd, Some(PathBuf::from("/srv/on-the-far-machine")))
        },
        other => panic!("expected a RunCommand, got {other:?}"),
    }
}

/// The mirror image, and the one that keeps this from being a regression: a
/// local pane still inherits a local pane's cwd.
#[test]
fn a_local_pane_still_inherits_a_local_panes_cwd() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);
    pty.terminal_cwds.insert(
        crate::TerminalId::new(3),
        PathBuf::from("/home/me/on-this-machine"),
    );

    let mut action = TerminalAction::RunCommand(RunCommand {
        command: PathBuf::from("/bin/sh"),
        ..Default::default()
    });
    pty.fill_cwd_from_pane_id(&mut action, &PaneId::Terminal(crate::TerminalId::new(3)));

    match action {
        TerminalAction::RunCommand(command) => {
            assert_eq!(command.cwd, Some(PathBuf::from("/home/me/on-this-machine")))
        },
        other => panic!("expected a RunCommand, got {other:?}"),
    }
}

/// Closing a pane retracts it, or Screen would keep attributing a recycled
/// terminal id to a machine it has nothing to do with.
#[test]
fn closing_a_pane_retracts_its_host() {
    let mock = MockOsApi::new();
    mock.set_remote_host(crate::TerminalId::new(7), "build-box");
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);

    let _ = pty.close_pane(PaneId::Terminal(crate::TerminalId::new(7)));

    let hosts = collect_pane_host_instructions(&screen_rx);
    assert!(
        hosts.contains(&(crate::TerminalId::new(7), None)),
        "closing a pane should retract its host, got {hosts:?}"
    );
}

/// Which failures the pty thread can survive is decided here and nowhere else:
/// anything this does not recognise reaches `.fatal()` and takes the session —
/// every local pane in it included — down with the pane that could not start.
#[test]
fn a_pane_that_could_not_start_names_its_terminal_and_its_reason() {
    let not_found: anyhow::Error = YinzError::CommandNotFound {
        terminal_id: yinz_types::internal_ids::TerminalId::new(3),
        command: "htop --tree".to_owned(),
    }
    .into();
    let (terminal_id, message) =
        pane_start_failure(&not_found).expect("a missing command must stay survivable");
    assert_eq!(terminal_id, crate::TerminalId::new(3));
    assert!(
        message.contains("htop --tree") && message.contains("args"),
        "the pane should say what was missing, got: {message}"
    );

    let unreachable: anyhow::Error = YinzError::PaneStartFailed {
        terminal_id: yinz_types::internal_ids::TerminalId::new(4),
        message: "could not open a pane on build-box: the broker closed the connection".to_owned(),
    }
    .into();
    let (terminal_id, message) =
        pane_start_failure(&unreachable).expect("an unreachable host must not end the session");
    assert_eq!(terminal_id, crate::TerminalId::new(4));
    assert!(
        message.contains("build-box"),
        "the pane should name the machine, got: {message}"
    );

    // Context wrapping is what the error picks up on its way through
    // `spawn_terminal`, so the match has to survive it.
    let wrapped = unreachable.context("failed to apply run instruction");
    assert!(
        pane_start_failure(&wrapped).is_some(),
        "a wrapped failure is the same failure"
    );

    assert!(
        pane_start_failure(&anyhow!("the pty thread has no pane to blame this on")).is_none(),
        "an unrelated failure must stay fatal"
    );
}

/// The pane a warp test moves: enough bookkeeping for the release to have
/// something to take apart, and a reader task standing in for the real one so a
/// test can see whether it survived.
fn set_warpable_terminal(pty: &mut Pty, terminal_id: TerminalId) {
    pty.track_launch(terminal_id, &warp_test_command(terminal_id));
    pty.terminal_cmds.insert(
        terminal_id,
        vec![
            "/usr/bin/printf".to_owned(),
            format!("pane {terminal_id}"),
            "argument with spaces".to_owned(),
        ],
    );
    pty.terminal_cwds.insert(
        terminal_id,
        PathBuf::from(format!("/tmp/warp {terminal_id}")),
    );
    pty.id_to_child_pid
        .insert(terminal_id, ProcessId::new(100 + terminal_id.get()));
    pty.task_handles
        .insert(terminal_id, async_runtime().spawn(async {}));
}

fn drain_screen(rx: &ScreenReceiver) -> Vec<ScreenInstruction> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|(instruction, _)| instruction)
        .collect()
}

/// What a pane was told about itself, by terminal id.
fn pane_messages(instructions: &[ScreenInstruction]) -> HashMap<TerminalId, String> {
    instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::PtyBytes(terminal_id, bytes) => {
                Some((*terminal_id, String::from_utf8_lossy(bytes).to_string()))
            },
            _ => None,
        })
        .collect()
}

/// A deadline no test will reach, so a release under test is never cut short by
/// one. What the deadline *does* to a release is exercised on its own, by the
/// tests that pass one already in the past.
fn test_warp_deadline() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(30)
}

fn warp_targets() -> [PaneTarget; 3] {
    [
        PaneTarget::Local,
        PaneTarget::Ssh {
            host: "ssh://developer@build-box:2222".to_owned(),
        },
        PaneTarget::Bubblewrap {
            root: "/work/sandbox root".into(),
        },
    ]
}

#[test]
fn a_local_rerun_replaces_the_previous_launch_command() {
    for target in warp_targets() {
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
        pty.track_launch(
            TERMINAL_3,
            &RunCommand {
                target,
                remote_default_shell: true,
                ..warp_test_command(TERMINAL_3)
            },
        );

        let rerun = RunCommand {
            command: PathBuf::from("/usr/bin/true"),
            ..Default::default()
        };
        pty.rerun_command_in_pane(PaneId::Terminal(TERMINAL_3), rerun.clone())
            .unwrap();

        assert_eq!(warp_restart_command(&pty, TERMINAL_3), rerun);
    }
}

#[test]
fn closing_a_pane_forgets_its_launch_command() {
    for target in warp_targets() {
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
        pty.track_launch(
            TERMINAL_3,
            &RunCommand {
                target,
                ..Default::default()
            },
        );

        pty.close_pane(PaneId::Terminal(TERMINAL_3)).unwrap();

        assert!(pty.terminal_launch_commands.is_empty());
    }
}

fn warp_test_command(terminal_id: TerminalId) -> RunCommand {
    RunCommand {
        command: PathBuf::from("/usr/bin/printf"),
        args: vec![
            format!("pane {terminal_id}"),
            "argument with spaces".to_owned(),
        ],
        cwd: Some(PathBuf::from(format!("/tmp/launch {terminal_id}"))),
        ..Default::default()
    }
}

#[test]
fn warp_restart_uses_the_launch_cwd_until_one_is_reported() {
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    let launch = warp_test_command(TERMINAL_3);
    pty.track_launch(TERMINAL_3, &launch);

    assert_eq!(warp_restart_command(&pty, TERMINAL_3), launch);
}

#[test]
fn warp_restart_without_launch_metadata_uses_observed_argv() {
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    set_warpable_terminal(&mut pty, TERMINAL_3);
    pty.terminal_launch_commands.clear();

    assert_warp_restart_command(
        TERMINAL_3,
        &warp_restart_command(&pty, TERMINAL_3),
        &PaneTarget::Local,
    );
}

fn assert_warp_restart_command(terminal_id: TerminalId, command: &RunCommand, target: &PaneTarget) {
    assert_eq!(
        command,
        &RunCommand {
            cwd: Some(PathBuf::from(format!("/tmp/warp {terminal_id}"))),
            target: target.clone(),
            ..warp_test_command(terminal_id)
        }
    );
}

#[test]
fn a_successful_warp_release_preserves_restart_commands_after_metadata_cleanup() {
    let cases = warp_targets()
        .into_iter()
        .map(|target| (target, None))
        .chain(["-bash", "-zsh"].map(|shell| {
            (
                PaneTarget::Ssh {
                    host: "ssh://developer@build-box:2222".to_owned(),
                },
                Some(shell),
            )
        }));
    for (target, shell) in cases {
        for tab in [false, true] {
            let mock = MockOsApi::new();
            let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock);
            let terminal_id = TerminalId::new(3);
            set_warpable_terminal(&mut pty, terminal_id);
            let launch = RunCommand {
                target: target.clone(),
                remote_default_shell: shell.is_some(),
                hold_on_start: true,
                hold_on_close: true,
                ..warp_test_command(terminal_id)
            };
            pty.track_launch(terminal_id, &launch);
            if let Some(shell) = shell {
                pty.terminal_cmds
                    .insert(terminal_id, vec![shell.to_owned()]);
            }
            let released = if tab {
                release_tab_for_warp(&mut pty, vec![terminal_id], test_warp_deadline())
                    .remove(0)
                    .1
                    .unwrap()
            } else {
                release_pane_for_warp(
                    &mut pty,
                    terminal_id,
                    &"elsewhere".into(),
                    test_warp_deadline(),
                )
                .unwrap()
            };
            assert!(pty.terminal_cmds.is_empty());
            assert!(pty.terminal_cwds.is_empty());
            assert!(pty.terminal_launch_commands.is_empty());
            assert!(pty.id_to_child_pid.is_empty());
            assert!(pty.task_handles.is_empty());
            assert!(
                !drain_screen(&screen_rx)
                    .iter()
                    .any(|instruction| matches!(instruction, ScreenInstruction::HoldPane(..))),
                "successful release must not hold the pane"
            );

            // Screen can return this snapshot after the request expires and metadata is gone.
            strand_pane_after_warp(
                &pty,
                terminal_id,
                released.run_command,
                "the caller stopped waiting",
                Some(released.pane.recovery_command()),
            );
            let instructions = drain_screen(&screen_rx);
            let held: Vec<_> = instructions
                .iter()
                .filter_map(|instruction| match instruction {
                    ScreenInstruction::HoldPane(PaneId::Terminal(id), Some(2), command) => {
                        Some((*id, command))
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(held.len(), 1);
            assert_eq!(held[0].0, terminal_id);
            assert_eq!(
                held[0].1,
                &RunCommand {
                    cwd: Some(PathBuf::from(format!("/tmp/warp {terminal_id}"))),
                    hold_on_start: false,
                    hold_on_close: false,
                    ..launch
                }
            );
            assert!(
                pane_messages(&instructions)[&terminal_id].contains("yinz pty-host adopt host-3")
            );
            assert!(pty.terminal_cmds.is_empty());
            assert!(pty.terminal_cwds.is_empty());
            assert!(pty.terminal_launch_commands.is_empty());
        }
    }
}

#[test]
fn a_pane_that_cannot_be_warped_is_refused_before_its_reader_is_touched() {
    // The invariant the whole feature rests on. Aborting the reader closes this
    // server's dup of the pty master and there is no second copy to reopen, so a
    // refusal arriving after it would cost the user a working pane. Asked first,
    // it costs an error message.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    set_warpable_terminal(&mut pty, crate::TerminalId::new(3));
    mock.refuse_to_warp(
        crate::TerminalId::new(3),
        "pane 3 has no pty-host supervisor",
    );

    let error = format!(
        "{:#}",
        pty.release_terminal_for_warp(crate::TerminalId::new(3), test_warp_deadline())
            .expect_err("an unwarpable pane must be refused")
    );

    assert!(
        error.contains("no pty-host supervisor"),
        "the refusal should reach the caller intact, got: {error}"
    );
    assert!(
        mock.release_attempts().is_empty(),
        "nothing should have been released"
    );
    assert!(
        pty.task_handles.contains_key(&TerminalId::new(3)),
        "the pane's reader must still be running — this is the whole point of asking first"
    );
    assert!(
        pty.terminal_cmds.contains_key(&TerminalId::new(3)),
        "a refused pane keeps its bookkeeping"
    );
}

/// The pane is gone from the session, so nothing on its screen can say that some of what was typed
/// into it was dropped.
#[test]
fn a_release_that_discarded_input_notifies_the_session() {
    for whole_tab in [false, true] {
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
        let (busy, idle) = (crate::TerminalId::new(3), crate::TerminalId::new(4));
        mock.discarded_input
            .lock()
            .unwrap()
            .extend([(busy, 4096), (idle, 0)]);
        for id in [busy, idle] {
            set_warpable_terminal(&mut pty, id);
        }
        if whole_tab {
            let released = release_tab_for_warp(&mut pty, vec![busy, idle], test_warp_deadline());
            assert!(released.iter().all(|(_, result)| result.is_ok()));
        } else {
            for id in [busy, idle] {
                pty.release_terminal_for_warp(id, test_warp_deadline())
                    .unwrap();
            }
        }
        let notices: Vec<_> = screen_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::Notify(text, ..) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 1, "{notices:?}");
        for part in ["4096 bytes of input", "vim", "build-box"] {
            assert!(notices[0].contains(part), "{notices:?}");
        }
    }
}

#[test]
fn a_refused_pane_is_not_told_it_was_cut_loose() {
    // The other half of the same rule: a refusal costs the user an error and
    // nothing else, so the pane must not be held and must not have a failure
    // written into its scrollback.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
    set_warpable_terminal(&mut pty, crate::TerminalId::new(3));
    mock.refuse_to_warp(
        crate::TerminalId::new(3),
        "pane 3 has no pty-host supervisor",
    );

    let released = release_pane_for_warp(
        &mut pty,
        crate::TerminalId::new(3),
        &yinz_types::internal_ids::SessionName::new("elsewhere"),
        test_warp_deadline(),
    );

    assert!(released.is_err(), "the warp should have been refused");
    let instructions = drain_screen(&screen_rx);
    assert!(
        !instructions
            .iter()
            .any(|instruction| matches!(instruction, ScreenInstruction::HoldPane(..))),
        "a pane that was never released is still working and must not be held"
    );
    assert!(
        pane_messages(&instructions).is_empty(),
        "nothing happened to this pane, so nothing should be written into it"
    );
}

#[test]
fn a_release_that_fails_after_the_check_says_so_in_the_pane() {
    for target in warp_targets() {
        // The residual case: a supervisor that agrees to be asked and then does not
        // confirm. The pane cannot be put back, so the one thing left to get right
        // is that it stops looking alive.
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
        set_warpable_terminal(&mut pty, crate::TerminalId::new(3));
        pty.track_launch(
            TERMINAL_3,
            &RunCommand {
                target: target.clone(),
                ..warp_test_command(TERMINAL_3)
            },
        );
        mock.fail_the_release_of(crate::TerminalId::new(3));

        let released = release_pane_for_warp(
            &mut pty,
            crate::TerminalId::new(3),
            &yinz_types::internal_ids::SessionName::new("elsewhere"),
            test_warp_deadline(),
        );

        assert!(released.is_err(), "the release should have failed");
        let instructions = drain_screen(&screen_rx);
        let message = pane_messages(&instructions)
            .remove(&TerminalId::new(3))
            .expect("the pane should have been told what happened to it");
        assert!(
            message.contains("could not move this pane to 'elsewhere'"),
            "the pane's own account should name the session it was going to, got: {message}"
        );
        let command = instructions
            .iter()
            .find_map(|instruction| match instruction {
                ScreenInstruction::HoldPane(PaneId::Terminal(TERMINAL_3), Some(2), command) => {
                    Some(command)
                },
                _ => None,
            })
            .expect(
                "a pane with nothing on the other end must be held rather than left looking live",
            );
        assert_warp_restart_command(TERMINAL_3, command, &target);
        assert_eq!(
            pty.terminal_launch_commands
                .get(&TERMINAL_3)
                .map(|command| &command.target),
            Some(&target)
        );
    }
}

#[test]
fn a_tabs_panes_are_released_together_rather_than_one_after_another() {
    // Each remote broker must receive the request before the first one replies.
    // Serial release used to spend the tab's entire deadline on the first few panes.
    let terminal_ids = vec![
        TerminalId::new(1),
        TerminalId::new(2),
        TerminalId::new(3),
        TerminalId::new(4),
    ];
    let mut mock = MockOsApi::new();
    mock.release_group_size = terminal_ids.len();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    for terminal_id in &terminal_ids {
        set_warpable_terminal(&mut pty, *terminal_id);
    }

    let released = release_tab_for_warp(&mut pty, terminal_ids.clone(), test_warp_deadline());
    assert!(
        released.iter().all(|(_, result)| result.is_ok()),
        "every pane should have been released: {released:?}"
    );
    let mut attempts = mock.release_attempts();
    attempts.sort_unstable();
    assert_eq!(attempts, terminal_ids, "each pane must be released once");
}

#[test]
fn a_release_gets_what_is_left_of_the_callers_deadline_and_no_more() {
    // The budget used to be a constant with no relation to how long the caller
    // was actually prepared to wait, which is how a release could still be
    // running — and then hand a tab to nobody — after the caller had given up.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    for terminal_id in [1, 2] {
        set_warpable_terminal(&mut pty, crate::TerminalId::new(terminal_id));
    }
    let remaining = std::time::Duration::from_millis(400);

    release_tab_for_warp(
        &mut pty,
        vec![crate::TerminalId::new(1), TerminalId::new(2)],
        std::time::Instant::now() + remaining,
    );

    let budgets = mock.release_budgets();
    assert_eq!(budgets.len(), 2, "both panes were released");
    for budget in budgets {
        assert!(
            budget <= remaining,
            "a release may not be given longer than the caller will wait: {budget:?} > \
             {remaining:?}"
        );
    }
}

/// A deadline the caller has already reached. What a release does with one is
/// the whole question, so no sleeping is needed to ask it.
fn expired_warp_deadline() -> std::time::Instant {
    std::time::Instant::now() - std::time::Duration::from_secs(1)
}

#[test]
fn a_pane_whose_caller_has_already_given_up_is_refused_before_its_reader_is_touched() {
    // Screen sends a deadline that has already passed when the caller left it
    // nothing to spend, and the pty thread can dequeue late on its own. Either
    // way, that used to reach the backend as a budget of zero — *after* the
    // reader was aborted — so a remote pane's socket refused the bound and the
    // pane was stranded to answer a caller who was gone. Asked first, the pane
    // stays exactly as it was.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
    set_warpable_terminal(&mut pty, crate::TerminalId::new(3));

    let error = format!(
        "{:#}",
        pty.release_terminal_for_warp(crate::TerminalId::new(3), expired_warp_deadline())
            .expect_err("a release nobody is waiting for must be refused")
    );

    assert!(
        error.contains("stopped waiting"),
        "the refusal should say why, got: {error}"
    );
    assert!(
        mock.release_attempts().is_empty(),
        "nothing should have been released"
    );
    assert!(
        pty.task_handles.contains_key(&TerminalId::new(3)),
        "the pane's reader must still be running — refusing after the abort is what stranded it"
    );
    assert!(
        pane_messages(&drain_screen(&screen_rx)).is_empty(),
        "a pane that was never touched has nothing to tell the user"
    );
}

#[test]
fn a_tab_whose_caller_has_already_given_up_is_refused_while_it_is_still_whole() {
    // The tab-sized version, and the one with more at stake: a tab release
    // stops every reader before it asks any backend, so a zero budget found
    // afterwards stranded every pane in the tab at once.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
    for terminal_id in [1, 2] {
        set_warpable_terminal(&mut pty, crate::TerminalId::new(terminal_id));
    }

    let released = release_tab_for_warp(
        &mut pty,
        vec![crate::TerminalId::new(1), TerminalId::new(2)],
        expired_warp_deadline(),
    );

    assert_eq!(released.len(), 2, "every pane is answered");
    for (terminal_id, result) in &released {
        let error = result
            .as_ref()
            .expect_err("a release nobody is waiting for must be refused");
        assert!(
            error.contains("stopped waiting"),
            "pane {terminal_id}'s refusal should say why, got: {error}"
        );
        assert!(
            pty.task_handles.contains_key(terminal_id),
            "pane {terminal_id}'s reader must still be running"
        );
    }
    assert!(
        mock.release_attempts().is_empty(),
        "nothing should have been released"
    );
    assert!(
        pane_messages(&drain_screen(&screen_rx)).is_empty(),
        "panes that were never touched have nothing to tell the user"
    );
}

#[test]
fn one_unwarpable_pane_stops_a_whole_tab_being_released() {
    // Releasing panes one at a time and stopping at the first refusal would
    // answer "no" with the panes ahead of it already handed away and nothing to
    // give them back to.
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
    for terminal_id in [1, 2, 3] {
        set_warpable_terminal(&mut pty, crate::TerminalId::new(terminal_id));
    }
    mock.refuse_to_warp(
        crate::TerminalId::new(3),
        "pane 3 has no pty-host supervisor",
    );

    let released = release_tab_for_warp(
        &mut pty,
        vec![
            crate::TerminalId::new(1),
            crate::TerminalId::new(2),
            crate::TerminalId::new(3),
        ],
        test_warp_deadline(),
    );

    assert!(
        mock.release_attempts().is_empty(),
        "not one pane of a tab that cannot be moved should have been released, got: {:?}",
        mock.release_attempts()
    );
    assert_eq!(
        released.len(),
        3,
        "screen hears about every pane it asked about"
    );
    assert!(
        released.iter().all(|(_, result)| result.is_err()),
        "the whole tab is refused for the one pane that cannot go"
    );
    assert!(
        !drain_screen(&screen_rx)
            .iter()
            .any(|instruction| matches!(instruction, ScreenInstruction::HoldPane(..))),
        "a tab that was never released is still working and must not be held"
    );
}

/// A disconnected remote pane that waits for a key starts to reconnect when it is asked for. With
/// several of them, asking only up to the first refusal would need one attempt for each pane.
#[test]
fn every_pane_is_asked_whether_it_can_go_although_the_first_refuses() {
    use yinz_bus::migration::PtyRequest;
    let ids = [1, 2, 3].map(crate::TerminalId::new);
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    for id in ids {
        set_warpable_terminal(&mut pty, id);
        mock.refuse_to_warp(id, &format!("pane {id} is disconnected"));
    }
    let asked = || std::mem::take(&mut *mock.warp_checks.lock().unwrap());

    for (_, result) in release_tab_for_warp(&mut pty, ids.to_vec(), test_warp_deadline()) {
        let error = result.unwrap_err();
        assert!(error.contains("pane 1 is disconnected"), "{error}");
    }
    assert_eq!(asked(), ids);

    release_tab_with_held_for_warp(&mut pty, ids.to_vec(), HashMap::new(), test_warp_deadline());
    assert_eq!(asked(), ids);

    let (reply, received) = crossbeam::channel::bounded(1);
    pty.session_migration(PtyRequest::PrepareUpdate {
        inventory: empty_migration_inventory(),
        terminals: ids.to_vec(),
        held: HashMap::new(),
        reply,
    });
    let error = received.recv().unwrap().unwrap_err();
    assert!(
        error.contains("preflight terminal_1") && error.contains("pane 1 is disconnected"),
        "{error}"
    );
    assert_eq!(asked(), ids);
}

fn empty_migration_inventory() -> yinz_types::session_migration::SessionMigrationInventory {
    use yinz_types::session_migration::*;
    SessionMigrationInventory {
        format: SESSION_MIGRATION_FORMAT,
        session_name: yinz_types::internal_ids::SessionName::new("preparing"),
        instance_id: uuid::Uuid::new_v4().to_string(),
        tabs: vec![],
        clients: vec![],
        remote_hosts: vec![],
        global_last_active_tab: TabId::new(0),
        tab_group_preferences: vec![],
        paneless_plugins: vec![],
        display_size: None,
    }
}

#[test]
fn a_tab_release_that_fails_part_way_tells_every_pane_in_it() {
    for target in warp_targets() {
        // Pane 1 was handed over before pane 3 failed, so it is orphaned and pane 3
        // is severed. Neither has a process on the other end any more, and both have
        // to say so — including the one whose own release "worked".
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
        for terminal_id in [1, 3] {
            set_warpable_terminal(&mut pty, crate::TerminalId::new(terminal_id));
            pty.track_launch(
                TerminalId::new(terminal_id),
                &RunCommand {
                    target: target.clone(),
                    ..warp_test_command(TerminalId::new(terminal_id))
                },
            );
        }
        mock.fail_the_release_of(crate::TerminalId::new(3));

        release_tab_for_warp(
            &mut pty,
            vec![crate::TerminalId::new(1), TerminalId::new(3)],
            test_warp_deadline(),
        );

        let instructions = drain_screen(&screen_rx);
        let held: Vec<_> = instructions
            .iter()
            .filter_map(|instruction| match instruction {
                ScreenInstruction::HoldPane(PaneId::Terminal(id), Some(2), command) => {
                    Some((*id, command))
                },
                _ => None,
            })
            .collect();
        assert_eq!(held.len(), 2);
        for (id, command) in held {
            assert_warp_restart_command(id, command, &target);
        }
        assert!(!pty.terminal_cmds.contains_key(&TerminalId::new(1)));
        assert!(!pty.terminal_cwds.contains_key(&TerminalId::new(1)));
        assert!(!pty
            .terminal_launch_commands
            .contains_key(&TerminalId::new(1)));
        assert_eq!(
            pty.terminal_launch_commands
                .get(&TERMINAL_3)
                .map(|command| &command.target),
            Some(&target)
        );
        let messages = pane_messages(&instructions);
        let orphaned = messages
            .get(&TerminalId::new(1))
            .expect("the pane handed over before the failure must say so");
        assert!(
            orphaned.contains("had already been handed over")
                && orphaned.contains("yinz pty-host adopt host-1"),
            "an orphaned pane's only way back is the recovery command, got: {orphaned}"
        );
        assert!(
            messages
                .get(&TerminalId::new(3))
                .is_some_and(|message| message.contains("this tab could not be moved")),
            "the pane whose release failed must say so too, got: {messages:?}"
        );
    }
}

// A pane workflow's steps each carry their own context, and `rerun_command_in_pane` is where a
// step's context either survives to its `CommandPaneExited` or is clobbered by the pane's
// original one. The rule: an incoming `originating_plugin` wins and becomes the pane's record;
// the stored record is only a fallback for a command that carries none (a user's ENTER re-run).

fn step_origin(step: &str) -> yinz_types::data::OriginatingPlugin {
    yinz_types::data::OriginatingPlugin::new(
        yinz_types::internal_ids::PluginId::new(2),
        crate::ClientId::new(1),
        std::collections::BTreeMap::from([("__step".to_owned(), step.to_owned())]),
    )
}

fn collect_command_pane_rerun_steps(rx: &PluginReceiver) -> Vec<String> {
    let mut steps = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let PluginInstruction::Update(updates) = instruction {
            for (_, _, event) in updates {
                if let Event::CommandPaneReRun(_, context) = event {
                    steps.push(context.get("__step").cloned().unwrap_or_default());
                }
            }
        }
    }
    steps
}

#[test]
fn a_respawn_commands_own_context_wins_over_the_panes_original() {
    let mock = MockOsApi::new();
    let (mut pty, plugin_rx) = make_pty_with_plugin_receiver(mock.clone());
    pty.originating_plugins
        .insert(crate::TerminalId::new(1), step_origin("1"));

    let replacement = RunCommand {
        command: PathBuf::from("step2"),
        hold_on_close: true,
        originating_plugin: Some(step_origin("2")),
        ..Default::default()
    };
    pty.rerun_command_in_pane(PaneId::Terminal(crate::TerminalId::new(1)), replacement)
        .unwrap();

    let ran = mock.rerun_commands();
    assert_eq!(
        ran[0]
            .originating_plugin
            .as_ref()
            .and_then(|origin| origin.context.get("__step"))
            .map(String::as_str),
        Some("2"),
        "the spawned command keeps the context it came with"
    );
    assert_eq!(
        pty.originating_plugins
            .get(&TerminalId::new(1))
            .and_then(|origin| origin.context.get("__step"))
            .map(String::as_str),
        Some("2"),
        "the pane's record is updated, so later re-runs answer with the newest context"
    );
    assert_eq!(
        collect_command_pane_rerun_steps(&plugin_rx),
        vec!["2".to_owned()],
        "the re-run event names the step that is actually starting"
    );
}

#[test]
fn a_respawn_without_a_context_falls_back_to_the_panes_original() {
    let mock = MockOsApi::new();
    let (mut pty, plugin_rx) = make_pty_with_plugin_receiver(mock.clone());
    pty.originating_plugins
        .insert(crate::TerminalId::new(1), step_origin("1"));

    let same_command_again = RunCommand {
        command: PathBuf::from("step1"),
        hold_on_close: true,
        ..Default::default()
    };
    pty.rerun_command_in_pane(
        PaneId::Terminal(crate::TerminalId::new(1)),
        same_command_again,
    )
    .unwrap();

    assert_eq!(
        mock.rerun_commands()[0]
            .originating_plugin
            .as_ref()
            .and_then(|origin| origin.context.get("__step"))
            .map(String::as_str),
        Some("1"),
        "a command carrying no origin inherits the pane's stored one"
    );
    assert_eq!(
        collect_command_pane_rerun_steps(&plugin_rx),
        vec!["1".to_owned()]
    );
}

/// A layout whose second local pane fails to start: shared by the new-tab and
/// the override path, so the two can be held to the same cleanup.
fn failing_three_slot_layout() -> TiledPaneLayout {
    let local = || RunCommand {
        command: PathBuf::from("sh"),
        ..Default::default()
    };
    TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Command(local())),
                ..Default::default()
            },
            TiledPaneLayout {
                run: Some(Run::Command(RunCommand {
                    target: PaneTarget::ssh("build-box").unwrap(),
                    ..Default::default()
                })),
                ..Default::default()
            },
            TiledPaneLayout {
                run: Some(Run::Command(local())),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

/// Every event the plugins were sent, in order.
fn collect_plugin_events(rx: &PluginReceiver) -> Vec<Event> {
    let mut events = Vec::new();
    while let Ok((instruction, _)) = rx.try_recv() {
        if let PluginInstruction::Update(updates) = instruction {
            events.extend(updates.into_iter().map(|(_, _, event)| event));
        }
    }
    events
}

/// A pane spawned to take over another one, as `SpawnInPlaceTerminal` asks.
fn in_place_spawn() -> PendingPaneSpawn {
    PendingPaneSpawn {
        pane_title: None,
        client_or_tab_index: ClientTabIndexOrPaneId::ClientId(crate::ClientId::new(1)),
        completion_tx: None,
        placement: PanePlacement::InPlace {
            replaced: ReplacedPane::Close,
        },
    }
}

#[test]
fn originating_pane_replies_preserve_generation_on_open_rerun_exit_and_failure() {
    for generation in [None, Some(42)] {
        let (mut pty, plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
        let mut origin = step_origin("worker");
        origin.generation = generation;
        let command = RunCommand {
            hold_on_close: true,
            originating_plugin: Some(origin.clone()),
            ..Default::default()
        };
        let terminal = TerminalId::new(41);
        let pane = PaneId::Terminal(terminal);
        pty.announce_pane_opened(terminal, &TerminalAction::RunCommand(command.clone()))
            .unwrap();
        // A user rerun with no new origin inherits the complete stored identity.
        let (pty_tx, pty_rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        pty.request_rerun(pane, RunCommand::default(), None)
            .unwrap();
        place_launches(&mut pty);
        let (pending, spawned) = resolved_rerun(&pty_rx);
        assert_eq!(pending.run_command.originating_plugin, Some(origin.clone()));
        pty.handle_rerun_spawned(pending, spawned).unwrap();
        let callback = terminal_quit_callback(
            pty.bus.senders.clone(),
            &TerminalAction::RunCommand(command.clone()),
        );
        callback(pane, Some(0), command.clone());
        pty.report_command_failure(terminal, "missing".into(), command.clone())
            .unwrap();
        finish_command_rerun(
            &mut pty,
            pane,
            command,
            Err(YinzError::CommandNotFound {
                terminal_id: terminal,
                command: "missing".into(),
            }
            .into()),
            None,
        )
        .unwrap();
        let payload = OpenFilePayload::new(PathBuf::from("notes.md"), None, None)
            .with_originating_plugin(origin.clone());
        pty.announce_pane_opened(terminal, &TerminalAction::OpenFile(payload.clone()))
            .unwrap();
        terminal_quit_callback(pty.bus.senders.clone(), &TerminalAction::OpenFile(payload))(
            pane,
            Some(1),
            RunCommand::default(),
        );
        let expected = [
            Event::CommandPaneOpened(terminal, origin.context.clone()),
            Event::CommandPaneReRun(terminal, origin.context.clone()),
            Event::CommandPaneExited(terminal, Some(0), origin.context.clone()),
            Event::CommandPaneExited(terminal, Some(2), origin.context.clone()),
            Event::CommandPaneExited(terminal, Some(2), origin.context.clone()),
            Event::EditPaneOpened(terminal, origin.context.clone()),
            Event::EditPaneExited(terminal, Some(1), origin.context.clone()),
        ];
        for expected in expected {
            let (instruction, _) = plugin_rx.try_recv().unwrap();
            match (generation, instruction) {
                (
                    Some(generation),
                    PluginInstruction::PluginEvent(plugin, client, actual_generation, event),
                ) => {
                    assert_eq!(
                        (plugin, client, actual_generation),
                        (origin.plugin_id, origin.client_id, generation)
                    );
                    assert_eq!(event, expected);
                },
                (None, PluginInstruction::Update(updates)) => assert_eq!(
                    updates,
                    vec![(Some(origin.plugin_id), Some(origin.client_id), expected)]
                ),
                (_, other) => panic!("unexpected pane reply: {other:?}"),
            }
        }
        assert!(plugin_rx.try_recv().is_err());
    }
}

fn start_in_place(pty: &mut Pty, action: TerminalAction, plugin_rx: &PluginReceiver) {
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    pty.spawn_pane(Some(action), in_place_spawn()).unwrap();
    place_launches(pty);
    let (pending, spawned) = resolved_terminal(&rx);
    // Local open events belong to successful worker completion, never placement.
    assert!(collect_plugin_events(plugin_rx).is_empty());
    pty.handle_terminal_spawned(pending, spawned).unwrap();
}

#[test]
fn an_in_place_command_pane_tells_its_plugin_it_opened() {
    let (mut pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    let command = RunCommand {
        command: PathBuf::from("htop"),
        originating_plugin: Some(step_origin("x")),
        ..Default::default()
    };
    start_in_place(&mut pty, TerminalAction::RunCommand(command), &plugin_rx);
    let events = collect_plugin_events(&plugin_rx);
    assert!(
        matches!(
            &events[..],
            [Event::CommandPaneOpened(id, context)]
                if *id == TerminalId::new(0) && context.get("__step").map(String::as_str) == Some("x")
        ),
        "the plugin that asked for the pane is told it opened, got: {events:?}"
    );
    assert_eq!(
        pty.originating_plugins
            .get(&TerminalId::new(0))
            .and_then(|plugin| plugin.context.get("__step").cloned()),
        Some("x".to_owned()),
        "the pane is registered as the plugin's, so a rerun keeps its context"
    );
    let screen = drain_screen(&screen_rx);
    assert!(
        matches!(
            &screen[..],
            [ScreenInstruction::ReplacePane(request), ..]
                if request.new_pane_id == PaneId::Terminal(TerminalId::new(0))
                    && matches!(&request.invoked_with, Some(Run::Command(command)) if command.command == Path::new("htop"))
                    && request.hold_for_command.is_none()
                    && matches!(request.replaced, ReplacedPane::Close)
        ),
        "the pane takes over the one it was asked to, got: {screen:?}"
    );
}

#[test]
fn an_in_place_edit_pane_tells_its_plugin_it_opened() {
    let (mut pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    let payload = OpenFilePayload::new(PathBuf::from("notes.md"), Some(5), None)
        .with_originating_plugin(step_origin("e"));
    start_in_place(&mut pty, TerminalAction::OpenFile(payload), &plugin_rx);
    assert!(matches!(
        &drain_screen(&screen_rx)[..],
        [ScreenInstruction::ReplacePane(request), ..]
            if matches!(&request.invoked_with, Some(Run::EditFile(path, Some(5), None)) if path == Path::new("notes.md"))
    ));
    let events = collect_plugin_events(&plugin_rx);
    assert!(
        matches!(
            &events[..],
            [Event::EditPaneOpened(id, context)]
                if *id == TerminalId::new(0) && context.get("__step").map(String::as_str) == Some("e")
        ),
        "the plugin that asked for the editor is told it opened, got: {events:?}"
    );
    assert!(
        pty.originating_plugins.is_empty(),
        "an edit pane is not a command pane to rerun"
    );
}

#[test]
fn in_place_failure_reports_a_held_command_or_closes_the_pane() {
    let id = TerminalId::new(0);
    for hold_on_close in [true, false] {
        let os = MockOsApi::new();
        os.fail_rerun_of(id);
        let (mut pty, plugin_rx, screen_rx) = make_pty_with_screen_receiver(os);
        let command = RunCommand {
            command: "htop".into(),
            hold_on_close,
            originating_plugin: Some(step_origin("x")),
            ..Default::default()
        };
        start_in_place(&mut pty, TerminalAction::RunCommand(command), &plugin_rx);
        let screen = drain_screen(&screen_rx);
        assert!(
            matches!(screen.first(), Some(ScreenInstruction::ReplacePane(request))
            if request.new_pane_id == PaneId::Terminal(id) && request.hold_for_command.is_none())
        );
        let events = collect_plugin_events(&plugin_rx);
        if hold_on_close {
            assert!(screen.iter().any(
                |event| matches!(event, ScreenInstruction::PtyBytes(reason_for, bytes)
                if *reason_for == id && String::from_utf8_lossy(bytes).contains("htop"))
            ));
            assert!(screen.iter().any(|event| matches!(event, ScreenInstruction::HoldPane(PaneId::Terminal(held), Some(2), _) if *held == id)));
            assert!(
                matches!(&events[..], [Event::CommandPaneExited(exited, Some(2), _)] if *exited == id)
            );
        } else {
            assert!(events.is_empty());
            assert!(screen.iter().any(|event| matches!(event, ScreenInstruction::ClosePane(PaneId::Terminal(closed), ..) if *closed == id)));
            assert!(!screen.iter().any(|event| matches!(
                event,
                ScreenInstruction::PtyBytes(..) | ScreenInstruction::HoldPane(..)
            )));
        }
    }
}

#[test]
fn a_layout_marks_all_adopted_terminals_even_without_agent_records() {
    for state in ["live", "held", "exited"] {
        let os_api = MockOsApi::new();
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api.clone());
        let command = |name: &str| RunCommand {
            command: PathBuf::from(name),
            args: vec!["--resume".into()],
            cwd: Some(PathBuf::from("/work")),
            hold_on_close: true,
            ..Default::default()
        };
        let tiled_command = command("codex");
        let floating_command = command("claude");
        let adopted = |terminal_id, cmd: RunCommand| AdoptedTabTerminal {
            agent_input: None,
            terminal_id,
            held: (state == "held").then(|| yinz_types::data::HeldTerminal {
                launch_settings: Default::default(),
                command: cmd.clone(),
                first_run: true,
                exit_status: None,
                app: None,
            }),
            cmd,
            agent: None,
            child_exit_status: (state == "exited").then_some(Some(0)),
            replay: b"replayed screen".to_vec(),
            caption: None,
        };
        pty.adopted_tabs.insert(
            "incoming".into(),
            (
                vec![adopted(TERMINAL_3, tiled_command.clone())],
                vec![adopted(TERMINAL_41, floating_command.clone())],
            ),
        );

        pty.spawn_terminals_for_layout(
            None,
            TiledPaneLayout::default(),
            vec![FloatingPaneLayout::default()],
            Some(TerminalAction::RunCommand(RunCommand::default())),
            HashMap::new(),
            None,
            TabId::new(7),
            false,
            true,
            CLIENT_1,
            Some(layout_reservation(&Arc::new(()), Some("incoming"))),
        )
        .unwrap();

        let instructions = drain_screen(&screen_rx);
        if state == "live" {
            assert!(matches!(
                instructions.as_slice(),
                [
                    ScreenInstruction::ApplyLayout(..),
                    ScreenInstruction::PtyBytes(TERMINAL_3, _),
                    ScreenInstruction::WarpReplayFinished(TERMINAL_3),
                    ScreenInstruction::RequestPaneRedraw(TERMINAL_3),
                    ScreenInstruction::PtyBytes(TERMINAL_41, _),
                    ScreenInstruction::WarpReplayFinished(TERMINAL_41),
                    ScreenInstruction::RequestPaneRedraw(TERMINAL_41),
                ]
            ));
        } else {
            assert!(!instructions
                .iter()
                .any(|instruction| matches!(instruction, ScreenInstruction::RequestPaneRedraw(_))));
        }
        for terminal_id in [TERMINAL_3, TERMINAL_41] {
            assert!(instructions.windows(2).any(|pair| matches!(
                pair,
                [ScreenInstruction::PtyBytes(replayed, _), ScreenInstruction::WarpReplayFinished(finished)]
                    if *replayed == terminal_id && *finished == terminal_id
            )), "{state} pane must finish replay after its bytes");
        }
        let (tiled, floating, adopted) = instructions
            .into_iter()
            .find_map(|instruction| match instruction {
                ScreenInstruction::ApplyLayout(request) => {
                    let ApplyLayoutRequest {
                        new_pane_pids: tiled,
                        new_floating_pane_pids: floating,
                        adopted_terminals: adopted,
                        ..
                    } = *request;
                    Some((tiled, floating, adopted))
                },
                _ => None,
            })
            .expect("adopted terminals are handed to Screen");
        assert_eq!(
            tiled,
            vec![(TERMINAL_3, (state != "live").then(|| tiled_command.clone()))]
        );
        assert_eq!(
            floating,
            vec![(
                TERMINAL_41,
                (state != "live").then(|| floating_command.clone())
            )]
        );
        assert_eq!(
            adopted,
            vec![
                (TERMINAL_3, tiled_command, None),
                (TERMINAL_41, floating_command, None),
            ]
        );
        assert!(os_api.cleared_terminal_ids.lock().unwrap().is_empty());
    }
}

/// The two layout paths spawn the same panes for the same layout.
#[test]
fn a_layout_override_places_the_same_panes_as_a_new_tab() {
    let local = || RunCommand {
        command: PathBuf::from("sh"),
        ..Default::default()
    };
    let held = || RunCommand {
        command: PathBuf::from("make"),
        hold_on_start: true,
        ..Default::default()
    };
    let layout = || TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Command(local())),
                ..Default::default()
            },
            TiledPaneLayout {
                run: Some(Run::Command(held())),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let floating = || {
        vec![FloatingPaneLayout {
            run: Some(Run::Command(local())),
            ..Default::default()
        }]
    };
    let default_shell = Some(TerminalAction::RunCommand(RunCommand::default()));

    let os_api = MockOsApi::new();
    *os_api.reservations_to_allow.lock().unwrap() = 2;
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    pty.spawn_terminals_for_layout(
        None,
        layout(),
        floating(),
        default_shell.clone(),
        HashMap::new(),
        None,
        TabId::new(0),
        false,
        true,
        crate::ClientId::new(1),
        None,
    )
    .unwrap();
    let new_tab = drain_screen(&screen_rx)
        .into_iter()
        .find_map(|instruction| match instruction {
            ScreenInstruction::ApplyLayout(request) => {
                let ApplyLayoutRequest {
                    new_pane_pids: tiled,
                    new_floating_pane_pids: floating,
                    ..
                } = *request;
                Some((tiled, floating))
            },
            _ => None,
        })
        .expect("a new tab is applied");
    let new_tab_cleared = os_api.cleared_terminal_ids.lock().unwrap().clone();
    let new_tab_readers = pty.task_handles.len();

    let os_api = MockOsApi::new();
    *os_api.reservations_to_allow.lock().unwrap() = 2;
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (tab_result, deferred) = pty
        .spawn_terminals_for_layout_override(
            None,
            layout(),
            floating(),
            default_shell,
            HashMap::new(),
            TabId::new(0),
            None,
            crate::ClientId::new(1),
            None,
            None,
        )
        .unwrap();

    assert_eq!(
        (
            tab_result.new_terminal_pids,
            tab_result.new_floating_pane_pids
        ),
        new_tab,
        "the override places exactly what a new tab would"
    );
    assert_eq!(
        new_tab.0[1]
            .1
            .as_ref()
            .map(|command| command.command.clone()),
        Some(PathBuf::from("make")),
        "the held slot carries its command"
    );
    assert_eq!(deferred.len(), 2);
    assert_eq!(
        *os_api.cleared_terminal_ids.lock().unwrap(),
        new_tab_cleared
    );
    assert_eq!(pty.task_handles.len(), new_tab_readers);
}

/// The two layout paths give up on a failing layout the same way.
#[test]
fn a_layout_override_and_a_new_tab_abandon_the_same_panes() {
    let run = |override_layout: bool| {
        let os_api = MockOsApi::new();
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
        let (pty_tx, _pty_rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        *os_api.reservations_to_allow.lock().unwrap() = 1;
        *os_api.fail_reservations.lock().unwrap() = true;
        let default_shell = Some(TerminalAction::RunCommand(RunCommand::default()));
        let failed = if override_layout {
            pty.spawn_terminals_for_layout_override(
                None,
                failing_three_slot_layout(),
                vec![],
                default_shell,
                HashMap::new(),
                TabId::new(0),
                None,
                crate::ClientId::new(1),
                None,
                None,
            )
            .is_err()
        } else {
            pty.spawn_terminals_for_layout(
                None,
                failing_three_slot_layout(),
                vec![],
                default_shell,
                HashMap::new(),
                None,
                TabId::new(0),
                false,
                true,
                crate::ClientId::new(1),
                None,
            )
            .is_err()
        };
        assert!(failed, "the local failure is reported on both paths");
        let mut cleared = os_api.cleared_terminal_ids.lock().unwrap().clone();
        cleared.sort_unstable();
        (cleared, os_api.local_signals())
    };
    let new_tab = run(false);
    let override_layout = run(true);
    assert_eq!(new_tab, override_layout);
    assert_eq!(new_tab.0, vec![TerminalId::new(0)]);
}

#[test]
fn warp_held_release_drains_final_output_before_acknowledging() {
    for batch in [false, true] {
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(mock.clone());
        let live = TerminalId::new(3);
        let held_id = TerminalId::new(8);
        set_warpable_terminal(&mut pty, live);
        let held = yinz_types::data::HeldTerminal {
            launch_settings: Default::default(),
            command: RunCommand::default(),
            first_run: false,
            exit_status: Some(0),
            app: None,
        };
        let (ready_tx, ready_rx) = crossbeam::channel::bounded(1);
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let senders = pty.bus.senders.clone();
        let reader = async_runtime().spawn(async move {
            ready_tx.send(()).unwrap();
            finish_rx.await.unwrap();
            senders
                .send_to_screen(ScreenInstruction::PtyBytes(
                    held_id,
                    b"final output".to_vec(),
                ))
                .unwrap();
        });
        let reader_abort = reader.abort_handle();
        pty.task_handles.insert(held_id, reader);
        ready_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();

        let (to_pty, pty_rx) = channels::unbounded();
        let to_pty = SenderWithContext::new(to_pty);
        let mut bus = Bus::new(
            vec![pty_rx],
            None,
            None,
            None,
            None,
            None,
            None,
            pty.bus.os_input.take(),
        );
        bus.senders = pty.bus.senders.clone();
        pty.bus = bus;
        let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()).unwrap());
        let request = |deadline| {
            if batch {
                PtyInstruction::ReleaseTerminalsForWarp {
                    tab_index: TabId::new(0),
                    terminal_ids: vec![live, held_id],
                    held: HashMap::from([(held_id, held.clone())]),
                    deadline,
                }
            } else {
                PtyInstruction::ReleaseTerminalForWarp {
                    terminal_id: held_id,
                    held: Some(held.clone()),
                    to_session: "elsewhere".into(),
                    placement: yinz_types::data::WarpPlacement::FocusedTab,
                    client_id: CLIENT_1,
                    deadline,
                }
            }
        };
        // Keep the reader gated through two attempts. A second refusal proves the
        // first timeout retained its handle rather than detaching the unfinished task.
        for _ in 0..2 {
            to_pty
                .send(request(Instant::now() + Duration::from_secs(1)))
                .unwrap();
            let (reply, _) = screen_rx
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            let results = match reply {
                ScreenInstruction::PaneReleasedForWarp { released, .. } => {
                    vec![(held_id, released)]
                },
                ScreenInstruction::TabReleasedForWarp { released, .. } => released,
                other => panic!("unexpected instruction: {other:?}"),
            };
            assert!(results
                .iter()
                .all(|(_, r)| r.as_ref().unwrap_err().contains("output is still draining")));
            assert!(
                !reader_abort.is_finished(),
                "timeout must not abort the reader"
            );
            assert!(
                mock.release_attempts().is_empty(),
                "live peers must remain attached"
            );
        }
        to_pty.send(request(test_warp_deadline())).unwrap();
        finish_tx.send(()).unwrap();
        let (bytes, _) = screen_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert!(matches!(bytes, ScreenInstruction::PtyBytes(id, bytes)
            if id == held_id && bytes == b"final output"));
        let reply = loop {
            let (instruction, _) = screen_rx
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            if !matches!(
                instruction,
                ScreenInstruction::UpdatePaneHost(..) | ScreenInstruction::UpdatePaneCwd(..)
            ) {
                break instruction;
            }
        };
        match reply {
            ScreenInstruction::PaneReleasedForWarp { released, .. } => assert!(released.is_ok()),
            ScreenInstruction::TabReleasedForWarp { released, .. } => {
                assert!(released.iter().all(|(_, r)| r.is_ok()));
            },
            other => panic!("unexpected instruction: {other:?}"),
        }
        assert!(reader_abort.is_finished());
        assert_eq!(
            mock.release_attempts(),
            if batch { vec![live] } else { vec![] }
        );
        to_pty.send(PtyInstruction::Exit).unwrap();
        thread.join().unwrap();
    }
}

#[test]
fn warp_held_reader_joins_remove_completed_handles_and_refuse_failed_tasks() {
    for failure in ["none", "cancelled", "panicked"] {
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
        let held_id = TerminalId::new(8);
        let reader = async_runtime().spawn(async move {
            match failure {
                "cancelled" => std::future::pending::<()>().await,
                "panicked" => panic!("injected reader failure"),
                _ => {},
            }
        });
        if failure == "cancelled" {
            reader.abort();
        }
        pty.task_handles.insert(held_id, reader);
        let result = pty.drain_held_reader_for_warp(held_id, test_warp_deadline());
        if failure == "none" {
            result.unwrap();
            pty.drain_held_reader_for_warp(held_id, test_warp_deadline())
                .unwrap();
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("output reader failed"));
        }
        assert!(!pty.task_handles.contains_key(&held_id));
        assert!(mock.release_attempts().is_empty());
    }
}

#[test]
fn warp_revalidates_pending_restarts_before_releasing_any_pane() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    let live = TerminalId::new(3);
    let held_id = TerminalId::new(8);
    set_warpable_terminal(&mut pty, live);
    pty.reruns.insert(
        held_id,
        RerunState {
            generation: 1,
            queued: VecDeque::new(),
        },
    );
    let held = yinz_types::data::HeldTerminal {
        launch_settings: Default::default(),
        command: RunCommand::default(),
        first_run: true,
        exit_status: None,
        app: None,
    };
    let released = release_tab_with_held_for_warp(
        &mut pty,
        vec![live, held_id],
        HashMap::from([(held_id, held)]),
        test_warp_deadline(),
    );
    assert!(released.iter().all(|(_, result)| result
        .as_ref()
        .unwrap_err()
        .contains("terminal_8 is restarting")));
    assert!(mock.release_attempts().is_empty());
    assert!(pty.task_handles.contains_key(&live));
}

#[test]
fn launch_transaction_warp_refuses_unfinished_reservations_before_releasing_any_pane() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::launch::LaunchReason;

    for held in [false, true] {
        for revoked in [false, true] {
            let mock = MockOsApi::new();
            let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
            let peer = TerminalId::new(3);
            let reserved = TerminalId::new(8);
            set_warpable_terminal(&mut pty, peer);
            set_warpable_terminal(&mut pty, reserved);
            let gate = Arc::new(LaunchGate::new("pending-checkout".into(), false));
            gate.allocated(reserved);
            if revoked {
                gate.revoke(LaunchReason::PlacementRevoked);
            }
            pty.bus
                .senders
                .launches
                .gates
                .lock()
                .unwrap()
                .insert(reserved, gate.clone());
            // Checkout preparation has not queued a PTY worker or rerun yet.
            assert!(pty.pending_terminal_spawns.is_empty());
            assert!(pty.reruns.is_empty());
            let held_panes = if held {
                HashMap::from([(
                    reserved,
                    yinz_types::data::HeldTerminal {
                        launch_settings: Default::default(),
                        command: RunCommand::default(),
                        first_run: true,
                        exit_status: None,
                        app: None,
                    },
                )])
            } else {
                HashMap::new()
            };
            let single_error = if held {
                pty.drain_held_reader_for_warp(reserved, test_warp_deadline())
                    .unwrap_err()
            } else {
                pty.release_terminal_for_warp(reserved, test_warp_deadline())
                    .unwrap_err()
            };
            assert!(format!("{single_error:#}").contains("unfinished managed launch"));
            let released = release_tab_with_held_for_warp(
                &mut pty,
                vec![peer, reserved],
                held_panes,
                test_warp_deadline(),
            );
            assert_eq!(released.len(), 2);
            assert!(released.iter().all(|(_, result)| result
                .as_ref()
                .unwrap_err()
                .contains("unfinished managed launch")));
            assert!(mock.release_attempts().is_empty());
            assert!(pty.task_handles.contains_key(&peer));
            assert!(pty.task_handles.contains_key(&reserved));
            assert!(
                !gate.snapshot().claimed,
                "transfer must not consume the permit"
            );
            assert!(!gate.snapshot().finished);
        }
    }
}

#[test]
fn launch_transaction_warp_allows_finished_reservations_and_ordinary_held_panes() {
    use yinz_bus::agent_launch::LaunchGate;

    for managed in [false, true] {
        let mock = MockOsApi::new();
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
        let live = TerminalId::new(3);
        let held = TerminalId::new(8);
        set_warpable_terminal(&mut pty, live);
        set_warpable_terminal(&mut pty, held);
        if managed {
            for id in [live, held] {
                let gate = Arc::new(LaunchGate::new(format!("finished-{id}"), false));
                gate.allocated(id);
                gate.running();
                gate.registered();
                assert!(gate.handoff());
                pty.bus
                    .senders
                    .launches
                    .gates
                    .lock()
                    .unwrap()
                    .insert(id, gate);
            }
        }
        let released = release_tab_with_held_for_warp(
            &mut pty,
            vec![live, held],
            HashMap::from([(
                held,
                yinz_types::data::HeldTerminal {
                    launch_settings: Default::default(),
                    command: RunCommand::default(),
                    first_run: false,
                    exit_status: Some(0),
                    app: None,
                },
            )]),
            test_warp_deadline(),
        );
        assert!(released.iter().all(|(_, result)| result.is_ok()));
        assert_eq!(mock.release_attempts(), vec![live]);
    }
}

#[test]
fn warp_adoption_failure_cleans_up_held_reservations() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    let held = yinz_types::data::HeldTerminal {
        launch_settings: Default::default(),
        command: RunCommand::default(),
        first_run: true,
        exit_status: None,
        app: None,
    };
    let payload = WarpedTab {
        tiled_panes: vec![
            WarpedPane {
                agent_tracking: None,
                agent_theme: None,
                held: Some(held.clone()),
                ..Default::default()
            },
            // An invalid handoff fails after the first reservation was acquired.
            WarpedPane {
                agent_tracking: None,
                agent_theme: None,
                held: Some(held),
                control_socket: "/invalid".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert!(pty.adopt_tab(&payload).is_err());
    assert_eq!(mock.cleared_terminal_ids.lock().unwrap().len(), 1);
    assert!(mock.release_attempts().is_empty());
    assert!(mock.rerun_commands().is_empty());
}

fn pending_control_agent(completion: NotificationEnd) -> PendingPaneSpawn {
    PendingPaneSpawn {
        pane_title: None,
        client_or_tab_index: ClientTabIndexOrPaneId::TabIndexNoFocus(TabId::new(7)),
        completion_tx: Some(completion),
        placement: PanePlacement::New {
            new_pane_placement: NewPanePlacement::default(),
            start_suppressed: false,
            set_blocking: false,
        },
    }
}

#[test]
fn direct_agent_startup_places_before_execution_and_waits_for_the_process() {
    for cancel in [false, true] {
        let mut os_api = MockOsApi::new();
        os_api.spawn_started = Arc::new(Barrier::new(2));
        os_api.spawn_release = Arc::new(Barrier::new(2));
        let (mut pty, _, screen) = make_pty_with_screen_receiver(os_api.clone());
        let (pty_tx, pty_rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let command = ssh_command();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.wait_for_agent_start = true;
        pty.spawn_pane(
            Some(TerminalAction::RunCommand(command)),
            pending_control_agent(completion),
        )
        .unwrap();
        os_api.spawn_started.wait();
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(screen.try_iter().any(|(instruction, _)| {
            if let ScreenInstruction::NewPane(request) = instruction
                && let Some(mut completion) = request.completion_tx
            {
                if !cancel {
                    completion.complete_pane_placement(TabId::new(7));
                }
                true
            } else {
                false
            }
        }));
        if cancel {
            pty.close_pane(PaneId::Terminal(TerminalId::new(0)))
                .unwrap();
        } else {
            place_launches(&mut pty);
        }
        os_api.spawn_release.wait();
        let (pending, spawned) = resolved_terminal(&pty_rx);
        pty.handle_terminal_spawned(pending, spawned).unwrap();
        let result = rx.blocking_recv().unwrap();
        assert_eq!(result.error_message.is_some(), cancel);
        assert_eq!(result.affected_tab_id, (!cancel).then_some(TabId::new(7)));
        assert!(pty.pending_start_completions.is_empty());
        assert_eq!(os_api.resolved_spawns.lock().unwrap().is_empty(), cancel);
    }
}

#[test]
fn closing_a_new_remote_pane_while_it_connects_tears_down_the_late_transport() {
    let mut os_api = MockOsApi::new();
    os_api.transport_started = Arc::new(Barrier::new(2));
    os_api.transport_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));

    pty.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
        generation: 0,
        terminal_id: crate::TerminalId::new(41),
        terminal_action: TerminalAction::RunCommand(ssh_command()),
    }))
    .unwrap();
    place_launches(&mut pty);
    os_api.transport_started.wait();
    pty.close_pane(PaneId::Terminal(crate::TerminalId::new(41)))
        .unwrap();
    let closed_at = os_api.cleared_terminal_ids.lock().unwrap().len();
    os_api.transport_release.wait();

    let (instruction, _) = pty_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    let PtyInstruction::SpawnResolved(PendingSpawn::Terminal(pending, spawned)) = instruction
    else {
        panic!("expected a resolved remote pane")
    };
    pty.handle_terminal_spawned(pending, spawned).unwrap();

    assert_eq!(
        os_api.cleared_terminal_ids.lock().unwrap()[closed_at..],
        [TerminalId::new(41)]
    );
}

#[test]
fn a_remote_spawn_after_the_pty_exits_clears_its_terminal_id() {
    let mut os_api = MockOsApi::new();
    os_api.transport_started = Arc::new(Barrier::new(2));
    os_api.transport_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let shutdown = Shutdown::default();
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(shutdown.sender(pty_tx));

    pty.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
        generation: 0,
        terminal_id: TERMINAL_41,
        terminal_action: TerminalAction::RunCommand(ssh_command()),
    }))
    .unwrap();
    place_launches(&mut pty);
    os_api.transport_started.wait();
    // The worker must observe the failed handback and clean up the transport itself.
    shutdown.begin();
    drop(pty_rx);
    os_api.transport_release.wait();
    pty.spawn_workers.pop().unwrap().join().unwrap();

    assert_eq!(*os_api.resolved_spawns.lock().unwrap(), [TERMINAL_41]);
    assert_eq!(*os_api.cleared_terminal_ids.lock().unwrap(), [TERMINAL_41]);
}

#[test]
fn a_ssh_rerun_does_not_block_the_pty_during_transport() {
    let mut os_api = MockOsApi::new();
    os_api.spawn_started = Arc::new(Barrier::new(2));
    os_api.spawn_release = Arc::new(Barrier::new(2));
    os_api.transport_started = Arc::new(Barrier::new(2));
    os_api.transport_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));

    pty.request_rerun(
        PaneId::Terminal(crate::TerminalId::new(41)),
        ssh_command(),
        None,
    )
    .unwrap();
    place_launches(&mut pty);
    os_api.spawn_started.wait();
    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(7)))
        .is_ok());
    os_api.spawn_release.wait();
    place_launches(&mut pty);
    os_api.transport_started.wait();
    assert!(pty
        .close_pane(PaneId::Terminal(crate::TerminalId::new(7)))
        .is_ok());
    assert!(pty_rx.try_recv().is_err());
    os_api.transport_release.wait();

    let (pending, spawned) = resolved_rerun(&pty_rx);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    assert!(!pty.reruns.contains_key(&TerminalId::new(41)));
    assert_eq!(
        *os_api.resolved_spawns.lock().unwrap(),
        vec![TerminalId::new(41)]
    );
}

#[test]
fn a_failing_layout_pane_clears_its_reserved_remote_panes() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api.clone());
    let (pty_tx, _pty_rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let local = RunCommand {
        command: PathBuf::from("sh"),
        ..Default::default()
    };
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Command(ssh_command())),
                ..Default::default()
            },
            TiledPaneLayout {
                run: Some(Run::Command(local)),
                ..Default::default()
            },
            TiledPaneLayout {
                run: Some(Run::Command(ssh_command())),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    *os_api.reservations_to_allow.lock().unwrap() = 1;
    *os_api.fail_reservations.lock().unwrap() = true;

    let result = pty.spawn_terminals_for_layout(
        None,
        layout,
        vec![],
        Some(TerminalAction::RunCommand(RunCommand::default())),
        HashMap::new(),
        None,
        TabId::new(0),
        false,
        true,
        crate::ClientId::new(1),
        None,
    );

    assert!(result.is_err(), "the local failure is still reported");
    assert_eq!(
        *os_api.cleared_terminal_ids.lock().unwrap(),
        vec![TerminalId::new(0)],
        "the reservation made before the local failure is released"
    );
    assert!(pty.task_handles.is_empty());
}

fn ssh_command() -> RunCommand {
    RunCommand {
        command: PathBuf::from("claude"),
        target: PaneTarget::ssh("build-box").unwrap(),
        ..Default::default()
    }
}

#[test]
fn a_departed_client_is_focused_on_no_pane() {
    let (mut pty, _plugin_rx) = make_pty_with_plugin_receiver(MockOsApi::new());
    let pane = PaneId::Terminal(TerminalId::new(7));
    let (departed, attached) = (ClientId::new(1), ClientId::new(2));
    pty.set_active_pane(Some(pane), departed);
    pty.set_active_pane(Some(pane), attached);
    pty.remove_client(departed);
    assert_eq!(pty.focused_clients(pane), vec![attached]);
    assert!(!pty.active_panes.contains_key(&departed));
}

#[test]
fn overlay_launch_resolves_caller_metadata_separately_from_plugin_cwd() {
    let (mut pty, _, screen) = make_pty_with_screen_receiver(MockOsApi::new());
    pty.active_panes
        .insert(CLIENT_1, PaneId::Terminal(TERMINAL_41));
    pty.terminal_cwds
        .insert(TERMINAL_41, PathBuf::from("/caller"));
    for explicit_cwd in [None, Some(PathBuf::from("/plugin"))] {
        pty.resolve_overlay_tab_cwd(
            yinz_types::pane_tabs::PaneTabsId(1),
            CLIENT_1,
            explicit_cwd.clone(),
        )
        .unwrap();
        let (
            ScreenInstruction::OverlayTabCwd {
                cwd,
                caller_cwd,
                caller_terminal_pane_id,
                ..
            },
            _,
        ) = screen.try_recv().unwrap()
        else {
            panic!("expected overlay launch context");
        };
        assert_eq!(cwd, explicit_cwd.or_else(|| Some(PathBuf::from("/caller"))));
        assert_eq!(caller_cwd, Some(PathBuf::from("/caller")));
        assert_eq!(caller_terminal_pane_id, Some(TERMINAL_41));
    }
    let plugin = yinz_types::internal_ids::PluginId::new(8);
    pty.active_panes.insert(CLIENT_1, PaneId::Plugin(plugin));
    pty.plugin_cwds
        .insert(plugin, PathBuf::from("/caller-plugin"));
    pty.resolve_overlay_tab_cwd(yinz_types::pane_tabs::PaneTabsId(1), CLIENT_1, None)
        .unwrap();
    let (
        ScreenInstruction::OverlayTabCwd {
            caller_cwd,
            caller_terminal_pane_id,
            ..
        },
        _,
    ) = screen.try_recv().unwrap()
    else {
        panic!("expected overlay launch context");
    };
    assert_eq!(caller_cwd, Some(PathBuf::from("/caller-plugin")));
    assert_eq!(caller_terminal_pane_id, None);
}

#[test]
fn new_agent_alias_preserves_explicit_source_or_captures_the_focused_pair() {
    use std::collections::BTreeMap;
    use yinz_types::input::layout::{PluginAlias, RunPlugin, RunPluginLocation};
    use yinz_types::input::plugins::{PluginAliases, PluginTag};
    use yinz_types::pane_size::Size;

    const ID: &str = "caller_terminal_pane_id";
    const REFERENCE: &str = "caller_terminal_pane_ref";
    let os = MockOsApi::new();
    let explicit_reference = TerminalSourceRef::new_opaque();
    let focused_reference = TerminalSourceRef::new_opaque();
    os.terminal_source_refs.lock().unwrap().extend([
        (TERMINAL_3, explicit_reference.clone()),
        (TERMINAL_41, focused_reference.clone()),
    ]);
    let (mut pty, plugin_rx) = make_pty_with_plugin_receiver(os.clone());
    pty.set_active_pane(Some(PaneId::Terminal(TERMINAL_41)), CLIENT_1);

    let no_source = BTreeMap::new();
    let id_only = BTreeMap::from([(ID.to_owned(), TERMINAL_3.to_string())]);
    let reference_only = BTreeMap::from([(REFERENCE.to_owned(), explicit_reference.to_string())]);
    let explicit_pair = BTreeMap::from([
        (ID.to_owned(), TERMINAL_3.to_string()),
        (REFERENCE.to_owned(), explicit_reference.to_string()),
    ]);
    let focused_pair = BTreeMap::from([
        (ID.to_owned(), TERMINAL_41.to_string()),
        (REFERENCE.to_owned(), focused_reference.to_string()),
    ]);
    for (definition, launch, expected, focused_has_reference) in [
        (&explicit_pair, &no_source, &explicit_pair, true),
        (&no_source, &explicit_pair, &explicit_pair, true),
        (&id_only, &no_source, &id_only, true),
        (&reference_only, &no_source, &reference_only, true),
        (&no_source, &no_source, &focused_pair, true),
        (&no_source, &no_source, &no_source, false),
    ] {
        if !focused_has_reference {
            os.terminal_source_refs.lock().unwrap().remove(&TERMINAL_41);
        }
        let name = "agent-shortcut";
        let aliases = PluginAliases::from_data(BTreeMap::from([(
            name.into(),
            RunPlugin {
                location: RunPluginLocation::Yinz(PluginTag::new("new-agent")),
                ..Default::default()
            }
            .with_configuration(definition.clone()),
        )]));
        let mut run = RunPluginOrAlias::Alias(PluginAlias::new(name, &Some(launch.clone()), None));
        run.populate_run_plugin_if_needed(&aliases);
        pty.fill_plugin_cwd(
            None,
            false,
            false,
            None,
            run,
            TabId::new(0),
            None,
            CLIENT_1,
            Size::default(),
            false,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (PluginInstruction::Load(request), _) = plugin_rx.try_recv().unwrap() else {
            panic!("expected a plugin load");
        };
        let mut run = request.run_plugin_or_alias;
        // The plugin loader resolves the alias again using the configuration sent by PTY.
        run.populate_run_plugin_if_needed(&aliases);
        assert_eq!(run.get_configuration().unwrap().inner(), expected);
    }
}

#[test]
fn local_commands_wait_for_placement_and_ignore_stale_or_invalid_acknowledgments() {
    for close in [false, true] {
        let os = MockOsApi::new();
        let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
        let (tx, rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        let command = RunCommand {
            command: "sh".into(),
            ..Default::default()
        };
        pty.spawn_pane(Some(TerminalAction::RunCommand(command)), in_place_spawn())
            .unwrap();
        let (id, generation) = screen
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::ConfirmTerminalPlacement(id, generation) => {
                    Some((id, generation))
                },
                _ => None,
            })
            .unwrap();
        assert!(os.resolved_spawns.lock().unwrap().is_empty());
        pty.terminal_placed(
            id,
            generation.wrapping_add(1),
            Some((
                TerminalSize {
                    cols: 99,
                    rows: 40,
                    width_in_pixels: None,
                    height_in_pixels: None,
                },
                TabId::new(7),
            )),
        )
        .unwrap();
        assert!(pty.awaiting_placement.contains_key(&id));
        if close {
            pty.close_pane(PaneId::Terminal(id)).unwrap();
        }
        pty.terminal_placed(
            id,
            generation,
            Some((
                TerminalSize {
                    cols: 99,
                    rows: 40,
                    width_in_pixels: Some(990),
                    height_in_pixels: Some(800),
                },
                TabId::new(7),
            )),
        )
        .unwrap();
        let (pending, result) = resolved_terminal(&rx);
        assert_eq!(pending.generation, generation);
        pty.handle_terminal_spawned(pending, result).unwrap();
        if !close {
            assert_eq!(
                *os.initial_sizes.lock().unwrap(),
                [TerminalSize {
                    cols: 99,
                    rows: 40,
                    width_in_pixels: Some(990),
                    height_in_pixels: Some(800),
                }]
            );
        }
        assert_eq!(os.resolved_spawns.lock().unwrap().is_empty(), close);
    }
}

#[test]
fn project_terminal_rejects_replacement_during_placement() {
    use std::fs;
    use yinz_types::input::command::ProjectDirectory;

    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().canonicalize().unwrap().join("project");
    fs::create_dir(&root).unwrap();
    let command = RunCommand {
        command: "/bin/sh".into(),
        cwd: Some(root.clone()),
        require_cwd: true,
        project_directory: Some(ProjectDirectory(fs::File::open(&root).unwrap().into())),
        ..Default::default()
    };
    let os = MockOsApi::new();
    let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    pty.spawn_pane(Some(TerminalAction::RunCommand(command)), in_place_spawn())
        .unwrap();
    assert_eq!(pty.awaiting_placement.len(), 1);
    fs::rename(&root, parent.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    place_launches(&mut pty);
    let (pending, spawned) = resolved_terminal(&rx);
    assert!(spawned
        .as_ref()
        .is_err_and(|error| error.to_string().contains("Project folder changed")));
    pty.handle_terminal_spawned(pending, spawned).unwrap();
    assert!(os.resolved_spawns.lock().unwrap().is_empty());
    assert!(screen
        .try_iter()
        .any(|(event, _)| matches!(event, ScreenInstruction::ClosePane(..))));
}

#[test]
fn rejected_or_zero_sized_placement_cancels_a_local_launch() {
    for placement in [
        None,
        Some((
            TerminalSize {
                cols: 0,
                rows: 24,
                width_in_pixels: None,
                height_in_pixels: None,
            },
            TabId::new(7),
        )),
    ] {
        let os = MockOsApi::new();
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os.clone());
        let (tx, rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        pty.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
            terminal_id: TERMINAL_41,
            generation: 0,
            terminal_action: TerminalAction::RunCommand(RunCommand::default()),
        }))
        .unwrap();
        let generation = pty.awaiting_placement[&TERMINAL_41].generation;
        pty.terminal_placed(TERMINAL_41, generation, placement)
            .unwrap();
        let (pending, spawned) = resolved_terminal(&rx);
        pty.handle_terminal_spawned(pending, spawned).unwrap();
        assert!(os.resolved_spawns.lock().unwrap().is_empty());
        assert_eq!(*os.cleared_terminal_ids.lock().unwrap(), [TERMINAL_41]);
        assert!(pty.awaiting_placement.is_empty());
    }
}

#[test]
fn local_spawn_failure_closes_or_holds_the_placed_pane_and_completes_agent_control() {
    for hold in [false, true] {
        let os = MockOsApi::new();
        os.fail_rerun_of(TerminalId::new(0));
        let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
        let (tx, rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        let (completion, result) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(completion);
        completion.wait_for_agent_start = true;
        let command = RunCommand {
            command: "missing".into(),
            hold_on_close: hold,
            ..Default::default()
        };
        pty.spawn_pane(
            Some(TerminalAction::RunCommand(command)),
            pending_control_agent(completion),
        )
        .unwrap();
        place_launches(&mut pty);
        let (pending, spawned) = resolved_terminal(&rx);
        pty.handle_terminal_spawned(pending, spawned).unwrap();
        let mut instructions: Vec<_> = screen.try_iter().map(|(event, _)| event).collect();
        for instruction in &mut instructions {
            if let ScreenInstruction::NewPane(request) = instruction
                && let Some(mut completion) = request.completion_tx.take()
            {
                completion.complete_pane_placement(TabId::new(7));
            }
        }
        let result = result.blocking_recv().unwrap();
        assert_eq!(result.exit_status, Some(1));
        assert!(result.error_message.unwrap().contains("failed to start"));
        assert_eq!(
            result.affected_pane_id,
            Some(PaneId::Terminal(TerminalId::new(0)))
        );
        assert_eq!(result.affected_tab_id, Some(TabId::new(7)));
        assert_eq!(
            instructions
                .iter()
                .filter(|event| matches!(event, ScreenInstruction::NewPane(..)))
                .count(),
            1
        );
        assert_eq!(
            instructions
                .iter()
                .any(|event| matches!(event, ScreenInstruction::HoldPane(..))),
            hold
        );
        assert_eq!(
            instructions
                .iter()
                .any(|event| matches!(event, ScreenInstruction::ClosePane(..))),
            !hold
        );
        assert_eq!(
            *os.cleared_terminal_ids.lock().unwrap(),
            [TerminalId::new(0)]
        );
        assert!(pty.pending_start_completions.is_empty());
        assert!(pty.awaiting_placement.is_empty());
    }
}

#[test]
fn closing_after_placement_still_cancels_a_command_whose_target_is_resolving() {
    let mut os = MockOsApi::new();
    os.spawn_started = Arc::new(Barrier::new(2));
    os.spawn_release = Arc::new(Barrier::new(2));
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os.clone());
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    pty.defer_spawn(SpawnJob::Terminal(PendingTerminalSpawn {
        terminal_id: TERMINAL_41,
        generation: 0,
        terminal_action: TerminalAction::RunCommand(ssh_command()),
    }))
    .unwrap();
    os.spawn_started.wait();
    place_launches(&mut pty);
    pty.close_pane(PaneId::Terminal(TERMINAL_41)).unwrap();
    os.spawn_release.wait();
    let (pending, spawned) = resolved_terminal(&rx);
    pty.handle_terminal_spawned(pending, spawned).unwrap();
    assert!(os.resolved_spawns.lock().unwrap().is_empty());
}

#[test]
fn an_exit_inside_spawn_waits_for_handback_before_closing_or_holding_the_pane() {
    for hold in [false, true] {
        let mut os = MockOsApi::new();
        os.exit_during_spawn = true;
        os.transport_started = Arc::new(Barrier::new(2));
        os.transport_release = Arc::new(Barrier::new(2));
        let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
        let (tx, rx) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        let (completion, result) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(completion);
        completion.wait_for_agent_start = true;
        let command = RunCommand {
            command: "/usr/bin/true".into(),
            hold_on_close: hold,
            ..Default::default()
        };
        pty.spawn_pane(
            Some(TerminalAction::RunCommand(command)),
            pending_control_agent(completion),
        )
        .unwrap();
        place_launches(&mut pty);
        os.transport_started.wait();
        // The callback has returned, but the OS spawn has not. There must be
        // no exit for Screen to turn into ClosePane before SpawnResolved.
        assert!(!screen.try_iter().any(|(event, _)| matches!(
            event,
            ScreenInstruction::ClosePane(..) | ScreenInstruction::HoldPane(..)
        )));
        assert!(rx.try_recv().is_err());
        os.transport_release.wait();
        // Joining makes callback delivery deterministic after the handback.
        for worker in pty.spawn_workers.drain(..) {
            worker.join().unwrap();
        }
        let (event, _) = rx.try_recv().unwrap();
        let PtyInstruction::SpawnResolved(PendingSpawn::Terminal(pending, spawned)) = event else {
            panic!("expected startup handback");
        };
        let exits: Vec<_> = screen
            .try_iter()
            .map(|(event, _)| event)
            .filter(|event| {
                matches!(
                    event,
                    ScreenInstruction::ClosePane(..) | ScreenInstruction::HoldPane(..)
                )
            })
            .collect();
        assert_eq!(exits.len(), 1);
        assert_eq!(matches!(exits[0], ScreenInstruction::HoldPane(..)), hold);
        pty.handle_terminal_spawned(pending, spawned).unwrap();
        if !hold {
            pty.close_pane(PaneId::Terminal(TerminalId::new(0)))
                .unwrap();
        }
        assert!(result.blocking_recv().unwrap().error_message.is_none());
    }
}

#[test]
fn local_empty_detected_theme_is_reported_once_without_output_and_after_reuse() {
    let id = TerminalId::new(7);
    let (mut pty, _, screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    pty.id_to_child_pid.insert(id, ProcessId::new(4242));
    // No activity flag: adoption must clear an expired palette even in a silent shell.
    for _ in 0..2 {
        pty.update_and_report_cwds();
        let updates: Vec<_> = screen_rx
            .try_iter()
            .filter_map(|(msg, _)| match msg {
                ScreenInstruction::UpdateDetectedAgentTheme(id, state) => Some((id, state)),
                _ => None,
            })
            .collect();
        assert_eq!(updates, vec![(id, None)]);
        pty.update_and_report_cwds();
        assert!(screen_rx
            .try_iter()
            .all(|(msg, _)| !matches!(msg, ScreenInstruction::UpdateDetectedAgentTheme(..))));
        pty.forget_terminal_foreground(id);
    }
}

#[test]
fn a_lost_spawn_handback_discards_early_and_late_exit_callbacks() {
    let (pty, plugins, screen) = make_pty_with_screen_receiver(MockOsApi::new());
    let command = RunCommand::default();
    let gate = Arc::new(Mutex::new(SpawnExitGate {
        launch: None,
        callback: terminal_quit_callback(
            pty.bus.senders.clone(),
            &TerminalAction::RunCommand(command.clone()),
        ),
        handback: None,
        pending: None,
    }));
    let callback = SpawnExitGate::callback(&gate);
    callback(PaneId::Terminal(TERMINAL_41), Some(0), command.clone());
    gate.lock().unwrap().release(false);
    callback(PaneId::Terminal(TERMINAL_41), Some(0), command);
    assert!(screen.try_recv().is_err());
    assert!(plugins.try_recv().is_err());
}

#[test]
fn failed_startup_waits_for_write_cancellation_before_retry_and_ignores_stale_acks() {
    for close in [false, true] {
        for mut command in [
            ssh_command(),
            RunCommand {
                target: PaneTarget::Bubblewrap {
                    root: "/repo".into(),
                },
                ..Default::default()
            },
        ] {
            command.hold_on_close = true;
            let id = TerminalId::new(0);
            let os = MockOsApi::new();
            os.fail_rerun_of(id);
            let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
            let (tx, rx) = channels::unbounded();
            pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
            let (writer_tx, writer_rx) = channels::unbounded();
            pty.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer_tx));
            pty.spawn_pane(Some(TerminalAction::RunCommand(command)), in_place_spawn())
                .unwrap();
            place_launches(&mut pty);
            let (pending, spawned) = resolved_terminal(&rx);
            let generation = pending.generation;
            pty.request_rerun(PaneId::Terminal(id), RunCommand::default(), None)
                .unwrap();
            pty.handle_terminal_spawned(pending, spawned).unwrap();
            assert_eq!(*os.cleared_terminal_ids.lock().unwrap(), [id]);
            assert!(screen
                .try_iter()
                .any(|(event, _)| matches!(event, ScreenInstruction::HoldPane(..))));
            assert!(
                matches!(writer_rx.try_recv().unwrap().0, PtyWriteInstruction::CancelWrites { terminal_id, generation: g } if terminal_id == id && g == generation)
            );
            assert_eq!(pty.reruns[&id].queued.len(), 1);
            pty.startup_writes_cancelled(id, generation.wrapping_add(1))
                .unwrap();
            assert!(pty.awaiting_placement.is_empty());
            // Requests arriving after failure must wait behind the barrier too.
            pty.request_rerun(PaneId::Terminal(id), RunCommand::default(), None)
                .unwrap();
            assert_eq!(pty.reruns[&id].queued.len(), 2);
            if close {
                pty.close_pane(PaneId::Terminal(id)).unwrap();
            }
            pty.startup_writes_cancelled(id, generation).unwrap();
            assert!(pty.pending_write_cancellations.is_empty());
            assert_eq!(pty.awaiting_placement.contains_key(&id), !close);
            if !close {
                assert_eq!(pty.reruns[&id].queued.len(), 1);
                // A duplicate acknowledgement cannot release the next generation.
                pty.startup_writes_cancelled(id, generation).unwrap();
                assert!(pty.awaiting_placement.contains_key(&id));
                pty.close_pane(PaneId::Terminal(id)).unwrap();
            }
        }
    }
}

#[test]
fn failed_rerun_waits_for_write_cancellation_before_retry_and_ignores_stale_acks() {
    for close in [false, true] {
        for command in [RunCommand::default(), ssh_command()] {
            let id = TerminalId::new(41);
            let pane = PaneId::Terminal(id);
            let os = MockOsApi::new();
            os.fail_rerun_of(id);
            let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(os.clone());
            let (tx, rx) = channels::unbounded();
            pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
            let (writer_tx, writer_rx) = channels::unbounded();
            pty.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer_tx));
            pty.request_rerun(pane, command, None).unwrap();
            place_launches(&mut pty);
            let (event, _) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let PtyInstruction::SpawnResolved(PendingSpawn::Rerun(pending, spawned)) = event else {
                panic!("expected rerun handback");
            };
            let generation = pending.generation;
            pty.request_rerun(pane, RunCommand::default(), None)
                .unwrap();
            pty.handle_rerun_spawned(*pending, spawned).unwrap();
            assert_eq!(*os.cleared_terminal_ids.lock().unwrap(), [id]);
            assert!(
                matches!(writer_rx.try_recv().unwrap().0, PtyWriteInstruction::CancelWrites { terminal_id, generation: g } if terminal_id == id && g == generation)
            );
            assert_eq!(pty.reruns[&id].queued.len(), 1);
            assert!(pty.awaiting_placement.is_empty());
            pty.startup_writes_cancelled(id, generation.wrapping_add(1))
                .unwrap();
            assert!(pty.awaiting_placement.is_empty());
            // Requests arriving after failure must also wait for cancellation.
            pty.request_rerun(pane, RunCommand::default(), None)
                .unwrap();
            assert_eq!(pty.reruns[&id].queued.len(), 2);
            os.rerun_failures.lock().unwrap().remove(&id);
            if close {
                pty.close_pane(pane).unwrap();
            }
            pty.startup_writes_cancelled(id, generation).unwrap();
            assert!(pty.pending_write_cancellations.is_empty());
            assert_eq!(pty.awaiting_placement.contains_key(&id), !close);
            if !close {
                assert_eq!(pty.reruns[&id].queued.len(), 1);
                // A duplicate ack cannot release the next retry's queue.
                pty.startup_writes_cancelled(id, generation).unwrap();
                assert_eq!(pty.reruns[&id].queued.len(), 1);
                place_launches(&mut pty);
                let (pending, spawned) = resolved_rerun(&rx);
                pty.handle_rerun_spawned(pending, spawned).unwrap();
                place_launches(&mut pty);
                let (pending, spawned) = resolved_rerun(&rx);
                pty.handle_rerun_spawned(pending, spawned).unwrap();
                assert!(!pty.reruns.contains_key(&id));
                pty.close_pane(pane).unwrap();
            } else {
                assert!(!pty.reruns.contains_key(&id));
            }
        }
    }
}

#[test]
fn a_queued_rerun_reports_its_own_failure_after_the_previous_start_succeeds() {
    let pane = PaneId::Terminal(TERMINAL_41);
    let os = MockOsApi::new();
    let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(os.clone());
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    let (first, mut started) = request_completion();
    let (second, mut failed) = request_completion();
    pty.request_rerun(pane, RunCommand::default(), first)
        .unwrap();
    pty.request_rerun(pane, RunCommand::default(), second)
        .unwrap();
    place_launches(&mut pty);
    let (pending, spawned) = resolved_rerun(&rx);
    os.fail_rerun_of(TERMINAL_41);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    let result = started.try_recv().unwrap();
    assert_eq!((result.exit_status, result.error_message), (None, None));
    assert!(failed.try_recv().is_err());
    place_launches(&mut pty);
    let (pending, spawned) = resolved_rerun(&rx);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    assert_request_failed(failed.try_recv().unwrap(), "injected rerun failure");
}

fn pty_queue(pty: &mut Pty) -> SenderWithContext<PtyInstruction> {
    let (tx, rx) = channels::unbounded();
    let sender = SenderWithContext::new(tx);
    let mut bus = Bus::new(
        vec![rx],
        None,
        None,
        None,
        None,
        None,
        None,
        pty.bus.os_input.take(),
    );
    bus.senders = pty.bus.senders.clone();
    pty.bus = bus;
    sender
}

#[test]
fn new_tab_handoff_disconnect_only_stops_the_pty_outside_shutdown() {
    for shutting_down in [false, true] {
        let os = MockOsApi::new();
        let (mut pty, _plugins, _) = make_pty_with_screen_receiver(os.clone());
        let shutdown = Shutdown::default();
        let (screen_tx, screen_rx) = channels::bounded(0);
        pty.bus.senders.to_screen = Some(shutdown.sender(screen_tx));
        let pid = ProcessId::new(100);
        set_active_terminal(&mut pty, TERMINAL_41, pid);
        let sender = pty_queue(&mut pty);
        let (completion_tx, mut result) = request_completion();
        sender
            .send(PtyInstruction::NewTab(Box::new(
                yinz_bus::pty::PtyNewTabRequest {
                    cwd: None,
                    terminal_action: Some(TerminalAction::RunCommand(RunCommand::default())),
                    tab_layout: Some(TiledPaneLayout::default()),
                    floating_panes_layout: vec![],
                    tab_id: TabId::new(0),
                    plugin_ids: HashMap::new(),
                    initial_panes: None,
                    block_on_first_terminal: false,
                    should_change_focus_to_new_tab: true,
                    client_id: CLIENT_1,
                    completion_tx,
                },
            )))
            .unwrap();
        let (response_channel, reply) = channels::bounded(1);
        sender
            .send(PtyInstruction::GetPanePid {
                pane_id: PaneId::Terminal(TERMINAL_41),
                response_channel,
            })
            .unwrap();
        sender.send(PtyInstruction::Exit).unwrap();
        let worker = std::thread::spawn(move || pty_thread_main(pty, Box::default()));

        // Wait for ApplyLayout to block without accepting the handoff.
        let mut selector = channels::Select::new();
        selector.recv(&screen_rx);
        selector
            .ready_timeout(yinz_test_support::default_timeout())
            .unwrap();
        drop(selector);
        if shutting_down {
            shutdown.begin();
        }
        drop(screen_rx);
        let exit = worker.join().unwrap();
        assert_request_failed(
            result.try_recv().unwrap(),
            "failed to send message to screen",
        );
        // Layout rollback releases its reservation before Pty::drop closes the existing pane.
        assert_eq!(
            *os.cleared_terminal_ids.lock().unwrap(),
            [TerminalId::new(0), TERMINAL_41]
        );
        if shutting_down {
            exit.unwrap();
            assert!(matches!(reply.try_recv(), Ok(GetPanePidResponse::Ok(id)) if id == pid));
        } else {
            assert!(yinz_bus::thread_bus::WorkerGone::caused(&exit.unwrap_err()));
        }
    }
}

#[test]
fn failed_reservation_answers_the_caller_and_keeps_other_panes_alive() {
    let os = MockOsApi::new();
    *os.fail_reservations.lock().unwrap() = true;
    let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(os);
    let pid = ProcessId::new(100);
    set_active_terminal(&mut pty, TERMINAL_41, pid);
    let sender = pty_queue(&mut pty);
    let (completion, mut result) = request_completion();
    sender
        .send(PtyInstruction::SpawnTerminal(
            Some(TerminalAction::RunCommand(RunCommand::default())),
            None,
            NewPanePlacement::default(),
            false,
            ClientTabIndexOrPaneId::ClientId(CLIENT_1),
            completion,
            false,
        ))
        .unwrap();
    let (response_channel, reply) = channels::bounded(1);
    sender
        .send(PtyInstruction::GetPanePid {
            pane_id: PaneId::Terminal(TERMINAL_41),
            response_channel,
        })
        .unwrap();
    drop(sender);
    let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()));
    let exit = thread.join().unwrap();
    assert_request_failed(result.try_recv().unwrap(), "injected reservation failure");
    assert!(matches!(reply.try_recv(), Ok(GetPanePidResponse::Ok(id)) if id == pid));
    exit.unwrap();
}

#[test]
fn failed_placement_releases_only_its_own_reservation_and_answers_both_startup_paths() {
    use yinz_bus::agent_launch::LaunchGate;

    for held in [false, true] {
        let os = MockOsApi::new();
        let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(os.clone());
        // A missing sender is a local setup error, unlike a disconnected worker.
        pty.bus.senders.to_screen = None;
        let (other, mut other_reply) = tokio::sync::oneshot::channel();
        pty.pending_start_completions
            .insert(TERMINAL_41, NotificationEnd::new(other));
        let gate = Arc::new(LaunchGate::new("failed-placement".into(), false));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.launch = Some(gate.clone());
        let command = RunCommand {
            hold_on_start: held,
            ..Default::default()
        };
        let error = pty
            .spawn_pane(
                Some(TerminalAction::RunCommand(command)),
                pending_control_agent(completion),
            )
            .unwrap_err();
        assert!(!yinz_bus::thread_bus::WorkerGone::caused(&error));
        let result = async_runtime()
            .block_on(async {
                tokio::time::timeout(yinz_test_support::default_timeout(), rx).await
            })
            .unwrap()
            .unwrap();
        assert_request_failed(result, "failed to get screen sender");
        let state = gate.snapshot();
        assert_eq!(state.revoked, Some(LaunchReason::PlacementRevoked));
        assert!(state.cleanup_confirmed);
        assert_eq!(
            *os.cleared_terminal_ids.lock().unwrap(),
            [state.allocated.unwrap()]
        );
        assert_eq!(pty.pending_start_completions.len(), 1);
        assert!(pty.pending_start_completions.contains_key(&TERMINAL_41));
        assert!(matches!(
            other_reply.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }
}

#[test]
fn lost_screen_ends_the_pty_thread_and_releases_the_editor() {
    let os = MockOsApi::new();
    let (mut pty, _plugins, screen) = make_pty_with_screen_receiver(os.clone());
    drop(screen);
    let sender = pty_queue(&mut pty);
    let dump = write_scrollback_dump();
    let (completion, mut reply) = request_completion();
    sender
        .send(PtyInstruction::OpenInPlaceEditor(
            dump.clone(),
            None,
            ClientTabIndexOrPaneId::ClientId(CLIENT_1),
            completion,
        ))
        .unwrap();
    sender.send(PtyInstruction::Exit).unwrap();
    let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()));
    let error = thread.join().unwrap().unwrap_err();
    assert!(yinz_bus::thread_bus::WorkerGone::caused(&error));
    assert!(format!("{error:#}").contains("OpenInPlaceEditor"));
    assert_request_failed(
        reply.try_recv().unwrap(),
        "failed to send message to screen",
    );
    assert_eq!(
        *os.cleared_terminal_ids.lock().unwrap(),
        [TerminalId::new(0)]
    );
    assert!(!dump.exists());
}

#[test]
fn drop_to_shell_and_immediate_rerun_refusals_reach_their_waiters() {
    let os = MockOsApi::new();
    os.fail_rerun_of(TERMINAL_41);
    let (mut pty, _plugins, screen) = make_pty_with_screen_receiver(os);
    let sender = pty_queue(&mut pty);
    pty.bus.senders.to_pty = Some(sender.clone());
    let (shell, shell_result) = request_completion();
    let (plugin, plugin_result) = request_completion();
    sender
        .send(PtyInstruction::ReRunCommandInPane(
            PaneId::Plugin(PluginId::new(7)),
            RunCommand::default(),
            plugin,
        ))
        .unwrap();
    sender
        .send(PtyInstruction::DropToShellInPane {
            pane_id: PaneId::Terminal(TERMINAL_41),
            shell: "sh".into(),
            working_dir: None,
            completion_tx: shell,
        })
        .unwrap();
    // Resolution fails before the worker needs placement dimensions.
    let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()).unwrap());
    let results = async_runtime().block_on(async {
        tokio::time::timeout(yinz_test_support::default_timeout(), async {
            (plugin_result.await.unwrap(), shell_result.await.unwrap())
        })
        .await
    });
    sender.send(PtyInstruction::Exit).unwrap();
    thread.join().unwrap();
    let (plugin, shell) = results.unwrap();
    assert_request_failed(plugin, "cannot respawn plugin");
    assert_request_failed(shell, "injected rerun failure");
    assert!(pane_messages(&drain_screen(&screen)).is_empty());
}

/// Screen clears a pane before its command runs again. A failure that names no pane, such as a
/// working directory that is gone, must still end in a held pane that says why.
#[test]
fn a_rerun_that_cannot_start_shows_the_reason_and_holds_the_pane_again() {
    let id = TerminalId::new(41);
    let pane = PaneId::Terminal(id);
    let command = RunCommand {
        command: "claude".into(),
        cwd: Some("/repo/.worktrees/gone".into()),
        hold_on_close: true,
        require_cwd: true,
        ..Default::default()
    };
    let os = MockOsApi::new();
    os.fail_rerun_of(id);
    let (mut pty, _plugins, screen) = make_pty_with_screen_receiver(os.clone());
    let (tx, rx) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    let mut rerun = |command: &RunCommand| {
        let (completion, mut result) = request_completion();
        pty.request_rerun(pane, command.clone(), completion)
            .unwrap();
        place_launches(&mut pty);
        let (pending, spawned) = resolved_rerun(&rx);
        let generation = pending.generation;
        pty.handle_rerun_spawned(pending, spawned).unwrap();
        pty.startup_writes_cancelled(id, generation).unwrap();
        (drain_screen(&screen), result.try_recv().unwrap())
    };

    // The second attempt fails in the same way.
    for _ in 0..2 {
        let (shown, result) = rerun(&command);
        assert_request_failed(result, "injected rerun failure");
        assert_eq!(
            pane_messages(&shown).get(&id).map(String::as_str),
            Some("injected rerun failure"),
            "{shown:?}"
        );
        assert!(
            matches!(
                shown.last(),
                Some(ScreenInstruction::HoldPane(held, Some(2), again))
                    if *held == pane && *again == command
            ),
            "{shown:?}"
        );
    }

    // The held pane can run once the cause is gone.
    os.rerun_failures.lock().unwrap().remove(&id);
    let (shown, result) = rerun(&command);
    assert_eq!((result.exit_status, result.error_message), (None, None));
    assert!(
        !shown
            .iter()
            .any(|instruction| matches!(instruction, ScreenInstruction::HoldPane(..))),
        "{shown:?}"
    );
    assert!(shown
        .iter()
        .any(|instruction| matches!(instruction, ScreenInstruction::PaneReplaced(..))));

    // A pane that does not stay open after its command only logs the failure, as before.
    os.fail_rerun_of(id);
    let (shown, result) = rerun(&RunCommand {
        hold_on_close: false,
        ..command
    });
    assert_request_failed(result, "injected rerun failure");
    assert!(pane_messages(&shown).is_empty(), "{shown:?}");
}

#[test]
fn failed_agent_resume_keeps_pane_and_reports_error() {
    let command = RunCommand {
        command: "claude".into(),
        hold_on_close: true,
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind": "claude", "state": "Exited", "session_id": "saved"
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    let os_api = MockOsApi::new();
    let (pty, _, screen_rx) = make_pty_with_screen_receiver(os_api);
    let callback = terminal_quit_callback(
        pty.bus.senders.clone(),
        &TerminalAction::RunCommand(command.clone()),
    );
    callback(PaneId::Terminal(TerminalId::new(41)), Some(1), command);
    let screen = drain_screen(&screen_rx);
    assert!(matches!(&screen[..], [
        ScreenInstruction::PtyBytes(id, message),
        ScreenInstruction::HoldPane(PaneId::Terminal(held), Some(1), _)
    ] if *id == TerminalId::new(41) && *held == *id
        && String::from_utf8_lossy(message).contains("Resumed agent exited with status 1")));
}

#[test]
fn remote_detected_theme_changes_are_reported_without_output_and_only_once() {
    use yinz_types::agent::theme::DetectedAgentTheme;
    let id = TerminalId::new(7);
    let state = DetectedAgentTheme {
        launch_id: "detected:remote".into(),
        provider: "codex".into(),
        snapshot: None,
    };
    let (mut pty, mock, _, screen_rx) = remote_pane(id, RemoteStatus::default());
    pty.update_and_report_cwds();
    let updates: Vec<_> = screen_rx
        .try_iter()
        .filter_map(|(msg, _)| match msg {
            ScreenInstruction::UpdateDetectedAgentTheme(id, state) => Some((id, state)),
            _ => None,
        })
        .collect();
    assert_eq!(updates, vec![(id, None)]);
    pty.update_and_report_cwds();
    assert!(screen_rx
        .try_iter()
        .all(|(msg, _)| !matches!(msg, ScreenInstruction::UpdateDetectedAgentTheme(..))));
    mock.set_remote_status(
        id,
        RemoteStatus {
            detected_theme: Some(state.clone()),
            ..Default::default()
        },
    );
    pty.update_and_report_cwds();
    let updates: Vec<_> = screen_rx
        .try_iter()
        .filter_map(|(msg, _)| match msg {
            ScreenInstruction::UpdateDetectedAgentTheme(id, state) => Some((id, state)),
            _ => None,
        })
        .collect();
    assert_eq!(updates, vec![(id, Some(state))]);
    pty.update_and_report_cwds();
    assert!(screen_rx
        .try_iter()
        .all(|(msg, _)| !matches!(msg, ScreenInstruction::UpdateDetectedAgentTheme(..))));
    mock.set_remote_status(id, RemoteStatus::default());
    pty.update_and_report_cwds();
    assert!(screen_rx.try_iter().any(|(msg, _)| matches!(msg, ScreenInstruction::UpdateDetectedAgentTheme(terminal, None) if terminal == id)));
}

fn migration_inventory() -> yinz_types::session_migration::SessionMigrationInventory {
    use yinz_types::session_migration::{SessionMigrationInventory, SESSION_MIGRATION_FORMAT};
    SessionMigrationInventory {
        format: SESSION_MIGRATION_FORMAT,
        session_name: yinz_types::internal_ids::SessionName::new("source"),
        instance_id: uuid::Uuid::new_v4().to_string(),
        tabs: vec![],
        clients: vec![],
        remote_hosts: vec![],
        global_last_active_tab: TabId::new(0),
        tab_group_preferences: vec![],
        paneless_plugins: vec![],
        display_size: None,
    }
}

#[test]
fn adoption_records_missing_terminal_state_before_taking_ownership() {
    use yinz_bus::migration::{self, PtyRequest, ScreenRequest};
    use yinz_types::session_migration::*;

    let mock = MockOsApi::new();
    let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("migration.json");
    let id = PaneId::Terminal(TerminalId::new(23));
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory: migration_inventory(),
        phase: MigrationPhase::Released,
        tabs: vec![MigrationTab {
            source_tab_id: TabId::new(0),
            slots: vec![id],
            payload: WarpedTab {
                tiled_panes: vec![WarpedPane::default()],
                ..Default::default()
            },
            terminal_states: vec![],
            local_replay: vec![],
            state: TabState::default(),
        }],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![(id, MigrationOwnership::Released)],
    };
    let (reply, _) = crossbeam::channel::bounded(1);
    pty.session_migration(PtyRequest::Adopt {
        snapshot: Box::new(snapshot),
        client: CLIENT_1,
        path: path.clone(),
        reply,
    });
    let (
        ScreenInstruction::SessionMigration(ScreenRequest::Adopted {
            result: Err(error), ..
        }),
        _,
    ) = screen
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
    else {
        panic!("expected a failed adoption");
    };
    let recovered = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(error, format!("missing migration state for {id}"));
    assert_eq!(recovered.errors, [error]);
    assert_eq!(recovered.phase, MigrationPhase::Recovery);
    assert_eq!(recovered.ownership, [(id, MigrationOwnership::Released)]);
    assert!(mock.release_attempts().is_empty());
}

#[test]
fn migration_reconciles_partial_source_release_without_killing_or_releasing_absent_owners() {
    use yinz_bus::migration::{self, PtyRequest, ScreenRequest};
    use yinz_types::session_migration::*;
    let mock = MockOsApi::new();
    let ids = [TerminalId::new(1), TerminalId::new(2), TerminalId::new(3)];
    mock.migration_owned
        .lock()
        .unwrap()
        .extend([ids[0], ids[2]]);
    mock.unreleasable.lock().unwrap().insert(ids[2]);
    let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("migration.json");
    let source_panes: Vec<_> = ids.iter().copied().map(PaneId::Terminal).collect();
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory: migration_inventory(),
        phase: MigrationPhase::Recovery,
        tabs: vec![MigrationTab {
            source_tab_id: TabId::new(0),
            slots: source_panes.clone(),
            payload: WarpedTab {
                tiled_panes: ids
                    .iter()
                    .map(|id| WarpedPane {
                        control_socket: PathBuf::from(format!("/tmp/migration-{id}.sock")),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            terminal_states: source_panes
                .iter()
                .map(|id| (*id, serde_json::Value::Null))
                .collect(),
            local_replay: vec![(source_panes[1], b"already consumed output".to_vec())],
            state: TabState::default(),
        }],
        mapping: Default::default(),
        errors: vec!["interrupted release".into()],
        ownership: source_panes
            .iter()
            .map(|id| (*id, MigrationOwnership::Uncertain))
            .collect(),
    };
    migration::save_snapshot(&path, &snapshot).unwrap();
    let reconcile = |pty: &mut Pty| {
        let (reply, _) = crossbeam::channel::bounded(1);
        pty.session_migration(PtyRequest::ReconcileSource {
            operation: operation.clone(),
            path: path.clone(),
            client: CLIENT_1,
            reply,
        });
        loop {
            let (event, _) = screen
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            if let ScreenInstruction::SessionMigration(ScreenRequest::SourceReconciled {
                result,
                ..
            }) = event
            {
                break result;
            }
        }
    };
    assert!(reconcile(&mut pty).is_err());
    assert_eq!(mock.release_attempts(), vec![ids[0], ids[2]]);
    let partial = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(
        partial.ownership,
        vec![
            (source_panes[0], MigrationOwnership::Released),
            (source_panes[1], MigrationOwnership::Released),
            (source_panes[2], MigrationOwnership::Uncertain)
        ]
    );
    mock.unreleasable.lock().unwrap().clear();
    let recovered = reconcile(&mut pty).unwrap();
    assert_eq!(recovered.phase, MigrationPhase::Released);
    assert!(recovered.errors.is_empty());
    assert_eq!(
        recovered.tabs[0].local_replay,
        snapshot.tabs[0].local_replay
    );
    assert_eq!(mock.release_attempts(), vec![ids[0], ids[2], ids[2]]);
    assert!(mock.local_signals.lock().unwrap().is_empty());
    assert!(mock.rerun_commands().is_empty());
    assert!(mock.cleared_terminal_ids.lock().unwrap().is_empty());
}

fn migration_adoption_result(
    screen: &ScreenReceiver,
) -> Result<Vec<yinz_bus::pty::AdoptedTabPanes>, String> {
    loop {
        let (event, _) = screen
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let ScreenInstruction::SessionMigration(yinz_bus::migration::ScreenRequest::Adopted {
            result,
            ..
        }) = event
        {
            break result;
        }
    }
}

fn migration_reconciliation_result(
    pty: &mut Pty,
    screen: &ScreenReceiver,
    operation: &str,
    path: &std::path::Path,
) -> Result<Box<yinz_types::session_migration::SessionMigrationSnapshot>, String> {
    let (reply, _) = crossbeam::channel::bounded(1);
    pty.session_migration(yinz_bus::migration::PtyRequest::ReconcileSource {
        operation: operation.to_owned(),
        path: path.to_owned(),
        client: CLIENT_1,
        reply,
    });
    loop {
        let (event, _) = screen
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let ScreenInstruction::SessionMigration(
            yinz_bus::migration::ScreenRequest::SourceReconciled { result, .. },
        ) = event
        {
            break result;
        }
    }
}

fn held_migration_pane(command: &str) -> WarpedPane {
    WarpedPane {
        held: Some(yinz_types::data::HeldTerminal {
            launch_settings: Default::default(),
            command: RunCommand {
                command: PathBuf::from(command),
                ..Default::default()
            },
            first_run: true,
            exit_status: None,
            app: None,
        }),
        ..Default::default()
    }
}

fn live_migration_pane(id: TerminalId) -> WarpedPane {
    WarpedPane {
        control_socket: PathBuf::from(format!("/tmp/migration-{id}.sock")),
        ..Default::default()
    }
}

/// One migrated tab. Its terminal states are listed in `state_order`, which a well-formed
/// snapshot keeps equal to the order of the terminal slots.
fn migration_snapshot_with_states(
    operation: &str,
    phase: yinz_types::session_migration::MigrationPhase,
    slots: Vec<PaneId>,
    payload: WarpedTab,
    state_order: &[PaneId],
    ownership: yinz_types::session_migration::MigrationOwnership,
) -> yinz_types::session_migration::SessionMigrationSnapshot {
    use yinz_types::session_migration::*;
    SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.to_owned(),
        inventory: migration_inventory(),
        phase,
        ownership: slots
            .iter()
            .filter(|id| matches!(id, PaneId::Terminal(_)))
            .map(|id| (*id, ownership.clone()))
            .collect(),
        tabs: vec![MigrationTab {
            source_tab_id: TabId::new(0),
            slots,
            payload,
            terminal_states: state_order
                .iter()
                .map(|id| (*id, serde_json::Value::Null))
                .collect(),
            local_replay: vec![],
            state: TabState::default(),
        }],
        mapping: Default::default(),
        errors: vec![],
    }
}

/// A successful reconciliation lets Screen remove the source panes and readopt the snapshot. One
/// that lost a terminal's state must be refused before any terminal changes hands, so the source
/// keeps every terminal and its journal still says so.
#[test]
fn migration_identities_refuse_incomplete_source_reconciliation_before_ownership_changes() {
    use yinz_bus::migration;
    use yinz_types::session_migration::*;
    let mock = MockOsApi::new();
    let ids = [TerminalId::new(1), TerminalId::new(2), TerminalId::new(3)];
    let owned = std::collections::HashSet::from([ids[0], ids[2]]);
    mock.migration_owned
        .lock()
        .unwrap()
        .extend(owned.iter().copied());
    let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("migration.json");
    let slots: Vec<_> = ids.iter().copied().map(PaneId::Terminal).collect();
    let mut snapshot = migration_snapshot_with_states(
        &operation,
        MigrationPhase::Recovery,
        slots.clone(),
        WarpedTab {
            tiled_panes: ids.iter().copied().map(live_migration_pane).collect(),
            ..Default::default()
        },
        &slots[..2],
        MigrationOwnership::Uncertain,
    );
    snapshot.errors.push("interrupted release".into());
    migration::save_snapshot(&path, &snapshot).unwrap();

    let error = migration_reconciliation_result(&mut pty, &screen, &operation, &path).unwrap_err();
    assert!(
        error.contains(&format!("missing migration state for {}", slots[2])),
        "{error}"
    );
    assert!(mock.release_attempts().is_empty());
    assert_eq!(*mock.migration_owned.lock().unwrap(), owned);
    let journal = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(journal.phase, MigrationPhase::Recovery);
    assert_eq!(journal.errors, snapshot.errors);
    assert_eq!(journal.ownership, snapshot.ownership);
}

/// The payload lists terminals tiled then floating, the order of the terminal slots, so the slots
/// name each payload. Complete states listed in another order must not adopt, record or release a
/// process under another terminal's identity.
#[test]
fn migration_identities_follow_terminal_slots_when_states_are_reordered() {
    use yinz_bus::migration;
    use yinz_types::session_migration::*;
    let ids = [TerminalId::new(1), TerminalId::new(2), TerminalId::new(3)];
    let terminals: Vec<_> = ids.iter().copied().map(PaneId::Terminal).collect();
    let reversed: Vec<_> = terminals.iter().rev().copied().collect();
    // A plugin slot between the terminals has no payload and no state.
    let slots = vec![
        terminals[0],
        PaneId::Plugin(yinz_types::internal_ids::PluginId::new(5)),
        terminals[1],
        terminals[2],
    ];

    let mock = MockOsApi::new();
    let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("migration.json");
    let snapshot = migration_snapshot_with_states(
        &operation,
        MigrationPhase::Released,
        slots.clone(),
        WarpedTab {
            tiled_panes: vec![
                held_migration_pane("command-1"),
                held_migration_pane("command-2"),
            ],
            floating_panes: vec![held_migration_pane("command-3")],
            ..Default::default()
        },
        &reversed,
        MigrationOwnership::Released,
    );
    let (reply, _) = crossbeam::channel::bounded(1);
    pty.session_migration(yinz_bus::migration::PtyRequest::Adopt {
        snapshot: Box::new(snapshot),
        client: CLIENT_1,
        path: path.clone(),
        reply,
    });
    let adopted = migration_adoption_result(&screen).unwrap();
    let placed: Vec<_> = adopted[0]
        .tiled
        .iter()
        .chain(&adopted[0].floating)
        .map(|pane| (pane.terminal_id, pane.cmd.command.clone()))
        .collect();
    assert_eq!(
        placed,
        [
            (ids[0], PathBuf::from("command-1")),
            (ids[1], PathBuf::from("command-2")),
            (ids[2], PathBuf::from("command-3")),
        ]
    );
    assert_eq!(*mock.migration_reservations.lock().unwrap(), ids);
    assert_eq!(
        migration::load_snapshot(&path, &operation)
            .unwrap()
            .ownership,
        ids.iter()
            .map(|id| (
                PaneId::Terminal(*id),
                MigrationOwnership::Destination { terminal_id: *id }
            ))
            .collect::<Vec<_>>()
    );

    // The source releases by the same pairing: the held first slot owns no process, and both
    // live terminals are released even though the reversed states put terminal 3 first.
    let mock = MockOsApi::new();
    mock.migration_owned
        .lock()
        .unwrap()
        .extend([ids[1], ids[2]]);
    let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
    let path = directory.path().join("source.json");
    let snapshot = migration_snapshot_with_states(
        &operation,
        MigrationPhase::Recovery,
        terminals.clone(),
        WarpedTab {
            tiled_panes: vec![
                held_migration_pane("command-1"),
                live_migration_pane(ids[1]),
                live_migration_pane(ids[2]),
            ],
            ..Default::default()
        },
        &reversed,
        MigrationOwnership::Uncertain,
    );
    migration::save_snapshot(&path, &snapshot).unwrap();
    let reconciled = migration_reconciliation_result(&mut pty, &screen, &operation, &path).unwrap();
    assert_eq!(mock.release_attempts(), [ids[1], ids[2]]);
    assert!(mock.migration_owned.lock().unwrap().is_empty());
    assert_eq!(reconciled.phase, MigrationPhase::Released);
    assert_eq!(
        reconciled.ownership,
        terminals
            .iter()
            .map(|id| (*id, MigrationOwnership::Released))
            .collect::<Vec<_>>()
    );
}

/// A state with no terminal slot, or a slot with two states, leaves the pairing ambiguous. The
/// destination refuses before reserving an identity or recording any ownership change.
#[test]
fn migration_identities_refuse_mismatched_state_keys_before_adoption() {
    use yinz_bus::migration;
    use yinz_types::session_migration::*;
    let ids = [TerminalId::new(1), TerminalId::new(2)];
    let terminals: Vec<_> = ids.iter().copied().map(PaneId::Terminal).collect();
    let stray = PaneId::Terminal(TerminalId::new(9));
    for (states, expected) in [
        (
            vec![terminals[0], terminals[1], stray],
            format!("migration state for {stray} has no terminal slot"),
        ),
        (
            vec![terminals[0], terminals[0], terminals[1]],
            format!("duplicate migration state for {}", terminals[0]),
        ),
    ] {
        let mock = MockOsApi::new();
        let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
        let operation = uuid::Uuid::new_v4().to_string();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("migration.json");
        let snapshot = migration_snapshot_with_states(
            &operation,
            MigrationPhase::Released,
            terminals.clone(),
            WarpedTab {
                tiled_panes: vec![
                    held_migration_pane("command-1"),
                    held_migration_pane("command-2"),
                ],
                ..Default::default()
            },
            &states,
            MigrationOwnership::Released,
        );
        let ownership = snapshot.ownership.clone();
        let (reply, _) = crossbeam::channel::bounded(1);
        pty.session_migration(yinz_bus::migration::PtyRequest::Adopt {
            snapshot: Box::new(snapshot),
            client: CLIENT_1,
            path: path.clone(),
            reply,
        });
        assert_eq!(migration_adoption_result(&screen).unwrap_err(), expected);
        assert!(mock.migration_reservations.lock().unwrap().is_empty());
        let journal = migration::load_snapshot(&path, &operation).unwrap();
        assert_eq!(journal.errors, [expected]);
        assert_eq!(journal.phase, MigrationPhase::Recovery);
        assert_eq!(journal.ownership, ownership);
    }
}

fn warp_snapshot_fixture() -> String {
    let grid = yinz_terminal::panes::grid::Grid::new(
        5,
        20,
        Default::default(),
        Default::default(),
        std::rc::Rc::new(std::cell::RefCell::new(
            yinz_terminal::panes::LinkHandler::new(),
        )),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        false,
        true,
        true,
        true,
        false,
    );
    serde_json::to_string(&grid.migration_state().unwrap()).unwrap()
}

#[test]
fn warp_rejects_invalid_snapshot_before_adopting_any_terminal() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    let mut payload = WarpedTab {
        tiled_panes: vec![
            WarpedPane {
                terminal_state: Some(warp_snapshot_fixture()),
                ..Default::default()
            },
            WarpedPane {
                terminal_state: Some(r#"{"format":999}"#.into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    *mock.adopted_command.lock().unwrap() = Some(RunCommand::default());
    assert!(format!("{:#}", pty.adopt_tab(&payload).unwrap_err())
        .contains("invalid transferred terminal snapshot"));
    assert!(mock.adopted_command.lock().unwrap().is_some());
    assert!(pty.reader_controls.is_empty());
    assert!(format!(
        "{:#}",
        pty.adopt_terminal(&payload.tiled_panes.remove(1))
            .unwrap_err()
    )
    .contains("invalid transferred terminal snapshot"));
    assert!(mock.adopted_command.lock().unwrap().is_some());
    assert!(pty.reader_controls.is_empty());
}

#[test]
fn warp_partial_tab_adoption_returns_buffered_output_and_rollback_prepends_it_once() {
    let mock = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock.clone());
    *mock.adopted_command.lock().unwrap() = Some(RunCommand::default());
    *mock.adopted_buffered.lock().unwrap() = b"during transfer".to_vec();
    let mut first = WarpedPane {
        terminal_state: Some(warp_snapshot_fixture()),
        control_socket: "/tmp/first.sock".into(),
        ..Default::default()
    };
    let payload = WarpedTab {
        tiled_panes: vec![
            first.clone(),
            WarpedPane {
                held: Some(yinz_types::data::HeldTerminal {
                    launch_settings: Default::default(),
                    command: RunCommand::default(),
                    first_run: true,
                    exit_status: None,
                    app: None,
                }),
                control_socket: "/invalid-held.sock".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let error = pty.adopt_tab(&payload).unwrap_err();
    let failure = error
        .downcast_ref::<yinz_types::data::WarpAdoptionFailure>()
        .unwrap();
    assert_eq!(failure.replay.len(), 1);
    assert_eq!(failure.replay[0].buffered, b"during transfer");
    assert!(pty.reader_controls.is_empty());
    first.recovery_output = failure.replay[0].buffered.clone();
    *mock.adopted_command.lock().unwrap() = Some(RunCommand::default());
    *mock.adopted_buffered.lock().unwrap() = b"after failure".to_vec();
    let adopted = pty.adopt_terminal(&first).unwrap();
    assert_eq!(adopted.buffered, b"during transferafter failure");
    pty.give_back_adopted(adopted.terminal_id, false);
}

#[test]
fn warp_pause_timeout_keeps_source_readers_and_panes_live() {
    for whole_tab in [false, true] {
        let mock = MockOsApi::new();
        let (mut pty, _, screen) = make_pty_with_screen_receiver(mock.clone());
        let id = TerminalId::new(3);
        set_warpable_terminal(&mut pty, id);
        // This reader never starts, so it cannot acknowledge the requested pause.
        let reader = crate::terminal_bytes::TerminalBytes::new(
            id,
            Box::new(crate::os_input_output::NullAsyncReader),
            pty.bus.senders.clone(),
            false,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let control = reader.control();
        pty.reader_controls.insert(id, control.clone());
        let deadline = std::time::Instant::now() + Duration::from_millis(20);
        let error = if whole_tab {
            release_tab_for_warp(&mut pty, vec![id], deadline)
                .remove(0)
                .1
                .unwrap_err()
        } else {
            release_pane_for_warp(&mut pty, id, &SessionName::new("destination"), deadline)
                .unwrap_err()
        };
        assert!(error.contains("quiesce"), "{error}");
        assert!(pty.task_handles.contains_key(&id));
        assert!(mock.release_attempts().is_empty());
        assert!(pane_messages(&drain_screen(&screen)).is_empty());
        assert!(
            !control.pause(),
            "a timed-out transfer must resume its reader"
        );
    }
}

#[test]
fn migration_preparation_reports_pending_spawn_without_blocking_completion() {
    use yinz_bus::migration::PtyRequest;
    use yinz_types::session_migration::*;
    let (mut pty, _) = make_pty_with_plugin_receiver(MockOsApi::new());
    let inventory = empty_migration_inventory();
    let poll = |pty: &mut Pty| {
        let (reply, received) = crossbeam::channel::bounded(1);
        pty.session_migration(PtyRequest::PrepareUpdate {
            inventory: inventory.clone(),
            terminals: vec![],
            held: HashMap::new(),
            reply,
        });
        received.recv().unwrap().unwrap()
    };
    pty.pending_terminal_spawns.insert(TerminalId::new(1), 1);
    assert_eq!(
        poll(&mut pty),
        MigrationPreparation::Waiting(vec![PreparationWork::TerminalPlacement])
    );
    // The request returned to the dispatch loop; the spawn can now complete.
    pty.pending_terminal_spawns.clear();
    assert_eq!(poll(&mut pty), MigrationPreparation::Ready(inventory));
}

/// Write a real scrollback dump, as the tab does before asking for an editor.
fn write_scrollback_dump() -> PathBuf {
    let path = yinz_bus::scrollback_dump::new_scrollback_dump_path(
        yinz_runtime::RuntimePaths::from_process()
            .unwrap()
            .tmp_dir(),
    );
    yinz_bus::scrollback_dump::write_private_file(&path, b"scrollback").unwrap();
    path
}

fn open_scrollback_editor(pty: &mut Pty, dump: &std::path::Path) -> Result<()> {
    pty.open_scrollback_editor(
        dump.to_path_buf(),
        Some(3),
        ClientTabIndexOrPaneId::ClientId(crate::ClientId::new(1)),
        None,
    )
}

#[test]
fn closing_a_scrollback_editor_deletes_its_dump() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    open_scrollback_editor(&mut pty, &dump).unwrap();
    let editor = screen_rx
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ScreenInstruction::OpenInPlaceEditor(pane, _) => Some(pane),
            _ => None,
        })
        .expect("screen is asked to place the editor");
    assert!(dump.exists(), "the editor still needs its dump");

    // Screen sends this when the editor exits, as for any pane whose process ends.
    pty.close_pane(editor).unwrap();
    assert!(!dump.exists(), "the dump must go with its editor");
    assert!(pty.scrollback_dumps.is_empty());
}

#[test]
fn a_scrollback_editor_that_cannot_be_reserved_deletes_its_dump() {
    let os_api = MockOsApi::new();
    *os_api.fail_reservations.lock().unwrap() = true;
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    open_scrollback_editor(&mut pty, &dump).expect_err("the reservation fails");
    assert!(!dump.exists());
    assert!(pty.scrollback_dumps.is_empty());
}

#[test]
fn ending_the_session_deletes_open_scrollback_dumps() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    open_scrollback_editor(&mut pty, &dump).unwrap();
    drop(pty);
    assert!(!dump.exists());
}

#[test]
fn a_released_scrollback_editor_keeps_its_dump() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    open_scrollback_editor(&mut pty, &dump).unwrap();
    let editor = *pty.scrollback_dumps.keys().next().unwrap();
    pty.forget_released_terminal(editor);
    // Cancel the placement wait the way a close would, without touching the dump record.
    pty.awaiting_placement.clear();
    drop(pty);
    assert!(
        dump.exists(),
        "the editor that left still has its file open"
    );
    std::fs::remove_file(&dump).unwrap();
}

fn scrollback_editor_command(dump: &std::path::Path) -> RunCommand {
    RunCommand {
        command: PathBuf::from("vim"),
        args: vec!["+3".to_owned(), dump.to_str().unwrap().to_owned()],
        ..Default::default()
    }
}

fn held_scrollback_editor(dump: &std::path::Path) -> WarpedPane {
    WarpedPane {
        held: Some(yinz_types::data::HeldTerminal {
            launch_settings: Default::default(),
            command: scrollback_editor_command(dump),
            first_run: true,
            exit_status: None,
            app: None,
        }),
        ..Default::default()
    }
}

#[test]
fn a_session_that_takes_a_scrollback_editor_deletes_its_dump() {
    // Adoption and reruns both record the pane's command through `track_launch`.
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    let editor = TerminalId::new(7);
    pty.track_launch(editor, &scrollback_editor_command(&dump));
    assert_eq!(pty.scrollback_dumps.get(&editor), Some(&dump));

    pty.close_pane(PaneId::Terminal(editor)).unwrap();
    assert!(!dump.exists(), "the dump must go with its editor");
}

#[test]
fn an_adopted_held_scrollback_editor_owns_its_dump() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    let adopted = pty.adopt_terminal(&held_scrollback_editor(&dump)).unwrap();
    assert_eq!(pty.scrollback_dumps.get(&adopted.terminal_id), Some(&dump));

    pty.close_pane(PaneId::Terminal(adopted.terminal_id))
        .unwrap();
    assert!(!dump.exists(), "the dump must go with its editor");
}

#[test]
fn a_held_scrollback_editor_that_departs_keeps_its_dump() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    let adopted = pty.adopt_terminal(&held_scrollback_editor(&dump)).unwrap();

    pty.close_departed_pane(PaneId::Terminal(adopted.terminal_id))
        .unwrap();
    assert!(pty.scrollback_dumps.is_empty());
    drop(pty);
    assert!(
        dump.exists(),
        "the session that took the pane owns the dump"
    );
    std::fs::remove_file(&dump).unwrap();
}

#[test]
fn a_held_scrollback_editor_given_back_keeps_its_dump() {
    let os_api = MockOsApi::new();
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(os_api);
    let dump = write_scrollback_dump();
    let payload = WarpedTab {
        tiled_panes: vec![
            held_scrollback_editor(&dump),
            // An invalid handoff fails after the editor was adopted, so it is given back.
            WarpedPane {
                control_socket: "/invalid".into(),
                ..held_scrollback_editor(&dump)
            },
        ],
        ..Default::default()
    };
    assert!(pty.adopt_tab(&payload).is_err());
    assert!(pty.scrollback_dumps.is_empty());
    drop(pty);
    assert!(dump.exists(), "the sending session takes the editor back");
    std::fs::remove_file(&dump).unwrap();
}

#[test]
fn a_failed_managed_start_reports_the_spawn_error_before_closing() {
    let os = MockOsApi::new();
    let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(os.clone());
    let gate = Arc::new(yinz_bus::agent_launch::LaunchGate::new(
        "failed-start".into(),
        false,
    ));
    gate.allocated(TERMINAL_41);
    pty.bus
        .senders
        .launches
        .gates
        .lock()
        .unwrap()
        .insert(TERMINAL_41, gate.clone());
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    pty.pending_start_completions
        .insert(TERMINAL_41, NotificationEnd::new(tx));
    pty.pending_terminal_spawns.insert(TERMINAL_41, 1);
    pty.handle_terminal_spawned(
        PendingTerminalSpawn {
            terminal_id: TERMINAL_41,
            generation: 1,
            terminal_action: TerminalAction::RunCommand(RunCommand::default()),
        },
        Err(anyhow!("injected launch failure")),
    )
    .unwrap();
    assert_request_failed(rx.try_recv().unwrap(), "injected launch failure");
    assert_eq!(gate.snapshot().revoked, Some(LaunchReason::ExecFailed));
    assert!(gate.snapshot().cleanup_confirmed);
    assert_eq!(*os.cleared_terminal_ids.lock().unwrap(), [TERMINAL_41]);
}

#[test]
fn agent_reservation_placement_disconnect_cancels_only_during_shutdown() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::launch::LaunchReason;

    for (shutdown_before_send, shutdown_during_send) in
        [(false, false), (true, false), (false, true)]
    {
        let os = MockOsApi::new();
        let (mut pty, _plugins, _) = make_pty_with_screen_receiver(os.clone());
        let shutdown = Shutdown::default();
        let (screen_tx, screen_rx) = channels::bounded(0);
        pty.bus.senders.to_screen = Some(shutdown.sender(screen_tx));
        let gate = Arc::new(LaunchGate::new("shutdown-reservation".into(), false));
        gate.allocated(TERMINAL_41);
        pty.bus
            .senders
            .launches
            .gates
            .lock()
            .unwrap()
            .insert(TERMINAL_41, gate.clone());
        let (reply, mut received) = tokio::sync::oneshot::channel();
        if shutdown_before_send {
            shutdown.begin();
        }
        let worker = std::thread::spawn(move || {
            let result = pty.start_agent_reservation(
                TERMINAL_41,
                RunCommand {
                    command: "sh".into(),
                    ..Default::default()
                },
                NotificationEnd::new(reply),
            );
            (pty, result)
        });
        // The rendezvous becomes readable only once PTY is requesting placement.
        // Drop the receiver without accepting it, just as an exiting screen does.
        let mut selector = channels::Select::new();
        selector.recv(&screen_rx);
        selector
            .ready_timeout(yinz_test_support::default_timeout())
            .unwrap();
        drop(selector);
        if shutdown_during_send {
            shutdown.begin();
        }
        drop(screen_rx);
        let (pty, result) = worker.join().unwrap();

        let state = gate.snapshot();
        assert!(state.start_requested);
        assert_eq!(state.revoked, Some(LaunchReason::PlacementRevoked));
        assert!(state.cleanup_confirmed);
        assert!(!state.claimed && !state.worker_pending && !state.running);
        assert_eq!(*os.cleared_terminal_ids.lock().unwrap(), [TERMINAL_41]);
        assert!(os.resolved_spawns.lock().unwrap().is_empty());
        assert!(pty.awaiting_placement.is_empty());
        assert!(pty.pending_start_completions.is_empty());
        assert!(pty.pending_terminal_spawns.is_empty());
        assert!(pty.reruns.is_empty());
        assert!(pty.spawn_workers.is_empty());
        let reply = received.try_recv().unwrap();
        if shutdown_before_send || shutdown_during_send {
            assert_request_failed(reply, "pane closed during command startup");
            result.expect("cancel startup and let the PTY thread finish queued shutdown work");
        } else {
            assert_request_failed(reply, "request terminal placement dimensions");
            let error = result.expect_err("an unexpected screen disconnect must remain fatal");
            assert!(format!("{error:#}").contains("request terminal placement dimensions"));
        }
    }
}

#[test]
fn launch_transaction_ordinary_rerun_cannot_start_a_held_reservation() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::launch::LaunchSlot;
    let os = MockOsApi::new();
    let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
    let (to_pty, returned) = channels::unbounded();
    pty.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let gate = Arc::new(LaunchGate::new("held-reservation".into(), false));
    gate.allocated(TERMINAL_41);
    gate.admit(LaunchSlot {
        pane_id: PaneId::Terminal(TERMINAL_41),
        process_generation: 41,
        tab_id: TabId::new(7),
        tab_incarnation: "tab".into(),
        controller: None,
        worker_region: None,
        placement_generation: 41,
    });
    pty.bus
        .senders
        .launches
        .gates
        .lock()
        .unwrap()
        .insert(TERMINAL_41, gate.clone());
    let command = RunCommand {
        command: "sh".into(),
        ..Default::default()
    };
    let (reply, mut received) = tokio::sync::oneshot::channel();
    pty.request_rerun(
        PaneId::Terminal(TERMINAL_41),
        command.clone(),
        Some(NotificationEnd::new(reply)),
    )
    .unwrap();
    assert!(received
        .try_recv()
        .unwrap()
        .error_message
        .unwrap()
        .contains("launch permit"));
    assert!(pty
        .rerun_command_in_pane(PaneId::Terminal(TERMINAL_41), command.clone())
        .is_err());
    assert!(pty.reruns.is_empty());
    assert!(pty.spawn_workers.is_empty());
    assert!(os.rerun_commands().is_empty());
    assert!(!gate.snapshot().claimed);
    assert!(gate.claim());
    gate.running();
    gate.registered();
    assert!(gate.handoff());
    pty.request_rerun(PaneId::Terminal(TERMINAL_41), command, None)
        .unwrap();
    assert!(gate.snapshot().superseded);
    assert!(
        !gate.snapshot().exited,
        "requesting replacement is not proof of process exit"
    );
    let (terminal, generation) = screen
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ScreenInstruction::ConfirmTerminalPlacement(terminal, generation) => {
                Some((terminal, generation))
            },
            _ => None,
        })
        .unwrap();
    pty.terminal_placed(
        terminal,
        generation,
        Some((
            TerminalSize {
                cols: 80,
                rows: 24,
                width_in_pixels: None,
                height_in_pixels: None,
            },
            TabId::new(7),
        )),
    )
    .unwrap();
    let (pending, spawned) = resolved_rerun(&returned);
    pty.handle_rerun_spawned(pending, spawned).unwrap();
    assert_eq!(os.rerun_commands().len(), 1);
}

#[test]
fn launch_transaction_typed_admission_and_final_claim_fence_process_execution() {
    use yinz_bus::{agent_launch::LaunchGate, route::ManagedPlacementDecision};
    use yinz_types::agent::launch::{LaunchReason, LaunchSlot};
    use yinz_types::session_migration::*;
    let poll_preparation = |pty: &mut Pty| {
        let (reply, received) = crossbeam::channel::bounded(1);
        pty.session_migration(yinz_bus::migration::PtyRequest::PrepareUpdate {
            inventory: SessionMigrationInventory {
                format: SESSION_MIGRATION_FORMAT,
                session_name: SessionName::new("preparing"),
                instance_id: uuid::Uuid::new_v4().to_string(),
                tabs: vec![],
                clients: vec![],
                remote_hosts: vec![],
                global_last_active_tab: TabId::new(0),
                tab_group_preferences: vec![],
                paneless_plugins: vec![],
                display_size: None,
            },
            terminals: vec![],
            held: HashMap::new(),
            reply,
        });
        received
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .unwrap()
    };
    for start_wins in [false, true] {
        let mut os = MockOsApi::new();
        if start_wins {
            os.transport_started = Arc::new(Barrier::new(2));
            os.transport_release = Arc::new(Barrier::new(2));
        }
        let (mut pty, _, screen) = make_pty_with_screen_receiver(os.clone());
        let (to_pty, returned) = channels::unbounded();
        pty.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        let gate = Arc::new(LaunchGate::new("transaction".into(), false));
        let mut slot = LaunchSlot {
            pane_id: PaneId::Terminal(TERMINAL_41),
            process_generation: 41,
            tab_id: TabId::new(7),
            tab_incarnation: "tab".into(),
            controller: None,
            worker_region: None,
            placement_generation: 41,
        };
        let command = RunCommand {
            command: "sh".into(),
            ..Default::default()
        };
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.launch = Some(gate.clone());
        pty.spawn_pane(Some(TerminalAction::RunCommand(command)), {
            let mut pending = in_place_spawn();
            pending.completion_tx = Some(completion);
            pending
        })
        .unwrap();
        let (terminal, generation) = screen
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::ConfirmTerminalPlacement(terminal, generation) => {
                    Some((terminal, generation))
                },
                _ => None,
            })
            .unwrap();
        slot.pane_id = PaneId::Terminal(terminal);
        slot.process_generation = terminal.get() as u64;
        slot.placement_generation = terminal.get() as u64;
        gate.admit(slot.clone());
        let size = TerminalSize {
            cols: 80,
            rows: 24,
            width_in_pixels: None,
            height_in_pixels: None,
        };
        // A legacy positive dimension callback cannot authorize a managed launch.
        pty.terminal_placed(terminal, generation, Some((size, slot.tab_id)))
            .unwrap();
        assert!(pty.awaiting_placement[&terminal].sender.is_some());
        pty.managed_terminal_placed(
            terminal,
            generation,
            ManagedPlacementDecision::Accepted {
                launch_id: gate.launch_id.clone(),
                slot,
                size,
            },
        )
        .unwrap();
        loop {
            let (instruction, _) = screen.recv_timeout(Duration::from_secs(30)).unwrap();
            if let ScreenInstruction::ClaimAgentLaunch { reply, .. } = instruction {
                // Update preparation overlaps the worker's final claim. It must
                // return to dispatch so the claim reply can drain this spawn.
                assert_eq!(
                    poll_preparation(&mut pty),
                    MigrationPreparation::Waiting(vec![PreparationWork::TerminalPlacement])
                );
                if !start_wins {
                    gate.revoke(LaunchReason::ControllerMoved);
                }
                reply.send(Some(size)).unwrap();
                break;
            }
        }
        if start_wins {
            os.transport_started.wait();
            assert!(gate.snapshot().claimed);
            gate.revoke(LaunchReason::ControllerClosed);
            pty.close_pane(PaneId::Terminal(terminal)).unwrap();
            assert!(!gate.snapshot().cleanup_confirmed);
            os.transport_release.wait();
        }
        let (pending, spawned) = resolved_terminal(&returned);
        pty.handle_terminal_spawned(pending, spawned).unwrap();
        assert_eq!(
            os.resolved_spawns.lock().unwrap().len(),
            usize::from(start_wins)
        );
        assert_eq!(gate.snapshot().claimed, start_wins);
        assert!(gate.wait_cleanup(Duration::from_secs(30)));
        assert!(!gate.snapshot().finished);
        assert!(matches!(
            poll_preparation(&mut pty),
            MigrationPreparation::Ready(_)
        ));
    }
}

/// An explicit save is acknowledged only after its checkpoint is published; a write failure
/// reaches the requester instead of being logged and dropped.
#[test]
fn save_session_reports_whether_its_checkpoint_was_published() {
    for fail in [false, true] {
        let root = tempfile::tempdir().unwrap();
        // A regular file where the cache directory should be makes every write fail.
        let blocker = root.path().join("not-a-directory");
        std::fs::write(&blocker, b"").unwrap();
        let cache_dir = if fail {
            blocker
        } else {
            root.path().join("cache")
        };
        let (mut pty, plugin_rx) = make_pty_with_plugin_receiver(MockOsApi::new());
        let (to_pty, pty_rx) = channels::unbounded();
        let to_pty = SenderWithContext::new(to_pty);
        let mut bus = Bus::new(
            vec![pty_rx],
            None,
            None,
            None,
            None,
            None,
            None,
            pty.bus.os_input.take(),
        );
        bus.senders = pty.bus.senders.clone();
        bus.senders.session_checkpoint = Arc::new(
            yinz_bus::background_jobs::SessionCheckpointWriter::new(cache_dir.clone()),
        );
        pty.bus = bus;
        let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()).unwrap());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.require_confirmation("checkpoint not written".into());
        to_pty
            .send(PtyInstruction::SaveSessionToDisk {
                session_name: SessionName::new("saved"),
                session_info: Default::default(),
                session_layout_metadata: Default::default(),
                ending: false,
                completion_tx: Some(completion),
            })
            .unwrap();
        let result = async_runtime()
            .block_on(async {
                tokio::time::timeout(yinz_test_support::default_timeout(), rx).await
            })
            .unwrap()
            .unwrap();
        to_pty.send(PtyInstruction::Exit).unwrap();
        thread.join().unwrap();
        assert!(result.confirmed);
        let published = cache_dir.join("saved/current").exists();
        let save_time_reported =
            std::iter::from_fn(|| plugin_rx.try_recv().ok()).any(|(instruction, _)| {
                matches!(instruction, PluginInstruction::UpdateSessionSaveTime(_))
            });
        if fail {
            assert_eq!(result.exit_status, Some(1));
            let error = result
                .error_message
                .expect("a failed save reports its error");
            assert!(error.starts_with("Failed to save session: "), "{error}");
            assert_ne!(error, "checkpoint not written");
            assert!(!published);
            assert!(!save_time_reported);
        } else {
            assert_eq!(result.error_message, None);
            assert!(published);
            assert!(save_time_reported);
        }
    }
}

/// A source that has released three terminals: two tiled ones, then a floating one. Each has its
/// own command and a supervisor whose process id is 100 above the terminal's.
struct ReleasedMigration {
    mock: MockOsApi,
    pty: Pty,
    screen: ScreenReceiver,
    _plugins: PluginReceiver,
    operation: String,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

const MIGRATED: [TerminalId; 3] = [TerminalId::new(1), TerminalId::new(2), TerminalId::new(3)];

impl ReleasedMigration {
    fn new() -> Self {
        use yinz_types::session_migration::*;
        let mock = MockOsApi::new();
        mock.migration_owned.lock().unwrap().extend(MIGRATED);
        for id in MIGRATED {
            mock.migration_supervisors
                .lock()
                .unwrap()
                .insert(id, Self::supervisor(id));
        }
        let (mut pty, plugins, screen) = make_pty_with_screen_receiver(mock.clone());
        for id in MIGRATED {
            pty.terminal_launch_commands.insert(
                id,
                RunCommand {
                    command: PathBuf::from(format!("command-{id}")),
                    ..Default::default()
                },
            );
        }
        let operation = uuid::Uuid::new_v4().to_string();
        let directory = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let path = directory.path().join("migration.json");
        let slots = MIGRATED.map(PaneId::Terminal);
        let mut snapshot = migration_snapshot_with_states(
            &operation,
            MigrationPhase::Releasing,
            slots.to_vec(),
            WarpedTab {
                tiled_panes: vec![
                    live_migration_pane(MIGRATED[0]),
                    live_migration_pane(MIGRATED[1]),
                ],
                floating_panes: vec![live_migration_pane(MIGRATED[2])],
                ..Default::default()
            },
            &slots,
            MigrationOwnership::Source,
        );
        snapshot.terminals = Self::terminals();
        yinz_bus::migration::save_snapshot(&path, &snapshot).unwrap();
        let mut released = Self {
            mock,
            pty,
            screen,
            _plugins: plugins,
            operation,
            path,
            _directory: directory,
        };
        released
            .pty
            .session_migration(yinz_bus::migration::PtyRequest::Release {
                operation: released.operation.clone(),
                terminals: MIGRATED.to_vec(),
                held: HashMap::new(),
                deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
                path: released.path.clone(),
            });
        assert_eq!(
            released.snapshot().ownership,
            slots.map(|id| (id, MigrationOwnership::Released))
        );
        released
    }

    fn supervisor(id: TerminalId) -> ProcessId {
        ProcessId::new(100 + id.get())
    }

    fn terminals() -> Vec<(PaneId, yinz_types::session_migration::TerminalOwner)> {
        MIGRATED
            .map(|id| {
                (
                    PaneId::Terminal(id),
                    yinz_types::session_migration::TerminalOwner::Supervisor {
                        pid: Self::supervisor(id).get(),
                        incarnation: None,
                    },
                )
            })
            .to_vec()
    }

    fn snapshot(&self) -> yinz_types::session_migration::SessionMigrationSnapshot {
        yinz_bus::migration::load_snapshot(&self.path, &self.operation).unwrap()
    }

    fn set_reachable(&self, ids: &[TerminalId]) {
        *self.mock.migration_reachable.lock().unwrap() = ids.iter().copied().collect();
    }

    fn set_exited(&self, id: TerminalId, exited: bool) {
        self.mock
            .supervisor_exits
            .lock()
            .unwrap()
            .insert(Self::supervisor(id), exited);
    }

    /// Adopts the snapshot as it is on disk, like each new attempt of the source.
    fn adopt(&mut self) -> Result<Vec<yinz_bus::pty::AdoptedTabPanes>, String> {
        let mut snapshot = self.snapshot();
        snapshot.errors.clear();
        let (reply, _) = crossbeam::channel::bounded(1);
        self.pty
            .session_migration(yinz_bus::migration::PtyRequest::Adopt {
                snapshot: Box::new(snapshot),
                client: CLIENT_1,
                path: self.path.clone(),
                reply,
            });
        migration_adoption_result(&self.screen)
    }

    /// The source aborts its own failed attempt before it makes the next one.
    fn abort(&mut self) {
        let (reply, _) = crossbeam::channel::bounded(1);
        self.pty
            .session_migration(yinz_bus::migration::PtyRequest::Abort {
                operation: self.operation.clone(),
                reply,
            });
        loop {
            let (event, _) = self
                .screen
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            if let ScreenInstruction::SessionMigration(
                yinz_bus::migration::ScreenRequest::Aborted { result, .. },
            ) = event
            {
                break result.unwrap();
            }
        }
    }

    /// `lost` was given up: it is shown as exited with its command, and `output` ends in the one
    /// notice that says so.
    fn assert_given_up(
        &self,
        lost: TerminalId,
        adopted: &[yinz_bus::pty::AdoptedTabPanes],
        output: &str,
    ) {
        let [adopted] = adopted else {
            panic!("expected the one migrated tab");
        };
        let placed: Vec<_> = adopted.tiled.iter().chain(&adopted.floating).collect();
        assert_eq!(
            placed
                .iter()
                .map(|pane| pane.terminal_id)
                .collect::<Vec<_>>(),
            MIGRATED
        );
        let snapshot = self.snapshot();
        let payload = &snapshot.tabs[0].payload;
        let saved = payload.tiled_panes.iter().chain(&payload.floating_panes);
        for (pane, saved) in placed.into_iter().zip(saved) {
            if pane.terminal_id != lost {
                assert_eq!(pane.child_exit_status, None);
                assert_eq!(*saved, live_migration_pane(pane.terminal_id));
                continue;
            }
            let command = PathBuf::from(format!("command-{lost}"));
            assert_eq!(pane.cmd.command, command);
            assert_eq!(pane.child_exit_status, Some(None));
            let shown = String::from_utf8(pane.buffered.clone()).unwrap();
            assert!(shown.starts_with(output), "{shown:?}");
            assert_eq!(shown.matches("supervisor ended").count(), 1, "{shown:?}");
            let held = saved.held.as_ref().unwrap();
            assert_eq!(held.command.command, command);
            assert!(!held.first_run);
            assert_eq!(saved.control_socket, PathBuf::new());
        }
        let owned = self.mock.migration_owned.lock().unwrap().clone();
        assert_eq!(
            owned,
            MIGRATED.into_iter().filter(|id| *id != lost).collect()
        );
    }
}

/// The source gives up a terminal whose supervisor is gone, wherever it is in the layout, and
/// takes back the others. What a failed replacement had read from it is still shown.
#[test]
fn migration_gives_up_only_the_terminal_whose_supervisor_is_gone() {
    for lost in MIGRATED {
        let mut migration = ReleasedMigration::new();
        let mut consumed = migration.snapshot();
        consumed.tabs[0].local_replay = vec![(PaneId::Terminal(lost), b"consumed output".to_vec())];
        yinz_bus::migration::save_snapshot(&migration.path, &consumed).unwrap();
        let others: Vec<_> = MIGRATED.into_iter().filter(|id| *id != lost).collect();
        migration.set_reachable(&others);
        migration.set_exited(lost, true);

        let adopted = migration.adopt().unwrap();
        migration.assert_given_up(lost, &adopted, "consumed output\r\n");
    }
}

/// Another terminal can fail the attempt that gives one up, or fail it before that. The source
/// aborts the attempt and still knows which supervisors it released.
#[test]
fn migration_gives_up_a_lost_terminal_after_an_aborted_attempt() {
    for (lost, unreachable) in [(MIGRATED[0], MIGRATED[1]), (MIGRATED[1], MIGRATED[0])] {
        let mut migration = ReleasedMigration::new();
        migration.set_reachable(&[MIGRATED[2]]);
        migration.set_exited(lost, true);
        migration.set_exited(unreachable, false);
        let error = migration.adopt().unwrap_err();
        assert!(error.contains("cannot be reached"), "{error}");
        migration.abort();

        migration.set_reachable(&[unreachable, MIGRATED[2]]);
        let adopted = migration.adopt().unwrap();
        migration.assert_given_up(lost, &adopted, "\r\n");
    }
}

/// A recovery proves from this list that nothing is left, whoever wrote the snapshot last.
#[test]
fn migration_release_and_adoption_keep_what_runs_each_terminal() {
    let mut migration = ReleasedMigration::new();
    assert_eq!(
        migration.snapshot().terminals,
        ReleasedMigration::terminals()
    );
    migration.adopt().unwrap_err();
    assert_eq!(
        migration.snapshot().terminals,
        ReleasedMigration::terminals()
    );
    migration.set_reachable(&MIGRATED);
    migration.abort();
    migration.adopt().unwrap();
    assert_eq!(
        migration.snapshot().terminals,
        ReleasedMigration::terminals()
    );
}

/// Giving up a terminal whose process may still run would abandon it, so every doubt fails the
/// attempt and leaves the terminal as it was for the next one.
#[test]
fn migration_does_not_give_up_a_terminal_that_may_still_run() {
    use yinz_types::session_migration::MigrationOwnership;
    type Arrange = fn(&mut ReleasedMigration);
    let doubts: [(&str, Arrange); 5] = [
        ("the supervisor still runs", |migration| {
            migration.set_exited(MIGRATED[1], false)
        }),
        ("the supervisor cannot be inspected", |_| {}),
        ("the terminal runs on another host", |migration| {
            migration.set_exited(MIGRATED[1], true);
            let mut snapshot = migration.snapshot();
            snapshot.tabs[0].payload.tiled_panes[1] = WarpedPane {
                remote: Some(yinz_types::data::RemotePaneHandoff {
                    host: "elsewhere".into(),
                    pane_token: "token".into(),
                    received: 0,
                    cmd: RunCommand::default(),
                }),
                ..Default::default()
            };
            yinz_bus::migration::save_snapshot(&migration.path, &snapshot).unwrap();
        }),
        ("this server resumed the session since", |migration| {
            migration.set_exited(MIGRATED[1], true);
            migration
                .pty
                .session_migration(yinz_bus::migration::PtyRequest::Resume);
        }),
        ("another server released the terminal", |migration| {
            migration.set_exited(MIGRATED[1], true);
            let (pty, plugins, screen) = make_pty_with_screen_receiver(migration.mock.clone());
            migration.pty = pty;
            migration._plugins = plugins;
            migration.screen = screen;
        }),
    ];
    for (doubt, arrange) in doubts {
        let mut migration = ReleasedMigration::new();
        migration.set_reachable(&[MIGRATED[0], MIGRATED[2]]);
        arrange(&mut migration);
        let before = migration.snapshot();
        migration.adopt().err().unwrap_or_else(|| panic!("{doubt}"));
        let after = migration.snapshot();
        assert_eq!(after.tabs[0].payload, before.tabs[0].payload, "{doubt}");
        assert!(after.tabs[0].local_replay.is_empty(), "{doubt}");
        assert_eq!(
            after.ownership,
            MIGRATED.map(|id| (PaneId::Terminal(id), MigrationOwnership::Released)),
            "{doubt}: every terminal is free for the next attempt"
        );
        assert!(
            migration.mock.migration_owned.lock().unwrap().is_empty(),
            "{doubt}"
        );
    }
}

/// A server that reports a failed adoption is alive to say that it holds nothing, so its terminals
/// are free again, the refused one included.
#[test]
fn migration_refused_terminal_is_recorded_as_released() {
    use yinz_bus::migration;
    use yinz_types::session_migration::*;
    let ids = [TerminalId::new(1), TerminalId::new(2), TerminalId::new(3)];
    let slots: Vec<_> = ids.iter().copied().map(PaneId::Terminal).collect();
    for owned in [false, true] {
        let mock = MockOsApi::new();
        if owned {
            mock.migration_owned.lock().unwrap().insert(ids[1]);
        }
        let (mut pty, _, screen) = make_pty_with_screen_receiver(mock);
        let operation = uuid::Uuid::new_v4().to_string();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("migration.json");
        let snapshot = migration_snapshot_with_states(
            &operation,
            MigrationPhase::Released,
            slots.clone(),
            WarpedTab {
                tiled_panes: vec![
                    held_migration_pane("command-1"),
                    live_migration_pane(ids[1]),
                    live_migration_pane(ids[2]),
                ],
                ..Default::default()
            },
            &slots,
            MigrationOwnership::Released,
        );
        let (reply, _) = crossbeam::channel::bounded(1);
        pty.session_migration(yinz_bus::migration::PtyRequest::Adopt {
            snapshot: Box::new(snapshot),
            client: CLIENT_1,
            path: path.clone(),
            reply,
        });
        migration_adoption_result(&screen).unwrap_err();
        let recorded = migration::load_snapshot(&path, &operation).unwrap();
        let refused = if owned {
            MigrationOwnership::Adopting
        } else {
            MigrationOwnership::Released
        };
        assert_eq!(
            recorded.ownership,
            [
                (slots[0], MigrationOwnership::Released),
                (slots[1], refused),
                (slots[2], MigrationOwnership::Released),
            ]
        );
    }
}

#[test]
fn an_empty_process_directory_cannot_replace_an_explicit_or_last_known_folder() {
    let mock = MockOsApi::new();
    let child = ProcessId::new(101);
    let terminal = TerminalId::new(17);
    let id = PaneId::Terminal(terminal);
    mock.set_cwd(child, PathBuf::new());
    let (mut pty, events) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, terminal, child);
    pty.active_panes.insert(CLIENT_1, id);
    let initial = PathBuf::from("/work/project");
    pty.capture_initial_cwd(terminal, child, Some(initial.clone()));
    pty.update_and_report_cwds();
    assert_eq!(collect_cwd_changed_events(&events), [(id, initial.clone())]);
    assert!(matches!(pty.get_pane_cwd(id), GetPaneCwdResponse::Err(_)));
    assert!(pty
        .get_panes_metadata(&[id])
        .get(&id)
        .is_none_or(|metadata| metadata.cwd.is_none()));
    let mut command = TerminalAction::RunCommand(RunCommand::default());
    pty.fill_cwd(&mut command, CLIENT_1);
    assert_eq!(Pty::action_cwd(&command), Some(initial.clone()));
    let mut editor = TerminalAction::OpenFile(OpenFilePayload::new("notes.md".into(), None, None));
    pty.fill_cwd_from_pane_id(&mut editor, &id);
    assert_eq!(Pty::action_cwd(&editor), Some(initial));
}

#[test]
fn open_file_inherits_the_source_directory_only_for_a_local_pane() {
    let terminal = TerminalId::new(3);
    let id = PaneId::Terminal(terminal);
    for remote in [false, true] {
        let mock = MockOsApi::new();
        if remote {
            mock.set_remote_host(terminal, "build-box");
        }
        let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(mock);
        pty.active_panes.insert(CLIENT_1, id);
        let inherited = PathBuf::from("/project");
        pty.terminal_cwds.insert(terminal, inherited.clone());
        for explicit in [None, Some(PathBuf::from("/explicit"))] {
            let payload = OpenFilePayload {
                path: "note.md".into(),
                cwd: explicit.clone(),
                ..Default::default()
            };
            let mut by_pane = TerminalAction::OpenFile(payload.clone());
            let mut by_client = TerminalAction::OpenFile(payload);
            pty.fill_cwd_from_pane_id(&mut by_pane, &id);
            pty.fill_cwd(&mut by_client, CLIENT_1);
            let expected = explicit.or_else(|| (!remote).then(|| inherited.clone()));
            assert_eq!(Pty::action_cwd(&by_pane), expected);
            assert_eq!(Pty::action_cwd(&by_client), expected);
        }
    }
}

#[test]
fn remote_process_metadata_treats_an_empty_directory_as_unknown() {
    let mock = MockOsApi::new();
    let terminal = TerminalId::new(12);
    let id = PaneId::Terminal(terminal);
    mock.set_remote_host(terminal, "build-box");
    mock.set_remote_status(
        terminal,
        RemoteStatus {
            cwd: Some(String::new()),
            shell_argv: Some(vec!["sh".into()]),
            ..Default::default()
        },
    );
    let (mut pty, events) = make_pty_with_plugin_receiver(mock);
    set_active_terminal(&mut pty, terminal, ProcessId::new(5));
    pty.terminal_cwds.insert(terminal, "/remote/project".into());
    pty.update_and_report_cwds();
    assert!(collect_cwd_changed_events(&events).is_empty());
    assert_eq!(
        pty.terminal_cwds[&terminal],
        PathBuf::from("/remote/project")
    );
    assert!(matches!(pty.get_pane_cwd(id), GetPaneCwdResponse::Err(_)));
    let metadata = pty.get_panes_metadata(&[id]);
    assert_eq!(metadata[&id].cwd, None);
    assert_eq!(metadata[&id].running_command, Some(vec!["sh".to_owned()]));
}

#[test]
fn layout_edit_passes_the_file_relative_to_its_directory_once() {
    let (mut pty, _plugin_rx, _screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    for (input, expected) in [
        ("sub/note", "note"),
        ("sub/sub/note", "sub/note"),
        ("/elsewhere/note", "/elsewhere/note"),
        ("note", "note"),
    ] {
        let mut deferred = vec![];
        pty.apply_run_instruction(
            Some(Run::EditFile(input.into(), Some(3), Some("sub".into()))),
            TerminalAction::RunCommand(RunCommand::default()),
            &mut deferred,
        )
        .unwrap()
        .unwrap();
        let TerminalAction::OpenFile(payload) = &deferred[0].terminal_action else {
            panic!("expected an editor launch")
        };
        assert_eq!(payload.path, Path::new(expected));
        assert_eq!(payload.cwd.as_deref(), Some(Path::new("sub")));
        assert_eq!(payload.line_number, Some(3));
    }
}

fn layout_reservation(tab: &Arc<()>, adoption: Option<&str>) -> NotificationEnd {
    let mut tx = NotificationEnd::detached();
    tx.layout_tab = Some(Box::new(yinz_bus::route::LayoutReservation {
        lifetime: Arc::downgrade(tab),
        adoption: adoption.map(str::to_owned),
    }));
    tx
}

#[test]
fn an_ordinary_new_tab_cannot_consume_a_warp_claim_after_tab_id_reuse() {
    let os = MockOsApi::new();
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(os);
    let tab = TabId::new(7);
    let expired = layout_reservation(&Arc::new(()), None);
    let active = Arc::new(());
    // The claim takes the direct route to PTY. The previous NewTab, delayed by
    // plugin loading, can still arrive on that same channel afterwards.
    pty.adopted_tabs.insert(
        "incoming".into(),
        (
            vec![AdoptedTabTerminal {
                terminal_id: TERMINAL_41,
                cmd: RunCommand::default(),
                held: None,
                agent: None,
                agent_input: None,
                child_exit_status: None,
                replay: vec![],
                caption: None,
            }],
            vec![],
        ),
    );
    for reservation in [expired, layout_reservation(&active, None)] {
        let closed = reservation.layout_lifetime().unwrap().upgrade().is_none();
        pty.spawn_terminals_for_layout(
            None,
            TiledPaneLayout::default(),
            vec![],
            Some(TerminalAction::RunCommand(RunCommand::default())),
            HashMap::new(),
            None,
            tab,
            false,
            true,
            CLIENT_1,
            Some(reservation),
        )
        .unwrap();
        assert_eq!(
            pty.adopted_tabs.len(),
            1,
            "the incoming tab must keep its claim"
        );
        let received = drain_screen(&screen_rx);
        if closed {
            assert!(received.is_empty());
            assert!(pty.pending_terminal_spawns.is_empty());
        } else {
            assert!(received.iter().any(|instruction| matches!(
                instruction, ScreenInstruction::ApplyLayout(request)
                    if request.adopted_terminals.is_empty()
            )));
        }
    }
}

#[test]
fn a_cancelled_warp_claim_cannot_relaunch_the_transferred_command() {
    let (mut pty, _plugin_rx, screen_rx) = make_pty_with_screen_receiver(MockOsApi::new());
    pty.adopted_tabs
        .insert("replacement".into(), (vec![], vec![]));
    pty.spawn_terminals_for_layout(
        None,
        TiledPaneLayout {
            run: Some(Run::Command(RunCommand::new("job".into()))),
            ..Default::default()
        },
        vec![],
        Some(TerminalAction::RunCommand(RunCommand::default())),
        HashMap::new(),
        None,
        TabId::new(7),
        false,
        true,
        CLIENT_1,
        Some(layout_reservation(&Arc::new(()), Some("cancelled"))),
    )
    .unwrap();
    assert!(pty.adopted_tabs.contains_key("replacement"));
    assert!(drain_screen(&screen_rx).is_empty());
    assert!(pty.pending_terminal_spawns.is_empty());
}

/// The screen hears either way, so an app without a pane does not wait for one.
#[test]
fn app_pane_gets_a_terminal_without_a_process() {
    use yinz_types::app_pane::AppPaneId;
    let app = AppPaneId::new(7);
    for fail in [false, true] {
        let mock = MockOsApi::new();
        *mock.fail_reservations.lock().unwrap() = fail;
        let (mut pty, _plugins, screen) = make_pty_with_screen_receiver(mock.clone());
        let (to_pty, pty_rx) = channels::unbounded();
        let to_pty = SenderWithContext::new(to_pty);
        let mut bus = Bus::new(
            vec![pty_rx],
            None,
            None,
            None,
            None,
            None,
            None,
            pty.bus.os_input.take(),
        );
        bus.senders = pty.bus.senders.clone();
        pty.bus = bus;
        let thread = std::thread::spawn(move || pty_thread_main(pty, Box::default()).unwrap());
        to_pty.send(PtyInstruction::ReserveAppPane(app)).unwrap();
        let (event, _) = screen
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let ScreenInstruction::AppPaneReserved(named, terminal) = event else {
            panic!("the screen heard something else");
        };
        assert_eq!(named, app);
        assert_eq!(terminal.is_none(), fail);
        assert_eq!(
            *mock.app_terminals.lock().unwrap(),
            terminal.into_iter().collect::<Vec<_>>()
        );
        to_pty.send(PtyInstruction::Exit).unwrap();
        thread.join().unwrap();
        assert!(mock.rerun_commands().is_empty());
    }
}

/// An updated server gives the same terminal back to the app instead of holding a command in it.
#[test]
fn app_pane_keeps_its_terminal_in_a_session_update() {
    use yinz_types::app_pane::{AppPane, AppPaneId};
    let mock = MockOsApi::new();
    let (mut pty, _plugins, _screen) = make_pty_with_screen_receiver(mock.clone());
    let mut app = held_migration_pane("");
    app.held.as_mut().unwrap().app = Some(AppPane::new(AppPaneId::new(7), "editor"));
    let payload = WarpedTab {
        tiled_panes: vec![app, held_migration_pane("sh")],
        ..Default::default()
    };
    let adopted = pty.adopt_tab(&payload).unwrap();
    assert_eq!(
        *mock.app_terminals.lock().unwrap(),
        [adopted.tiled[0].terminal_id]
    );
    assert!(mock.rerun_commands().is_empty());
}
