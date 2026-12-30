//! Engine-free models for bare granted synchronous command replies.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use yinz_types::{
    agent::provider::AgentProvider,
    authoring::PluginCheckReport,
    configuration::ConfigurationSnapshot,
    data::{
        CommandType, FileMetadata, FsEntry, LayoutMetadata, NotificationInfo,
        OpenPaneInNewTabResponse, OrphanedPane, PaneContents, PaneGitProbe, PaneId, PaneInfo,
        PluginIds, PluginInstanceInfo, RebindOutcome, ResolvedProject, SessionListSnapshot,
        TabInfo, WebSection,
    },
    internal_ids::{ClientId, PluginId, TabId},
    multipane::MultipaneInfo,
    pane_size::SizeInPixels,
    pane_tabs::PaneTabsInfo,
    pick::PickRequest,
    plugin_data::{ApplyReport, DataEntityInfo, DataRows, DataSchemaInfo, DataWatchHandle},
    project_config,
    project_provider::ProjectProvider,
    session_destination::{ClientReply, Inventory},
};

use crate::{reply::Projection, reply_shape::WireShape, LaunchReply};

mod metadata;

impl ReplyModel {
    pub(crate) fn decode(self, command: &CommandType, mut value: Value) -> Result<TypedReply> {
        let metadata = metadata::take(self, &mut value)?;
        let mut reply = self.decode_fields(command, value)?;
        metadata.restore(&mut reply)?;
        Ok(reply)
    }
}

/// The focused tab and pane reported by a granted `GetFocusedPaneInfo`.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedPaneInfo {
    pub tab_id: u32,
    pub pane_id: PaneId,
}

/// The dumped layout text and its explicitly nullable metadata.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DumpSessionLayout {
    pub layout: String,
    pub metadata: Option<LayoutMetadata>,
}

/// The local repository match returned by `ValidateProjectMatch`.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedProjectMatch {
    pub root: String,
    pub provider_identity: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub branch: Option<String>,
}

/// The precise pane or agent launch schema selected by a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchReplyModel {
    NullableTerminal,
    Terminal,
    NullablePlugin,
    Plugin,
    SpawnAgent,
    RestartAgentPane,
}

