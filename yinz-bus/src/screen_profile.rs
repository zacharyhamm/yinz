//! What the screen does with an instruction before it dispatches it.
//!
//! Three checks run ahead of every handler. While a session migrates, most instructions wait
//! behind the handoff. An instruction reported for an attachment the session has already
//! retired is dropped. And an instruction that names a headless plugin's pane is settled
//! before a handler looks for a pane record it will not find. [`ScreenInstruction::profile`]
//! answers all three for every variant in one match with no wildcard arm, so a new variant
//! does not compile until it is classified.

use crate::route::NotificationEnd;
use crate::screen::ScreenInstruction;
use crate::screen_target::{PaneTarget, TabTarget};
use crate::{ClientId, PaneId};

/// How the screen treats one instruction before dispatch.
#[derive(Debug)]
pub struct Profile<'a> {
    /// When a migration lets it through.
    pub migration: MigrationAdmission,
    /// The attachment it reports for. It is dropped once that attachment has been retired.
    pub attachment: Option<ClientId>,
    /// The panes it names, as the screen settles them when one is a headless plugin's.
    pub panes: PaneRefs<'a>,
}

/// When a migration lets an instruction through; at any other time it waits in order behind
/// the migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationAdmission {
    /// While the session prepares to migrate, before the handoff starts.
    pub preparing: bool,
    /// The handoff stages it runs in. Every instruction runs while the handoff finishes or
    /// repairs, so that plugins can complete their startup work.
    pub migrating: Migrating,
    /// What becomes of it if it is still held back when the handoff commits.
    pub at_commit: AtCommit,
}

/// What a commit does with an instruction that the handoff held back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtCommit {
    /// Drop it. It asks for a change to a session that has moved since. The screen itself keeps
    /// the few of these that report on a pane that moved.
    Discard,
    /// Run it, in order and before anything newer. The plugin thread reports once what became of
    /// a plugin it owns, and loads go on during a handoff, so dropping the report would leave the
    /// screen with a plugin that is loading forever, or without one that runs.
    Apply,
}

/// The handoff stages an instruction runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Migrating {
    /// Every stage.
    Always,
    /// Once the destination has adopted the session.
    Adopted,
    /// While the destination adopts the session's panes and plugins.
    Adopting,
    /// None: it waits until the migration ends.
    Never,
}

/// The panes an instruction names, as the screen settles them for a headless plugin, which
/// has no pane record.
#[derive(Debug)]
pub enum PaneRefs<'a> {
    /// Nothing is settled before dispatch. Some of these variants carry a pane id; the arm
    /// that classifies each one says why its handler is left to deal with it.
    None,
    /// One pane, refused on its completion, or in the log when it has none, if it is a
    /// headless plugin's.
    One {
        pane: PaneId,
        completion: Option<&'a mut NotificationEnd>,
    },
    /// Several panes and one completion: refused as a whole if any of them is a headless
    /// plugin's, rather than done for some of them.
    Any {
        panes: Vec<PaneId>,
        completion: Option<&'a mut NotificationEnd>,
    },
    /// Several panes and no completion: a headless plugin's are taken out, the rest acted on.
    Retain(&'a mut Vec<PaneId>),
    /// A plugin's own pane state: dropped for a headless plugin, which has no pane to hold it.
    DropIfHeadless(PaneId),
    /// A close by id: unloads a headless plugin, or one still resolving its repository.
    UnloadOnClose(PaneId),
    /// Names a pane, but its handler settles a headless plugin itself.
    SelfSettled,
}

/// Waits behind the whole migration.
const HELD: MigrationAdmission = MigrationAdmission {
    preparing: false,
    migrating: Migrating::Never,
    at_commit: AtCommit::Discard,
};
/// Finishes in-flight work while a migration prepares, then waits behind the handoff.
const PREPARATION: MigrationAdmission = MigrationAdmission {
    preparing: true,
    migrating: Migrating::Never,
    at_commit: AtCommit::Discard,
};
/// Reports what became of a plugin: like [`PREPARATION`], but the commit applies it.
const PLUGIN_REPORT: MigrationAdmission = MigrationAdmission {
    preparing: true,
    migrating: Migrating::Never,
    at_commit: AtCommit::Apply,
};
/// Runs throughout a migration.
const THROUGHOUT: MigrationAdmission = MigrationAdmission {
    preparing: true,
    migrating: Migrating::Always,
    at_commit: AtCommit::Discard,
};
/// Places panes and plugins: while a migration prepares, and while the destination adopts.
const PLACEMENT: MigrationAdmission = MigrationAdmission {
    preparing: true,
    migrating: Migrating::Adopting,
    at_commit: AtCommit::Discard,
};

