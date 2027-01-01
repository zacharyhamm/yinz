//! Definitions and helpers for sending and receiving messages between threads.
//!
//! [`ThreadSenders`] holds a sender to each server thread. `send_to_screen` and `send_to_pty`
//! deliver an instruction by the class its type declares in [`crate::delivery`]: a best-effort
//! instruction sent after the session begins shutting down is dropped without an error, and a
//! required one fails whenever it was not queued, so its producer can clean up. The call site
//! does not choose. The other threads' instructions are all best-effort.
//!
//! An event for a plugin goes through [`ThreadSenders::send_plugin_event`], which hands an
//! asynchronous completion to the reply mailbox of the runtime that started the operation (see
//! [`crate::plugin_replies`]); `send_to_plugin` refuses a raw plugin event.
//!
//! Work that must reach no thread, such as a scratch pane grid, uses
//! [`ThreadSenders::detached`]. Tests drain unwanted traffic with `ThreadSenders::sink`, which
//! is built only for tests and the `test-support` feature.

use crate::{
    background_jobs::BackgroundJob,
    delivery::Delivery,
    os_input_output::ServerOsApi,
    plugins::{PluginId, PluginInstruction},
    pty::PtyInstruction,
    pty_writer::PtyWriteInstruction,
    screen::ScreenInstruction,
    ClientId, ServerInstruction,
};
use std::path::Path;
use yinz_config::config::Config;
use yinz_config::screen_config::ScreenConfig;
use yinz_runtime::channels;
use yinz_runtime::channels::SenderWithContext;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Event;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::input::options::Options;

#[cfg(test)]
#[path = "unit/thread_bus_tests.rs"]
mod tests;

pub use crate::plugin_replies::{PluginReplies, PluginReplyId};

/// The recipient's mode can use different glyphs from the shared screen.
/// Capture its preference before applying any session-wide defaults.
pub struct ThreadConfigChange {
    pub client_id: ClientId,
    pub config: Config,
    pub client_simplified_ui: Option<bool>,
}

impl From<(ClientId, Config)> for ThreadConfigChange {
    fn from((client_id, config): (ClientId, Config)) -> Self {
        Self {
            client_id,
            client_simplified_ui: config.options.simplified_ui,
            config,
        }
    }
}

/// The thread at the other end of a session channel is gone. It is the context of the error a
/// failed send returns, so a thread that contains the failures of single requests can still tell
/// that it lost a worker it cannot run without.
#[derive(Debug)]
pub struct WorkerGone(&'static str);

impl std::fmt::Display for WorkerGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to send message to {}", self.0)
    }
}

impl WorkerGone {
    /// Whether `error`, under any context added since, comes from such a send.
    pub fn caused(error: &anyhow::Error) -> bool {
        error.is::<Self>()
    }
}

/// Answer and log a failed request without stopping the worker. Losing another session
/// worker is fatal. Only request-local failures need the caller's recovery step.
pub fn contain_request<S, T>(
    state: &mut S,
    what: &str,
    work: impl FnOnce(&mut S) -> Result<T>,
    on_failure: impl FnOnce(&mut S, &anyhow::Error),
) -> Result<Option<T>> {
    let error = match crate::route::answer_after(|| work(state)) {
        Ok(done) => return Ok(Some(done)),
        Err(error) => error,
    };
    if WorkerGone::caused(&error) {
        return Err(error).with_context(|| format!("failed to handle {what}"));
    }
    on_failure(state, &error);
    Err::<(), _>(error)
        .with_context(|| format!("failed to handle {what}"))
        .non_fatal();
    Ok(None)
}

