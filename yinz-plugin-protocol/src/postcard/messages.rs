//! Individual message IDs and dispatch for yinz-postcard-messages/1.
//! The literals are allocated once. Neither registry order nor Rust enum
//! discriminants contribute to a key. Worker events add 200 to the parent
//! ID. Success and error IDs add 1000 and 2000 to the command ID.
use super::*;
use yinz_types::{
    data::{CommandType, EventType},
    input::actions::ActionKind,
};

macro_rules! events {
    ($($id:literal $name:ident),+) => {
        pub(super) fn event_id(kind: EventType, worker: bool) -> u16 {
            let parent = match kind { $(EventType::$name => $id,)+ };
            parent + if worker { 200 } else { 0 }
        }
        pub(super) fn subscription(id: u16) -> Result<EventType> {
            match id { $($id => Ok(EventType::$name),)+ _ => anyhow::bail!("unknown subscription") }
        }
        fn event_name(kind: EventType) -> &'static str {
            match kind { $(EventType::$name => stringify!($name),)+ }
        }
        const EVENTS: &[(EventType, &str, &str)] = &[$((
            EventType::$name,
            concat!("Update.", stringify!($name)), concat!("Event.", stringify!($name)),
        )),+];
    }
}

events! {
    100 NotificationReceived,
    101 NotificationRequested,
    102 NotificationResolved,
    103 ModeUpdate,
    104 TabUpdate,
    105 PaneUpdate,
    106 PaneTabsUpdate,
    107 Key,
    108 Mouse,
    109 Timer,
    110 CopyToClipboard,
    111 SystemClipboardFailure,
    112 InputReceived,
    113 Visible,
    114 CustomMessage,
    115 FileSystemCreate,
    116 FileSystemRead,
    117 FileSystemUpdate,
    118 FileSystemDelete,
    119 PermissionRequestResult,
    120 SessionUpdate,
    121 PaneOutput,
    122 RunCommandOutput,
    123 RunCommandResult,
    124 WebRequestResult,
    125 WebRequestStreamChunk,
    126 CommandPaneOpened,
    127 CommandPaneExited,
    128 PaneClosed,
    129 EditPaneOpened,
    130 EditPaneExited,
    131 CommandPaneReRun,
    132 FailedToWriteConfigToDisk,
    133 ListClients,
    134 HostFolderChanged,
    135 FailedToChangeHostFolder,
    136 PastedText,
    137 ConfigWasWrittenToDisk,
    138 BeforeClose,
    139 CellPixelSizeChanged,
    140 ClientTimezoneChanged,
    141 InterceptedKeyPress,
    142 UserAction,
    143 PaneRenderReport,
    144 ActionComplete,
    145 CwdChanged,
    146 CommandChanged,
    147 AvailableLayoutInfo,
    148 PluginConfigurationChanged,
    149 HighlightClicked,
    150 ContextMenuRequested,
    151 ContextMenuItemSelected,
    152 InitialKeybinds,
    153 HostTerminalThemeChanged,
    154 HintText,
    155 ActivePaneScroll,
    156 PluginDataChanged,
    157 Hook,
    158 AgentEvent,
    159 PickResult,
    160 AgentProvidersChanged,
    161 ProjectProvidersChanged,
    162 ModifiersHeld,
    163 StatusSegments,
    164 StatusSegmentActivated,
    165 ContextMenuEntryActivated
}

macro_rules! commands {
    ($($id:literal $name:ident),+) => {
        pub(super) fn command_id(kind: CommandType) -> u16 {
            match kind { $(CommandType::$name => $id,)+ }
        }
        fn command_name(kind: CommandType) -> &'static str {
            match kind { $(CommandType::$name => stringify!($name),)+ }
        }
        const COMMANDS: &[(CommandType, &str, &str, &str)] = &[$((
            CommandType::$name, stringify!($name),
            concat!("Success.", stringify!($name)), concat!("Error.", stringify!($name)),
        )),+];
    }
}

