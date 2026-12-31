#![cfg_attr(not(test), deny(clippy::unwrap_used))]

#[cfg(target_os = "windows")]
compile_error!("Yinz does not support Windows");

pub use yinz_bus::os_input_output;
pub use yinz_panes::{pane, panes};
pub use yinz_terminal::output;
use yinz_types::internal_ids::TabPosition;
use yinz_types::render_negotiation::AttachmentGeneration;
use yinz_types::style::default_palette;

pub use yinz_bus::background_jobs;
pub(crate) use yinz_bus::global_async_runtime;
pub(crate) use yinz_plugin_host as plugins;
#[doc(hidden)]
pub use yinz_plugin_host::decode_web_request;
pub use yinz_plugin_host::inspect_agent_provider;
pub use yinz_plugin_host::testing as plugin_testing;
mod configuration;
use configuration::{
    rebind_client_keys, rebind_client_keys_guarded, reconfigure_all_clients, reconfigure_client,
    report_changes_in_config_file, SessionConfiguration,
};
mod input_layers;
mod locked_escape;
pub(crate) use yinz_bus::pty;
pub use yinz_plugin_host::{plugin_authoring, probe_manifest};
#[cfg(unix)]
pub use yinz_process::pty_host;
mod client_router;
mod update;
mod web;
pub(crate) use yinz_bus::pty_writer;
mod route;
pub(crate) use yinz_bus::screen;
pub(crate) use yinz_bus::server_instruction::ServerInstruction;
pub(crate) use yinz_bus::thread_bus;

use background_jobs::{background_jobs_main, BackgroundJob};
use log::info;
use pty_writer::{pty_writer_main, PtyWriteInstruction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, RwLock,
    },
    thread,
    time::Duration,
};

/// How long shutdown waits for queued client messages to reach their sockets.
/// Generous enough for a live client to drain, short enough that a wedged one
/// cannot keep the server process alive.
const CLIENT_WRITER_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a freshly started server waits for its first client before giving
/// up. Must exceed the client's own `CONNECT_TO_SERVER_TIMEOUT` (30s) with
/// margin, so the server never leaves before a slow client finishes connecting.
const FIRST_CLIENT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long session shutdown waits for the plugin thread. It exits once every plugin is
/// unloaded, and a plugin that is looping is cancelled first (`PluginEnv::cancel`) — but a
/// guest that never calls the host cannot be, and joining it without a bound once held a dead
/// session's process open indefinitely, with every hook client that connected piling up
/// behind the join. Past this the thread is abandoned and the exit goes on.
const PLUGIN_THREAD_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long session shutdown waits for the layout the session ends with to be saved. The save
/// passes through the screen and pty threads. When either is stuck the session ends without it,
/// and the previously saved layout stays.
const FINAL_SAVE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long shutdown waits for each thread that may be what held up the final save.
const STUCK_THREAD_EXIT_TIMEOUT: Duration = Duration::from_millis(500);
/// How long an ending session waits, before it gives up its socket, for the note that it ended
/// on purpose.
const ENDED_RUN_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a session whose last pane closed waits for the threads that report how blocking
/// commands ended. They know by then and only have to run, so this is reached only if one is stuck.
const BLOCKING_COMMAND_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// How many client connections the server will serve at once.
///
/// Every accepted connection costs two threads — the router that reads it and
/// the writer that answers it — and nothing in the accept path could ever say
/// no: `SessionState::new_client` hands out an id unconditionally. A server
/// that leaked connections therefore leaked threads without bound, and one
/// observed here reached 65,538 of them, at which point its listen backlog was
/// permanently full and a blocking `connect` to it never returned. That hung
/// every `yinz`, `yinz ls` and `yinz attach` on the machine, for every
/// unrelated session, because they all sweep the socket directory.
///
/// Far above any real load — a session has a handful of clients, plus the
/// short-lived `yinz action` and hook invocations passing through — so
/// reaching it means something is wrong, and refusing is strictly better than
/// the alternative of taking the whole machine's yinz down with it.
const MAX_CONCURRENT_CLIENT_CONNECTIONS: usize = 512;

/// How long a freshly accepted connection may stay silent before its router
/// gives up on it.
///
/// The cap above is only a fix if a slot cannot be held forever, and a peer
/// that connects and never writes would hold one exactly that long: the
/// router blocks reading it, and every `RemoveClient` — hence every
/// `shutdown_reads` that would unblock the router — is sent by the router
/// itself. So until the first message the read is bounded by this deadline,
/// after which the connection is treated as abandoned and its slot released.
///
/// Only the first message: every real client writes the moment it connects
/// (`AttachClient`, `ConnStatus`, an `Action`), and a later read must not be
/// bounded, because a deadline expiring halfway through a large frame would
/// desynchronise a connection that was merely slow. Equal to the client's
/// `CONNECT_TO_SERVER_TIMEOUT`, so it cannot fire on a client that is only
/// slow to be scheduled.
const FIRST_CLIENT_MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the accept loop pauses after an error before trying again, so that
/// a persistent failure (`EMFILE`, typically) does not become a spin.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

/// Holds one of the `MAX_CONCURRENT_CLIENT_CONNECTIONS` slots for as long as a
/// router thread lives.
///
/// A guard rather than a decrement at the end of the router, so that a router
/// which panics still gives its slot back — the panic hook turns a router panic
/// into a server error rather than an unwind that skips cleanup, but a leaked
/// slot would be permanent either way.
struct ConnectionSlot(Arc<AtomicUsize>);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
use yinz_runtime::envs;
use yinz_storage::data_access::DataAccess;

use yinz_types::input::cli_assets::CliAssets;

use crate::{
    os_input_output::ServerOsApi,
    panes::PaneId,
    plugins::{plugin_thread_main, PluginInstruction},
    pty::{get_default_shell, PtyInstruction},
    screen::ScreenInstruction,
    thread_bus::{Bus, ThreadSenders},
};
use route::{route_thread_main, NotificationEnd};
use yinz_config::config::FIRST_RUN_CONFIG;
use yinz_pty::{pty_thread_main, Pty};
use yinz_runtime::channels;
use yinz_runtime::channels::ChannelWithContext;
use yinz_runtime::channels::{SenderWithContext, Shutdown};
use yinz_runtime::errors::prelude::*;
use yinz_runtime::errors::FatalError;
use yinz_runtime::{RuntimeContext, RuntimePaths};
use yinz_screen::screen_thread_main;
use yinz_types::configuration::{ConfigurationSnapshot, Edit};
use yinz_types::diagnostics::ContextType;
use yinz_types::style::Style;
use {
    yinz_config::config::Config, yinz_ipc::ipc::ClientAttributes, yinz_ipc::ipc::ExitReason,
    yinz_ipc::ipc::ServerToClientMsg, yinz_runtime::consts::DEFAULT_SCROLL_BUFFER_SIZE,
    yinz_types::data::InputMode, yinz_types::input::actions::Action,
    yinz_types::input::command::TerminalAction, yinz_types::input::keybinds::Keybinds,
    yinz_types::input::layout::FloatingPaneLayout, yinz_types::input::layout::Layout,
    yinz_types::input::layout::PluginAlias, yinz_types::input::layout::Run,
    yinz_types::input::layout::RunPluginOrAlias, yinz_types::input::options::Options,
};

pub use yinz_types::internal_ids::{ClientId, PluginId, TerminalId};

pub(crate) struct SessionMetaData {
    shutdown: Shutdown,
    web_server: Option<yinz_web::WebServer>,
    pub senders: ThreadSenders,
    pub data_access: Arc<DataAccess>,
    pub default_shell: Option<TerminalAction>,
    pub current_input_modes: HashMap<ClientId, InputMode>,
    pub session_configuration: SessionConfiguration,
    pub effective_layout: Layout,
    pub key_passthrough_clients: HashMap<ClientId, PaneId>,
    pub locked_escapes: HashMap<ClientId, locked_escape::LockedEscape>,
    input_layers: input_layers::InputLayers,
    // Holds Locked through palette note editing; final dismissal resumes notification browsing.
    command_palette_restore_modes: HashMap<ClientId, InputMode>,
    pending_mouse_updates: Vec<(ClientId, bool)>,
    keyboards: HashMap<ClientId, KeyboardState>,
    screen_thread: Option<thread::JoinHandle<()>>,
    pty_thread: Option<thread::JoinHandle<()>>,
    plugin_thread: Option<thread::JoinHandle<()>>,
    pty_writer_thread: Option<thread::JoinHandle<()>>,
    final_save: FinalSave,
    background_jobs_thread: Option<thread::JoinHandle<()>>,
    config_file_path: Option<PathBuf>,
    /// The session's `--config-dir` / `YINZ_CONFIG_DIR`, kept so that a config reload can
    /// re-derive the folders that hang off it. Without it, reloading a config that does not
    /// name `user_plugin_dir` explicitly would wipe the one derived at startup.
    config_dir: Option<PathBuf>,
}

/// What a client's keyboard is known to express.
#[derive(Debug, Default)]
struct KeyboardState {
    navigation: bool,
    /// The client renders natively. It sends exact keys and never queries a terminal.
    native: bool,
    /// The terminal's last answer to the keyboard query.
    reported: Option<bool>,
    /// The capability the screen was last told.
    sent: Option<bool>,
}

impl SessionMetaData {
    /// Whether this client can send exact Kitty keyboard chords. The only place that decides it;
    /// the screen and plugins are told the result.
    fn keyboard_capability(&self, client_id: ClientId) -> bool {
        let Some(keyboard) = self.keyboards.get(&client_id) else {
            return false;
        };
        keyboard.native
            || (keyboard.reported == Some(true)
                && self
                    .session_configuration
                    .get_client_configuration(&client_id)
                    .options
                    .support_kitty_keyboard_protocol
                    != Some(false))
    }

    fn observe_native_decision(
        &mut self,
        client_id: ClientId,
        decision: &yinz_types::render_negotiation::Decision,
    ) {
        use yinz_types::render_negotiation::Decision;
        let native = match decision {
            Decision::Selected(_) => true,
            Decision::Withdrawn(_) => false,
            Decision::Rejected(_) => return,
        };
        let keyboard = self.keyboards.entry(client_id).or_default();
        keyboard.native = native;
        keyboard.navigation = matches!(decision, Decision::Selected(agreement) if agreement.features & yinz_types::render_negotiation::NAVIGATION != 0);
        self.publish_navigation(client_id);
        self.publish_keyboard_capability(client_id);
    }

    fn report_keyboard_support(&mut self, client_id: ClientId, supported: bool) {
        self.keyboards.entry(client_id).or_default().reported = Some(supported);
        self.publish_keyboard_capability(client_id);
    }

    fn publish_keyboard_capability(&mut self, client_id: ClientId) {
        let kitty = self.keyboard_capability(client_id);
        if let Some(keyboard) = self.keyboards.get_mut(&client_id)
            && keyboard.sent != Some(kitty)
        {
            keyboard.sent = Some(kitty);
            self.senders
                .send_to_screen(ScreenInstruction::SetKeyboardCapability { client_id, kitty })
                .context("reporting the client's keyboard capability")
                .non_fatal();
        }
    }

    /// A configuration change can enable or disable the protocol for any client.
    fn republish_keyboard_capabilities(&mut self) {
        let clients: Vec<_> = self.keyboards.keys().copied().collect();
        for client_id in clients {
            self.publish_navigation(client_id);
            self.publish_keyboard_capability(client_id);
        }
    }

    fn change_input_mode(
        &mut self,
        client_id: ClientId,
        input_mode: InputMode,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        self.locked_escapes.remove(&client_id);
        let input_mode = if self.command_palette_restore_modes.contains_key(&client_id) {
            InputMode::Locked
        } else {
            if input_mode != InputMode::Normal {
                self.input_layers.end_sequence(client_id);
            }
            input_mode
        };
        let base_mode = self
            .session_configuration
            .get_client_default_input_mode(&client_id);
        self.current_input_modes.insert(client_id, input_mode);
        self.publish_navigation(client_id);
        self.senders
            .send_to_screen(ScreenInstruction::ChangeMode(
                input_mode,
                Some(base_mode),
                client_id,
                completion,
            ))
            .context("changing client input mode")
    }

    fn set_command_palette_open(&mut self, client_id: ClientId, open: bool) -> Result<()> {
        let mode = if open {
            let previous_mode = self
                .current_input_modes
                .get(&client_id)
                .copied()
                .unwrap_or_else(|| {
                    self.session_configuration
                        .get_client_default_input_mode(&client_id)
                });
            self.command_palette_restore_modes
                .entry(client_id)
                .or_insert(
                    if matches!(previous_mode, InputMode::Locked | InputMode::Notifications) {
                        previous_mode
                    } else {
                        InputMode::Normal
                    },
                );
            InputMode::Locked
        } else if let Some(mode) = self.command_palette_restore_modes.remove(&client_id) {
            mode
        } else {
            return Ok(());
        };
        self.change_input_mode(client_id, mode, None)
            .context("updating command palette input lock")
    }

    pub fn get_client_keybinds_and_mode(
        &self,
        client_id: &ClientId,
    ) -> Option<(&Keybinds, &InputMode, InputMode)> {
        // (keybinds, current_input_mode,
        // default_input_mode)
        let client_keybinds = self.session_configuration.get_client_keybinds(client_id);
        let default_input_mode = self
            .session_configuration
            .get_client_default_input_mode(client_id);
        match self.current_input_modes.get(client_id) {
            Some(client_input_mode) => {
                Some((client_keybinds, client_input_mode, default_input_mode))
            },
            _ => None,
        }
    }
    pub fn remove_key_passthrough_client(&mut self, client_id: ClientId) {
        self.remove_key_passthrough_client_with_notify(client_id, true);
    }
    /// Drop the per-client state of a client that has gone. A pane it was passing keys through
    /// to hears that it lost focus.
    fn forget_client(&mut self, client_id: ClientId) {
        self.remove_key_passthrough_client(client_id);
        self.current_input_modes.remove(&client_id);
        self.command_palette_restore_modes.remove(&client_id);
        self.keyboards.remove(&client_id);
        self.input_layers.forget_client(client_id);
        self.pending_mouse_updates
            .retain(|(client, _)| *client != client_id);
        self.session_configuration.remove_client(client_id);
    }
    pub fn remove_key_passthrough_client_with_notify(
        &mut self,
        client_id: ClientId,
        notify_guest: bool,
    ) {
        self.locked_escapes.remove(&client_id);
        if let Some(pane_id) = self.key_passthrough_clients.remove(&client_id) {
            let pane_still_active = self.key_passthrough_clients.values().any(|p| *p == pane_id);
            if !pane_still_active
                && notify_guest
                && let PaneId::Terminal(terminal_id) = pane_id
            {
                let frame = yinz_ipc::nested_session::encode_frame(
                    &yinz_ipc::nested_session::NestedSessionMessage::FocusLost,
                );
                let _ = self.senders.send_to_pty_writer(PtyWriteInstruction::Write(
                    frame,
                    terminal_id,
                    None,
                ));
            }
        }
    }
    pub fn change_mode_for_all_clients(&mut self, input_mode: InputMode) {
        self.locked_escapes.clear();
        let all_clients: Vec<ClientId> = self.current_input_modes.keys().copied().collect();
        for client_id in all_clients {
            if !self.command_palette_restore_modes.contains_key(&client_id) {
                self.current_input_modes.insert(client_id, input_mode);
                if input_mode != InputMode::Normal {
                    self.input_layers.end_sequence(client_id);
                }
                self.publish_navigation(client_id);
            }
        }
    }
}

impl SessionMetaData {
    /// Queue the screen's and plugins' cleanup for a departed connection.
    /// A failed send means that consumer has already exited.
    fn detach_client(&self, client_id: ClientId) {
        self.senders
            .send_to_screen(ScreenInstruction::RemoveClient(client_id))
            .with_context(|| format!("removing client {client_id} from the screen"))
            .non_fatal();
        self.senders
            .send_to_plugin(PluginInstruction::RemoveClient(client_id))
            .with_context(|| format!("removing client {client_id} from the plugins"))
            .non_fatal();
    }
}

/// The save of the layout a session ends with. Periodic saves are a minute apart by default,
/// so without it a restored session would miss everything since the last of them.
#[derive(Default)]
struct FinalSave {
    /// Whether this session writes its layout to disk at all.
    enabled: bool,
    pending: Option<tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>>,
    timed_out: bool,
}

impl SessionMetaData {
    /// Ask for the final save. The screen handles it in order, so asking before the clients are
    /// removed keeps the focus they had.
    fn queue_final_save(&mut self) {
        if !self.final_save.enabled || self.final_save.pending.is_some() {
            return;
        }
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.final_save.pending = Some(receiver);
        self.senders
            .send_to_screen(ScreenInstruction::SaveEndingSession(NotificationEnd::new(
                sender,
            )))
            .context("saving the layout of the ending session")
            .non_fatal();
    }

    /// Wait for the final save, if one was asked for, calling `progress` about once a second.
    ///
    /// Must not run while the server's instruction receiver is connected and unread: the
    /// threads that save could be blocked sending to it.
    fn finish_final_save(&mut self, timeout: Duration, mut progress: impl FnMut()) {
        let Some(mut pending) = self.final_save.pending.take() else {
            return;
        };
        let started = std::time::Instant::now();
        while let Some(remaining) = timeout
            .checked_sub(started.elapsed())
            .filter(|remaining| !remaining.is_zero())
        {
            let slice = remaining.min(Duration::from_secs(1));
            let finished = global_async_runtime::get_tokio_runtime()
                .block_on(async { tokio::time::timeout(slice, &mut pending).await });
            if finished.is_ok() {
                log::info!("shutdown: final save finished at {:?}", started.elapsed());
                return;
            }
            progress();
        }
        log::error!(
            "the session's final layout was not saved within {timeout:?}; the previously saved \
             one stays (checkpoint {})",
            self.senders.session_checkpoint.progress()
        );
        self.senders.session_checkpoint.close();
        self.final_save.timed_out = true;
    }

    /// Wait for the note of `note_ended_session`, calling `progress` about once a second.
    ///
    /// A session with nothing to save finishes its final save at once, although a periodic
    /// checkpoint can be stuck. The note waits for the same writer, so it shows that too.
    fn finish_ended_run_note(
        &mut self,
        note: thread::JoinHandle<()>,
        timeout: Duration,
        mut progress: impl FnMut(),
    ) {
        let timeout = if self.final_save.timed_out {
            STUCK_THREAD_EXIT_TIMEOUT
        } else {
            timeout
        };
        let started = std::time::Instant::now();
        while let Some(remaining) = timeout
            .checked_sub(started.elapsed())
            .filter(|remaining| !remaining.is_zero())
        {
            if wait_until_finished(&note, remaining.min(Duration::from_secs(1))) {
                let _ = note.join();
                return;
            }
            progress();
        }
        log::error!(
            "could not record within {timeout:?} how the session ended, so it may be offered for \
             recovery, or for restoring if its panes moved away (checkpoint {})",
            self.senders.session_checkpoint.progress()
        );
        self.senders.session_checkpoint.close();
        self.final_save.timed_out = true;
    }
}

impl Drop for SessionMetaData {
    fn drop(&mut self) {
        let started = std::time::Instant::now();
        // The final save shows which sessions have a stuck thread. Waiting for one without a
        // limit would keep the session's process, and its name, for as long as it stays stuck.
        let timed_out = self.final_save.timed_out;
        let join = |handle: thread::JoinHandle<()>, name: &str| {
            if timed_out {
                join_with_timeout(handle, STUCK_THREAD_EXIT_TIMEOUT, name);
            } else {
                let _ = handle.join();
            }
        };
        log::info!("shutdown: worker joins starting");
        self.shutdown.begin();
        drop(self.web_server.take());
        let screen_thread = self.screen_thread.take();
        let plugin_thread = self.plugin_thread.take();
        self.senders.exit_threads(
            || {
                if let Some(screen_thread) = screen_thread {
                    log::info!("shutdown: joining screen at {:?}", started.elapsed());
                    join(screen_thread, "screen");
                    log::info!("shutdown: joined screen at {:?}", started.elapsed());
                }
            },
            || {
                if let Some(plugin_thread) = plugin_thread {
                    log::info!("shutdown: joining plugin at {:?}", started.elapsed());
                    join_with_timeout(plugin_thread, PLUGIN_THREAD_EXIT_TIMEOUT, "plugin");
                    log::info!("shutdown: plugin join returned at {:?}", started.elapsed());
                }
            },
        );
        if let Some(pty_thread) = self.pty_thread.take() {
            log::info!("shutdown: joining pty at {:?}", started.elapsed());
            join(pty_thread, "pty");
            log::info!("shutdown: joined pty at {:?}", started.elapsed());
        }
        if let Some(pty_writer_thread) = self.pty_writer_thread.take() {
            log::info!("shutdown: joining pty_writer at {:?}", started.elapsed());
            join(pty_writer_thread, "pty_writer");
            log::info!("shutdown: joined pty_writer at {:?}", started.elapsed());
        }
        if let Some(background_jobs_thread) = self.background_jobs_thread.take() {
            log::info!(
                "shutdown: joining background_jobs at {:?}",
                started.elapsed()
            );
            join(background_jobs_thread, "background_jobs");
            log::info!(
                "shutdown: joined background_jobs at {:?}",
                started.elapsed()
            );
        }
    }
}

