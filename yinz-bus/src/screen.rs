use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::ContextMenuRequestId;
use yinz_types::internal_ids::NotificationId;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::internal_ids::TabPosition;
use yinz_types::internal_ids::TerminalId;

use crate::loading_indication::LoadingIndication;
use crate::plugins::{DumpSessionLayoutResponse, PluginId, PluginRenderAsset};
use crate::pty::{AdoptedTabPanes, ClientTabIndexOrPaneId, ReplacedPane, VteBytes};
use crate::route::NotificationEnd;
pub use crate::screen_profile::{AtCommit, Migrating, MigrationAdmission, PaneRefs, Profile};
pub use crate::screen_target::{PaneMovement, PaneTarget, ScrollMotion, SwapDirection, TabTarget};
use crate::warp::ReleasedPaneForWarp;
use crate::ClientId;
use crate::PaneId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use yinz_config::screen_config::ScreenConfig;
use yinz_host_protocol::notifications::PendingNotification;
use yinz_ipc::ipc::PixelDimensions;
use yinz_ipc::nested_session::NestedSessionMessage;
use yinz_types::agent::AgentInfo;
use yinz_types::geometry::{Direction, FloatingPaneCoordinates, ResizeStrategy};
use yinz_types::input::actions::Action;
use yinz_types::input::keybinds::Keybinds;
use yinz_types::input::options::PaneFrameStyle;
use yinz_types::keys::KeyWithModifier;
use yinz_types::mouse::MouseEvent;
use yinz_types::pane_size::Size;
use yinz_types::position::Position;
use yinz_types::style::HostTerminalThemeMode;
use {
    yinz_types::data::CommandOrPlugin, yinz_types::data::ContextMenuItem,
    yinz_types::data::EventType, yinz_types::data::GetFocusedPaneInfoResponse,
    yinz_types::data::InputMode, yinz_types::data::LayoutInfo, yinz_types::data::LayoutWithError,
    yinz_types::data::ListPanesResponse, yinz_types::data::ListTabsResponse,
    yinz_types::data::ModeInfo, yinz_types::data::NewPanePlacement,
    yinz_types::data::NotificationInfo, yinz_types::data::OverlayPlacement,
    yinz_types::data::PaneInfo, yinz_types::data::PaneScrollbackResponse,
    yinz_types::data::PaneTree, yinz_types::data::RegexHighlight, yinz_types::data::SessionInfo,
    yinz_types::data::TabInfo, yinz_types::data::WarpPlacement, yinz_types::data::WarpedPane,
    yinz_types::data::WarpedTab,
};
use {yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction};
use {
    yinz_types::input::layout::FloatingPaneLayout, yinz_types::input::layout::Run,
    yinz_types::input::layout::RunPluginOrAlias, yinz_types::input::layout::SwapFloatingLayout,
    yinz_types::input::layout::SwapTiledLayout, yinz_types::input::layout::TabLayoutInfo,
    yinz_types::input::layout::TiledPaneLayout,
};

/// Project probes finish outside the screen thread and are applied by version.
pub type AgentEventProjectMemberships = BTreeMap<String, Result<Option<Vec<PaneId>>, String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialTabOrigin {
    Startup,
    PluginImport,
}

#[derive(Debug, Clone)]
pub struct InitialTab {
    pub completion: Option<NotificationEnd>,
    pub name: Option<String>,
    pub tiled: Option<TiledPaneLayout>,
    pub floating: Vec<FloatingPaneLayout>,
}

#[derive(Debug, Clone)]
pub struct InitialClientMode {
    pub mode: InputMode,
    pub base_mode: InputMode,
    pub keybinds: Keybinds,
}

/// The answer to [`ScreenInstruction::ContextMenuHandleKeyIfOpen`] when nothing took the key but
/// an overlay pane, a floating plugin pane or a plugin pane standing in for a hidden one has the
/// client's focus. Dialogs, pickers and the `agent_exit` prompt are such panes, and they come
/// before the plugins' key layers.
pub const FOCUSED_DIALOG_WANTS_KEY: &str = "focused-dialog";

/// What the screen has to know to tell a client's window which keys are for the window's own app.
#[derive(Debug, Clone)]
pub enum AppKeysStep {
    /// The keys that Yinz takes in the client's mode. None while another session gets all keys.
    Keys(Option<yinz_types::structured_render::KeySet>),
    /// The window asked for an answer once everything that it sent before is done.
    Asked {
        number: u64,
        request: yinz_types::structured_render::AppKeysRequest,
        /// It is the `g` of a `Ctrl+g` that still waited.
        quoted: bool,
    },
    /// The plugins are done with the input before this request, or took too long.
    Settled(u64),
    /// So is the server, after everything that the screen asked it for meanwhile.
    Handled(u64),
}

