//! The permission each plugin command needs.

use yinz_types::data::{CommandType, PermissionType};

/// The permission a command needs, or `None` when it needs none.
///
/// The match is exhaustive on purpose: the plugin host's `check_command_permission` grants a
/// `None`, so a catch-all arm would make every variant added later fail open. Each `None` says why below.
pub fn command_permission(kind: CommandType) -> Option<PermissionType> {
    Some(match kind {
        CommandType::PutContextMenuEntry | CommandType::RemoveContextMenuEntry => {
            PermissionType::PublishContextMenuEntries
        },
        CommandType::PutStatusSegment | CommandType::RemoveStatusSegment => {
            PermissionType::PublishStatusSegments
        },
        CommandType::ActivateStatusSegment => PermissionType::ActivateStatusSegments,
        // Bootstrap and the plugin's own pane: nothing here reaches outside the plugin.
        CommandType::ResolveNotification
        | CommandType::RequestPluginPermissions
        | CommandType::Subscribe
        | CommandType::Unsubscribe
        | CommandType::SetSelectable
        | CommandType::SetSelfMouseSelectionSupport
        | CommandType::ShowCursor
        | CommandType::HideSelf
        | CommandType::ShowSelf
        | CommandType::CloseSelf
        | CommandType::SetTimeout
        | CommandType::ReportPanic
        | CommandType::GetCellPixelSize
        | CommandType::GetClientTimezone
        | CommandType::GetPluginIds
        | CommandType::GetYinzVersion => return None,
        // A message to the plugin's own worker, and the worker's reply to the plugin: both stay
        // inside the plugin (`post_message_to_plugin` always addresses `env.plugin_id`).
        CommandType::PostMessageTo | CommandType::PostMessageToPlugin => return None,
        // Names that route other senders' messages to this plugin. It gains no reach of its own.
        CommandType::SetCommands => return None,
        // It can only answer a call the host handed to this instance.
        CommandType::ReplyToCall => return None,
        // Listing and watching the assigned host root are part of the baseline capability.
        // Changing that root requires `ChangeHostFolder`, below.
        CommandType::ScanHostFolder | CommandType::WatchFilesystem => return None,
        CommandType::OpenFile
        | CommandType::OpenFileFloating
        | CommandType::OpenFileNearPlugin
        | CommandType::OpenFileFloatingNearPlugin
        | CommandType::OpenFileInPlaceOfPlugin
        | CommandType::OpenFileInPlace
        | CommandType::OpenEditorPaneInNewTab
        | CommandType::OpenEditPaneInPlaceOfPaneId => PermissionType::OpenFiles,
        CommandType::OpenTerminal
        | CommandType::OpenTerminalNearPlugin
        | CommandType::StartOrReloadPlugin
        | CommandType::OpenTerminalFloating
        | CommandType::OpenTerminalFloatingNearPlugin
        | CommandType::OpenTerminalInPlace
        | CommandType::OpenTerminalInPlaceOfPlugin
        | CommandType::OpenPluginPaneInNewTab
        | CommandType::OpenPluginPaneFloating
        | CommandType::LoadNewPlugin
        | CommandType::NewTiledPaneInTab
        | CommandType::OpenTerminalPaneInPlaceOfPaneId
        | CommandType::OpenPluginPaneInPlaceOfPaneId => PermissionType::OpenTerminalsOrPlugins,
        CommandType::OpenCommandPane
        | CommandType::OpenCommandPaneInNewTab
        | CommandType::OpenCommandPaneNearPlugin
        | CommandType::OpenCommandPaneInGitCheckoutNearPlugin
        | CommandType::OpenCommandPaneFloating
        | CommandType::OpenCommandPaneOverlay
        | CommandType::OpenCommandPaneFloatingNearPlugin
        | CommandType::OpenCommandPaneInPlace
        | CommandType::OpenCommandPaneInPlaceOfPlugin
        | CommandType::OpenCommandPaneBackground
        | CommandType::OpenCommandPaneInPlaceOfPaneId
        | CommandType::RunCommand
        | CommandType::UpdateYinz
        | CommandType::UpdateYinzPrerelease
        | CommandType::UpdateYinzFromSource
        | CommandType::YinzUpdateStatus
        | CommandType::AgentControl
        | CommandType::HttpRespond
        | CommandType::HttpAssets
        | CommandType::HttpPublish
        | CommandType::AgentView
        | CommandType::HttpSection
        | CommandType::HttpAgentCard
        | CommandType::GetHttpSections
        | CommandType::RegisterProjectProvider
        | CommandType::GetProjectProviders
        | CommandType::ValidateProjectMatch
        | CommandType::PublishProjectLocations
        | CommandType::RegisterAgentProvider
        | CommandType::GetAgentProviders
        | CommandType::RestartAgentPane
        | CommandType::RunCommandInPane
        | CommandType::SpawnAgent
        | CommandType::OpenUrl
        | CommandType::ExecCmd => PermissionType::RunCommands,
        CommandType::WebRequest | CommandType::CancelWebRequest => PermissionType::WebAccess,
        CommandType::Write
        | CommandType::WriteChars
        | CommandType::WriteToPaneId
        | CommandType::WriteCharsToPaneId => PermissionType::WriteToStdin,
        CommandType::CopyToClipboard => PermissionType::WriteToClipboard,
        CommandType::SwitchTabTo
        | CommandType::SwitchToMode
        | CommandType::NewTabsWithLayout
        | CommandType::NewTabsWithLayoutInfo
        | CommandType::NewTab
        | CommandType::NewTabUnfocused
        | CommandType::GoToNextTab
        | CommandType::GoToPreviousTab
        | CommandType::Resize
        | CommandType::ResizeWithDirection
        | CommandType::FocusNextPane
        | CommandType::FocusPreviousPane
        | CommandType::FocusLastPane
        | CommandType::MoveFocus
        | CommandType::MoveFocusOrTab
        | CommandType::Detach
        | CommandType::EditScrollback
        | CommandType::EditScrollbackForPaneWithId
        | CommandType::ToggleTab
        | CommandType::MovePane
        | CommandType::MovePaneWithDirection
        | CommandType::MovePaneWithPaneId
        | CommandType::MovePaneWithPaneIdInDirection
        | CommandType::ClearScreen
        | CommandType::ClearScreenForPaneId
        | CommandType::ScrollUp
        | CommandType::ScrollUpInPaneId
        | CommandType::ScrollDown
        | CommandType::ScrollDownInPaneId
        | CommandType::ScrollToTop
        | CommandType::ScrollToTopInPaneId
        | CommandType::ScrollToBottom
        | CommandType::ScrollToBottomInPaneId
        | CommandType::PageScrollUp
        | CommandType::PageScrollUpInPaneId
        | CommandType::PageScrollDown
        | CommandType::PageScrollDownInPaneId
        | CommandType::ToggleFocusFullscreen
        | CommandType::ToggleFocusNoUiFullscreen
        | CommandType::FocusHostSession
        | CommandType::TogglePaneIdFullscreen
        | CommandType::TogglePaneFrames
        | CommandType::SetPaneFrameStyle
        | CommandType::ToggleFloatingPanes
        | CommandType::NewPane
        | CommandType::TogglePaneEmbedOrEject
        | CommandType::TogglePaneEmbedOrEjectForPaneId
        | CommandType::UndoRenamePane
        | CommandType::CloseFocus
        | CommandType::ToggleActiveTabSync
        | CommandType::CloseFocusedTab
        | CommandType::UndoRenameTab
        | CommandType::QuitYinz
        | CommandType::PreviousSwapLayout
        | CommandType::NextSwapLayout
        | CommandType::GoToTabName
        | CommandType::FocusOrCreateTab
        | CommandType::GoToTab
        | CommandType::CloseTerminalPane
        | CommandType::ClosePluginPane
        | CommandType::FocusTerminalPane
        | CommandType::FocusPluginPane
        | CommandType::RenameTerminalPane
        | CommandType::RenamePluginPane
        | CommandType::SetPaneTitlePrefix
        | CommandType::SetPaneSubtitle
        | CommandType::SwitchSessionDestination
        | CommandType::SwitchSession
        | CommandType::DeleteDeadSession
        | CommandType::DeleteAllDeadSessions
        | CommandType::RenameSession
        | CommandType::Notify
        | CommandType::RenameTab
        | CommandType::DisconnectConfirmedClients
        | CommandType::DisconnectOtherClients
        | CommandType::ShowPaneWithId
        | CommandType::HidePaneWithId
        | CommandType::RerunCommandPane
        | CommandType::ResizePaneIdWithDirection
        | CommandType::CloseTabWithIndex
        | CommandType::BreakPanesToNewTab
        | CommandType::BreakPanesToTabWithIndex
        | CommandType::SwitchTabToId
        | CommandType::GoToTabWithId
        | CommandType::CloseTabWithId
        | CommandType::RenameTabWithId
        | CommandType::SetProjectContext
        | CommandType::SetTabProjects
        | CommandType::BreakPanesToTabWithId
        | CommandType::ReloadPlugin
        | CommandType::SetFloatingPanePinned
        | CommandType::StackPanes
        | CommandType::ArrangePanes
        | CommandType::ChangeFloatingPanesCoordinates
        | CommandType::PaneTabs
        | CommandType::CreateMultipane
        | CommandType::UpdateMultipane
        | CommandType::ReplaceMultipaneChild
        | CommandType::ChangeOverlayCoordinates
        | CommandType::TogglePaneBorderless
        | CommandType::SetPaneMetadata
        | CommandType::RemovePaneMetadata
        | CommandType::SetPaneBorderless
        | CommandType::SetPaneColor
        | CommandType::SetPaneAgent
        | CommandType::SetPaneAgentActivity
        | CommandType::SetPaneAgentRun
        | CommandType::SetQuitNotice
        | CommandType::SetPaneCloseGuard
        | CommandType::GroupAndUngroupPanes
        | CommandType::HighlightAndUnhighlightPanes
        | CommandType::RevealPaneWithId
        | CommandType::CloseMultiplePanes
        | CommandType::FloatMultiplePanes
        | CommandType::EmbedMultiplePanes
        | CommandType::ReplacePaneWithExistingPane
        | CommandType::KillSessions
        | CommandType::KillConfirmedSessions
        | CommandType::DeleteConfirmedSession
        | CommandType::KillSessionsAndReply
        | CommandType::DeleteDeadSessionAndReply
        | CommandType::DeleteAllDeadSessionsAndReply
        | CommandType::SendSigintToPaneId
        | CommandType::SendSigkillToPaneId
        | CommandType::OverrideLayout
        | CommandType::SaveLayout
        | CommandType::DeleteLayout
        | CommandType::RenameLayout
        | CommandType::EditLayout
        | CommandType::ShowFloatingPanes
        | CommandType::HideFloatingPanes
        | CommandType::SetPaneRegexHighlights
        | CommandType::ClearPaneHighlights
        | CommandType::WarpPaneToSession
        | CommandType::WarpPaneFromSession
        | CommandType::WarpTabToSession
        | CommandType::WarpTabFromSession
        | CommandType::AdoptOrphanedPane => PermissionType::ChangeApplicationState,
        CommandType::UnblockCliPipeInput
        | CommandType::BlockCliPipeInput
        | CommandType::CliPipeOutput => PermissionType::ReadCliPipes,
        CommandType::MessageToPlugin | CommandType::CallCommand => {
            PermissionType::MessageAndLaunchOtherPlugins
        },
        CommandType::ListClients
        | CommandType::DumpSessionLayout
        | CommandType::GetPanePid
        | CommandType::GetPaneRunningCommand
        | CommandType::GetPaneCwd
        | CommandType::GetPaneGitProbe
        | CommandType::GenerateRandomName
        | CommandType::GetLayoutDir
        | CommandType::GetUserPluginDir
        | CommandType::GetFocusedPaneInfo
        | CommandType::DumpLayout
        | CommandType::ParseLayout
        | CommandType::SaveSession
        | CommandType::CurrentSessionLastSavedTime
        | CommandType::GetPluginInfo
        | CommandType::GetPaneInfo
        | CommandType::GetTabInfo
        | CommandType::GetSessionRun
        | CommandType::GetSavedGeneration
        | CommandType::GetDisconnectTargets
        | CommandType::GetSessionInventory
        | CommandType::GetSessionList
        | CommandType::ListNotifications
        | CommandType::ListOrphanedPanes
        | CommandType::CommandPalette
        | CommandType::ResolveProject => PermissionType::ReadApplicationState,
        // One permission covers reading and writing the plugin's *own* namespace. Reaching a
        // `shared:` namespace additionally needs `SharedPluginData`, which is checked in the
        // handlers — this match sees only the command, not the namespace it names.
        CommandType::DataDefineEntity
        | CommandType::DataApply
        | CommandType::DataFetch
        | CommandType::DataCount
        | CommandType::DataWatch
        | CommandType::DataUnwatch
        | CommandType::DataCatalog => PermissionType::PluginData,
        CommandType::RebindKeys
        | CommandType::RebindKeysGuarded
        | CommandType::RegisterDefaultKeybindings
        | CommandType::InspectConfiguration
        | CommandType::GetConfigurationRevision
        | CommandType::EditConfiguration
        | CommandType::Reconfigure => PermissionType::Reconfigure,
        CommandType::ChangeHostFolder => PermissionType::FullHdAccess,
        // This mapping is nominal. The command remains only for wire compatibility.
        // The host rejects it for all callers, including builtins, before checking permissions.
        // Edit the target plugin's plugin.kdl and reload the plugin to change its permissions.
        CommandType::GrantPluginPermissions => PermissionType::ChangeApplicationState,
        CommandType::TestPlugin | CommandType::CancelPluginTest => PermissionType::AuthorPlugins,
        CommandType::ProjectConfigRead
        | CommandType::CheckPlugin
        | CommandType::FsRead
        | CommandType::FsList
        | CommandType::FsMetadata => PermissionType::ReadFiles,
        CommandType::ProjectConfigWrite
        | CommandType::FsWrite
        | CommandType::FsRemove
        | CommandType::FsCreateDir
        | CommandType::FsRename => PermissionType::WriteFiles,
        CommandType::InterceptKeyPresses
        | CommandType::ClearKeyPressesIntercepts
        | CommandType::SetInputLayer => PermissionType::InterceptInput,
        CommandType::GetPaneScrollback | CommandType::SubscribePaneOutput => {
            PermissionType::ReadPaneContents
        },
        // The same gate `RunAction` sits behind, and for the same reason: a menu item is a list
        // of actions the server will run as the user, whichever way round it was assembled.
        CommandType::RunAction | CommandType::SetContextMenu => PermissionType::RunActionsAsUser,
        CommandType::GetSessionEnvironmentVariables => {
            PermissionType::ReadSessionEnvironmentVariables
        },
        // Another plugin's configuration is session state, and is read the same way the
        // session list and the pane manifest are.
        CommandType::GetPluginAliasConfiguration
        | CommandType::GetPluginIdsForUrl
        | CommandType::GetPluginIdsForUrlWithConfiguration => PermissionType::ReadApplicationState,
        CommandType::Pick => PermissionType::MessageAndLaunchOtherPlugins,
        // A clock. It says the machine's offset from UTC and nothing about the session,
        // which is less than `GetYinzVersion` already says, and a permission prompt in
        // front of drawing a timestamp would be answered blind every time.
        CommandType::GetLocalUtcOffset | CommandType::GetLocalTime => return None,
        // Reloading a plugin someone wrote is the second half of writing it.
        CommandType::ReloadPluginByUrl => PermissionType::AuthorPlugins,
        // Reading a plugin's log lines is the authoring loop's "what did it say" step, the same
        // act as `yinz plugins log`; it is the log of the whole server, so not `ReadFiles`.
        CommandType::ReadPluginLog => PermissionType::AuthorPlugins,
    })
}

#[cfg(test)]
#[path = "unit/permission.rs"]
mod tests;
