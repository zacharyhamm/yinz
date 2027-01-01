use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use interprocess::local_socket::Stream as LocalSocketStream;
use yinz_runtime::errors::prelude::*;
use yinz_server::os_input_output::{
    AdoptedTerminal, AsyncReader, ClientTransport, RemoteEndpoint, RemotePanes, ResolvedSpawn,
    ServerEnvironment, SupervisorThemeHooks, TerminalIo, TerminalProcesses, TerminalSourceRef,
    TerminalSupervision,
};
use yinz_server::panes::PaneId;
use yinz_server::pty_host::client::{ReleasedPane, ReleasedPtyHost, ReleasedRemotePane};
use yinz_server::{ClientId, TerminalId};
use yinz_types::data::RemotePaneHandoff;
use yinz_types::internal_ids::{ProcessId, SupervisorId};
use yinz_types::style::default_palette;
use yinz_types::style::Palette;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason,
    yinz_ipc::ipc::IpcReceiverWithContext, yinz_ipc::ipc::IpcSenderWithContext,
    yinz_ipc::ipc::ServerToClientMsg,
};
use {yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction};

use crate::fake_pty::{SharedPtys, FAKE_PID_BASE};

#[cfg(test)]
#[path = "unit/fake_server_os_api.rs"]
mod tests;

#[derive(Clone)]
struct NonBlockingClientSender {
    buffer_tx: crossbeam::channel::Sender<ServerToClientMsg>,
}

impl NonBlockingClientSender {
    fn new(mut ipc_sender: IpcSenderWithContext<ServerToClientMsg>) -> Self {
        let (buffer_tx, buffer_rx) = crossbeam::channel::bounded::<ServerToClientMsg>(5000);
        std::thread::Builder::new()
            .name("non_blocking_client_sender".to_string())
            .spawn(move || {
                for msg in buffer_rx.iter() {
                    if ipc_sender.send_server_msg(msg).is_err() {
                        break;
                    }
                }
                // Match the real client writer's final reply when its queue closes.
                let _ = ipc_sender.send_server_msg(ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Disconnect,
                });
            })
            .unwrap();
        NonBlockingClientSender { buffer_tx }
    }
}

/// The last resize each fake pty was told about, mirroring the real server's cache.
type CachedResizes = Arc<Mutex<Option<BTreeMap<TerminalId, CachedResize>>>>;
/// Columns, rows and the pixel width and height, if they are known.
type CachedResize = (u16, u16, Option<(u16, u16)>);

#[derive(Clone, Default)]
pub struct FakeServerOsApi {
    pub shared_ptys: SharedPtys,
    resolved_actions: Arc<Mutex<HashMap<TerminalId, TerminalAction>>>,
    non_blocking_client_senders: Arc<Mutex<HashMap<ClientId, NonBlockingClientSender>>>,
    fake_filesystem: Arc<Mutex<HashMap<String, String>>>,
    // mirrors the resize caching of the real ServerOsInputOutput, so that tests see the same
    // resizes a real pane's pty would
    cached_resizes: CachedResizes,
    /// The folder each fake pane was spawned in, keyed by its child pid, so that
    /// `get_cwd` answers the way a real one does. Without it every pane looks
    /// like it is nowhere, and anything that reads a pane's folder — project
    /// detection above all — cannot be tested end to end.
    cwds: Arc<Mutex<HashMap<ProcessId, PathBuf>>>,
    orphan_sweeps: Arc<Mutex<Vec<String>>>,
    orphan_sweep_error: Arc<Mutex<Option<String>>>,
    metadata_barrier: Arc<Mutex<Option<Barrier>>>,
    client_log_barrier: Arc<Mutex<Option<Barrier>>>,
    /// Treat this server like a production one, which refuses to run SDK builtins from an
    /// executable that is not its own.
    pub refuse_sdk_builtins: bool,
    #[cfg(test)]
    pub(crate) agent_report: Arc<Mutex<Option<yinz_server::pty_host::client::AgentReportCb>>>,
}