/// Instructions that can be sent to the [`Screen`].
///
/// `IntoStaticStr` yields the variant name, which panic and error reports use as the
/// instruction's label (`screen_thread: Render`).
///
/// # Adding a variant
///
/// - Address a pane or a tab with a [`PaneTarget`] or [`TabTarget`] field on the operation's
///   existing family, not with a new `*WithPaneId`, `*InPaneId` or `*WithTabId` variant.
///   Dispatch refuses a target kind an operation does not handle, on its completion.
/// - Carry a payload of more than about five fields as one boxed, named request struct,
///   `Variant(Box<VariantRequest>)`, so that every field is moved by name.
/// - Classify the variant in [`ScreenInstruction::profile`] (`screen_profile.rs`): when a
///   migration lets it through, whether it reports for an attachment, and which panes it names
///   for a headless plugin. That match has no wildcard arm, so the variant does not compile
///   until it is classified.
/// - Classify its delivery in [`ScreenInstruction::delivery`] (`delivery.rs`): make it
///   [`Delivery::Required`](crate::delivery::Delivery::Required) when its producer must clean up
///   or must not acknowledge after a failed delivery, so `send_to_screen` reports that failure
///   even during shutdown.
#[derive(Debug, Clone, strum_macros::IntoStaticStr)]
pub enum ScreenInstruction {
    NativeRenderRequest(ClientId, yinz_types::render_negotiation::Request),
    SealNativePrefix(ClientId, u64),
    SetStructuredRenderSupport {
        client_id: ClientId,
        supported: bool,
    },
    RenderFrameAck {
        client_id: ClientId,
        seq: u64,
    },
    CommitAgentLaunch {
        terminal_id: TerminalId,
        reply: std::sync::mpsc::Sender<bool>,
    },
    ReleaseAgentLaunch {
        terminal_id: TerminalId,
        reply: std::sync::mpsc::Sender<bool>,
    },
    ClaimAgentLaunch {
        terminal_id: TerminalId,
        command: yinz_types::input::command::RunCommand,
        reply: std::sync::mpsc::Sender<Option<yinz_types::pane_size::TerminalSize>>,
    },
    RegisterAgentLaunch {
        spawned: yinz_types::agent::SpawnedAgent,
        reply: std::sync::mpsc::Sender<bool>,
    },
    SessionMigration(crate::migration::ScreenRequest),
    WarpReplayFinished(TerminalId),
    SubscribePaneOutput(
        PluginId,
        ClientId,
        Option<BTreeMap<String, String>>,
        Option<u64>,
    ),
    // None removes every generation and client on complete plugin unload/reload.
    UnsubscribePaneOutput(PluginId, Option<u64>),
    PtyBytes(TerminalId, VteBytes),
    RemotePaneReady(TerminalId),
    PluginBytes(Vec<PluginRenderAsset>),
    Render,
    RenderToClients,
    RenderWriterReady,
    NewPane(Box<NewPaneRequest>),
    OpenInPlaceEditor(PaneId, ClientTabIndexOrPaneId),
    /// Scroll a pane. `ScrollUpAt` and `ScrollDownAt` address a point instead.
    Scroll {
        target: PaneTarget,
        motion: ScrollMotion,
        completion: Option<NotificationEnd>,
    },
    ClearScreen {
        target: PaneTarget,
        completion: Option<NotificationEnd>,
    },
    MovePane {
        target: PaneTarget,
        movement: PaneMovement,
        completion: Option<NotificationEnd>,
    },
    /// Open a pane's scrollback in the editor, with ANSI styling when `ansi` is set.
    EditScrollback {
        target: PaneTarget,
        ansi: bool,
        completion: Option<NotificationEnd>,
    },
    ResizePane {
        target: PaneTarget,
        strategy: ResizeStrategy,
        completion: Option<NotificationEnd>,
    },
    RenamePane {
        target: PaneTarget,
        name: Vec<u8>,
        completion: Option<NotificationEnd>,
    },
    UndoRenamePane {
        target: PaneTarget,
        completion: Option<NotificationEnd>,
    },
    TogglePanePinned {
        target: PaneTarget,
        completion: Option<NotificationEnd>,
    },
    TogglePaneEmbedOrFloating {
        target: PaneTarget,
        completion: Option<NotificationEnd>,
    },
    /// Toggle a pane's fullscreen, hiding the UI as well when `no_ui` is set.
    ToggleFullscreen {
        target: PaneTarget,
        no_ui: bool,
        completion: Option<NotificationEnd>,
    },
    /// Close a pane, as closing the focused pane does.
    CloseFocus {
        target: PaneTarget,
        completion: Option<NotificationEnd>,
    },
    /// Make a tab active. `client` is a workaround for producers that have no client to name
    /// (please do not copy it); producers send `Number` or `Id` targets.
    GoToTab {
        tab: TabTarget,
        client: Option<ClientId>,
        completion: Option<NotificationEnd>,
    },
    CloseTab {
        tab: TabTarget,
        completion: Option<NotificationEnd>,
    },
    RenameTab {
        tab: TabTarget,
        name: Vec<u8>,
        completion: Option<NotificationEnd>,
    },
    UndoRenameTab {
        tab: TabTarget,
        completion: Option<NotificationEnd>,
    },
    ToggleActiveSyncTab {
        tab: TabTarget,
        completion: Option<NotificationEnd>,
    },
    ToggleFloatingPanes {
        tab: TabTarget,
        default_shell: Option<TerminalAction>,
        completion: Option<NotificationEnd>,
    },
    SwapLayout {
        tab: TabTarget,
        direction: SwapDirection,
        completion: Option<NotificationEnd>,
    },
    MoveTab {
        tab: TabTarget,
        direction: Direction,
        completion: Option<NotificationEnd>,
    },
    /// Move panes into an existing tab, named by `Id` or `Position`.
    BreakPanesToTab {
        pane_ids: Vec<PaneId>,
        tab: TabTarget,
        should_change_focus_to_target_tab: bool,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    },
    ShowFloatingPanes {
        client_id: ClientId,
        tab_id: Option<TabId>,
        completion: Option<NotificationEnd>,
    },
    HideFloatingPanes {
        client_id: ClientId,
        tab_id: Option<TabId>,
        completion: Option<NotificationEnd>,
    },
    AreFloatingPanesVisible {
        client_id: ClientId,
        tab_id: Option<TabId>,
        completion: Option<NotificationEnd>,
    },
    /// Give an open palette or context menu first refusal before a resolved keybinding runs.
    /// Ordinary writes are intercepted on the screen thread instead. `completion`'s
    /// `stdout_message` carries the answer back as `"true"`/`"false"`, or as
    /// [`FOCUSED_DIALOG_WANTS_KEY`].
    ContextMenuHandleKeyIfOpen {
        key: Option<KeyWithModifier>,
        /// Set when a plugin's key layer resolved the key: what a plugin intercepting this
        /// client's keys gets instead. A user's keybinding is never intercepted.
        intercept_as: Option<KeyWithModifier>,
        toggle_command_palette: bool,
        open_agents: bool,
        open_sessions: bool,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    },
    NavigationShortcuts(ClientId, yinz_types::structured_render::Shortcuts),
    AppKeys(ClientId, AppKeysStep),
    /// The router has finished with the first `count` inputs of this client's connection, and
    /// everything they sent the screen is ahead of this.
    InputHandled {
        client_id: ClientId,
        count: u64,
    },
    PasteFromClient(String, ClientId, Option<NotificationEnd>),
    TextFromClient(String, ClientId, Option<NotificationEnd>),
    WriteCharacter(
        Option<KeyWithModifier>,
        Vec<u8>,
        bool,
        ClientId,
        Option<NotificationEnd>,
    ), // bool ->
    // is_kitty_keyboard_protocol
    SwitchFocus(ClientId, Option<NotificationEnd>),
    FocusNextPane(ClientId, Option<NotificationEnd>),
    FocusPreviousPane(ClientId, Option<NotificationEnd>),
    FocusLastPane(ClientId, Option<NotificationEnd>),
    MoveFocusLeft(ClientId, Option<NotificationEnd>),
    MoveFocusLeftOrPreviousTab(ClientId, Option<NotificationEnd>),
    MoveFocusDown(ClientId, Option<NotificationEnd>),
    MoveFocusUp(ClientId, Option<NotificationEnd>),
    MoveFocusRight(ClientId, Option<NotificationEnd>),
    MoveFocusRightOrNextTab(ClientId, Option<NotificationEnd>),
    Exit,
    DumpScreen(Box<DumpScreenRequest>),
    DumpLayout(Option<PathBuf>, ClientId, Option<NotificationEnd>), // PathBuf is the default configured
    // shell
    SaveSession(ClientId, Option<NotificationEnd>),
    /// Save the layout of a session that is ending, unless the periodic save would skip it too.
    /// The handle drops when the save has finished or was skipped.
    SaveEndingSession(NotificationEnd),
    DumpLayoutToPlugin {
        plugin_id: PluginId,
        tab_index: Option<TabId>,
        response_channel: crossbeam::channel::Sender<DumpSessionLayoutResponse>,
        trace: crate::plugins::LayoutQueryTrace,
    },
    GetCellPixelSize {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<Option<yinz_types::pane_size::SizeInPixels>>,
    },
    ReportCellPixelSize(PluginId, ClientId),
    GetClientTimezone {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<yinz_runtime::client_time::ClientTimeZone>,
    },
    ReportClientTimezones {
        plugin_id: PluginId,
        client_id: ClientId,
        instance: crate::plugins::PluginInstanceId,
        generation: Option<u64>,
    },
    GetFocusedPaneInfo {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<GetFocusedPaneInfoResponse>,
    },
    UpdatePaneMetadata {
        pane_id: PaneId,
        key: String,
        value: Option<serde_json::Value>,
        response: crossbeam::channel::Sender<Result<bool, String>>,
    },
    GetPaneInfo {
        pane_id: PaneId,
        response_channel: crossbeam::channel::Sender<Option<PaneInfo>>,
    },
    GetTabInfo {
        tab_id: TabId,
        response_channel: crossbeam::channel::Sender<Option<TabInfo>>,
    },
    GetPaneScrollback {
        pane_id: PaneId,
        client_id: ClientId,
        get_full_scrollback: bool,
        response_channel: crossbeam::channel::Sender<PaneScrollbackResponse>,
    },
    ScrollUpAt(Position, ClientId, Option<NotificationEnd>),
    ScrollDownAt(Position, ClientId, Option<NotificationEnd>),
    ScrollToPreviousPrompt(ClientId, Option<NotificationEnd>),
    ScrollToNextPrompt(ClientId, Option<NotificationEnd>),
    SelectCommandAtScrollPosition(ClientId, Option<NotificationEnd>),
    CopyLastCommandOutput(ClientId, Option<NotificationEnd>),
    MoveTextSelection(Direction, ClientId, Option<NotificationEnd>),
    SwapTextSelectionEnds(ClientId, Option<NotificationEnd>),
    PanPane(Direction, ClientId, Option<NotificationEnd>),
    FollowPaneCursor(ClientId, Option<NotificationEnd>),
    MoveNotificationSelection(Direction, ClientId, Option<NotificationEnd>),
    ActivateNotification(ClientId, Option<NotificationEnd>),
    ActivateLastNotification(ClientId, Option<NotificationEnd>),
    ReturnFromNotification(ClientId, Option<NotificationEnd>),
    ToggleNotificationDetail(ClientId, Option<NotificationEnd>),
    /// The feedback flash `CopyLastCommandOutput` painted has run its course.
    ClearCommandOutputFlash(PaneId),
    ClearScroll(Option<PaneId>, ClientId),
    TogglePaneFrames(Option<NotificationEnd>),
    ToggleCommandPalette(ClientId, Option<NotificationEnd>),
    OpenAgents(ClientId, Option<NotificationEnd>),
    OpenSessions(ClientId, Option<NotificationEnd>),
    /// Run a configured macro. The palette asks for arguments that `args` leaves out.
    RunMacro {
        client_id: ClientId,
        name: String,
        args: std::collections::BTreeMap<String, String>,
        completion: Option<NotificationEnd>,
    },
    /// Perform the next step of a macro, now that the one before it is done.
    ContinueMacro(Box<crate::macros::MacroRun>),
    /// Tell the user how a change of the macros went, now that the screen has the result.
    MacroEditDone(Box<crate::macros::MacroEdit>),
    CommandPalette(crate::command_palette::Instruction),
    SetPaneFrameStyle(PaneFrameStyle, Option<NotificationEnd>),
    SetSelectable(PaneId, bool),
    ShowPluginCursor(PluginId, ClientId, Option<(usize, usize)>),
    CloseSelf(PluginId, ClientId),
    RetirePicker {
        finder: PluginId,
        pane: Option<PaneId>,
        client: ClientId,
    },
    ClosePane(
        PaneId,
        Option<ClientId>,
        Option<NotificationEnd>,
        Option<i32>,
    ), // i32 -> optional exit
    // status
    HoldPane(PaneId, Option<i32>, RunCommand),
    /// Restore a transferred hold without firing exit hooks or queued respawns.
    RestoreHeldPane(PaneId, yinz_types::data::HeldTerminal),
    /// The pane's root process stopped (`true`) or started running again
    /// (`false`). Not a kind of hold: the pane keeps its screen contents and its
    /// pty, it just cannot be woken from inside itself.
    SetPaneSuspended(PaneId, bool),
    UpdatePaneName(Vec<u8>, ClientId, Option<NotificationEnd>),
    /// Where a terminal pane's process is, as pty last saw it. `None` forgets
    /// it, for a pane that has gone.
    ///
    /// Held here so every pane manifest carries it. `CwdChanged` announces the
    /// move, but an announcement is only heard once: a plugin that was not
    /// loaded yet, or that missed the event, had no second way to find out and
    /// stayed wrong about the pane for as long as it lived.
    UpdatePaneCwd(TerminalId, Option<PathBuf>),
    /// A terminal pane's foreground command, as pty last saw it. Empty forgets it: the
    /// pane's shell is in the foreground, or the pane has gone.
    ///
    /// Held here so `agent list` can name an agent someone started by hand in a shell,
    /// which has no agent record until it reports.
    UpdatePaneForegroundCommand(TerminalId, Vec<String>, Option<String>),
    UpdateDetectedAgentTheme(
        TerminalId,
        Option<yinz_types::agent::theme::DetectedAgentTheme>,
    ),
    /// The machine a pane's process runs on, for panes that are not local.
    /// Sent once when the pane is created and once when it closes.
    PaneReplaced(TerminalId, Option<String>, u64),
    ForgetProcess(TerminalId),
    ProcessObservation(Box<yinz_types::data::Event>),
    UpdatePaneHost(TerminalId, Option<String>),
    /// A decoration to compose in front of a pane's title, or `None` to drop it.
    ///
    /// Separate from every rename instruction on purpose: this does not touch the
    /// pane's name, so a rename cannot erase it and it cannot erase a rename. See
    /// `Pane::set_title_prefix`.
    SetPaneTitlePrefix(PaneId, Option<String>),
    SetPaneSubtitle(PaneId, Option<String>),
    /// Restore the default caption and shared entries carried with a transferred pane.
    SetPaneCaption(PaneId, String),
    /// Reserve the entire opening before any asynchronous layout can land or fail.
    OpenInitialTabs {
        origin: InitialTabOrigin,
        cwd: Option<PathBuf>,
        default_shell: Option<TerminalAction>,
        tabs: Vec<InitialTab>,
        swap_tiled: Vec<SwapTiledLayout>,
        swap_floating: Vec<SwapFloatingLayout>,
        focused: TabPosition,
        client_id: ClientId,
    },
    NewTab(Box<NewTabRequest>),
    /// Ask Screen for the content geometry of a reserved launch.
    ConfirmTerminalPlacement(TerminalId, u64),
    /// Apply layout to tab with given stable ID.
    ///
    /// The tab ID parameter (TabId) is a stable identifier (not position) from the
    /// NewTab → ApplyLayout async flow that passes IDs between threads.
    ApplyLayout(Box<ApplyLayoutRequest>),
    LayoutSpawnFailed(TabId, Option<std::sync::Weak<()>>),
    SwitchTabNext(ClientId, Option<NotificationEnd>),
    SwitchTabPrev(ClientId, Option<NotificationEnd>),
    TabGroup(
        yinz_types::input::actions::Action,
        ClientId,
        Option<NotificationEnd>,
    ),
    GoToTabName(
        String,
        Option<TerminalAction>, // default_shell
        bool,
        Option<ClientId>,
        Option<NotificationEnd>,
    ),
    ToggleTab(ClientId, Option<NotificationEnd>),
    UpdateTabName(Vec<u8>, ClientId, Option<NotificationEnd>),
    SetTabProjects(BTreeMap<TabId, String>),
    SetProjectContext(Vec<String>, Vec<(PaneId, String)>, BTreeMap<String, String>),
    RequestRepaint(ClientId),
    RecomputeTabSize(ClientId, Size),
    TerminalPixelDimensions(ClientId, PixelDimensions),
    PaneMetrics(ClientId, yinz_types::structured_render::PaneMetrics),
    PaneMouse(ClientId, yinz_types::structured_render::PaneMouse),
    /// Where in its cell the pointer of the client's next mouse event is.
    PointerOffset(
        ClientId,
        yinz_types::mouse::MouseEvent,
        yinz_types::pointer::PointerOffset,
    ),
    /// Motion inside a cell. It is not a mouse event.
    PixelMotion(ClientId, yinz_types::pointer::PixelMotion),
    /// The text size a native window wants for the pane it has focused.
    PaneTextSize(ClientId, yinz_types::structured_render::PaneTextSize),
    /// The top-row columns the client's display cutout hides, if any.
    TopRowCutout(ClientId, Option<yinz_types::data::CutoutColumns>),
    /// Whether the client's window draws typed text before the session shows it.
    PredictiveEcho(ClientId, bool),
    /// One viewer's measurements for the bar under its pointer.
    QuicStats(ClientId, yinz_types::tab_bar::QuicStats),
    /// The pointer is no longer over the client's window.
    PointerLeft(ClientId),
    /// Whether the client's or watcher's window is on screen.
    WindowVisibility(ClientId, bool),
    /// What a native window wants of the panes of its apps.
    AppPane(ClientId, yinz_types::app_pane::AppPaneRequest),
    /// The terminal for an app's pane, or None if the pty thread has none.
    AppPaneReserved(yinz_types::app_pane::AppPaneId, Option<TerminalId>),
    TerminalBackgroundColor(ClientId, String),
    TerminalForegroundColor(ClientId, String),
    TerminalColorRegisters(ClientId, Vec<(usize, String)>),
    SetKittyGraphicsSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// Whether this client can send exact Kitty keyboard chords, as the server decided it from
    /// the client's kind, configuration and terminal.
    SetKeyboardCapability {
        client_id: ClientId,
        kitty: bool,
    },
    SetSixelSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// Whether this client's host terminal presents each frame atomically (DECSET 2026).
    SetSynchronizedOutputSupport {
        client_id: ClientId,
        supported: bool,
    },
    /// A pane's Grid intercepted an app-in-pane whitelisted query; Screen
    /// assigns a token, queues the forward, and dispatches to the client.
    /// `query` carries the classified form so Screen can match on it
    /// directly (for cache-fallback synthesis) without re-parsing bytes.
    ForwardHostQuery {
        pane_id: PaneId,
        query: crate::host_query::HostQuery,
    },
    NestedSessionMessageFromPane {
        pane_id: PaneId,
        message: NestedSessionMessage,
    },
    NestedGuestPingTick {
        pane_id: PaneId,
    },
    NestedSessionMessageFromHost {
        client_id: ClientId,
        message: NestedSessionMessage,
    },
    GuestModalChoice {
        client_id: ClientId,
        pane_id: PaneId,
        outcome: GuestModalOutcome,
    },
    /// The client observed the host's reply to a previously forwarded
    /// query (closed by the Primary-DA barrier or the 500 ms timeout).
    /// The reply bytes are written verbatim to the originating pane.
    ForwardedReplyFromHost {
        token: u32,
        reply_bytes: Vec<u8>,
    },
    /// Internal: a forwarded reply (or its cache-fallback synthesis,
    /// or a locally-answered query like `ColorPaletteMode`) is ready
    /// to be delivered to the originating pane. Routed through the
    /// owning Tab so that the bytes are written to PTY *and* any
    /// PTY input that arrived while the pane was forward-paused is
    /// drained and re-fed through vte in stream order. This preserves
    /// query/reply ordering even when sync replies (DA1, DSR, DECQRM)
    /// would otherwise race ahead of an async host round-trip.
    ResumePaneAfterForward {
        pane_id: PaneId,
        reply_bytes: Vec<u8>,
    },
    /// The host terminal reported a color-palette theme mode (DSR 997 reply
    /// to `CSI ? 996 n`, or unsolicited notification while `CSI ? 2031 h`
    /// is enabled). Triggers auto-theme switch (when configured), the
    /// `HostTerminalThemeChanged` plugin event, and per-pane DSR forwarding
    /// for panes that opted in via `CSI ? 2031 h`.
    HostTerminalThemeChanged(ClientId, HostTerminalThemeMode),
    PaletteThemeSaved {
        client: ClientId,
        request: uuid::Uuid,
        /// What to tell the user, or why it failed.
        result: Result<String, String>,
    },
    /// Manual theme actions issued via the CLI (e.g. `yinz action set-dark-theme`)
    /// or a keybinding. They share the same convergence point as
    /// `HostTerminalThemeChanged`, but additionally surface a CLI-friendly error
    /// via `NotificationEnd` if `theme_dark` and `theme_light` are not both set
    /// (the auto-switch gate). "Last one wins": these compete naively with
    /// terminal-driven notifications via the dedupe in
    /// `update_host_terminal_theme_mode`.
    SetDarkTheme(Option<NotificationEnd>),
    SetLightTheme(Option<NotificationEnd>),
    ToggleTheme(Option<NotificationEnd>),
    ChangeMode(
        InputMode,
        Option<InputMode>,
        ClientId,
        Option<NotificationEnd>,
    ),
    ChangeModeForAllClients(InputMode, Option<NotificationEnd>),
    MouseEvent(MouseEvent, ClientId, Option<NotificationEnd>),
    Copy(ClientId, Option<NotificationEnd>),
    AddClient(
        ClientId,
        Size,              // client viewport size
        Option<TabNumber>, // tab number to focus
        Option<PaneId>,    // pane to focus
        Option<InitialClientMode>,
    ),
    RemoveClient(ClientId),
    UpdateSearch(Vec<u8>, ClientId, Option<NotificationEnd>),
    SearchDown(ClientId, Option<NotificationEnd>),
    SearchUp(ClientId, Option<NotificationEnd>),
    SearchToggleCaseSensitivity(ClientId, Option<NotificationEnd>),
    SearchToggleWholeWord(ClientId, Option<NotificationEnd>),
    SearchToggleWrap(ClientId, Option<NotificationEnd>),
    AddRedPaneFrameColorOverride(Option<ClientId>, Vec<PaneId>, Option<String>), // Option<String> => optional error text
    ClearPaneFrameColorOverride(Option<ClientId>, Vec<PaneId>),
    SetTabBellFlash(TabId, bool), // tab_id, is_flashing
    /// The host terminal of `ClientId` gained (`true`) or lost (`false`) keyboard focus.
    HostTerminalFocusChanged(ClientId, bool),
    /// The native window of `ClientId` shows another session (`true`) and keeps this one attached
    /// in the background, or shows this one again (`false`).
    HostTerminalParked(ClientId, bool),
    /// The whitelisted environment of a client's host terminal (`HOST_TERMINAL_ENV_VARS`), from
    /// which the notification protocol the host speaks is resolved.
    SetClientTimezone(ClientId, Option<String>),
    /// How a client that is about to attach reaches this session: whether over SSH, and whether
    /// through a QUIC tunnel then. `None` is unknown. Sent before the instruction that attaches it,
    /// so its first frame already says so.
    SetClientConnection {
        client_id: ClientId,
        over_ssh: Option<bool>,
        over_quic: Option<bool>,
    },
    SetClientHostTerminalEnv(ClientId, BTreeMap<String, String>),
    /// Desktop notifications a pane asked for, to be rendered per client in the protocol that
    /// client's host speaks.
    ForwardDesktopNotifications {
        pane_id: TerminalId,
        notifications: Vec<PendingNotification>,
    },
    OverrideLayout(Box<OverrideLayoutRequest>),
    OverrideLayoutComplete(Box<OverrideLayoutCompleteRequest>),
    QueryTabNames(ClientId, Option<NotificationEnd>),
    NewTiledPluginPane(Box<NewTiledPluginPaneRequest>),
    NewFloatingPluginPane(Box<NewFloatingPluginPaneRequest>),
    NewInPlacePluginPane(Box<NewInPlacePluginPaneRequest>),
    StartOrReloadPluginPane(
        RunPluginOrAlias,
        Option<String>,
        ClientId,
        Option<NotificationEnd>,
    ),
    AddPlugin(Box<AddPluginRequest>),
    /// The plugin runs without a pane: it declares none. Any pane record for it is removed
    /// without unloading it.
    PluginPaneless {
        plugin_id: PluginId,
        run: Box<RunPluginOrAlias>,
        /// The launch that started it, already filled in: the screen answers it once it records
        /// the plugin as headless, so whatever the launcher does next finds it running. This
        /// instruction comes from the plugin thread and the launcher's next one from a client,
        /// on another channel, so only the screen can order the two.
        completion: Option<NotificationEnd>,
    },
    /// The plugin's declaration waits for its repository to resolve (a git plugin), which can
    /// take a while. Until `AddPlugin`, `PluginPaneless`, `PluginFailed` or `PluginUnloaded`
    /// says more, the screen knows it as loading: a launch of the same plugin finds this one
    /// instead of loading another, and closing it unloads it. The screen answers `completion`,
    /// the launch that started it, once it records the plugin.
    PluginResolving {
        plugin_id: PluginId,
        run: Box<RunPluginOrAlias>,
        completion: Option<NotificationEnd>,
    },
    PluginBuildQueued(PluginId, ClientId),
    /// The plugin's load failed, or it crashed, and it has no pane to show the failure in: it is
    /// not running, though it can be reloaded. A launch of the same plugin starts another.
    PluginFailed(PluginId),
    /// Client attachment restored an available instance; forget its previous failure.
    PluginRecovered(PluginId),
    /// The plugin was unloaded; forget everything the screen keeps for it.
    PluginUnloaded(PluginId),
    /// The plugin thread's answer to `PluginInstruction::CheckLoads`: it is not loading these.
    PluginLoadsEnded(Vec<PluginId>),
    /// A pane held for a plugin that will not have one there (a multipane child that declares no
    /// pane or fails to load) is given up. A multipane member leaves its container, which keeps
    /// the sibling; any other pane closes as `ClosePane` closes it. Either way the pty frees what
    /// the slot held.
    GiveUpSlot(PaneId),
    /// Effective file search order used by the plugin host for this session.
    PluginSearchDirectories(Vec<PathBuf>),
    /// Physical local manifest for focus matching, independent of the reload declaration.
    ManifestIdentity(PluginId, PathBuf),
    UpdatePluginLocation(PluginId, yinz_types::input::layout::RunPluginLocation),
    UpdatePluginLoadingStage(PluginId, LoadingIndication), // u32 - plugin_id
    StartPluginLoadingIndication(PluginId, LoadingIndication), // u32 - plugin_id
    /// A loading indication for one client's instance of a plugin that keeps running for the
    /// other clients - a client attaching. Only that client's view of the pane shows it.
    StartClientPluginLoadingIndication(PluginId, ClientId, LoadingIndication),
    /// Start and stop taking loading-indicator frames from the shared animation clock for this
    /// plugin. The dots themselves are derived from elapsed time, so these only say *whether* the
    /// plugin is still loading.
    StartPluginLoadingAnimation(PluginId),
    StopPluginLoadingAnimation(PluginId), // u32 - plugin id
    RequestStateUpdateForPlugins,
    LaunchOrFocusPlugin(Box<LaunchOrFocusPluginRequest>),
    LaunchPlugin(Box<LaunchPluginRequest>),
    SuppressPane(PaneId, ClientId),
    UnsuppressPane(PaneId, bool), // bool -> should float if hidden
    UnsuppressOrExpandPane(PaneId, bool), // bool -> should float if hidden
    FocusPaneWithId(PaneId, bool, bool, ClientId, Option<NotificationEnd>), // bools:
    // should_float_if_hidden,
    // should_be_in_place_if_hidden
    BreakPane(Option<TerminalAction>, ClientId, Option<NotificationEnd>),
    BreakPaneRight(ClientId, Option<NotificationEnd>),
    BreakPaneLeft(ClientId, Option<NotificationEnd>),
    /// Move a pane, running process and all, to another session.
    ///
    /// Every refusal happens here, before anything is released — a pane whose
    /// warp is going to fail should never leave its tab.
    WarpPane {
        supports_companions: bool,
        supports_held: bool,
        supports_tracking: bool,
        supports_metadata: bool,
        pane_id: Option<PaneId>,
        to_session: SessionName,
        placement: WarpPlacement,
        client_id: ClientId,
        response_channel: crate::warp::PaneWarpReply,
        /// When the caller stops waiting. See [`WarpTab`](Self::WarpTab).
        deadline: Instant,
    },
    /// The last [`PaneWarpHold`](crate::warp::PaneWarpHold) for a pane or tab warp dropped.
    PaneWarpFinished {
        id: u64,
        /// The other session confirmed that it has what this one released.
        delivered: bool,
    },
    /// Queued behind the instructions that place an adopted pane. Checks that the
    /// pane exists, and releases the warp hold only after placement has run.
    AdoptedPaneFinished(crate::warp::AdoptedPaneFinish),
    /// The pty thread has let a pane's supervisor go. Serializing the pane *here*
    /// rather than when the warp was requested is what makes the screen that
    /// travels match the one the user was looking at: by now the reader task is
    /// gone, so every `PtyBytes` it ever emitted is queued ahead of this and has
    /// already been applied.
    PaneReleasedForWarp {
        terminal_id: TerminalId,
        to_session: SessionName,
        placement: WarpPlacement,
        client_id: ClientId,
        released: Result<ReleasedPaneForWarp, String>,
    },
    /// Nudge an adopted pane's process to repaint by briefly changing its size.
    RequestPaneRedraw(TerminalId),
    /// The pty thread has taken a supervisor over and this session now owns
    /// `terminal_id`. All that is left is to give it a pane and paint it.
    AdoptedPaneReady {
        hold: Option<crate::warp::PaneWarpHold>,
        /// The adopter's `placed` channel. See [`PtyInstruction::AdoptTerminal`].
        placed: crossbeam::channel::Sender<Result<()>>,
        terminal_id: TerminalId,
        payload: Box<WarpedPane>,
        placement: WarpPlacement,
        client_id: ClientId,
        cmd: RunCommand,
        buffered: Vec<u8>,
        child_exit_status: Option<Option<i32>>,
    },
    /// Move a whole tab, arrangement and running processes and all, to another
    /// session. The tab analogue of `WarpPane`, with the same rule: every
    /// refusal happens here, before a single supervisor is released.
    WarpTab {
        supports_companions: bool,
        supports_held: bool,
        supports_tracking: bool,
        supports_metadata: bool,
        tab_id: Option<TabId>,
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<Result<crate::warp::ReleasedTabWarp, String>>,
        /// The moment the caller stops waiting for `response_channel`.
        ///
        /// Passed down to the pty thread rather than kept here, because the
        /// part of a warp that can outrun the caller is the release, not
        /// anything Screen does. What Screen keeps back is a slice of it for
        /// its own serialization work — see `TAB_WARP_SCREEN_RESERVE`.
        deadline: Instant,
    },
    /// The pty thread has let go of every supervisor in a tab. Serializing the
    /// tab happens here for the same reason it does for a single pane: by now
    /// the reader tasks are gone, so all their output is queued ahead of this.
    TabReleasedForWarp {
        tab_index: TabId,
        released: Vec<(TerminalId, Result<ReleasedPaneForWarp, String>)>,
    },
    /// The pty thread has taken a tab's supervisors over and this session now
    /// owns their terminal ids. All that is left is to build the tab around them.
    AdoptedTabReady {
        is_rollback: bool,
        response_channel: Option<crossbeam::channel::Sender<Result<()>>>,
        hold: Option<crate::warp::PaneWarpHold>,
        placement: Option<yinz_types::data::WarpPlacement>,
        payload: Box<WarpedTab>,
        adopted: Box<AdoptedTabPanes>,
        client_id: ClientId,
    },
    UpdateSessionInfos(
        BTreeMap<SessionName, SessionInfo>, // String is the session name
        BTreeMap<SessionName, Duration>,    // resurrectable sessions - <name, created>
    ),
    ReplacePane(Box<ReplacePaneRequest>),
    /// A plugin asked to open another plugin in place of `pane_id`, which lends it its slot.
    /// The screen refuses a target that holds no slot before anything is loaded, and hands
    /// the rest to the plugin thread, which refuses an instance that already exists.
    OpenPluginPaneInPlaceOfPaneId {
        pane_id: PaneId,
        plugin_url: String,
        configuration: BTreeMap<String, String>,
        cwd: PathBuf,
        client_id: ClientId,
        completion: NotificationEnd,
    },
    SerializeLayoutForResurrection,
    RenameSession(SessionName, ClientId, Option<NotificationEnd>), // String -> new name
    Notify(
        String,
        Option<PaneId>,
        Option<NotificationClick>,
        Option<NotificationEnd>,
    ), // message, click target, what to tell the raising plugin on click, completion
    PluginNotify {
        text: String,
        pane_id: Option<PaneId>,
        on_click: Option<NotificationClick>,
        plugin_id: PluginId,
        completion: Option<NotificationEnd>,
    },
    NotificationPolicy(Option<PluginId>, Option<String>),
    NotificationPolicyUnavailable {
        plugin_id: PluginId,
        reason: String,
        disable: bool,
    },
    BindNotificationRequest {
        id: NotificationId,
        plugin_id: PluginId,
        instance_id: crate::plugins::PluginInstanceId,
    },
    ResolveNotification {
        id: NotificationId,
        decision: yinz_types::notifications::NotificationDecision,
        plugin_id: PluginId,
        instance_id: crate::plugins::PluginInstanceId,
    },
    DismissNotification(NotificationId), // u64 -> the notification's id
    AnimationTick,
    /// A context menu's hook plugin did not answer in time; show the configured items.
    ContextMenuTimedOut(ContextMenuRequestId, ClientId), // u64 -> the menu's request id
    /// The hook plugin's answer for the menu identified by the request id.
    SetContextMenu {
        request_id: ContextMenuRequestId,
        items: Vec<ContextMenuItem>,
        /// The plugin that answered, so an item's echoed context goes back to it and to nothing
        /// else. `None` when the plugin thread answered from the configuration - no plugin was
        /// involved, and configured items carry no context to echo.
        plugin_id: Option<PluginId>,
        client_id: ClientId,
    },
    /// Run a context menu item's actions against the pane its menu was opened over.
    ///
    /// Enqueued by `Screen::activate_context_menu_item` rather than run inline: a focus-changing
    /// instruction already sitting in the queue behind the click that activated the item would
    /// otherwise be processed *after* an inline focus restoration and *before* the actions - which
    /// are dispatched from a spawned thread - putting the two on either side of it.
    ActivateCommandPaletteAction {
        label: String,
        pane_id: PaneId,
        tab_id: TabId,
        action: Action,
        client_id: ClientId,
    },
    MoveCommandPalettePane {
        pane_id: PaneId,
        tab_id: TabId,
        direction: Option<Direction>,
        client_id: ClientId,
    },
    ActivateContextMenuItem {
        pane_id: PaneId,
        actions: Vec<Action>,
        client_id: ClientId,
    },
    /// Dismiss this client's context menu, if it has one.
    ///
    /// Sent from `route.rs` for a key bound to something other than writing to the pane: those
    /// actions become their own screen instructions and never reach `WriteCharacter`, where the
    /// menu otherwise gets out of the way. Without this a tab switch or a focus move leaves a menu
    /// painted over the state it was describing, still offering to act on the pane it was opened
    /// over.
    CloseContextMenu(ClientId),
    ResetAgentEscape(ClientId),
    ListClientsMetadata(Option<PathBuf>, ClientId, Option<NotificationEnd>), // Option<PathBuf> - default shell
    ListPanes {
        show_all: bool,
        response_channel: crossbeam::channel::Sender<ListPanesResponse>,
    },
    ListNotifications {
        response_channel: crossbeam::channel::Sender<Vec<NotificationInfo>>,
    },
    ListTabs {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<ListTabsResponse>,
    },
    CompactToggle {
        actor: ClientId,
        candidates: HashMap<PluginId, u64>,
        notification_end: Option<NotificationEnd>,
    },
    GetCurrentTabInfo {
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<Option<TabInfo>>,
    },
    UpdateKeybinds(ClientId, Keybinds),
    /// A config reload. Everything the screen takes from the options travels in `config`;
    /// the keybinds are separate because they go into the per-client mode info, not the screen.
    Reconfigure {
        client_id: ClientId,
        keybinds: Keybinds,
        config: ScreenConfig,
    },
    /// The session-owned application color theme changed (session-wide config only;
    /// never one client's own options). See `docs/TERMINAL_COLORS.md`.
    SetApplicationThemeConfig(yinz_config::screen_config::ApplicationThemeConfig),
    RerunCommandPane(TerminalId, Option<NotificationEnd>), // u32 - terminal pane id
    RestartAgentPane {
        pane_id: PaneId,
        prompt: Option<String>,
        session: yinz_types::agent::control::AgentRestartSession,
        originating_plugin: yinz_types::data::OriginatingPlugin,
        response:
            std::sync::mpsc::Sender<Result<yinz_types::agent::control::RestartedAgent, String>>,
    },
    RunCommandInPane(TerminalId, RunCommand, bool), // u32 - terminal pane id, bool - keep_scrollback;
    // runs a *different* command in an existing command pane
    WriteToPaneId(Vec<u8>, PaneId, Option<NotificationEnd>),
    Paste(Vec<u8>, Option<PaneId>, ClientId, Option<NotificationEnd>),
    SetPaneColor(
        PaneId,
        Option<String>,
        Option<String>,
        Option<NotificationEnd>,
    ),
    WriteKeyToPaneId(
        Option<KeyWithModifier>,
        Vec<u8>,
        bool, // is_kitty_keyboard_protocol
        PaneId,
        Option<NotificationEnd>,
    ),
    /// Text to copy, the plugin that asked, and the client it acts for.
    CopyTextToClipboard(String, PluginId, ClientId),
    BreakPanesToNewTab {
        pane_ids: Vec<PaneId>,
        default_shell: Option<TerminalAction>,
        should_change_focus_to_new_tab: bool,
        new_tab_name: Option<String>,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    },
    ListClientsToPlugin(PluginId, ClientId, Option<u64>),
    SetFloatingPanePinned(PaneId, bool),
    StackPanes(Vec<PaneId>, ClientId, Option<NotificationEnd>),
    ArrangePanes(PaneTree, Option<NotificationEnd>),
    PaneTabsAction(i8, ClientId, Option<NotificationEnd>),
    PaneTabs {
        command: yinz_types::pane_tabs::PaneTabsCommand,
        client_id: ClientId,
        response: crossbeam::channel::Sender<yinz_types::pane_tabs::PaneTabsResponse>,
    },
    OverlayTabCwd {
        id: yinz_types::pane_tabs::PaneTabsId,
        cwd: Option<PathBuf>,
        caller_cwd: Option<PathBuf>,
        caller_terminal_pane_id: Option<TerminalId>,
        caller_terminal_pane_ref: Option<String>,
    },
    PaneTabLoaded {
        id: yinz_types::pane_tabs::PaneTabsId,
        index: usize,
        generation: u64,
        result: Result<(PluginId, RunPluginOrAlias), String>,
        client_id: ClientId,
    },
    Multipane {
        operation: yinz_types::multipane::MultipaneOperation,
        client_id: ClientId,
        response: crossbeam::channel::Sender<yinz_types::multipane::MultipaneResponse>,
    },
    /// The `bool` says the placement is a user gesture made through the plugin, and so may
    /// reclaim a position the user dragged, though not a size they resized - see
    /// `OverlayPanes::change_pane_coordinates`.
    ChangeOverlayCoordinates(
        Vec<(PaneId, FloatingPaneCoordinates)>,
        bool,
        Option<NotificationEnd>,
    ),
    /// The `bool` says whether a tiled pane may be floated to take the coordinates. The user's
    /// own action may do that; a plugin moving panes may not.
    ChangeFloatingPanesCoordinates(
        Vec<(PaneId, FloatingPaneCoordinates)>,
        bool,
        Option<NotificationEnd>,
    ),
    TogglePaneBorderless(PaneId, Option<NotificationEnd>),
    SetPaneBorderless(PaneId, bool, Option<NotificationEnd>),
    AddHighlightPaneFrameColorOverride(Vec<PaneId>, Option<String>),
    /// A bell flash: the highlight colour, easing itself back out rather than waiting to be
    /// cleared. Distinct from the plugin highlight above, which stays up until something takes it
    /// down and so must not fade.
    FlashPaneFrameColor(Vec<PaneId>), // Option<String> => optional
    // message
    GroupAndUngroupPanes(Vec<PaneId>, Vec<PaneId>, bool, ClientId), // panes_to_group, panes_to_ungroup, bool -> for all clients
    HighlightAndUnhighlightPanes(Vec<PaneId>, Vec<PaneId>, ClientId), // panes_to_highlight, panes_to_unhighlight
    /// Show a client a pane and mark it, without moving that client's keyboard
    /// focus. `Option<String>` is a label drawn in place of the pane's title.
    RevealPaneWithId(PaneId, Option<String>, ClientId),
    FloatMultiplePanes(Vec<PaneId>, ClientId),
    EmbedMultiplePanes(Vec<PaneId>, ClientId),
    TogglePaneInGroup(ClientId, Option<NotificationEnd>),
    ToggleGroupMarking(ClientId, Option<NotificationEnd>),
    SetMouseSelectionSupport(PaneId, bool),
    InterceptKeyPresses(PluginId, ClientId),
    /// Drop only this plugin's intercepts. Guest commands name their acting client.
    /// Retirement can clear all clients, including those served by a shared instance.
    ClearKeyPressesIntercepts(PluginId, Option<ClientId>),
    /// Report which plugin receives each attached client's unbound keys.
    ListKeyInterceptors {
        reply: std::sync::mpsc::Sender<BTreeMap<ClientId, PluginId>>,
    },
    ReplacePaneWithExistingPane(PaneId, PaneId, bool, Option<NotificationEnd>), // bool -> suppress_replaced_pane
    AddWatcherClient(ClientId, Size),
    RemoveWatcherClient(ClientId),
    SetFollowedClient(ClientId),
    WatcherTerminalResize(ClientId, Size),
    ClearMouseHelpText(ClientId),
    UpdateAvailableLayouts {
        generation: u64,
        layouts: Vec<LayoutInfo>,
        errors: Vec<LayoutWithError>,
    },
    SetPluginRegexHighlights {
        pane_id: PaneId,
        plugin_id: PluginId,
        highlights: Vec<RegexHighlight>,
    },
    ClearPluginHighlights {
        pane_id: PaneId,
        plugin_id: PluginId,
    },
    ClearAllPluginHighlights(PluginId), // plugin_id — clears across all panes
    SubscribeToPaneRenders {
        client_id: ClientId,
        pane_ids: Vec<yinz_types::data::PaneId>,
        scrollback: Option<usize>,
        ansi: bool,
    },
    NotifyPaneClosedToSubscribers {
        pane_id: yinz_types::data::PaneId,
    },
    InvalidateAgentEventProjects,
    AgentEventProjects(u64, AgentEventProjectMemberships),
    SubscribeAgentEvents(ClientId, yinz_ipc::ipc::EventSubscription),
    SetCliEventSubscribersPresent(bool),
    /// Whether a running plugin subscribes to `PaneRenderReport`, so the screen builds and sends
    /// the per-frame report. Set by the plugin thread, which keeps the subscriptions.
    SetPluginPaneRenderReportWanted(bool),
    AgentControl(yinz_types::agent::control::AgentRequest, ClientId),
    AgentControlReply(
        yinz_types::agent::control::AgentRequest,
        std::sync::mpsc::Sender<yinz_types::agent::control::AgentResponse>,
    ),
    /// Every live agent the palette would list, as plain web DTOs.
    WebLiveAgents {
        reply: crossbeam::channel::Sender<Vec<crate::web::WebLiveAgent>>,
    },
    WebManageAgent {
        agent: crate::web::WebAgentRef,
        action: crate::web::WebManageAction,
        client: ClientId,
        deadline: Instant,
        reply: crossbeam::channel::Sender<
            Result<crate::web::WebManageResult, crate::web::WebFocusError>,
        >,
    },
    /// Focus a live agent for the first connected client, as the palette would.
    WebFocusAgent {
        agent: crate::web::WebAgentRef,
        owner: SessionName,
        peer_instance: Option<String>,
        deadline: Instant,
        reply: crossbeam::channel::Sender<Result<(), crate::web::WebFocusError>>,
    },
    ResolveAgentTab {
        placement: yinz_types::agent::control::AgentPlacement,
        invoked_with: Option<Run>,
        client_id: ClientId,
        originating_pane: Option<PaneId>,
        launch: std::sync::Arc<crate::agent_launch::LaunchGate>,
        reply: std::sync::mpsc::Sender<Result<crate::route::AgentTabPlacement, String>>,
    },
    CleanupAgentTab(
        crate::route::AgentTabPlacement,
        std::sync::mpsc::Sender<bool>,
    ),
    AgentSpawned(yinz_types::agent::SpawnedAgent),
    AgentReport(yinz_types::agent::report::AgentReport, std::time::Instant),
    RestoreWarpedAgentInput(PaneId, yinz_types::data::WarpedAgentInput),
    SetPaneAgent(PaneId, Option<AgentInfo>, Option<NotificationEnd>),
    SetPaneAgentActivity(PaneId, AgentInfo, yinz_types::agent::AgentState),
    ReconcileRestoredClaude {
        pane: PaneId,
        generation: Instant,
        expected: AgentInfo,
        input_revision: u64,
        last_hook: Option<i64>,
        state: Option<yinz_types::agent::AgentState>,
        reply: std::sync::mpsc::Sender<bool>,
    },
    AgentWorktreeResolved {
        cwd: PathBuf,
        generation: u64,
        root: Option<PathBuf>,
    },
    /// Set (or clear) the run id on a pane's existing agent record, leaving every field the
    /// agent itself reports alone. See `AgentInfo::run_id`.
    SetPaneAgentRun(PaneId, Option<String>, Option<NotificationEnd>),
    /// What a plugin wants said, and decided, when the session is about to end. Keyed by the
    /// plugin's id; see `PluginCommand::SetQuitNotice`.
    SetQuitNotice(PluginId, Option<String>, bool),
    /// Set, replace or withdraw a plugin's guard on a terminal pane. `generation` is that of the
    /// plugin's parent process, also for its workers. See `PluginCommand::SetPaneCloseGuard`.
    SetPaneCloseGuard {
        plugin_id: PluginId,
        generation: u64,
        pane_id: TerminalId,
        reason: Option<String>,
    },
    /// Drop every close guard of one plugin instance, because that instance is gone.
    DropPaneCloseGuards {
        plugin_id: PluginId,
        generation: u64,
    },
    /// Raise the quit confirmation as a modal, carrying whatever the plugins asked to have said.
    ///
    /// The one place the confirmation is built. `route.rs` sends this rather than the
    /// `LaunchPlugin` it used to build itself, because the notices live on the screen thread.
    ConfirmQuit(ClientId, Option<NotificationEnd>),
    DesktopNotificationResponse(Vec<u8>, ClientId),
    UpdateBackgroundPluginSubscriptions(PluginId, ClientId, HashSet<EventType>),
    ClearHintTextCache,
    BroadcastModeUpdate(ModeInfo, Option<ClientId>), // ModeInfo, optional specific client_id (None = all clients)
    // Pane-targeting CLI variants
    ClosePaneByRef(
        yinz_types::internal_ids::SupervisorId,
        Option<NotificationEnd>,
    ),
    FocusHostSession(ClientId, Option<NotificationEnd>),
    FocusGuestSession(ClientId, Option<NotificationEnd>),
    ToggleHostFullscreen(ClientId, Option<NotificationEnd>),
}

