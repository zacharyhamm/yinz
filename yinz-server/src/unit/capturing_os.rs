//! The OS API the route-thread tests hand to `route_thread_main`.

use crate::os_input_output::AsyncReader;
use crate::panes::PaneId;
use crate::ClientId;
use interprocess::local_socket::Stream as LocalSocketStream;
use std::collections::HashMap;
use std::path::PathBuf;
use yinz_bus::os_input_output::{
    ClientTransport, RemotePanes, ServerEnvironment, SupervisorThemeHooks, TerminalIo,
    TerminalProcesses, TerminalSupervision,
};
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, ServerToClientMsg};
use yinz_runtime::errors::prelude::*;
use yinz_test_support::Watched;
use yinz_types::data::Palette;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::internal_ids::{ProcessId, TerminalId};

/// Every message the route thread sent to each client, shared with the `CapturingOs` that
/// records them.
type CapturedClientMessages = Watched<HashMap<ClientId, Vec<ServerToClientMsg>>>;

/// An OS API that records what a route thread sends its client. Clones share the record, so a
/// test keeps one and hands the route thread another. Nothing else is reachable from the route
/// threads these tests run, and reaching anything else is the failure.
#[derive(Clone, Default)]
pub(crate) struct CapturingOs {
    pub(crate) server_to_client_messages: CapturedClientMessages,
    pub(crate) on_remove: Option<std::sync::Arc<dyn Fn(ClientId) + Send + Sync>>,
    pub(crate) fail_client: Option<ClientId>,
    pub(crate) refused: Watched<Option<(ClientId, u64, std::time::Instant)>>,
    pub(crate) removed_clients: Watched<Vec<ClientId>>,
    /// The runtime context session init handed the OS.
    pub(crate) runtime_context: Watched<Option<std::sync::Arc<yinz_runtime::RuntimeContext>>>,
}

impl SupervisorThemeHooks for CapturingOs {}

impl TerminalIo for CapturingOs {
    fn set_terminal_size_using_terminal_id(
        &self,
        _: TerminalId,
        _: u16,
        _: u16,
        _: Option<u16>,
        _: Option<u16>,
    ) -> Result<()> {
        panic!("unexpected call to set_terminal_size_using_terminal_id in test")
    }
    fn write_to_tty_stdin(&self, _: TerminalId, _: &[u8]) -> Result<usize> {
        panic!("unexpected call to write_to_tty_stdin in test")
    }
    fn tcdrain(&self, _: TerminalId) -> Result<()> {
        panic!("unexpected call to tcdrain in test")
    }
}

impl TerminalProcesses for CapturingOs {
    fn spawn_terminal(
        &self,
        _: TerminalAction,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to spawn_terminal in test")
    }
    fn kill(&self, _: ProcessId) -> Result<()> {
        panic!("unexpected call to kill in test")
    }
    fn force_kill(&self, _: ProcessId) -> Result<()> {
        panic!("unexpected call to force_kill in test")
    }
    fn send_sigint(&self, _: ProcessId) -> Result<()> {
        panic!("unexpected call to send_sigint in test")
    }
    fn send_sigcont(&self, _: ProcessId) -> Result<()> {
        panic!("unexpected call to send_sigcont in test")
    }
    fn re_run_command_in_terminal(
        &self,
        _: TerminalId,
        _: RunCommand,
        _: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to re_run_command_in_terminal in test")
    }
    fn clear_terminal_id(&self, _: TerminalId) -> Result<()> {
        panic!("unexpected call to clear_terminal_id in test")
    }
}

impl TerminalSupervision for CapturingOs {
    fn set_runtime_context(&self, context: std::sync::Arc<yinz_runtime::RuntimeContext>) {
        *self.runtime_context.lock() = Some(context);
    }
}

impl RemotePanes for CapturingOs {}

impl ClientTransport for CapturingOs {
    fn native_drain(&self, client: ClientId) -> Option<(u64, std::time::Instant)> {
        self.refused
            .lock()
            .filter(|(id, _, _)| *id == client)
            .map(|(_, h, at)| (h, at))
    }
    fn abort_native_drain(&self, client: ClientId, observed: Option<std::time::Instant>) -> bool {
        let mut drain = self.refused.lock();
        if drain.is_some_and(|(id, _, at)| id == client && observed.is_none_or(|o| o == at)) {
            *drain = None;
            true
        } else {
            false
        }
    }
    fn send_to_client(&self, client_id: ClientId, msg: ServerToClientMsg) -> Result<()> {
        if self.native_drain(client_id).is_some() {
            return Err(YinzError::NativeOutputSealed { client_id }.into());
        }
        if self.fail_client == Some(client_id) {
            return Err(anyhow!("client disconnected"));
        }
        self.server_to_client_messages
            .lock()
            .entry(client_id)
            .or_default()
            .push(msg);
        Ok(())
    }
    fn new_client(
        &mut self,
        _: ClientId,
        _: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>> {
        panic!("unexpected call to new_client in test")
    }
    fn remove_client(&mut self, client_id: ClientId) -> Result<()> {
        if let Some(observer) = &self.on_remove {
            observer(client_id);
        }
        self.removed_clients.lock().push(client_id);
        Ok(())
    }
}

impl ServerEnvironment for CapturingOs {
    fn load_palette(&self) -> Palette {
        panic!("unexpected call to load_palette in test")
    }
    fn get_cwd(&self, _: ProcessId) -> Option<PathBuf> {
        panic!("unexpected call to get_cwd in test")
    }
    fn write_to_file(&mut self, _: String, _: Option<String>) -> Result<()> {
        panic!("unexpected call to write_to_file in test")
    }
}
