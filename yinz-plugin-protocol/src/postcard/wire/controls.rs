//! Typed pane, tab, launch and session callbacks. The command and success
//! inventories are positional and evolve independently. The request carries
//! the expected result tag so the host can verify the binding before effects.
use super::{
    events::{Project, Strings},
    *,
};
use crate::{reply_model, LaunchReply, LaunchReplyModel, ReplyModel, TypedReply};
use anyhow::bail;
use yinz_types::{
    command,
    data::{self as d, CommandType, PluginCommand},
    geometry, internal_ids as ids, multipane, pane_tabs as tabs, session_destination as session,
};

// Give tuple and struct payloads named wire fields. Never serialize a domain
// enum directly, even for a single-field variant.
macro_rules! project_enum {
    ($name:ident $(<$life:lifetime>)? => $domain:path {
        units { $($unit:ident),* }
        single { $($one:ident($ty:ty)),* }
        tuples { $($tuple:ident $(<$tl:lifetime>)? { $($arg:ident: $at:ty),+ }),* }
        named { $($named:ident $(<$nl:lifetime>)? { $($field:ident: $ft:ty),+ }),* }
        $($other:pat => $error:expr)?
    }) => {
        $(record!(@impl $tuple $(<$tl>)? { $($arg: $at),+ });)*
        $(record!(@impl $named $(<$nl>)? { $($field: $ft),+ });)*
        variants!($name $(<$life>)? {
            $($unit(()),)* $($one($ty),)*
            $($tuple($tuple $(<$tl>)?),)* $($named($named $(<$nl>)?),)*
        });
        impl<'a> Project<'a, $domain> for $name $(<$life>)? {
            fn project(value: &'a $domain) -> Result<Self> {
                use $domain as Domain;
                Ok(match value {
                    $(Domain::$unit => Self::$unit(()),)*
                    $(Domain::$one(v) => Self::$one(<$ty>::project(v)?),)*
                    $(Domain::$tuple($($arg),+) => Self::$tuple($tuple { $($arg: <$at>::project($arg)?),+ }),)*
                    $(Domain::$named { $($field),+ } => Self::$named($named { $($field: <$ft>::project($field)?),+ }),)*
                    $($other => $error,)?
                })
            }
            fn guest(self) -> Result<$domain> {
                use $domain as Domain;
                Ok(match self {
                    $(Self::$unit(()) => Domain::$unit,)*
                    $(Self::$one(v) => Domain::$one(v.guest()?),)*
                    $(Self::$tuple(v) => Domain::$tuple($(v.$arg.guest()?),+),)*
                    $(Self::$named(v) => Domain::$named { $($field: v.$field.guest()?),+ },)*
                })
            }
        }
    };
}

mod targets;
pub use targets::Overlay;
pub use targets::*;
mod sessions;
pub use sessions::*;
pub use sessions::{Placement, Snapshot};

macro_rules! controls {
    (units { $($unit:ident),+ }
     single { $($one:ident($ty:ty)),+ }
     tuples { $($tuple:ident $(<$tl:lifetime>)? { $($args:tt)* }),+ }
     named { $($named:ident $(<$nl:lifetime>)? { $($fields:tt)* }),+ }) => {
        project_enum!(Control<'a> => PluginCommand {
            units { $($unit),+ }
            single { $($one($ty)),+ }
            tuples { $($tuple $(<$tl>)? { $($args)* }),+ }
            named { $($named $(<$nl>)? { $($fields)* }),+ }
            _ => bail!("command has no typed control layout")
        });
        impl Control<'_> {
            pub(in crate::postcard) fn covers(kind: CommandType) -> bool {
                use CommandType::*;
                matches!(kind, $($unit)|+ | $($one)|+ | $($tuple)|+ | $($named)|+)
            }
        }
    };
}