/// The payload of [`ScreenInstruction::ApplyLayout`].
#[derive(Debug, Clone)]
pub struct ApplyLayoutRequest {
    pub layout: TiledPaneLayout,
    pub floating_panes_layout: Vec<FloatingPaneLayout>,
    /// The terminals spawned for the new tiled panes.
    pub new_pane_pids: Vec<(TerminalId, HoldForCommand)>,
    /// The terminals spawned for the new floating panes.
    pub new_floating_pane_pids: Vec<(TerminalId, HoldForCommand)>,
    /// All adopted terminals, including those without agents.
    pub adopted_terminals: Vec<(TerminalId, RunCommand, Option<AgentInfo>)>,
    pub new_plugin_ids: crate::plugins::LayoutPlugins,
    /// The stable identifier from the `NewTab` instruction.
    pub tab_id: TabId,
    pub should_change_focus_to_new_tab: bool,
    pub client_id: ClientId,
    /// The regular completion signal.
    pub completion_tx: Option<NotificationEnd>,
    /// The terminal the layout blocks on, with its completion.
    pub blocking_terminal: Option<(TerminalId, NotificationEnd)>,
}

/// The payload of [`ScreenInstruction::AddPlugin`].
#[derive(Debug, Clone)]
pub struct AddPluginRequest {
    pub owned_tooltip: bool,
    pub should_float: Option<bool>,
    /// Whether the plugin is opened in place of another pane.
    pub should_be_in_place: bool,
    /// What becomes of the pane it is opened in place of.
    pub replaced: ReplacedPane,
    pub run_plugin_or_alias: RunPluginOrAlias,
    pub pane_title: Option<String>,
    pub tab_id: Option<TabId>,
    pub plugin_id: PluginId,
    pub pane_id_to_replace: Option<PaneId>,
    pub cwd: Option<PathBuf>,
    pub start_suppressed: bool,
    pub floating_pane_coordinates: Option<FloatingPaneCoordinates>,
    pub should_focus_plugin: Option<bool>,
    pub client_id: Option<ClientId>,
    /// The completion signal.
    pub completion_tx: Option<NotificationEnd>,
    /// The overlay placement the launcher stated outright, rather than the one derived from the
    /// plugin's own `overlay`/`modal` configuration.
    pub stated_overlay_placement: Option<OverlayPlacement>,
}