impl<'a> Profile<'a> {
    fn new(migration: MigrationAdmission) -> Self {
        Self {
            migration,
            attachment: None,
            panes: PaneRefs::None,
        }
    }

    fn reported_by(mut self, attachment: Option<ClientId>) -> Self {
        self.attachment = attachment;
        self
    }

    fn naming(mut self, panes: PaneRefs<'a>) -> Self {
        self.panes = panes;
        self
    }
}

/// The client whose focused pane `target` is.
fn focused(target: &PaneTarget) -> Option<ClientId> {
    match target {
        PaneTarget::Focused(client) => Some(*client),
        PaneTarget::Pane(_) | PaneTarget::PaneUnreported(_) => None,
    }
}

/// The pane `target` names by id, whether or not a missing pane is reported.
fn by_id<'a>(target: &PaneTarget, completion: &'a mut Option<NotificationEnd>) -> PaneRefs<'a> {
    match target {
        PaneTarget::Pane(pane) | PaneTarget::PaneUnreported(pane) => PaneRefs::One {
            pane: *pane,
            completion: completion.as_mut(),
        },
        PaneTarget::Focused(_) => PaneRefs::None,
    }
}

/// The pane `target` names by id when a missing pane is reported. No producer sends these
/// operations as `PaneUnreported`, and dispatch refuses that combination.
fn reported_by_id<'a>(
    target: &PaneTarget,
    completion: &'a mut Option<NotificationEnd>,
) -> PaneRefs<'a> {
    match target {
        PaneTarget::Pane(pane) => PaneRefs::One {
            pane: *pane,
            completion: completion.as_mut(),
        },
        PaneTarget::Focused(_) | PaneTarget::PaneUnreported(_) => PaneRefs::None,
    }
}

fn one(pane: PaneId, completion: &mut Option<NotificationEnd>) -> PaneRefs<'_> {
    PaneRefs::One {
        pane,
        completion: completion.as_mut(),
    }
}

fn any(
    panes: impl IntoIterator<Item = PaneId>,
    completion: &mut Option<NotificationEnd>,
) -> PaneRefs<'_> {
    PaneRefs::Any {
        panes: panes.into_iter().collect(),
        completion: completion.as_mut(),
    }
}

