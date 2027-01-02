use std::collections::HashMap;

use crate::route::NotificationEnd;
use crate::{ClientId, PaneId, PluginId};
use yinz_config::config::{DiskConfigChange, DiskConfigDelivery};
use yinz_runtime::errors::ErrorInstruction;
use yinz_types::data::{InputLayer, InputMode, SessionConnection};
use yinz_types::geometry::Direction;
use yinz_types::input::actions::Action;
use yinz_types::input::cli_assets::CliAssets;
use yinz_types::internal_ids::TabNumber;
use yinz_types::keys::KeyWithModifier;
use yinz_types::pane_size::Size;

/// One decision can release every notification waiting behind it. The
/// screen can then send this many ordered messages to a single client.
pub const MAX_PENDING_NOTIFICATIONS: usize = 256;

/// Instructions related to server-side application
#[derive(Debug, Clone, strum_macros::IntoStaticStr)]
pub enum ServerInstruction {
    NativeUpdate(crate::native_update::Request),
    NativeRenderRequest(ClientId, yinz_types::render_negotiation::Request),
    NativeRenderResult(ClientId, yinz_types::render_negotiation::Decision),
    NativeFrameAck(ClientId, u64),
    NativeWriterSealed(ClientId),
    StructuredRenderSupport {
        client_id: ClientId,
        supported: bool,
    },
    RenderFrames(HashMap<ClientId, Vec<u8>>),
    UpdateClientReady {
        client: ClientId,
        operation: String,
        source_client: ClientId,
    },
    StartSessionUpdate(ClientId),
    StartPrereleaseSessionUpdate(ClientId),
    StartSourceSessionUpdate(ClientId),
    SessionUpdateStatus(ClientId),
    UpdateRequest {
        client: ClientId,
        request: yinz_types::update_client::Request,
        reply: std::sync::mpsc::Sender<Result<yinz_types::update_client::ClientReply, String>>,
    },
    UpdateReply(ClientId, yinz_types::update_client::Reply),
    /// Decide a promoted native successor’s request under the receipt epoch.
    NativeTransition {
        client: ClientId,
        request: yinz_types::update_client::NativeTransitionRequest,
    },
    SessionRequest {
        client: ClientId,
        request: yinz_types::session_destination::Request,
        reply:
            std::sync::mpsc::Sender<Result<yinz_types::session_destination::ClientReply, String>>,
    },
    SessionReply(ClientId, yinz_types::session_destination::Reply),
    FirstClientConnected(CliAssets, ClientId),
    Render(Option<HashMap<ClientId, String>>),
    /// The final close of a session whose panes all live on in other sessions. Ends it as
    /// `Render(None)` does, but its save is discarded: restoring it would start each of them a
    /// second time.
    SessionMovedAway,
    /// Final close after the initial layout failed before a usable tab landed.
    OpeningLayoutFailed {
        client_id: ClientId,
        cause: String,
    },
    ClipboardUpdate(HashMap<ClientId, String>),
    DesktopNotification(HashMap<ClientId, String>),
    /// Open a URL on this client's machine.
    OpenUrl(ClientId, String),
    /// What this client should report of its pointer's motion.
    SetPixelMotion(ClientId, yinz_types::pointer::WantedMotion),
    RepaintComplete(ClientId),
    UnblockInputThread,
    ClientExit(ClientId, Option<NotificationEnd>),
    /// The screen rejected an attachment. The client is told and removed, but never ends the
    /// session it was joining, and cleanup must not dismiss recovery.
    ClientAttachFailed(ClientId),
    SignalQuit(ClientId),
    RemoveClient(ClientId),
    Error(String),
    KillSession,
    KillSessionWithCompletion {
        client_id: ClientId,
        report_progress: bool,
    },
    DetachSession(Vec<ClientId>, Option<NotificationEnd>),
    AttachClient(
        CliAssets,
        Option<TabNumber>, // tab number to focus
        Option<PaneId>,    // pane to focus
        ClientId,
    ),
    AttachWatcherClient(ClientId, Size),
    ConnStatus(ClientId),
    Log(Vec<String>, ClientId, Option<NotificationEnd>),
    LogError(Vec<String>, ClientId, Option<NotificationEnd>),
    SwitchSession(SessionConnection, ClientId, Option<NotificationEnd>),
    UnblockCliPipeInput(String),   // String -> Pipe name
    CliPipeOutput(String, String), // String -> Pipe name, String -> Output
    CliPipeError(String, String),  // String -> Pipe name, String -> Error
    /// One event for a `yinz events` client: its type by name, and the event as JSON.
    EventUpdateToClient(ClientId, String, String),
    AssociatePipeWithClient {
        pipe_id: String,
        client_id: ClientId,
    },
    DisconnectAllClientsExcept(ClientId),
    DisconnectConfirmedClients(
        ClientId,
        Vec<ClientId>,
        crossbeam::channel::Sender<Vec<ClientId>>,
    ),
    GetDisconnectTargets(ClientId, crossbeam::channel::Sender<Vec<ClientId>>),
    ChangeMode(ClientId, InputMode, Option<NotificationEnd>),
    SetCommandPaletteOpen(ClientId, bool),
    GetConfigurationRevision(crossbeam::channel::Sender<Result<String, String>>),
    ConfigurationEditor {
        theme: Option<String>,
        edit: Option<yinz_types::configuration::Edit>,
        reply: crossbeam::channel::Sender<
            Result<yinz_types::configuration::ConfigurationSnapshot, String>,
        >,
    },
    SavePaletteTheme {
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
        client: ClientId,
        request: uuid::Uuid,
        name: String,
        permanent: bool,
    },
    ResolveLockedEscape(ClientId, uuid::Uuid),
    /// The screen and the plugins are done with everything that this client sent before its request
    /// with this number. Goes back to the screen, behind what the screen asked for meanwhile, such
    /// as another mode.
    AppKeysHandled(ClientId, u64),
    ChangeModeForAllClients(InputMode),
    Reconfigure {
        client_id: ClientId,
        config: String,
        write_config_to_disk: bool,
    },
    /// `yinz action reconfigure`: the same fragment, for every attached client rather than
    /// the one that sent it, which is a CLI client about to exit.
    ReconfigureAllClients {
        config: String,
        write_config_to_disk: bool,
        completion: Option<NotificationEnd>,
    },
    ConfigWrittenToDisk {
        change: DiskConfigChange,
        reply: tokio::sync::mpsc::UnboundedSender<DiskConfigDelivery>,
    },
    ResetManifestKeybinds(PluginId),
    RebindKeys {
        client_id: ClientId,
        keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
        keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
        write_config_to_disk: bool,
        plugin_id: Option<PluginId>,
    },
    /// Rebind one client's keys against the bindings the edits were planned from.
    RebindKeysGuarded {
        client_id: ClientId,
        rebind: Box<GuardedRebind>,
        reply: crossbeam::channel::Sender<yinz_types::data::RebindOutcome>,
    },
    /// Set, replace or remove a plugin instance's key layer. No layer removes it, and no client
    /// means every client. See `PluginCommand::SetInputLayer`.
    SetInputLayer {
        /// The plugin's own generation, which its workers share.
        generation: u64,
        client_id: Option<ClientId>,
        layer: Option<InputLayer>,
        reply: Option<crossbeam::channel::Sender<Result<(), String>>>,
    },
    ClearMouseHelpText(ClientId),
    ClearCommandOutputFlash(PaneId),
    /// Relay a forwarded-query dispatch from Screen to the server main
    /// loop. The main loop writes `ServerToClientMsg::ForwardQueryToHost`
    ForwardQueryToHost(u32, Vec<u8>, bool),
    KeyPassthroughChanged(ClientId, PaneId, PaneId, bool, Option<Direction>, bool),
    EmitNestedSessionFrameToClient(ClientId, Vec<u8>),
    /// Preserve geometry received before Screen exists, without waiting for another input.
    TerminalPixelDimensions {
        client_id: ClientId,
        pixel_dimensions: yinz_ipc::ipc::PixelDimensions,
    },
    /// Keep the startup graphics answer ordered after client registration and before removal,
    /// just like `SynchronizedOutputSupport`.
    KittyGraphicsSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// The host terminal's answer to this client's keyboard query, ordered like
    /// `KittyGraphicsSupport`.
    KittyKeyboardSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// Whether the client's or watcher's window is on screen, ordered like
    /// `KittyGraphicsSupport`: a client reports it as soon as the server advertises support,
    /// which is before the screen knows the client.
    WindowVisibility {
        client_id: ClientId,
        visible: bool,
    },
    /// Whether this client's host terminal presents each frame atomically (DECSET 2026).
    ///
    /// It comes the long way round, through this loop rather than straight from the router to
    /// Screen, so that it cannot overtake the client's own `AttachClient` nor be overtaken by its
    /// `RemoveClient` - an answer landing on the wrong side of either would describe a client the
    /// screen does not have. Nothing re-sends it.
    SynchronizedOutputSupport {
        client_id: ClientId,
        supported: bool,
    },
}

/// `PluginCommand::RebindKeysGuarded`.
#[derive(Debug, Clone)]
pub struct GuardedRebind {
    /// From the runner handshake, never from the command.
    pub withheld_actions: Vec<yinz_types::input::actions::ActionKind>,
    pub keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
    pub keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    pub write_config_to_disk: bool,
    pub expected: yinz_types::data::ExpectedBindings,
}

impl ErrorInstruction for ServerInstruction {
    fn error(err: String) -> Self {
        ServerInstruction::Error(err)
    }
}