/// The payload of [`ScreenInstruction::NewTab`].
#[derive(Debug, Clone)]
pub struct NewTabRequest {
    pub cwd: Option<PathBuf>,
    pub default_shell: Option<TerminalAction>,
    pub layout: Option<TiledPaneLayout>,
    pub floating_panes_layout: Vec<FloatingPaneLayout>,
    pub tab_name: Option<String>,
    /// The tab's tiled and floating swap layouts. `None` falls back to
    /// `Screen::default_layout`'s swap layouts.
    pub swap_layouts: (
        Option<Vec<SwapTiledLayout>>,
        Option<Vec<SwapFloatingLayout>>,
    ),
    pub initial_panes: Option<Vec<CommandOrPlugin>>,
    pub block_on_first_terminal: bool,
    pub should_change_focus_to_new_tab: bool,
    pub client_id: ClientId,
    /// The completion signal.
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`ScreenInstruction::NewPane`].
#[derive(Debug, Clone)]
pub struct NewPaneRequest {
    pub pane_id: PaneId,
    pub initial_pane_title: Option<InitialTitle>,
    pub hold_for_command: HoldForCommand,
    /// What the pane was invoked with.
    pub invoked_with: Option<Run>,
    pub new_pane_placement: NewPanePlacement,
    pub start_suppressed: bool,
    pub client_or_tab_index: ClientTabIndexOrPaneId,
    /// The completion signal.
    pub completion_tx: Option<NotificationEnd>,
    pub set_blocking: bool,
}