struct Barrier {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl Barrier {
    /// Holds the next thread that calls [`Self::pass`] on `barrier`. Returns what says that it got
    /// there, and what lets it go on.
    fn arm(
        barrier: &Mutex<Option<Barrier>>,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, reached) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        *barrier.lock().unwrap() = Some(Barrier {
            entered,
            release: released,
        });
        (reached, release)
    }

    fn pass(barrier: &Mutex<Option<Barrier>>) {
        let barrier = barrier.lock().unwrap().take();
        if let Some(barrier) = barrier {
            barrier.entered.send(()).unwrap();
            barrier
                .release
                .recv_timeout(crate::default_timeout())
                .unwrap();
        }
    }
}

impl FakeServerOsApi {
    pub fn hold_next_metadata_collection(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        Barrier::arm(&self.metadata_barrier)
    }
    pub fn hold_next_client_log(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        Barrier::arm(&self.client_log_barrier)
    }
    pub fn set_orphan_sweep_error(&self, error: String) {
        *self.orphan_sweep_error.lock().unwrap() = Some(error);
    }

    pub fn orphan_sweeps(&self) -> Vec<String> {
        self.orphan_sweeps.lock().unwrap().clone()
    }

    pub fn written_files(&self) -> HashMap<String, String> {
        self.fake_filesystem.lock().unwrap().clone()
    }

    pub fn connected_client_count(&self) -> usize {
        self.non_blocking_client_senders.lock().unwrap().len()
    }
}

impl SupervisorThemeHooks for FakeServerOsApi {
    fn retain_agent_theme(
        &self,
        terminal_id: TerminalId,
        event: yinz_types::agent::theme::AgentThemeEvent,
    ) -> Result<()> {
        self.shared_ptys.retain_agent_theme(terminal_id, event);
        Ok(())
    }
    fn detected_agent_theme(
        &self,
        terminal_id: TerminalId,
        _child_pid: ProcessId,
    ) -> Option<yinz_types::agent::theme::DetectedAgentTheme> {
        self.shared_ptys.detected_theme(terminal_id)
    }
}

impl TerminalIo for FakeServerOsApi {
    fn set_terminal_size_using_terminal_id(
        &self,
        id: TerminalId,
        cols: u16,
        rows: u16,
        width_in_pixels: Option<u16>,
        height_in_pixels: Option<u16>,
    ) -> Result<()> {
        let pixels = width_in_pixels.zip(height_in_pixels);
        if let Some(cached_resizes) = self.cached_resizes.lock().unwrap().as_mut() {
            cached_resizes.insert(id, (cols, rows, pixels));
            return Ok(());
        }
        self.shared_ptys.set_pixel_size(id, pixels);
        self.shared_ptys.set_size(id, cols, rows);
        Ok(())
    }
    fn cache_resizes(&mut self) {
        let mut cached_resizes = self.cached_resizes.lock().unwrap();
        if cached_resizes.is_none() {
            *cached_resizes = Some(BTreeMap::new());
        }
    }
    fn apply_cached_resizes(&mut self) -> Vec<(TerminalId, u16, u16)> {
        let cached_resizes = self.cached_resizes.lock().unwrap().take();
        let cached_resizes = cached_resizes.unwrap_or_default();
        for (terminal_id, (cols, rows, pixels)) in &cached_resizes {
            self.shared_ptys.set_pixel_size(*terminal_id, *pixels);
            self.shared_ptys.set_size(*terminal_id, *cols, *rows);
        }
        cached_resizes
            .into_iter()
            .map(|(terminal_id, (cols, rows, _))| (terminal_id, cols, rows))
            .collect()
    }
    fn write_to_tty_stdin(&self, terminal_id: TerminalId, buf: &[u8]) -> Result<usize> {
        self.shared_ptys
            .append_stdin(terminal_id, buf)
            .with_context(|| format!("no fake pty for terminal id {terminal_id}"))
    }
    fn tcdrain(&self, _terminal_id: TerminalId) -> Result<()> {
        Ok(())
    }
}

