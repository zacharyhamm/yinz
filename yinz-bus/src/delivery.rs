//! How an instruction reaches its thread once the session begins shutting down.
//!
//! [`ThreadSenders`](crate::thread_bus::ThreadSenders) delivers each instruction by the class its
//! type declares here, not by a choice at the call site, so every producer of a variant gets the
//! same guarantee. Each classification is an exhaustive match with no wildcard: a new variant
//! does not compile until its author decides whether a producer must learn that it was lost.

use crate::pty::PtyInstruction;
use crate::screen::ScreenInstruction;

/// What a send reports when the receiving thread is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Lost without an error once shutdown has begun, since nobody acts on the failure.
    BestEffort,
    /// Fails whenever the instruction was not queued, even during shutdown, because its
    /// producer cleans up or acknowledges only after a successful send.
    Required,
}

impl ScreenInstruction {
    /// How this instruction must be delivered to the screen thread.
    pub fn delivery(&self) -> Delivery {
        match self {
            // Layout and terminal handoffs must let their producers clean up after a failure.
            Self::SessionMigration(..)
            | Self::ConfirmTerminalPlacement(..)
            | Self::ApplyLayout(..)
            | Self::OverrideLayoutComplete(..) => Delivery::Required,
            // A save must not be acknowledged when the screen never received it.
            Self::SaveSession(..) => Delivery::Required,
            // A report is acknowledged to its client only once queued, even during shutdown.
            Self::AgentReport(..) => Delivery::Required,
            Self::NativeRenderRequest(..)
            | Self::SealNativePrefix(..)
            | Self::SetStructuredRenderSupport { .. }
            | Self::RenderFrameAck { .. }
            | Self::CommitAgentLaunch { .. }
            | Self::ReleaseAgentLaunch { .. }
            | Self::ClaimAgentLaunch { .. }
            | Self::RegisterAgentLaunch { .. }
            | Self::WarpReplayFinished(..)
            | Self::SubscribePaneOutput(..)
            | Self::UnsubscribePaneOutput(..)
            | Self::PtyBytes(..)
            | Self::RemotePaneReady(..)
            | Self::PluginBytes(..)
            | Self::Render
            | Self::RenderToClients
            | Self::RenderWriterReady
            | Self::NewPane(..)
            | Self::OpenInPlaceEditor(..)
            | Self::TogglePaneEmbedOrFloating(..)
            | Self::ToggleFloatingPanes(..)
            | Self::ShowFloatingPanes { .. }
            | Self::HideFloatingPanes { .. }
            | Self::AreFloatingPanesVisible { .. }
            | Self::ContextMenuHandleKeyIfOpen { .. }
            | Self::PasteFromClient(..)
            | Self::TextFromClient(..)
            | Self::WriteCharacter(..)
            | Self::Resize(..)
            | Self::SwitchFocus(..)
            | Self::FocusNextPane(..)
            | Self::FocusPreviousPane(..)
            | Self::FocusLastPane(..)
            | Self::MoveFocusLeft(..)
            | Self::MoveFocusLeftOrPreviousTab(..)
            | Self::MoveFocusDown(..)
            | Self::MoveFocusUp(..)
            | Self::MoveFocusRight(..)
            | Self::MoveFocusRightOrNextTab(..)
            | Self::MovePane(..)
            | Self::MovePaneBackwards(..)
            | Self::MovePaneUp(..)
            | Self::MovePaneDown(..)
            | Self::MovePaneRight(..)
            | Self::MovePaneLeft(..)
            | Self::Exit
            | Self::ClearScreen(..)
            | Self::DumpScreen(..)
            | Self::DumpLayout(..)
            | Self::DumpLayoutToPlugin { .. }
            | Self::GetCellPixelSize { .. }
            | Self::ReportCellPixelSize(..)
            | Self::GetClientTimezone { .. }
            | Self::ReportClientTimezones { .. }
            | Self::GetFocusedPaneInfo { .. }
            | Self::UpdatePaneMetadata { .. }
            | Self::GetPaneInfo { .. }
            | Self::GetTabInfo { .. }
            | Self::EditScrollback(..)
            | Self::GetPaneScrollback { .. }
            | Self::ScrollUp(..)
            | Self::ScrollUpAt(..)
            | Self::ScrollDown(..)
            | Self::ScrollDownAt(..)
            | Self::ScrollToBottom(..)
            | Self::ScrollToTop(..)
            | Self::ScrollToPreviousPrompt(..)
            | Self::ScrollToNextPrompt(..)
            | Self::SelectCommandAtScrollPosition(..)
            | Self::CopyLastCommandOutput(..)
            | Self::MoveTextSelection(..)
            | Self::SwapTextSelectionEnds(..)
            | Self::MoveNotificationSelection(..)
            | Self::ActivateNotification(..)
            | Self::ActivateLastNotification(..)
            | Self::ReturnFromNotification(..)
            | Self::ToggleNotificationDetail(..)
            | Self::ClearCommandOutputFlash(..)
            | Self::PageScrollUp(..)
            | Self::PageScrollDown(..)
            | Self::HalfPageScrollUp(..)
            | Self::HalfPageScrollDown(..)
            | Self::ClearScroll(..)
            | Self::CloseFocusedPane(..)
            | Self::ToggleActiveTerminalFullscreen(..)
            | Self::ToggleActiveTerminalNoUiFullscreen(..)
            | Self::TogglePaneFrames(..)
            | Self::ToggleCommandPalette(..)
            | Self::OpenAgents(..)
            | Self::CommandPalette(..)
            | Self::SetPaneFrameStyle(..)
            | Self::SetSelectable(..)
            | Self::ShowPluginCursor(..)
            | Self::CloseSelf(..)
            | Self::RetirePicker { .. }
            | Self::ClosePane(..)
            | Self::HoldPane(..)
            | Self::RestoreHeldPane(..)
            | Self::SetPaneSuspended(..)
            | Self::UpdatePaneName(..)
            | Self::UpdatePaneCwd(..)
            | Self::UpdatePaneForegroundCommand(..)
            | Self::UpdateDetectedAgentTheme(..)
            | Self::UpdatePaneHost(..)
            | Self::SetPaneTitlePrefix(..)
            | Self::SetPaneSubtitle(..)
            | Self::SetPaneCaption(..)
            | Self::UndoRenamePane(..)
            | Self::OpenInitialTabs { .. }
            | Self::NewTab(..)
            | Self::LayoutSpawnFailed(..)
            | Self::SwitchTabNext(..)
            | Self::SwitchTabPrev(..)
            | Self::ToggleActiveSyncTab(..)
            | Self::CloseTab(..)
            | Self::TabGroup(..)
            | Self::GoToTab(..)
            | Self::GoToTabName(..)
            | Self::ToggleTab(..)
            | Self::UpdateTabName(..)
            | Self::UndoRenameTab(..)
            | Self::MoveTabLeft(..)
            | Self::MoveTabRight(..)
            | Self::GoToTabWithId(..)
            | Self::CloseTabWithId(..)
            | Self::RenameTabWithId(..)
            | Self::SetTabProjects(..)
            | Self::SetProjectContext(..)
            | Self::BreakPanesToTabWithId { .. }
            | Self::RequestRepaint(..)
            | Self::RecomputeTabSize(..)
            | Self::TerminalPixelDimensions(..)
            | Self::TerminalBackgroundColor(..)
            | Self::TerminalForegroundColor(..)
            | Self::TerminalColorRegisters(..)
            | Self::SetKittyGraphicsSupport { .. }
            | Self::SetSixelSupport { .. }
            | Self::SetSynchronizedOutputSupport { .. }
            | Self::ForwardHostQuery { .. }
            | Self::NestedSessionMessageFromPane { .. }
            | Self::NestedGuestPingTick { .. }
            | Self::NestedSessionMessageFromHost { .. }
            | Self::GuestModalChoice { .. }
            | Self::ForwardedReplyFromHost { .. }
            | Self::ResumePaneAfterForward { .. }
            | Self::HostTerminalThemeChanged(..)
            | Self::PaletteThemeSaved { .. }
            | Self::SetDarkTheme(..)
            | Self::SetLightTheme(..)
            | Self::ToggleTheme(..)
            | Self::ChangeMode(..)
            | Self::ChangeModeForAllClients(..)
            | Self::MouseEvent(..)
            | Self::Copy(..)
            | Self::AddClient(..)
            | Self::RemoveClient(..)
            | Self::UpdateSearch(..)
            | Self::SearchDown(..)
            | Self::SearchUp(..)
            | Self::SearchToggleCaseSensitivity(..)
            | Self::SearchToggleWholeWord(..)
            | Self::SearchToggleWrap(..)
            | Self::AddRedPaneFrameColorOverride(..)
            | Self::ClearPaneFrameColorOverride(..)
            | Self::SetTabBellFlash(..)
            | Self::HostTerminalFocusChanged(..)
            | Self::SetClientTimezone(..)
            | Self::SetClientHostTerminalEnv(..)
            | Self::ForwardDesktopNotifications { .. }
            | Self::PreviousSwapLayout(..)
            | Self::NextSwapLayout(..)
            | Self::OverrideLayout(..)
            | Self::QueryTabNames(..)
            | Self::NewTiledPluginPane(..)
            | Self::NewFloatingPluginPane(..)
            | Self::NewInPlacePluginPane(..)
            | Self::StartOrReloadPluginPane(..)
            | Self::AddPlugin(..)
            | Self::PluginPaneless { .. }
            | Self::PluginResolving { .. }
            | Self::PluginFailed(..)
            | Self::PluginRecovered(..)
            | Self::PluginUnloaded(..)
            | Self::GiveUpSlot(..)
            | Self::UpdatePluginLocation(..)
            | Self::UpdatePluginLoadingStage(..)
            | Self::StartPluginLoadingIndication(..)
            | Self::StartClientPluginLoadingIndication(..)
            | Self::StartPluginLoadingAnimation(..)
            | Self::StopPluginLoadingAnimation(..)
            | Self::RequestStateUpdateForPlugins
            | Self::LaunchOrFocusPlugin(..)
            | Self::LaunchPlugin(..)
            | Self::SuppressPane(..)
            | Self::UnsuppressPane(..)
            | Self::UnsuppressOrExpandPane(..)
            | Self::FocusPaneWithId(..)
            | Self::RenamePane(..)
            | Self::RenameActivePane(..)
            | Self::RenameTab(..)
            | Self::CancelPluginPermission(..)
            | Self::RequestPluginPermissions(..)
            | Self::BreakPane(..)
            | Self::BreakPaneRight(..)
            | Self::BreakPaneLeft(..)
            | Self::WarpPane { .. }
            | Self::PaneWarpFinished(..)
            | Self::AdoptedPaneFinished(..)
            | Self::PaneReleasedForWarp { .. }
            | Self::RequestPaneRedraw(..)
            | Self::AdoptedPaneReady { .. }
            | Self::WarpTab { .. }
            | Self::TabReleasedForWarp { .. }
            | Self::AdoptedTabReady { .. }
            | Self::UpdateSessionInfos(..)
            | Self::ReplacePane(..)
            | Self::OpenPluginPaneInPlaceOfPaneId { .. }
            | Self::SerializeLayoutForResurrection
            | Self::RenameSession(..)
            | Self::Notify(..)
            | Self::PluginNotify { .. }
            | Self::NotificationPolicy(..)
            | Self::NotificationPolicyUnavailable { .. }
            | Self::BindNotificationRequest { .. }
            | Self::ResolveNotification { .. }
            | Self::DismissNotification(..)
            | Self::AnimationTick
            | Self::ContextMenuTimedOut(..)
            | Self::SetContextMenu { .. }
            | Self::ActivateCommandPaletteAction { .. }
            | Self::MoveCommandPalettePane { .. }
            | Self::ActivateContextMenuItem { .. }
            | Self::CloseContextMenu(..)
            | Self::ResetAgentEscape(..)
            | Self::ListClientsMetadata(..)
            | Self::ListPanes { .. }
            | Self::ListNotifications { .. }
            | Self::ListTabs { .. }
            | Self::GetCurrentTabInfo { .. }
            | Self::Reconfigure { .. }
            | Self::SetApplicationThemeConfig(..)
            | Self::RerunCommandPane(..)
            | Self::RestartAgentPane { .. }
            | Self::RunCommandInPane(..)
            | Self::ResizePaneWithId(..)
            | Self::EditScrollbackForPaneWithId(..)
            | Self::WriteToPaneId(..)
            | Self::Paste(..)
            | Self::SetPaneColor(..)
            | Self::WriteKeyToPaneId(..)
            | Self::CopyTextToClipboard(..)
            | Self::MovePaneWithPaneId(..)
            | Self::MovePaneWithPaneIdInDirection(..)
            | Self::ClearScreenForPaneId(..)
            | Self::ScrollUpInPaneId(..)
            | Self::ScrollDownInPaneId(..)
            | Self::ScrollToTopInPaneId(..)
            | Self::ScrollToBottomInPaneId(..)
            | Self::PageScrollUpInPaneId(..)
            | Self::PageScrollDownInPaneId(..)
            | Self::TogglePaneIdFullscreen(..)
            | Self::TogglePaneEmbedOrEjectForPaneId(..)
            | Self::CloseTabWithIndex(..)
            | Self::BreakPanesToNewTab { .. }
            | Self::BreakPanesToTabWithIndex { .. }
            | Self::ListClientsToPlugin(..)
            | Self::TogglePanePinned(..)
            | Self::SetFloatingPanePinned(..)
            | Self::StackPanes(..)
            | Self::PaneTabsAction(..)
            | Self::PaneTabs { .. }
            | Self::OverlayTabCwd { .. }
            | Self::PaneTabLoaded { .. }
            | Self::Multipane { .. }
            | Self::ChangeOverlayCoordinates(..)
            | Self::ChangeFloatingPanesCoordinates(..)
            | Self::TogglePaneBorderless(..)
            | Self::SetPaneBorderless(..)
            | Self::AddHighlightPaneFrameColorOverride(..)
            | Self::FlashPaneFrameColor(..)
            | Self::GroupAndUngroupPanes(..)
            | Self::HighlightAndUnhighlightPanes(..)
            | Self::RevealPaneWithId(..)
            | Self::FloatMultiplePanes(..)
            | Self::EmbedMultiplePanes(..)
            | Self::TogglePaneInGroup(..)
            | Self::ToggleGroupMarking(..)
            | Self::SetMouseSelectionSupport(..)
            | Self::InterceptKeyPresses(..)
            | Self::ClearKeyPressesIntercepts(..)
            | Self::ReplacePaneWithExistingPane(..)
            | Self::AddWatcherClient(..)
            | Self::RemoveWatcherClient(..)
            | Self::SetFollowedClient(..)
            | Self::WatcherTerminalResize(..)
            | Self::ClearMouseHelpText(..)
            | Self::UpdateAvailableLayouts { .. }
            | Self::SetPluginRegexHighlights { .. }
            | Self::ClearPluginHighlights { .. }
            | Self::ClearAllPluginHighlights(..)
            | Self::SubscribeToPaneRenders { .. }
            | Self::NotifyPaneClosedToSubscribers { .. }
            | Self::InvalidateAgentEventProjects
            | Self::AgentEventProjects(..)
            | Self::SubscribeAgentEvents(..)
            | Self::SetCliEventSubscribersPresent(..)
            | Self::SetPluginPaneRenderReportWanted(..)
            | Self::AgentControl(..)
            | Self::AgentControlReply(..)
            | Self::WebLiveAgents { .. }
            | Self::WebManageAgent { .. }
            | Self::WebFocusAgent { .. }
            | Self::ResolveAgentTab { .. }
            | Self::CleanupAgentTab(..)
            | Self::AgentSpawned(..)
            | Self::RestoreWarpedAgentInput(..)
            | Self::SetPaneAgent(..)
            | Self::SetPaneAgentActivity(..)
            | Self::ReconcileRestoredClaude { .. }
            | Self::AgentWorktreeResolved { .. }
            | Self::SetPaneAgentRun(..)
            | Self::SetQuitNotice(..)
            | Self::ConfirmQuit(..)
            | Self::DesktopNotificationResponse(..)
            | Self::UpdateBackgroundPluginSubscriptions(..)
            | Self::ClearHintTextCache
            | Self::BroadcastModeUpdate(..)
            | Self::ScrollUpWithPaneId(..)
            | Self::ScrollDownWithPaneId(..)
            | Self::ScrollToTopWithPaneId(..)
            | Self::ScrollToBottomWithPaneId(..)
            | Self::PageScrollUpWithPaneId(..)
            | Self::PageScrollDownWithPaneId(..)
            | Self::HalfPageScrollUpWithPaneId(..)
            | Self::HalfPageScrollDownWithPaneId(..)
            | Self::ResizeWithPaneId(..)
            | Self::MovePaneWithPaneIdCli(..)
            | Self::MovePaneBackwardsWithPaneId(..)
            | Self::ClearScreenWithPaneId(..)
            | Self::EditScrollbackWithPaneId(..)
            | Self::ToggleFullscreenWithPaneId(..)
            | Self::ToggleNoUiFullscreenWithPaneId(..)
            | Self::TogglePaneEmbedOrFloatingWithPaneId(..)
            | Self::ClosePaneByRef(..)
            | Self::CloseFocusWithPaneId(..)
            | Self::RenamePaneWithPaneId(..)
            | Self::UndoRenamePaneWithPaneId(..)
            | Self::TogglePanePinnedWithPaneId(..)
            | Self::UndoRenameTabWithTabId(..)
            | Self::ToggleActiveSyncTabWithTabId(..)
            | Self::ToggleFloatingPanesWithTabId(..)
            | Self::PreviousSwapLayoutWithTabId(..)
            | Self::NextSwapLayoutWithTabId(..)
            | Self::MoveTabWithTabId(..)
            | Self::FocusHostSession(..)
            | Self::FocusGuestSession(..)
            | Self::ToggleHostFullscreen(..) => Delivery::BestEffort,
        }
    }
}

