//! Native projections for the original model-bound callbacks.
use super::*;
use std::collections::HashSet;
use yinz_types::{
    authoring as a, command_palette as palette, notifications, plugin_commands, units,
};

mod menu;
use menu::PaletteCommand;

impl<'a> Project<'a, ids::HostId> for &'a str {
    fn project(id: &'a ids::HostId) -> Result<Self> {
        Ok(id.as_str())
    }
    fn guest(self) -> Result<ids::HostId> {
        Ok(self.into())
    }
}
identity!(i64, units::SignedUnixMillis);
integer!(i32, i16);

// Subscription sets use the same stable numbers as parent Update messages.
impl Project<'_, HashSet<d::EventType>> for Vec<u16> {
    fn project(events: &HashSet<d::EventType>) -> Result<Self> {
        let mut ids = events
            .iter()
            .map(|e| crate::postcard::messages::event_id(*e, false))
            .collect::<Vec<_>>();
        ids.sort_unstable();
        Ok(ids)
    }
    fn guest(self) -> Result<HashSet<d::EventType>> {
        let mut events = HashSet::new();
        for id in self {
            ensure!(
                events.insert(crate::postcard::messages::subscription(id)?),
                "duplicate subscription"
            );
        }
        Ok(events)
    }
}
impl SequenceItem for u16 {
    const MIN_SIZE: usize = 1;
}

choices!(Grant => d::PermissionType {
    ReadApplicationState, ChangeApplicationState, OpenFiles, RunCommands,
    OpenTerminalsOrPlugins, WriteToStdin, WebAccess, ReadCliPipes,
    MessageAndLaunchOtherPlugins, Reconfigure, FullHdAccess, InterceptInput,
    ReadPaneContents, RunActionsAsUser, WriteToClipboard, ReadSessionEnvironmentVariables,
    PluginData, SharedPluginData, ReadFiles, WriteFiles, AuthorPlugins,
    PublishStatusSegments, ViewStatusSegments, ActivateStatusSegments, PublishContextMenuEntries
});
impl SequenceItem for Grant {
    const MIN_SIZE: usize = 1;
}
choices!(Check => a::PluginCheckMode { Syntax, Semantic, Format, Prepare });
choices!(Test => a::PluginTestKind { Unit, Integration, All });
choices!(OutlineKind => a::OutlineKind { Require, Permission, Function, Handler, Define });
view!(Options<'a> => a::PluginTestOptions { kind: Test, filter: Option<&'a str>, timeout_ms: u64 });
view!(Line<'a> => a::OutlineEntry { line: u64, kind: OutlineKind, text: &'a str });
view!(Report<'a> => a::PluginCheckReport {
    diagnostics: Vec<&'a str>, outline: Vec<Line<'a>>, permissions: Vec<Grant>,
    warnings: Vec<&'a str>, formatted_source: Option<&'a str>, pane: Option<&'a str>
});
view!(Incarnation<'a> => d::SessionIncarnation { id: &'a str, legacy_session: Option<&'a str> });
view!(Ids<'a> => d::PluginIds {
    plugin_id: u32, yinz_pid: u32, initial_cwd: &'a str, client_id: u32,
    hostname: &'a str, host_id: &'a str, max_session_name_bytes: Option<u64>,
    session_incarnation: Option<Incarnation<'a>>
});
view!(Info => d::PluginInstanceInfo { plugin_id: u32, background: bool, pane: Option<bool> });
view!(Job<'a> => d::PluginMessage { name: &'a str, payload: &'a str, worker_name: Option<&'a str> });
view!(NewPlugin<'a> => d::NewPluginArgs {
    should_float: Option<bool>, pane_id_to_replace: Option<Pane>, pane_title: Option<&'a str>,
    cwd: Option<&'a str>, skip_cache: bool, should_focus: Option<bool>
});
view!(DestinationPlugin<'a> => d::MessageToPlugin {
    plugin_url: Option<&'a str>, destination_plugin_id: Option<u32>, plugin_config: Strings<'a>,
    message_name: &'a str, message_payload: Option<&'a str>, message_args: Strings<'a>,
    new_plugin_args: Option<NewPlugin<'a>>, floating_pane_coordinates: Option<Coordinates>
});
view!(Click<'a> => d::NotifyClick { message: &'a str, payload: &'a str });
view!(Notification<'a> => d::NotificationInfo {
    id: u64, message: &'a str, received_at_unix_ms: u64, outcome: Option<Resolution<'a>>
});
project_enum!(Decision<'a> => notifications::NotificationDecision {
    units { Pass, Suppress } single {} tuples {}
    named { Replace<'a> { title: Option<&'a str>, body: Option<&'a str>, delivery: Option<Destination> } }
});
choices!(Audience => d::StatusAudience { Actor, All });
choices!(MenuPane => d::MenuPaneType { Terminal, Plugin });
project_enum!(StatusTarget => d::StatusTarget {
    units { Session } single { Tab(u64), Pane(Pane) } tuples {} named {}
});
view!(Entry<'a> => d::ContextMenuEntry {
    id: &'a str, label: &'a str, audience: Audience, priority: i32, pane_type: Option<MenuPane>,
    has_selection: Option<bool>
});
view!(Segment<'a> => d::StatusSegment {
    id: &'a str, audience: Audience, target: StatusTarget, priority: i32, text: &'a str, style: Style, actionable: bool
});
view!(CommandInfo<'a> => plugin_commands::CommandInfo { name: &'a str, description: &'a str });
project_enum!(CallResult<'a> => ReplyResult {
    units {} single { Ok(&'a str), Err(&'a str) } tuples {} named {}
});