/// Join `handle`, giving up after `timeout` with an error in the log rather than waiting on a
/// thread that may never finish. See `PLUGIN_THREAD_EXIT_TIMEOUT`.
fn join_with_timeout(handle: thread::JoinHandle<()>, timeout: Duration, name: &str) {
    if !wait_until_finished(&handle, timeout) {
        log::error!(
            "the {name} thread did not exit within {timeout:?} of being told to; leaving it \
             behind"
        );
        return;
    }
    let _ = handle.join();
}

fn wait_until_finished(handle: &thread::JoinHandle<()>, timeout: Duration) -> bool {
    let started = std::time::Instant::now();
    while !handle.is_finished() {
        if started.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Record that the session of `run` ended on purpose, so that it is not offered for recovery.
fn acknowledge_ended_run(
    checkpoint: &Arc<background_jobs::SessionCheckpointWriter>,
    session_name: yinz_types::internal_ids::SessionName,
    run: &str,
) -> Option<thread::JoinHandle<()>> {
    let run = run.to_owned();
    note_ended_session(checkpoint, move |writer| {
        writer.acknowledge_recovery(session_name, &run)
    })
}

/// Delete the save of a session whose panes all live on in other sessions. `run` is acknowledged
/// first, so that a folder that cannot be deleted is at least not offered for recovery.
fn discard_moved_session(
    checkpoint: &Arc<background_jobs::SessionCheckpointWriter>,
    ownership: Arc<yinz_ipc::session_ownership::SessionOwnership>,
    session_name: yinz_types::internal_ids::SessionName,
    run: Option<String>,
) -> Option<thread::JoinHandle<()>> {
    note_ended_session(checkpoint, move |writer| {
        // Until the name is free, no new session by it can have a save here to lose.
        let _claim = ownership;
        if let Some(run) = run {
            writer
                .acknowledge_recovery(session_name.clone(), &run)
                .non_fatal();
        }
        writer
            .discard(session_name)
            .context("the session's panes moved away, but it can still be restored")
    })
}

/// Bring what is saved of an ending session up to date.
///
/// This normally finishes before the session gives up its socket, from which moment others can
/// take it for interrupted. `note` waits for a checkpoint that is being written, and that can
/// be stuck on its disk or its lock, so it runs on a thread. A note that is still waiting is
/// returned for a last look once the session has saved.
fn note_ended_session(
    checkpoint: &Arc<background_jobs::SessionCheckpointWriter>,
    note: impl FnOnce(&background_jobs::SessionCheckpointWriter) -> Result<()> + Send + 'static,
) -> Option<thread::JoinHandle<()>> {
    let writer = Arc::clone(checkpoint);
    let note = match thread::Builder::new()
        .name("ended_run".to_string())
        .spawn(move || note(&writer).non_fatal())
    {
        Ok(note) => note,
        Err(error) => {
            log::error!("could not record how the session ended: {error}");
            return None;
        },
    };
    if wait_until_finished(&note, ENDED_RUN_TIMEOUT) {
        let _ = note.join();
        return None;
    }
    log::warn!(
        "shutdown: the checkpoint is still being written ({})",
        checkpoint.progress()
    );
    Some(note)
}

/// Remove a client from session state and synthesize empty
/// `ForwardedReplyFromHost` instructions for any host-query forwards
/// that had been dispatched to it. Without this, a client that goes
/// away while holding an in-flight forward leaves `Screen`'s
/// `forward_in_flight` flag stuck — the flag is only released by
/// replies, and no reply will ever come.
fn remove_client_and_flush_forwards(
    client_id: ClientId,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    {
        let mut state = session_state
            .write()
            .to_anyhow()
            .context("invalidate the departing attachment")?;
        let provisional = state.provisional.remove(&client_id);
        state.attachments.retire_attachment(client_id);
        state.update_requests.disconnect(client_id);
        drop(state);
        if let Some(transport) = provisional {
            transport.abort();
            return os_input
                .remove_client(client_id)
                .context("close provisional attachment");
        }
    }
    let _ = os_input.remove_client(client_id);
    with_session_mut(session_data, |session| {
        session.forget_client(client_id);
        session.detach_client(client_id);
    })?;
    let stuck_tokens = session_state
        .write()
        .to_anyhow()
        .context("access client state")?
        .remove_client(client_id);
    finish_retired_forwards(session_data, stuck_tokens)
}

fn finish_retired_forwards(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    stuck_tokens: Vec<u32>,
) -> Result<()> {
    if stuck_tokens.is_empty() {
        return Ok(());
    }
    if let Some(session) = session_data
        .read()
        .to_anyhow()
        .context("access client state")?
        .as_ref()
    {
        for token in stuck_tokens {
            let _ = session
                .senders
                .send_to_screen(ScreenInstruction::ForwardedReplyFromHost {
                    token,
                    reply_bytes: Vec::new(),
                });
        }
    }
    Ok(())
}

fn native_drain_deadline(
    draining: &mut HashMap<ClientId, u64>,
    os: &dyn ServerOsApi,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    let mut nearest = None;
    draining.retain(|client, _| {
        let Some((_, progress)) = os.native_drain(*client) else {
            return false;
        };
        let expires = progress + Duration::from_secs(30);
        if expires <= now && os.abort_native_drain(*client, Some(progress)) {
            return false;
        }
        nearest = Some(nearest.map_or(expires, |d: std::time::Instant| d.min(expires)));
        true
    });
    nearest
}

/// Returns whether the acknowledgement named a frame this server sent.
fn route_native_ack(
    client_id: ClientId,
    seq: u64,
    os: &dyn ServerOsApi,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<bool> {
    let accepted = os.accept_native_ack(client_id, seq);
    if accepted {
        with_session(session_data, |session| {
            session
                .senders
                .send_to_screen(ScreenInstruction::RenderFrameAck { client_id, seq })
        })?
        .transpose()?;
    }
    Ok(accepted)
}

fn observe_native_refusal(
    client: ClientId,
    os_input: &dyn ServerOsApi,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    drains: &mut HashMap<ClientId, u64>,
) -> Result<()> {
    let Some((high, _)) = os_input.native_drain(client) else {
        return Ok(());
    };
    if drains.insert(client, high) == Some(high) {
        return Ok(());
    }
    let mut state = session_state
        .write()
        .to_anyhow()
        .context("retire refused native viewer")?;
    state.attachments.retire_attachment(client);
    let stuck_tokens = state.retire_interactive(client);
    drop(state);
    finish_retired_forwards(session_data, stuck_tokens)?;
    with_session(session_data, |session| {
        session
            .senders
            .send_to_screen(ScreenInstruction::SealNativePrefix(client, high))
    })?
    .transpose()?;
    Ok(())
}

fn router_spawn_failed(
    error: std::io::Error,
    client_id: ClientId,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) {
    Err::<(), _>(error)
        .with_context(|| format!("start router for client {client_id}"))
        .non_fatal();
    remove_client_and_flush_forwards(client_id, os_input, session_state, session_data).non_fatal();
}

/// Whether `client_id` is an attached interactive client. A plugin keeps the id of the client
/// that loaded it, and an instruction can be queued before its client leaves and handled after,
/// so a per-client instruction can name a client that has gone. Handling it would leave state
/// behind for a client that never comes back. A CLI or warp connection is not attached either:
/// it has no mode, keybinds or focus.
fn is_attached(client_id: ClientId, session_state: &Arc<RwLock<SessionState>>) -> Result<bool> {
    Ok(session_state
        .read()
        .to_anyhow()
        .context("failed to read which clients are attached")?
        .is_interactive(&client_id))
}

/// `ChangeMode`. Only an attached client has a mode. Any other id fails the request, which a
/// CLI caller reports; it names no attached client only when none is attached.
fn change_client_mode(
    client_id: ClientId,
    input_mode: InputMode,
    completion: Option<NotificationEnd>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    if !is_attached(client_id, session_state)? {
        if let Some(mut completion) = completion {
            completion.set_exit_status(1);
            completion.set_error_message("No attached client to switch mode for".to_owned());
        }
        return Ok(());
    }
    with_session_mut(session_data, |session| {
        session
            .change_input_mode(client_id, input_mode, completion)
            .non_fatal()
    })?;
    Ok(())
}

/// `KeyPassthroughChanged`. Only an attached client has focus to pass keys through.
fn change_key_passthrough(
    client_id: ClientId,
    new_pane_id: PaneId,
    should_route: bool,
    entered_from_direction: Option<yinz_types::geometry::Direction>,
    notify_guest: bool,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    if !is_attached(client_id, session_state)? {
        return Ok(());
    }
    with_session_mut(session_data, |session| {
        let cancelled_escape = session.locked_escapes.remove(&client_id).is_some();
        let previous_pane = session.key_passthrough_clients.get(&client_id).copied();

        if should_route {
            session.input_layers.end_sequence(client_id);
            if previous_pane != Some(new_pane_id) {
                if previous_pane.is_some() {
                    session.remove_key_passthrough_client_with_notify(client_id, notify_guest);
                }
                let pane_already_active = session
                    .key_passthrough_clients
                    .values()
                    .any(|p| *p == new_pane_id);
                session
                    .key_passthrough_clients
                    .insert(client_id, new_pane_id);
                if !pane_already_active && let PaneId::Terminal(terminal_id) = new_pane_id {
                    let frame = yinz_ipc::nested_session::encode_frame(
                        &yinz_ipc::nested_session::NestedSessionMessage::FocusGained {
                            from_direction: entered_from_direction,
                        },
                    );
                    let _ = session
                        .senders
                        .send_to_pty_writer(PtyWriteInstruction::Write(frame, terminal_id, None));
                }
            }
        } else if previous_pane.is_some() {
            session.remove_key_passthrough_client_with_notify(client_id, notify_guest);
        }
        if cancelled_escape || previous_pane.is_some() != should_route {
            session.publish_navigation(client_id);
        }
    })?;
    Ok(())
}

/// Remove a watcher, and any state its id picked up while it was a plain connection.
fn remove_watcher_client(
    client_id: ClientId,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    with_session_mut(session_data, |session| {
        session.forget_client(client_id);
        let _ = session
            .senders
            .send_to_screen(ScreenInstruction::RemoveWatcherClient(client_id));
        // Whatever the plugins kept for the connection before it became a watcher.
        session
            .senders
            .send_to_plugin(PluginInstruction::RemoveClient(client_id))
            .with_context(|| format!("removing watcher {client_id} from the plugins"))
            .non_fatal();
    })?;
    os_input
        .remove_client(client_id)
        .context("removing a watcher client")
        .non_fatal();
    session_state
        .write()
        .to_anyhow()
        .context("access client state")?
        .remove_watcher(client_id);
    Ok(())
}

/// Why a client leaves through the server loop's departure arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Departure {
    /// The client quit, or was told to: `ClientExit` or `SignalQuit`.
    Quit,
    /// The screen rejected the client's attachment: `ClientAttachFailed`.
    AttachFailed,
}

/// Tell a departing client why it is leaving, then retire it and its registrations. Returns
/// whether the session must now end, which only a quitting client can decide: it was the last
/// interactive client. A rejected attachment never joined the session, which was running before
/// it arrived, perhaps detached, so removing it leaves the session as it was. The client counted
/// as interactive from `AttachClient` on, which is why the count alone cannot decide this.
///
/// The final save is queued before the client is removed, while the screen still knows its focus.
/// The outcome is settled at that point, since nothing is saved after the final save.
fn retire_departing_client(
    client_id: ClientId,
    departure: Departure,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<bool> {
    if !session_state
        .read()
        .to_anyhow()
        .context("check departing attachment")?
        .attachments
        .owns_attachment(client_id)
    {
        return Ok(false);
    }
    let exit_reason = match departure {
        Departure::Quit => ExitReason::Normal,
        // An error, so the client says why and exits non-zero.
        Departure::AttachFailed => ExitReason::Error(
            "the session could not attach this client; the session is still running".to_owned(),
        ),
    };
    let _ = os_input.send_to_client(client_id, ServerToClientMsg::Exit { exit_reason });
    let is_watcher = session_state
        .read()
        .to_anyhow()
        .context("access server session state")?
        .is_watcher(&client_id);
    if is_watcher {
        remove_watcher_client(client_id, os_input, session_state, session_data)?;
        return Ok(false);
    }
    let ends_session = departure == Departure::Quit
        && !session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .has_interactive_clients_besides(client_id);
    if ends_session {
        with_session_mut(session_data, SessionMetaData::queue_final_save)?;
    }
    remove_client_and_flush_forwards(client_id, os_input, session_state, session_data).non_fatal();
    Ok(ends_session)
}

/// The live session, if there is one. `None` from server start until `FirstClientConnected`
/// builds it, and a `yinz ls` probe, a watcher, and the `RemoveClient` that ends every route
/// can all arrive in that window: an arm that finds no session is a no-op then. A read lock:
/// sending and cloning need no exclusivity, and the route threads read this lock too.
fn with_session<R>(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    f: impl FnOnce(&SessionMetaData) -> R,
) -> Result<Option<R>> {
    Ok(session_data
        .read()
        .to_anyhow()
        .context("read session metadata")?
        .as_ref()
        .map(f))
}

/// As [`with_session`], for the arms that change the session.
fn with_session_mut<R>(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    f: impl FnOnce(&mut SessionMetaData) -> R,
) -> Result<Option<R>> {
    Ok(session_data
        .write()
        .to_anyhow()
        .context("write session metadata")?
        .as_mut()
        .map(f))
}

macro_rules! remove_client {
    ($client_id:expr_2021, $os_input:expr_2021, $session_state:expr_2021, $session_data:expr_2021) => {
        $crate::remove_client_and_flush_forwards(
            $client_id,
            &mut $os_input,
            &$session_state,
            &$session_data,
        )
        .non_fatal();
    };
}

type SessionReplySender =
    std::sync::mpsc::Sender<Result<yinz_types::session_destination::ClientReply, String>>;
/// Plugin session requests awaiting their client's reply, by client and request token.
type PendingSessionRequests = HashMap<(ClientId, String), PendingSessionRequest>;

#[derive(Clone, Debug)]
struct PendingSessionRequest {
    sender: SessionReplySender,
    sent: std::time::Instant,
    listing: Option<(String, String)>,
}

/// How long an unanswered session request is remembered. The plugin stops waiting sooner.
const SESSION_REQUEST_RETENTION: Duration = Duration::from_secs(5);

macro_rules! send_to_client {
    ($client_id:expr_2021, $os_input:expr_2021, $msg:expr_2021, $session_state:expr_2021, $session_data:expr_2021) => {{
        let send_to_client_res = $os_input.send_to_client($client_id, $msg);
        let delivered = send_to_client_res.is_ok();
        if let Err(e) = send_to_client_res
            && !matches!(
                e.downcast_ref::<YinzError>(),
                Some(YinzError::NativeOutputSealed { .. })
            )
        {
            // Try to recover the message
            let context = match e.downcast_ref::<YinzError>() {
                Some(YinzError::ClientTooSlow { .. }) => {
                    format!(
                        "client {} is processing server messages too slow",
                        $client_id
                    )
                },
                _ => {
                    format!("failed to route server message to client {}", $client_id)
                },
            };
            // Log it so it isn't lost
            Err::<(), _>(e).context(context).non_fatal();
            // failed to send to client, remove it
            remove_client!($client_id, $os_input, $session_state, $session_data);
        }
        delivered
    }};
}

/// Screen batches may sit in the server inbox across a reconnect. Check each recipient
/// independently so a retired attachment cannot consume the replacement's first-render marker.
fn publish_screen_output(
    instruction: ServerInstruction,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    first_render: &mut HashMap<ClientId, std::time::Instant>,
) -> Result<()> {
    let mut publish = |client: ClientId, message: ServerToClientMsg| -> Result<()> {
        if !session_state
            .read()
            .to_anyhow()
            .context("check screen output recipient")?
            .attachments
            .owns_attachment(client)
        {
            return Ok(());
        }
        let render = matches!(message, ServerToClientMsg::Render { .. });
        if send_to_client!(client, *os_input, message, session_state, session_data)
            && render
            && let Some(started) = first_render.remove(&client)
        {
            log::info!(
                "startup trace: server main client_id={client} first Render queued after {:?}",
                started.elapsed()
            );
        }
        Ok(())
    };
    match instruction {
        ServerInstruction::Render(Some(batch)) => {
            for (client, content) in batch {
                publish(client, ServerToClientMsg::Render { content })?;
            }
        },
        ServerInstruction::DesktopNotification(batch) => {
            for (client, content) in batch {
                publish(client, ServerToClientMsg::DesktopNotification { content })?;
            }
        },
        ServerInstruction::ClipboardUpdate(batch) => {
            for (client, content) in batch {
                publish(client, ServerToClientMsg::ClipboardUpdate { content })?;
            }
        },
        ServerInstruction::OpenUrl(client, url) => {
            let supported = session_state
                .read()
                .to_anyhow()
                .context("check URL support")?
                .open_url_clients
                .contains(&client);
            if supported {
                publish(client, ServerToClientMsg::OpenUrl { url })?;
            } else {
                log::warn!("client {client} is too old to open URLs; update it");
            }
        },
        ServerInstruction::RepaintComplete(client) => {
            publish(client, ServerToClientMsg::RepaintComplete)?
        },
        _ => unreachable!("expected client-directed screen output"),
    }
    Ok(())
}

fn dispatch_command_palette(
    client_id: ClientId,
    open: bool,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    let cancel_requests = {
        let state = session_state
            .read()
            .to_anyhow()
            .context("read palette owner")?;
        if !state.is_interactive(&client_id) {
            return Ok(());
        }
        !open && state.supports_session_requests(&client_id)
    };
    if cancel_requests {
        send_to_client!(
            client_id,
            *os_input,
            ServerToClientMsg::SessionRequest(yinz_types::session_destination::Request {
                token: String::new(),
                request: yinz_types::session_destination::ClientRequest::CancelAll,
            }),
            session_state,
            session_data
        );
    }
    if is_attached(client_id, session_state)? {
        with_session_mut(session_data, |session| {
            session
                .set_command_palette_open(client_id, open)
                .non_fatal();
        })?;
    }
    Ok(())
}

fn handoff_session_switch(
    client_id: ClientId,
    mut connect_to_session: yinz_types::data::SessionConnection,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<bool> {
    let retain_source = {
        let state = session_state
            .read()
            .to_anyhow()
            .context("read switch client capabilities")?;
        if !state.attachments.owns_attachment(client_id) {
            return Ok(false);
        }
        // A handoff to the session we already own would detach the caller.
        // Use the live name, including any rename since the client attached.
        if connect_to_session.name.as_ref() == Some(&state.attachments.current()) {
            log::error!("Cannot attach to same session");
            return Ok(false);
        }
        state
            .update_client_assets
            .get(&client_id)
            .is_some_and(|assets| assets.retains_source_on_switch)
    };
    let layout_dir = with_session(session_data, |session| {
        let configured = session
            .session_configuration
            .get_client_configuration(&client_id)
            .options
            .layout_dir;
        session.senders.context().ok().and_then(|context| {
            context
                .paths
                .config()
                .layout_dir_or_default(configured, session.config_dir.clone())
        })
    })?
    .flatten();
    if let Some(layout_dir) = layout_dir {
        connect_to_session.apply_layout_dir(&layout_dir);
    }

    let delivered = send_to_client!(
        client_id,
        *os_input,
        ServerToClientMsg::SwitchSession { connect_to_session },
        session_state,
        session_data
    );
    if delivered && !retain_source {
        remove_client!(client_id, *os_input, session_state, session_data);
    }
    Ok(delivered && retain_source)
}

fn notify_config_file_updated(
    mut os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    let client_ids = session_state
        .read()
        .to_anyhow()
        .context("access server session state")?
        .interactive_client_ids();
    for client_id in client_ids {
        send_to_client!(
            client_id,
            os_input,
            ServerToClientMsg::ConfigFileUpdated,
            session_state,
            session_data
        );
    }
    Ok(())
}

/// Inspect the configuration, or apply `edit` to it.
fn edit_configuration(
    edit: Option<Edit>,
    theme: Option<&str>,
    reply: channels::Sender<Result<ConfigurationSnapshot, String>>,
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    let windows = edit
        .as_ref()
        .is_some_and(configuration::saves_window_settings);
    let result = configuration::reporting_new_layout_problems(session_data, || {
        with_session_mut(session_data, |session| {
            if edit.is_none() {
                session.inspect_configuration(theme)
            } else {
                session.configuration_editor(edit)
            }
        })
    })?
    .unwrap_or_else(|| Err("Session is unavailable".into()));
    let saved = result.is_ok();
    let _ = reply.send(result);
    // The file watcher sees nothing while the main configuration file does not exist.
    if windows && saved {
        notify_config_file_updated(os_input, session_state, session_data)?;
    }
    Ok(())
}

/// Forward a plugin's session request to its acting client. A client that has left, or that
/// predates session requests and would discard one unread, is never sent it: the plugin gets
/// the reason at once instead of waiting out its timeout.
fn route_session_request(
    client: ClientId,
    request: yinz_types::session_destination::Request,
    reply: SessionReplySender,
    mut os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) {
    if session_data
        .read()
        .ok()
        .and_then(|data| {
            data.as_ref().map(|session| {
                session
                    .senders
                    .session_update_quiesced
                    .load(Ordering::Acquire)
            })
        })
        .unwrap_or(false)
    {
        let _ = reply.send(Err(
            "Session update is transferring terminals; retry after it finishes".into(),
        ));
        return;
    }
    let key = (client, request.token.clone());
    {
        let Ok(mut state) = session_state.write() else {
            let _ = reply.send(Err("Cannot read which clients are attached".into()));
            return;
        };
        if !state.is_interactive(&client) {
            let _ = reply.send(Err("The requesting client is no longer attached".into()));
            return;
        }
        if !state.supports_session_requests(&client) {
            let _ = reply.send(Err(
                yinz_types::session_destination::UNSUPPORTED_CLIENT.into()
            ));
            return;
        }
        use yinz_types::session_destination::{ClientRequest, SwitchRequest};
        let listing = if let ClientRequest::Switch(SwitchRequest::ListRemote { id, host }) =
            &request.request
        {
            if !state.supports_remote_session_listing(&client) {
                let _ = reply.send(Err(
                    "This client cannot list sessions on a named SSH host".into()
                ));
                return;
            }
            Some((id.clone(), host.clone()))
        } else {
            None
        };
        if let ClientRequest::Switch(operation) = &request.request
            && operation.requires_session_management()
            && !state
                .update_client_assets
                .get(&client)
                .is_some_and(|assets| {
                    assets.supports_session_management
                        && (!operation.requires_bookmark_manager()
                            || assets.supports_bookmark_manager)
                })
        {
            let message = if operation.requires_bookmark_manager() {
                "Reattach with a current native Yinz window to manage session bookmarks"
            } else {
                "Reattach with a current Yinz client to manage remote sessions and bookmarks"
            };
            let _ = reply.send(Err(message.into()));
            return;
        }
        state
            .session_requests
            .retain(|_, pending| pending.sent.elapsed() < SESSION_REQUEST_RETENTION);
        state.session_requests.insert(
            key.clone(),
            PendingSessionRequest {
                sender: reply,
                sent: std::time::Instant::now(),
                listing,
            },
        );
    }
    if !send_to_client!(
        client,
        os_input,
        ServerToClientMsg::SessionRequest(request),
        session_state,
        session_data
    ) && let Ok(mut state) = session_state.write()
        && let Some(PendingSessionRequest { sender, .. }) = state.session_requests.remove(&key)
    {
        let _ = sender.send(Err("Could not deliver the session request".into()));
    }
}

fn flush_pending_mouse_updates(
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    let updates = with_session_mut(session_data, |session| {
        std::mem::take(&mut session.pending_mouse_updates)
    })?
    .unwrap_or_default();
    if updates.is_empty() {
        return Ok(());
    }
    let attached: HashSet<ClientId> = session_state
        .read()
        .to_anyhow()
        .context("failed to read which clients are attached")?
        .interactive_client_ids()
        .into_iter()
        .collect();
    // Client delivery can remove disconnected clients and must run outside both session locks.
    for (client, enabled) in updates {
        if !attached.contains(&client) {
            continue;
        }
        send_to_client!(
            client,
            *os_input,
            ServerToClientMsg::SetMouseMode { enabled },
            session_state,
            session_data
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct SessionState {
    run: uuid::Uuid,
    clients: HashSet<ClientId>,
    provisional: HashMap<ClientId, yinz_bus::native_update::Transport>,
    provisional_wake: Option<channels::Sender<()>>,
    attachments: envs::SessionState,
    /// The id the next connection gets, or `None` once `u32::MAX` has been handed out. Ids are
    /// never reused, so an instruction that names a departed connection can never act on a
    /// newer one.
    next_client_id: Option<u32>,
    interactive_clients: HashSet<ClientId>,
    /// Still interactive for rendering, host queries and updates, but unable to switch a window.
    parked_clients: HashSet<ClientId>,
    /// Connections whose router is running a blocking command and has not reported its end yet.
    blocking_commands: HashSet<ClientId>,
    /// See [`opening_asks_to_run`].
    opening_asks_to_run: bool,
    pipes: HashMap<String, ClientId>,     // String => pipe_id
    watchers: HashSet<ClientId>,          // watcher clients (read-only observers)
    last_active_client: Option<ClientId>, // last client that sent a Key message
    /// Host-query forward tokens that have been dispatched to a
    /// specific client and are waiting for a reply. Used to clean up
    /// when that client disconnects (or when there's no client to
    /// dispatch to in the first place) — each stuck token gets an
    /// empty synthetic reply so `Screen`'s `forward_in_flight` slot
    /// releases and the queued forwards keep moving.
    forwards_in_flight: HashMap<u32, ClientId>,
    /// Attached clients that advertised `CliAssets::supports_session_requests`. Older clients
    /// share the contract version but cannot decode `ServerToClientMsg::SessionRequest`.
    session_request_clients: HashSet<ClientId>,
    /// Attached clients that advertised `CliAssets::supports_open_url`.
    open_url_clients: HashSet<ClientId>,
    session_requests: PendingSessionRequests,
    update_requests: update::PendingRequests,
    update_client_assets: HashMap<ClientId, CliAssets>,
    update_startup_assets: Option<CliAssets>,
    update_executable: Option<PathBuf>,
    update_control_socket: Option<PathBuf>,
    resumed_updates: HashMap<ClientId, (String, ClientId)>,
    /// Promoted native clients, reported as resumed once they acknowledge a rendered frame.
    pending_native_resumed: HashMap<ClientId, (String, ClientId)>,
    /// Promoted native successors' validity points, see [`update::native_attachment::NativeReadiness`].
    native_readiness: HashMap<ClientId, update::native_attachment::NativeReadiness>,
    pending_update_clients: HashMap<(String, ClientId), (Config, InputMode)>,
    /// Originals whose client confirmed that it resumed. A remote client sends the same identity
    /// with every later reconnect.
    confirmed_updates: HashSet<(String, ClientId)>,
    /// Restored state of native originals whose successor promoted, kept for a newer grant: a
    /// promoted successor may never retire its record, and `--resume-client` then recovers the
    /// original through a newer attempt (#428).
    promoted_update_clients: HashMap<(String, ClientId), (Config, InputMode)>,
}

impl SessionState {
    pub fn new() -> Self {
        SessionState {
            run: uuid::Uuid::new_v4(),
            clients: HashSet::new(),
            provisional: HashMap::new(),
            provisional_wake: None,
            attachments: Default::default(),
            next_client_id: Some(1),
            interactive_clients: HashSet::new(),
            parked_clients: HashSet::new(),
            blocking_commands: HashSet::new(),
            opening_asks_to_run: false,
            pipes: HashMap::new(),
            watchers: HashSet::new(),
            last_active_client: None,
            forwards_in_flight: HashMap::new(),
            session_request_clients: HashSet::new(),
            open_url_clients: HashSet::new(),
            session_requests: HashMap::new(),
            update_requests: Default::default(),
            update_client_assets: HashMap::new(),
            update_startup_assets: None,
            update_control_socket: None,
            resumed_updates: HashMap::new(),
            pending_native_resumed: HashMap::new(),
            native_readiness: HashMap::new(),
            pending_update_clients: HashMap::new(),
            confirmed_updates: HashSet::new(),
            promoted_update_clients: HashMap::new(),
            update_executable: std::env::current_exe()
                .ok()
                .and_then(|p| p.canonicalize().ok()),
        }
    }
    /// Number a new connection, from 1 up. `None` once every id has been used: handing one out
    /// twice would let a departed connection's late instructions reach the new one.
    fn new_attachment(&mut self) -> Option<(ClientId, AttachmentGeneration)> {
        let id = self.next_client_id?;
        self.next_client_id = id.checked_add(1);
        let generation = AttachmentGeneration(*uuid::Uuid::new_v4().as_bytes());
        let client_id = ClientId::for_attachment(id, generation);
        if let Some(previous) = self.attachments.register_attachment(client_id) {
            self.forget_interactive(previous);
            self.clear_last_active_client(previous);
        }
        self.clients.insert(client_id);
        Some((client_id, generation))
    }
    #[cfg(test)]
    fn new_client(&mut self) -> Option<ClientId> {
        self.new_attachment().map(|(client, _)| client)
    }
    pub fn associate_pipe_with_client(&mut self, pipe_id: String, client_id: ClientId) {
        self.pipes.insert(pipe_id, client_id);
    }
    /// Remove a client and return any host-query tokens that had
    /// been dispatched to this client and were still awaiting a
    /// reply. Callers must synthesize an empty reply for each token
    /// (via `ScreenInstruction::ForwardedReplyFromHost`) so
    /// `Screen`'s in-flight slot releases and any queued forwards
    /// can proceed.
    pub fn remove_client(&mut self, client_id: ClientId) -> Vec<u32> {
        self.attachments.retire_attachment(client_id);
        self.clients.remove(&client_id);
        self.update_client_assets.remove(&client_id);
        self.resumed_updates.remove(&client_id);
        self.pending_native_resumed.remove(&client_id);
        self.native_readiness.remove(&client_id);
        self.pipes.retain(|_p_id, c_id| c_id != &client_id);
        self.retire_interactive(client_id)
    }

    /// The restored state an attaching client of `identity` receives. A promoted native
    /// original is restored once per grant: its state moves aside until a newer grant re-arms
    /// it ([`Self::rearm_native_restore`]). Another original gets it back however often it
    /// attaches, until its client confirms that it resumed. From then on it attaches like a
    /// client that no update restarted ([`Self::restore_original_again`]).
    fn take_update_restore(
        &mut self,
        identity: &(String, ClientId),
        native_promotion: bool,
    ) -> Option<(Config, InputMode)> {
        if !native_promotion {
            if self.confirmed_updates.contains(identity) {
                return None;
            }
            return self.pending_update_clients.get(identity).cloned();
        }
        let restored = self.pending_update_clients.remove(identity)?;
        self.promoted_update_clients
            .insert(identity.clone(), restored.clone());
        Some(restored)
    }

    /// A newer grant for `identity` was issued: its next promotion restores the original's
    /// state again, since the destination never admits the older grant once more.
    fn rearm_native_restore(&mut self, identity: &(String, ClientId)) {
        if let Some(restored) = self.promoted_update_clients.remove(identity) {
            self.pending_update_clients
                .entry(identity.clone())
                .or_insert(restored);
        }
    }

    /// Record that `client` resumed the original attachment `resumed`: readiness observed (V1)
    /// for a promoted native successor.
    fn observe_resumed(&mut self, client: ClientId, resumed: (String, ClientId)) {
        if let Some(readiness) = self.native_readiness.get_mut(&client) {
            readiness.observe(&resumed);
        }
        self.confirmed_updates.insert(resumed.clone());
        self.resumed_updates.insert(client, resumed);
    }

    /// A client is about to restart in the place of `identity`. It has none of the state that an
    /// earlier client confirmed, and it counts as resumed only once it confirms by itself.
    fn restore_original_again(&mut self, identity: &(String, ClientId)) {
        self.confirmed_updates.remove(identity);
    }

    /// A client that lost its link after confirming its resume still counts as resumed when it
    /// attaches again: the update may not have looked for it before. A promoted native successor
    /// confirms each promotion by itself.
    fn recognize_resumed(&mut self, client: ClientId) {
        let resumed = self
            .update_client_assets
            .get(&client)
            .filter(|assets| {
                assets.native_promotion.is_none() && update::update_participant(assets)
            })
            .and_then(|assets| assets.update_resume.clone())
            .filter(|identity| self.confirmed_updates.contains(identity));
        if let Some(resumed) = resumed {
            self.observe_resumed(client, resumed);
        }
    }

    fn supports_remote_session_listing(&self, client: &ClientId) -> bool {
        self.update_client_assets
            .get(client)
            .is_some_and(|a| a.supports_remote_session_listing)
    }

    fn complete_session_request(
        &mut self,
        client: ClientId,
        reply: yinz_types::session_destination::Reply,
    ) {
        use yinz_types::session_destination::{ClientReply, Destination};
        let Some(pending) = self.session_requests.remove(&(client, reply.token)) else {
            return;
        };
        let result = reply.result.and_then(|mut response| {
            match (pending.listing, &mut response) {
                (
                    Some((expected_id, expected_host)),
                    ClientReply::RemoteSessions { id, host, entries },
                ) if *id == expected_id
                    && *host == expected_host
                    && entries.iter().all(|entry| {
                        matches!(&entry.destination, Destination::Remote(name) if *name == expected_host)
                    }) => {},
                (Some(_), _) | (None, ClientReply::RemoteSessions { .. }) => {
                    return Err("Remote session listing does not match the request".into());
                },
                (None, ClientReply::Inventory(inventory)) => {
                    // The acting client’s handshake is authoritative for inventory capabilities.
                    inventory.supports_remote_session_listing =
                        self.supports_remote_session_listing(&client);
                    inventory.supports_reserved_local_bookmark = self.update_client_assets
                        .get(&client)
                        .is_some_and(|assets| assets.supports_reserved_local_bookmark);
                },
                _ => {},
            }
            Ok(response)
        });
        let _ = pending.sender.send(result);
    }

    fn forget_session_requests(&mut self, client: ClientId) {
        self.session_request_clients.remove(&client);
        self.open_url_clients.remove(&client);
        self.session_requests
            .retain(|(owner, _), PendingSessionRequest { sender, .. }| {
                if *owner == client {
                    let _ = sender.send(Err("The requesting client is no longer attached".into()));
                }
                *owner != client
            });
    }

    fn forget_interactive(&mut self, client_id: ClientId) {
        self.interactive_clients.remove(&client_id);
        self.parked_clients.remove(&client_id);
        self.update_requests.disconnect(client_id);
        self.forget_session_requests(client_id);
    }

    fn retire_interactive(&mut self, client_id: ClientId) -> Vec<u32> {
        self.forget_interactive(client_id);
        self.clear_last_active_client(client_id);
        let stuck: Vec<u32> = self
            .forwards_in_flight
            .iter()
            .filter_map(|(token, owner)| (*owner == client_id).then_some(*token))
            .collect();
        for token in &stuck {
            self.forwards_in_flight.remove(token);
        }
        stuck
    }
    pub fn client_ids(&self) -> Vec<ClientId> {
        self.clients.iter().copied().collect()
    }
    fn disconnect_targets(&self, initiating_client: ClientId) -> Vec<ClientId> {
        if !self.attachments.owns_attachment(initiating_client) {
            return Vec::new();
        }
        let mut targets: Vec<_> = self
            .clients
            .iter()
            .copied()
            .filter(|client| {
                *client != initiating_client && self.attachments.owns_attachment(*client)
            })
            .collect();
        targets.sort_unstable();
        targets
    }
    fn interactive_client_ids(&self) -> Vec<ClientId> {
        self.interactive_clients.iter().copied().collect()
    }
    fn is_interactive(&self, client_id: &ClientId) -> bool {
        self.interactive_clients.contains(client_id) && self.attachments.owns_attachment(*client_id)
    }
    fn has_interactive_clients(&self) -> bool {
        !self.interactive_clients.is_empty()
    }
    pub fn watcher_client_ids(&self) -> Vec<ClientId> {
        self.watchers.iter().copied().collect()
    }
    pub fn get_pipe(&self, pipe_name: &str) -> Option<ClientId> {
        self.pipes.get(pipe_name).copied()
    }
    fn has_interactive_clients_besides(&self, client_id: ClientId) -> bool {
        self.interactive_clients
            .iter()
            .any(|client| *client != client_id)
    }
    pub fn convert_client_to_watcher(&mut self, client_id: ClientId) {
        self.clients.remove(&client_id);
        self.forget_interactive(client_id);
        self.watchers.insert(client_id);
    }
    pub fn is_watcher(&self, client_id: &ClientId) -> bool {
        self.watchers.contains(client_id)
    }
    pub fn remove_watcher(&mut self, client_id: ClientId) {
        self.attachments.retire_attachment(client_id);
        self.watchers.remove(&client_id);
    }
    pub fn set_last_active_client(&mut self, client_id: ClientId) {
        if self.attachments.owns_attachment(client_id) {
            self.last_active_client = Some(client_id);
        }
    }
    pub fn get_last_active_client(&self) -> Option<ClientId> {
        self.last_active_client
    }
    fn set_parked(&mut self, client: ClientId, parked: bool) {
        if parked && self.is_interactive(&client) {
            self.parked_clients.insert(client);
        } else {
            self.parked_clients.remove(&client);
        }
    }
    fn cli_switch_target(&self) -> Option<ClientId> {
        self.pick_interactive_client(|client| {
            !self.parked_clients.contains(client)
                && self
                    .update_client_assets
                    .get(client)
                    .is_none_or(|assets| !assets.defer_cli_switch)
        })
    }
    /// The client a CLI action acts for: the attached client that last pressed a key, else the
    /// client the action names, else the longest-attached client. With nobody attached it is
    /// the CLI connection itself, so an action that needs an attached client says there is none.
    pub fn cli_action_target(
        &self,
        cli_client_id: ClientId,
        requested: Option<ClientId>,
    ) -> ClientId {
        self.last_active_client
            .filter(|client| self.interactive_clients.contains(client))
            .or_else(|| requested.and_then(|address| self.attachments.resolve_client(address)))
            .or_else(|| self.interactive_clients.iter().min().copied())
            .unwrap_or(cli_client_id)
    }
    pub fn clear_last_active_client(&mut self, client_id: ClientId) {
        if self.last_active_client == Some(client_id) {
            self.last_active_client = None;
        }
    }
    pub fn mark_forward_in_flight(&mut self, token: u32, client_id: ClientId) {
        self.forwards_in_flight.insert(token, client_id);
    }
    pub fn clear_forward_in_flight(&mut self, token: u32, owner: ClientId) -> bool {
        if self.forwards_in_flight.get(&token) != Some(&owner) {
            return false;
        }
        self.forwards_in_flight.remove(&token);
        true
    }
    /// Mark `client_id` attached, recording whether it can answer session requests.
    fn attach_interactive(&mut self, client_id: ClientId, supports_session_requests: bool) {
        if !self.attachments.owns_attachment(client_id) {
            return;
        }
        self.interactive_clients.insert(client_id);
        if supports_session_requests {
            self.session_request_clients.insert(client_id);
        } else {
            self.forget_session_requests(client_id);
        }
    }
    /// Record that an attached client handles `ServerToClientMsg::OpenUrl`.
    fn set_open_url_support(&mut self, client_id: ClientId, supported: bool) {
        if supported && self.interactive_clients.contains(&client_id) {
            self.open_url_clients.insert(client_id);
        } else {
            self.open_url_clients.remove(&client_id);
        }
    }
    fn supports_session_requests(&self, client_id: &ClientId) -> bool {
        self.session_request_clients.contains(client_id)
    }
    /// Route host queries to the last-active interactive client, falling back to the
    /// lowest interactive client ID. CLI, pipe, subscription and watcher clients are excluded.
    pub fn pick_forward_target(&self) -> Option<ClientId> {
        self.pick_interactive_client(|_| true)
    }
    /// The last-active interactive client if it is `eligible`, else the eligible interactive
    /// client with the lowest ID.
    fn pick_interactive_client(&self, eligible: impl Fn(&ClientId) -> bool) -> Option<ClientId> {
        self.last_active_client
            .filter(|client| self.interactive_clients.contains(client) && eligible(client))
            .or_else(|| {
                self.interactive_clients
                    .iter()
                    .filter(|client| eligible(client))
                    .min()
                    .copied()
            })
    }
}

pub use yinz_screen::RestoredAgentObserver;

pub fn start_server(
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    os_input: Box<dyn ServerOsApi>,
    socket_path: PathBuf,
) -> Result<()> {
    start_server_with_selection(paths, observer, os_input, socket_path, None)
}

pub fn start_server_with_selection(
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    os_input: Box<dyn ServerOsApi>,
    socket_path: PathBuf,
    named: Option<yinz_runtime::session_checkpoint::NamedStartup>,
) -> Result<()> {
    use nix::sys::stat::{umask, Mode};
    let working_directory = std::env::current_dir().context("read server startup directory")?;
    // preserve the current umask: read current value by setting to another mode, and then restoring it
    let current_umask = umask(Mode::all());
    umask(current_umask);
    yinz_runtime::logging::startup_stage("server.daemonize", || {
        daemonize::Daemonize::new()
            .working_directory(working_directory)
            .umask(current_umask.bits() as u32)
            .start()
    })
    .context("daemonize the server process")?;

    run_server(
        paths,
        observer,
        os_input,
        socket_path,
        true,
        named,
        #[cfg(test)]
        None,
    );
    Ok(())
}

/// `paths` are the process's resolved paths; the session's data dir and host id are layered
/// over them when its first client connects.
pub fn start_server_impl(
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    os_input: Box<dyn ServerOsApi>,
    socket_path: PathBuf,
    install_panic_hook: bool,
) {
    run_server(
        paths,
        observer,
        os_input,
        socket_path,
        install_panic_hook,
        None,
        #[cfg(test)]
        None,
    );
}

#[cfg(test)]
struct TestServerView {
    server: SenderWithContext<ServerInstruction>,
    inbox: channels::Sender<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>,
    native_observer: update::native_attachment::TestObserver,
    owners: envs::SessionState,
    session: Arc<RwLock<Option<SessionMetaData>>>,
}

fn run_server(
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    mut os_input: Box<dyn ServerOsApi>,
    socket_path: PathBuf,
    install_panic_hook: bool,
    named: Option<yinz_runtime::session_checkpoint::NamedStartup>,
    #[cfg(test)] test_server: Option<channels::Sender<TestServerView>>,
) {
    use yinz_runtime::logging::startup_stage;
    let session_identity = envs::SessionState::new(
        socket_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
            .into(),
    );
    os_input.set_session_state(session_identity.clone());
    // Here rather than in `start_server`, so every way in - daemonized or not - says it once,
    // and a debug install, whose own code runs unoptimized, is one grep away when a session
    // feels wrong.
    log::info!(
        "Starting Yinz server {} ({} build)",
        yinz_runtime::consts::VERSION,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    log::info!(
        "startup trace: server ppid={} socket={socket_path:?}",
        nix::unistd::getppid()
    );

    let ownership = match startup_stage("server.session_ownership", || {
        yinz_ipc::session_ownership::SessionOwnership::acquire_for_startup(&socket_path)
    })
    .context("acquire server session ownership")
    {
        Ok(Some(ownership)) => Arc::new(ownership),
        Ok(None) => return,
        Err(error) => {
            Err::<(), _>(error).non_fatal();
            return;
        },
    };
    let session_checkpoint = Arc::new(background_jobs::SessionCheckpointWriter::new(
        paths.session_info_dir().to_path_buf(),
    ));
    let startup_session_name = session_identity.current();
    let mut recovery_run = None;
    let mut ended_run_note = None;
    let listener = match startup_stage("server.bind_socket", || {
        ownership.bind_for_startup(named.is_some())
    }) {
        Ok(listener) => listener,
        Err(error) => {
            Err::<(), _>(error)
                .context("start session listener")
                .non_fatal();
            return;
        },
    };
    // Keep the socket from being aged out of XDG_RUNTIME_DIR.
    yinz_runtime::shared::set_permissions(&socket_path, 0o1700)
        .context("set session socket permissions")
        .non_fatal();

    let shutdown = Shutdown::default();
    let (to_server, server_receiver): ChannelWithContext<ServerInstruction> = channels::bounded(50);
    #[cfg(test)]
    let inbox = to_server.clone();
    let to_server = shutdown.sender(to_server);
    // A panic hook may still hold a session lock. Its report must not wait for the main loop.
    let (to_panic, panic_receiver): ChannelWithContext<ServerInstruction> = channels::unbounded();
    let to_panic = shutdown.sender(to_panic);
    let session_data: Arc<RwLock<Option<SessionMetaData>>> = Arc::new(RwLock::new(None));
    let (provisional_wake, provisional_receiver) = channels::bounded(1);
    let mut provisional = update::native_attachment::Attachments::new(provisional_wake.clone());
    let session_state = Arc::new(RwLock::new(SessionState {
        attachments: session_identity.clone(),
        provisional_wake: Some(provisional_wake),
        ..SessionState::new()
    }));
    let mut first_opening_client = None;
    let mut startup_traces_waiting_for_first_render: HashMap<ClientId, std::time::Instant> =
        HashMap::new();

    if install_panic_hook {
        install_server_panic_hook(to_panic.clone(), paths.log_file().to_path_buf());
    }

    let listener_thread = thread::Builder::new()
        .name("server_listener".to_string())
        .spawn({
            use interprocess::local_socket::prelude::*;

            let os_input = os_input.clone();
            let session_data = session_data.clone();
            let session_state = session_state.clone();
            let to_server = to_server.clone();
            let live_connections = Arc::new(AtomicUsize::new(0));
            move || {
                let mut reported_exhausted_ids = false;
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            let mut os_input = os_input.clone();
                            let accepted_at = std::time::Instant::now();
                            // Claim a slot before anything is allocated for this
                            // connection. Over the cap the stream is dropped
                            // unserved, which the peer sees as an immediate EOF —
                            // the same thing it would see from a server that had
                            // gone away, and far better than being accepted into a
                            // process that is already past saving.
                            let in_flight =
                                live_connections.fetch_add(1, Ordering::SeqCst) + 1;
                            let slot = ConnectionSlot(live_connections.clone());
                            if in_flight > MAX_CONCURRENT_CLIENT_CONNECTIONS {
                                if in_flight == MAX_CONCURRENT_CLIENT_CONNECTIONS + 1 {
                                    // Once per crossing, not once per refusal: a
                                    // peer hammering the socket must not also
                                    // flood the log.
                                    log::error!(
                                        "refusing client connections: {MAX_CONCURRENT_CLIENT_CONNECTIONS} already open. \
                                         Something is opening connections without closing them."
                                    );
                                }
                                drop(slot);
                                drop(stream);
                                continue;
                            }
                            let Some((client_id, generation)) = (match session_state.write() {
                                Ok(mut state) => state.new_attachment(),
                                Err(error) => {
                                    let message = format!("stop listener after poisoned session state: {error}");
                                    drop(error);
                                    to_server.send(ServerInstruction::Error(message)).context("report listener shutdown").non_fatal();
                                    break;
                                },
                            })
                            else {
                                if !std::mem::replace(&mut reported_exhausted_ids, true) {
                                    log::error!(
                                        "refusing client connections: this session has used every client id"
                                    );
                                }
                                drop(slot);
                                drop(stream);
                                continue;
                            };
                            log::info!(
                                "attach trace: server listener allocated client_id={client_id} after {:?}; registering IPC client",
                                accepted_at.elapsed()
                            );

                            let receiver = match os_input.new_client(client_id, stream).and_then(|receiver| {
                                receiver.bind_server_attachment(generation)?;
                                Ok(receiver)
                            }) {
                                Ok(receiver) => receiver,
                                Err(err) => {
                                    // The same outcome as the refusal above, and
                                    // for the same reason: this used to `unwrap`,
                                    // which took the listener thread down with it
                                    // and left the session running but
                                    // unreachable. Registering the client dups
                                    // its socket, so `EMFILE` reaches here too.
                                    Err::<(), _>(err)
                                        .with_context(|| {
                                            format!("failed to register client {client_id}")
                                        })
                                        .non_fatal();
                                    // Forget the connection. Nothing has been
                                    // dispatched to a client this new, so there are
                                    // no in-flight forwards to flush, and no sender
                                    // was registered for `os_input.remove_client`
                                    // to remove.
                                    session_state.write().to_anyhow().map(|mut state| state.remove_client(client_id)).context("remove failed connection").non_fatal();
                                    drop(slot);
                                    continue;
                                },
                            };
                            log::info!(
                                "attach trace: server listener registered IPC client_id={client_id} after {:?}; spawning router",
                                accepted_at.elapsed()
                            );

                            let wake_server = to_server.clone();
                            os_input.set_native_refusal_wake(client_id, Arc::new(move || {
                                wake_server.send(ServerInstruction::NativeWriterSealed(client_id)).context("report native writer refusal").non_fatal();
                            }));
                            let router_session_data = session_data.clone();
                            let router_session_state = session_state.clone();
                            let router_os_input = os_input.clone();
                            let to_server = to_server.clone();
                            let router = thread::Builder::new()
                                .name("server_router".to_string())
                                .spawn(move || {
                                    // Held for the life of the router, released
                                    // however it ends.
                                    let _slot = slot;
                                    route_thread_main(
                                        router_session_data,
                                        router_session_state,
                                        router_os_input,
                                        to_server,
                                        receiver,
                                        client_id,
                                        FIRST_CLIENT_MESSAGE_TIMEOUT,
                                    )
                                    .fatal()
                                });
                            if let Err(error) = router {
                                router_spawn_failed(
                                    error,
                                    client_id,
                                    &mut os_input,
                                    &session_state,
                                    &session_data,
                                );
                                continue;
                            }
                            log::info!(
                                "attach trace: server listener router spawned client_id={client_id} after {:?}",
                                accepted_at.elapsed()
                            );
                        },
                        Err(err) => {
                            // Not fatal. This used to panic, which killed the
                            // listener thread outright and left the session
                            // running but unreachable, with nothing in the log
                            // to say why. The realistic cause is `EMFILE` from
                            // connections piling up, which is transient once
                            // the cap above starts refusing them.
                            log::error!("failed to accept a client connection: {err:?}");
                            thread::sleep(ACCEPT_ERROR_BACKOFF);
                        },
                    }
                }
            }
        });
    if let Err(error) = listener_thread {
        Err::<(), _>(error)
            .context("start server listener thread")
            .non_fatal();
        return;
    }

    #[cfg(test)]
    if let Some(test_server) = test_server {
        let _ = test_server.try_send(TestServerView {
            server: to_server.clone(),
            inbox,
            native_observer: provisional.observe.clone(),
            owners: session_identity.clone(),
            session: session_data.clone(),
        });
    }

    // Why the loop below stopped. Set at every break so that the reason a
    // session ended is written down: without it, a server shutdown leaves
    // nothing in the log at all, and "the session died" is indistinguishable
    // from "the session was closed" after the fact.
    let mut exit_reason = "server instruction channel closed";
    let mut starting_session = None;
    let mut kill_session = false;
    let mut kill_completion_clients = Vec::new();
    let mut kill_progress_clients = Vec::new();
    // Until a first client has initialised the session, the wait is bounded by
    // this one deadline. The client that spawned this server gives up on it
    // after `CONNECT_TO_SERVER_TIMEOUT` (30s) and exits with no way to kill
    // what it started; a server left like that would sit forever with a bound
    // socket and no session state. A fixed deadline rather than a per-message
    // timeout, so that probes from `yinz ls` — which arrive here too, and
    // are answered without a session — cannot keep an orphan alive by turning
    // up every so often. Once there is a session the loop waits without a
    // deadline as before: a detached session is meant to outlive its clients.
    let mut draining = HashMap::<ClientId, u64>::new();
    let first_client_deadline = std::time::Instant::now() + FIRST_CLIENT_TIMEOUT;
    log::info!("startup trace: server listening socket={socket_path:?}; waiting for first client");
    let outcome = (|| -> Result<()> {
        loop {
            flush_pending_mouse_updates(&mut os_input, &session_state, &session_data)
                .context("flush pending client updates")?;
            if provisional
                .deadline()
                .is_some_and(|deadline| deadline <= std::time::Instant::now())
            {
                provisional.maintain(&ownership, &mut os_input, &session_state, &session_data)?;
            }
            let mut pending = channels::Select::new_biased();
            let panic_index = pending.recv(&panic_receiver);
            let provisional_index = pending.recv(&provisional_receiver);
            pending.recv(&server_receiver);
            let drain_deadline =
                native_drain_deadline(&mut draining, &*os_input, std::time::Instant::now())
                    .into_iter()
                    .chain(provisional.deadline())
                    .min();
            let selected = if session_data
                .read()
                .to_anyhow()
                .context("access server session state")?
                .is_none()
            {
                match pending.select_deadline(first_client_deadline) {
                    Ok(selected) => selected,
                    Err(_) => {
                        exit_reason = "no client attached within the startup timeout";
                        break;
                    },
                }
            } else if let Some(deadline) = drain_deadline {
                match pending.select_deadline(deadline) {
                    Ok(selected) => selected,
                    Err(_) => continue,
                }
            } else {
                pending.select()
            };
            if selected.index() == provisional_index {
                let _ = selected.recv(&provisional_receiver);
                provisional.maintain(&ownership, &mut os_input, &session_state, &session_data)?;
                continue;
            }
            let recv = if selected.index() == panic_index {
                selected.recv(&panic_receiver)
            } else {
                selected.recv(&server_receiver)
            };
            let (instruction, mut err_ctx) = recv.context("receive server instruction")?;
            let instruction = match instruction {
                // A ticketed FirstClientConnected stays itself so promotion refuses it.
                ServerInstruction::FirstClientConnected(assets, client_id)
                    if assets.native_promotion.is_none()
                        && session_data
                            .read()
                            .to_anyhow()
                            .context("access server session state")?
                            .is_some() =>
                {
                    ServerInstruction::AttachClient(assets, None, None, client_id)
                },
                instruction => instruction,
            };
            yinz_runtime::errors::add_call(
                &mut err_ctx,
                ContextType::IPCServer((&instruction).into()),
            );
            if let ServerInstruction::FirstClientConnected(_, client)
            | ServerInstruction::AttachClient(_, _, _, client)
            | ServerInstruction::AttachWatcherClient(client, _)
            | ServerInstruction::SwitchSession(_, client, _)
            | ServerInstruction::DisconnectConfirmedClients(client, ..)
            | ServerInstruction::DisconnectAllClientsExcept(client)
            | ServerInstruction::OpeningLayoutFailed {
                client_id: client, ..
            } = &instruction
                && !session_identity.owns_attachment(*client)
            {
                continue;
            }
            match &instruction {
                ServerInstruction::AttachClient(_, _, _, client_id) => log::info!(
                    "attach trace: server main loop received AttachClient client_id={client_id}"
                ),
                ServerInstruction::ConnStatus(client_id) => log::info!(
                    "attach trace: server main loop received ConnStatus client_id={client_id}"
                ),
                _ => {},
            }
            if let ServerInstruction::AttachClient(_, _, _, client)
            | ServerInstruction::AttachWatcherClient(client, _) = &instruction
                && with_session(&session_data, |session| {
                    session
                        .senders
                        .session_update_quiesced
                        .load(Ordering::Acquire)
                })?
                .unwrap_or(false)
            {
                let client = *client;
                os_input.send_to_client(client,ServerToClientMsg::Exit { exit_reason:ExitReason::Error("Session update is transferring terminals; retry attachment after it finishes".into()) }).context("refuse attachment during session handoff").non_fatal();
                remove_client!(client, os_input, session_state, session_data);
                continue;
            }
            if let ServerInstruction::FirstClientConnected(assets, client)
            | ServerInstruction::AttachClient(assets, _, _, client) = &instruction
                && update::unadmitted_native_resume(assets)
            {
                let client = *client;
                os_input
                    .send_to_client(
                        client,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(
                                "native resume has no authorized destination attachment".into(),
                            ),
                        },
                    )
                    .context("refuse native resume before attachment dispatch")
                    .non_fatal();
                remove_client!(client, os_input, session_state, session_data);
                continue;
            }
            // A promotion ticket is honored only on an AttachClient that the provisional
            // attempt it acknowledges still authorizes. Restored native state is reachable
            // only through such a ticket once this destination issued a claim for it.
            if let ServerInstruction::FirstClientConnected(assets, client)
            | ServerInstruction::AttachClient(assets, _, _, client) = &instruction
            {
                let mut readiness = None;
                let refusal = match (&instruction, &assets.native_promotion) {
                    (ServerInstruction::AttachClient(..), Some(ticket)) => match provisional
                        .promote(
                            ticket,
                            assets.update_resume.as_ref(),
                            &ownership,
                            &mut os_input,
                            &session_state,
                            &session_data,
                        ) {
                        Ok(promoted) => {
                            readiness = Some(promoted);
                            None
                        },
                        Err(error) => Some(error),
                    },
                    (_, Some(_)) => Some(anyhow!("a promotion ticket requires AttachClient")),
                    (_, None) => assets
                        .update_resume
                        .as_ref()
                        .filter(|original| provisional.native_original(original))
                        .map(|_| {
                            anyhow!("restored native client state requires a promotion ticket")
                        }),
                };
                if let Some(error) = refusal {
                    let client = *client;
                    log::warn!("refusing native promotion for client {client}: {error:#}");
                    os_input
                        .send_to_client(
                            client,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Error(
                                    update::native_attachment::REFUSAL.into(),
                                ),
                            },
                        )
                        .context("refuse native promotion before attachment dispatch")
                        .non_fatal();
                    remove_client!(client, os_input, session_state, session_data);
                    continue;
                }
                if let Some(readiness) = readiness {
                    session_state
                        .write()
                        .to_anyhow()
                        .context("record promoted native readiness")?
                        .native_readiness
                        .insert(*client, readiness);
                }
            }
            // Advertise on the attachment itself: ConnStatus probes use a separate,
            // short-lived socket and cannot negotiate a later connection's capabilities.
            if let ServerInstruction::AttachClient(_, _, _, client_id)
            | ServerInstruction::AttachWatcherClient(client_id, _) = &instruction
            {
                advertise_attachment(
                    &*os_input,
                    *client_id,
                    matches!(instruction, ServerInstruction::AttachWatcherClient(..)),
                );
            }
            match instruction {
                ServerInstruction::FirstClientConnected(mut cli_assets, client_id) => {
                    if let Some(operation) = &cli_assets.update_target {
                        uuid::Uuid::parse_str(operation)
                            .context("invalid update target operation")?;
                        let source = cli_assets
                            .update_source_session
                            .as_ref()
                            .context("update target is missing its logical session")?;
                        anyhow::ensure!(
                            !source.as_str().is_empty() && !source.as_str().contains('/'),
                            "invalid logical update session"
                        );
                        session_identity.set(source.clone());
                    }
                    update::settle_incarnation(&session_identity, &mut cli_assets);
                    if let Ok(mut state) = session_state.write() {
                        state.update_startup_assets = Some(cli_assets.clone());
                        state
                            .update_client_assets
                            .insert(client_id, cli_assets.clone());
                    }
                    let startup_started = std::time::Instant::now();
                    startup_traces_waiting_for_first_render.insert(client_id, startup_started);
                    log::info!(
                        "startup trace: server received FirstClientConnected client_id={client_id}"
                    );
                    let host_terminal_env = cli_assets.host_terminal_env.clone();
                    let timezone = cli_assets.timezone.clone();
                    let (over_ssh, over_quic) = opening_client_connection(&cli_assets);
                    let supports_session_requests = cli_assets.supports_session_requests;
                    let supports_open_url = cli_assets.supports_open_url;
                    // A replacement server is opened with its source's saved startup assets,
                    // which say how the source was created, not who is opening this server.
                    let creates_detached =
                        cli_assets.creates_detached && cli_assets.update_target.is_none();
                    let (config, layout, allow_bootstrap) =
                        match startup_stage("server.config_and_layout", || {
                            if let Some(selection) = &named {
                                return yinz_config::cli_assets::load_named_startup(
                                    &cli_assets,
                                    selection,
                                )
                                .with_context(|| {
                                    format!(
                                        "Correct the selected input and retry session {:?}. {}",
                                        selection.name,
                                        yinz_runtime::session_checkpoint::named_retry(
                                            &selection.name
                                        )
                                    )
                                });
                            }
                            create_first_run_config_dir(&cli_assets, paths.config());
                            if cli_assets.update_target.is_some() {
                                let config =
                                    update::restore_configuration(&cli_assets, paths.config())?;
                                let layout = update::replacement_layout(&cli_assets)?;
                                return Ok((config, layout, true));
                            }
                            yinz_config::cli_assets::load_config_and_layout(
                                &cli_assets,
                                paths.config(),
                            )
                            .map(|(config, layout)| (config, layout, true))
                        }) {
                            Ok(config_and_layout) => config_and_layout,
                            Err(error) => {
                                let failure = if cli_assets.checked_native_layout {
                                    "failed to load native session configuration and layout"
                                } else {
                                    "failed to load session checkpoint"
                                };
                                let _ = os_input.send_to_client(
                                    client_id,
                                    ServerToClientMsg::Exit {
                                        exit_reason: ExitReason::Error(format!(
                                            "{failure}: {error:#}"
                                        )),
                                    },
                                );
                                Err::<(), _>(error).context(failure).non_fatal();
                                remove_client!(client_id, os_input, session_state, session_data);
                                exit_reason = failure;
                                break;
                            },
                        };
                    // Creating the bootstrap config means it did not exist and its directory is
                    // writable: this is a first start, and only then does the wizard launch.
                    let should_launch_setup_wizard =
                        startup_stage("server.write_initial_config", || {
                            if named.is_some()
                                && allow_bootstrap
                                && let Some(directory) = cli_assets
                                    .config_file_path
                                    .as_deref()
                                    .and_then(std::path::Path::parent)
                            {
                                std::fs::create_dir_all(directory)
                                    .context("create selected bootstrap config directory")
                                    .non_fatal();
                            }
                            allow_bootstrap && write_first_run_config(&cli_assets)
                        });

                    let runtime_config_options = match &cli_assets.configuration_options {
                        Some(configuration_options) => {
                            config.options.merge(configuration_options.clone())
                        },
                        None => config.options.clone(),
                    };

                    let client_attributes = ClientAttributes {
                        size: cli_assets.terminal_window_size,
                        style: Style {
                            application: Default::default(),
                            plugin_terminal: None,
                            agent_theme_mapping: runtime_config_options
                                .agent_theme_mapping
                                .unwrap_or_default(),
                            terminal: config
                                .terminal_theme_config(runtime_config_options.theme.as_ref()),
                            colors: config
                                .theme_config(runtime_config_options.theme.as_ref())
                                .unwrap_or_else(|| default_palette().into()),
                            rounded_corners: config.ui.pane_frames.rounded_corners,
                            hide_session_name: config.ui.pane_frames.hide_session_name,
                        },
                    };

                    info!("FirstClientConnected: client={client_id} initializing session");
                    startup_stage("server.init_session", || {
                        init_session(
                            paths.clone(),
                            observer.clone(),
                            &mut starting_session,
                            os_input.clone(),
                            to_server.clone(),
                            shutdown.clone(),
                            ownership.clone(),
                            session_identity.clone(),
                            session_checkpoint.clone(),
                            client_attributes.clone(),
                            runtime_config_options.clone(),
                            layout.clone(),
                            cli_assets.clone(),
                            config.clone(),
                            named
                                .as_ref()
                                .and_then(|selection| selection.config.site_dir()),
                            client_id,
                        )
                    })
                    .context("initialize session workers")
                    .inspect_err(|error| {
                        os_input
                            .send_to_client(
                                client_id,
                                ServerToClientMsg::Exit {
                                    exit_reason: ExitReason::Error(format!("{error:#}")),
                                },
                            )
                            .context("report refusal to the opening client")
                            .non_fatal();
                    })?;
                    let dirs = session_config_dirs(
                        &cli_assets,
                        named.as_ref().map(|selection| &selection.config),
                        paths.config(),
                    );
                    let session = starting_session
                        .as_mut()
                        .context("session workers were initialized")?;
                    info!("FirstClientConnected: client={client_id} session initialized after {:?}, spawning tabs", startup_started.elapsed());
                    let mut runtime_configuration = config.clone();
                    runtime_configuration.options = runtime_config_options.clone();
                    configuration::log_layout_problems(&config, dirs.layout_dir().as_deref());
                    let seed = session.session_configuration.initialize_config(
                        config.clone(),
                        dirs.clone(),
                        cli_assets.config_file_path.as_deref(),
                    );
                    if let Some(path) = cli_assets.config_file_path.clone() {
                        startup_stage("server.watch_config", || {
                            global_async_runtime::get_tokio_runtime().spawn(
                                report_changes_in_config_file(path, dirs, seed, to_server.clone()),
                            );
                        });
                    }
                    session
                        .session_configuration
                        .set_client_runtime_configuration(client_id, runtime_configuration.clone());
                    // The screen resolved its application baseline from this same config.
                    session
                        .session_configuration
                        .initialize_application_theme(runtime_configuration);
                    let default_input_mode =
                        runtime_config_options.default_mode.unwrap_or_default();
                    session
                        .current_input_modes
                        .insert(client_id, default_input_mode);
                    // An update target opens no initial tabs: the update restores them. The screen
                    // clears the second flag once the first is clear, so it is set last.
                    let opens_tabs = cli_assets.update_target.is_none();
                    let senders = &session.senders;
                    senders
                        .initial_tabs_pending
                        .store(opens_tabs, Ordering::Release);
                    senders
                        .initial_layout_pending
                        .store(opens_tabs, Ordering::Release);
                    publish_session(
                        &mut starting_session,
                        &session_state,
                        &session_data,
                        client_id,
                        client_attributes.size,
                        supports_session_requests,
                    )?;
                    let force = named.as_ref().is_some_and(|selection| selection.force);
                    {
                        let mut state = session_state
                            .write()
                            .to_anyhow()
                            .context("record what the first client opens")?;
                        state.set_open_url_support(client_id, supports_open_url);
                        // Before the tabs are opened, so before any of them can ask.
                        state.opening_asks_to_run = opening_asks_to_run(&layout, force);
                    }
                    let recovery_session = if named.is_some() {
                        session_identity.current()
                    } else {
                        startup_session_name.clone()
                    };
                    recovery_run = yinz_runtime::session_recovery::begin(
                        &paths.session_info_folder(&recovery_session),
                    )
                    .to_log()
                    .ok();
                    // Detached creation waits for this acknowledgement before reporting success.
                    advertise_attachment(&*os_input, client_id, false);
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::SetClientConnection {
                                client_id,
                                over_ssh,
                                over_quic,
                            })
                            .context("recording the first client's connection")
                            .non_fatal();
                    })?;

                    let cwd = session_start_cwd(cli_assets.cwd.as_deref(), &runtime_config_options);
                    let default_shell = thread_bus::default_shell_action(&runtime_config_options);

                    if let Some(operation) = &cli_assets.update_target {
                        uuid::Uuid::parse_str(operation)
                            .context("invalid update target operation")?;
                    } else {
                        first_opening_client = Some((client_id, cli_assets.terminal_window_size));
                        let focused = layout.focused_tab_index().unwrap_or(TabPosition::new(0));
                        let tabs = native_startup_tabs(&layout, force, should_launch_setup_wizard);
                        with_session(&session_data, |session| {
                            session
                                .senders
                                .send_to_screen(ScreenInstruction::OpenInitialTabs {
                                    origin: yinz_bus::screen::InitialTabOrigin::Startup,
                                    cwd,
                                    default_shell,
                                    tabs,
                                    swap_tiled: layout.swap_tiled_layouts,
                                    swap_floating: layout.swap_floating_layouts,
                                    focused,
                                    client_id,
                                })
                                .context("opening the first client's tabs")
                                .non_fatal()
                        })?;
                    }
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_plugin(if creates_detached {
                                PluginInstruction::StartDetached(client_id)
                            } else {
                                PluginInstruction::AddClient(client_id)
                            })
                            .context("adding the first client to the plugins")
                            .non_fatal();
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::SetClientTimezone(
                                client_id, timezone,
                            ))
                            .context("recording the first client timezone")
                            .non_fatal();
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                                client_id,
                                host_terminal_env,
                            ))
                            .context("recording the first client's host terminal")
                            .non_fatal();
                    })?;
                    log::info!("startup trace: server first client dispatch complete client_id={client_id} elapsed_us={}; waiting for first render", startup_started.elapsed().as_micros());
                },
                ServerInstruction::AttachClient(
                    cli_assets,
                    tab_number_to_focus,
                    pane_id_to_focus,
                    client_id,
                ) => {
                    let attach_started_at = std::time::Instant::now();
                    startup_traces_waiting_for_first_render.insert(client_id, attach_started_at);
                    log::info!(
                    "attach trace: server main client_id={client_id} waiting for session_data write lock"
                );
                    let mut rlock = session_data
                        .write()
                        .to_anyhow()
                        .context("access server session state")?;
                    log::info!(
                    "attach trace: server main client_id={client_id} acquired session_data write lock after {:?}",
                    attach_started_at.elapsed()
                );
                    let Some(session_data) = rlock.as_mut() else {
                        // The listener can answer before the creator's opening reaches
                        // this loop. Leave it available for the pending initializer.
                        drop(rlock);
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Error(format!(
                                    "Session {:?} is still starting. {}",
                                    session_identity.current().as_str(),
                                    yinz_runtime::session_checkpoint::named_retry(
                                        session_identity.current().as_str()
                                    )
                                )),
                            },
                        );
                        remove_client!(client_id, os_input, session_state, session_data);
                        startup_traces_waiting_for_first_render.remove(&client_id);
                        continue;
                    };
                    let restored_update = cli_assets.update_resume.as_ref().and_then(|identity| {
                        session_state
                            .write()
                            .ok()?
                            .take_update_restore(identity, cli_assets.native_promotion.is_some())
                    });
                    let config = restored_update
                        .as_ref()
                        .map(|(config, _)| config.clone())
                        .unwrap_or_else(|| session_data.session_configuration.saved_config.clone());
                    let host_terminal_env = cli_assets.host_terminal_env.clone();
                    let timezone = cli_assets.timezone.clone();
                    if let Ok(mut state) = session_state.write() {
                        state
                            .update_client_assets
                            .insert(client_id, cli_assets.clone());
                    }
                    let supports_session_requests = cli_assets.supports_session_requests;
                    let supports_open_url = cli_assets.supports_open_url;
                    let runtime_config_options = if restored_update.is_some() {
                        config.options.clone()
                    } else {
                        match cli_assets.configuration_options {
                            Some(configuration_options) => {
                                config.options.merge(configuration_options)
                            },
                            None => config.options.clone(),
                        }
                    };

                    let client_attributes = ClientAttributes {
                        size: cli_assets.terminal_window_size,
                        style: Style {
                            application: Default::default(),
                            plugin_terminal: None,
                            agent_theme_mapping: runtime_config_options
                                .agent_theme_mapping
                                .unwrap_or_default(),
                            terminal: config
                                .terminal_theme_config(runtime_config_options.theme.as_ref()),
                            colors: config
                                .theme_config(runtime_config_options.theme.as_ref())
                                .unwrap_or_else(|| default_palette().into()),
                            rounded_corners: config.ui.pane_frames.rounded_corners,
                            hide_session_name: config.ui.pane_frames.hide_session_name,
                        },
                    };

                    let mut runtime_configuration = config.clone();
                    runtime_configuration.options = runtime_config_options.clone();
                    session_data
                        .session_configuration
                        .set_client_runtime_configuration(client_id, runtime_configuration);

                    let effective = session_data
                        .session_configuration
                        .get_client_configuration(&client_id);
                    let default_mode = effective.options.default_mode.unwrap_or_default();
                    let effective_keybinds = session_data
                        .session_configuration
                        .with_plugin_defaults(effective.clone())
                        .keybinds;
                    let restored_mode = restored_update
                        .as_ref()
                        .map(|(_, mode)| *mode)
                        .unwrap_or(default_mode);
                    session_data
                        .current_input_modes
                        .insert(client_id, restored_mode);
                    // Before the client counts as attached: from then on a CLI action can act for it
                    // and load a plugin for it, which must find its attachment token.
                    session_data
                        .senders
                        .send_to_plugin(PluginInstruction::ReserveClient(
                            client_id,
                            effective_keybinds.clone(),
                            default_mode,
                        ))
                        .context("reserving the attaching client in the plugins")
                        .non_fatal();
                    {
                        let mut state = session_state
                            .write()
                            .to_anyhow()
                            .context("access server session state")?;
                        state.attach_interactive(client_id, supports_session_requests);
                        state.set_open_url_support(client_id, supports_open_url);
                        state.recognize_resumed(client_id);
                    }

                    log::info!(
                    "attach trace: server main client_id={client_id} waiting for session_state write lock"
                );
                    log::info!(
                    "attach trace: server main client_id={client_id} session state updated after {:?}",
                    attach_started_at.elapsed()
                );

                    log::info!(
                    "attach trace: server main client_id={client_id} enqueue SetClientHostTerminalEnv"
                );
                    session_data
                        .senders
                        .send_to_screen(ScreenInstruction::SetClientTimezone(client_id, timezone))
                        .context("recording the attaching client timezone")
                        .non_fatal();
                    session_data
                        .senders
                        .send_to_screen(ScreenInstruction::SetClientConnection {
                            client_id,
                            over_ssh: cli_assets.over_ssh,
                            over_quic: cli_assets.over_quic,
                        })
                        .context("recording the attaching client's connection")
                        .non_fatal();
                    session_data
                        .senders
                        .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                            client_id,
                            host_terminal_env,
                        ))
                        .context("recording the attaching client's host terminal")
                        .non_fatal();
                    log::info!("attach trace: server main client_id={client_id} enqueue AddClient");
                    session_data
                        .senders
                        .send_to_screen(ScreenInstruction::AddClient(
                            client_id,
                            client_attributes.size,
                            tab_number_to_focus,
                            pane_id_to_focus,
                            Some(screen::InitialClientMode {
                                mode: restored_mode,
                                base_mode: default_mode,
                                keybinds: effective_keybinds,
                            }),
                        ))
                        .context("adding the attaching client to the screen")
                        .non_fatal();
                    session_data
                        .propagate_configuration_changes(vec![(client_id, effective)], false);
                    if let Some((operation, source_client)) = &cli_assets.update_resume
                        && restored_update.is_some()
                    {
                        let restored = yinz_bus::migration::restore_client(
                            &session_data.senders,
                            operation,
                            *source_client,
                            client_id,
                            Duration::from_secs(30),
                        )
                        .context("restore update client state before readiness");
                        if restored.is_ok() && cli_assets.native_promotion.is_some() {
                            session_state
                                .write()
                                .to_anyhow()
                                .context("record promoted native client")?
                                .pending_native_resumed
                                .insert(client_id, (operation.clone(), *source_client));
                        }
                        restored.non_fatal();
                    }
                    log::info!(
                    "attach trace: server main client_id={client_id} attach dispatch complete after {:?}",
                    attach_started_at.elapsed()
                );
                },
                ServerInstruction::AttachWatcherClient(client_id, terminal_size) => {
                    if session_data
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .is_none()
                    {
                        // As for `AttachClient`: no first client ever initialised this session, so
                        // there is nothing to watch. Tell the client rather than unwrap and take
                        // the whole server down.
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Error(
                                    "the session was never initialised, nothing to watch"
                                        .to_owned(),
                                ),
                            },
                        );
                        remove_client!(client_id, os_input, session_state, session_data);
                        continue;
                    }
                    // the client_id was inserted into clients upon ipc tunnel initialization
                    // now that it identified itself as a watcher, we need to convert it

                    // Convert to watcher in SessionState (needed for input filtering in route.rs)
                    session_state
                        .write()
                        .to_anyhow()
                        .context("access server session state")?
                        .convert_client_to_watcher(client_id);

                    // Also notify Screen to add this as a watcher client (for rendering) with the terminal size
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::AddWatcherClient(
                                client_id,
                                terminal_size,
                            ))
                            .context("adding a watcher client to the screen")
                            .non_fatal()
                    })?;
                },
                ServerInstruction::UnblockInputThread => {
                    // Pane closes and plugin reloads release interactive input only. A CLI
                    // must wait for its own route/completion, otherwise it exits before its
                    // reply and that reply can reach a newly allocated client with the same id.
                    let client_ids = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .interactive_client_ids();
                    for client_id in client_ids {
                        send_to_client!(
                            client_id,
                            os_input,
                            ServerToClientMsg::UnblockInputThread,
                            session_state,
                            session_data
                        );
                    }
                },
                ServerInstruction::UnblockCliPipeInput(pipe_name) => send_to_cli_pipe(
                    pipe_name,
                    |pipe_name| ServerToClientMsg::UnblockCliPipeInput { pipe_name },
                    &mut os_input,
                    &session_state,
                    &session_data,
                )?,
                ServerInstruction::CliPipeOutput(pipe_name, output) => send_to_cli_pipe(
                    pipe_name,
                    |pipe_name| cli_pipe_reply(pipe_name, output),
                    &mut os_input,
                    &session_state,
                    &session_data,
                )?,
                ServerInstruction::CliPipeError(pipe_name, error) => send_to_cli_pipe(
                    pipe_name,
                    |_| ServerToClientMsg::LogError { lines: vec![error] },
                    &mut os_input,
                    &session_state,
                    &session_data,
                )?,
                ServerInstruction::EventUpdateToClient(client_id, event_type, event_json) => {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::EventUpdate {
                            event_type: event_type.clone(),
                            event_json: event_json.clone(),
                        },
                        session_state,
                        session_data
                    );
                },
                ServerInstruction::ClientExit(client_id, _)
                | ServerInstruction::SignalQuit(client_id)
                | ServerInstruction::ClientAttachFailed(client_id) => {
                    let intentional = matches!(instruction, ServerInstruction::ClientExit(..));
                    let departure =
                        if matches!(instruction, ServerInstruction::ClientAttachFailed(..)) {
                            Departure::AttachFailed
                        } else {
                            Departure::Quit
                        };
                    let completion_tx = match instruction {
                        ServerInstruction::ClientExit(_, completion) => completion,
                        _ => None,
                    };
                    startup_traces_waiting_for_first_render.remove(&client_id);
                    let ends_session = retire_departing_client(
                        client_id,
                        departure,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    )?;
                    // Cleanup is queued before the action completes.
                    drop(completion_tx);
                    // Only a quitting client can end the session; see `retire_departing_client`.
                    if ends_session {
                        // Refuse new connections now; join workers after leaving the server
                        // loop, once its bounded receiver has been disconnected.
                        if intentional && let Some(run) = &recovery_run {
                            ended_run_note = acknowledge_ended_run(
                                &session_checkpoint,
                                session_identity.current(),
                                run,
                            );
                        }
                        ownership.shutdown().non_fatal();
                        let client_ids_to_cleanup: Vec<ClientId> = session_state
                            .read()
                            .to_anyhow()
                            .context("access server session state")?
                            .clients
                            .iter()
                            .copied()
                            .collect();
                        // Only CLI, pipe and subscription connections remain.
                        for client_id in client_ids_to_cleanup {
                            remove_client!(client_id, os_input, session_state, session_data);
                        }

                        let watcher_client_ids: Vec<ClientId> = session_state
                            .read()
                            .to_anyhow()
                            .context("access server session state")?
                            .watcher_client_ids();
                        for watcher_id in watcher_client_ids {
                            let _ = os_input.send_to_client(
                                watcher_id,
                                ServerToClientMsg::Exit {
                                    exit_reason: ExitReason::Normal,
                                },
                            );
                        }

                        exit_reason = "the last interactive client exited";
                        break;
                    }
                },
                ServerInstruction::NativeUpdate(request) => {
                    provisional.handle(
                        request,
                        &ownership,
                        &*os_input,
                        &session_state,
                        &session_data,
                    )?;
                    provisional.maintain(
                        &ownership,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    )?;
                },
                ServerInstruction::RemoveClient(client_id) => {
                    startup_traces_waiting_for_first_render.remove(&client_id);
                    // Check if this is a watcher
                    let is_watcher = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .is_watcher(&client_id);
                    if is_watcher {
                        remove_watcher_client(
                            client_id,
                            &mut os_input,
                            &session_state,
                            &session_data,
                        )?;
                    } else {
                        // Handle regular client removal
                        remove_client!(client_id, os_input, session_state, session_data);
                    }
                },
                ServerInstruction::KillSession
                | ServerInstruction::KillSessionWithCompletion { .. } => {
                    if let Some(run) = &recovery_run {
                        ended_run_note = acknowledge_ended_run(
                            &session_checkpoint,
                            session_identity.current(),
                            run,
                        );
                    }
                    log::info!("shutdown: KillSession received");
                    // Before any client goes, as in `retire_departing_client`.
                    with_session_mut(&session_data, SessionMetaData::queue_final_save).non_fatal();
                    for (client_id, report_progress) in
                        confirmed_kill_requests(instruction, &server_receiver)
                    {
                        kill_completion_clients.push(client_id);
                        if report_progress {
                            kill_progress_clients.push(client_id);
                            os_input
                                .send_to_client(client_id, ServerToClientMsg::KillSessionProgress)
                                .non_fatal();
                        }
                    }
                    // Keep clients registered until exit; disconnect cleanup would cancel plugin unload.
                    let client_ids = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .client_ids();
                    for client_id in client_ids {
                        if kill_completion_clients.contains(&client_id) {
                            continue;
                        }
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Normal,
                            },
                        );
                        let _ = os_input.remove_client(client_id);
                    }
                    kill_session = true;
                    exit_reason = "KillSession";
                    break;
                },
                ServerInstruction::GetDisconnectTargets(client_id, response) => {
                    let _ = response.send(
                        session_state
                            .read()
                            .to_anyhow()
                            .context("access server session state")?
                            .disconnect_targets(client_id),
                    );
                },
                ServerInstruction::DisconnectAllClientsExcept(client_id)
                | ServerInstruction::DisconnectConfirmedClients(client_id, ..) => {
                    let client_ids = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .disconnect_targets(client_id);
                    if let ServerInstruction::DisconnectConfirmedClients(_, expected, reply) =
                        instruction
                    {
                        // The public wire carries numbers only. They are never reused within a run.
                        let matches = client_ids
                            .iter()
                            .map(|id| id.get())
                            .eq(expected.iter().map(|id| id.get()));
                        if reply.send(client_ids.clone()).is_err()
                            || !matches
                            || client_ids.is_empty()
                        {
                            continue;
                        }
                    }
                    if session_identity.owns_attachment(client_id) {
                        update::native_attachment::Attachments::abort_peers(&session_state)?;
                    }
                    for client_id in client_ids {
                        let _ = os_input.send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::KickedByHost,
                            },
                        );
                        remove_client!(client_id, os_input, session_state, session_data);
                    }
                },
                ServerInstruction::DetachSession(client_ids, completion_tx) => {
                    for client_id in &client_ids {
                        if !session_identity.owns_attachment(*client_id) {
                            continue;
                        }
                        let _ = os_input.send_to_client(
                            *client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Normal,
                            },
                        );
                        let is_watcher = session_state
                            .read()
                            .to_anyhow()
                            .context("inspect detached client kind")?
                            .is_watcher(client_id);
                        if is_watcher {
                            remove_watcher_client(
                                *client_id,
                                &mut os_input,
                                &session_state,
                                &session_data,
                            )?;
                        } else {
                            remove_client!(*client_id, os_input, session_state, session_data);
                        }
                    }
                    drop(completion_tx); // cleanup is queued before the action completes
                },
                output @ (ServerInstruction::ClipboardUpdate(_)
                | ServerInstruction::DesktopNotification(_)
                | ServerInstruction::OpenUrl(..)
                | ServerInstruction::RepaintComplete(_)
                | ServerInstruction::Render(Some(_))) => {
                    publish_screen_output(
                        output,
                        &mut os_input,
                        &session_state,
                        &session_data,
                        &mut startup_traces_waiting_for_first_render,
                    )?;
                },
                ServerInstruction::NativeRenderRequest(client_id, request) => {
                    if session_state.read().to_anyhow()?.is_interactive(&client_id) {
                        with_session(&session_data, |session| {
                            session
                                .senders
                                .send_to_screen(ScreenInstruction::NativeRenderRequest(
                                    client_id, request,
                                ))
                        })?
                        .transpose()?;
                    } else {
                        send_to_client!(
                            client_id,
                            os_input,
                            ServerToClientMsg::NativeRenderResult(
                                yinz_types::render_negotiation::Decision::Rejected(
                                    "native rendering requires an interactive attachment".into()
                                )
                            ),
                            session_state,
                            session_data
                        );
                    }
                },
                ServerInstruction::NativeRenderResult(client_id, decision) => {
                    // The screen's answer can arrive after the client has gone.
                    if session_state.read().to_anyhow()?.is_interactive(&client_id)
                        && let Some(session) = session_data.write().to_anyhow()?.as_mut()
                    {
                        session.observe_native_decision(client_id, &decision);
                    }
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::NativeRenderResult(decision),
                        session_state,
                        session_data
                    );
                },
                ServerInstruction::NativeFrameAck(client_id, seq) => {
                    if route_native_ack(client_id, seq, &*os_input, &session_data)? {
                        // A promoted native window reports readiness by acknowledging
                        // its first rendered frame, as an ANSI successor replies Resumed.
                        let mut state = session_state
                            .write()
                            .to_anyhow()
                            .context("record resumed native client")?;
                        if let Some(resumed) = state.pending_native_resumed.remove(&client_id)
                            && state.is_interactive(&client_id)
                        {
                            state.observe_resumed(client_id, resumed);
                        }
                    }
                },
                ServerInstruction::StructuredRenderSupport {
                    client_id,
                    supported,
                } => {
                    if !session_state.read().to_anyhow()?.is_interactive(&client_id) {
                        continue;
                    }
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::SetStructuredRenderSupport {
                                client_id,
                                supported,
                            })
                            .context("set native render capability")
                            .non_fatal();
                    })?;
                },
                ServerInstruction::NativeWriterSealed(client) => {
                    observe_native_refusal(
                        client,
                        &*os_input,
                        &session_state,
                        &session_data,
                        &mut draining,
                    )?;
                },
                ServerInstruction::RenderFrames(frames) => {
                    for (client, frame) in frames {
                        if let Err(error) = os_input
                            .send_to_client(client, ServerToClientMsg::RenderFrame { frame })
                        {
                            if matches!(
                                error.downcast_ref::<YinzError>(),
                                Some(YinzError::NativeOutputSealed { .. })
                            ) {
                                observe_native_refusal(
                                    client,
                                    &*os_input,
                                    &session_state,
                                    &session_data,
                                    &mut draining,
                                )?;
                            } else {
                                log::warn!(
                                    "native frame delivery to client {client} failed: {error:#}"
                                );
                                remove_client!(client, os_input, session_state, session_data);
                            }
                        }
                    }
                },
                ServerInstruction::Render(None)
                | ServerInstruction::SessionMovedAway
                | ServerInstruction::OpeningLayoutFailed { .. } => {
                    let moved_away = matches!(instruction, ServerInstruction::SessionMovedAway);
                    let opening_failure = match instruction {
                        ServerInstruction::OpeningLayoutFailed { client_id, cause } =>
                            first_opening_client.filter(|(id, _)| *id == client_id).map(|(_, grid)| (
                                client_id,
                                format!("Initial layout failed at {} columns by {} rows: {cause}", grid.cols, grid.rows)
                            )),
                        _ => None,
                    };
                    let mut client_ids = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .client_ids();
                    // If the last pane was that of a blocking command, the command's router still
                    // has to report how it ended. Its client stops at the first `Exit`, so let
                    // that one go first, but do not keep any window open for it.
                    let is_unanswered = |client_id: &ClientId| {
                        session_state
                            .read()
                            .is_ok_and(|state| state.blocking_commands.contains(client_id))
                    };
                    client_ids.sort_by_cached_key(is_unanswered);
                    let deadline = std::time::Instant::now() + BLOCKING_COMMAND_ANSWER_TIMEOUT;
                    // Keep IDs reserved for shutdown so plugin unload can finish.
                    for client_id in client_ids {
                        while is_unanswered(&client_id) && std::time::Instant::now() < deadline {
                            thread::sleep(Duration::from_millis(5));
                        }
                        let exit_reason = match &opening_failure {
                            Some((opening_client, message)) if *opening_client == client_id => {
                                ExitReason::Error(message.clone())
                            },
                            _ => ExitReason::Normal,
                        };
                        let _ = os_input
                            .send_to_client(client_id, ServerToClientMsg::Exit { exit_reason });
                        let _ = os_input.remove_client(client_id);
                    }

                    // Also disconnect all watchers
                    let watcher_ids: Vec<ClientId> = session_state
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .watchers
                        .iter()
                        .copied()
                        .collect();
                    for watcher_id in watcher_ids {
                        let _ = os_input.send_to_client(
                            watcher_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Normal,
                            },
                        );
                        let _ = os_input.remove_client(watcher_id);
                    }
                    if moved_away {
                        ended_run_note = discard_moved_session(
                            &session_checkpoint,
                            ownership.clone(),
                            session_identity.current(),
                            recovery_run.take(),
                        );
                        exit_reason = "the last pane moved to another session";
                    } else {
                        if let Some(run) = &recovery_run {
                            ended_run_note = acknowledge_ended_run(
                                &session_checkpoint,
                                session_identity.current(),
                                run,
                            );
                        }
                        exit_reason = "the last pane closed";
                    }
                    break;
                },
                ServerInstruction::Error(backtrace) => {
                    notify_shutdown_error(&mut os_input, &session_state, &backtrace);
                    exit_reason = "a fatal error in the server";
                    break;
                },
                ServerInstruction::ConnStatus(client_id) => {
                    // A liveness probe from `assert_socket` in `sessions.rs`. It is
                    // answered from this loop on purpose: the probe has a receive
                    // deadline, so a loop that is parked — joining threads, stuck
                    // on a lock — does not answer in time and reads as unresponsive.
                    // That is the property callers rely on: a server that answers
                    // here can also take an `AttachClient` next.
                    let started_at = std::time::Instant::now();
                    log::info!(
                    "attach trace: server main client_id={client_id} ConnStatus reply queue begin"
                );
                    let result = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Connected {
                            native_render_revision: None,
                            warp_companions: true,
                            warp_held_terminals: true,
                            warp_agent_tracking: true,
                            warp_pane_metadata: true,
                            warp_terminal_state: yinz_types::data::WARP_TERMINAL_STATE_VERSION,
                            signal_quit: true,
                            update_protocol: yinz_types::session_update::PROTOCOL_VERSION,
                            server_version: yinz_runtime::consts::VERSION.to_owned(),
                            server_host: yinz_runtime::host_identity::host_display_name(),
                        },
                    );
                    log::info!(
                    "attach trace: server main client_id={client_id} ConnStatus reply queued after {:?} ({})",
                    started_at.elapsed(),
                    if result.is_ok() { "ok" } else { "error" }
                );
                    // The router queues RemoveClient after ConnStatus and owns the removal.
                },
                ServerInstruction::Log(lines_to_log, client_id, completion_tx) => {
                    // A timed-out route has already answered its request; a late reply would
                    // follow that answer.
                    if completion_tx
                        .as_ref()
                        .is_some_and(NotificationEnd::is_cancelled)
                    {
                        continue;
                    }
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::Log {
                            lines: lines_to_log
                        },
                        session_state,
                        session_data
                    );
                },
                ServerInstruction::LogError(lines_to_log, client_id, completion_tx) => {
                    // A timed-out route has already answered its request; a late reply would
                    // follow that answer.
                    if completion_tx
                        .as_ref()
                        .is_some_and(NotificationEnd::is_cancelled)
                    {
                        continue;
                    }
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::LogError {
                            lines: lines_to_log
                        },
                        session_state,
                        session_data
                    );
                },
                ServerInstruction::SessionRequest {
                    client,
                    request,
                    reply,
                } => {
                    route_session_request(
                        client,
                        request,
                        reply,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    );
                },
                ServerInstruction::UpdateClientReady {
                    client,
                    operation,
                    source_client,
                } => {
                    if session_state.read().is_ok_and(|state| {
                        state.is_interactive(&client)
                            && state
                                .update_client_assets
                                .get(&client)
                                .is_some_and(update::update_participant)
                    }) {
                        send_to_client!(
                            client,
                            os_input,
                            ServerToClientMsg::UpdateRequest(yinz_types::update_client::Request {
                                token: operation.clone(),
                                request: yinz_types::update_client::ClientRequest::Ready {
                                    operation,
                                    source_client
                                },
                            }),
                            session_state,
                            session_data
                        );
                    }
                },
                ServerInstruction::SessionUpdateStatus(client) => {
                    let text = update::active_status(client, &session_state, &session_data)
                        .unwrap_or_else(|error| format!("Yinz update: {error:#}"));
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                            .non_fatal()
                    })?;
                },
                ServerInstruction::StartSessionUpdate(client) => {
                    let request = yinz_types::session_update::Request {
                        token: uuid::Uuid::new_v4().to_string(),
                        operation: uuid::Uuid::new_v4().to_string(),
                        command: yinz_types::session_update::Command::Start,
                    };
                    let result = update::handle(request, client, &session_state, &session_data);
                    let text = match result.result {
                        Ok(status) => format!(
                            "Yinz update: {}",
                            status["phase"].as_str().unwrap_or("starting")
                        ),
                        Err(error) => format!("Yinz update: {error}"),
                    };
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                            .non_fatal()
                    })?;
                },
                ServerInstruction::StartPrereleaseSessionUpdate(client) => {
                    let request = yinz_types::session_update::Request {
                        token: uuid::Uuid::new_v4().to_string(),
                        operation: uuid::Uuid::new_v4().to_string(),
                        command: yinz_types::session_update::Command::StartPrerelease,
                    };
                    let result = update::handle(request, client, &session_state, &session_data);
                    let text = match result.result {
                        Ok(status) => format!(
                            "Yinz update: {}",
                            status["phase"].as_str().unwrap_or("starting")
                        ),
                        Err(error) => format!("Yinz update: {error}"),
                    };
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                            .non_fatal()
                    })?;
                },
                ServerInstruction::StartSourceSessionUpdate(client) => {
                    let request = yinz_types::session_update::Request {
                        token: uuid::Uuid::new_v4().to_string(),
                        operation: uuid::Uuid::new_v4().to_string(),
                        command: yinz_types::session_update::Command::StartSource,
                    };
                    let result = update::handle(request, client, &session_state, &session_data);
                    let text = match result.result {
                        Ok(status) => format!(
                            "Yinz update: {}",
                            status["phase"].as_str().unwrap_or("starting")
                        ),
                        Err(error) => format!("Yinz update: {error}"),
                    };
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                            .non_fatal()
                    })?;
                },
                ServerInstruction::UpdateRequest {
                    client,
                    request,
                    reply,
                } => {
                    update::route_client_request(
                        client,
                        request,
                        reply,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    );
                },
                ServerInstruction::UpdateReply(client, reply) => {
                    let mut state = session_state
                        .write()
                        .to_anyhow()
                        .context("route client update reply")?;
                    if let Ok(yinz_types::update_client::ClientReply::Resumed {
                        operation,
                        source_client,
                    }) = &reply.result
                        && state.is_interactive(&client)
                        && state.update_client_assets.get(&client).is_some_and(|a| {
                            update::update_participant(a)
                                && a.update_resume
                                    .as_ref()
                                    .is_some_and(|(expected, original)| {
                                        expected == operation && original == source_client
                                    })
                        })
                    {
                        state.observe_resumed(client, (operation.clone(), *source_client));
                    }
                    state.update_requests.answer(client, reply);
                },
                ServerInstruction::NativeTransition { client, request } => {
                    let transition = request.transition;
                    let result = provisional.decide(client, &request, &session_state);
                    if let Err(refusal) = result {
                        log::info!("refusing native {transition:?} for client {client}: {refusal}");
                    }
                    send_to_client!(
                        client,
                        os_input,
                        ServerToClientMsg::NativeTransitionDecision(
                            yinz_types::update_client::NativeTransitionDecision {
                                transition,
                                result
                            }
                        ),
                        session_state,
                        session_data
                    );
                },
                ServerInstruction::SessionReply(client, reply) => {
                    session_state
                        .write()
                        .to_anyhow()
                        .context("complete session request")?
                        .complete_session_request(client, reply);
                },
                ServerInstruction::SwitchSession(
                    connect_to_session,
                    client_id,
                    mut completion_tx,
                ) => {
                    let retained = handoff_session_switch(
                        client_id,
                        connect_to_session,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    )?;
                    if let Some(completion) = &mut completion_tx {
                        completion.switch_source_retained = retained;
                    }
                },
                ServerInstruction::AssociatePipeWithClient { pipe_id, client_id } => {
                    session_state
                        .write()
                        .to_anyhow()
                        .context("access server session state")?
                        .associate_pipe_with_client(pipe_id, client_id);
                },
                ServerInstruction::ChangeMode(client_id, input_mode, completion) => {
                    change_client_mode(
                        client_id,
                        input_mode,
                        completion,
                        &session_state,
                        &session_data,
                    )
                    .non_fatal();
                },
                ServerInstruction::SetCommandPaletteOpen(client_id, open) => {
                    dispatch_command_palette(
                        client_id,
                        open,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    )?;
                },
                ServerInstruction::ResolveLockedEscape(client_id, token) => {
                    let mut guard = session_data
                        .write()
                        .to_anyhow()
                        .context("locking escape state")?;
                    if let Some(session) = guard.as_mut() {
                        session.resolve_locked_escape(client_id, token).non_fatal();
                    }
                },
                ServerInstruction::ChangeModeForAllClients(input_mode) => {
                    with_session_mut(&session_data, |session| {
                        session.change_mode_for_all_clients(input_mode)
                    })?;
                },
                ServerInstruction::GetConfigurationRevision(reply) => {
                    let result =
                        with_session(&session_data, SessionMetaData::configuration_revision)?
                            .unwrap_or_else(|| Err("Session is unavailable".into()));
                    let _ = reply.send(result);
                },
                ServerInstruction::ConfigurationEditor { edit, theme, reply } => {
                    edit_configuration(
                        edit,
                        theme.as_deref(),
                        reply,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    )?;
                },
                ServerInstruction::SavePaletteTheme {
                    cancelled,
                    client,
                    request,
                    name,
                    permanent,
                } => {
                    with_session_mut(&session_data, |session| {
                        let result = session
                            .apply_palette_theme(client, request, &name, permanent, &cancelled);
                        if let Err(error) = result {
                            session
                                .senders
                                .send_to_screen(ScreenInstruction::PaletteThemeSaved {
                                    client,
                                    request,
                                    result: Err(error),
                                })
                                .context("replying to theme edit")
                                .non_fatal();
                        }
                    })?;
                },
                ServerInstruction::Reconfigure {
                    client_id,
                    config,
                    write_config_to_disk,
                } => {
                    match reconfigure_client(
                        client_id,
                        config,
                        write_config_to_disk,
                        &session_state,
                        &session_data,
                    ) {
                        Ok(true) => notify_config_file_updated(
                            &mut os_input,
                            &session_state,
                            &session_data,
                        )?,
                        Ok(false) => {},
                        Err(error) => Err::<(), _>(error).non_fatal(),
                    }
                },
                ServerInstruction::ReconfigureAllClients {
                    config,
                    write_config_to_disk,
                    completion,
                } => {
                    if reconfigure_all_clients(
                        config,
                        write_config_to_disk,
                        completion,
                        &session_state,
                        &session_data,
                    ) {
                        notify_config_file_updated(&mut os_input, &session_state, &session_data)?;
                    }
                },
                ServerInstruction::ConfigWrittenToDisk { change, reply } => {
                    let delivery = configuration::handle_disk_change(&session_data, change)?;
                    let _ = reply.send(delivery);
                    if delivery == yinz_config::config::DiskConfigDelivery::Accepted {
                        notify_config_file_updated(&mut os_input, &session_state, &session_data)?;
                    }
                },
                ServerInstruction::ResetManifestKeybinds(plugin_id) => {
                    with_session_mut(&session_data, |session| {
                        session.reset_manifest_keybinds(plugin_id);
                    })?;
                },
                ServerInstruction::RebindKeys {
                    client_id,
                    keys_to_rebind,
                    keys_to_unbind,
                    write_config_to_disk,
                    plugin_id,
                } => {
                    if let Some(plugin_id) = plugin_id {
                        let mut keybinds = Keybinds::default();
                        for (mode, key, actions) in keys_to_rebind {
                            keybinds.0.entry(mode).or_default().insert(key, actions);
                        }
                        with_session_mut(&session_data, |session| {
                            let changes = session
                                .session_configuration
                                .register_plugin_default_keybinds(plugin_id, keybinds);
                            session.propagate_configuration_changes(changes, false);
                        })?;
                        continue;
                    }
                    rebind_client_keys(
                        client_id,
                        keys_to_rebind,
                        keys_to_unbind,
                        write_config_to_disk,
                        &session_state,
                        &session_data,
                    )
                    .non_fatal();
                },
                ServerInstruction::RebindKeysGuarded {
                    client_id,
                    rebind,
                    reply,
                } => {
                    // Without an answer the plugin reports the outcome as unknown.
                    match rebind_client_keys_guarded(
                        client_id,
                        *rebind,
                        &session_state,
                        &session_data,
                    ) {
                        Ok(outcome) => {
                            let _ = reply.send(outcome);
                        },
                        Err(error) => Err::<(), _>(error)
                            .context("rebinding keys against expected bindings")
                            .non_fatal(),
                    }
                },
                ServerInstruction::SetInputLayer {
                    generation,
                    client_id,
                    layer,
                    reply,
                } => {
                    input_layers::set_input_layer(
                        generation,
                        client_id,
                        layer,
                        reply,
                        &session_state,
                        &session_data,
                    );
                },
                ServerInstruction::TerminalPixelDimensions {
                    client_id,
                    pixel_dimensions,
                } => {
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::TerminalPixelDimensions(
                                client_id,
                                pixel_dimensions,
                            ))
                            .context("recording the client's pixel geometry")
                            .non_fatal();
                    })?;
                },
                ServerInstruction::KittyGraphicsSupport {
                    client_id,
                    supported,
                } => {
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::SetKittyGraphicsSupport {
                                client_id,
                                supported,
                            })
                            .context("recording the client's kitty graphics support")
                            .non_fatal();
                    })?;
                },
                ServerInstruction::KittyKeyboardSupport {
                    client_id,
                    supported,
                } => {
                    if session_state.read().to_anyhow()?.is_interactive(&client_id)
                        && let Some(session) = session_data.write().to_anyhow()?.as_mut()
                    {
                        session.report_keyboard_support(client_id, supported);
                    }
                },
                ServerInstruction::SynchronizedOutputSupport {
                    client_id,
                    supported,
                } => {
                    // Unwrapped like its neighbours would be unsafe here: this one can arrive while
                    // the session is being torn down, having come from a client socket rather than
                    // from inside the server.
                    if let Some(session_data) = session_data
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .as_ref()
                    {
                        let _ = session_data.senders.send_to_screen(
                            ScreenInstruction::SetSynchronizedOutputSupport {
                                client_id,
                                supported,
                            },
                        );
                    }
                },
                ServerInstruction::ClearMouseHelpText(client_id) => {
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::ClearMouseHelpText(client_id))
                            .context("clearing the mouse help text")
                            .non_fatal()
                    })?;
                },
                ServerInstruction::ClearCommandOutputFlash(pane_id) => {
                    with_session(&session_data, |session| {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::ClearCommandOutputFlash(pane_id))
                            .context("clearing a command output flash")
                            .non_fatal()
                    })?;
                },
                ServerInstruction::ForwardQueryToHost(token, query_bytes, resolve_async) => {
                    // The last-active interactive client's terminal is the best proxy for
                    // what the user is looking at; otherwise use the lowest interactive ID.
                    let target_client_id = {
                        let mut session = session_state
                            .write()
                            .to_anyhow()
                            .context("access server session state")?;
                        let picked = session.pick_forward_target();
                        if let Some(cid) = picked {
                            session.mark_forward_in_flight(token, cid);
                        }
                        picked
                    };
                    if let Some(client_id) = target_client_id {
                        send_to_client!(
                            client_id,
                            os_input,
                            ServerToClientMsg::ForwardQueryToHost {
                                token,
                                query_bytes,
                                resolve_async
                            },
                            session_state,
                            session_data
                        );
                    } else {
                        // No interactive client to ask — synthesize an empty reply
                        // so `Screen`'s in-flight slot releases. Without
                        // this, a detached session (apps still running)
                        // accumulates forwards in `forward_queue` with
                        // no way for them to drain until someone
                        // reattaches.
                        log::warn!(
                        "No interactive client to forward host query (token={}); returning empty reply",
                        token
                    );
                        if let Some(session) = session_data
                            .read()
                            .to_anyhow()
                            .context("access server session state")?
                            .as_ref()
                        {
                            let _ = session.senders.send_to_screen(
                                ScreenInstruction::ForwardedReplyFromHost {
                                    token,
                                    reply_bytes: Vec::new(),
                                },
                            );
                        }
                    }
                },
                ServerInstruction::KeyPassthroughChanged(
                    client_id,
                    _old_pane_id,
                    new_pane_id,
                    should_route,
                    entered_from_direction,
                    notify_guest,
                ) => {
                    change_key_passthrough(
                        client_id,
                        new_pane_id,
                        should_route,
                        entered_from_direction,
                        notify_guest,
                        &session_state,
                        &session_data,
                    )
                    .non_fatal();
                },
                ServerInstruction::EmitNestedSessionFrameToClient(client_id, payload_bytes) => {
                    send_to_client!(
                        client_id,
                        os_input,
                        ServerToClientMsg::EmitNestedSessionFrame { payload_bytes },
                        session_state,
                        session_data
                    );
                },
            }
        }

        Ok(())
    })();
    if let Err(error) = outcome {
        exit_reason = "failed to initialize or access server session state";
        notify_shutdown_error(&mut os_input, &session_state, &format!("{error:#}"));
        Err::<(), _>(error)
            .context("server shutting down")
            .non_fatal();
    }

    let shutdown_started = std::time::Instant::now();
    let mut progress = || {
        for client_id in &kill_progress_clients {
            os_input
                .send_to_client(*client_id, ServerToClientMsg::KillSessionProgress)
                .non_fatal();
        }
    };
    if let Ok(mut state) = session_state.write() {
        state.update_requests.shutdown();
        for (_, PendingSessionRequest { sender, .. }) in state.session_requests.drain() {
            let _ = sender.send(Err("Session is shutting down".into()));
        }
    }
    log::info!("Server exiting: {exit_reason}");
    update::native_attachment::Attachments::abort_peers(&session_state).non_fatal();
    shutdown.begin();
    // No one drains this bounded channel now. Disconnect it before joining workers that
    // may still send to the server, so a full queue cannot hold up their shutdown.
    for client in draining.keys() {
        os_input.abort_native_drain(*client, None);
    }
    drop(server_receiver);
    drop(panic_receiver);

    ownership.shutdown().non_fatal();
    progress();

    let mut session_metadata = take_session_for_shutdown(&session_data);
    log::info!(
        "shutdown: session data taken at {:?}",
        shutdown_started.elapsed()
    );
    if let Some(session) = &mut session_metadata {
        session.finish_final_save(FINAL_SAVE_TIMEOUT, &mut progress);
        if let Some(note) = ended_run_note {
            session.finish_ended_run_note(note, FINAL_SAVE_TIMEOUT, &mut progress);
        }
    }

    // Drop cached session data before exit. This joins the pty thread, which
    // drops `Pty` and closes every pane — which is what terminates each pane's
    // supervisor, via `clear_terminal_id`.
    //
    // Taken out under the lock above and dropped outside it: those joins must not run with the
    // write lock held, or route threads still blocked on `session_data.read()` stay
    // blocked for the whole shutdown instead of seeing the socket close.
    let tracking = if !kill_completion_clients.is_empty() {
        os_input.begin_confirmed_pty_host_shutdown()
    } else {
        Ok(())
    };
    progress();
    drop(starting_session);
    drop(session_metadata);
    progress();
    log::info!(
        "shutdown: workers dropped at {:?}",
        shutdown_started.elapsed()
    );

    // Belt and braces. A supervisor that outlived the sweep above would be a
    // leaked user process holding a live shell, invisible until `pty-host list`.
    os_input.shutdown_pty_hosts();
    progress();
    log::info!(
        "shutdown: PTY hosts stopped at {:?}",
        shutdown_started.elapsed()
    );
    // A kill by name also reaches what an earlier incarnation of this session
    // left detached when it died without shutting down. Only on a kill: a detach
    // or a last-client exit is not the user saying those panes are done.
    let owned_teardown = tracking.and_then(|_| os_input.confirm_pty_host_shutdown());
    progress();
    log::info!(
        "shutdown: PTY host shutdown confirmed at {:?}",
        shutdown_started.elapsed()
    );
    let cleanup = if kill_session {
        os_input.terminate_orphaned_pty_hosts(session_identity.current().as_str(), &mut progress)
    } else {
        Ok(())
    };

    log::info!(
        "shutdown: orphan cleanup returned at {:?}",
        shutdown_started.elapsed()
    );
    let teardown = owned_teardown.and(cleanup);
    if kill_completion_clients.is_empty() {
        teardown.non_fatal();
    } else {
        let error = teardown
            .err()
            .map(|e| format!("shutdown incomplete: {e:#}"));
        for client_id in kill_completion_clients {
            os_input
                .send_to_client(
                    client_id,
                    ServerToClientMsg::KillSessionComplete {
                        error: error.clone(),
                    },
                )
                .non_fatal();
        }
    }

    // Every break above sends the clients an `Exit` first, but sending only
    // queues it — the writer threads are detached, so without this wait the
    // process can exit before the bytes are written and a client that was told
    // why the session ended sees a bare hangup instead.
    os_input.flush_client_writers(CLIENT_WRITER_FLUSH_TIMEOUT);
    log::info!(
        "shutdown: client writers flushed at {:?}",
        shutdown_started.elapsed()
    );
}