controls! {
    units {
        HideSelf, NewPane, GoToNextTab, GoToPreviousTab, FocusNextPane, FocusPreviousPane,
        FocusLastPane, EditScrollback, ToggleTab, MovePane, ClearScreen, ScrollUp, ScrollDown,
        ScrollToTop, ScrollToBottom, PageScrollUp, PageScrollDown, ToggleFocusFullscreen,
        ToggleFocusNoUiFullscreen, TogglePaneFrames, TogglePaneEmbedOrEject, UndoRenamePane,
        CloseFocus, ToggleActiveTabSync, CloseFocusedTab, UndoRenameTab, QuitYinz,
        PreviousSwapLayout, NextSwapLayout, CloseSelf, InterceptKeyPresses, ClearKeyPressesIntercepts,
        GetFocusedPaneInfo, Detach, DeleteAllDeadSessions, DisconnectOtherClients, ListClients,
        SaveSession, CurrentSessionLastSavedTime, GetSessionEnvironmentVariables, GetSessionList,
        UpdateYinz, UpdateYinzPrerelease, UpdateYinzFromSource, YinzUpdateStatus, GetDisconnectTargets,
        DeleteAllDeadSessionsAndReply, FocusHostSession, ListOrphanedPanes
    }
    single {
        SetSelectable(bool), ShowCursor(Option<(u64, u64)>), SwitchTabTo(u32), ShowSelf(bool),
        SwitchToMode(Mode), Resize(ResizeAmount), ResizeWithDirection(Strategy), MoveFocus(Motion),
        MoveFocusOrTab(Motion), Write(Bytes<'a>), WriteChars(&'a str), MovePaneWithDirection(Motion),
        SetPaneFrameStyle(FrameStyle), GoToTabName(&'a str), FocusOrCreateTab(&'a str), GoToTab(u64),
        CloseTerminalPane(u32), ClosePluginPane(u32), SetSelfMouseSelectionSupport(bool),
        CopyToClipboard(&'a str), OpenUrl(&'a str), PaneTabs(TabsCommand<'a>),
        CreateMultipane(Box<CreateSplit<'a>>), UpdateMultipane(ChangeSplit),
        ReplaceMultipaneChild(ReplaceChild<'a>), HidePaneWithId(Pane),
        EditScrollbackForPaneWithId(Pane), SendSigintToPaneId(Pane), SendSigkillToPaneId(Pane),
        MovePaneWithPaneId(Pane), ClearScreenForPaneId(Pane), ScrollUpInPaneId(Pane),
        ScrollDownInPaneId(Pane), ScrollToTopInPaneId(Pane), ScrollToBottomInPaneId(Pane),
        PageScrollUpInPaneId(Pane), PageScrollDownInPaneId(Pane), TogglePaneIdFullscreen(Pane),
        TogglePaneEmbedOrEjectForPaneId(Pane), CloseTabWithIndex(u64), SwitchTabToId(u64),
        GoToTabWithId(u64), CloseTabWithId(u64), StackPanes(Vec<Pane>), ArrangePanes(Tree),
        ChangeFloatingPanesCoordinates(Vec<(Pane, Coordinates)>), TogglePaneBorderless(Pane),
        CloseMultiplePanes(Vec<Pane>), FloatMultiplePanes(Vec<Pane>), EmbedMultiplePanes(Vec<Pane>),
        GetPaneInfo(Pane), GetTabInfo(u64), ClearPaneHighlights(Pane),
        OpenTerminal(File<'a>), OpenTerminalInPlace(File<'a>), OpenTerminalNearPlugin(File<'a>),
        RerunCommandPane(u32), SwitchSession(Connection<'a>), DeleteDeadSession(&'a str),
        RenameSession(&'a str), KillSessions(Vec<&'a str>), GetSessionInventory(&'a str),
        SwitchSessionDestination(Switch<'a>), GetSessionRun(&'a str), GetSavedGeneration(&'a str),
        KillConfirmedSessions(Strings<'a>), DisconnectConfirmedClients(Vec<u32>),
        KillSessionsAndReply(Vec<&'a str>), DeleteDeadSessionAndReply(&'a str)
    }
    tuples {
        ShowPaneWithId { pane: Pane, float: bool, focus: bool },
        ResizePaneIdWithDirection { strategy: Strategy, pane: Pane },
        WriteToPaneId<'a> { bytes: Bytes<'a>, pane: Pane },
        WriteCharsToPaneId<'a> { chars: &'a str, pane: Pane },
        MovePaneWithPaneIdInDirection { pane: Pane, direction: Motion },
        BreakPanesToNewTab<'a> { panes: Vec<Pane>, name: Option<&'a str>, focus: bool },
        BreakPanesToTabWithIndex { panes: Vec<Pane>, position: u64, focus: bool },
        RenameTabWithId<'a> { id: u64, name: &'a str },
        BreakPanesToTabWithId { panes: Vec<Pane>, id: u64, focus: bool },
        SetFloatingPanePinned { pane: Pane, pinned: bool },
        SetPaneBorderless { pane: Pane, borderless: bool },
        GroupAndUngroupPanes { group: Vec<Pane>, ungroup: Vec<Pane>, for_all_clients: bool },
        HighlightAndUnhighlightPanes { highlight: Vec<Pane>, unhighlight: Vec<Pane> },
        RevealPaneWithId<'a> { pane: Pane, label: Option<&'a str> },
        ReplacePaneWithExistingPane { replaced: Pane, existing: Pane, suppress: bool },
        SetPaneMetadata<'a> { pane: Pane, key: &'a str, value: Metadata<'a> },
        RemovePaneMetadata<'a> { pane: Pane, key: &'a str },
        SetPaneColor<'a> { pane: Pane, fg: Option<&'a str>, bg: Option<&'a str> },
        SetPaneRegexHighlights<'a> { pane: Pane, highlights: Vec<Highlight<'a>> },
        FocusTerminalPane { terminal: u32, float: bool, in_place: bool },
        FocusPluginPane { plugin: u32, float: bool, in_place: bool },
        RenameTerminalPane<'a> { terminal: u32, name: &'a str },
        RenamePluginPane<'a> { plugin: u32, name: &'a str },
        RenameTab<'a> { position: u64, name: &'a str },
        OpenFile<'a> { file: File<'a>, context: Strings<'a> },
        OpenFileFloating<'a> { file: File<'a>, coordinates: Option<Coordinates>, context: Strings<'a> },
        OpenTerminalFloating<'a> { file: File<'a>, coordinates: Option<Coordinates> },
        OpenCommandPane<'a> { command: ProgramToRun<'a>, context: Strings<'a> },
        OpenCommandPaneFloating<'a> { command: ProgramToRun<'a>, coordinates: Option<Coordinates>, context: Strings<'a> },
        OpenCommandPaneOverlay<'a> { command: ProgramToRun<'a>, placement: Overlay, context: Strings<'a> },
        OpenFileInPlace<'a> { file: File<'a>, context: Strings<'a> },
        OpenCommandPaneInPlace<'a> { command: ProgramToRun<'a>, context: Strings<'a> },
        OpenCommandPaneBackground<'a> { command: ProgramToRun<'a>, context: Strings<'a> },
        OpenCommandPaneNearPlugin<'a> { command: ProgramToRun<'a>, context: Strings<'a> },
        OpenCommandPaneInGitCheckoutNearPlugin<'a> { command: ProgramToRun<'a>, source: &'a str, checkout: Checkout<'a> },
        OpenTerminalFloatingNearPlugin<'a> { file: File<'a>, coordinates: Option<Coordinates> },
        OpenTerminalInPlaceOfPlugin<'a> { file: File<'a>, close: bool },
        OpenCommandPaneFloatingNearPlugin<'a> { command: ProgramToRun<'a>, coordinates: Option<Coordinates>, context: Strings<'a> },
        OpenCommandPaneInPlaceOfPlugin<'a> { command: ProgramToRun<'a>, close: bool, context: Strings<'a> },
        OpenFileNearPlugin<'a> { file: File<'a>, context: Strings<'a> },
        OpenFileFloatingNearPlugin<'a> { file: File<'a>, coordinates: Option<Coordinates>, context: Strings<'a> },
        OpenFileInPlaceOfPlugin<'a> { file: File<'a>, close: bool, context: Strings<'a> },
        OpenCommandPaneInNewTab<'a> { command: ProgramToRun<'a>, context: Strings<'a> },
        OpenEditorPaneInNewTab<'a> { file: File<'a>, context: Strings<'a> },
        OpenCommandPaneInPlaceOfPaneId<'a> { pane: Pane, command: ProgramToRun<'a>, close: bool, context: Strings<'a> },
        OpenTerminalPaneInPlaceOfPaneId<'a> { pane: Pane, file: File<'a>, close: bool },
        OpenEditPaneInPlaceOfPaneId<'a> { pane: Pane, file: File<'a>, close: bool, context: Strings<'a> },
        DeleteConfirmedSession<'a> { session: &'a str, generation: &'a str }
    }
    named {
        GetPaneScrollback { pane_id: Pane, get_full_scrollback: bool },
        GetPanePid { pane_id: Pane }, GetPaneRunningCommand { pane_id: Pane },
        GetPaneCwd { pane_id: Pane },
        ChangeOverlayCoordinates { placements: Vec<(Pane, Coordinates)>, override_user_placement: bool },
        SetPaneSubtitle<'a> { pane_id: Pane, subtitle: Option<&'a str> },
        SetPaneTitlePrefix<'a> { pane_id: Pane, prefix: Option<&'a str> },
        SetPaneCloseGuard<'a> { pane_id: u32, reason: Option<&'a str> },
        NewTab<'a> { name: Option<&'a str>, cwd: Option<&'a str> },
        NewTabUnfocused<'a> { name: Option<&'a str>, cwd: Option<&'a str> },
        ToggleFloatingPanes { tab_id: Option<u64> }, HideFloatingPanes { tab_id: Option<u64> },
        ShowFloatingPanes { tab_id: Option<u64> }, NewTiledPaneInTab { tab_id: u64 },
        RunCommandInPane<'a> { pane_id: Pane, command: ProgramToRun<'a>, context: Strings<'a>, keep_scrollback: bool },
        OpenPluginPaneInPlaceOfPaneId<'a> { pane_id: Pane, plugin_url: &'a str, configuration: Strings<'a>, context: Strings<'a> },
        OpenPluginPaneInNewTab<'a> { plugin_url: &'a str, configuration: Strings<'a>, context: Strings<'a> },
        OpenPluginPaneFloating<'a> { plugin_url: &'a str, configuration: Strings<'a>, floating_pane_coordinates: Option<Coordinates>, context: Strings<'a> },
        WarpPaneToSession<'a> { pane_id: Pane, to_session: &'a str, placement: Placement },
        WarpPaneFromSession<'a> { pane_id: Pane, from_session: &'a str, placement: Placement },
        WarpTabToSession<'a> { tab_id: u64, to_session: &'a str },
        WarpTabFromSession<'a> { tab_id: u64, from_session: &'a str },
        AdoptOrphanedPane<'a> { host_id: &'a str, placement: Placement }
    }
}

