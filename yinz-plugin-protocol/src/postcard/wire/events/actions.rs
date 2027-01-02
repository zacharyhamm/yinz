//! Action revisions 1 and 2. The numbers here are the contract, independent of
//! both Action's discriminants and the order of the declarations below.
//! ActionV2 is ActionV1 with the tags after `LAST_V1_TAG`.
use super::*;
use yinz_types::{
    geometry,
    input::{
        actions::{self, Action, ActionKind},
        command, git_plugin, layout,
    },
    mouse,
};

identity!(u32, ids::TabNumber);
impl<'a> Project<'a, ids::SupervisorId> for &'a str {
    fn project(id: &'a ids::SupervisorId) -> Result<Self> {
        Ok(id.as_str())
    }
    fn guest(self) -> Result<ids::SupervisorId> {
        Ok(self.into())
    }
}

// A path in an executable action must never be rewritten to a different path.
// Event actions go through the same guest projection as guarded comparisons.
impl<'a> Project<'a, PathBuf> for &'a str {
    fn project(path: &'a PathBuf) -> Result<Self> {
        path.to_str().context("non-UTF-8 command path")
    }
    fn guest(self) -> Result<PathBuf> {
        Ok(self.into())
    }
}

choices!(Mode => d::InputMode {
    Normal, Locked, Resize, Pane, Tab, Scroll, EnterSearch, Search, RenameTab, RenamePane,
    Session, Move, Prompt, Tmux, Agent, Select, Notifications
});
choices!(FrameStyle => d::PaneFrameStyle { Full, Titles, None });
choices!(Side => geometry::Direction { Left, Right, Up, Down });
choices!(Change => geometry::Resize { Increase, Decrease });
choices!(Unblock => d::UnblockCondition { OnExitSuccess, OnExitFailure, OnAnyExit });
choices!(Warp => d::WarpPlacement { NewTab, FocusedTab, Floating });
choices!(SearchWay => actions::SearchDirection { Down, Up });
choices!(SearchFlag => actions::SearchOption { CaseSensitivity, WholeWord, Wrap });
choices!(Transition => mouse::MouseEventType { Press, Release, Motion });
view!(Pointer => mouse::MouseEvent {
    event_type: Transition, left: bool, right: bool, middle: bool, wheel_up: bool, wheel_down: bool,
    wheel_left: bool, wheel_right: bool, shift: bool, alt: bool, ctrl: bool, position: Location
} private { wheel_lines });
view!(Originator<'a> => d::OriginatingPlugin {
    generation: Option<u64>, plugin_id: u32, client_id: u32, context: Strings<'a>
});
view!(OpenFile<'a> => command::OpenFilePayload {
    path: &'a str, line_number: Option<u64>, cwd: Option<&'a str>, originating_plugin: Option<Originator<'a>>
});
view!(Shell<'a> => command::RunCommandAction {
    command: &'a str, args: Vec<&'a str>, cwd: Option<&'a str>, direction: Option<Side>,
    hold_on_close: bool, hold_on_start: bool, originating_plugin: Option<Originator<'a>>,
    use_terminal_title: bool, target: ActionTarget<'a>, remote_default_shell: bool
} private { use_default_shell });
view!(Unresolved<'a> => actions::UnresolvedLayout {
    layout: &'a str, name: Option<&'a str>, cwd: Option<&'a str>
} private { layout_dir });

// Preserve the v1 guest schema for embedded handoffs. In particular the
// terminal's private recovery buffers and descriptors must never cross.
macro_rules! guest_json {
    ($name:ident => $domain:path) => {
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $name<'a>(Cow<'a, str>);
        impl<'a> Wire<'a> for $name<'a> {
            fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
                Ok(Self(Json::read(r, depth)?.0.into()))
            }
            fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
                b.json(&self.0, depth)
            }
            fn write_layout(out: &mut String) {
                out.push_str(concat!(stringify!($name), "-v1:"));
                Json::write_layout(out);
            }
        }
        impl Project<'_, $domain> for $name<'_> {
            fn project(v: &$domain) -> Result<Self> {
                Ok(Self(crate::postcard::lifecycle::opaque(v)?.into()))
            }
            fn guest(self) -> Result<$domain> {
                serde_json::from_str(&self.0).context(concat!("decode ", stringify!($name)))
            }
        }
    };
}
guest_json!(PaneHandoff => d::WarpedPane);
guest_json!(TabHandoff => d::WarpedTab);
guest_json!(GuestStyle => yinz_types::style::Style);
mod layouts;
pub use layouts::*;

