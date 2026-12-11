//! Definitions and helpers for sending and receiving messages between threads.

use crate::{
    background_jobs::BackgroundJob, os_input_output::ServerOsApi, plugins::PluginInstruction,
    pty::PtyInstruction, pty_writer::PtyWriteInstruction, screen::ScreenInstruction, ClientId,
    ServerInstruction,
};
use std::path::Path;
use yinz_config::config::Config;
use yinz_config::screen_config::ScreenConfig;
use yinz_runtime::channels;
use yinz_runtime::channels::SenderWithContext;
use yinz_runtime::errors::prelude::*;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::input::options::Options;

#[cfg(test)]
#[path = "unit/thread_bus_tests.rs"]
mod tests;

// Generations are process-wide runtime identities. Replies belong to the runtime,
// including while notifications wait on the bus or its pinned executor.
// ponytail: one registry lock per plugin reply; shard if reply traffic contends.
type PluginReply = (ClientId, yinz_types::data::Event);
#[derive(Default)]
struct ReplyMailbox {
    next_id: u64,
    pending: std::collections::BTreeMap<u64, PluginReply>,
    cleanup: Option<std::sync::mpsc::Sender<PluginReply>>,
}
static REPLY_MAILBOXES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, ReplyMailbox>>,
> = std::sync::LazyLock::new(Default::default);

/// An internal notification can claim its reply only on the owning executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginReplyId {
    generation: u64,
    id: u64,
}

impl PluginReplyId {
    pub fn claim(self) -> Option<PluginReply> {
        let mut mailboxes = REPLY_MAILBOXES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mailbox = mailboxes.get_mut(&self.generation)?;
        if mailbox.cleanup.is_some() {
            return None;
        }
        mailbox.pending.remove(&self.id)
    }
}

pub struct PluginReplies {
    generation: u64,
}

impl PluginReplies {
    pub fn new(generation: u64) -> Self {
        REPLY_MAILBOXES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(generation, ReplyMailbox::default());
        Self { generation }
    }

    pub fn begin_cleanup(&self) -> std::sync::mpsc::Receiver<PluginReply> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut mailboxes = REPLY_MAILBOXES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(mailbox) = mailboxes.get_mut(&self.generation) {
            for (_, reply) in std::mem::take(&mut mailbox.pending) {
                let _ = sender.send(reply);
            }
            mailbox.cleanup = Some(sender);
        }
        receiver
    }
}

impl Drop for PluginReplies {
    fn drop(&mut self) {
        REPLY_MAILBOXES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.generation);
    }
}

/// A container for senders to the different threads in yinz on the server side
#[derive(Default, Clone)]
pub struct ThreadSenders {
    pub launches: std::sync::Arc<crate::agent_launch::LaunchRuntime>,
    pub session: yinz_runtime::envs::SessionState,
    /// Reject actions while a session update is capturing or replacing state.
    pub session_update_quiesced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set once a released source hands its agent reports to the replacement. The router
    /// holds this lock while it checks the flag and enqueues a report, so every report it
    /// accepted is on the screen queue before the seal is observed set.
    pub agent_reports_sealed: std::sync::Arc<std::sync::Mutex<bool>>,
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

    pub fn send_to_screen(&self, instruction: ScreenInstruction) -> Result<()> {
        #[cfg(feature = "native-update-test-support")]
        native_update_test_observer::record(
            self,
            native_update_test_observer::Sent::Screen(&instruction),
        );
        let sender = self
            .to_screen
            .as_ref()
            .context("failed to get screen sender")?;
        match instruction {
            // Layout handoffs need failure cleanup; save requests must not acknowledge
            // success when the screen never received them.
            ScreenInstruction::SessionMigration(..)
            | ScreenInstruction::ConfirmTerminalPlacement(..)
            | ScreenInstruction::ApplyLayout(..)
            | ScreenInstruction::OverrideLayoutComplete(..)
            | ScreenInstruction::SaveSession(..) => sender.send_required(instruction),
            _ => sender.send(instruction),
        }
        .to_anyhow()
        .context("failed to send message to screen")
    }

    pub fn send_to_pty(&self, instruction: PtyInstruction) -> Result<()> {
        let sender = self.to_pty.as_ref().context("failed to get pty sender")?;
        match instruction {
            // A failed handoff must let the spawn worker tear down its terminals.
            PtyInstruction::SessionMigration(_) | PtyInstruction::SpawnResolved(_) => {
                sender.send_required(instruction)
            },
            _ => sender.send(instruction),
        }
        .to_anyhow()
        .context("failed to send message to pty")
    }

