//! Definition of the actions that can be bound to keys.
use crate::internal_ids::SessionName;

pub use super::command::{OpenFilePayload, RunCommandAction};
use super::layout::{
    FloatingPaneLayout, LayoutConstraint, RunPluginOrAlias, SwapFloatingLayout, SwapTiledLayout,
    TabLayoutInfo, TiledPaneLayout,
};
use crate::data::InputMode;
use crate::data::{
    CommandOrPlugin, LayoutInfo, NewPanePlacement, OriginatingPlugin, PaneId, UnblockCondition,
    WarpPlacement, WarpedPane, WarpedTab,
};
use crate::geometry::FloatingPaneCoordinates;
use crate::input::options::{OnForceClose, PaneFrameStyle};
use crate::internal_ids::TabId;
use crate::internal_ids::TabNumber;
use crate::keys::KeyWithModifier;
use crate::mouse::MouseEvent;
use crate::{
    agent::AgentInfo,
    geometry::{Direction, Resize},
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;

use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::position::Position;

/// Check every requested pane before starting any of the programs in this layout.
pub fn validate_initial_panes(
    layout: &TiledPaneLayout,
    initial_panes: &[CommandOrPlugin],
) -> Result<(), &'static str> {
    if initial_panes.is_empty() {
        return Ok(());
    }
    let slots = layout
        .extract_run_instructions()
        .into_iter()
        .filter(|slot| matches!(slot, None | Some(super::layout::Run::Cwd(_))))
        .count();
    match initial_panes.get(slots) {
        None => Ok(()),
        Some(CommandOrPlugin::Plugin(_)) => Err("the layout has no empty pane for the plugin"),
        Some(CommandOrPlugin::File(_)) => Err("the layout has no empty pane for the file"),
        Some(CommandOrPlugin::Command(_)) => Err("the layout has no empty pane for the command"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum ResizeDirection {
    Left,
    Right,
    Up,
    Down,
    Increase,
    Decrease,
}

impl FromStr for ResizeDirection {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Left" | "left" => Ok(ResizeDirection::Left),
            "Right" | "right" => Ok(ResizeDirection::Right),
            "Up" | "up" => Ok(ResizeDirection::Up),
            "Down" | "down" => Ok(ResizeDirection::Down),
            "Increase" | "increase" | "+" => Ok(ResizeDirection::Increase),
            "Decrease" | "decrease" | "-" => Ok(ResizeDirection::Decrease),
            _ => Err(format!(
                "Failed to parse ResizeDirection. Unknown ResizeDirection: {}",
                s
            )),
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, Default)]
pub enum SearchDirection {
    #[default]
    Down,
    Up,
}

impl FromStr for SearchDirection {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Down" | "down" => Ok(SearchDirection::Down),
            "Up" | "up" => Ok(SearchDirection::Up),
            _ => Err(format!(
                "Failed to parse SearchDirection. Unknown SearchDirection: {}",
                s
            )),
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, Default)]
pub enum SearchOption {
    #[default]
    CaseSensitivity,
    WholeWord,
    Wrap,
}

impl FromStr for SearchOption {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "CaseSensitivity" | "casesensitivity" | "Casesensitivity" => {
                Ok(SearchOption::CaseSensitivity)
            },
            "WholeWord" | "wholeword" | "Wholeword" => Ok(SearchOption::WholeWord),
            "Wrap" | "wrap" => Ok(SearchOption::Wrap),
            _ => Err(format!(
                "Failed to parse SearchOption. Unknown SearchOption: {}",
                s
            )),
        }
    }
}

/// The layout reference of an [`Action::OverrideLayout`] whose layout could not be loaded, with
/// the settings that a loaded layout takes into its tabs.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct UnresolvedLayout {
    /// Local lookup directory at parse time. Never send host paths to plugins.
    #[serde(skip)]
    pub layout_dir: Option<PathBuf>,
    /// The reference as the configuration names it.
    pub layout: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

/// Where a loaded [`Action::OverrideLayout`] came from, so that its binding can be written again.
/// The tabs do not say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutSource {
    /// What the action would hold as its `unresolved_layout` had the load failed.
    pub reference: UnresolvedLayout,
    /// The configuration names no layout, so `reference` holds the default one.
    pub is_default: bool,
}