/// The clients waiting for this shutdown's outcome, and whether each wants progress replies.
///
/// Kill requests can race, such as an update retiring its source server while someone kills the
/// session. One queued behind `first` waits for the same teardown, and the `Exit` other clients
/// get would tell it that the teardown was unconfirmed.
fn confirmed_kill_requests(
    first: ServerInstruction,
    queued: &channels::Receiver<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<(ClientId, bool)> {
    std::iter::once(first)
        .chain(queued.try_iter().map(|(instruction, _)| instruction))
        .filter_map(|instruction| match instruction {
            ServerInstruction::KillSessionWithCompletion {
                client_id,
                report_progress,
            } => Some((client_id, report_progress)),
            _ => None,
        })
        .collect()
}

/// The directory a new session's first panes open in, when one was asked for: the client's
/// explicit directory, else the configured `default_cwd`.
fn session_start_cwd(client_cwd: Option<&Path>, options: &Options) -> Option<PathBuf> {
    client_cwd
        .map(Path::to_path_buf)
        .or_else(|| options.default_cwd.clone())
}

fn advertise_attachment(os_input: &dyn ServerOsApi, client_id: ClientId, watcher: bool) {
    os_input
        .send_to_client(
            client_id,
            ServerToClientMsg::Connected {
                native_render_revision: (!watcher)
                    .then_some(yinz_types::render_negotiation::REVISION),
                warp_companions: true,
                warp_held_terminals: true,
                warp_agent_tracking: true,
                warp_pane_metadata: true,
                warp_terminal_state: yinz_types::data::WARP_TERMINAL_STATE_VERSION,
                signal_quit: true,
                update_protocol: yinz_types::session_update::PROTOCOL_VERSION,
                server_version: yinz_runtime::consts::VERSION.to_owned(),
                server_host: yinz_runtime::host_identity::host_display_name(),
            },
        )
        .context("advertise attachment capabilities")
        .non_fatal();
}

fn install_server_panic_hook(
    to_panic: SenderWithContext<ServerInstruction>,
    log_file: std::path::PathBuf,
) {
    std::panic::set_hook(Box::new(move |info| {
        yinz_runtime::errors::handle_panic(info, Some(&to_panic), &log_file);
    }));
}

/// Make the session available to the routers. Keeps partial startup owned by the shutdown path
/// until both shared locks are available.
///
/// The screen gets the size from the first client's message before that. A router holds a resize
/// that arrives during startup and sends it as soon as the session is published, so this size
/// would otherwise overwrite the newer one.
fn publish_session(
    starting: &mut Option<SessionMetaData>,
    session_state: &RwLock<SessionState>,
    session_data: &RwLock<Option<SessionMetaData>>,
    client_id: ClientId,
    client_size: yinz_types::pane_size::Size,
    supports_session_requests: bool,
) -> Result<()> {
    let mut data = session_data
        .write()
        .to_anyhow()
        .context("publish initialized session")?;
    let mut state = session_state
        .write()
        .to_anyhow()
        .context("attach first client")?;
    if let Some(session) = starting.as_ref() {
        session
            .senders
            .send_to_screen(ScreenInstruction::RecomputeTabSize(client_id, client_size))
            .context("sizing the first client's tabs")
            .non_fatal();
    }
    state.attach_interactive(client_id, supports_session_requests);
    *data = starting.take();
    Ok(())
}

fn spawn_session_worker(
    name: &'static str,
    task: impl FnOnce() + Send + 'static,
) -> Result<thread::JoinHandle<()>> {
    #[cfg(test)]
    if let Some(result) = session_shutdown_tests::injected_worker_spawn(name) {
        return result.with_context(|| format!("start {name} thread"));
    }
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(task)
        .with_context(|| format!("start {name} thread"))
}

/// Only shutdown may inspect poisoned state, to close sockets without resuming session work.
fn notify_shutdown_error(
    os_input: &mut Box<dyn ServerOsApi>,
    session_state: &RwLock<SessionState>,
    message: &str,
) {
    let clients = {
        let state = session_state
            .read()
            .unwrap_or_else(|error| error.into_inner());
        state
            .clients
            .union(&state.watchers)
            .copied()
            .collect::<Vec<_>>()
    };
    for client_id in clients {
        os_input
            .send_to_client(
                client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(message.to_owned()),
                },
            )
            .context("notify client of server shutdown")
            .non_fatal();
        os_input
            .remove_client(client_id)
            .context("close client during server shutdown")
            .non_fatal();
    }
}