macro_rules! reply_models {
    ($($model:ident($payload:ty),)*) => {
        /// The wire schema of a granted command success, including its nullability.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ReplyModel {
            $($model,)*
            Pick,
            Launch(LaunchReplyModel),
            FsRead,
            DataFetch,
            DataWatch,
            DataCatalog,
            GitProbe,
        }

        /// A granted synchronous success in the selected schema. The codec emits the
        /// payload itself as bare JSON and uses the command to recover this variant.
        #[derive(Debug, PartialEq)]
        pub enum TypedReply {
            $($model($payload),)*
            Pick(Option<PickRequest>),
            Launch(LaunchReply),
            FsRead(Vec<u8>),
            DataFetch(DataRows),
            DataWatch(DataWatchHandle),
            DataCatalog(Vec<DataEntityInfo>),
            GitProbe(Option<PaneGitProbe>),
        }

        impl TypedReply {
            /// The schema required to encode this payload.
            pub fn model(&self) -> ReplyModel {
                match self {
                    $(Self::$model(_) => ReplyModel::$model,)*
                    Self::Pick(_) => ReplyModel::Pick,
                    Self::Launch(reply) => ReplyModel::Launch(reply.model()),
                    Self::FsRead(_) => ReplyModel::FsRead,
                    Self::DataFetch(_) => ReplyModel::DataFetch,
                    Self::DataWatch(_) => ReplyModel::DataWatch,
                    Self::DataCatalog(_) => ReplyModel::DataCatalog,
                    Self::GitProbe(_) => ReplyModel::GitProbe,
                }
            }

            pub(crate) fn encode(self, command: &CommandType, projection: Projection) -> Result<Value> {
                let context = match projection {
                    Projection::Host => "yinz's answer could not be serialized",
                    Projection::Sdk => "projecting reply",
                };
                match self {
                    // The original Repository producer orders these fields differently
                    // from the public SDK struct. Map iteration is visible to callers.
                    Self::ValidatedProjectMatch(value) if projection == Projection::Host => {
                        let mut object = serde_json::Map::new();
                        object.insert("provider_identity".into(), value.provider_identity.into());
                        object.insert("display_name".into(), value.display_name.into());
                        object.insert("root".into(), value.root.into());
                        if let Some(branch) = value.branch {
                            object.insert("branch".into(), branch.into());
                        }
                        Ok(Value::Object(object))
                    },
                    $(Self::$model(value) => serde_json::to_value(value).context(context),)*
                    Self::Pick(value) if projection == Projection::Host => serde_json::to_value(value).context(context),
                    Self::Pick(value) => crate::pick_request_reply::encode(value.as_ref()),
                    Self::Launch(value) => crate::launch_reply::encode(value.model(), value),
                    binary @ (Self::FsRead(_) | Self::DataFetch(_) | Self::DataWatch(_)
                    | Self::DataCatalog(_) | Self::GitProbe(_)) => {
                        crate::reply::encode_typed_bytes(command, binary, projection)
                    },
                }
            }
        }

        impl ReplyModel {
            #[cfg(any(test, feature = "schema"))]
            pub(crate) fn schema(self, generator: &mut schemars::SchemaGenerator) -> (&'static str, schemars::Schema) {
                match self {
                    $(Self::$model => (stringify!($model), generator.subschema_for::<$payload>()),)*
                    Self::Pick => ("Pick", generator.subschema_for::<Option<PickRequest>>()),
                    Self::Launch(model) => crate::schema::replies::launch(model),
                    Self::FsRead => ("FsRead", generator.subschema_for::<yinz_types::data::CompactBytes>()),
                    Self::DataFetch => ("DataFetch", generator.subschema_for::<DataRows>()),
                    Self::DataWatch => ("DataWatch", generator.subschema_for::<DataWatchHandle>()),
                    Self::DataCatalog => ("DataCatalog", generator.subschema_for::<Vec<DataEntityInfo>>()),
                    Self::GitProbe => ("GitProbe", generator.subschema_for::<Option<PaneGitProbe>>()),
                }
            }

            fn decode_fields(self, command: &CommandType, value: Value) -> Result<TypedReply> {
                Ok(match self {
                    $(Self::$model => {
                        let shape = WireShape::of(&value);
                        let reply: $payload = serde_json::from_value(value).context("reading reply")?;
                        shape.check(self, &serde_json::to_value(&reply).context("projecting reply shape")?)?;
                        TypedReply::$model(reply)
                    },)*
                    Self::Pick => TypedReply::Pick(crate::pick_request_reply::decode(value)?),
                    Self::Launch(model) => TypedReply::Launch(crate::launch_reply::decode(model, value)?),
                    Self::FsRead | Self::DataFetch | Self::DataWatch | Self::DataCatalog
                    | Self::GitProbe => crate::reply::decode_typed_bytes(command, value)?,
                })
            }
        }
    };
}

reply_models! {
    Unit(()),
    Boolean(bool),
    String(String),
    NullableString(Option<String>),
    Strings(Vec<String>),
    StringMap(BTreeMap<String, String>),
    Signed(i32),
    NullableSigned(Option<i32>),
    Unsigned(u64),
    NullableUnsigned(Option<u64>),
    Clients(Vec<ClientId>),
    Plugins(Vec<PluginId>),
    NullableTabId(Option<TabId>),
    TabIds(Vec<TabId>),
    NewTabPane(OpenPaneInNewTabResponse),
    NullableNewTabPane(Option<OpenPaneInNewTabResponse>),
    PluginIds(PluginIds),
    PluginInfo(Option<PluginInstanceInfo>),
    PluginCheck(PluginCheckReport),
    CellPixelSize(Option<SizeInPixels>),
    FocusedPaneInfo(FocusedPaneInfo),
    PaneInfo(Option<PaneInfo>),
    TabInfo(Option<TabInfo>),
    Scrollback(Option<PaneContents>),
    PaneTabs(Option<PaneTabsInfo>),
    Multipane(MultipaneInfo),
    NullableMultipane(Option<MultipaneInfo>),
    LayoutMetadata(LayoutMetadata),
    DumpSessionLayout(DumpSessionLayout),
    SessionList(SessionListSnapshot),
    Inventory(Inventory),
    SessionSwitch(ClientReply),
    OrphanedPanes(Vec<OrphanedPane>),
    Notifications(Vec<NotificationInfo>),
    AgentProviders(Vec<AgentProvider>),
    ProjectProviders(Vec<ProjectProvider>),
    ResolvedProject(Option<ResolvedProject>),
    ValidatedProjectMatch(ValidatedProjectMatch),
    Configuration(ConfigurationSnapshot),
    Rebind(RebindOutcome),
    ProjectConfig(project_config::Snapshot),
    DataSchema(DataSchemaInfo),
    DataApply(ApplyReport),
    FsList(Vec<FsEntry>),
    FsMetadata(Option<FileMetadata>),
    WebSections(Vec<WebSection>),
}