// Guard the eventual domain consumers too. Guarded comparisons and JSON
// downgrades use the recursive Action Serde implementation on small stacks.
pub const MAX_ACTION_WRAPPERS: usize = 8;

/// The last tag in ActionV1. Later tags need a message revision that declares ActionV2.
const LAST_V1_TAG: u32 = 190;

/// The actions that ActionV2 added. Hide them from a peer that selected an earlier revision.
pub const LATER_ACTIONS: [ActionKind; 1] = [ActionKind::RunMacro];

/// Rewrite a message layout that embeds ActionV1 to embed ActionV2, which has every tag.
pub fn later_layout(out: &mut String) {
    let mut first = String::new();
    ActionV1::write_layout(&mut first);
    let mut later = String::new();
    ActionV1::write_tags(&mut later, u32::MAX);
    *out = out.replace(&first, &later).replace("ActionV1", "ActionV2");
}

// Flatten a chain of SkipConfirm tags in memory. Neither a malicious
// prefix nor a legal deeply wrapped action consumes a recursive stack frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionV1<'a> {
    wrappers: usize,
    payload: ActionPayload<'a>,
}
impl SequenceItem for ActionV1<'_> {
    const MIN_SIZE: usize = 1;
}

macro_rules! actions {
    (skip $skip:literal;
     units { $($unit_tag:literal $unit:ident,)+ }
     single { $($one_tag:literal $one:ident($ty:ty),)+ }
     named { $($tag:literal $name:ident { $($field:ident: $ft:ty),+ } $(private { $hidden:ident })?,)+ }) => {
        #[derive(Debug, Clone, PartialEq)]
        enum ActionPayload<'a> {
            $($unit,)+ $($one($ty),)+ $($name { $($field: $ft),+ },)+
        }
        impl<'a> Project<'a, Action> for ActionV1<'a> {
            fn project(action: &'a Action) -> Result<Self> {
                let (wrappers, action) = check_action(action)?;
                use ActionPayload as P;
                let payload = match action {
                    Action::SkipConfirm { .. } => unreachable!(),
                    $(Action::$unit => P::$unit,)+
                    $(Action::$one(v) => P::$one(<$ty>::project(v)?),)+
                    $(Action::$name { $($field,)+ $($hidden: _,)? } =>
                        P::$name { $($field: <$ft>::project($field)?),+ },)+
                };
                Ok(Self { wrappers, payload })
            }
            fn guest(self) -> Result<Action> {
                use ActionPayload as P;
                let mut action = match self.payload {
                    $(P::$unit => Action::$unit,)+
                    $(P::$one(v) => Action::$one(v.guest()?),)+
                    $(P::$name { $($field),+ } =>
                        Action::$name { $($field: $field.guest()?,)+ $($hidden: None,)? },)+
                };
                for _ in 0..self.wrappers {
                    action = Action::SkipConfirm { action: Box::new(action) };
                }
                Ok(action)
            }
        }
        impl Serialize for ActionV1<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok,S::Error> {
                use serde::ser::SerializeTuple;
                use ActionPayload as P;
                let mut tuple = s.serialize_tuple(self.wrappers + 1)?;
                for _ in 0..self.wrappers { tuple.serialize_element(&($skip as u32))?; }
                match &self.payload {
                    $(P::$unit => tuple.serialize_element(&($unit_tag as u32))?,)+
                    $(P::$one(value) => tuple.serialize_element(&($one_tag as u32, value))?,)+
                    $(P::$name { $($field),+ } => tuple.serialize_element(&($tag as u32, $($field),+))?,)+
                }
                tuple.end()
            }
        }
        impl<'a> Wire<'a> for ActionV1<'a> {
            fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
                use ActionPayload as P;
                let mut wrappers = 0;
                let payload = loop {
                    let d = depth + wrappers;
                    ensure!(d < MAX_DEPTH && wrappers <= MAX_ACTION_WRAPPERS, "action nesting limit");
                    let tag = r.take::<u32>()?;
                    ensure!(tag <= LAST_V1_TAG || r.budget.later_actions, "unknown ActionV1 tag {tag}");
                    break match tag {
                        $skip => { r.budget.sequence::<Action>(1,d)?; wrappers += 1; continue; },
                        $($unit_tag => P::$unit,)+
                        $($one_tag => P::$one(<$ty>::read(r,d)?),)+
                        $($tag => P::$name { $($field: <$ft>::read(r,d)?),+ },)+
                        tag => anyhow::bail!("unknown ActionV1 tag {tag}"),
                    }
                };
                Ok(Self { wrappers, payload })
            }
            fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
                use ActionPayload as P;
                let d = depth + self.wrappers;
                ensure!(d < MAX_DEPTH && self.wrappers <= MAX_ACTION_WRAPPERS, "action nesting limit");
                b.sequence::<Action>(self.wrappers,depth)?;
                let tag = self.tag();
                ensure!(tag <= LAST_V1_TAG || b.later_actions, "the peer cannot read action tag {tag}");
                match &self.payload {
                    $(P::$unit => (),)+
                    $(P::$one(v) => v.check(b,d)?,)+
                    $(P::$name { $($field),+ } => { $($field.check(b,d)?;)+ },)+
                }
                Ok(())
            }
            fn write_layout(out: &mut String) {
                Self::write_tags(out, LAST_V1_TAG);
            }
        }
        impl<'a> ActionV1<'a> {
            fn tag(&self) -> u32 {
                use ActionPayload as P;
                match &self.payload {
                    $(P::$unit => $unit_tag,)+
                    $(P::$one(_) => $one_tag,)+
                    $(P::$name { .. } => $tag,)+
                }
            }
            fn write_tags(out: &mut String, last: u32) {
                let mut tags: Vec<VariantLayout> = vec![
                    ($skip, |out| write!(out, "SkipConfirm:@ActionV1(max={MAX_ACTION_WRAPPERS})")
                        .expect("write to string")),
                    $(($unit_tag, |out| out.push_str(stringify!($unit))),)+
                    $(($one_tag, |out| {
                        out.push_str(concat!(stringify!($one), ":"));
                        <$ty>::write_layout(out);
                    }),)+
                    $(($tag, |out| record_layout!(out, $name { $($field: $ft),+ })),)+
                ];
                tags.retain(|(tag, _)| *tag <= last);
                variant_layout(out, "ActionV1", &mut tags);
            }
        }
    };
}