    pub fn send_to_plugin(&self, instruction: PluginInstruction) -> Result<()> {
        #[cfg(feature = "native-update-test-support")]
        native_update_test_observer::record(
            self,
            native_update_test_observer::Sent::Plugin(&instruction),
        );
        let instruction = if let PluginInstruction::PluginEvent(plugin, client, generation, event) =
            instruction
        {
            let mut mailboxes = REPLY_MAILBOXES
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(mailbox) = mailboxes.get_mut(&generation) {
                if let Some(sender) = &mailbox.cleanup {
                    let _ = sender.send((client, event));
                    return Ok(());
                }
                let id = mailbox.next_id;
                mailbox.next_id = id.checked_add(1).context("plugin reply IDs exhausted")?;
                mailbox.pending.insert(id, (client, event.clone()));
                // Enqueue under the routing lock to preserve producer order with cleanup.
                return self.send_plugin_notification(PluginInstruction::PluginReply(
                    plugin,
                    client,
                    generation,
                    event,
                    PluginReplyId { generation, id },
                ));
            }
            PluginInstruction::PluginEvent(plugin, client, generation, event)
        } else {
            instruction
        };
        self.send_plugin_notification(instruction)
    }

    fn send_plugin_notification(&self, instruction: PluginInstruction) -> Result<()> {
        self.to_plugin
            .as_ref()
            .context("failed to get plugin sender")?
            .send(instruction)
            .to_anyhow()
            .context("failed to send message to plugin")
    }

    pub fn send_to_server(&self, instruction: ServerInstruction) -> Result<()> {
        self.to_server
            .as_ref()
            .context("failed to get server sender")?
            .send(instruction)
            .to_anyhow()
            .context("failed to send message to server")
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
            .context("failed to send message to pty writer")
    }
    pub fn send_to_background_jobs(&self, background_job: BackgroundJob) -> Result<()> {
        self.to_background_jobs
            .as_ref()
            .context("failed to get background jobs sender")?
            .send(background_job)
            .to_anyhow()
            .context("failed to send message to background jobs")
    }

    /// Hand each client's new configuration to every thread that holds a part of it: the screen,
    /// the plugins and the pty, in that order per client. When the configuration was written to
    /// disk, the plugins are then asked to look for changes to their own configuration.
    ///
    /// Each config must already be the client's effective one, plugin default keybinds
    /// included: the threads adopt it as is. `config_dir` is the session's `--config-dir`, from
    /// which unset layout and user-plugin directories are re-derived.
    pub fn reconfigure_threads(
        &self,
        config_changes: Vec<(ClientId, Config)>,
        config_dir: Option<&Path>,
        site_plugin_dir: Option<&Path>,
        was_written_to_disk: bool,
    ) {
        let background = config_changes
            .first()
            .map(|(client, config)| (*client, config.background_plugins.clone()));
        let mut new_plugin_config = None;
        // Without a context nothing is discovered: only explicit directories are re-derived.
        let search = self
            .context()
            .map(|context| context.paths.config().clone())
            .context("re-deriving configured directories")
            .to_log()
            .unwrap_or_default();
        for (client_id, new_config) in config_changes {
            new_plugin_config.get_or_insert_with(|| new_config.plugins.clone());
            let default_shell = default_shell_action(&new_config.options);
            let layout_dir = search.layout_dir_or_default(
                new_config.options.layout_dir.clone(),
                config_dir.map(Path::to_path_buf),
            );
            let mut screen_config = ScreenConfig::from_config(&new_config);
            screen_config.layout_dir = layout_dir.clone();
            self.send_to_screen(ScreenInstruction::Reconfigure {
                client_id,
                keybinds: new_config.keybinds.clone(),
                config: screen_config,
            })
            .context("reconfiguring the screen")
            .non_fatal();
            self.send_to_plugin(PluginInstruction::Reconfigure {
                plugin_aliases: new_config.plugins.clone(),
                client_id,
                keybinds: Some(new_config.keybinds),
                default_mode: new_config.options.default_mode,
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_to_server(&mut self, new_to_server: SenderWithContext<ServerInstruction>) {
        self.to_server.replace(new_to_server);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_to_background_jobs(
        &mut self,
        new_to_background_jobs: SenderWithContext<BackgroundJob>,
    ) {
        self.to_background_jobs.replace(new_to_background_jobs);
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
                agent_reports_sealed: Default::default(),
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