/// A container for senders to the different threads in yinz on the server side
#[derive(Default, Clone)]
pub struct ThreadSenders {
    pub launches: std::sync::Arc<crate::agent_launch::LaunchRuntime>,
    pub session: yinz_runtime::envs::SessionState,
    /// Reject actions while a session update is capturing or replacing state.
    pub session_update_quiesced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set while a published session has not opened its initial tabs. The screen clears it once
    /// their `NewTab`s are on the plugin queue, so a request queued after that finds the plugins
    /// of the initial layout registered. It also clears it if it rejects the initial layout: the
    /// session can go on, and startup opens no more tabs.
    pub initial_tabs_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set with `initial_tabs_pending`, for longer: until the initial tabs are laid out. The router
    /// holds what a client types meanwhile, since no pane can take it. The screen clears it once
    /// no tab is loading any more, whether or not one opened.
    pub initial_layout_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set once a released source hands its agent reports to the replacement. The router
    /// holds this lock while it checks the flag and enqueues a report, so every report it
    /// accepted is on the screen queue before the seal is observed set.
    pub agent_reports_sealed: std::sync::Arc<std::sync::Mutex<bool>>,
    /// Shared by the screen and background job threads to time render passes.
    pub render_pacing: std::sync::Arc<crate::render_pacing::RenderPacing>,
    pub to_screen: Option<SenderWithContext<ScreenInstruction>>,
    pub to_pty: Option<SenderWithContext<PtyInstruction>>,
    pub to_plugin: Option<SenderWithContext<PluginInstruction>>,
    pub to_server: Option<SenderWithContext<ServerInstruction>>,
    pub to_pty_writer: Option<SenderWithContext<PtyWriteInstruction>>,
    pub to_background_jobs: Option<SenderWithContext<BackgroundJob>>,
    // Detached tasks holding senders must not extend the server's session claim.
    pub session_ownership: Option<std::sync::Weak<yinz_ipc::session_ownership::SessionOwnership>>,
    pub session_checkpoint: std::sync::Arc<crate::background_jobs::SessionCheckpointWriter>,
    /// The session's paths and host identity. Read it through [`ThreadSenders::context`]: a
    /// default `ThreadSenders` has none, and a reader then fails rather than falling back to
    /// some other installation's paths or id.
    pub context: Option<std::sync::Arc<yinz_runtime::RuntimeContext>>,
}

impl ThreadSenders {
    /// Senders for work that must reach no thread, such as a pane grid laid out only to measure
    /// where panes would go. Every channel is already closed and its session is already shutting
    /// down, so a best-effort send is discarded and reports success, exactly as a late send does
    /// during a real teardown. A required send still returns its undelivered instruction.
    pub fn detached() -> Self {
        fn closed<T>(shutdown: &channels::Shutdown) -> Option<SenderWithContext<T>> {
            let (sender, _receiver) = channels::unbounded();
            Some(shutdown.sender(sender))
        }
        let shutdown = channels::Shutdown::default();
        shutdown.begin();
        ThreadSenders {
            to_screen: closed(&shutdown),
            to_pty: closed(&shutdown),
            to_plugin: closed(&shutdown),
            to_server: closed(&shutdown),
            to_pty_writer: closed(&shutdown),
            to_background_jobs: closed(&shutdown),
            ..Default::default()
        }
    }