view!(Focused => crate::FocusedPaneInfo { tab_id: u32, pane_id: Pane });
view!(NewTabResult => d::OpenPaneInNewTabResponse { tab_id: Option<u64>, pane_id: Option<Pane> });

// The model tag on the request has no dependency on the fields of the
// success records. Keep both independent of the domain enum's ordering.
macro_rules! results {
    ($($name:ident($ty:ty)),+; $($launch:ident($lt:ty)),+) => {
        variants!(ControlModel { $($name(()),)+ $($launch(())),+ });
        variants!(ControlValue<'a> { $($name($ty),)+ $($launch($lt)),+ });

        impl ControlModel {
            pub(in crate::postcard) fn expected(kind: CommandType) -> Result<Self> {
                Ok(match reply_model(&kind) {
                    $(ReplyModel::$name => Self::$name(()),)+
                    $(ReplyModel::Launch(LaunchReplyModel::$launch) => Self::$launch(()),)+
                    _ => bail!("unsupported control reply for {kind}"),
                })
            }
        }

        impl<'a> ControlValue<'a> {
            pub(in crate::postcard) fn project(reply: &'a TypedReply) -> Result<Self> {
                crate::reply_validation::validate(reply)?;
                Ok(match reply {
                    $(TypedReply::$name(value) => Self::$name(<$ty>::project(value)?),)+
                    $(TypedReply::Launch(LaunchReply::$launch(id)) => Self::$launch(<$lt>::project(id)?),)+
                    _ => bail!("unsupported control success"),
                })
            }

            pub(in crate::postcard) fn guest(self) -> Result<TypedReply> {
                let reply = match self {
                    $(Self::$name(value) => TypedReply::$name(value.guest()?),)+
                    $(Self::$launch(id) => TypedReply::Launch(LaunchReply::$launch(id.guest()?)),)+
                };
                crate::reply_validation::validate(&reply)?;
                Ok(reply)
            }
        }

        // Only raw/scripted callers need a JSON tree.
        pub(in crate::postcard) fn control_json(reply: &TypedReply) -> Result<serde_json::Value> {
            match reply {
                $(TypedReply::$name(value) => serde_json::to_value(value).context("project control reply"),)+
                TypedReply::Launch(value) => crate::launch_reply::encode(value.model(), value.clone()),
                _ => bail!("unsupported control success"),
            }
        }
    };
}
results! {
    Unit(()), Boolean(bool), String(&'a str), Strings(Vec<&'a str>), StringMap(Strings<'a>),
    Signed(i32), NullableUnsigned(Option<u64>), Clients(Vec<u32>), NullableTabId(Option<u64>),
    NewTabPane(NewTabResult), NullableNewTabPane(Option<NewTabResult>), FocusedPaneInfo(Focused),
    PaneInfo(Option<PaneV2<'a>>), TabInfo(Option<TabV1<'a>>), Scrollback(Option<Contents<'a>>),
    PaneTabs(Option<PaneTabsV1<'a>>), Multipane(Multipane), NullableMultipane(Option<Multipane>),
    SessionList(Snapshot<'a>), Inventory(Inventory<'a>), SessionSwitch(SwitchResult<'a>),
    OrphanedPanes(Vec<Orphan<'a>>);
    NullableTerminal(Option<u32>), Terminal(u32), NullablePlugin(Option<u32>), Plugin(u32)
}

record!(ControlCall {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    model: ControlModel, command: Box<Control<'a>>
});
record!(ControlSuccess { exchange_id: u64, next_id: u64, value: Box<ControlValue<'a>> });

impl<'a> Control<'a> {
    pub(in crate::postcard) fn from_command(command: &'a PluginCommand) -> Result<Self> {
        crate::validate_command_native_metadata(command)?;
        let wire = Self::project(command)?;
        validate_target(command)?;
        Ok(wire)
    }

    pub(in crate::postcard) fn decode(self, model: ControlModel) -> Result<PluginCommand> {
        let command = self.guest()?;
        let kind = CommandType::from(&command);
        ensure!(
            model == ControlModel::expected(kind)?,
            "mismatched control reply model for {kind}"
        );
        validate_target(&command)?;
        Ok(command)
    }
}

mod validation;
pub(in crate::postcard) use validation::validate_target;

mod direct;
pub use direct::{Direct, DirectValue};