impl PtyInstruction {
    /// How this instruction must be delivered to the pty thread.
    pub fn delivery(&self) -> Delivery {
        match self {
            // A failed handoff must let the spawn worker tear down its terminals.
            Self::SessionMigration(..) | Self::SpawnResolved(..) => Delivery::Required,
            Self::ManagedTerminalPlaced { .. }
            | Self::StartAgentReservation { .. }
            | Self::WarpReplayFinished(..)
            | Self::SpawnTerminal(..)
            | Self::StartupWritesCancelled { .. }
            | Self::TerminalPlaced { .. }
            | Self::OpenInPlaceEditor(..)
            | Self::UpdateActivePane(..)
            | Self::RemoveClient(..)
            | Self::GoToTab(..)
            | Self::NewTab(..)
            | Self::OverrideLayout(..)
            | Self::ClosePane(..)
            | Self::CloseDepartedPane(..)
            | Self::CloseTab(..)
            | Self::ReleaseTerminalForWarp { .. }
            | Self::AdoptTerminal { .. }
            | Self::GiveBackAdoptedTerminal { .. }
            | Self::GiveBackAdoptedTab { .. }
            | Self::ReleaseTerminalsForWarp { .. }
            | Self::StrandPaneAfterWarp { .. }
            | Self::AdoptTab { .. }
            | Self::ClaimAdoptedTab { .. }
            | Self::ReRunCommandInPane(..)
            | Self::DropToShellInPane { .. }
            | Self::SpawnInPlaceTerminal(..)
            | Self::DumpLayout(..)
            | Self::DumpLayoutToPlugin { .. }
            | Self::LogLayoutToHd(..)
            | Self::SaveSessionToDisk { .. }
            | Self::ResolveOverlayTabCwd { .. }
            | Self::FillPluginCwd(..)
            | Self::ReloadPlugin { .. }
            | Self::ListClientsMetadata(..)
            | Self::Reconfigure { .. }
            | Self::ListClientsToPlugin(..)
            | Self::ReportPluginCwd(..)
            | Self::SendSigintToPaneId(..)
            | Self::SendSigkillToPaneId(..)
            | Self::ResumeSuspendedPane(..)
            | Self::GetPanePid { .. }
            | Self::GetPaneRunningCommand { .. }
            | Self::GetPaneCwd { .. }
            | Self::GetPanesMetadata { .. }
            | Self::GetPaneGitProbe { .. }
            | Self::UpdateAndReportCwds
            | Self::NotifyCwdFromOsc7(..)
            | Self::Exit => Delivery::BestEffort,
        }
    }
}