    /// Senders whose every channel is open and drained by one thread that discards what it
    /// receives. Sends follow production semantics: nothing is swallowed, a required send is
    /// required, and a channel replaced by a test's own reports a closed receiver as an error.
    /// The drain thread exits once every sender, including clones, has dropped.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sink() -> Self {
        Self::sink_with_exit_signal().0
    }

    /// [`ThreadSenders::sink`], with a receiver that disconnects when the drain thread exits.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sink_with_exit_signal() -> (Self, channels::Receiver<()>) {
        let (to_screen, screen) = channels::unbounded();
        let (to_pty, pty) = channels::unbounded();
        let (to_plugin, plugin) = channels::unbounded();
        let (to_server, server) = channels::unbounded();
        let (to_pty_writer, pty_writer) = channels::unbounded();
        let (to_background_jobs, background_jobs) = channels::unbounded();
        let (exited, exit_signal) = channels::bounded::<()>(0);
        std::thread::Builder::new()
            .name("thread-senders-sink".into())
            .spawn(move || {
                let _exited = exited;
                let mut select = channels::Select::new();
                let indices = [
                    select.recv(&screen),
                    select.recv(&pty),
                    select.recv(&plugin),
                    select.recv(&server),
                    select.recv(&pty_writer),
                    select.recv(&background_jobs),
                ];
                let mut open = indices.len();
                while open > 0 {
                    let operation = select.select();
                    let index = operation.index();
                    let disconnected = match indices.iter().position(|i| *i == index) {
                        Some(0) => operation.recv(&screen).is_err(),
                        Some(1) => operation.recv(&pty).is_err(),
                        Some(2) => operation.recv(&plugin).is_err(),
                        Some(3) => operation.recv(&server).is_err(),
                        Some(4) => operation.recv(&pty_writer).is_err(),
                        _ => operation.recv(&background_jobs).is_err(),
                    };
                    if disconnected {
                        select.remove(index);
                        open -= 1;
                    }
                }
            })
            .expect("spawning the thread-senders sink");
        let senders = ThreadSenders {
            to_screen: Some(SenderWithContext::new(to_screen)),
            to_pty: Some(SenderWithContext::new(to_pty)),
            to_plugin: Some(SenderWithContext::new(to_plugin)),
            to_server: Some(SenderWithContext::new(to_server)),
            to_pty_writer: Some(SenderWithContext::new(to_pty_writer)),
            to_background_jobs: Some(SenderWithContext::new(to_background_jobs)),
            ..Default::default()
        };
        (senders, exit_signal)
    }

    /// These senders, with each channel they lack routed to a [`ThreadSenders::sink`]. A test
    /// keeps the receivers it asserts on and lets every other thread's messages drain.
    #[cfg(any(test, feature = "test-support"))]
    pub fn or_sink(mut self) -> Self {
        self.sink_missing();
        self
    }

    /// Route each channel these senders lack to a [`ThreadSenders::sink`], in place.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sink_missing(&mut self) {
        let sink = Self::sink();
        self.to_screen = self.to_screen.take().or(sink.to_screen);
        self.to_pty = self.to_pty.take().or(sink.to_pty);
        self.to_plugin = self.to_plugin.take().or(sink.to_plugin);
        self.to_server = self.to_server.take().or(sink.to_server);
        self.to_pty_writer = self.to_pty_writer.take().or(sink.to_pty_writer);
        self.to_background_jobs = self.to_background_jobs.take().or(sink.to_background_jobs);
    }

    /// The session's runtime context, or an error when these senders carry none.
    pub fn context(&self) -> Result<&std::sync::Arc<yinz_runtime::RuntimeContext>> {
        self.context
            .as_ref()
            .ok_or_else(|| anyhow!("thread senders carry no session runtime context"))
    }

    fn screen_sender(
        &self,
        _instruction: &ScreenInstruction,
    ) -> Result<&SenderWithContext<ScreenInstruction>> {
        #[cfg(feature = "native-update-test-support")]
        native_update_test_observer::record(
            self,
            native_update_test_observer::Sent::Screen(_instruction),
        );
        self.to_screen
            .as_ref()
            .context("failed to get screen sender")
    }

    pub fn send_to_screen(&self, instruction: ScreenInstruction) -> Result<()> {
        Self::deliver_to_screen(self.screen_sender(&instruction)?, instruction)
    }

    /// PTY readers only need a blocking worker when the screen queue has filled.
    pub async fn send_to_screen_async(&self, instruction: ScreenInstruction) -> Result<()> {
        let sender = self.screen_sender(&instruction)?;
        let Err(unsent) = sender.try_send(instruction) else {
            return Ok(());
        };
        let sender = sender.clone();
        let (instruction, _) = unsent.into_inner();
        tokio::task::spawn_blocking(move || Self::deliver_to_screen(&sender, instruction))
            .await
            .context("failed to async-send to screen")?
    }

    fn deliver_to_screen(
        sender: &SenderWithContext<ScreenInstruction>,
        instruction: ScreenInstruction,
    ) -> Result<()> {
        match instruction.delivery() {
            Delivery::Required => sender.send_required(instruction),
            Delivery::BestEffort => sender.send(instruction),
        }
        .to_anyhow()
        .context(WorkerGone("screen"))
    }

    pub fn send_to_pty(&self, instruction: PtyInstruction) -> Result<()> {
        let sender = self.to_pty.as_ref().context("failed to get pty sender")?;
        match instruction.delivery() {
            Delivery::Required => sender.send_required(instruction),
            Delivery::BestEffort => sender.send(instruction),
        }
        .to_anyhow()
        .context(WorkerGone("pty"))
    }

    /// Sends `instruction` to the plugin thread. A `PluginEvent` or `PluginReply` is refused: an
    /// event for a plugin goes through [`Self::send_plugin_event`], which routes it to the reply
    /// mailbox of the runtime that started the operation.
    pub fn send_to_plugin(&self, instruction: PluginInstruction) -> Result<()> {
        if matches!(
            instruction,
            PluginInstruction::PluginEvent(..) | PluginInstruction::PluginReply(..)
        ) {
            return Err(anyhow!(
                "a plugin event must be sent with ThreadSenders::send_plugin_event, which routes \
                 it through its runtime's reply mailbox"
            ));
        }
        self.send_plugin_notification(instruction)
    }

    /// Sends `event` to `plugin_id` on behalf of `client_id`. An asynchronous completion carries
    /// the `generation` of the runtime instance that started the operation and becomes a reply
    /// owned by that runtime (see [`crate::plugin_replies`]); without one, the event is a plain
    /// `Update` for the plugin.
    pub fn send_plugin_event(
        &self,
        plugin_id: PluginId,
        client_id: ClientId,
        generation: Option<u64>,
        event: Event,
    ) -> Result<()> {
        match generation {
            Some(generation) => {
                crate::plugin_replies::route(self, plugin_id, client_id, generation, event)
            },
            None => self.send_to_plugin(PluginInstruction::Update(vec![(
                Some(plugin_id),
                Some(client_id),
                event,
            )])),
        }
    }

    pub(crate) fn send_plugin_notification(&self, instruction: PluginInstruction) -> Result<()> {
        #[cfg(feature = "native-update-test-support")]
        native_update_test_observer::record(
            self,
            native_update_test_observer::Sent::Plugin(&instruction),
        );
        let sender = self
            .to_plugin
            .as_ref()
            .context("failed to get plugin sender")?;
        // The producer advances its last-published table only on actual enqueue.
        if matches!(instruction, PluginInstruction::ReplacePluginRunners(_)) {
            sender.send_required(instruction)
        } else {
            sender.send(instruction)
        }
        .to_anyhow()
        .context(WorkerGone("plugin"))
    }

    pub fn send_to_server(&self, instruction: ServerInstruction) -> Result<()> {
        self.to_server
            .as_ref()
            .context("failed to get server sender")?
            .send(instruction)
            .to_anyhow()
            .context(WorkerGone("server"))
    }
    pub fn send_to_pty_writer(&self, instruction: PtyWriteInstruction) -> Result<()> {
        if crate::os_input_output::ResizeCache::prepare(self, &instruction)? {
            self.send_pty_writer_instruction(instruction)?;
        }
        Ok(())
    }

    pub(crate) fn send_pty_writer_instruction(
        &self,
        instruction: PtyWriteInstruction,
    ) -> Result<()> {
        self.to_pty_writer
            .as_ref()
            .context("failed to get pty writer sender")?
            .send(instruction)
            .to_anyhow()
            .context(WorkerGone("pty writer"))
    }
    pub fn send_to_background_jobs(&self, background_job: BackgroundJob) -> Result<()> {
        self.to_background_jobs
            .as_ref()
            .context("failed to get background jobs sender")?
            .send(background_job)
            .to_anyhow()
            .context(WorkerGone("background jobs"))
    }

    /// A session change must reach the plugin FIFO even if its author disconnects.
    pub fn replace_plugin_runners(
        &self,
        runners: &yinz_config::config::PluginRunners,
    ) -> Result<()> {
        self.send_to_plugin(PluginInstruction::ReplacePluginRunners(runners.clone()))
            .context("publishing session plugin runners")
    }

    /// Hand each client's new configuration to the plugin, screen and pty threads in that
    /// order. After a write to disk, ask the plugins to check their own configuration.
    ///
    /// Each config must already be the client's effective one, plugin default keybinds
    /// included: the threads adopt it as is. `config_dir` is the session's `--config-dir`, from
    /// which unset layout and user-plugin directories are re-derived.
    pub fn reconfigure_threads(
        &self,
        config_changes: Vec<impl Into<ThreadConfigChange>>,
        config_dir: Option<&Path>,
        site_plugin_dir: Option<&Path>,
        was_written_to_disk: bool,
    ) {
        let mut background = None;
        let mut new_plugin_config = None;
        // Without a context nothing is discovered: only explicit directories are re-derived.
        let search = self
            .context()
            .map(|context| context.paths.config().clone())
            .context("re-deriving configured directories")
            .to_log()
            .unwrap_or_default();
        for change in config_changes {
            let ThreadConfigChange {
                client_id,
                config: new_config,
                client_simplified_ui,
            } = change.into();
            background.get_or_insert_with(|| (client_id, new_config.background_plugins.clone()));
            new_plugin_config.get_or_insert_with(|| new_config.plugins.clone());
            let default_shell = default_shell_action(&new_config.options);
            let layout_dir = search.layout_dir_or_default(
                new_config.options.layout_dir.clone(),
                config_dir.map(Path::to_path_buf),
            );
            let mut screen_config = ScreenConfig::for_client(&new_config, client_simplified_ui);
            screen_config.layout_dir = layout_dir.clone();
            // Screen reconfiguration emits ModeUpdate, which reads the plugin thread's snapshot.
            let screen_keybinds = new_config.keybinds.clone();
            self.send_to_plugin(PluginInstruction::Reconfigure {
                plugin_aliases: new_config.plugins.clone(),
                client_id,
                keybinds: Some(new_config.keybinds),
                default_mode: Some(new_config.options.default_mode.unwrap_or_default()),
                default_shell,
                layout_dir,
                // Re-derived rather than passed through: `PluginBridge::reconfigure` assigns
                // this verbatim, so a config that does not name the option explicitly would
                // otherwise wipe the folder derived at session start. The server's cwd has
                // not moved since then, so a relative folder resolves to the same place.
                site_plugin_dir: site_plugin_dir
                    .filter(|_| new_config.options.user_plugin_dir.is_none())
                    .map(Path::to_path_buf),
                user_plugin_dir: search.user_plugin_dir_or_default(
                    new_config.options.user_plugin_dir,
                    config_dir.map(Path::to_path_buf),
                ),
                hooks: new_config.hooks,
                context_menu: new_config.context_menu,
                was_written_to_disk,
            })
            .context("reconfiguring the plugins")
            .non_fatal();
            self.send_to_screen(ScreenInstruction::Reconfigure {
                client_id,
                keybinds: screen_keybinds,
                config: screen_config,
            })
            .context("reconfiguring the screen")
            .non_fatal();
            self.send_to_pty(PtyInstruction::Reconfigure {
                client_id,
                default_editor: new_config.options.scrollback_editor,
                post_command_discovery_hook: new_config.options.post_command_discovery_hook,
            })
            .context("reconfiguring the pty")
            .non_fatal();
        }

        if let Some((client_id, plugins)) = background {
            self.send_to_plugin(PluginInstruction::ReconcileBackgroundPlugins {
                plugins,
                client_id,
            })
            .context("reconcile background plugins")
            .non_fatal();
        }
        if was_written_to_disk && let Some(new_plugins) = new_plugin_config {
            self.send_to_plugin(PluginInstruction::DetectPluginConfigChanges(new_plugins))
                .context("reporting plugin config changes")
                .non_fatal();
        }
    }

    /// Tell every worker thread to exit, the screen first: it can still need every other worker
    /// while it finishes its queued instructions, so they are told only once `wait_for_screen`
    /// returns. A caller that owns the screen thread joins it there. Background jobs stay
    /// alive until `wait_for_plugins` returns so plugin unload hooks can await commands.
    ///
    /// The sends are allowed to fail, because a thread that has already exited has nothing left
    /// to be told. A new worker channel gets its `Exit` here, so every shutdown path sends it.
    pub fn exit_threads(&self, wait_for_screen: impl FnOnce(), wait_for_plugins: impl FnOnce()) {
        let _ = self.send_to_screen(ScreenInstruction::Exit);
        wait_for_screen();
        let _ = self.send_to_pty(PtyInstruction::Exit);
        let _ = self.send_to_plugin(PluginInstruction::Exit);
        let _ = self.send_to_pty_writer(PtyWriteInstruction::Exit);
        wait_for_plugins();
        let _ = self.send_to_background_jobs(BackgroundJob::Exit);
    }

    pub fn replace_to_pty_writer(
        &mut self,
        new_pty_writer: SenderWithContext<PtyWriteInstruction>,
    ) {
        self.to_pty_writer.replace(new_pty_writer);
    }

    pub fn replace_to_pty(&mut self, new_pty: SenderWithContext<PtyInstruction>) {
        self.to_pty.replace(new_pty);
    }

    pub fn replace_to_plugin(&mut self, new_to_plugin: SenderWithContext<PluginInstruction>) {
        self.to_plugin.replace(new_to_plugin);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_to_screen(&mut self, new_to_screen: SenderWithContext<ScreenInstruction>) {
        self.to_screen.replace(new_to_screen);
    }
}