impl TerminalProcesses for FakeServerOsApi {
    fn spawn_terminal(
        &self,
        terminal_action: TerminalAction,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _default_editor: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        let terminal_id = self.shared_ptys.next_terminal_id();
        self.spawn_with_id(terminal_id, terminal_action, quit_cb)
    }
    /// A remote pane is spawned in two steps like the real one, so the pty
    /// thread's deferred path is exercised; here both steps are immediate and
    /// the pane is a fake pty like any other, remembered with its target so
    /// the warp fakes can tell it is remote.
    fn resolve_spawn(
        &self,
        terminal_id: TerminalId,
        terminal_action: TerminalAction,
        _default_editor: Option<PathBuf>,
        _report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        self.resolved_actions
            .lock()
            .unwrap()
            .insert(terminal_id, terminal_action.clone());
        let command = match terminal_action {
            TerminalAction::RunCommand(command) => command,
            TerminalAction::OpenFile(payload) => RunCommand {
                cwd: payload.cwd,
                ..Default::default()
            },
        };
        Ok(ResolvedSpawn {
            terminal_id,
            initial_size: None,
            rerun_command: command.clone(),
            endpoint: Some(RemoteEndpoint {
                host: command.target.display().unwrap_or_default(),
                ssh_options: Default::default(),
            }),
            command,
        })
    }
    fn spawn_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        self.spawn_with_id(
            resolved.terminal_id,
            self.resolved_actions
                .lock()
                .unwrap()
                .remove(&resolved.terminal_id)
                .unwrap_or(TerminalAction::RunCommand(resolved.command)),
            quit_cb,
        )
    }
    fn resolve_rerun(
        &self,
        terminal_id: TerminalId,
        command: RunCommand,
        _report_progress: &mut dyn FnMut(&str),
    ) -> Result<ResolvedSpawn> {
        Ok(ResolvedSpawn {
            terminal_id,
            initial_size: None,
            rerun_command: command.clone(),
            endpoint: Some(RemoteEndpoint {
                host: command.target.display().unwrap_or_default(),
                ssh_options: Default::default(),
            }),
            command,
        })
    }
    fn rerun_resolved(
        &self,
        resolved: ResolvedSpawn,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        self.re_run_command_in_terminal(resolved.terminal_id, resolved.command, quit_cb)
    }
    fn reserve_terminal_id(&self) -> Result<TerminalId> {
        let terminal_id = self.shared_ptys.next_terminal_id();
        let _ = self.shared_ptys.register(terminal_id, None, None);
        Ok(terminal_id)
    }
    fn kill(&self, pid: ProcessId) -> Result<()> {
        self.shared_ptys.exit_terminal(
            TerminalId::new(pid.get().saturating_sub(FAKE_PID_BASE)),
            None,
        );
        Ok(())
    }
    fn force_kill(&self, pid: ProcessId) -> Result<()> {
        self.shared_ptys.exit_terminal(
            TerminalId::new(pid.get().saturating_sub(FAKE_PID_BASE)),
            None,
        );
        Ok(())
    }
    fn send_sigint(&self, pid: ProcessId) -> Result<()> {
        self.shared_ptys.exit_terminal(
            TerminalId::new(pid.get().saturating_sub(FAKE_PID_BASE)),
            None,
        );
        Ok(())
    }
    /// Nothing here is ever really stopped, so there is nothing to continue.
    fn send_sigcont(&self, _pid: ProcessId) -> Result<()> {
        Ok(())
    }
    fn re_run_command_in_terminal(
        &self,
        terminal_id: TerminalId,
        run_command: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        let fake_async_reader = self.shared_ptys.rerun(terminal_id, run_command, quit_cb);
        Ok((
            fake_async_reader,
            Some(ProcessId::new(FAKE_PID_BASE + terminal_id.get())),
        ))
    }
    fn clear_terminal_id(&self, terminal_id: TerminalId) -> Result<()> {
        self.shared_ptys.remove(terminal_id);
        Ok(())
    }
}