commands! {
    1000 InspectConfiguration,
    1001 EditConfiguration,
    1002 CommandPalette,
    1003 PaneTabs,
    1004 CreateMultipane,
    1005 UpdateMultipane,
    1006 ReplaceMultipaneChild,
    1007 Subscribe,
    1008 Unsubscribe,
    1009 SetSelectable,
    1010 ShowCursor,
    1011 GetPluginIds,
    1012 GetCellPixelSize,
    1013 GetClientTimezone,
    1014 GetYinzVersion,
    1015 OpenFile,
    1016 OpenFileFloating,
    1017 OpenTerminal,
    1018 OpenTerminalFloating,
    1019 OpenCommandPane,
    1020 OpenCommandPaneFloating,
    1021 OpenCommandPaneOverlay,
    1022 SwitchTabTo,
    1023 SetTimeout,
    1024 ExecCmd,
    1025 PostMessageTo,
    1026 PostMessageToPlugin,
    1027 HideSelf,
    1028 ShowSelf,
    1029 SwitchToMode,
    1030 NewTabsWithLayout,
    1031 NewTab,
    1032 NewTabUnfocused,
    1033 NewTiledPaneInTab,
    1034 ToggleFloatingPanes,
    1035 NewPane,
    1036 GoToNextTab,
    1037 GoToPreviousTab,
    1038 Resize,
    1039 ResizeWithDirection,
    1040 FocusNextPane,
    1041 FocusPreviousPane,
    1042 FocusLastPane,
    1043 MoveFocus,
    1044 MoveFocusOrTab,
    1045 Detach,
    1046 EditScrollback,
    1047 Write,
    1048 WriteChars,
    1049 ToggleTab,
    1050 MovePane,
    1051 MovePaneWithDirection,
    1052 ClearScreen,
    1053 ScrollUp,
    1054 ScrollDown,
    1055 ScrollToTop,
    1056 ScrollToBottom,
    1057 PageScrollUp,
    1058 PageScrollDown,
    1059 ToggleFocusFullscreen,
    1060 ToggleFocusNoUiFullscreen,
    1061 TogglePaneFrames,
    1062 SetPaneFrameStyle,
    1063 TogglePaneEmbedOrEject,
    1064 UndoRenamePane,
    1065 CloseFocus,
    1066 ToggleActiveTabSync,
    1067 CloseFocusedTab,
    1068 UndoRenameTab,
    1069 QuitYinz,
    1070 PreviousSwapLayout,
    1071 NextSwapLayout,
    1072 GoToTabName,
    1073 FocusOrCreateTab,
    1074 GoToTab,
    1075 StartOrReloadPlugin,
    1076 CloseTerminalPane,
    1077 ClosePluginPane,
    1078 FocusTerminalPane,
    1079 FocusPluginPane,
    1080 RenameTerminalPane,
    1081 RenamePluginPane,
    1082 RenameTab,
    1083 ReportPanic,
    1084 RequestPluginPermissions,
    1085 SwitchSession,
    1086 DeleteDeadSession,
    1087 DeleteAllDeadSessions,
    1088 OpenTerminalInPlace,
    1089 OpenFileInPlace,
    1090 OpenCommandPaneInPlace,
    1091 SubscribePaneOutput,
    1092 AgentControl,
    1093 HttpRespond,
    1094 HttpAssets,
    1095 HttpPublish,
    1096 AgentView,
    1097 HttpSection,
    1098 GetHttpSections,
    1099 HttpAgentCard,
    1100 RunCommand,
    1101 WebRequest,
    1102 CancelWebRequest,
    1103 RenameSession,
    1104 Notify,
    1105 UnblockCliPipeInput,
    1106 BlockCliPipeInput,
    1107 CliPipeOutput,
    1108 MessageToPlugin,
    1109 DisconnectOtherClients,
    1110 KillSessions,
    1111 ScanHostFolder,
    1112 WatchFilesystem,
    1113 FsRead,
    1114 FsList,
    1115 FsMetadata,
    1116 FsWrite,
    1117 FsRemove,
    1118 FsCreateDir,
    1119 FsRename,
    1120 GrantPluginPermissions,
    1121 DumpSessionLayout,
    1122 CloseSelf,
    1123 NewTabsWithLayoutInfo,
    1124 Reconfigure,
    1125 HidePaneWithId,
    1126 ShowPaneWithId,
    1127 OpenCommandPaneBackground,
    1128 RerunCommandPane,
    1129 RunCommandInPane,
    1130 RestartAgentPane,
    1131 OpenPluginPaneInPlaceOfPaneId,
    1132 ResizePaneIdWithDirection,
    1133 EditScrollbackForPaneWithId,
    1134 GetPaneScrollback,
    1135 WriteToPaneId,
    1136 WriteCharsToPaneId,
    1137 SendSigintToPaneId,
    1138 SendSigkillToPaneId,
    1139 GetPanePid,
    1140 GetPaneRunningCommand,
    1141 GetPaneCwd,
    1142 GetPaneGitProbe,
    1143 MovePaneWithPaneId,
    1144 MovePaneWithPaneIdInDirection,
    1145 ClearScreenForPaneId,
    1146 ScrollUpInPaneId,
    1147 ScrollDownInPaneId,
    1148 ScrollToTopInPaneId,
    1149 ScrollToBottomInPaneId,
    1150 PageScrollUpInPaneId,
    1151 PageScrollDownInPaneId,
    1152 TogglePaneIdFullscreen,
    1153 TogglePaneEmbedOrEjectForPaneId,
    1154 CloseTabWithIndex,
    1155 BreakPanesToNewTab,
    1156 BreakPanesToTabWithIndex,
    1157 SwitchTabToId,
    1158 GoToTabWithId,
    1159 CloseTabWithId,
    1160 RenameTabWithId,
    1161 SetTabProjects,
    1162 SetProjectContext,
    1163 BreakPanesToTabWithId,
    1164 ReloadPlugin,
    1165 LoadNewPlugin,
    1166 RebindKeys,
    1167 RebindKeysGuarded,
    1168 SetInputLayer,
    1169 RegisterDefaultKeybindings,
    1170 RegisterAgentProvider,
    1171 GetAgentProviders,
    1172 RegisterProjectProvider,
    1173 GetProjectProviders,
    1174 SetCommands,
    1175 ReplyToCall,
    1176 CallCommand,
    1177 ValidateProjectMatch,
    1178 PublishProjectLocations,
    1179 ListClients,
    1180 ChangeHostFolder,
    1181 SetFloatingPanePinned,
    1182 StackPanes,
    1183 ArrangePanes,
    1184 ChangeFloatingPanesCoordinates,
    1185 ChangeOverlayCoordinates,
    1186 TogglePaneBorderless,
    1187 SetPaneBorderless,
    1188 OpenCommandPaneNearPlugin,
    1189 OpenCommandPaneInGitCheckoutNearPlugin,
    1190 OpenTerminalNearPlugin,
    1191 OpenTerminalFloatingNearPlugin,
    1192 OpenTerminalInPlaceOfPlugin,
    1193 OpenCommandPaneFloatingNearPlugin,
    1194 OpenCommandPaneInPlaceOfPlugin,
    1195 OpenFileNearPlugin,
    1196 OpenFileFloatingNearPlugin,
    1197 OpenFileInPlaceOfPlugin,
    1198 GroupAndUngroupPanes,
    1199 HighlightAndUnhighlightPanes,
    1200 RevealPaneWithId,
    1201 CloseMultiplePanes,
    1202 FloatMultiplePanes,
    1203 EmbedMultiplePanes,
    1204 SetSelfMouseSelectionSupport,
    1205 InterceptKeyPresses,
    1206 ClearKeyPressesIntercepts,
    1207 ReplacePaneWithExistingPane,
    1208 RunAction,
    1209 CopyToClipboard,
    1210 OpenUrl,
    1211 OverrideLayout,
    1212 SaveLayout,
    1213 DeleteLayout,
    1214 RenameLayout,
    1215 EditLayout,
    1216 GenerateRandomName,
    1217 DumpLayout,
    1218 ParseLayout,
    1219 GetLayoutDir,
    1220 GetUserPluginDir,
    1221 GetFocusedPaneInfo,
    1222 SaveSession,
    1223 CurrentSessionLastSavedTime,
    1224 GetPaneInfo,
    1225 SetPaneMetadata,
    1226 RemovePaneMetadata,
    1227 GetTabInfo,
    1228 GetSessionEnvironmentVariables,
    1229 GetPluginAliasConfiguration,
    1230 GetPluginIdsForUrl,
    1231 GetPluginInfo,
    1232 Pick,
    1233 GetPluginIdsForUrlWithConfiguration,
    1234 OpenCommandPaneInNewTab,
    1235 OpenPluginPaneInNewTab,
    1236 OpenEditorPaneInNewTab,
    1237 OpenCommandPaneInPlaceOfPaneId,
    1238 OpenTerminalPaneInPlaceOfPaneId,
    1239 OpenEditPaneInPlaceOfPaneId,
    1240 HideFloatingPanes,
    1241 ShowFloatingPanes,
    1242 SetPaneColor,
    1243 SetPaneRegexHighlights,
    1244 SetContextMenu,
    1245 ClearPaneHighlights,
    1246 OpenPluginPaneFloating,
    1247 GetSessionList,
    1248 UpdateYinz,
    1249 UpdateYinzPrerelease,
    1250 UpdateYinzFromSource,
    1251 YinzUpdateStatus,
    1252 GetSessionInventory,
    1253 SwitchSessionDestination,
    1254 GetSessionRun,
    1255 GetSavedGeneration,
    1256 KillConfirmedSessions,
    1257 DeleteConfirmedSession,
    1258 DisconnectConfirmedClients,
    1259 GetDisconnectTargets,
    1260 KillSessionsAndReply,
    1261 DeleteDeadSessionAndReply,
    1262 DeleteAllDeadSessionsAndReply,
    1263 FocusHostSession,
    1264 ListNotifications,
    1265 ResolveNotification,
    1266 WarpPaneToSession,
    1267 WarpPaneFromSession,
    1268 WarpTabToSession,
    1269 WarpTabFromSession,
    1270 ListOrphanedPanes,
    1271 AdoptOrphanedPane,
    1272 DataDefineEntity,
    1273 DataApply,
    1274 DataFetch,
    1275 DataCount,
    1276 DataWatch,
    1277 DataUnwatch,
    1278 DataCatalog,
    1279 SetPaneSubtitle,
    1280 SetPaneTitlePrefix,
    1281 TestPlugin,
    1282 CancelPluginTest,
    1283 CheckPlugin,
    1284 SetPaneAgent,
    1285 SetPaneAgentActivity,
    1286 SetPaneAgentRun,
    1287 ResolveProject,
    1288 ProjectConfigRead,
    1289 ProjectConfigWrite,
    1290 SpawnAgent,
    1291 SetQuitNotice,
    1292 SetPaneCloseGuard,
    1293 ReloadPluginByUrl,
    1294 ReadPluginLog,
    1295 GetLocalUtcOffset,
    1296 GetLocalTime,
    1297 GetConfigurationRevision,
    1298 PutContextMenuEntry,
    1299 RemoveContextMenuEntry,
    1300 PutStatusSegment,
    1301 RemoveStatusSegment,
    1302 ActivateStatusSegment
}