/// What a new pane runs when `options` names a default shell: that shell, started in the
/// default cwd and titled by what runs in it.
pub fn default_shell_action(options: &Options) -> Option<TerminalAction> {
    options.default_shell.as_ref().map(|shell| {
        TerminalAction::RunCommand(RunCommand {
            command: shell.clone(),
            cwd: options.default_cwd.clone(),
            use_terminal_title: true,
            ..Default::default()
        })
    })
}

/// A container for a receiver, OS input and the senders to a given thread
#[derive(Default)]
pub struct Bus<T> {
    receivers: Vec<channels::Receiver<(T, ErrorContext)>>,
    pub senders: ThreadSenders,
    pub os_input: Option<Box<dyn ServerOsApi>>,
}

impl<T> Bus<T> {
    pub fn new(
        receivers: Vec<channels::Receiver<(T, ErrorContext)>>,
        to_screen: Option<&SenderWithContext<ScreenInstruction>>,
        to_pty: Option<&SenderWithContext<PtyInstruction>>,
        to_plugin: Option<&SenderWithContext<PluginInstruction>>,
        to_server: Option<&SenderWithContext<ServerInstruction>>,
        to_pty_writer: Option<&SenderWithContext<PtyWriteInstruction>>,
        to_background_jobs: Option<&SenderWithContext<BackgroundJob>>,
        os_input: Option<Box<dyn ServerOsApi>>,
    ) -> Self {
        Bus {
            receivers,
            senders: ThreadSenders {
                launches: Default::default(),
                session: Default::default(),
                session_update_quiesced: Default::default(),
                initial_tabs_pending: Default::default(),
                initial_layout_pending: Default::default(),
                agent_reports_sealed: Default::default(),
                render_pacing: Default::default(),
                to_screen: to_screen.cloned(),
                to_pty: to_pty.cloned(),
                to_plugin: to_plugin.cloned(),
                to_server: to_server.cloned(),
                to_pty_writer: to_pty_writer.cloned(),
                to_background_jobs: to_background_jobs.cloned(),
                session_checkpoint: Default::default(),
                context: None,
                session_ownership: None,
            },
            os_input: os_input.clone(),
        }
    }