impl TerminalSupervision for FakeServerOsApi {
    fn terminal_source_ref(&self, id: TerminalId) -> Option<TerminalSourceRef> {
        self.shared_ptys
            .read(|registry| registry.fake_pty_states.get(&id)?.pane_ref.clone())
    }

    fn question_supervisor(&self, id: TerminalId) -> Option<String> {
        match self.terminal_source_ref(id)? {
            TerminalSourceRef::Supervisor(reference) => Some(reference.to_string()),
            TerminalSourceRef::Opaque(_) => None,
        }
    }

    fn terminal_for_pane_ref(
        &self,
        reference: &yinz_types::internal_ids::SupervisorId,
    ) -> Result<Option<TerminalId>> {
        let reference = TerminalSourceRef::Supervisor(reference.clone());
        Ok(self.shared_ptys.read(|registry| {
            registry
                .fake_pty_states
                .iter()
                .find_map(|(id, pane)| (pane.pane_ref.as_ref() == Some(&reference)).then_some(*id))
        }))
    }
    #[cfg(test)]
    fn set_agent_report_callback(&self, callback: yinz_server::pty_host::client::AgentReportCb) {
        *self.agent_report.lock().unwrap() = Some(callback);
    }
    fn terminate_orphaned_pty_hosts(
        &self,
        session: &str,
        _progress: &mut dyn FnMut(),
    ) -> Result<()> {
        self.orphan_sweeps.lock().unwrap().push(session.to_owned());
        if let Some(error) = self.orphan_sweep_error.lock().unwrap().as_ref() {
            bail!("{error}");
        }
        Ok(())
    }
    fn check_terminal_can_be_warped(&self, terminal_id: TerminalId) -> Result<()> {
        self.shared_ptys
            .check_can_be_warped(terminal_id)
            .map_err(|e| anyhow!("{e}"))
    }
    fn release_terminal_for_warp(
        &self,
        terminal_id: TerminalId,
        _budget: Duration,
    ) -> Result<ReleasedPane> {
        // A release rigged to fail models the one case the pre-flight check
        // cannot rule out: a broker that says yes to being asked and then does
        // not confirm the handoff.
        if self.shared_ptys.release_is_rigged_to_fail(terminal_id) {
            return Err(anyhow!(
                "the supervisor for pane {terminal_id} did not confirm the handoff"
            ));
        }
        // A pane whose command names another machine has no local supervisor to
        // hand over, so what it releases is a broker address rather than a
        // socket. Asked before the release, because releasing is what removes
        // the state the answer comes from.
        if let Some(host) = self.shared_ptys.remote_host_of(terminal_id) {
            let pane_token = self
                .shared_ptys
                .release_remote_for_warp(terminal_id)
                .with_context(|| format!("no fake pty for remote terminal id {terminal_id}"))?;
            return Ok(ReleasedPane::Remote(ReleasedRemotePane {
                discarded_input: 0,
                host,
                pane_token,
                // The fake's output goes down a channel that travels with the
                // pane's state, so there is no byte stream to resume from and
                // nothing to count. A real one carries the reader's tally here.
                received: 0,
                cmd: self
                    .shared_ptys
                    .run_command_of(terminal_id)
                    .unwrap_or_default(),
            }));
        }
        let control_socket = self
            .shared_ptys
            .release_for_warp(terminal_id)
            .with_context(|| format!("no fake pty for terminal id {terminal_id}"))?;
        Ok(ReleasedPane::Local(ReleasedPtyHost {
            host_id: SupervisorId::new(format!("fake-pty-host-{terminal_id}")),
            host_pid: ProcessId::new(FAKE_PID_BASE + terminal_id.get()),
            control_socket: Some(control_socket),
        }))
    }
    fn adopt_remote_terminal(
        &self,
        handoff: &RemotePaneHandoff,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let adopted = self
            .shared_ptys
            .adopt_remote_for_warp(&handoff.pane_token, quit_cb)
            .with_context(|| {
                format!(
                    "{} is not holding a pane called '{}'",
                    handoff.host, handoff.pane_token
                )
            })?;
        Ok(AdoptedTerminal {
            terminal_id: adopted.terminal_id,
            reader: adopted.reader,
            // None, as a real remote pane's is: a pid from another machine names
            // an unrelated local process. This is the fake's half of what keeps
            // an adopted remote pane out of `id_to_child_pid`.
            child_pid: None,
            cmd: adopted.run_command,
            buffered: Vec::new(),
            child_exit_status: adopted.child_exit_status,
        })
    }
    fn adopt_terminal(
        &self,
        control_socket: &Path,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<AdoptedTerminal> {
        let adopted = self
            .shared_ptys
            .adopt_for_warp(control_socket, quit_cb)
            .with_context(|| format!("no supervisor is waiting at {}", control_socket.display()))?;
        // The pane's folder follows it: `get_cwd` is answered out of a map keyed
        // by child pid, and this session has never seen this pane before.
        if let Some(cwd) = adopted.run_command.cwd.clone() {
            self.cwds.lock().unwrap().insert(
                ProcessId::new(FAKE_PID_BASE + adopted.terminal_id.get()),
                cwd,
            );
        }
        Ok(AdoptedTerminal {
            terminal_id: adopted.terminal_id,
            reader: adopted.reader,
            // Renumbered with the terminal id, as every other fake pid is. A real
            // warp keeps the child's pid, which is the evidence that the process
            // survived; here the evidence is that the pty *state* travelled -
            // its stdin, its sizes, the command it was spawned with - and that it
            // was never told to exit.
            child_pid: Some(ProcessId::new(FAKE_PID_BASE + adopted.terminal_id.get())),
            cmd: adopted.run_command,
            // Not modelled: a real supervisor buffers what the child wrote while
            // nobody was attached. The fake has no way to be written to while it
            // is detached, so there is never anything to replay.
            buffered: Vec::new(),
            child_exit_status: adopted.child_exit_status,
        })
    }
}

impl RemotePanes for FakeServerOsApi {
    fn remote_pane_host(&self, id: TerminalId) -> Option<String> {
        self.shared_ptys.remote_host_of(id)
    }
    fn is_remote_pane(&self, id: TerminalId) -> bool {
        self.remote_pane_host(id).is_some()
    }
    fn remote_pane_ids(&self) -> Vec<TerminalId> {
        let ids = self
            .shared_ptys
            .read(|r| r.fake_pty_states.keys().copied().collect::<Vec<_>>());
        ids.into_iter()
            .filter(|id| self.is_remote_pane(*id))
            .collect()
    }
    fn remote_pane_status(
        &self,
        id: TerminalId,
    ) -> Option<yinz_server::os_input_output::RemoteStatus> {
        let command = self.shared_ptys.run_command_of(id)?;
        command.target.display()?;
        Some(yinz_server::os_input_output::RemoteStatus {
            cwd: command.cwd.map(|p| p.to_string_lossy().into_owned()),
            shell_argv: self.shared_ptys.process_commands().remove(&id),
            foreground_argv: self.shared_ptys.foreground_commands().remove(&id),
            ..Default::default()
        })
    }
}

impl ClientTransport for FakeServerOsApi {
    fn send_to_client(&self, client_id: ClientId, msg: ServerToClientMsg) -> Result<()> {
        if matches!(msg, ServerToClientMsg::Log { .. }) {
            Barrier::pass(&self.client_log_barrier);
        }
        if let Some(non_blocking_client_sender) = self
            .non_blocking_client_senders
            .lock()
            .unwrap()
            .get(&client_id)
        {
            non_blocking_client_sender
                .buffer_tx
                .try_send(msg)
                .with_context(|| format!("failed to buffer message for client {client_id}"))?;
        }
        Ok(())
    }
    fn new_client(
        &mut self,
        client_id: ClientId,
        stream: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>> {
        let ipc_receiver = IpcReceiverWithContext::new(stream);
        let non_blocking_client_sender = NonBlockingClientSender::new(
            ipc_receiver
                .get_sender()
                .context("failed to clone server socket")?,
        );
        self.non_blocking_client_senders
            .lock()
            .unwrap()
            .insert(client_id, non_blocking_client_sender);
        Ok(ipc_receiver)
    }
    fn remove_client(&mut self, client_id: ClientId) -> Result<()> {
        self.non_blocking_client_senders
            .lock()
            .unwrap()
            .remove(&client_id);
        Ok(())
    }
}

impl ServerEnvironment for FakeServerOsApi {
    fn load_palette(&self) -> Palette {
        default_palette()
    }
    fn uses_test_companion(&self) -> bool {
        !self.refuse_sdk_builtins
    }
    fn get_cwd(&self, pid: ProcessId) -> Option<PathBuf> {
        self.cwds.lock().unwrap().get(&pid).cloned()
    }
    fn get_cwds(
        &self,
        pids: Vec<ProcessId>,
    ) -> (HashMap<ProcessId, PathBuf>, HashMap<ProcessId, Vec<String>>) {
        Barrier::pass(&self.metadata_barrier);
        // A fake pane runs no process of its own, so both halves are answered from
        // what it was spawned with rather than from the OS. The command half used
        // to be left empty, which left every pane looking like it ran nothing —
        // and agent detection reads exactly that.
        let process_commands = self.shared_ptys.process_commands();
        let cwds = self.cwds.lock().unwrap();
        let mut found_cwds = HashMap::new();
        let mut found_cmds = HashMap::new();
        for pid in pids {
            if let Some(cwd) = cwds.get(&pid) {
                found_cwds.insert(pid, cwd.clone());
            }
            if let Some(command) = pid
                .get()
                .checked_sub(FAKE_PID_BASE)
                .and_then(|terminal_id| process_commands.get(&TerminalId::new(terminal_id)))
            {
                found_cmds.insert(pid, command.clone());
            }
        }
        (found_cwds, found_cmds)
    }
    /// What holds each pane's tty foreground. Keyed by terminal id, as the real
    /// one is — it reaches the foreground process group through `tcgetpgrp`, not
    /// through the pane's own pid.
    fn get_foreground_cmds(
        &self,
        panes: &[(TerminalId, ProcessId)],
        _post_hook: &Option<String>,
    ) -> HashMap<TerminalId, Vec<String>> {
        let foreground_commands = self.shared_ptys.foreground_commands();
        panes
            .iter()
            .filter_map(|(terminal_id, _shell_pid)| {
                Some((*terminal_id, foreground_commands.get(terminal_id)?.clone()))
            })
            .collect()
    }
    fn write_to_file(&mut self, buf: String, file: Option<String>) -> Result<()> {
        if let Some(file) = file {
            self.fake_filesystem.lock().unwrap().insert(file, buf);
        }
        Ok(())
    }
}

impl FakeServerOsApi {
    fn spawn_with_id(
        &self,
        terminal_id: TerminalId,
        terminal_action: TerminalAction,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        let opened_file_contents = match &terminal_action {
            TerminalAction::OpenFile(payload) => self
                .fake_filesystem
                .lock()
                .unwrap()
                .get(&payload.path.to_string_lossy().to_string())
                .cloned(),
            _ => None,
        };
        let requested_cwd = match &terminal_action {
            TerminalAction::RunCommand(run_command) => run_command.cwd.clone(),
            TerminalAction::OpenFile(payload) => payload.cwd.clone(),
        };
        if let Some(cwd) = requested_cwd {
            self.cwds
                .lock()
                .unwrap()
                .insert(ProcessId::new(FAKE_PID_BASE + terminal_id.get()), cwd);
        }
        let fake_async_reader =
            self.shared_ptys
                .register(terminal_id, Some(terminal_action), Some(quit_cb));
        if let Some(contents) = opened_file_contents {
            let contents_with_carriage_returns =
                contents.replace("\r\n", "\n").replace('\n', "\r\n");
            self.shared_ptys
                .write_output(terminal_id, contents_with_carriage_returns.as_bytes());
        }
        Ok((
            terminal_id,
            fake_async_reader,
            Some(ProcessId::new(FAKE_PID_BASE + terminal_id.get())),
        ))
    }
}