use wire::controls::{Direct, DirectValue};
use Direction::{HostToRunner, RunnerToHost};

pub(super) const SUCCESS: u16 = 1000;
pub(super) const ERROR: u16 = 2000;

#[derive(Clone, Copy)]
pub(super) enum Route {
    Raw,
    RawSuccess,
    RawError,
    Event(bool, EventType),
    Command(CommandType),
    Success(CommandType),
    Error(CommandType),
    Finished(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Individual<'a> {
    pub(super) key: (u16, u16),
    pub(super) body: Body<'a>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Body<'a> {
    Raw(RequestHeader<'a>, Json<'a>),
    RawSuccess(ReplyHeader, Json<'a>),
    RawError(ReplyHeader, &'a str),
    Panes(bool, Call<'a>, ManifestV1<'a>),
    Event(bool, DeliveryV6<'a>),
    ProvidersChanged(bool, Call<'a>, ProvidersV2<'a>),
    Register(RequestHeader<'a>, Box<AgentProviderV2<'a>>),
    Providers(CommandType, ReplyHeader, ProvidersV2<'a>),
    Command(CommandType, RequestHeader<'a>, RequestBody<'a>),
    Success(CommandType, ReplyHeader, SuccessBody<'a>),
    Error(CommandType, ReplyHeader, &'a str),
    Finished(Terminal<'a>),
}

fn family(kind: CommandType) -> &'static str {
    if Control::covers(kind) {
        "Control"
    } else if ConfigCommand::supports(kind) {
        "Configuration"
    } else if ServiceCommand::supports(kind) {
        "Service"
    } else {
        "Direct"
    }
}

fn model(kind: CommandType) -> &'static str {
    if ServiceCommand::supports(kind) {
        // Services have command-specific tags, even for unit results.
        command_name(kind)
    } else if Control::covers(kind) {
        ControlValue::name(kind)
    } else if ConfigCommand::supports(kind) {
        ConfigSuccess::name(kind)
    } else {
        callback::direct_model(kind)
    }
}

fn command_layout(kind: CommandType, out: &mut String) {
    let family = family(kind);
    let name = command_name(kind);
    RequestHeader::write_layout(out);
    out.push(';');
    RequestBody::enclosing(family, out, |out| match family {
        "Control" => Control::branch(name, out),
        "Configuration" => ConfigCommand::branch(name, out),
        "Service" => ServiceCommand::branch(name, out),
        _ => Direct::branch(name, out),
    });
    match kind {
        CommandType::Subscribe | CommandType::Unsubscribe => out.push_str(";set:unique-update-ids"),
        CommandType::Write | CommandType::WriteToPaneId => {
            use std::fmt::Write;
            write!(out, ";bytes:max={}", yinz_types::compact_bytes::MAX_BYTES)
                .expect("write to string");
        },
        _ => out.push_str(";native"),
    }
}

fn success_layout(kind: CommandType, out: &mut String) {
    let family = family(kind);
    let model = model(kind);
    ReplyHeader::write_layout(out);
    out.push(';');
    SuccessBody::enclosing(family, out, |out| {
        match family {
            "Control" => ControlValue::branch(model, out),
            "Configuration" => ConfigSuccess::branch(model, out),
            "Service" => ServiceSuccess::branch(model, out),
            _ => DirectValue::branch(model, out),
        }
        let adapter = match crate::reply_model(&kind) {
            crate::ReplyModel::Configuration => RANGE_ADAPTER,
            crate::ReplyModel::SessionList => DURATION_ADAPTER,
            _ => return,
        };
        out.push(';');
        out.push_str(adapter);
    });
}

fn event_layout(kind: EventType, out: &mut String) {
    use EventType::*;
    let name = event_name(kind);
    Call::write_layout(out);
    out.push(';');
    match kind {
        PluginDataChanged => EventV6::branch(name, out),
        _ => EventV6::enclosing("Previous", out, |out| match kind {
            PaneUpdate | ModeUpdate | InitialKeybinds | UserAction | ActionComplete => {
                EventV5::branch(name, out);
            },
            _ => EventV5::enclosing("Report", out, |out| {
                Report::branch(name, out);
                match kind {
                    Timer => out.push_str(";finite-f64-bits"),
                    SessionUpdate => {
                        out.push(';');
                        out.push_str(DURATION_ADAPTER);
                    },
                    _ => (),
                }
            }),
        }),
    }
}

fn pair_layout<'a, A: Wire<'a>, B: Wire<'a>>(out: &mut String) {
    A::write_layout(out);
    out.push(';');
    B::write_layout(out);
}

const ACTION_EVENTS: [EventType; 4] = [
    EventType::ModeUpdate,
    EventType::UserAction,
    EventType::ActionComplete,
    EventType::InitialKeybinds,
];
const ACTION_COMMANDS: [CommandType; 5] = [
    CommandType::RunAction,
    CommandType::RebindKeys,
    CommandType::RebindKeysGuarded,
    CommandType::SetInputLayer,
    CommandType::SetContextMenu,
];

/// Whether revision 2 of this message replaces ActionV1 with ActionV2 and changes nothing else.
pub(super) fn carries_actions(id: u16) -> bool {
    ACTION_EVENTS.iter().any(|kind| {
        [false, true]
            .map(|worker| event_id(*kind, worker))
            .contains(&id)
    }) || ACTION_COMMANDS.iter().any(|kind| command_id(*kind) == id)
}

/// Only the selected leaf contributes to a message identity. Shared record
/// and nested enum layouts are expanded by the same code as the wire reader.
fn layout(entry: &Definition, out: &mut String) {
    match entry.route.expect("individual message route") {
        Route::Finished(outcome) => {
            let mut branch = String::new();
            Outcome::branch(outcome, &mut branch);
            out.push_str(&Terminal::layout().replace(&Outcome::layout(), &branch));
        },
        Route::Raw => pair_layout::<RequestHeader, Json>(out),
        Route::RawSuccess => pair_layout::<ReplyHeader, Json>(out),
        Route::RawError | Route::Error(_) => pair_layout::<ReplyHeader, &str>(out),
        Route::Event(_, EventType::PaneUpdate) if entry.revision == 1 => {
            pair_layout::<Call, ManifestV1>(out);
        },
        Route::Event(_, EventType::AgentProvidersChanged) if entry.revision == 2 => {
            pair_layout::<Call, ProvidersV2>(out);
        },
        Route::Command(CommandType::RegisterAgentProvider) if entry.revision == 2 => {
            pair_layout::<RequestHeader, AgentProviderV2>(out);
        },
        Route::Success(_) if entry.revision == 2 => pair_layout::<ReplyHeader, ProvidersV2>(out),
        Route::Event(_, kind) => event_layout(kind, out),
        Route::Command(kind) => command_layout(kind, out),
        Route::Success(kind) => success_layout(kind, out),
    }
    if entry.revision == 2 && carries_actions(entry.id) {
        later_layout(out);
    }
}

pub static MESSAGES: LazyLock<Vec<Entry>> =
    LazyLock::new(|| DEFINITIONS.iter().map(Definition::expand).collect());

pub(super) static DEFINITIONS: LazyLock<Vec<Definition>> = LazyLock::new(|| {
    let mut entries = Vec::new();
    let mut add = |id, name, revision, route, required| {
        let direction = match route {
            Route::Raw | Route::Command(_) | Route::Finished(_) => RunnerToHost,
            _ => HostToRunner,
        };
        entries.push(Definition {
            id,
            name,
            revision,
            direction,
            required,
            route: Some(route),
            layout,
            decode: |entry, r| Individual::read(entry, r),
        });
    };
    for (id, name, outcome, required) in [
        (30, "Finished.Unit", "Unit", true),
        (31, "Finished.Frame", "Frame", false),
        (32, "Finished.Unchanged", "Unchanged", false),
        (33, "Finished.Status", "Status", true),
        (34, "Finished.Pane", "Pane", false),
        (35, "Finished.Names", "Names", false),
        (36, "Finished.Error", "Error", true),
    ] {
        add(id, name, 1, Route::Finished(outcome), required);
    }
    add(40, "Raw", 1, Route::Raw, false);
    add(41, "Success.Raw", 1, Route::RawSuccess, false);
    add(42, "Error.Raw", 1, Route::RawError, false);
    for worker in [false, true] {
        for &(kind, parent, child) in EVENTS {
            let id = event_id(kind, worker);
            let title = if worker { child } else { parent };
            let route = Route::Event(worker, kind);
            add(id, title, 1, route, false);
            if matches!(
                kind,
                EventType::PaneUpdate | EventType::AgentProvidersChanged
            ) || carries_actions(id)
            {
                add(id, title, 2, route, false);
            }
        }
    }
    for &(kind, name, success, error) in COMMANDS {
        let id = command_id(kind);
        add(id, name, 1, Route::Command(kind), false);
        add(id + SUCCESS, success, 1, Route::Success(kind), false);
        if kind == CommandType::RegisterAgentProvider || carries_actions(id) {
            add(id, name, 2, Route::Command(kind), false);
        }
        if crate::reply_model(&kind) == crate::ReplyModel::AgentProviders {
            add(id + SUCCESS, success, 2, Route::Success(kind), false);
        }
        add(id + ERROR, error, 1, Route::Error(kind), false);
    }
    entries.sort_unstable_by_key(|e| (e.id, e.revision));
    let ids = super::DEFINITIONS
        .iter()
        .chain(&entries)
        .filter(|e| e.revision == 1)
        .map(|e| e.id)
        .collect::<Vec<_>>();
    check_ids(&ids).expect("unique message IDs");
    entries.shrink_to_fit();
    entries
});

impl<'a> Individual<'a> {
    fn read(entry: &Definition, r: &mut Reader<'a>) -> Result<Packet<'a>> {
        let body = match entry.route.context("missing message route")? {
            Route::Raw => Body::Raw(RequestHeader::read(r, 0)?, Json::read(r, 0)?),
            Route::RawSuccess => Body::RawSuccess(ReplyHeader::read(r, 0)?, Json::read(r, 0)?),
            Route::RawError => Body::RawError(ReplyHeader::read(r, 0)?, <&str>::read(r, 0)?),
            Route::Command(CommandType::RegisterAgentProvider) if entry.revision == 2 => {
                Body::Register(RequestHeader::read(r, 0)?, Box::read(r, 0)?)
            },
            Route::Success(kind) if entry.revision == 2 => {
                Body::Providers(kind, ReplyHeader::read(r, 0)?, Vec::read(r, 0)?)
            },
            Route::Event(worker, EventType::AgentProvidersChanged) if entry.revision == 2 => {
                Body::ProvidersChanged(worker, Call::read(r, 0)?, Vec::read(r, 0)?)
            },
            Route::Command(kind) => {
                Body::Command(kind, RequestHeader::read(r, 0)?, RequestBody::read(r, 0)?)
            },
            Route::Success(kind) => {
                Body::Success(kind, ReplyHeader::read(r, 0)?, SuccessBody::read(r, 0)?)
            },
            Route::Error(kind) => Body::Error(kind, ReplyHeader::read(r, 0)?, <&str>::read(r, 0)?),
            Route::Finished(_) => Body::Finished(Terminal::read(r, 0)?),
            Route::Event(worker, EventType::PaneUpdate) if entry.revision == 1 => {
                Body::Panes(worker, Call::read(r, 0)?, ManifestV1::read(r, 0)?)
            },
            Route::Event(worker, _) => Body::Event(worker, DeliveryV6::read(r, 0)?),
        };
        let message = Self {
            key: (entry.id, entry.revision),
            body,
        };
        message.validate(entry)?;
        Ok(Packet::Individual(Box::new(message)))
    }

    fn validate(&self, entry: &Definition) -> Result<()> {
        let valid = match (&self.body, entry.route) {
            (Body::Raw(h, _), Some(Route::Raw)) => {
                h.success == (41, 1) && h.error == (42, 1) && h.completions.is_empty()
            },
            (Body::RawSuccess(h, _), Some(Route::RawSuccess))
            | (Body::RawError(h, _), Some(Route::RawError)) => h.command == 40,
            (Body::Register(..), Some(Route::Command(expected))) => {
                expected == CommandType::RegisterAgentProvider && entry.revision == 2
            },
            (Body::Providers(kind, header, _), Some(Route::Success(expected))) => {
                *kind == expected
                    && header.command == command_id(expected)
                    && crate::reply_model(&expected) == crate::ReplyModel::AgentProviders
                    && entry.revision == 2
            },
            (
                Body::ProvidersChanged(worker, ..),
                Some(Route::Event(role, EventType::AgentProvidersChanged)),
            ) => *worker == role && entry.revision == 2,
            (Body::Command(kind, _, body), Some(Route::Command(expected))) => {
                let name = match body {
                    RequestBody::Control(c) => c.case(),
                    RequestBody::Configuration(c) => c.case(),
                    RequestBody::Service(c) => c.case(),
                    RequestBody::Direct(c) => c.case(),
                };
                *kind == expected
                    && body.case() == family(expected)
                    && name == entry.name
                    && (entry.revision == 1 || entry.revision == 2 && carries_actions(entry.id))
            },
            (Body::Success(kind, header, body), Some(Route::Success(expected))) => {
                let name = match body {
                    SuccessBody::Control(c) => c.case(),
                    SuccessBody::Configuration(c) => c.case(),
                    SuccessBody::Service(c) => c.case(),
                    SuccessBody::Direct(c) => c.case(),
                };
                *kind == expected
                    && header.command == command_id(expected)
                    && body.case() == family(expected)
                    && name == model(expected)
                    && entry.revision == 1
            },
            (Body::Error(kind, h, _), Some(Route::Error(expected))) => {
                *kind == expected && h.command == command_id(expected)
            },
            (Body::Finished(f), Some(Route::Finished(name))) => f.value.case() == name,
            (Body::Panes(worker, ..), Some(Route::Event(role, EventType::PaneUpdate))) => {
                *worker == role && entry.revision == 1
            },
            (Body::Event(worker, d), Some(Route::Event(role, kind))) => {
                let branch = match &d.event {
                    EventV6::Previous(EventV5::Report(r)) => r.case(),
                    EventV6::Previous(EventV5::PluginDataChanged(_)) => {
                        anyhow::bail!("legacy data delivery")
                    },
                    EventV6::Previous(e) => e.case(),
                    EventV6::PluginDataChanged(_) => "PluginDataChanged",
                };
                *worker == role
                    && event_name(kind) == branch
                    && match kind {
                        EventType::PaneUpdate => entry.revision == 2,
                        _ if carries_actions(entry.id) => entry.revision <= 2,
                        _ => entry.revision == 1,
                    }
            },
            _ => false,
        };
        ensure!(valid, "message ID and payload disagree");
        Ok(())
    }

    pub(super) fn encode(&self, entry: &Definition) -> Result<Vec<u8>> {
        self.validate(entry)?;
        match &self.body {
            Body::Raw(h, j) => encode_pair(entry, (h, j)),
            Body::RawSuccess(h, j) => encode_pair(entry, (h, j)),
            Body::RawError(h, e) => encode_pair(entry, (h, e)),
            Body::Panes(_, c, p) => encode_pair(entry, (c, p)),
            Body::Event(_, d) => encode_body(entry, d),
            Body::ProvidersChanged(_, c, p) => encode_pair(entry, (c, p)),
            Body::Register(h, p) => encode_pair(entry, (h, p)),
            Body::Providers(_, h, p) => encode_pair(entry, (h, p)),
            Body::Command(_, h, c) => encode_pair(entry, (h, c)),
            Body::Success(_, h, s) => encode_pair(entry, (h, s)),
            Body::Error(_, h, e) => encode_pair(entry, (h, e)),
            Body::Finished(f) => encode_body(entry, f),
        }
    }
}

fn encode_pair<'a, A: Wire<'a>, B: Wire<'a>>(
    entry: &Definition,
    pair: (&A, &B),
) -> Result<Vec<u8>> {
    let mut budget = Budget::for_message(entry.id, entry.revision);
    pair.0.check(&mut budget, 0)?;
    pair.1.check(&mut budget, 0)?;
    encode_checked(entry, &pair)
}

impl Codec {
    /// The actions that this runner sees as NoOp in its keybindings. The negotiation is the same
    /// for a parent and its workers, which run one program.
    pub fn hidden_actions(&self) -> &'static [ActionKind] {
        match self {
            Self::Postcard(n) => n.hidden_actions(event_id(EventType::InitialKeybinds, false)),
            Self::Json => &[],
        }
    }

    /// A worker cannot determine the parent's independently selected updates.
    pub fn supports_update(&self, kind: EventType) -> bool {
        match self {
            Self::Postcard(n) => n.revision(event_id(kind, false)).is_some(),
            Self::Json => true,
        }
    }
}

impl Negotiated {
    pub(super) fn raw_paths(&self) -> Result<()> {
        for id in [40, 41, 42] {
            self.selected(id)?;
        }
        Ok(())
    }
    pub(super) fn selected(&self, id: u16) -> Result<(u16, u16)> {
        self.revision(id)
            .map(|rev| (id, rev))
            .with_context(|| format!("missing negotiated message {id}"))
    }
    /// The actions that this message's selected revision cannot carry.
    pub(super) fn hidden_actions(&self, id: u16) -> &'static [ActionKind] {
        if carries_actions(id) && self.has(id, 1) {
            &LATER_ACTIONS
        } else {
            &[]
        }
    }
    pub(super) fn message(&self, id: u16, body: Body<'_>) -> Result<Vec<u8>> {
        let key = self.selected(id)?;
        let direction = match body {
            Body::Raw(..) | Body::Command(..) | Body::Register(..) | Body::Finished(_) => {
                RunnerToHost
            },
            _ => HostToRunner,
        };
        self.encode(
            direction,
            &Packet::Individual(Box::new(Individual { key, body })),
        )
    }
}

impl Negotiated {
    // A Render without either possible success, for example, must never
    // reach the guest. Apply this to both encoding and decoding.
    pub(super) fn check_terminal(&self, id: u16) -> Result<()> {
        self.selected(36)?;
        match id {
            13 => {
                self.selected(31)?;
                self.selected(32)?;
            },
            17 => {
                self.selected(34)?;
            },
            18 => {
                self.selected(35)?;
            },
            11 => {
                self.selected(33)?;
            },
            _ => {
                self.selected(30)?;
            },
        }
        Ok(())
    }
}