    /// This bus, with each channel its senders lack routed to a [`ThreadSenders::sink`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn or_sink(mut self) -> Self {
        self.senders.sink_missing();
        self
    }

    /// A bus with no receivers whose senders all go to a [`ThreadSenders::sink`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn empty() -> Self {
        Bus {
            receivers: vec![],
            senders: ThreadSenders::sink(),
            os_input: None,
        }
    }

    pub fn recv(&self) -> Result<(T, ErrorContext), channels::RecvError> {
        let mut selector = channels::Select::new();
        self.receivers.iter().for_each(|r| {
            selector.recv(r);
        });
        let oper = selector.select();
        let idx = oper.index();
        oper.recv(&self.receivers[idx])
    }

    /// A message that is already waiting, without blocking for one. Lets a thread drain what
    /// has queued up behind the message it just took.
    pub fn try_recv(&self) -> Option<(T, ErrorContext)> {
        self.receivers.iter().find_map(|r| r.try_recv().ok())
    }

    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<(T, ErrorContext), channels::RecvTimeoutError> {
        let mut selector = channels::Select::new();
        self.receivers.iter().for_each(|r| {
            selector.recv(r);
        });
        match selector.select_timeout(timeout) {
            Ok(oper) => {
                let idx = oper.index();
                oper.recv(&self.receivers[idx])
                    .map_err(|_| channels::RecvTimeoutError::Disconnected)
            },
            Err(_) => Err(channels::RecvTimeoutError::Timeout),
        }
    }
}