// As these actions are bound to the default config, please
// do take care when refactoring - or renaming.
// They might need to be adjusted in the default config
// as well `../../assets/config/default.yaml`
/// Actions that can be bound to keys.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    strum_macros::Display,
    strum_macros::EnumString,
    strum_macros::EnumIter,
    strum_macros::EnumDiscriminants,
    Default,
)]
#[strum(ascii_case_insensitive)]
#[strum_discriminants(name(ActionKind))]
#[strum_discriminants(derive(strum_macros::EnumIter))]
pub enum Action {
    /// Quit Yinz.
    Quit,
    /// Write to the terminal.
    Write {
        key_with_modifier: Option<KeyWithModifier>,
        bytes: Vec<u8>,
        is_kitty_keyboard_protocol: bool,
    },
    /// Write Characters to the terminal.
    WriteChars {
        chars: String,
    },
    /// Write to a specific pane by ID.
    WriteToPaneId {
        /// For CLI send-keys, the key represented by the Kitty bytes. Raw writes omit it.
        #[serde(skip)]
        key_with_modifier: Option<KeyWithModifier>,
        bytes: Vec<u8>,
        pane_id: PaneId,
    },
    /// Write Characters to a specific pane by ID.
    WriteCharsToPaneId {
        chars: String,
        pane_id: PaneId,
    },
    /// Paste text using bracketed paste mode, optionally to a specific pane.
    Paste {
        chars: String,
        pane_id: Option<PaneId>,
    },
    /// Switch to the specified input mode.
    SwitchToMode {
        input_mode: InputMode,
    },
    /// Switch all connected clients to the specified input mode.
    SwitchModeForAllClients {
        input_mode: InputMode,
    },
    /// Shrink/enlarge focused pane at specified border
    Resize {
        resize: Resize,
        direction: Option<Direction>,
    },
    /// Switch focus to next pane in specified direction.
    FocusNextPane,
    FocusPreviousPane,
    /// Switch focus to the last focused pane.
    FocusLastPane,
    FocusPaneTabs,
    PreviousPaneTab,
    NextPaneTab,