/// The payload of [`ScreenInstruction::LaunchPlugin`].
#[derive(Debug, Clone)]
pub struct LaunchPluginRequest {
    pub run_plugin: RunPluginOrAlias,
    pub should_float: bool,
    pub should_open_in_place: bool,
    pub close_replaced_pane: bool,
    /// The pane to replace when the plugin opens in place.
    pub pane_id_to_replace: Option<PaneId>,
    pub skip_cache: bool,
    pub cwd: Option<PathBuf>,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
    pub explicit_tab_id: Option<TabId>,
    pub no_focus: bool,
    /// Stated by the launcher rather than derived from the plugin's own configuration.
    pub overlay_placement: Option<OverlayPlacement>,
}

/// The payload of [`ScreenInstruction::LaunchOrFocusPlugin`].
#[derive(Debug, Clone)]
pub struct LaunchOrFocusPluginRequest {
    pub run_plugin: RunPluginOrAlias,
    pub should_float: bool,
    pub move_to_focused_tab: bool,
    pub should_open_in_place: bool,
    pub close_replaced_pane: bool,
    /// The pane to replace when the plugin opens in place.
    pub pane_id_to_replace: Option<PaneId>,
    pub skip_cache: bool,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
    pub explicit_tab_id: Option<TabId>,
}