/// Select the engine-free schema of the granted success for every command.
/// Asynchronous commands acknowledge with unit even when they later emit data.
pub fn reply_model(command: &CommandType) -> ReplyModel {
    use CommandType::*;
    match command {
        SetPaneMetadata
        | RemovePaneMetadata
        | SaveSession
        | SaveLayout
        | DeleteLayout
        | RenameLayout
        | EditLayout
        | ShowFloatingPanes
        | HideFloatingPanes
        | DeleteDeadSessionAndReply
        | DeleteAllDeadSessionsAndReply
        | KillConfirmedSessions
        | DeleteConfirmedSession
        | KillSessionsAndReply
        | DataUnwatch
        | FsWrite
        | FsRemove
        | FsCreateDir
        | FsRename => ReplyModel::Boolean,
        GetSessionRun
        | GetSavedGeneration
        | GetYinzVersion
        | GetUserPluginDir
        | GetLayoutDir
        | GetLocalTime
        | GetPaneCwd
        | DumpLayout
        | WarpPaneToSession
        | WarpPaneFromSession
        | WarpTabToSession
        | WarpTabFromSession
        | AdoptOrphanedPane
        | ReadPluginLog
        | GenerateRandomName
        | GetConfigurationRevision => ReplyModel::String,
        GetClientTimezone => ReplyModel::NullableString,
        GetPaneRunningCommand => ReplyModel::Strings,
        GetSessionEnvironmentVariables | GetPluginAliasConfiguration => ReplyModel::StringMap,
        GetPanePid => ReplyModel::Signed,
        GetLocalUtcOffset => ReplyModel::NullableSigned,
        DataCount => ReplyModel::Unsigned,
        CurrentSessionLastSavedTime => ReplyModel::NullableUnsigned,
        DisconnectConfirmedClients | GetDisconnectTargets => ReplyModel::Clients,
        GetPluginIdsForUrl | GetPluginIdsForUrlWithConfiguration => ReplyModel::Plugins,
        NewTab
        | NewTabUnfocused
        | FocusOrCreateTab
        | BreakPanesToNewTab
        | BreakPanesToTabWithIndex
        | BreakPanesToTabWithId => ReplyModel::NullableTabId,
        NewTabsWithLayout | NewTabsWithLayoutInfo => ReplyModel::TabIds,
        OpenPluginPaneInNewTab | OpenEditorPaneInNewTab => ReplyModel::NewTabPane,
        OpenCommandPaneInNewTab => ReplyModel::NullableNewTabPane,
        GetPluginIds => ReplyModel::PluginIds,
        GetPluginInfo => ReplyModel::PluginInfo,
        CheckPlugin => ReplyModel::PluginCheck,
        GetCellPixelSize => ReplyModel::CellPixelSize,
        GetFocusedPaneInfo => ReplyModel::FocusedPaneInfo,
        GetPaneInfo => ReplyModel::PaneInfo,
        GetTabInfo => ReplyModel::TabInfo,
        GetPaneScrollback => ReplyModel::Scrollback,
        PaneTabs => ReplyModel::PaneTabs,
        UpdateMultipane => ReplyModel::Multipane,
        CreateMultipane | ReplaceMultipaneChild => ReplyModel::NullableMultipane,
        ParseLayout => ReplyModel::LayoutMetadata,
        DumpSessionLayout => ReplyModel::DumpSessionLayout,
        GetSessionList => ReplyModel::SessionList,
        GetSessionInventory => ReplyModel::Inventory,
        SwitchSessionDestination => ReplyModel::SessionSwitch,
        ListOrphanedPanes => ReplyModel::OrphanedPanes,
        ListNotifications => ReplyModel::Notifications,
        RegisterAgentProvider | GetAgentProviders => ReplyModel::AgentProviders,
        RegisterProjectProvider | GetProjectProviders => ReplyModel::ProjectProviders,
        ResolveProject => ReplyModel::ResolvedProject,
        ValidateProjectMatch => ReplyModel::ValidatedProjectMatch,
        InspectConfiguration | EditConfiguration => ReplyModel::Configuration,
        RebindKeysGuarded => ReplyModel::Rebind,
        ProjectConfigRead | ProjectConfigWrite => ReplyModel::ProjectConfig,
        DataDefineEntity => ReplyModel::DataSchema,
        DataApply => ReplyModel::DataApply,
        FsList => ReplyModel::FsList,
        FsMetadata => ReplyModel::FsMetadata,
        GetHttpSections => ReplyModel::WebSections,
        Pick => ReplyModel::Pick,
        OpenFile
        | OpenFileFloating
        | OpenFileInPlace
        | OpenFileNearPlugin
        | OpenFileFloatingNearPlugin
        | OpenFileInPlaceOfPlugin
        | OpenTerminal
        | OpenTerminalFloating
        | OpenTerminalInPlace
        | OpenTerminalNearPlugin
        | OpenTerminalFloatingNearPlugin
        | OpenTerminalInPlaceOfPlugin
        | OpenTerminalPaneInPlaceOfPaneId
        | OpenEditPaneInPlaceOfPaneId
        | OpenCommandPane
        | OpenCommandPaneFloating
        | OpenCommandPaneOverlay
        | OpenCommandPaneInPlace
        | OpenCommandPaneNearPlugin
        | OpenCommandPaneFloatingNearPlugin
        | OpenCommandPaneInPlaceOfPlugin
        | OpenCommandPaneBackground
        | OpenCommandPaneInPlaceOfPaneId
        | NewTiledPaneInTab => ReplyModel::Launch(LaunchReplyModel::NullableTerminal),
        OpenCommandPaneInGitCheckoutNearPlugin => ReplyModel::Launch(LaunchReplyModel::Terminal),
        OpenPluginPaneFloating => ReplyModel::Launch(LaunchReplyModel::NullablePlugin),
        OpenPluginPaneInPlaceOfPaneId => ReplyModel::Launch(LaunchReplyModel::Plugin),
        SpawnAgent => ReplyModel::Launch(LaunchReplyModel::SpawnAgent),
        RestartAgentPane => ReplyModel::Launch(LaunchReplyModel::RestartAgentPane),
        FsRead => ReplyModel::FsRead,
        DataFetch => ReplyModel::DataFetch,
        DataWatch => ReplyModel::DataWatch,
        DataCatalog => ReplyModel::DataCatalog,
        GetPaneGitProbe => ReplyModel::GitProbe,
        PutContextMenuEntry
        | RemoveContextMenuEntry
        | PutStatusSegment
        | RemoveStatusSegment
        | ActivateStatusSegment
        | CommandPalette
        | Subscribe
        | Unsubscribe
        | SetSelectable
        | ShowCursor
        | SwitchTabTo
        | SetTimeout
        | ExecCmd
        | PostMessageTo
        | PostMessageToPlugin
        | HideSelf
        | ShowSelf
        | SwitchToMode
        | ToggleFloatingPanes
        | NewPane
        | GoToNextTab
        | GoToPreviousTab
        | Resize
        | ResizeWithDirection
        | FocusNextPane
        | FocusPreviousPane
        | FocusLastPane
        | MoveFocus
        | MoveFocusOrTab
        | Detach
        | EditScrollback
        | Write
        | WriteChars
        | ToggleTab
        | MovePane
        | MovePaneWithDirection
        | ClearScreen
        | ScrollUp
        | ScrollDown
        | ScrollToTop
        | ScrollToBottom
        | PageScrollUp
        | PageScrollDown
        | ToggleFocusFullscreen
        | ToggleFocusNoUiFullscreen
        | TogglePaneFrames
        | SetPaneFrameStyle
        | TogglePaneEmbedOrEject
        | UndoRenamePane
        | CloseFocus
        | ToggleActiveTabSync
        | CloseFocusedTab
        | UndoRenameTab
        | QuitYinz
        | PreviousSwapLayout
        | NextSwapLayout
        | GoToTabName
        | GoToTab
        | StartOrReloadPlugin
        | CloseTerminalPane
        | ClosePluginPane
        | FocusTerminalPane
        | FocusPluginPane
        | RenameTerminalPane
        | RenamePluginPane
        | RenameTab
        | ReportPanic
        | RequestPluginPermissions
        | SwitchSession
        | DeleteDeadSession
        | DeleteAllDeadSessions
        | SubscribePaneOutput
        | AgentControl
        | HttpRespond
        | HttpAssets
        | HttpPublish
        | AgentView
        | HttpSection
        | HttpAgentCard
        | RunCommand
        | WebRequest
        | CancelWebRequest
        | RenameSession
        | Notify
        | UnblockCliPipeInput
        | BlockCliPipeInput
        | CliPipeOutput
        | MessageToPlugin
        | DisconnectOtherClients
        | KillSessions
        | ScanHostFolder
        | WatchFilesystem
        | GrantPluginPermissions
        | CloseSelf
        | Reconfigure
        | HidePaneWithId
        | ShowPaneWithId
        | RerunCommandPane
        | RunCommandInPane
        | ResizePaneIdWithDirection
        | EditScrollbackForPaneWithId
        | WriteToPaneId
        | WriteCharsToPaneId
        | SendSigintToPaneId
        | SendSigkillToPaneId
        | MovePaneWithPaneId
        | MovePaneWithPaneIdInDirection
        | ClearScreenForPaneId
        | ScrollUpInPaneId
        | ScrollDownInPaneId
        | ScrollToTopInPaneId
        | ScrollToBottomInPaneId
        | PageScrollUpInPaneId
        | PageScrollDownInPaneId
        | TogglePaneIdFullscreen
        | TogglePaneEmbedOrEjectForPaneId
        | CloseTabWithIndex
        | SwitchTabToId
        | GoToTabWithId
        | CloseTabWithId
        | RenameTabWithId
        | SetTabProjects
        | SetProjectContext
        | ReloadPlugin
        | LoadNewPlugin
        | RebindKeys
        | SetInputLayer
        | RegisterDefaultKeybindings
        | PublishProjectLocations
        | SetCommands
        | ReplyToCall
        | CallCommand
        | ListClients
        | ChangeHostFolder
        | SetFloatingPanePinned
        | StackPanes
        | ArrangePanes
        | ChangeFloatingPanesCoordinates
        | ChangeOverlayCoordinates
        | TogglePaneBorderless
        | SetPaneBorderless
        | GroupAndUngroupPanes
        | HighlightAndUnhighlightPanes
        | RevealPaneWithId
        | CloseMultiplePanes
        | FloatMultiplePanes
        | EmbedMultiplePanes
        | SetSelfMouseSelectionSupport
        | InterceptKeyPresses
        | ClearKeyPressesIntercepts
        | ReplacePaneWithExistingPane
        | RunAction
        | CopyToClipboard
        | OpenUrl
        | OverrideLayout
        | SetPaneColor
        | SetPaneRegexHighlights
        | SetContextMenu
        | ClearPaneHighlights
        | UpdateYinz
        | UpdateYinzPrerelease
        | UpdateYinzFromSource
        | YinzUpdateStatus
        | FocusHostSession
        | ResolveNotification
        | SetPaneSubtitle
        | SetPaneTitlePrefix
        | TestPlugin
        | CancelPluginTest
        | SetPaneAgent
        | SetPaneAgentActivity
        | SetPaneAgentRun
        | SetQuitNotice
        | SetPaneCloseGuard
        | ReloadPluginByUrl => ReplyModel::Unit,
    }
}