impl ScreenInstruction {
    /// How the screen treats this instruction before dispatch. It borrows only the
    /// instruction: a completion it hands out can be answered while the instruction is held,
    /// and the answer goes out when the instruction drops.
    pub fn profile(&mut self) -> Profile<'_> {
        use Migrating::Adopted;
        use ScreenInstruction as I;
        match self {
            // The handoff itself, output, rendering, and the queries a plugin can ask while
            // the session moves.
            I::SessionMigration(_)
            // The session is ending: it saves or skips now, since nothing held is replayed.
            | I::SaveEndingSession(_)
            | I::Exit
            | I::PtyBytes(..)
            | I::Render
            | I::RenderToClients
            | I::RenderWriterReady
            // Rendering continues, and a native client's unacknowledged frames pace it.
            | I::RenderFrameAck { .. }
            | I::RemoveClient(..)
            | I::ForwardedReplyFromHost { .. }
            | I::DumpLayoutToPlugin { .. }
            | I::GetCellPixelSize { .. }
            | I::GetClientTimezone { .. }
            | I::ReportClientTimezones { .. }
            | I::GetFocusedPaneInfo { .. }
            | I::GetTabInfo { .. }
            | I::ListPanes { .. }
            | I::ListTabs { .. }
            | I::ListNotifications { .. }
            | I::CompactToggle { .. }
            | I::GetCurrentTabInfo { .. }
            | I::ListClientsToPlugin(..)
            | I::ReportCellPixelSize(..) => Profile::new(THROUGHOUT),
            // These carry a pane id. A query answers on its own channel, where a missing pane
            // is the answer; a terminal forwards its own host queries; a notification only
            // points at its pane.
            I::GetPaneInfo { .. }
            | I::GetPaneScrollback { .. }
            | I::ForwardHostQuery { .. }
            | I::ResumePaneAfterForward { .. }
            | I::Notify(..) => Profile::new(THROUGHOUT),

            // A destination attachment sizes and repaints the adopted session.
            I::AddClient(client, ..) => Profile::new(MigrationAdmission {
                preparing: true,
                migrating: Adopted,
                at_commit: AtCommit::Discard,
            })
            .reported_by(Some(*client)),
            I::RecomputeTabSize(client, _) | I::RequestRepaint(client) => {
                Profile::new(MigrationAdmission {
                    preparing: false,
                    migrating: Adopted,
                    at_commit: AtCommit::Discard,
                })
                .reported_by(Some(*client))
            },

            // These carry a pane id, but they create, place or restore the pane they name.
            // A plugin that loads after the adoption gets its pane once the handoff commits.
            I::AddPlugin(..) => Profile::new(MigrationAdmission {
                at_commit: AtCommit::Apply,
                ..PLACEMENT
            }),
            I::ApplyLayout(..)
            | I::HoldPane(..)
            | I::RestoreHeldPane(..)
            | I::RestoreWarpedAgentInput(..) => Profile::new(PLACEMENT),
            I::PluginBytes(..)
            | I::ShowPluginCursor(..)
            | I::RequestPaneRedraw(..)
            | I::LayoutSpawnFailed(..) => Profile::new(PLACEMENT),
            // A plugin's decorations of its own pane: not settled today, and a handler that
            // finds no pane does nothing with them.
            I::SetMouseSelectionSupport(..) | I::SetPaneCaption(..) => Profile::new(PLACEMENT),
            // A plugin's own selectability: meaningless without a pane, and parked for a tab
            // that would never hold it.
            I::SetSelectable(pane, _) => {
                Profile::new(PLACEMENT).naming(PaneRefs::DropIfHeadless(*pane))
            },
            // This one parks for a pane still being placed, and a headless plugin's never will
            // be, so it would wait until the plugin unloads.
            I::SetPaneAgent(pane, _, completion) => {
                Profile::new(PLACEMENT).naming(one(*pane, completion))
            },

            // Placement, launch and warp work already in flight finishes before the handoff.
            I::CommitAgentLaunch { .. }
            | I::ReleaseAgentLaunch { .. }
            | I::ClaimAgentLaunch { .. }
            | I::RegisterAgentLaunch { .. }
            | I::WarpReplayFinished(..)
            | I::AppPaneReserved(..)
            | I::RemotePaneReady(..)
            | I::CloseSelf(..)
            | I::ConfirmTerminalPlacement(..)
            | I::OverrideLayoutComplete(..)
            | I::RequestStateUpdateForPlugins
            | I::PaneWarpFinished { .. }
            | I::AdoptedPaneFinished(..)
            | I::PaneReleasedForWarp { .. }
            | I::AdoptedPaneReady { .. }
            | I::TabReleasedForWarp { .. }
            | I::AdoptedTabReady { .. }
            | I::OverlayTabCwd { .. }
            | I::RemoveWatcherClient(..)
            | I::AgentSpawned(..)
            | I::AgentWorktreeResolved { .. } => Profile::new(PREPARATION),
            // What became of a plugin the plugin thread owns. Loads already in flight finish
            // before the handoff, and one that ends during it is recorded as it commits. Each of
            // these can undo an earlier one, so they stay together, in order.
            I::PluginPaneless { .. }
            | I::PluginResolving { .. }
            | I::PluginBuildQueued(..)
            | I::PluginFailed(..)
            | I::PluginRecovered(..)
            | I::PluginUnloaded(..)
            | I::PluginLoadsEnded(..)
            | I::PluginSearchDirectories(..)
            | I::PaneTabLoaded { .. }
            | I::UpdateBackgroundPluginSubscriptions(..)
            | I::ManifestIdentity(..)
            | I::UpdatePluginLocation(..)
            | I::UpdatePluginLoadingStage(..)
            | I::StartPluginLoadingIndication(..)
            | I::StartClientPluginLoadingIndication(..)
            | I::StartPluginLoadingAnimation(..)
            | I::StopPluginLoadingAnimation(..) => Profile::new(PLUGIN_REPORT),
            // Which plugin decides on notifications, and whether it still runs. Reported once too:
            // without the report, notifications go on waiting for a plugin that is gone.
            I::NotificationPolicy(..) | I::NotificationPolicyUnavailable { .. } => {
                Profile::new(MigrationAdmission {
                    at_commit: AtCommit::Apply,
                    ..HELD
                })
            },
            // These carry a pane id, but they create or place the pane they name.
            I::NewPane(..) | I::OpenInPlaceEditor(..) | I::ReplacePane(..) => {
                Profile::new(PREPARATION)
            },
            I::AddWatcherClient(client, _) => Profile::new(PREPARATION).reported_by(Some(*client)),
            // A pane whose process exited closes while a migration prepares; a close a client
            // or an action asked for waits. `close_pane_from_instruction` settles a headless
            // plugin, including the closes replayed for a pane that was still being placed.
            I::ClosePane(_, None, None, _) => {
                Profile::new(PREPARATION).naming(PaneRefs::SelfSettled)
            },
            I::ClosePane(..) => Profile::new(HELD).naming(PaneRefs::SelfSettled),

            // Reports and input from one attachment.
            I::NativeRenderRequest(client, _)
            | I::NavigationShortcuts(client, _)
            | I::AppKeys(client, _)
            | I::SetStructuredRenderSupport {
                client_id: client, ..
            }
            | I::InputHandled {
                client_id: client, ..
            }
            | I::PasteFromClient(_, client, _)
            | I::TextFromClient(_, client, _)
            | I::WriteCharacter(_, _, _, client, _)
            | I::SwitchTabNext(client, _)
            | I::SwitchTabPrev(client, _)
            | I::ToggleTab(client, _)
            | I::Copy(client, _)
            | I::BreakPane(_, client, _)
            | I::BreakPaneRight(client, _)
            | I::BreakPaneLeft(client, _)
            | I::TerminalPixelDimensions(client, _)
            | I::PaneMetrics(client, _)
            | I::PaneMouse(client, _)
            | I::PointerOffset(client, ..)
            | I::PixelMotion(client, _)
            | I::PaneTextSize(client, _)
            | I::TopRowCutout(client, _)
            | I::PredictiveEcho(client, _)
            | I::QuicStats(client, _)
            | I::PointerLeft(client)
            | I::WindowVisibility(client, _)
            | I::AppPane(client, _)
            | I::TerminalBackgroundColor(client, _)
            | I::TerminalForegroundColor(client, _)
            | I::TerminalColorRegisters(client, _)
            | I::SetKittyGraphicsSupport {
                client_id: client, ..
            }
            | I::SetKeyboardCapability {
                client_id: client, ..
            }
            | I::SetSixelSupport {
                client_id: client, ..
            }
            | I::SetSynchronizedOutputSupport {
                client_id: client, ..
            }
            | I::NestedSessionMessageFromHost {
                client_id: client, ..
            }
            | I::HostTerminalThemeChanged(client, _)
            | I::PaletteThemeSaved { client, .. }
            | I::ChangeMode(_, _, client, _)
            | I::MouseEvent(_, client, _)
            | I::HostTerminalFocusChanged(client, _)
            | I::HostTerminalParked(client, _)
            | I::ResetAgentEscape(client)
            | I::WatcherTerminalResize(client, _)
            | I::ClearMouseHelpText(client)
            | I::ConfirmQuit(client, _)
            | I::DesktopNotificationResponse(_, client) => {
                Profile::new(HELD).reported_by(Some(*client))
            },
            I::GoToTabName(_, _, _, client, _) => Profile::new(HELD).reported_by(*client),
            I::GoToTab {
                tab: TabTarget::Number(_) | TabTarget::Id(_),
                client,
                ..
            } => Profile::new(HELD).reported_by(*client),
            I::GoToTab { .. } => Profile::new(HELD),
            // A server-wide reconfiguration names no attachment.
            I::UpdateKeybinds(client_id, _) | I::Reconfigure { client_id, .. } => {
                Profile::new(HELD).reported_by((*client_id != ClientId::NONE).then_some(*client_id))
            },
            // These carry pane ids, but they only recolour the frames of the panes they find.
            I::AddRedPaneFrameColorOverride(client, ..)
            | I::ClearPaneFrameColorOverride(client, _) => Profile::new(HELD).reported_by(*client),
            // `focus_pane_by_request` settles a headless plugin.
            I::FocusPaneWithId(_, _, _, client, _) => Profile::new(HELD)
                .reported_by(Some(*client))
                .naming(PaneRefs::SelfSettled),

            // Operations on one pane named by id.
            I::ClearScreen { target, completion } => Profile::new(HELD)
                .reported_by(focused(target))
                .naming(by_id(target, completion)),
            I::CloseFocus { target, .. } => {
                let panes = match target {
                    PaneTarget::Pane(pane) => PaneRefs::UnloadOnClose(*pane),
                    PaneTarget::Focused(_) | PaneTarget::PaneUnreported(_) => PaneRefs::None,
                };
                Profile::new(HELD).reported_by(focused(target)).naming(panes)
            },
            I::Scroll {
                target, completion, ..
            }
            | I::MovePane {
                target, completion, ..
            }
            | I::EditScrollback {
                target, completion, ..
            }
            | I::ResizePane {
                target, completion, ..
            }
            | I::RenamePane {
                target, completion, ..
            }
            | I::TogglePaneEmbedOrFloating { target, completion }
            | I::ToggleFullscreen {
                target, completion, ..
            } => Profile::new(HELD).naming(by_id(target, completion)),
            I::UndoRenamePane { target, completion }
            | I::TogglePanePinned { target, completion } => {
                Profile::new(HELD).naming(reported_by_id(target, completion))
            },
            I::TogglePaneBorderless(pane, completion)
            | I::SetPaneBorderless(pane, _, completion)
            | I::WriteToPaneId(_, pane, completion)
            | I::WriteKeyToPaneId(_, _, _, pane, completion)
            | I::Paste(_, Some(pane), _, completion)
            | I::SetPaneColor(pane, _, _, completion)
            // This one parks for a pane still being placed, as `SetPaneAgent` does.
            | I::SetPaneAgentRun(pane, _, completion) => {
                Profile::new(HELD).naming(one(*pane, completion))
            },
            I::Paste(_, None, _, _) => Profile::new(HELD),
            // Plugin commands for another plugin's pane, with no completion: only the log can
            // say why nothing happened.
            I::SuppressPane(pane, _)
            | I::UnsuppressPane(pane, _)
            | I::UnsuppressOrExpandPane(pane, _)
            | I::SetFloatingPanePinned(pane, _)
            | I::RevealPaneWithId(pane, _, _) => Profile::new(HELD).naming(PaneRefs::One {
                pane: *pane,
                completion: None,
            }),

            // Operations on several panes.
            I::ReplacePaneWithExistingPane(replaced, replacement, _, completion) => {
                Profile::new(HELD).naming(any([*replaced, *replacement], completion))
            },
            I::ArrangePanes(tree, completion) => {
                Profile::new(HELD).naming(any(tree.pane_ids(), completion))
            },
            I::StackPanes(pane_ids, _, completion)
            | I::BreakPanesToNewTab {
                pane_ids,
                completion_tx: completion,
                ..
            }
            | I::BreakPanesToTab {
                pane_ids,
                tab: TabTarget::Id(_) | TabTarget::Position(_),
                completion_tx: completion,
                ..
            } => Profile::new(HELD).naming(any(pane_ids.iter().copied(), completion)),
            I::BreakPanesToTab { .. } => Profile::new(HELD),
            I::ChangeFloatingPanesCoordinates(placements, _, completion)
            | I::ChangeOverlayCoordinates(placements, _, completion) => Profile::new(HELD)
                .naming(any(placements.iter().map(|(pane, _)| *pane), completion)),
            I::FloatMultiplePanes(pane_ids, _) | I::EmbedMultiplePanes(pane_ids, _) => {
                Profile::new(HELD).naming(PaneRefs::Retain(pane_ids))
            },

            // Everything else waits behind a migration and is dispatched as it is.
            I::SealNativePrefix(..)
            | I::SubscribePaneOutput(..)
            | I::UnsubscribePaneOutput(..)
            | I::CloseTab { .. }
            | I::RenameTab { .. }
            | I::UndoRenameTab { .. }
            | I::ToggleActiveSyncTab { .. }
            | I::ToggleFloatingPanes { .. }
            | I::SwapLayout { .. }
            | I::MoveTab { .. }
            | I::ShowFloatingPanes { .. }
            | I::HideFloatingPanes { .. }
            | I::AreFloatingPanesVisible { .. }
            | I::ContextMenuHandleKeyIfOpen { .. }
            | I::SwitchFocus(..)
            | I::FocusNextPane(..)
            | I::FocusPreviousPane(..)
            | I::FocusLastPane(..)
            | I::MoveFocusLeft(..)
            | I::MoveFocusLeftOrPreviousTab(..)
            | I::MoveFocusDown(..)
            | I::MoveFocusUp(..)
            | I::MoveFocusRight(..)
            | I::MoveFocusRightOrNextTab(..)
            | I::DumpLayout(..)
            | I::SaveSession(..)
            | I::ScrollUpAt(..)
            | I::ScrollDownAt(..)
            | I::ScrollToPreviousPrompt(..)
            | I::ScrollToNextPrompt(..)
            | I::SelectCommandAtScrollPosition(..)
            | I::CopyLastCommandOutput(..)
            | I::MoveTextSelection(..)
            | I::SwapTextSelectionEnds(..)
            | I::PanPane(..)
            | I::FollowPaneCursor(..)
            | I::MoveNotificationSelection(..)
            | I::ActivateNotification(..)
            | I::ActivateLastNotification(..)
            | I::ReturnFromNotification(..)
            | I::ToggleNotificationDetail(..)
            | I::TogglePaneFrames(..)
            | I::ToggleCommandPalette(..)
            | I::OpenAgents(..)
            | I::OpenSessions(..)
            | I::RunMacro { .. }
            | I::ContinueMacro(..)
            | I::MacroEditDone(..)
            | I::CommandPalette(..)
            | I::SetPaneFrameStyle(..)
            | I::UpdatePaneName(..)
            | I::UpdatePaneCwd(..)
            | I::UpdatePaneForegroundCommand(..)
            | I::UpdateDetectedAgentTheme(..)
            | I::PaneReplaced(..) | I::ForgetProcess(..) | I::ProcessObservation(..) | I::UpdatePaneHost(..)
            | I::OpenInitialTabs { .. }
            | I::NewTab(..)
            | I::TabGroup(..)
            | I::UpdateTabName(..)
            | I::SetTabProjects(..)
            | I::SetDarkTheme(..)
            | I::SetLightTheme(..)
            | I::ToggleTheme(..)
            | I::ChangeModeForAllClients(..)
            | I::UpdateSearch(..)
            | I::SearchDown(..)
            | I::SearchUp(..)
            | I::SearchToggleCaseSensitivity(..)
            | I::SearchToggleWholeWord(..)
            | I::SearchToggleWrap(..)
            | I::SetTabBellFlash(..)
            | I::SetClientTimezone(..)
            | I::SetClientConnection { .. }
            | I::SetClientHostTerminalEnv(..)
            | I::ForwardDesktopNotifications { .. }
            | I::OverrideLayout(..)
            | I::QueryTabNames(..)
            | I::NewTiledPluginPane(..)
            | I::NewFloatingPluginPane(..)
            | I::StartOrReloadPluginPane(..)
            | I::WarpTab { .. }
            | I::UpdateSessionInfos(..)
            | I::SerializeLayoutForResurrection
            | I::RenameSession(..)
            | I::BindNotificationRequest { .. }
            | I::ResolveNotification { .. }
            | I::DismissNotification(..)
            | I::AnimationTick
            | I::ContextMenuTimedOut(..)
            | I::SetContextMenu { .. }
            | I::CloseContextMenu(..)
            | I::ListClientsMetadata(..)
            | I::SetApplicationThemeConfig(..)
            | I::RerunCommandPane(..)
            | I::RunCommandInPane(..)
            | I::CopyTextToClipboard(..)
            | I::PaneTabsAction(..)
            | I::PaneTabs { .. }
            | I::Multipane { .. }
            | I::TogglePaneInGroup(..)
            | I::ToggleGroupMarking(..)
            | I::InterceptKeyPresses(..)
            | I::ClearKeyPressesIntercepts(..)
            | I::ListKeyInterceptors { .. }
            | I::SetFollowedClient(..)
            | I::UpdateAvailableLayouts { .. }
            | I::ClearAllPluginHighlights(..)
            | I::InvalidateAgentEventProjects
            | I::AgentEventProjects(..)
            | I::SubscribeAgentEvents(..)
            | I::SetCliEventSubscribersPresent(..)
            | I::SetPluginPaneRenderReportWanted(..)
            | I::AgentControl(..)
            | I::AgentControlReply(..)
            | I::WebLiveAgents { .. }
            | I::WebManageAgent { .. }
            | I::WebFocusAgent { .. }
            | I::CleanupAgentTab(..)
            | I::AgentReport(..)
            | I::SetQuitNotice(..)
            | I::SetPaneCloseGuard { .. }
            | I::DropPaneCloseGuards { .. }
            | I::ClearHintTextCache
            | I::BroadcastModeUpdate(..)
            | I::ClosePaneByRef(..)
            | I::FocusHostSession(..)
            | I::FocusGuestSession(..)
            | I::ToggleHostFullscreen(..) => Profile::new(HELD),
            // These carry a pane id but are not settled before dispatch. Each kind is
            // explained below. Refusing any of them for a headless plugin would be a behavior
            // change, not a classification.
            //
            // A query that answers on its own channel, or writes where it was asked to.
            I::DumpScreen(..) | I::UpdatePaneMetadata { .. } => Profile::new(HELD),
            // A launch, warp or agent placement in place of, or beside, the pane it names:
            // placement resolves that pane.
            I::NewInPlacePluginPane(..)
            | I::LaunchOrFocusPlugin(..)
            | I::LaunchPlugin(..)
            | I::OpenPluginPaneInPlaceOfPaneId { .. }
            | I::WarpPane { .. }
            | I::ResolveAgentTab { .. } => Profile::new(HELD),
            // A pane's lifecycle as its owner reports it: the slot a plugin gives up, a picker
            // it retires, a closed pane's render subscribers.
            I::GiveUpSlot(..) | I::RetirePicker { .. } | I::NotifyPaneClosedToSubscribers { .. } => {
                Profile::new(HELD)
            },
            // A terminal's own state, from its process, its supervisor, its agent or a nested
            // session inside it.
            I::ClearCommandOutputFlash(..)
            | I::SetPaneSuspended(..)
            | I::NestedSessionMessageFromPane { .. }
            | I::NestedGuestPingTick { .. }
            | I::GuestModalChoice { .. }
            | I::RestartAgentPane { .. }
            | I::SetPaneAgentActivity(..)
            | I::ReconcileRestoredClaude { .. } => Profile::new(HELD),
            // The palette or context menu acting on its own pane.
            I::ActivateCommandPaletteAction { .. }
            | I::MoveCommandPalettePane { .. }
            | I::ActivateContextMenuItem { .. } => Profile::new(HELD),
            // Decorations, highlights, subscriptions and pointers, applied to the panes they
            // find with nobody waiting on an answer. `SetPaneTitlePrefix` also parks for a
            // pane still being placed.
            I::SetPaneTitlePrefix(..)
            | I::SetPaneSubtitle(..)
            | I::SetProjectContext(..)
            | I::ClearScroll(..)
            | I::PluginNotify { .. }
            | I::AddHighlightPaneFrameColorOverride(..)
            | I::FlashPaneFrameColor(..)
            | I::GroupAndUngroupPanes(..)
            | I::HighlightAndUnhighlightPanes(..)
            | I::SetPluginRegexHighlights { .. }
            | I::ClearPluginHighlights { .. }
            | I::SubscribeToPaneRenders { .. } => Profile::new(HELD),
        }
    }
}