    /// Move the focus pane in specified direction.
    SwitchFocus,
    MoveFocus {
        direction: Direction,
    },
    /// Tries to move the focus pane in specified direction.
    /// If there is no pane in the direction, move to previous/next Tab.
    MoveFocusOrTab {
        direction: Direction,
    },
    MovePane {
        direction: Option<Direction>,
    },
    MovePaneBackwards,
    /// Clear all buffers of a current screen
    ClearScreen,
    /// Dumps the screen to a file or STDOUT
    DumpScreen {
        file_path: Option<String>,
        include_scrollback: bool,
        pane_id: Option<PaneId>,
        ansi: bool,
    },
    /// Dumps
    DumpLayout,
    /// Save the current session state to disk
    SaveSession,
    EditScrollback {
        ansi: bool,
    },
    /// Scroll up in focus pane.
    ScrollUp,
    /// Scroll up at point
    ScrollUpAt {
        position: Position,
    },
    /// Scroll down in focus pane.
    ScrollDown,
    /// Scroll down at point
    ScrollDownAt {
        position: Position,
    },
    /// Scroll down to bottom in focus pane.
    ScrollToBottom,
    /// Scroll up to top in focus pane.
    ScrollToTop,
    /// Scroll the focused pane so the previous shell prompt (OSC 133) is at the top.
    ScrollToPreviousPrompt,
    /// Scroll the focused pane so the next shell prompt (OSC 133) is at the top.
    ScrollToNextPrompt,
    /// Select the OSC 133 command (and its output) at the top of the focused pane's viewport.
    SelectCommandAtScrollPosition,
    /// Copy the output of the last completed OSC 133 command in the focused pane.
    CopyLastCommandOutput,
    /// Extend the active text selection in the focused pane.
    MoveTextSelection {
        direction: Direction,
    },
    /// Swap the anchor and the moving end of the active text selection, so that subsequent
    /// `MoveTextSelection`s move what used to be the anchor.
    SwapTextSelectionEnds,
    /// Move this client's view of the focused pane by half of what it shows, when another
    /// client's text size makes the pane's grid larger than this client can see at once. The
    /// view stays there until `FollowPaneCursor`.
    PanPane {
        direction: Direction,
    },
    /// Let this client's view of the focused pane follow the cursor again.
    FollowPaneCursor,
    /// Move the selection in the notification browser (`Notifications` mode). Only `Up` and
    /// `Down` move it; `Left` and `Right` are accepted and do nothing.
    MoveNotificationSelection {
        direction: Direction,
    },
    /// Activate the notification selected in the browser exactly as clicking its toast would, and
    /// leave `Notifications` mode.
    ActivateNotification,
    /// Consume the newest pending notification and leave the notification browser. Focus its
    /// source pane or invoke its plugin callback, even after toast expiry; dismiss a live
    /// informational toast. Repeated activations work backwards through eligible history.
    ActivateLastNotification,
    /// Focus the pane that was active before the latest focus-changing notification activation.
    ReturnFromNotification,
    /// Show or hide the full, unelided text of the notification selected in the browser.
    ToggleNotificationDetail,
    /// Scroll up one page in focus pane.
    PageScrollUp,
    /// Scroll down one page in focus pane.
    PageScrollDown,
    /// Scroll up half page in focus pane.
    HalfPageScrollUp,
    /// Scroll down half page in focus pane.
    HalfPageScrollDown,
    /// Toggle between fullscreen focus pane and normal layout.
    ToggleFocusFullscreen,
    ToggleFocusNoUiFullscreen,
    /// Toggle frames around panes in the UI
    TogglePaneFrames,
    /// Toggle the client-local command palette prototype.
    ToggleCommandPalette,
    OpenAgents,
    /// Open the command palette at the session list.
    OpenSessions,
    /// Run a macro of the configuration. The command palette asks for arguments that `args`
    /// leaves out.
    RunMacro {
        name: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        args: BTreeMap<String, String>,
    },
    SetPaneFrameStyle(PaneFrameStyle),
    /// Toggle between sending text commands to all panes on the current tab and normal mode.
    ToggleActiveSyncTab,
    /// Open a new pane in the specified direction (relative to focus).
    /// If no direction is specified, will try to use the biggest available space.
    NewPane {
        direction: Option<Direction>,
        pane_name: Option<String>,
        start_suppressed: bool,
    },
    /// Returns: Created pane ID (format: terminal_<id>)
    NewBlockingPane {
        placement: NewPanePlacement,
        pane_name: Option<String>,
        command: Option<RunCommandAction>,
        unblock_condition: Option<UnblockCondition>,
        near_current_pane: bool,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Open the file in a new pane using the default editor
    /// Returns: Created pane ID (format: terminal_<id>)
    EditFile {
        payload: OpenFilePayload,
        direction: Option<Direction>,
        floating: bool,
        in_place: bool,
        close_replaced_pane: bool,
        start_suppressed: bool,
        /// Where the editor pane goes when `floating` is set. See `NewFloatingPane::placement`.
        placement: NewPanePlacement,
        near_current_pane: bool,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Open a new floating pane
    /// Returns: Created pane ID (format: terminal_<id> or plugin_<id>)
    NewFloatingPane {
        command: Option<RunCommandAction>,
        pane_name: Option<String>,
        /// Where on the surface: `Floating` for the tab's floating layer, `Overlay` for the
        /// session surface above the tab's own panes. Carried whole rather than as coordinates
        /// with a flag on them, so a modal's *kind* survives the trip to the server.
        placement: NewPanePlacement,
        near_current_pane: bool,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Open a new tiled (embedded, non-floating) pane
    /// Returns: Created pane ID (format: terminal_<id> or plugin_<id>)
    NewTiledPane {
        direction: Option<Direction>,
        command: Option<RunCommandAction>,
        pane_name: Option<String>,
        near_current_pane: bool,
        no_focus: bool,
        borderless: Option<bool>,
        tab_id: Option<TabId>,
    },
    /// Open a new pane in place of the focused one, suppressing it instead
    /// Returns: Created pane ID (format: terminal_<id> or plugin_<id>)
    NewInPlacePane {
        command: Option<RunCommandAction>,
        pane_name: Option<String>,
        near_current_pane: bool,
        no_focus: bool,
        pane_id_to_replace: Option<PaneId>,
        close_replaced_pane: bool,
        tab_id: Option<TabId>,
    },
    /// Returns: Created pane ID (format: terminal_<id> or plugin_<id>)
    NewStackedPane {
        command: Option<RunCommandAction>,
        pane_name: Option<String>,
        near_current_pane: bool,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Embed focused pane in tab if floating or float focused pane if embedded
    TogglePaneEmbedOrFloating,
    /// Toggle the visibility of all floating panes (if any) in the current Tab
    ToggleFloatingPanes,
    /// Show all floating panes in the specified tab (or active tab if tab_id is None)
    ShowFloatingPanes {
        tab_id: Option<TabId>,
    },
    /// Hide all floating panes in the specified tab (or active tab if tab_id is None)
    HideFloatingPanes {
        tab_id: Option<TabId>,
    },
    /// Check if floating panes are visible in the specified tab (or active tab if tab_id is None)
    AreFloatingPanesVisible {
        tab_id: Option<TabId>,
    },
    /// Close the focus pane.
    CloseFocus,
    PaneNameInput {
        input: Vec<u8>,
    },
    UndoRenamePane,
    /// Create a new tab, optionally with a specified tab layout.
    NewTab {
        /// Explicit KDL layout reference, retained when saving keybindings. With no
        /// `tiled_layout`, the layout could not be loaded and the action is refused when it runs.
        #[serde(default)]
        layout_source: Option<PathBuf>,
        /// Local lookup directory for a failed named layout.
        #[serde(skip)]
        unresolved_layout_dir: Option<PathBuf>,
        tiled_layout: Option<TiledPaneLayout>,
        floating_layouts: Vec<FloatingPaneLayout>,
        swap_tiled_layouts: Option<Vec<SwapTiledLayout>>,
        swap_floating_layouts: Option<Vec<SwapFloatingLayout>>,
        tab_name: Option<String>,
        should_change_focus_to_new_tab: bool,
        cwd: Option<PathBuf>,
        initial_panes: Option<Vec<CommandOrPlugin>>,
        first_pane_unblock_condition: Option<UnblockCondition>,
    },
    /// Create and focus a group with a fresh tab.
    NewTabGroup,
    /// CLI creation with an optional stored name.
    NewNamedTabGroup {
        name: Option<String>,
    },
    GoToTabGroupName {
        name: String,
        create: bool,
    },
    RenameCurrentTabGroup {
        name: String,
    },
    CloseCurrentTabGroup,
    ListTabGroups {
        output_json: bool,
    },
    CurrentTabGroupInfo {
        output_json: bool,
    },

    GoToNextTabGroup,
    MovePaneToNextTabGroup,
    MovePaneToPreviousTabGroup,
    GoToPreviousTabGroup,
    GoToTabInGroup {
        index: TabNumber,
    },
    SwitchTabGroup {
        id: u32,
    },
    RenameTabGroup {
        id: u32,
        name: String,
    },
    CloseTabGroup {
        id: u32,
    },
    /// Do nothing.
    #[default]
    NoOp,
    /// Go to the next tab.
    GoToNextTab,
    /// Go to the previous tab.
    GoToPreviousTab,
    /// Close the current tab.
    CloseTab,
    GoToTab {
        index: TabNumber,
    },
    GoToTabName {
        name: String,
        create: bool,
    },
    ToggleTab,
    TabNameInput {
        input: Vec<u8>,
    },
    UndoRenameTab,
    MoveTab {
        direction: Direction,
    },
    /// Run specified command in new pane.
    Run {
        command: RunCommandAction,
        near_current_pane: bool,
        no_focus: bool,
    },
    /// Set pane default foreground/background color
    SetPaneColor {
        pane_id: PaneId,
        fg: Option<String>,
        bg: Option<String>,
    },
    /// Set what agent runs in a pane and what it is doing; `None` clears the record
    SetPaneAgent {
        pane_id: PaneId,
        agent: Option<AgentInfo>,
    },
    /// One event from a coding agent's own hooks, on its way to the plugins that subscribed to
    /// `agent_event` and to `yinz events`. Sent beside `SetPaneAgent` by `agent-report
    /// --hook-json`, and alone when the event says nothing about the state.
    AgentEvent(crate::agent::AgentEvent),
    /// Detach session and exit
    Detach,
    /// Switch the host-terminal theme mode to dark (uses configured `theme_dark`).
    SetDarkTheme,
    /// Switch the host-terminal theme mode to light (uses configured `theme_light`).
    SetLightTheme,
    /// Toggle between dark and light host-terminal theme modes.
    ToggleTheme,
    /// Switch to a different session
    SwitchSession {
        name: SessionName,
        tab_position: Option<TabNumber>,
        #[cfg_attr(feature = "schema", schemars(with = "Option<(u32, bool)>"))]
        #[serde(default, with = "crate::pane_id::legacy_tuple")]
        pane_id: Option<PaneId>,
        layout: Option<LayoutInfo>,
        cwd: Option<PathBuf>,
    },
    /// Move a pane, running process and all, to another session.
    ///
    /// Handled by the session the pane is *leaving*: it releases the pane's
    /// pty-host supervisor without killing it and sends the other session an
    /// `AdoptPane`.
    WarpPane {
        /// `None` means whichever pane is focused.
        pane_id: Option<PaneId>,
        to_session: SessionName,
        placement: WarpPlacement,
    },
    /// Take a pane over, from a session warping it here or from a supervisor that
    /// outlived its server.
    ///
    /// Handled by the session the pane is *arriving in*, and sent by three
    /// different callers: a warp's source, `yinz pty-host adopt`, and a warp
    /// rolling itself back.
    AdoptPane {
        payload: Box<WarpedPane>,
        placement: WarpPlacement,
    },
    /// Move a whole tab, arrangement and running processes and all, to another
    /// session.
    ///
    /// The tab analogue of `WarpPane`, and handled the same way: by the session
    /// the tab is *leaving*, which releases every supervisor in it and sends the
    /// other session an `AdoptTab`.
    WarpTab {
        /// `None` means whichever tab is focused. This is a tab *id* rather than
        /// a position, matching `Screen::tabs`.
        tab_id: Option<TabId>,
        to_session: SessionName,
    },
    /// Take a whole tab over from a session warping it here.
    ///
    /// Handled by the session the tab is *arriving in*. There is no placement to
    /// choose: a tab arrives as a tab.
    AdoptTab {
        payload: Box<WarpedTab>,
    },
    /// Ask another session to send us one of its tabs.
    ///
    /// Handled by the session the tab is *arriving in*, which turns straight
    /// around and sends the source a `WarpTab` naming itself — so every check,
    /// the release and the rollback happen on the side that owns the tab. There
    /// is no `AdoptPane` equivalent of this because the pane feature only offers
    /// the pull to plugins, which can name their own session; a CLI client
    /// cannot, so it needs the receiving server to do it.
    WarpTabFrom {
        from_session: SessionName,
        tab_id: TabId,
    },
    /// Returns: Plugin pane ID (format: plugin_<id>) when creating or focusing plugin
    LaunchOrFocusPlugin {
        plugin: RunPluginOrAlias,
        should_float: bool,
        move_to_focused_tab: bool,
        should_open_in_place: bool,
        close_replaced_pane: bool,
        skip_cache: bool,
        tab_id: Option<TabId>,
    },
    /// Returns: Plugin pane ID (format: plugin_<id>)
    LaunchPlugin {
        plugin: RunPluginOrAlias,
        should_float: bool,
        should_open_in_place: bool,
        close_replaced_pane: bool,
        skip_cache: bool,
        cwd: Option<PathBuf>,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    MouseEvent {
        event: MouseEvent,
    },
    Copy,
    /// Confirm a prompt
    Confirm,
    /// Deny a prompt
    Deny,
    /// Confirm an action that invokes a prompt automatically
    SkipConfirm {
        action: Box<Action>,
    },
    /// Search for String
    SearchInput {
        input: Vec<u8>,
    },
    /// Search for something
    Search {
        direction: SearchDirection,
    },
    /// Toggle case sensitivity of search
    SearchToggleOption {
        option: SearchOption,
    },
    ToggleMouseMode,
    PreviousSwapLayout,
    NextSwapLayout,
    /// Override the layout of the active tab
    OverrideLayout {
        tabs: Vec<TabLayoutInfo>,
        retain_existing_terminal_panes: bool,
        retain_existing_plugin_panes: bool,
        apply_only_to_active_tab: bool,
        /// Set only when the layout could not be loaded. The action is refused when it runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unresolved_layout: Option<UnresolvedLayout>,
        /// Set only when the configuration loaded the layout. Plugins and clients never receive
        /// it.
        #[serde(skip)]
        layout_source: Option<LayoutSource>,
    },
    /// Query all tab names
    QueryTabNames,
    /// Open a new tiled (embedded, non-floating) plugin pane
    /// Returns: Created pane ID (format: plugin_<id>)
    NewTiledPluginPane {
        plugin: RunPluginOrAlias,
        pane_name: Option<String>,
        skip_cache: bool,
        cwd: Option<PathBuf>,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Returns: Created pane ID (format: plugin_<id>)
    NewFloatingPluginPane {
        plugin: RunPluginOrAlias,
        pane_name: Option<String>,
        skip_cache: bool,
        cwd: Option<PathBuf>,
        /// See `NewFloatingPane::placement`.
        placement: NewPanePlacement,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    /// Returns: Created pane ID (format: plugin_<id>)
    NewInPlacePluginPane {
        /// Explicit CLI target. Protocol v1 plugins replace their own pane.
        #[serde(skip)]
        pane_id_to_replace: Option<PaneId>,
        plugin: RunPluginOrAlias,
        pane_name: Option<String>,
        skip_cache: bool,
        close_replaced_pane: bool,
        no_focus: bool,
        tab_id: Option<TabId>,
    },
    StartOrReloadPlugin {
        plugin: RunPluginOrAlias,
    },
    CloseTerminalPane {
        pane_id: crate::internal_ids::TerminalId,
    },
    ClosePluginPane {
        pane_id: crate::internal_ids::PluginId,
    },
    FocusTerminalPaneWithId {
        pane_id: crate::internal_ids::TerminalId,
        should_float_if_hidden: bool,
        should_be_in_place_if_hidden: bool,
    },
    FocusPluginPaneWithId {
        pane_id: crate::internal_ids::PluginId,
        should_float_if_hidden: bool,
        should_be_in_place_if_hidden: bool,
    },
    RenameTerminalPane {
        pane_id: crate::internal_ids::TerminalId,
        name: Vec<u8>,
    },
    RenamePluginPane {
        pane_id: crate::internal_ids::PluginId,
        name: Vec<u8>,
    },
    RenameTab {
        tab_index: TabNumber,
        name: Vec<u8>,
    },
    GoToTabById {
        id: TabId,
    },
    CloseTabById {
        id: TabId,
    },
    RenameTabById {
        id: TabId,
        name: String,
    },
    BreakPane,
    BreakPaneRight,
    BreakPaneLeft,
    FocusHostSession,
    FocusGuestSession,
    ToggleHostFullscreen,
    RenameSession {
        name: SessionName,
    },
    /// Apply a KDL config fragment to every attached client's running configuration, and
    /// optionally persist it. What `PluginCommand::Reconfigure` does for a plugin, for a shell.
    Reconfigure {
        config: String,
        write_to_disk: bool,
    },
    /// Show a self-dismissing notification in the configured screen corner
    Notify(String),
    CliPipe {
        #[serde(default)]
        focus_plugin: bool,
        pipe_id: String,
        name: Option<String>,
        payload: Option<String>,
        args: Option<BTreeMap<String, String>>,
        plugin: Option<String>,
        configuration: Option<BTreeMap<String, String>>,
        launch_new: bool,
        skip_cache: bool,
        floating: Option<bool>,
        in_place: Option<bool>,
        cwd: Option<PathBuf>,
        pane_title: Option<String>,
    },
    KeybindPipe {
        name: Option<String>,
        payload: Option<String>,
        args: Option<BTreeMap<String, String>>,
        plugin: Option<String>,
        plugin_id: Option<crate::internal_ids::PluginId>, // supercedes plugin if present
        configuration: Option<BTreeMap<String, String>>,
        launch_new: bool,
        skip_cache: bool,
        floating: Option<bool>,
        in_place: Option<bool>,
        cwd: Option<PathBuf>,
        pane_title: Option<String>,
    },
    ListClients,
    ListPanes {
        show_tab: bool,
        show_command: bool,
        show_state: bool,
        show_geometry: bool,
        show_all: bool,
        output_json: bool,
        /// Answer without looking up pane commands and directories, whatever the other flags ask
        /// for. The lookup can run a configured hook for every pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        omit_commands: bool,
    },
    ListTabs {
        show_state: bool,
        show_dimensions: bool,
        show_panes: bool,
        show_layout: bool,
        show_all: bool,
        output_json: bool,
    },
    CurrentTabInfo {
        output_json: bool,
    },
    TogglePanePinned,
    StackPanes {
        pane_ids: Vec<PaneId>,
    },
    ChangeFloatingPaneCoordinates {
        pane_id: PaneId,
        coordinates: FloatingPaneCoordinates,
    },
    TogglePaneBorderless {
        pane_id: PaneId,
    },
    SetPaneBorderless {
        pane_id: PaneId,
        borderless: bool,
    },
    TogglePaneInGroup,
    ToggleGroupMarking,
    // Pane-targeting CLI-only variants
    ScrollUpByPaneId {
        pane_id: PaneId,
    },
    ScrollDownByPaneId {
        pane_id: PaneId,
    },
    ScrollToTopByPaneId {
        pane_id: PaneId,
    },
    ScrollToBottomByPaneId {
        pane_id: PaneId,
    },
    PageScrollUpByPaneId {
        pane_id: PaneId,
    },
    PageScrollDownByPaneId {
        pane_id: PaneId,
    },
    HalfPageScrollUpByPaneId {
        pane_id: PaneId,
    },
    HalfPageScrollDownByPaneId {
        pane_id: PaneId,
    },
    ResizeByPaneId {
        pane_id: PaneId,
        resize: Resize,
        direction: Option<Direction>,
    },
    MovePaneByPaneId {
        pane_id: PaneId,
        direction: Option<Direction>,
    },
    MovePaneBackwardsByPaneId {
        pane_id: PaneId,
    },
    ClearScreenByPaneId {
        pane_id: PaneId,
    },
    EditScrollbackByPaneId {
        pane_id: PaneId,
        ansi: bool,
    },
    ToggleFocusFullscreenByPaneId {
        pane_id: PaneId,
    },
    ToggleFocusNoUiFullscreenByPaneId {
        pane_id: PaneId,
    },
    TogglePaneEmbedOrFloatingByPaneId {
        pane_id: PaneId,
    },
    ClosePaneByRef {
        pane_ref: crate::internal_ids::SupervisorId,
    },
    CloseFocusByPaneId {
        pane_id: PaneId,
    },
    RenamePaneByPaneId {
        pane_id: Option<PaneId>,
        name: Vec<u8>,
    },
    UndoRenamePaneByPaneId {
        pane_id: PaneId,
    },
    TogglePanePinnedByPaneId {
        pane_id: PaneId,
    },
    FocusPaneByPaneId {
        pane_id: PaneId,
    },
    // Tab-targeting CLI-only variants
    UndoRenameTabByTabId {
        id: TabId,
    },
    ToggleActiveSyncTabByTabId {
        id: TabId,
    },
    ToggleFloatingPanesByTabId {
        id: TabId,
    },
    PreviousSwapLayoutByTabId {
        id: TabId,
    },
    NextSwapLayoutByTabId {
        id: TabId,
    },
    MoveTabByTabId {
        id: TabId,
        direction: Direction,
    },
}

// Recursive plugin commands can keep an Action on the stack at each level.
// Larger test stacks can hide regressions in debug builds. Keep this budget
// independent of stack size and box large, infrequent payloads.
const _: () = assert!(
    size_of::<Action>() <= 1024,
    "recursive actions exceed the inline size budget",
);

/// Both `warp-pane` and `pty-host adopt` spell placement the same way: two
/// mutually exclusive flags over a new-tab default. clap enforces the exclusion,
/// so this only has to pick.
pub fn warp_placement(focused_tab: bool, floating: bool) -> WarpPlacement {
    if floating {
        WarpPlacement::Floating
    } else if focused_tab {
        WarpPlacement::FocusedTab
    } else {
        WarpPlacement::NewTab
    }
}

/// What one agent hook event asks the session to do: set the pane's record, and hand the
/// event itself to the plugins.
///
/// Both, from the one process a hook may spend. A record is deliberately smaller than an event
/// — the agent's own final message on a `Stop`, the prompt behind it on a `UserPromptSubmit`,
/// the permission mode on every one of them, none of which belong on a manifest broadcast to
/// every plugin on every pane update — so the event goes out beside it, whole up to
/// `agent::HOOK_BROADCAST_MAX_BYTES` and pruned above that, and whoever wants more than a
/// record holds reads it there.
/// What `yinz action agent-report --hook-json` does with one event: set the pane's record
/// where the event says something about the state, and send the event itself, typed, to the
/// plugins that subscribed to it. `json` is the event exactly as it arrived.
pub fn hook_report_actions(
    kind: &str,
    pane_id: PaneId,
    event: &crate::agent::hook_model::AgentHook,
    json: String,
) -> Vec<Action> {
    let mut actions = Vec::with_capacity(2);
    match crate::agent::hook_outcome(kind, event) {
        crate::agent::HookOutcome::Ended => actions.push(Action::SetPaneAgent {
            pane_id,
            agent: None,
        }),
        crate::agent::HookOutcome::Reported(agent) => actions.push(Action::SetPaneAgent {
            pane_id,
            agent: Some(agent),
        }),
        // Nothing to report leaves the record as it was — but the event still goes out,
        // because "says nothing about the state" is not "says nothing".
        crate::agent::HookOutcome::Nothing => {},
    }
    // Whole, unless whole is unreasonable: `tool_input` and `tool_response` have no bound in
    // Claude Code's schema, and this event is copied to every plugin subscribed to it. The cap
    // is `agent::HOOK_BROADCAST_MAX_BYTES`, kept by `AgentEvent::from_hook`. A typed event
    // rather than a pipe: it reaches subscribers only, is gated like the rest of the session's
    // state, and says which agent wrote it - the payload alone never does.
    let PaneId::Terminal(terminal_id) = pane_id else {
        // A hook never fires in a plugin pane, so there is nothing to say for one.
        return actions;
    };
    actions.push(Action::AgentEvent(crate::agent::AgentEvent::from_hook(
        kind,
        terminal_id,
        event,
        json,
    )));
    actions
}

impl Action {
    /// Whether this action puts text on the clipboard, and so must leave the status bar's "text
    /// copied" hint standing rather than clearing it with an `InputReceived`. This is the keyboard
    /// counterpart of `MouseEffect::leave_clipboard_message`: a key bound to `Copy` alongside
    /// anything else (`bind "Enter" { Copy; SwitchToMode "Normal"; }`) would otherwise have the
    /// trailing action wipe the message the copy just produced.
    pub fn leaves_clipboard_message(&self) -> bool {
        match self {
            Action::Copy | Action::CopyLastCommandOutput => true,
            Action::SkipConfirm { action } => action.leaves_clipboard_message(),
            _ => false,
        }
    }

    /// The layout that this action names and that could not be loaded. Such an action keeps its
    /// place in the configuration, and is refused when it runs.
    pub fn unresolved_layout(&self) -> Option<&Path> {
        match self {
            Action::SkipConfirm { action } => action.unresolved_layout(),
            Action::NewTab {
                layout_source: Some(layout),
                tiled_layout: None,
                ..
            } => Some(layout),
            Action::OverrideLayout {
                unresolved_layout: Some(unresolved),
                ..
            } => Some(&unresolved.layout),
            _ => None,
        }
    }

    /// A later configuration layer can change the directory for subsequent bindings.
    pub fn unresolved_layout_dir(&self) -> Option<&Path> {
        match self {
            Action::SkipConfirm { action } => action.unresolved_layout_dir(),
            Action::NewTab {
                unresolved_layout_dir,
                ..
            } => unresolved_layout_dir.as_deref(),
            Action::OverrideLayout {
                unresolved_layout: Some(unresolved),
                ..
            } => unresolved.layout_dir.as_deref(),
            _ => None,
        }
    }

    /// An unresolved `OverrideLayout` as a plugin built before `unresolved_layout` sends it back.
    /// `None` for every other action.
    pub fn without_unresolved_layout(&self) -> Option<Action> {
        match self {
            Action::SkipConfirm { action } => Some(Action::SkipConfirm {
                action: Box::new(action.without_unresolved_layout()?),
            }),
            Action::OverrideLayout {
                unresolved_layout: Some(_),
                ..
            } => {
                let mut action = self.clone();
                if let Action::OverrideLayout {
                    unresolved_layout, ..
                } = &mut action
                {
                    *unresolved_layout = None;
                }
                Some(action)
            },
            _ => None,
        }
    }

    /// Whether the request is answered only when the command it starts has ended, or meets its
    /// unblock condition.
    pub fn waits_for_command(&self) -> bool {
        matches!(
            self,
            Action::NewBlockingPane { .. }
                | Action::NewTab {
                    first_pane_unblock_condition: Some(_),
                    ..
                }
        )
    }

    /// Checks that two Action are match except their mutable attributes.
    pub fn shallow_eq(&self, other_action: &Action) -> bool {
        match (self, other_action) {
            (Action::NewTab { .. }, Action::NewTab { .. }) => true,
            (Action::LaunchOrFocusPlugin { .. }, Action::LaunchOrFocusPlugin { .. }) => true,
            (Action::LaunchPlugin { .. }, Action::LaunchPlugin { .. }) => true,
            (Action::OverrideLayout { .. }, Action::OverrideLayout { .. }) => true,
            _ => self == other_action,
        }
    }

    /// The action as plugin events carry it. JSON object keys cannot name a pane count, so each
    /// set of swap layouts that depends on one is left out. An action that JSON still refuses,
    /// such as one with a path that is not UTF-8, becomes [`Action::NoOp`], so that it cannot
    /// stop the event that carries it. Never run the result in place of the action.
    pub fn for_plugin_event(&self) -> Cow<'_, Action> {
        let encodes = |action: &Action| serde_json::to_writer(std::io::sink(), action).is_ok();
        if encodes(self) {
            return Cow::Borrowed(self);
        }
        let mut action = self.clone();
        action.drop_pane_count_swaps();
        Cow::Owned(if encodes(&action) {
            action
        } else {
            Action::NoOp
        })
    }

    fn drop_pane_count_swaps(&mut self) {
        type Swap<T> = (BTreeMap<LayoutConstraint, T>, Option<String>);
        fn drop_from<T>(swaps: &mut Option<Vec<Swap<T>>>) {
            swaps.take_if(|swaps| {
                swaps
                    .iter()
                    .flat_map(|(layouts, _)| layouts.keys())
                    .any(|constraint| *constraint != LayoutConstraint::NoConstraint)
            });
        }
        match self {
            Action::SkipConfirm { action } => action.drop_pane_count_swaps(),
            Action::NewTab {
                swap_tiled_layouts,
                swap_floating_layouts,
                ..
            } => {
                drop_from(swap_tiled_layouts);
                drop_from(swap_floating_layouts);
            },
            Action::OverrideLayout { tabs, .. } => {
                for tab in tabs {
                    drop_from(&mut tab.swap_tiled_layouts);
                    drop_from(&mut tab.swap_floating_layouts);
                }
            },
            _ => {},
        }
    }

    pub fn populate_originating_plugin(&mut self, originating_plugin: OriginatingPlugin) {
        match self {
            Action::NewBlockingPane { command, .. }
            | Action::NewFloatingPane { command, .. }
            | Action::NewTiledPane { command, .. }
            | Action::NewInPlacePane { command, .. }
            | Action::NewStackedPane { command, .. } => {
                if let Some(c) = command.as_mut() {
                    c.populate_originating_plugin(originating_plugin)
                }
            },
            Action::Run { command, .. } => {
                command.populate_originating_plugin(originating_plugin);
            },
            Action::EditFile { payload, .. } => {
                payload.originating_plugin = Some(originating_plugin);
            },
            Action::NewTab { initial_panes, .. } => {
                if let Some(initial_panes) = initial_panes.as_mut() {
                    for pane in initial_panes.iter_mut() {
                        if let CommandOrPlugin::Command(run_command) = pane {
                            run_command.populate_originating_plugin(originating_plugin.clone());
                        }
                    }
                }
            },
            _ => {},
        }
    }
    pub fn launches_plugin(&self, plugin_url: &str) -> bool {
        match self {
            Action::LaunchPlugin { plugin, .. } => plugin.location_string() == plugin_url,
            Action::LaunchOrFocusPlugin { plugin, .. } => plugin.location_string() == plugin_url,
            _ => false,
        }
    }
    pub fn is_mouse_action(&self) -> bool {
        if let Action::MouseEvent { .. } = self {
            return true;
        }
        false
    }
}

impl From<OnForceClose> for Action {
    fn from(ofc: OnForceClose) -> Action {
        match ofc {
            OnForceClose::Quit => Action::Quit,
            OnForceClose::Detach => Action::Detach,
        }
    }
}

#[cfg(test)]
#[path = "unit/actions_tests.rs"]
mod actions_tests;