/// The payload of [`ScreenInstruction::NewTiledPluginPane`].
#[derive(Debug, Clone)]
pub struct NewTiledPluginPaneRequest {
    pub run_plugin: RunPluginOrAlias,
    /// An optional pane title.
    pub pane_title: Option<String>,
    pub skip_cache: bool,
    /// An optional cwd.
    pub cwd: Option<PathBuf>,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
    pub explicit_tab_id: Option<TabId>,
    pub no_focus: bool,
}

/// The payload of [`ScreenInstruction::NewFloatingPluginPane`].
#[derive(Debug, Clone)]
pub struct NewFloatingPluginPaneRequest {
    pub run_plugin: RunPluginOrAlias,
    /// An optional pane title.
    pub pane_title: Option<String>,
    pub skip_cache: bool,
    /// An optional cwd.
    pub cwd: Option<PathBuf>,
    /// Floating or overlay, carried whole so a modal's kind survives the trip.
    pub placement: NewPanePlacement,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
    pub explicit_tab_id: Option<TabId>,
    pub no_focus: bool,
}

/// The payload of [`ScreenInstruction::NewInPlacePluginPane`].
#[derive(Debug, Clone)]
pub struct NewInPlacePluginPaneRequest {
    pub run_plugin: RunPluginOrAlias,
    /// An optional pane title.
    pub pane_title: Option<String>,
    pub pane_id_to_replace: PaneId,
    pub skip_cache: bool,
    pub close_replaced_pane: bool,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
    pub explicit_tab_id: Option<TabId>,
    pub no_focus: bool,
}

