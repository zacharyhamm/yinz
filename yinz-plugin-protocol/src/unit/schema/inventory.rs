use super::*;
use crate::reply_model;
use yinz_types::data::CommandType;

// Independently reviewed #398 groups. U = unit, N = newtype, T = tuple,
// O = named fields. Keep this inventory independent of the generator.
const GROUPS: &[(&str,&str)] = &[
    ("Boolean","SetPaneMetadata:T RemovePaneMetadata:T SaveSession:U SaveLayout:O DeleteLayout:O
        RenameLayout:O EditLayout:O ShowFloatingPanes:O HideFloatingPanes:O
        DeleteDeadSessionAndReply:N DeleteAllDeadSessionsAndReply:U KillSessionsAndReply:N KillConfirmedSessions:N DeleteConfirmedSession:T
        DataUnwatch:O FsWrite:O FsRemove:O FsCreateDir:O FsRename:O"),
    ("String","GetSessionRun:N GetSavedGeneration:N GetYinzVersion:U GetUserPluginDir:U GetLayoutDir:U GetLocalTime:O GetPaneCwd:O DumpLayout:N
        WarpPaneToSession:O WarpPaneFromSession:O WarpTabToSession:O WarpTabFromSession:O
        AdoptOrphanedPane:O ReadPluginLog:O GenerateRandomName:U GetConfigurationRevision:U"),
    ("NullableString","GetClientTimezone:O"),
    ("Strings","GetPaneRunningCommand:O"),
    ("StringMap","GetSessionEnvironmentVariables:U GetPluginAliasConfiguration:N"),
    ("Signed","GetPanePid:O"),
    ("NullableSigned","GetLocalUtcOffset:O"),
    ("Unsigned","DataCount:O"),
    ("NullableUnsigned","CurrentSessionLastSavedTime:U"),
    ("Clients","DisconnectConfirmedClients:N GetDisconnectTargets:U"),
    ("Plugins","GetPluginIdsForUrl:N GetPluginIdsForUrlWithConfiguration:O"),
    ("NullableTabId","NewTab:O NewTabUnfocused:O FocusOrCreateTab:N BreakPanesToNewTab:T
        BreakPanesToTabWithIndex:T BreakPanesToTabWithId:T"),
    ("TabIds","NewTabsWithLayout:N NewTabsWithLayoutInfo:N"),
    ("NewTabPane","OpenPluginPaneInNewTab:O OpenEditorPaneInNewTab:T"),
    ("NullableNewTabPane","OpenCommandPaneInNewTab:T"),
    ("PluginIds","GetPluginIds:U"),
    ("PluginInfo","GetPluginInfo:N"),
    ("PluginCheck","CheckPlugin:O"),
    ("CellPixelSize","GetCellPixelSize:U"),
    ("FocusedPaneInfo","GetFocusedPaneInfo:U"),
    ("PaneInfo","GetPaneInfo:N"),
    ("TabInfo","GetTabInfo:N"),
    ("Scrollback","GetPaneScrollback:O"),
    ("PaneTabs","PaneTabs:N"),
    ("Multipane","UpdateMultipane:N"),
    ("NullableMultipane","CreateMultipane:N ReplaceMultipaneChild:N"),
    ("LayoutMetadata","ParseLayout:N"),
    ("DumpSessionLayout","DumpSessionLayout:O"),
    ("SessionList","GetSessionList:U"),
    ("Inventory","GetSessionInventory:N"),
    ("SessionSwitch","SwitchSessionDestination:N"),
    ("OrphanedPanes","ListOrphanedPanes:U"),
    ("Notifications","ListNotifications:U"),
    ("AgentProviders","RegisterAgentProvider:N GetAgentProviders:U"),
    ("ProjectProviders","RegisterProjectProvider:N GetProjectProviders:U"),
    ("ResolvedProject","ResolveProject:O"),
    ("ValidatedProjectMatch","ValidateProjectMatch:N"),
    ("Configuration","InspectConfiguration:N EditConfiguration:N"),
    ("Rebind","RebindKeysGuarded:O"),
    ("ProjectConfig","ProjectConfigRead:O ProjectConfigWrite:O"),
    ("DataSchema","DataDefineEntity:O"),
    ("DataApply","DataApply:O"),
    ("FsList","FsList:O"),
    ("FsMetadata","FsMetadata:O"),
    ("WebSections","GetHttpSections:U"),
    ("Pick","Pick:N"),
    ("LaunchNullableTerminal","OpenFile:T OpenFileFloating:T OpenFileInPlace:T OpenFileNearPlugin:T
        OpenFileFloatingNearPlugin:T OpenFileInPlaceOfPlugin:T OpenTerminal:N
        OpenTerminalFloating:T OpenTerminalInPlace:N OpenTerminalNearPlugin:N
        OpenTerminalFloatingNearPlugin:T OpenTerminalInPlaceOfPlugin:T
        OpenTerminalPaneInPlaceOfPaneId:T OpenEditPaneInPlaceOfPaneId:T OpenCommandPane:T
        OpenCommandPaneFloating:T OpenCommandPaneOverlay:T OpenCommandPaneInPlace:T
        OpenCommandPaneNearPlugin:T OpenCommandPaneFloatingNearPlugin:T
        OpenCommandPaneInPlaceOfPlugin:T OpenCommandPaneBackground:T
        OpenCommandPaneInPlaceOfPaneId:T NewTiledPaneInTab:O"),
    ("LaunchTerminal","OpenCommandPaneInGitCheckoutNearPlugin:T"),
    ("LaunchNullablePlugin","OpenPluginPaneFloating:O"),
    ("LaunchPlugin","OpenPluginPaneInPlaceOfPaneId:O"),
    ("LaunchSpawnAgent","SpawnAgent:O"),
    ("LaunchRestartAgentPane","RestartAgentPane:O"),
    ("FsRead","FsRead:O"),
    ("DataFetch","DataFetch:O"),
    ("DataWatch","DataWatch:O"),
    ("DataCatalog","DataCatalog:O"),
    ("GitProbe","GetPaneGitProbe:O"),
    ("Unit","PutContextMenuEntry:N RemoveContextMenuEntry:N PutStatusSegment:N RemoveStatusSegment:N ActivateStatusSegment:N CommandPalette:N Subscribe:N Unsubscribe:N SetSelectable:N ShowCursor:N SwitchTabTo:N
        SetTimeout:N ExecCmd:N PostMessageTo:N PostMessageToPlugin:N HideSelf:U ShowSelf:N
        SwitchToMode:N ToggleFloatingPanes:O NewPane:U GoToNextTab:U GoToPreviousTab:U Resize:N
        ResizeWithDirection:N FocusNextPane:U FocusPreviousPane:U FocusLastPane:U MoveFocus:N
        MoveFocusOrTab:N Detach:U EditScrollback:U Write:N WriteChars:N ToggleTab:U MovePane:U
        MovePaneWithDirection:N ClearScreen:U ScrollUp:U ScrollDown:U ScrollToTop:U
        ScrollToBottom:U PageScrollUp:U PageScrollDown:U ToggleFocusFullscreen:U
        ToggleFocusNoUiFullscreen:U TogglePaneFrames:U SetPaneFrameStyle:N TogglePaneEmbedOrEject:U
        UndoRenamePane:U CloseFocus:U ToggleActiveTabSync:U CloseFocusedTab:U UndoRenameTab:U
        QuitYinz:U PreviousSwapLayout:U NextSwapLayout:U GoToTabName:N GoToTab:N
        StartOrReloadPlugin:N CloseTerminalPane:N ClosePluginPane:N FocusTerminalPane:T
        FocusPluginPane:T RenameTerminalPane:T RenamePluginPane:T RenameTab:T ReportPanic:N
        RequestPluginPermissions:N SwitchSession:N DeleteDeadSession:N DeleteAllDeadSessions:U
        SubscribePaneOutput:N AgentControl:O HttpRespond:O HttpAssets:O HttpPublish:O AgentView:O
        HttpSection:O HttpAgentCard:N
        RunCommand:T WebRequest:T CancelWebRequest:N RenameSession:N Notify:T UnblockCliPipeInput:N
        BlockCliPipeInput:N CliPipeOutput:T MessageToPlugin:N DisconnectOtherClients:U
        KillSessions:N ScanHostFolder:N WatchFilesystem:U GrantPluginPermissions:O CloseSelf:U
        Reconfigure:T HidePaneWithId:N ShowPaneWithId:T RerunCommandPane:N RunCommandInPane:O
        ResizePaneIdWithDirection:T EditScrollbackForPaneWithId:N WriteToPaneId:T
        WriteCharsToPaneId:T SendSigintToPaneId:N SendSigkillToPaneId:N MovePaneWithPaneId:N
        MovePaneWithPaneIdInDirection:T ClearScreenForPaneId:N ScrollUpInPaneId:N
        ScrollDownInPaneId:N ScrollToTopInPaneId:N ScrollToBottomInPaneId:N PageScrollUpInPaneId:N
        PageScrollDownInPaneId:N TogglePaneIdFullscreen:N TogglePaneEmbedOrEjectForPaneId:N
        CloseTabWithIndex:N SwitchTabToId:N GoToTabWithId:N CloseTabWithId:N RenameTabWithId:T
        SetTabProjects:N SetProjectContext:T ReloadPlugin:N LoadNewPlugin:O RebindKeys:O
        SetInputLayer:O
        RegisterDefaultKeybindings:N PublishProjectLocations:N SetCommands:N ReplyToCall:O CallCommand:O
        ListClients:U
        ChangeHostFolder:N
        SetFloatingPanePinned:T StackPanes:N ArrangePanes:N ChangeFloatingPanesCoordinates:N
        ChangeOverlayCoordinates:O TogglePaneBorderless:N SetPaneBorderless:T
        GroupAndUngroupPanes:T HighlightAndUnhighlightPanes:T RevealPaneWithId:T
        CloseMultiplePanes:N FloatMultiplePanes:N EmbedMultiplePanes:N
        SetSelfMouseSelectionSupport:N InterceptKeyPresses:U ClearKeyPressesIntercepts:U
        ReplacePaneWithExistingPane:T RunAction:T CopyToClipboard:N OpenUrl:N OverrideLayout:T SetPaneColor:T
        SetPaneRegexHighlights:T SetContextMenu:O ClearPaneHighlights:N UpdateYinz:U
        UpdateYinzPrerelease:U UpdateYinzFromSource:U YinzUpdateStatus:U FocusHostSession:U
        ResolveNotification:O SetPaneSubtitle:O SetPaneTitlePrefix:O TestPlugin:O
        CancelPluginTest:N SetPaneAgent:O SetPaneAgentActivity:O SetPaneAgentRun:O SetQuitNotice:O
        SetPaneCloseGuard:O ReloadPluginByUrl:N"),
];

pub(super) fn model_name(command: &CommandType) -> String {
    match reply_model(command) {
        crate::ReplyModel::Launch(kind) => format!("Launch{kind:?}"),
        model => format!("{model:?}"),
    }
}

fn rows<'a>(text: &'a str, name: &str) -> BTreeSet<&'a str> {
    let block = text
        .split_once(&format!("interface {name} {{\n"))
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    let mut tags = BTreeSet::new();
    for row in block
        .lines()
        .map(str::trim)
        .filter(|s| !s.starts_with("/**"))
    {
        let tag = row.split_once(": ").unwrap().0;
        assert!(tags.insert(tag), "{name} duplicate {tag}");
    }
    tags
}

fn verify(document: &Value, guide: &str) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    let mut expected = BTreeMap::new();
    let mut models = BTreeSet::new();
    for &(model, group) in GROUPS {
        ensure!(models.insert(format!("#/definitions/Reply{model}")));
        for item in group.split_whitespace() {
            let (tag, form) = item.split_once(':').unwrap();
            ensure!(
                expected.insert(tag, (model, form)).is_none(),
                "duplicate fixture {tag}"
            );
        }
    }
    ensure!(expected.len() == 303 && models.len() == 58);
    ensure!(expected.values().filter(|(m, _)| *m == "Unit").count() == 175);
    ensure!(
        expected
            .values()
            .filter(|(m, _)| m.starts_with("Launch"))
            .count()
            == 29
    );
    for (form, count) in [("U", 61), ("N", 112), ("T", 56), ("O", 74)] {
        ensure!(expected.values().filter(|(_, f)| *f == form).count() == count);
    }
    let defs = &document["definitions"];
    let lookup = defs["CommandReplies"]["properties"].as_object().unwrap();
    let mut kinds = BTreeSet::new();
    for command in CommandType::iter() {
        let tag = json!(command);
        let name = tag.as_str().unwrap();
        let &(model, _) = expected
            .get(name)
            .with_context(|| format!("unreviewed {name}"))?;
        ensure!(kinds.insert(name.to_owned()), "duplicate {name}");
        ensure!(model_name(&command) == model, "wrong selection {name}");
        ensure!(
            lookup.get(name) == Some(&json!({"$ref":format!("#/definitions/Reply{model}")})),
            "wrong reply {name}"
        );
    }
    ensure!(kinds.len() == 303 && lookup.len() == 303);
    let union = defs["GrantedSuccess"]["anyOf"].as_array().unwrap();
    ensure!(
        union.len() == 58
            && union
                .iter()
                .map(|v| v["$ref"].as_str().unwrap().to_owned())
                .collect::<BTreeSet<_>>()
                == models
    );
    let mut seen = BTreeSet::new();
    for branch in defs["PluginCommand"]["oneOf"].as_array().unwrap() {
        if let Some(fields) = branch["properties"].as_object() {
            ensure!(branch["additionalProperties"] == false && fields.len() == 1);
            let (name, payload) = fields.iter().next().unwrap();
            ensure!(
                branch["required"] == json!([name]) && seen.insert(name.as_str()),
                "duplicate {name}"
            );
            ensure!(
                payload.as_object().is_some_and(|o| !o.is_empty())
                    || (payload == true
                        && matches!(
                            name.as_str(),
                            "ValidateProjectMatch" | "PublishProjectLocations"
                        )),
                "untyped {name}"
            );
            let form = if payload.get("properties").is_some() {
                "O"
            } else if payload["items"].is_array() && payload["type"] == "array" {
                let len = payload["items"].as_array().unwrap().len();
                ensure!(payload["minItems"] == len && payload["maxItems"] == len);
                "T"
            } else {
                "N"
            };
            ensure!(
                expected.get(name.as_str()).map(|t| t.1) == Some(form),
                "wrong {name} form {form}"
            );
        } else {
            let units = branch["enum"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(&branch["const"]));
            for unit in units {
                let tag = unit.as_str().unwrap();
                ensure!(
                    seen.insert(tag) && expected.get(tag).map(|t| t.1) == Some("U"),
                    "unexpected unit {tag}"
                );
            }
        }
    }
    ensure!(
        seen.len() == 303
            && seen == rows(guide, "CommandArgs")
            && seen == rows(guide, "CommandReplies")
    );
    let mut events = BTreeSet::new();
    for event in EventType::iter() {
        ensure!(events.insert(json!(event).as_str().unwrap().to_string()));
    }
    let payloads = rows(guide, "EventPayloads");
    let units = guide
        .split_once("type UnitEvent = ")
        .unwrap()
        .1
        .split_once(';')
        .unwrap()
        .0;
    ensure!(
        units
            == r#""BeforeClose" | "ConfigWasWrittenToDisk" | "InputReceived" | "SystemClipboardFailure""#
    );
    ensure!(events.len() == 66 && payloads.len() == 62);
    for unit in units.split(" | ") {
        ensure!(events.remove(unit.trim_matches('"')));
    }
    ensure!(events.iter().map(String::as_str).collect::<BTreeSet<_>>() == payloads);
    Ok(())
}

pub(super) fn inventory() {
    let permissions = GUIDE
        .split_once("type Permission =")
        .unwrap()
        .1
        .split_once(';')
        .unwrap()
        .0
        .split('|')
        .skip(1)
        .map(|value| serde_json::from_str::<String>(value.trim()).unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(permissions, tags("PermissionType"));
    let fresh = schema::document().unwrap();
    let generated = schema::docs::tables(&fresh).unwrap();
    for region in &generated {
        assert!(
            GUIDE.contains(region),
            "stale {}",
            region.lines().next().unwrap()
        );
    }
    let tables = generated.join("\n");
    verify(&fresh, &tables).unwrap();
    verify(&DOCUMENT, GUIDE).unwrap();
    assert_eq!(
        fresh["definitions"]["PluginCommand"],
        DOCUMENT["definitions"]["PluginCommand"]
    );
    assert_eq!(
        fresh["definitions"]["CommandReplies"],
        DOCUMENT["definitions"]["CommandReplies"]
    );
    let branches = &fresh["definitions"]["PluginCommand"]["oneOf"];
    for extra in [
        None,
        Some(branches[0].clone()),
        Some(json!({"type":"string","const":"FutureCommand"})),
    ] {
        let mut altered = fresh.clone();
        let list = altered["definitions"]["PluginCommand"]["oneOf"]
            .as_array_mut()
            .unwrap();
        if let Some(extra) = extra {
            list.push(extra)
        } else {
            list.pop();
        }
        assert!(verify(&altered, &tables).is_err());
    }
    for (a, b) in [
        ("Write", "FsRead"),
        ("GetDisconnectTargets", "GetPluginIdsForUrl"),
    ] {
        let mut altered = fresh.clone();
        let refs = &mut altered["definitions"]["CommandReplies"]["properties"];
        let other = refs[b].clone();
        refs[b] = refs[a].take();
        refs[a] = other;
        assert!(verify(&altered, &tables).is_err());
    }
}