actions! {
    skip 148;
    units {
        1 ActivateLastNotification,
        2 ActivateNotification,
        7 BreakPane,
        8 BreakPaneLeft,
        9 BreakPaneRight,
        11 ClearScreen,
        14 CloseCurrentTabGroup,
        15 CloseFocus,
        19 CloseTab,
        23 Confirm,
        24 Copy,
        25 CopyLastCommandOutput,
        28 Deny,
        29 Detach,
        30 DumpLayout,
        35 FocusGuestSession,
        36 FocusHostSession,
        37 FocusLastPane,
        38 FocusNextPane,
        40 FocusPaneTabs,
        42 FocusPreviousPane,
        44 FollowPaneCursor,
        45 GoToNextTab,
        46 GoToNextTabGroup,
        47 GoToPreviousTab,
        48 GoToPreviousTabGroup,
        54 HalfPageScrollDown,
        56 HalfPageScrollUp,
        62 ListClients,
        71 MovePaneBackwards,
        74 MovePaneToNextTabGroup,
        75 MovePaneToPreviousTabGroup,
        88 NewTabGroup,
        91 NextPaneTab,
        92 NextSwapLayout,
        94 NoOp,
        96 OpenAgents,
        97 OpenSessions,
        99 PageScrollDown,
        101 PageScrollUp,
        106 PreviousPaneTab,
        107 PreviousSwapLayout,
        109 QueryTabNames,
        110 Quit,
        122 ReturnFromNotification,
        124 SaveSession,
        125 ScrollDown,
        128 ScrollToBottom,
        130 ScrollToNextPrompt,
        131 ScrollToPreviousPrompt,
        132 ScrollToTop,
        134 ScrollUp,
        140 SelectCommandAtScrollPosition,
        141 SetDarkTheme,
        142 SetLightTheme,
        151 SwapTextSelectionEnds,
        152 SwitchFocus,
        158 ToggleActiveSyncTab,
        160 ToggleCommandPalette,
        161 ToggleFloatingPanes,
        163 ToggleFocusFullscreen,
        165 ToggleFocusNoUiFullscreen,
        167 ToggleGroupMarking,
        168 ToggleHostFullscreen,
        169 ToggleMouseMode,
        170 ToggleNotificationDetail,
        172 TogglePaneEmbedOrFloating,
        174 TogglePaneFrames,
        175 TogglePaneInGroup,
        176 TogglePanePinned,
        178 ToggleTab,
        179 ToggleTheme,
        180 UndoRenamePane,
        182 UndoRenameTab,
    }
    single {
        5 AgentEvent(AgentEvent<'a>),
        95 Notify(&'a str),
        146 SetPaneFrameStyle(FrameStyle),
    }
    named {
        3 AdoptPane { payload: Box<PaneHandoff<'a>>, placement: Warp },
        4 AdoptTab { payload: Box<TabHandoff<'a>> },
        6 AreFloatingPanesVisible { tab_id: Option<u64> },
        10 ChangeFloatingPaneCoordinates { pane_id: Pane, coordinates: Coordinates },
        12 ClearScreenByPaneId { pane_id: Pane },
        13 CliPipe {
            focus_plugin: bool,
            pipe_id: &'a str,
            name: Option<&'a str>,
            payload: Option<&'a str>,
            args: Option<Strings<'a>>,
            plugin: Option<&'a str>,
            configuration: Option<Strings<'a>>,
            launch_new: bool,
            skip_cache: bool,
            floating: Option<bool>,
            in_place: Option<bool>,
            cwd: Option<&'a str>,
            pane_title: Option<&'a str>
        },
        16 CloseFocusByPaneId { pane_id: Pane },
        17 ClosePaneByRef { pane_ref: &'a str },
        18 ClosePluginPane { pane_id: u32 },
        20 CloseTabById { id: u64 },
        21 CloseTabGroup { id: u32 },
        22 CloseTerminalPane { pane_id: u32 },
        26 CurrentTabGroupInfo { output_json: bool },
        27 CurrentTabInfo { output_json: bool },
        31 DumpScreen {
            file_path: Option<&'a str>,
            include_scrollback: bool,
            pane_id: Option<Pane>,
            ansi: bool
        },
        32 EditFile {
            payload: OpenFile<'a>,
            direction: Option<Side>,
            floating: bool,
            in_place: bool,
            close_replaced_pane: bool,
            start_suppressed: bool,
            placement: Placement,
            near_current_pane: bool,
            no_focus: bool,
            tab_id: Option<u64>
        },
        33 EditScrollback { ansi: bool },
        34 EditScrollbackByPaneId { pane_id: Pane, ansi: bool },
        39 FocusPaneByPaneId { pane_id: Pane },
        41 FocusPluginPaneWithId {
            pane_id: u32,
            should_float_if_hidden: bool,
            should_be_in_place_if_hidden: bool
        },
        43 FocusTerminalPaneWithId {
            pane_id: u32,
            should_float_if_hidden: bool,
            should_be_in_place_if_hidden: bool
        },
        49 GoToTab { index: u32 },
        50 GoToTabById { id: u64 },
        51 GoToTabGroupName { name: &'a str, create: bool },
        52 GoToTabInGroup { index: u32 },
        53 GoToTabName { name: &'a str, create: bool },
        55 HalfPageScrollDownByPaneId { pane_id: Pane },
        57 HalfPageScrollUpByPaneId { pane_id: Pane },
        58 HideFloatingPanes { tab_id: Option<u64> },
        191 RunMacro { name: &'a str, args: Strings<'a> },
        59 KeybindPipe {
            name: Option<&'a str>,
            payload: Option<&'a str>,
            args: Option<Strings<'a>>,
            plugin: Option<&'a str>,
            plugin_id: Option<u32>,
            configuration: Option<Strings<'a>>,
            launch_new: bool,
            skip_cache: bool,
            floating: Option<bool>,
            in_place: Option<bool>,
            cwd: Option<&'a str>,
            pane_title: Option<&'a str>
        },
        60 LaunchOrFocusPlugin {
            plugin: LaunchPlugin<'a>,
            should_float: bool,
            move_to_focused_tab: bool,
            should_open_in_place: bool,
            close_replaced_pane: bool,
            skip_cache: bool,
            tab_id: Option<u64>
        },
        61 LaunchPlugin {
            plugin: LaunchPlugin<'a>,
            should_float: bool,
            should_open_in_place: bool,
            close_replaced_pane: bool,
            skip_cache: bool,
            cwd: Option<&'a str>,
            no_focus: bool,
            tab_id: Option<u64>
        },
        63 ListPanes {
            show_tab: bool,
            show_command: bool,
            show_state: bool,
            show_geometry: bool,
            show_all: bool,
            output_json: bool,
            omit_commands: bool
        },
        64 ListTabGroups { output_json: bool },
        65 ListTabs {
            show_state: bool,
            show_dimensions: bool,
            show_panes: bool,
            show_layout: bool,
            show_all: bool,
            output_json: bool
        },
        66 MouseEvent { event: Pointer },
        67 MoveFocus { direction: Side },
        68 MoveFocusOrTab { direction: Side },
        69 MoveNotificationSelection { direction: Side },
        70 MovePane { direction: Option<Side> },
        72 MovePaneBackwardsByPaneId { pane_id: Pane },
        73 MovePaneByPaneId { pane_id: Pane, direction: Option<Side> },
        76 MoveTab { direction: Side },
        77 MoveTabByTabId { id: u64, direction: Side },
        78 MoveTextSelection { direction: Side },
        79 NewBlockingPane {
            placement: Placement,
            pane_name: Option<&'a str>,
            command: Option<Shell<'a>>,
            unblock_condition: Option<Unblock>,
            near_current_pane: bool,
            no_focus: bool,
            tab_id: Option<u64>
        },
        80 NewFloatingPane {
            command: Option<Shell<'a>>,
            pane_name: Option<&'a str>,
            placement: Placement,
            near_current_pane: bool,
            no_focus: bool,
            tab_id: Option<u64>
        },
        81 NewFloatingPluginPane {
            plugin: LaunchPlugin<'a>,
            pane_name: Option<&'a str>,
            skip_cache: bool,
            cwd: Option<&'a str>,
            placement: Placement,
            no_focus: bool,
            tab_id: Option<u64>
        },
        82 NewInPlacePane {
            command: Option<Shell<'a>>,
            pane_name: Option<&'a str>,
            near_current_pane: bool,
            no_focus: bool,
            pane_id_to_replace: Option<Pane>,
            close_replaced_pane: bool,
            tab_id: Option<u64>
        },
        83 NewInPlacePluginPane {
            plugin: LaunchPlugin<'a>,
            pane_name: Option<&'a str>,
            skip_cache: bool,
            close_replaced_pane: bool,
            no_focus: bool,
            tab_id: Option<u64>
        } private { pane_id_to_replace },
        84 NewNamedTabGroup { name: Option<&'a str> },
        85 NewPane { direction: Option<Side>, pane_name: Option<&'a str>, start_suppressed: bool },
        86 NewStackedPane {
            command: Option<Shell<'a>>,
            pane_name: Option<&'a str>,
            near_current_pane: bool,
            no_focus: bool,
            tab_id: Option<u64>
        },
        87 NewTab {
            layout_source: Option<&'a str>,
            tiled_layout: Option<Tiled<'a>>,
            floating_layouts: Vec<Floating<'a>>,
            swap_tiled_layouts: Option<Vec<TiledSwap<'a>>>,
            swap_floating_layouts: Option<Vec<FloatingSwap<'a>>>,
            tab_name: Option<&'a str>,
            should_change_focus_to_new_tab: bool,
            cwd: Option<&'a str>,
            initial_panes: Option<Vec<Initial<'a>>>,
            first_pane_unblock_condition: Option<Unblock>
        } private { unresolved_layout_dir },
        89 NewTiledPane {
            direction: Option<Side>,
            command: Option<Shell<'a>>,
            pane_name: Option<&'a str>,
            near_current_pane: bool,
            no_focus: bool,
            borderless: Option<bool>,
            tab_id: Option<u64>
        },
        90 NewTiledPluginPane {
            plugin: LaunchPlugin<'a>,
            pane_name: Option<&'a str>,
            skip_cache: bool,
            cwd: Option<&'a str>,
            no_focus: bool,
            tab_id: Option<u64>
        },
        93 NextSwapLayoutByTabId { id: u64 },
        98 OverrideLayout {
            tabs: Vec<TabLayout<'a>>,
            retain_existing_terminal_panes: bool,
            retain_existing_plugin_panes: bool,
            apply_only_to_active_tab: bool,
            unresolved_layout: Option<Unresolved<'a>>
        } private { layout_source },
        100 PageScrollDownByPaneId { pane_id: Pane },
        102 PageScrollUpByPaneId { pane_id: Pane },
        103 PanPane { direction: Side },
        104 PaneNameInput { input: EventBytes<'a> },
        105 Paste { chars: &'a str, pane_id: Option<Pane> },
        108 PreviousSwapLayoutByTabId { id: u64 },
        111 Reconfigure { config: &'a str, write_to_disk: bool },
        112 RenameCurrentTabGroup { name: &'a str },
        113 RenamePaneByPaneId { pane_id: Option<Pane>, name: EventBytes<'a> },
        114 RenamePluginPane { pane_id: u32, name: EventBytes<'a> },
        115 RenameSession { name: &'a str },
        116 RenameTab { tab_index: u32, name: EventBytes<'a> },
        117 RenameTabById { id: u64, name: &'a str },
        118 RenameTabGroup { id: u32, name: &'a str },
        119 RenameTerminalPane { pane_id: u32, name: EventBytes<'a> },
        120 Resize { resize: Change, direction: Option<Side> },
        121 ResizeByPaneId { pane_id: Pane, resize: Change, direction: Option<Side> },
        123 Run { command: Shell<'a>, near_current_pane: bool, no_focus: bool },
        126 ScrollDownAt { position: Location },
        127 ScrollDownByPaneId { pane_id: Pane },
        129 ScrollToBottomByPaneId { pane_id: Pane },
        133 ScrollToTopByPaneId { pane_id: Pane },
        135 ScrollUpAt { position: Location },
        136 ScrollUpByPaneId { pane_id: Pane },
        137 Search { direction: SearchWay },
        138 SearchInput { input: EventBytes<'a> },
        139 SearchToggleOption { option: SearchFlag },
        143 SetPaneAgent { pane_id: Pane, agent: Option<Agent<'a>> },
        144 SetPaneBorderless { pane_id: Pane, borderless: bool },
        145 SetPaneColor { pane_id: Pane, fg: Option<&'a str>, bg: Option<&'a str> },
        147 ShowFloatingPanes { tab_id: Option<u64> },
        149 StackPanes { pane_ids: Vec<Pane> },
        150 StartOrReloadPlugin { plugin: LaunchPlugin<'a> },
        153 SwitchModeForAllClients { input_mode: Mode },
        154 SwitchSession {
            name: &'a str,
            tab_position: Option<u32>,
            pane_id: Option<Pane>,
            layout: Option<Layout<'a>>,
            cwd: Option<&'a str>
        },
        155 SwitchTabGroup { id: u32 },
        156 SwitchToMode { input_mode: Mode },
        157 TabNameInput { input: EventBytes<'a> },
        159 ToggleActiveSyncTabByTabId { id: u64 },
        162 ToggleFloatingPanesByTabId { id: u64 },
        164 ToggleFocusFullscreenByPaneId { pane_id: Pane },
        166 ToggleFocusNoUiFullscreenByPaneId { pane_id: Pane },
        171 TogglePaneBorderless { pane_id: Pane },
        173 TogglePaneEmbedOrFloatingByPaneId { pane_id: Pane },
        177 TogglePanePinnedByPaneId { pane_id: Pane },
        181 UndoRenamePaneByPaneId { pane_id: Pane },
        183 UndoRenameTabByTabId { id: u64 },
        184 WarpPane { pane_id: Option<Pane>, to_session: &'a str, placement: Warp },
        185 WarpTab { tab_id: Option<u64>, to_session: &'a str },
        186 WarpTabFrom { from_session: &'a str, tab_id: u64 },
        187 Write {
            key_with_modifier: Option<Key>,
            bytes: EventBytes<'a>,
            is_kitty_keyboard_protocol: bool
        },
        188 WriteChars { chars: &'a str },
        189 WriteCharsToPaneId { chars: &'a str, pane_id: Pane },
        190 WriteToPaneId { bytes: EventBytes<'a>, pane_id: Pane } private { key_with_modifier },
    }
}

pub type BindingsV1<'a> = Vec<(Mode, Vec<(Key, Vec<ActionV1<'a>>)>)>;
view!(Capabilities => d::PluginCapabilities {
    arrow_fonts: bool, kitty_graphics: bool, kitty_keyboard: Option<bool>
});
view!(Cutout => d::CutoutColumns { start: u64, end: u64, rows: u64 });
view!(ModeV1<'a> => d::ModeInfo {
    max_agent_width: Option<u64>, tab_groups: Option<bool>, mode: Mode, base_mode: Option<Mode>,
    keybinds: BindingsV1<'a>, style: GuestStyle<'a>, capabilities: Capabilities,
    session_name: Option<&'a str>, editor: Option<GuestPath<'a>>, shell: Option<GuestPath<'a>>,
    currently_marking_pane_group: Option<bool>, pane_frame_style: Option<FrameStyle>,
    session_dimmed: Option<bool>, session_ancestry: Vec<&'a str>, host_fullscreen: Option<bool>,
    nested_ascend_keys: Vec<Key>, session_ascended: Option<bool>, nested_descend_keys: Vec<Key>,
    top_cutout: Option<Cutout>, over_ssh: Option<bool>, over_quic: Option<bool>, predictive_echo: Option<bool>
});
record!(UserAction {
    action: ActionV1<'a>, client_id: u32, terminal_id: Option<u32>, cli_client_id: Option<u32>
});
record!(ActionComplete {
    action: ActionV1<'a>, pane_id: Option<Pane>, context: Strings<'a>
});
variants!(EventV5<'a> {
    PaneUpdate(ManifestV2<'a>), Report(Box<Report<'a>>), PluginDataChanged(Json<'a>),
    ModeUpdate(Box<ModeV1<'a>>), InitialKeybinds(BindingsV1<'a>),
    UserAction(Box<UserAction<'a>>), ActionComplete(Box<ActionComplete<'a>>)
});

// Bound recursive native inputs before Serde, cloning, or projection. The
// wire reader independently bounds nested containers and counts on receipt.
pub(in crate::postcard) fn check_action(action: &Action) -> Result<(usize, &Action)> {
    let mut inner = action;
    let mut depth = 0;
    while let Action::SkipConfirm { action } = inner {
        depth += 1;
        ensure!(depth <= MAX_ACTION_WRAPPERS, "action nesting limit");
        inner = action;
    }
    fn tiled(t: &layout::TiledPaneLayout, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "layout nesting limit");
        for child in &t.children {
            tiled(child, depth + 1)?;
        }
        Ok(())
    }
    fn layouts(
        t: Option<&layout::TiledPaneLayout>,
        swaps: &Option<Vec<layout::SwapTiledLayout>>,
        depth: usize,
    ) -> Result<()> {
        if let Some(t) = t {
            tiled(t, depth)?;
        }
        for (map, _) in swaps.iter().flatten() {
            for t in map.values() {
                tiled(t, depth + 2)?;
            }
        }
        Ok(())
    }
    fn tab(t: &d::WarpedTab, depth: usize) -> Result<()> {
        tiled(&t.tiled_layout, depth)?;
        for pane in t.tiled_panes.iter().chain(&t.floating_panes) {
            if let Some(group) = &pane.group {
                tab(group, depth + 3)?;
            }
        }
        Ok(())
    }
    match inner {
        Action::NewTab {
            tiled_layout,
            swap_tiled_layouts,
            ..
        } => layouts(tiled_layout.as_ref(), swap_tiled_layouts, depth)?,
        Action::OverrideLayout { tabs, .. } => {
            for t in tabs {
                layouts(Some(&t.tiled_layout), &t.swap_tiled_layouts, depth + 1)?;
            }
        },
        Action::AdoptPane { payload, .. } => {
            if let Some(group) = &payload.group {
                tab(group, depth + 1)?;
            }
        },
        Action::AdoptTab { payload } => tab(payload, depth)?,
        _ => (),
    }
    Ok((depth, inner))
}

pub(in crate::postcard) fn event_view(event: &Event) -> Result<Cow<'_, Event>> {
    let mut project = false;
    let mut inspect = |action: &Action| -> Result<()> {
        let (_, inner) = check_action(action)?;
        // Byte inputs have no paths or swap layouts. Avoid walking each
        // byte with the legacy serializer.
        if !matches!(
            inner,
            Action::Write { .. }
                | Action::WriteToPaneId { .. }
                | Action::PaneNameInput { .. }
                | Action::TabNameInput { .. }
                | Action::SearchInput { .. }
                | Action::RenameTerminalPane { .. }
                | Action::RenamePluginPane { .. }
                | Action::RenameTab { .. }
                | Action::RenamePaneByPaneId { .. }
        ) {
            project |= matches!(inner.for_plugin_event(), Cow::Owned(_));
        }
        Ok(())
    };
    match event {
        Event::UserAction(a, ..) | Event::ActionComplete(a, ..) => inspect(a)?,
        Event::InitialKeybinds(keys) | Event::ModeUpdate(d::ModeInfo { keybinds: keys, .. }) => {
            for (_, bindings) in keys {
                for (_, actions) in bindings {
                    actions.iter().try_for_each(&mut inspect)?;
                }
            }
        },
        _ => (),
    }
    Ok(if project {
        Cow::Owned(crate::json_form(event))
    } else {
        Cow::Borrowed(event)
    })
}

impl<'a> EventV5<'a> {
    pub(in crate::postcard) fn project(event: &'a Event) -> Result<Self> {
        Ok(match event {
            Event::PaneUpdate(m) => Self::PaneUpdate(ManifestV2::project(m)?),
            Event::ModeUpdate(mode) => Self::ModeUpdate(Box::new(ModeV1::project(mode)?)),
            Event::InitialKeybinds(keys) => Self::InitialKeybinds(BindingsV1::project(keys)?),
            Event::UserAction(action, client, terminal, cli) => {
                Self::UserAction(Box::new(UserAction {
                    action: ActionV1::project(action)?,
                    client_id: client.get(),
                    terminal_id: Option::project(terminal)?,
                    cli_client_id: Option::project(cli)?,
                }))
            },
            Event::ActionComplete(action, pane, context) => {
                Self::ActionComplete(Box::new(ActionComplete {
                    action: ActionV1::project(action)?,
                    pane_id: Option::project(pane)?,
                    context: Strings::project(context)?,
                }))
            },
            _ => Self::Report(Box::new(Report::project(event)?)),
        })
    }
    pub(in crate::postcard) fn guest(self, worker: bool) -> Result<crate::v1::Operation> {
        use crate::v1::Operation as Op;
        let event = Box::new(match self {
            Self::PaneUpdate(m) => Event::PaneUpdate(m.guest()?),
            Self::Report(r) => r.guest()?,
            Self::ModeUpdate(mode) => Event::ModeUpdate((*mode).guest()?),
            Self::InitialKeybinds(keys) => Event::InitialKeybinds(keys.guest()?),
            Self::UserAction(a) => Event::UserAction(
                a.action.guest()?,
                a.client_id.guest()?,
                a.terminal_id.guest()?,
                a.cli_client_id.guest()?,
            ),
            Self::ActionComplete(a) => {
                Event::ActionComplete(a.action.guest()?, a.pane_id.guest()?, a.context.guest()?)
            },
            Self::PluginDataChanged(_) => anyhow::bail!("expected typed data event"),
        });
        Ok(if worker {
            Op::WorkerEvent { event }
        } else {
            Op::ParentUpdate { event }
        })
    }
}