project_enum!(Direct<'a> => PluginCommand {
    units { GetPluginIds, GetYinzVersion, GetCellPixelSize, GetUserPluginDir, ListNotifications }
    single {
        CommandPalette(PaletteCommand<'a>), Subscribe(Vec<u16>), Unsubscribe(Vec<u16>),
        PostMessageTo(Job<'a>), PostMessageToPlugin(Job<'a>), StartOrReloadPlugin(&'a str),
        ReportPanic(&'a str), RequestPluginPermissions(Vec<Grant>), SubscribePaneOutput(Option<Strings<'a>>),
        UnblockCliPipeInput(&'a str), BlockCliPipeInput(&'a str), MessageToPlugin(DestinationPlugin<'a>),
        ReloadPlugin(u32), SetCommands(Vec<CommandInfo<'a>>), GetPluginAliasConfiguration(&'a str),
        GetPluginIdsForUrl(&'a str), GetPluginInfo(Option<u32>), CancelPluginTest(&'a str),
        ReloadPluginByUrl(&'a str), PutContextMenuEntry(Entry<'a>), RemoveContextMenuEntry(&'a str),
        PutStatusSegment(Segment<'a>), RemoveStatusSegment(&'a str), ActivateStatusSegment(&'a str)
    }
    tuples {
        Notify<'a> { message: &'a str, pane: Option<Pane>, click: Option<Click<'a>> },
        CliPipeOutput<'a> { name: &'a str, output: &'a str }
    }
    named {
        GetClientTimezone { client_id: Option<u32> },
        GrantPluginPermissions<'a> { plugin_url: &'a str, permissions: Vec<Grant> },
        LoadNewPlugin<'a> { url: &'a str, config: Strings<'a>, load_in_background: bool, skip_plugin_cache: bool, cwd: Option<&'a str> },
        ReplyToCall<'a> { call: &'a str, result: CallResult<'a> },
        CallCommand<'a> { id: &'a str, name: &'a str, payload: Option<&'a str> },
        GetPluginIdsForUrlWithConfiguration<'a> { url: &'a str, configuration: Strings<'a> },
        ResolveNotification<'a> { id: u64, decision: Decision<'a> },
        TestPlugin<'a> { name: &'a str, options: Options<'a>, request_id: &'a str },
        CheckPlugin<'a> { name: &'a str, source: &'a str, mode: Check },
        SetQuitNotice<'a> { notice: Option<&'a str>, guard: bool },
        ReadPluginLog<'a> { name: &'a str, lines: u64 },
        GetLocalUtcOffset<'a> { epoch_ms: i64, client_id: Option<u32>, timezone: Option<&'a str> },
        GetLocalTime { epoch_ms: i64 }
    }
    _ => bail!("expected direct command")
});
project_enum!(DirectValue<'a> => TypedReply {
    units {}
    single {
        Unit(()), String(&'a str), NullableString(Option<&'a str>), StringMap(Strings<'a>),
        NullableSigned(Option<i32>), Plugins(Vec<u32>), PluginIds(Ids<'a>), PluginInfo(Option<Info>),
        PluginCheck(Report<'a>), CellPixelSize(Option<Pixels>), Notifications(Vec<Notification<'a>>)
    }
    tuples {} named {}
    _ => bail!("expected direct success")
});
type ReplyResult = Result<String, String>;