/// The payload of [`ScreenInstruction::ReplacePane`].
#[derive(Debug, Clone)]
pub struct ReplacePaneRequest {
    pub new_pane_id: PaneId,
    pub hold_for_command: HoldForCommand,
    pub pane_title: Option<InitialTitle>,
    pub invoked_with: Option<Run>,
    pub replaced: ReplacedPane,
    pub client_id_tab_index_or_pane_id: ClientTabIndexOrPaneId,
    /// The completion signal.
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`ScreenInstruction::OverrideLayout`].
#[derive(Debug, Clone)]
pub struct OverrideLayoutRequest {
    /// The cwd, which applies to all tabs.
    pub cwd: Option<PathBuf>,
    /// The default shell, which applies to all tabs.
    pub default_shell: Option<TerminalAction>,
    /// The layouts for each tab to override.
    pub tab_layouts: Vec<TabLayoutInfo>,
    pub retain_existing_terminal_panes: bool,
    pub retain_existing_plugin_panes: bool,
    pub apply_only_to_focused_tab: bool,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`ScreenInstruction::OverrideLayoutComplete`].
#[derive(Debug, Clone)]
pub struct OverrideLayoutCompleteRequest {
    /// The results for each tab.
    pub tab_results: Vec<TabOverrideResult>,
    /// The tabs whose terminals could not be spawned.
    pub failed_tabs: Vec<TabId>,
    pub tab_cleanup: OverrideTabCleanup,
    pub retain_existing_terminal_panes: bool,
    pub retain_existing_plugin_panes: bool,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`ScreenInstruction::DumpScreen`].