/// Extract ownership for disposal; the poison stays set and no live operation is resumed.
fn take_session_for_shutdown(
    session_data: &RwLock<Option<SessionMetaData>>,
) -> Option<SessionMetaData> {
    session_data
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .take()
}

fn init_session(
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    starting_session: &mut Option<SessionMetaData>,
    os_input: Box<dyn ServerOsApi>,
    to_server: SenderWithContext<ServerInstruction>,
    shutdown: Shutdown,
    ownership: Arc<yinz_ipc::session_ownership::SessionOwnership>,
    session_identity: envs::SessionState,
    session_checkpoint: Arc<background_jobs::SessionCheckpointWriter>,
    client_attributes: ClientAttributes,
    config_options: Options,
    layout: Layout,
    cli_assets: CliAssets,
    mut config: Config,
    site_dir: Option<&Path>,
    client_id: ClientId,
) -> Result<()> {
    use yinz_runtime::logging::startup_stage;
    config.options = config.options.merge(config_options.clone());

    yinz_terminal::panes::scrollback::configure(
        config_options
            .scroll_buffer_size
            .unwrap_or(DEFAULT_SCROLL_BUFFER_SIZE),
    );

    let (to_screen, screen_receiver): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    let to_screen = shutdown.sender(to_screen);

    let (to_screen_bounded, bounded_screen_receiver): ChannelWithContext<ScreenInstruction> =
        channels::bounded(50);
    let to_screen_bounded = shutdown.sender(to_screen_bounded);

    let (to_plugin, plugin_receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    let to_plugin = shutdown.sender(to_plugin);
    let (to_pty, pty_receiver): ChannelWithContext<PtyInstruction> = channels::unbounded();
    let to_pty = shutdown.sender(to_pty);

    let (to_pty_writer, pty_writer_receiver): ChannelWithContext<PtyWriteInstruction> =
        channels::unbounded();
    let to_pty_writer = shutdown.sender(to_pty_writer);

    let (to_background_jobs, background_jobs_receiver): ChannelWithContext<BackgroundJob> =
        channels::unbounded();
    let to_background_jobs = shutdown.sender(to_background_jobs);

    let startup_started = std::time::Instant::now();
    log::info!("startup: host identity initialization starting");
    // Determine and initialize the data directory
    let data_dir = cli_assets
        .data_dir
        .unwrap_or_else(|| paths.data_dir().to_path_buf());
    let generation = startup_stage("server.pin_builtin_generation", || {
        yinz_plugin_host::pin_generation(&data_dir)
    })?;
    // Unit tests can run a real OS backend inside libtest. Only the xtask companion
    // has the bundled runner entry point in that process.
    let generation = if cfg!(test) || os_input.uses_test_companion() {
        generation.with_test_companion()
    } else {
        generation
    };
    // Panes run in their own working directories, so a relative `--data-dir` is resolved
    // here, against the server's. No pane exists yet, as for `set_pty_host_enabled` below.
    os_input.set_session_data_dir(
        std::path::absolute(&data_dir)
            .context("resolve session data directory for panes")
            .to_log()
            .unwrap_or_else(|_| data_dir.clone()),
    );
    // Before anything can write to the plugin data store: this is the one place that holds both
    // the data dir and the options the id is resolved from, and every later reader takes what is
    // cached here. See `yinz_runtime::host_identity`.
    // The session's one runtime context: its paths with the session data dir, and the host id
    // resolved once from them and the configured id. Every bus and the server OS carry it.
    let context = startup_stage("server.host_identity", || {
        Arc::new(RuntimeContext::open(
            Arc::new(paths.as_ref().clone().with_data_dir(data_dir.clone())),
            config.options.host_id.as_ref(),
        ))
    });
    os_input.set_runtime_context(context.clone());
    log::info!(
        "startup: host identity initialized at {:?}",
        startup_started.elapsed()
    );
    let data_access = Arc::new(startup_stage("server.data_access", || {
        DataAccess::sqlite(&data_dir)
    }));

    let serialization_interval = config_options.serialization_interval;
    let disable_session_metadata = config_options.disable_session_metadata.unwrap_or(false);

    // Config only exists once a client has connected, long after the pty backend
    // was built, so this is the first point at which we can know. It is safe to
    // be this late: the pty thread does not exist yet, so no pane can have been
    // spawned. Session-scoped by construction — attaching later with different
    // config will not change it.
    #[cfg(unix)]
    os_input.set_pty_host_enabled(
        config
            .options
            .detachable_panes
            .unwrap_or(yinz_types::input::options::DEFAULT_DETACHABLE_PANES),
    );
    let default_shell = thread_bus::default_shell_action(&config_options);
    let path_to_default_shell = config_options
        .default_shell
        .clone()
        .unwrap_or_else(get_default_shell);

    let default_mode = config_options.default_mode.unwrap_or_default();
    let default_keybinds = config.keybinds.clone();

    let launches = Arc::new(yinz_bus::agent_launch::LaunchRuntime {
        host_id: context.host_id.clone(),
        ..Default::default()
    });
    let web_configuration = web::configure(&config, &data_dir)
        .context("configure session web listener")
        .unwrap_or_else(|error| {
            Err::<(), _>(error).non_fatal();
            None
        });
    let web_settings = web_configuration
        .as_ref()
        .map(|(settings, _)| settings.clone());
    let web_params = web_configuration.map(|(_, params)| params);
    let web_site = web_params
        .as_ref()
        .map(|params| (params.site.clone(), params.application.clone()));
    let session_update_quiesced = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let initial_tabs_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let initial_layout_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let agent_reports_sealed = Arc::new(std::sync::Mutex::new(false));
    let render_pacing = Arc::new(yinz_bus::render_pacing::RenderPacing::default());
    let session = starting_session.insert(SessionMetaData {
        final_save: FinalSave {
            enabled: !disable_session_metadata,
            ..Default::default()
        },
        shutdown: shutdown.clone(),
        data_access: data_access.clone(),
        senders: ThreadSenders {
            launches: launches.clone(),
            session: session_identity.clone(),
            session_update_quiesced: session_update_quiesced.clone(),
            initial_tabs_pending: initial_tabs_pending.clone(),
            initial_layout_pending: initial_layout_pending.clone(),
            agent_reports_sealed: agent_reports_sealed.clone(),
            render_pacing: render_pacing.clone(),
            to_screen: Some(to_screen.clone()),
            to_pty: Some(to_pty.clone()),
            to_plugin: Some(to_plugin.clone()),
            to_pty_writer: Some(to_pty_writer.clone()),
            to_background_jobs: Some(to_background_jobs.clone()),
            to_server: Some(to_server.clone()),
            session_checkpoint: session_checkpoint.clone(),
            session_ownership: Some(Arc::downgrade(&ownership)),
            context: Some(context.clone()),
        },
        default_shell: default_shell.clone(),
        session_configuration: Default::default(),
        effective_layout: layout.clone(),
        current_input_modes: HashMap::new(),
        screen_thread: None,
        pty_thread: None,
        plugin_thread: None,
        web_server: None,
        pty_writer_thread: None,
        background_jobs_thread: None,
        key_passthrough_clients: HashMap::new(),
        locked_escapes: HashMap::new(),
        input_layers: Default::default(),
        command_palette_restore_modes: HashMap::new(),
        pending_mouse_updates: Vec::new(),
        keyboards: HashMap::new(),
        config_file_path: cli_assets.config_file_path.clone(),
        config_dir: cli_assets.config_dir.clone(),
    });

    session.session_configuration.site_plugin_dir =
        yinz_runtime::home::get_user_plugin_dir(site_dir.map(Path::to_path_buf));

    log::info!(
        "startup: spawning pty thread at {:?}",
        startup_started.elapsed()
    );
    session.pty_thread = Some(spawn_session_worker("pty", {
        let layout = Box::new(layout.clone());
        let mut bus = Bus::new(
            vec![pty_receiver],
            Some(&to_screen_bounded),
            Some(&to_pty),
            Some(&to_plugin),
            Some(&to_server),
            Some(&to_pty_writer),
            Some(&to_background_jobs),
            Some(os_input.clone()),
        );
        bus.senders.launches = launches.clone();
        bus.senders.session = session_identity.clone();
        bus.senders.session_update_quiesced = session_update_quiesced.clone();
        bus.senders.session_checkpoint = session_checkpoint.clone();
        bus.senders.context = Some(context.clone());
        #[cfg(test)]
        session_context_tests::record_worker_bus("pty", &bus.senders);
        let pty = Pty::new(
            bus,
            cli_assets.is_debug,
            config_options.scrollback_editor.clone(),
            config_options.post_command_discovery_hook.clone(),
            |states| {
                yinz_terminal::panes::grid::Grid::validate_terminal_states(states.iter().copied())
            },
        );

        move || pty_thread_main(pty, layout.clone()).fatal()
    })?);

    log::info!(
        "startup: spawning screen thread at {:?}",
        startup_started.elapsed()
    );
    let yinz_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    session.screen_thread = Some(spawn_session_worker("screen", {
        let server_cwd = yinz_cwd.clone();
        let mut screen_bus = Bus::new(
            vec![screen_receiver, bounded_screen_receiver],
            Some(&to_screen), // there are certain occasions (eg. caching) where the screen
            // needs to send messages to itself
            Some(&to_pty),
            Some(&to_plugin),
            Some(&to_server),
            Some(&to_pty_writer),
            Some(&to_background_jobs),
            Some(os_input.clone()),
        );
        screen_bus.senders.launches = launches.clone();
        screen_bus.senders.session = session_identity.clone();
        screen_bus.senders.session_update_quiesced = session_update_quiesced.clone();
        screen_bus.senders.initial_tabs_pending = initial_tabs_pending.clone();
        screen_bus.senders.initial_layout_pending = initial_layout_pending.clone();
        screen_bus.senders.agent_reports_sealed = agent_reports_sealed.clone();
        screen_bus.senders.render_pacing = render_pacing.clone();
        screen_bus.senders.session_checkpoint = session_checkpoint.clone();
        screen_bus.senders.context = Some(context.clone());
        #[cfg(test)]
        session_context_tests::record_worker_bus("screen", &screen_bus.senders);
        screen_bus.senders.session_ownership = Some(Arc::downgrade(&ownership));
        let max_panes = cli_assets.max_panes;

        let client_attributes_clone = client_attributes.clone();
        let debug = cli_assets.is_debug;
        let layout = Box::new(layout.clone());
        let config = config.clone();
        let config_file_path = cli_assets.config_file_path.clone();
        let config_dir = cli_assets.config_dir.clone();
        let screen_data_dir = data_dir.clone();
        move || {
            screen_thread_main(
                observer,
                screen_bus,
                max_panes,
                client_attributes_clone,
                config,
                debug,
                config_file_path,
                config_dir,
                Some(screen_data_dir),
                layout,
                server_cwd,
            )
            .fatal();
        }
    })?);

    let mut session_env_vars: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    session_env_vars.extend(envs::child_session_env(&session_identity.current()));
    // CLI paths are not necessarily present in the server's inherited environment.
    // Expose them to plugins so their child CLI commands use this session's config.
    for (key, path) in [
        (
            yinz_runtime::consts::YINZ_CONFIG_FILE_ENV,
            cli_assets.config_file_path.as_ref(),
        ),
        (
            yinz_runtime::consts::YINZ_CONFIG_DIR_ENV,
            cli_assets.config_dir.as_ref(),
        ),
    ] {
        if let Some(path) = path {
            session_env_vars.insert(key.to_owned(), yinz_cwd.join(path).display().to_string());
        }
    }

    let default_layout_name = config_options
        .default_layout
        .as_ref()
        .map(|layout| layout.display().to_string());
    let layout_dir = context.paths.config().layout_dir_or_default(
        config_options.layout_dir.clone(),
        cli_assets.config_dir.clone(),
    );
    let (available_layouts, available_layout_errors) =
        startup_stage("server.available_layouts", || {
            yinz_config::layout::list_available_layouts(layout_dir.clone(), &default_layout_name)
        });

    log::info!(
        "startup: spawning plugin thread at {:?}",
        startup_started.elapsed()
    );
    session.plugin_thread = Some(spawn_session_worker("plugins", {
        let mut plugin_bus = Bus::new(
            vec![plugin_receiver],
            Some(&to_screen_bounded),
            Some(&to_pty),
            Some(&to_plugin),
            Some(&to_server),
            Some(&to_pty_writer),
            Some(&to_background_jobs),
            None,
        );
        plugin_bus.senders.launches = launches.clone();
        plugin_bus.senders.context = Some(context.clone());
        #[cfg(test)]
        session_context_tests::record_worker_bus("plugins", &plugin_bus.senders);
        plugin_bus.senders.session = session_identity.clone();
        plugin_bus.senders.session_update_quiesced = session_update_quiesced.clone();
        let plugin_session = plugins::ServerSession::Shared(session_identity.clone());
        // A plugin worker can outlive its bounded shutdown wait.
        let ownership = ownership.clone();

        let layout = Box::new(layout.clone());
        let default_shell = default_shell.clone();
        // The session's *active* config dir, not whichever conventional one happens to exist:
        // a session started with `--config-dir` must load plugins from the folder
        // `yinz setup --check` names for it.
        let site_plugin_dir = session
            .session_configuration
            .site_plugin_dir
            .clone()
            .filter(|_| config_options.user_plugin_dir.is_none());
        let user_plugin_dir = context.paths.config().user_plugin_dir_or_default(
            config_options.user_plugin_dir.clone(),
            cli_assets.config_dir.clone(),
        );
        let plugin_aliases = config.plugins.clone();
        let runners = config.plugin_runners.clone();
        let background_plugins = config.background_plugins.clone();
        let hooks = config.hooks.clone();
        let context_menu = config.context_menu.clone();
        let session_env_vars = session_env_vars.clone();
        let data_access = data_access.clone();
        let update_operation = cli_assets.update_target.clone();
        move || {
            let _ownership = ownership;
            let push_notifications = yinz_web::push::Dispatcher::start(
                data_dir.clone(),
                yinz_bus::global_async_runtime::get_tokio_runtime().handle(),
            );
            plugin_thread_main(
                plugin_bus,
                data_dir,
                generation,
                data_access,
                layout,
                layout_dir,
                user_plugin_dir,
                site_plugin_dir,
                available_layouts,
                available_layout_errors,
                path_to_default_shell,
                yinz_cwd,
                session_env_vars,
                default_shell,
                plugin_aliases,
                runners,
                std::env::vars_os,
                default_mode,
                default_keybinds,
                background_plugins,
                hooks,
                context_menu,
                client_id,
                plugin_session,
                update_operation,
                web_params,
                &|session, notification| push_notifications.notify(session, notification),
            )
            .fatal()
        }
    })?);

    log::info!(
        "startup: spawning pty_writer thread at {:?}",
        startup_started.elapsed()
    );
    session.pty_writer_thread = Some(spawn_session_worker("pty_writer", {
        let mut pty_writer_bus = Bus::new(
            vec![pty_writer_receiver],
            Some(&to_screen),
            Some(&to_pty),
            Some(&to_plugin),
            Some(&to_server),
            None,
            Some(&to_background_jobs),
            Some(os_input.clone()),
        );
        pty_writer_bus.senders.session_update_quiesced = session_update_quiesced.clone();
        pty_writer_bus.senders.context = Some(context.clone());
        #[cfg(test)]
        session_context_tests::record_worker_bus("pty_writer", &pty_writer_bus.senders);
        || pty_writer_main(pty_writer_bus).fatal()
    })?);

    log::info!(
        "startup: spawning background_jobs thread at {:?}",
        startup_started.elapsed()
    );
    session.background_jobs_thread = Some(spawn_session_worker("background_jobs", {
        let mut background_jobs_bus = Bus::new(
            vec![background_jobs_receiver],
            Some(&to_screen),
            Some(&to_pty),
            Some(&to_plugin),
            Some(&to_server),
            Some(&to_pty_writer),
            // this thread sends to itself: streamed_web_request reports back with
            // WebRequestStreamFinished so the stream terminator is emitted from the loop
            Some(&to_background_jobs),
            Some(os_input.clone()),
        );
        background_jobs_bus.senders.session = session_identity.clone();
        background_jobs_bus.senders.session_update_quiesced = session_update_quiesced.clone();
        background_jobs_bus.senders.render_pacing = render_pacing.clone();
        background_jobs_bus.senders.session_checkpoint = session_checkpoint.clone();
        background_jobs_bus.senders.context = Some(context.clone());
        #[cfg(test)]
        session_context_tests::record_worker_bus("background_jobs", &background_jobs_bus.senders);
        move || {
            background_jobs_main(
                background_jobs_bus,
                serialization_interval,
                disable_session_metadata,
            )
            .fatal()
        }
    })?);
    if let Some((settings, (site, application))) = web_settings.zip(web_site) {
        session.web_server = Some(yinz_web::WebServer::start(
            settings,
            Arc::new(web::PluginBackend::new(
                session.senders.clone(),
                site,
                application,
                session.data_access.clone(),
            )),
            global_async_runtime::get_tokio_runtime().handle(),
        ));
    }

    log::info!(
        "startup: worker threads spawned at {:?}",
        startup_started.elapsed()
    );
    // Let the first background tick reclaim temporary session setup allocations.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    yinz_runtime::shared::heap_trim::request();
    Ok(())
}

/// Create the user's config directory when a start is about to put the bootstrap config there.
///
/// Before the configuration is read, so that this start finds `config.d`, `layouts` and `themes`
/// in the directory its watcher and saves use, and not in a system one that the new directory
/// hides. An explicit `--config-dir` is the user's to create.
fn create_first_run_config_dir(cli_assets: &CliAssets, search: &yinz_runtime::ConfigSearch) {
    if cli_assets.update_target.is_some() || cli_assets.config_dir.is_some() {
        return;
    }
    let directory = cli_assets
        .config_file_path
        .as_deref()
        .and_then(Path::parent);
    if let Some(directory) = directory
        && search.user_config_dir().as_deref() == Some(directory)
    {
        std::fs::create_dir_all(directory)
            .context("create the user's config directory")
            .non_fatal();
    }
}

/// Where the session that `cli_assets` opens reads its configuration again. Only options of the
/// command line stand in for a theme of the files that does not load: `configuration_options`
/// also holds what the files and the layout named at the start.
fn session_config_dirs(
    cli_assets: &CliAssets,
    named: Option<&yinz_runtime::session_checkpoint::NamedConfig>,
    search: &yinz_runtime::ConfigSearch,
) -> yinz_config::config::ConfigWatchDirs {
    use yinz_config::config::ConfigWatchDirs;
    match named {
        Some(config) => ConfigWatchDirs::Named(config.clone()),
        None => ConfigWatchDirs::Session {
            config_dir: cli_assets.config_dir.clone(),
            search: search.clone(),
        },
    }
    .opened_with(cli_assets.command_line_options.as_deref().cloned())
}

/// Create the comment-only bootstrap config ([`FIRST_RUN_CONFIG`]) if `config.kdl` does not
/// exist yet, and return whether this call created it, which marks a first start.
///
/// That file is the only configuration a first start creates. Its directory is created just
/// before, only because the file lives there: by [`create_first_run_config_dir`], or for a
/// named start once its configuration is read. The cache, session-info and run directories also created at startup hold
/// session state, not configuration. `config.d`, `layouts` and `themes` are created only when
/// something is written to them, and saved settings go to `config.d/yinz-managed.kdl`.
///
/// An existing file or symlink (even a dangling one), a missing path and an unwritable
/// directory all return `false`, as does a live-update replacement server, which takes over a
/// running session and is never a first start.
fn write_first_run_config(cli_assets: &CliAssets) -> bool {
    if cli_assets.update_target.is_some() {
        return false;
    }
    Config::write_config_to_disk_if_it_does_not_exist(
        FIRST_RUN_CONFIG.to_owned(),
        &cli_assets.config_file_path,
    )
}

/// Whether the client that opens a session with `cli_assets` is over SSH, and through a QUIC
/// tunnel, when that is known. A replacement server is opened with its source's saved startup
/// assets, which describe the client that created the source, not the one opening this server.
fn opening_client_connection(cli_assets: &CliAssets) -> (Option<bool>, Option<bool>) {
    if cli_assets.update_target.is_some() {
        return (None, None);
    }
    (cli_assets.over_ssh, cli_assets.over_quic)
}

/// Whether a command of the opening layout starts only when the user confirms it, as those of a
/// saved session do. Its pane takes Enter and Space for a yes, so what was typed before it could
/// ask must not reach it.
fn opening_asks_to_run(layout: &Layout, force: bool) -> bool {
    let mut confirmed = layout.clone();
    if layout.has_tabs() {
        // The template is for tabs that are opened later.
        confirmed.recursively_add_start_suspended(Some(false));
    } else {
        confirmed.recursively_add_start_suspended_including_template(Some(false));
    }
    !force && confirmed != *layout
}

fn native_startup_tabs(
    layout: &Layout,
    force: bool,
    wizard: bool,
) -> Vec<yinz_bus::screen::InitialTab> {
    use yinz_bus::screen::InitialTab;
    let mut tabs: Vec<_> = layout
        .tabs
        .iter()
        .cloned()
        .map(|(name, tiled, floating)| InitialTab {
            completion: None,
            name,
            tiled: Some(tiled),
            floating,
        })
        .collect();
    if tabs.is_empty() {
        let (tiled, floating) = layout.new_tab();
        tabs.push(InitialTab {
            completion: None,
            name: None,
            tiled: force.then_some(tiled),
            floating,
        });
    }
    if force {
        for tab in &mut tabs {
            if let Some(tiled) = &mut tab.tiled {
                tiled.recursively_add_start_suspended(Some(false));
            }
            if tab.floating.is_empty()
                && let Some((_, floating)) = &layout.template
            {
                tab.floating.clone_from(floating);
            }
            for pane in &mut tab.floating {
                pane.add_start_suspended(Some(false));
            }
        }
    }
    if wizard && !layout.has_tabs() {
        tabs[0].floating.push(setup_wizard_floating_pane());
    }
    tabs
}

fn setup_wizard_floating_pane() -> FloatingPaneLayout {
    let mut setup_wizard_pane = FloatingPaneLayout::new();
    let configuration = BTreeMap::from_iter([("is_setup_wizard".to_owned(), "true".to_owned())]);
    setup_wizard_pane.run = Some(Run::Plugin(RunPluginOrAlias::Alias(PluginAlias::new(
        "configuration",
        &Some(configuration),
        None,
    ))));
    setup_wizard_pane
}

/// A pipe is associated before it reaches the plugin. Discard late replies after
/// disconnect. Broadcasting them would corrupt another caller's reply.
fn send_to_cli_pipe(
    pipe_name: String,
    reply: impl FnOnce(String) -> ServerToClientMsg,
    mut os_input: &mut Box<dyn ServerOsApi>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    // Failed delivery removes the client under the write lock. Finish the
    // lookup in a separate statement so the read lock is gone before sending.
    let owner = session_state
        .read()
        .to_anyhow()
        .context("look up the CLI pipe owner")?
        .get_pipe(&pipe_name);
    if let Some(client_id) = owner {
        send_to_client!(
            client_id,
            os_input,
            reply(pipe_name),
            session_state,
            session_data
        );
    }
    Ok(())
}

/// What the CLI waiting on `pipe_name` is sent for a plugin's `output` to it: the output, or an
/// error when it does not fit in one IPC frame. The thread writing to the client would refuse
/// that frame but only log it, and `yinz pipe` then exited 0 with nothing on stdout.
fn cli_pipe_reply(pipe_name: String, output: String) -> ServerToClientMsg {
    ServerToClientMsg::cli_pipe_output(pipe_name, output)
        .context("cannot send the plugin's output to the CLI pipe")
        .unwrap_or_else(|error| ServerToClientMsg::LogError {
            lines: vec![format!("{error:#}")],
        })
}

#[cfg(test)]
#[path = "unit/capturing_os.rs"]
mod capturing_os;

#[cfg(test)]
#[path = "unit/first_run_config_tests.rs"]
mod first_run_config_tests;

#[cfg(test)]
#[path = "unit/session_config_dirs.rs"]
mod session_config_dirs_tests;

#[cfg(test)]
#[path = "unit/session_context_tests.rs"]
mod session_context_tests;
#[cfg(test)]
#[path = "unit/session_shutdown_tests.rs"]
mod session_shutdown_tests;

#[cfg(test)]
#[path = "unit/cli_pipe_tests.rs"]
mod cli_pipe_tests;

#[cfg(test)]
#[path = "unit/session_start_cwd_tests.rs"]
mod session_start_cwd_tests;

#[cfg(test)]
#[path = "unit/client_selection_tests.rs"]
mod client_selection_tests;

#[cfg(test)]
#[path = "unit/session_request_tests.rs"]
mod session_request_tests;

#[cfg(test)]
#[path = "unit/ansi_publication.rs"]
mod ansi_publication;

/// The runtime context server test senders carry: paths under one scratch root for the test
/// process, so no test reads the developer's own config dirs, and a fixed host id.
#[cfg(test)]
pub(crate) fn test_context() -> Arc<RuntimeContext> {
    static ROOT: std::sync::LazyLock<tempfile::TempDir> =
        std::sync::LazyLock::new(|| tempfile::tempdir().expect("create test path root"));
    Arc::new(RuntimeContext::new(
        Arc::new(
            RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(ROOT.path()))
                .expect("resolve test paths"),
        ),
        yinz_types::internal_ids::HostId::new("test-host"),
    ))
}

#[cfg(test)]
#[path = "unit/native_startup_tabs_tests.rs"]
mod native_startup_tabs_tests;

#[cfg(test)]
#[path = "unit/native_update.rs"]
mod native_update_tests;

#[cfg(all(test, unix))]
#[path = "unit/shell_density.rs"]
mod shell_density_tests;

#[cfg(all(test, unix))]
#[path = "unit/client_over_ssh.rs"]
mod client_over_ssh_tests;

#[cfg(all(test, unix))]
#[path = "unit/plugin_text_size.rs"]
mod plugin_text_size_tests;