#[cfg(feature = "native-update-test-support")]
#[doc(hidden)]
pub mod native_update_test_observer {
    use super::*;
    use std::sync::{Arc, LazyLock, Mutex, Weak};

    pub enum Sent<'a> {
        Screen(&'a ScreenInstruction),
        Plugin(&'a PluginInstruction),
    }

    type Hook = dyn for<'a> Fn(Sent<'a>) + Send + Sync;
    struct Observer {
        owner: SenderWithContext<ScreenInstruction>,
        hook: Box<Hook>,
    }

    static OBSERVERS: LazyLock<Mutex<Vec<Weak<Observer>>>> =
        LazyLock::new(|| Mutex::new(Vec::new()));

    pub struct Registration {
        _observer: Arc<Observer>,
    }

    pub fn observe(
        senders: &ThreadSenders,
        hook: impl for<'a> Fn(Sent<'a>) + Send + Sync + 'static,
    ) -> Option<Registration> {
        let owner = senders.to_screen.clone()?;
        let observer = Arc::new(Observer {
            owner,
            hook: Box::new(hook),
        });
        let mut observers = OBSERVERS.lock().ok()?;
        observers.retain(|current| current.strong_count() != 0);
        observers.push(Arc::downgrade(&observer));
        Some(Registration {
            _observer: observer,
        })
    }

    pub(super) fn record(senders: &ThreadSenders, sent: Sent<'_>) {
        let Some(owner) = &senders.to_screen else {
            return;
        };
        let observer = OBSERVERS.lock().ok().and_then(|observers| {
            observers
                .iter()
                .filter_map(Weak::upgrade)
                .find(|entry| entry.owner.same_channel(owner))
        });
        if let Some(observer) = observer {
            (observer.hook)(sent);
        }
    }
}