#[derive(Debug, Clone)]
pub struct DumpScreenRequest {
    pub file: Option<String>,
    pub client_id: ClientId,
    pub full: bool,
    pub pane_id: Option<PaneId>,
    pub completion_tx: Option<NotificationEnd>,
    /// The CLI client whose STDOUT receives the output.
    pub cli_client_id: Option<ClientId>,
    /// Whether the dump preserves ANSI styling.
    pub ansi: bool,
}

pub type InitialTitle = String;

pub type HoldForCommand = Option<RunCommand>;

/// Tabs owned by an asynchronous layout override's commit and rollback.
#[derive(Debug, Clone, Default)]
pub struct OverrideTabCleanup {
    /// The tabs observed at dispatch. A numeric ID can be reused while plugins load.
    pub lifetimes: HashMap<TabId, std::sync::Weak<()>>,
    pub surplus: Vec<TabId>,
    pub reserved: Vec<TabId>,
}

/// Result of overriding a single tab's layout
#[derive(Debug, Clone)]
pub struct TabOverrideResult {
    pub tab_index: TabId,
    pub tab_name: Option<String>,
    pub tiled_layout: TiledPaneLayout,
    pub floating_layouts: Vec<FloatingPaneLayout>,
    pub swap_tiled_layouts: Option<Vec<SwapTiledLayout>>,
    pub swap_floating_layouts: Option<Vec<SwapFloatingLayout>>,
    pub new_terminal_pids: Vec<(TerminalId, HoldForCommand)>,
    pub new_floating_pane_pids: Vec<(TerminalId, HoldForCommand)>,
    pub plugin_ids: HashMap<RunPluginOrAlias, Vec<PluginId>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestModalOutcome {
    Zoom,
    Descend,
}

/// What to tell a toast's own plugin when somebody clicks it, and which plugin to tell.
///
/// Focusing the toast's `pane_id` says *where* the click meant; this says *what*. A plugin cannot
/// otherwise tell a click on its toast from any other route into its pane, and the two mean
/// different things - see `handle_pane_notification_click`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationClick {
    pub plugin_id: PluginId,
    /// The client whose instance raised the toast - the key it is stored under in the plugin map,
    /// not whoever is acting on it now. A per-client plugin has an instance per client and only
    /// this one knows what the toast was about, so the click has to be able to name it however
    /// long the toast stands and whoever ends up clicking it.
    pub client_id: ClientId,
    pub message: String,
    pub payload: String,
}
