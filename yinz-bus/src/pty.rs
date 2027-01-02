use crate::os_input_output::AsyncReader;
use crate::route::NotificationEnd;
use crate::screen::ScreenInstruction;
use crate::{
    plugins::{DumpSessionLayoutResponse, PluginId},
    session_layout_metadata::SessionLayoutMetadata,
    ClientId, PaneId,
};
use std::time::Instant;
use std::{collections::HashMap, path::PathBuf};
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::internal_ids::TerminalId;

use yinz_runtime::errors::prelude::*;
use yinz_types::pane_size::Size;
use yinz_types::{agent::AgentInfo, geometry::FloatingPaneCoordinates};
use {
    yinz_types::data::CommandOrPlugin, yinz_types::data::GetPaneCwdResponse,
    yinz_types::data::GetPaneGitProbeResponse, yinz_types::data::GetPanePidResponse,
    yinz_types::data::GetPaneRunningCommandResponse, yinz_types::data::GetPanesMetadataResponse,
    yinz_types::data::NewPanePlacement, yinz_types::data::OverlayPlacement,
    yinz_types::data::SessionInfo, yinz_types::data::WarpPlacement, yinz_types::data::WarpedPane,
    yinz_types::data::WarpedTab, yinz_types::input::command::RunCommand,
    yinz_types::input::command::TerminalAction, yinz_types::input::layout::FloatingPaneLayout,
    yinz_types::input::layout::RunPluginOrAlias, yinz_types::input::layout::TabLayoutInfo,
    yinz_types::input::layout::TiledPaneLayout,
};

pub type VteBytes = Vec<u8>;

/// Build the screen update using the caller's exit policy (editors always close).
pub fn terminal_exit_instruction(
    pane_id: PaneId,
    exit_status: Option<i32>,
    command: RunCommand,
    hold_on_close: bool,
) -> ScreenInstruction {
    if hold_on_close {
        ScreenInstruction::HoldPane(pane_id, exit_status, command)
    } else {
        ScreenInstruction::ClosePane(pane_id, None, None, exit_status)
    }
}

/// A running child has no exit status; an exited child may lack a numeric status.
pub fn held_command_on_exit(
    command: &RunCommand,
    child_exit_status: Option<Option<i32>>,
) -> Option<RunCommand> {
    child_exit_status
        .filter(|_| command.hold_on_close)
        .map(|_| command.clone())
}

/// The shell a pane runs when neither the command nor the config names one: `$SHELL`, or
/// `/bin/sh` when that is unset.
pub fn get_default_shell() -> PathBuf {
    shell_or_default(std::env::var("SHELL").ok())
}

fn shell_or_default(shell: Option<String>) -> PathBuf {
    // Resolve the command on the host that will run it. It might be a bare
    // name on PATH or a path that only exists on a remote host.
    shell.map(PathBuf::from).unwrap_or_else(|| {
        log::warn!("Cannot read SHELL env, falling back to use /bin/sh");
        PathBuf::from("/bin/sh")
    })
}

/// Pane launch and session saving must agree on which program edits files.
pub fn default_editor_command(configured: Option<PathBuf>) -> PathBuf {
    configured.unwrap_or_else(|| {
        std::env::var("EDITOR")
            .or_else(|_| std::env::var("VISUAL"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("vi"))
    })
}

#[cfg(test)]
#[path = "unit/pty_defaults.rs"]
mod defaults_tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientTabIndexOrPaneId {
    ClientId(ClientId),
    ClientIdNoFocus(ClientId),
    TabIndex(TabId),
    TabIndexForClient(TabId, ClientId),
    TabIndexNoFocus(TabId),
    /// Beside this pane. No client is taken to the new pane, but a stack that it has to join
    /// opens on it.
    PaneId(PaneId),
    /// Beside this pane, and a stack that the new pane has to join stays open on the pane that is
    /// focused there.
    PaneIdNoFocus(PaneId),
    /// Beside `PaneId`, or - when no tab holds it - in the tab `ClientId` is looking at.
    ///
    /// What a plugin means by "near me". A plugin loaded while no client was attached has no
    /// pane of its own yet: its `AddPlugin` is still parked in
    /// `pending_events_waiting_for_client`, so nothing it opens can be placed beside it. The
    /// pane it asked for must still land somewhere rather than be forgotten and killed.
    PaneIdOrClient(PaneId, ClientId),
}

/// What becomes of the pane that a pane opened in place of another replaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplacedPane {
    /// It closes.
    Close,
    /// It hides behind the new pane, and comes back when the new pane exits or closes
    /// itself. An explicit close of either one closes both: they are two halves of one
    /// thing, such as the `agent_exit` screen over its finished agent.
    Suppress,
    /// It hides behind the new pane, which only borrows its slot: every close of the new
    /// pane, explicit or not, puts it back. This is what a plugin gets when it opens a pane
    /// in place of another one, so that closing a held command it ran cannot also take the
    /// plugin and whatever the plugin stands in for with it.
    Lend,
}

impl ReplacedPane {
    /// `Close` or `Suppress`, for the callers that only ever had a boolean.
    pub fn closed_if(close_replaced_pane: bool) -> Self {
        if close_replaced_pane {
            ReplacedPane::Close
        } else {
            ReplacedPane::Suppress
        }
    }
    /// `Close` or `Lend`, for the plugin commands that open a pane in place of another.
    pub fn lent_unless_closed(close_replaced_pane: bool) -> Self {
        if close_replaced_pane {
            ReplacedPane::Close
        } else {
            ReplacedPane::Lend
        }
    }
    pub fn closes(self) -> bool {
        self == ReplacedPane::Close
    }
}

/// What `Pty::adopt_terminal` hands back so Screen can build the pane.
#[derive(Debug, Clone)]
pub struct AdoptedPane {
    pub terminal_id: TerminalId,
    pub cmd: RunCommand,
    /// Output the supervisor caught while nobody was attached. Replayed into the
    /// pane after the transferred screen and before any live bytes, so the
    /// hand-off costs nothing.
    pub buffered: Vec<u8>,
    /// `Some` when the child is already gone, so the pane can arrive held rather
    /// than pretending to run.
    pub child_exit_status: Option<Option<i32>>,
}

/// Every supervisor in an adopted tab, in the order its layout expects them.
///
/// There is no room here for a pane that failed to attach. A tab's layout places
/// panes by position, so a missing one does not leave a hole — it shifts every
/// pane after it into the wrong slot. `Pty::adopt_tab` therefore takes the whole
/// tab or none of it, releasing anything it had already attached before giving
/// up, which puts the tab back exactly where a rollback can find it.
#[derive(Debug, Clone)]
pub struct AdoptedTabPanes {
    pub tiled: Vec<AdoptedPane>,
    pub floating: Vec<AdoptedPane>,
}

/// One adopted terminal, waiting for the tab that will hold it.
#[derive(Debug, Clone)]
pub struct AdoptedTabTerminal {
    pub agent_input: Option<yinz_types::data::WarpedAgentInput>,
    pub held: Option<yinz_types::data::HeldTerminal>,
    pub terminal_id: TerminalId,
    pub cmd: RunCommand,
    pub agent: Option<AgentInfo>,
    /// `Some` when the child has already exited, so the pane arrives held
    /// showing the status it exited with rather than pretending to run.
    pub child_exit_status: Option<Option<i32>>,
    /// The pane's screen as it was in the session it left, followed by whatever
    /// its supervisor caught while nobody was attached.
    ///
    /// Replayed by the pty thread rather than by Screen, and that is the whole
    /// reason it travels back here. Screen builds a warped tab by asking for a
    /// `NewTab`, which goes out through the plugin thread and only comes back as
    /// an `ApplyLayout` much later — so bytes Screen sent itself would arrive
    /// before the panes existed, and be dropped. Sending them from here puts
    /// them behind that `ApplyLayout` on the same channel, which is exactly
    /// where a normal pane's first output sits.
    pub replay: Vec<u8>,
    /// The default caption the pane was wearing (`WarpedPane::caption`), applied once the pane
    /// exists, for the same reason as `replay`.
    pub caption: Option<String>,
}

impl AdoptedTabTerminal {
    /// The command to hold the pane for on arrival: only a pane whose child has
    /// exited *and* that would have been held in its old session. One that would
    /// have closed there is closed here too (`Pty::apply_layout`).
    pub fn hold_for_command(&self) -> Option<RunCommand> {
        match &self.held {
            Some(held) => held.first_run.then(|| self.cmd.clone()),
            None => held_command_on_exit(&self.cmd, self.child_exit_status),
        }
    }
}

/// The tiled and floating halves of a tab's adopted terminals, in the order
/// their slots are filled.
pub type AdoptedTabTerminals = (Vec<AdoptedTabTerminal>, Vec<AdoptedTabTerminal>);

#[doc(hidden)]
pub struct SpawnedTerminal {
    pub terminal_id: TerminalId,
    pub reader: Box<dyn AsyncReader>,
    pub child_pid: Option<ProcessId>,
}

impl std::fmt::Debug for SpawnedTerminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedTerminal")
            .field("terminal_id", &self.terminal_id)
            .field("child_pid", &self.child_pid)
            .finish_non_exhaustive()
    }
}

#[doc(hidden)]
pub struct SpawnedRerun {
    pub reader: Box<dyn AsyncReader>,
    pub child_pid: Option<ProcessId>,
}

impl std::fmt::Debug for SpawnedRerun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedRerun")
            .field("child_pid", &self.child_pid)
            .finish_non_exhaustive()
    }
}

/// A re-run of a command in an existing pane, while its remote spawn is off
/// the pty thread. Everything the completion needs was captured before the
/// worker started, so the pty thread never has to read pane state that may
/// have changed underneath a boot.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct PendingRerun {
    pub pane_id: PaneId,
    pub run_command: RunCommand,
    /// Confirmed only when this generation starts in a live pane.
    pub completion_tx: Option<NotificationEnd>,
    /// Which request this is; a completion whose generation the pane no longer
    /// carries belongs to a pane that was closed meanwhile.
    pub generation: u64,
    pub previous_host: Option<String>,
    pub requested_cwd: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct PendingTerminalSpawn {
    pub terminal_id: TerminalId,
    pub generation: u64,
    pub terminal_action: TerminalAction,
}

/// What a spawn worker hands back: the job, plus its result by value.
#[doc(hidden)]
#[derive(Debug)]
pub enum PendingSpawn {
    Terminal(PendingTerminalSpawn, Result<SpawnedTerminal>),
    Rerun(Box<PendingRerun>, Result<SpawnedRerun>),
}

/// Instructions related to PTYs (pseudoterminals).
#[derive(Debug, strum_macros::IntoStaticStr)]
pub enum PtyInstruction {
    ManagedTerminalPlaced {
        terminal_id: TerminalId,
        generation: u64,
        decision: crate::route::ManagedPlacementDecision,
    },
    StartAgentReservation {
        terminal_id: TerminalId,
        command: RunCommand,
        completion: NotificationEnd,
    },
    SessionMigration(crate::migration::PtyRequest),
    WarpReplayFinished(TerminalId),
    SpawnTerminal(
        Option<TerminalAction>,
        Option<String>,
        NewPanePlacement,
        bool, // start suppressed
        ClientTabIndexOrPaneId,
        Option<NotificationEnd>, // completion signal
        bool,                    // set_blocking
    ), // bool (if Some) is
    // should_float, String is an optional pane name
    /// Get a terminal for the pane of a client's app. Nothing starts in it. The answer is
    /// `ScreenInstruction::AppPaneReserved`.
    ReserveAppPane(yinz_types::app_pane::AppPaneId),
    /// A spawn worker is done: the terminals a spawn, layout or rerun
    /// asked for are resolved and started (or failed), and the pty thread can
    /// finish the job the way it would have had the spawn been local.
    SpawnResolved(PendingSpawn),
    /// The writer has discarded input from this failed launch.
    StartupWritesCancelled {
        terminal_id: TerminalId,
        generation: u64,
    },
    /// Screen has placed this launch and the writer has flushed its resize batch.
    TerminalPlaced {
        terminal_id: TerminalId,
        generation: u64,
        placement: Option<(yinz_types::pane_size::TerminalSize, TabId)>,
    },
    /// Open a scrollback dump from [`crate::scrollback_dump`] in an editor that replaces the
    /// target pane. The editor pane owns the dump: the pty thread deletes it when that pane
    /// closes or cannot be started.
    OpenInPlaceEditor(
        PathBuf,
        Option<usize>,
        ClientTabIndexOrPaneId,
        Option<NotificationEnd>,
    ), // Option<usize> is the optional line number
    UpdateActivePane(Option<PaneId>, ClientId),
    /// The client has gone: forget the pane it was focused on. The screen sends it after the
    /// client's last `UpdateActivePane`, on the same channel.
    RemoveClient(ClientId),
    GoToTab(TabNumber, ClientId),
    NewTab(Box<PtyNewTabRequest>),
    OverrideLayout(Box<PtyOverrideLayoutRequest>),
    ClosePane(PaneId, Option<NotificationEnd>),
    /// Close a held pane that has moved to another session, as `ClosePane` does, except that
    /// its scrollback dump (if it is an editor) is not deleted: the session that took the pane
    /// now owns the dump.
    CloseDepartedPane(PaneId),
    CloseTab(Vec<PaneId>),
    /// Give a pane's supervisor up so another session can take it, keeping the
    /// child alive. The opposite of `ClosePane` in the one way that matters.
    ///
    /// The reply goes back to Screen as `ScreenInstruction::PaneReleasedForWarp`
    /// rather than down a response channel, because Screen must not block on this
    /// thread — and because by the time it lands, the reader task is gone and
    /// every `PtyBytes` it ever emitted is already queued ahead of it, so what
    /// Screen serializes next is exactly what the user was looking at.
    ReleaseTerminalForWarp {
        held: Option<yinz_types::data::HeldTerminal>,
        terminal_id: TerminalId,
        to_session: SessionName,
        placement: WarpPlacement,
        client_id: ClientId,
        /// When the caller stops waiting. See
        /// [`ReleaseTerminalsForWarp`](Self::ReleaseTerminalsForWarp).
        deadline: Instant,
    },
    /// Take a detached supervisor over into this session and give it a pane.
    AdoptTerminal {
        payload: Box<WarpedPane>,
        placement: WarpPlacement,
        client_id: ClientId,
        /// Answered once the supervisor is attached: from then on this session
        /// owns it, and a caller must not roll back.
        response_channel: crossbeam::channel::Sender<Result<()>>,
        /// Kept until the pane is placed, when this adoption is a rollback.
        hold: Option<crate::warp::PaneWarpHold>,
        /// Answered after `response_channel`, once Screen knows whether the pane
        /// was placed. An error means the terminal was given back. Dropped
        /// unanswered by a group adoption, whose `response_channel` already
        /// waits for placement.
        placed: crossbeam::channel::Sender<Result<()>>,
    },
    /// Detach an adopted terminal that Screen could not give a pane, so its
    /// supervisor can be adopted again by hand. A held terminal has no
    /// supervisor and is closed.
    GiveBackAdoptedTerminal {
        terminal_id: TerminalId,
        held: bool,
        /// From `warp::recovery_command`; empty for a held terminal.
        recovery: String,
        /// The adopter's `placed` channel, told once the terminal is given back.
        placed: Option<crossbeam::channel::Sender<Result<()>>>,
    },
    /// Release an unplaced tab before the source gets permission to reclaim it.
    GiveBackAdoptedTab {
        /// Pending claim to revoke, if the tab made it past initial validation.
        claim: Option<String>,
        terminals: Vec<(TerminalId, bool)>,
        reason: String,
        placed: crossbeam::channel::Sender<Result<()>>,
        hold: Option<crate::warp::PaneWarpHold>,
    },
    /// Give up every supervisor in a tab at once.
    ///
    /// Batched rather than looped by the caller because the reply is what Screen
    /// waits on before serializing the tab: N separate replies would mean N
    /// chances to serialize a tab that is only half released.
    ReleaseTerminalsForWarp {
        held: std::collections::HashMap<TerminalId, yinz_types::data::HeldTerminal>,
        tab_index: TabId,
        terminal_ids: Vec<TerminalId>,
        /// The moment the warp's caller stops waiting for an answer.
        ///
        /// Carried rather than re-derived because a release that outlives the
        /// caller is worse than a release that fails: by the time it lands,
        /// Screen has nobody to hand the tab to and every process in it is
        /// running unwatched. A remote pane's release is a round trip over ssh
        /// with a budget of its own, and until this was plumbed through, that
        /// budget was a constant unrelated to the caller's — so a tab with two
        /// remote panes spent the caller's entire ten seconds before the first
        /// word came back. Now every leg answers to the same clock.
        deadline: Instant,
    },
    /// Say in a pane that its warp cut it loose, and hold it.
    ///
    /// For the cases Screen is the one to notice — a tab released for a warp
    /// nobody was waiting on, most of all. The message has to be written on this
    /// thread using the restart command captured before its metadata was removed.
    StrandPaneAfterWarp {
        terminal_id: TerminalId,
        run_command: RunCommand,
        why: String,
        recovery: Option<String>,
    },
    /// Take a whole tab's supervisors over into this session.
    AdoptTab {
        payload: Box<WarpedTab>,
        client_id: ClientId,
        hold: Option<crate::warp::PaneWarpHold>,
        response_channel: crossbeam::channel::Sender<Result<()>>,
    },
    /// Set aside a tab's adopted terminals for the `NewTab` that will place them.
    ///
    /// Sent by Screen immediately before that `NewTab` goes out through the
    /// plugin thread, which is what makes the pairing safe: this is enqueued
    /// first, so it is always here by the time the tab comes back round, and it
    /// uses the tab incarnation so even a delayed request for a recycled tab ID
    /// cannot take it.
    ClaimAdoptedTab {
        claim: String,
        terminals: AdoptedTabTerminals,
    },
    ReRunCommandInPane(PaneId, RunCommand, Option<NotificationEnd>),
    DropToShellInPane {
        pane_id: PaneId,
        /// The session's configured default shell, as `Tab::default_shell` holds it.
        shell: PathBuf,
        working_dir: Option<PathBuf>,
        completion_tx: Option<NotificationEnd>,
    },
    SpawnInPlaceTerminal(
        Option<TerminalAction>,
        Option<String>,
        ReplacedPane,
        ClientTabIndexOrPaneId,
        Option<NotificationEnd>, // completion signal
    ), // String is an optional pane name
    DumpLayout(SessionLayoutMetadata, ClientId, Option<NotificationEnd>),
    DumpLayoutToPlugin {
        session_layout_metadata: SessionLayoutMetadata,
        plugin_id: PluginId,
        response_channel: crossbeam::channel::Sender<DumpSessionLayoutResponse>,
        trace: crate::plugins::LayoutQueryTrace,
    },
    LogLayoutToHd(SessionLayoutMetadata),
    SaveSessionToDisk {
        session_name: SessionName,
        session_info: SessionInfo,
        session_layout_metadata: SessionLayoutMetadata,
        /// The session is ending: save only what the periodic save would, as the last save.
        ending: bool,
        completion_tx: Option<NotificationEnd>,
    },
    ResolveOverlayTabCwd {
        id: yinz_types::pane_tabs::PaneTabsId,
        client_id: ClientId,
        cwd: Option<PathBuf>,
    },
    FillPluginCwd(Box<FillPluginCwdRequest>),
    ReloadPlugin {
        should_float: Option<bool>,
        pane_title: Option<String>,
        run_plugin: RunPluginOrAlias,
        tab_index: TabId,
        size: Size,
        completion_tx: Option<NotificationEnd>,
    },
    ListClientsMetadata(SessionLayoutMetadata, ClientId, Option<NotificationEnd>),
    Reconfigure {
        client_id: ClientId,
        default_editor: Option<PathBuf>,
        post_command_discovery_hook: Option<String>,
    },
    ListClientsToPlugin(SessionLayoutMetadata, PluginId, ClientId, Option<u64>),
    ReportPluginCwd(PluginId, PathBuf),
    SendSigintToPaneId(PaneId),
    SendSigkillToPaneId(PaneId),
    /// Continue a pane whose root process was stopped by `^Z`.
    ResumeSuspendedPane(PaneId),
    GetPanePid {
        pane_id: PaneId,
        response_channel: crossbeam::channel::Sender<GetPanePidResponse>,
    },
    GetPaneRunningCommand {
        pane_id: PaneId,
        response_channel: crossbeam::channel::Sender<GetPaneRunningCommandResponse>,
    },
    GetPaneCwd {
        pane_id: PaneId,
        response_channel: crossbeam::channel::Sender<GetPaneCwdResponse>,
    },
    /// `GetPaneRunningCommand` and `GetPaneCwd` for many panes in one batch.
    GetPanesMetadata {
        pane_ids: Vec<PaneId>,
        response_channel: crossbeam::channel::Sender<GetPanesMetadataResponse>,
    },
    GetPaneGitProbe {
        refresh_token: Option<String>,
        pane_id: PaneId,
        cwd: String,
        response_channel: crossbeam::channel::Sender<GetPaneGitProbeResponse>,
    },
    PollAgentThemes,
    UpdateAndReportCwds,
    NotifyCwdFromOsc7(TerminalId, PathBuf),
    Exit,
}

/// The payload of [`PtyInstruction::NewTab`].
#[derive(Debug)]
pub struct PtyNewTabRequest {
    pub cwd: Option<PathBuf>,
    pub terminal_action: Option<TerminalAction>,
    pub tab_layout: Option<TiledPaneLayout>,
    pub floating_panes_layout: Vec<FloatingPaneLayout>,
    pub tab_id: TabId,
    pub plugin_ids: crate::plugins::LayoutPlugins,
    pub initial_panes: Option<Vec<CommandOrPlugin>>,
    pub block_on_first_terminal: bool,
    pub should_change_focus_to_new_tab: bool,
    pub client_id: ClientId,
    /// The completion signal.
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`PtyInstruction::OverrideLayout`].
#[derive(Debug)]
pub struct PtyOverrideLayoutRequest {
    pub cwd: Option<PathBuf>,
    pub default_shell: Option<TerminalAction>,
    pub tab_cleanup: crate::screen::OverrideTabCleanup,
    /// The resolved tab id, layout and plugin ids for each tab.
    pub tab_layouts_with_plugin_ids: Vec<(
        TabId,
        TabLayoutInfo,
        HashMap<RunPluginOrAlias, Vec<PluginId>>,
    )>,
    pub retain_existing_terminal_panes: bool,
    pub retain_existing_plugin_panes: bool,
    pub client_id: ClientId,
    pub completion_tx: Option<NotificationEnd>,
}

/// The payload of [`PtyInstruction::FillPluginCwd`].
#[derive(Debug)]
pub struct FillPluginCwdRequest {
    pub should_float: Option<bool>,
    /// Whether the plugin is opened in place of another pane.
    pub should_be_open_in_place: bool,
    pub close_replaced_pane: bool,
    pub pane_title: Option<String>,
    pub run: RunPluginOrAlias,
    pub tab_id: TabId,
    /// The pane to replace if the plugin is opened in place.
    pub pane_id_to_replace: Option<PaneId>,
    pub client_id: ClientId,
    pub size: Size,
    pub skip_cache: bool,
    /// If `Some`, the cwd is not filled and the message is just forwarded.
    pub cwd: Option<PathBuf>,
    pub should_focus_plugin: Option<bool>,
    pub floating_pane_coordinates: Option<FloatingPaneCoordinates>,
    pub completion_tx: Option<NotificationEnd>,
    /// The overlay placement the launcher stated outright, rather than the one derived from the
    /// plugin's own `overlay`/`modal` configuration.
    pub overlay_placement: Option<OverlayPlacement>,
}

#[cfg(any(test, feature = "test-support"))]
impl PtyInstruction {
    /// Report this instruction's completion now, as a test's mock pty thread does when it
    /// records the instruction: each completion handle is replaced by a copy without the
    /// original's channel, and dropping the original tells its waiter the action is done. The
    /// derived `Clone` this enum no longer has did the same when a mock logged a clone.
    pub fn release_completion(&mut self) {
        match self {
            Self::StartAgentReservation { completion, .. } => *completion = completion.clone(),
            Self::NewTab(request) => request.completion_tx = request.completion_tx.clone(),
            Self::OverrideLayout(request) => request.completion_tx = request.completion_tx.clone(),
            Self::FillPluginCwd(request) => request.completion_tx = request.completion_tx.clone(),
            Self::SpawnTerminal(_, _, _, _, _, completion, _)
            | Self::OpenInPlaceEditor(_, _, _, completion)
            | Self::ClosePane(_, completion)
            | Self::ReRunCommandInPane(_, _, completion)
            | Self::DropToShellInPane {
                completion_tx: completion,
                ..
            }
            | Self::SpawnInPlaceTerminal(_, _, _, _, completion)
            | Self::DumpLayout(_, _, completion)
            | Self::SaveSessionToDisk {
                completion_tx: completion,
                ..
            }
            | Self::ReloadPlugin {
                completion_tx: completion,
                ..
            }
            | Self::ListClientsMetadata(_, _, completion) => *completion = completion.clone(),
            _ => {},
        }
    }

    /// A copy of a logged request for a test snapshot, built field by field because
    /// `PtyInstruction` is not `Clone`. A completion is copied as `NotificationEnd::clone`
    /// copies one, without the original's channel, which is what those snapshots record. Only
    /// the requests tests snapshot are covered; any other instruction gives `None`.
    pub fn snapshot_copy(&self) -> Option<Self> {
        match self {
            Self::SpawnTerminal(
                action,
                name,
                placement,
                suppressed,
                target,
                completion,
                blocking,
            ) => Some(Self::SpawnTerminal(
                action.clone(),
                name.clone(),
                placement.clone(),
                *suppressed,
                *target,
                completion.clone(),
                *blocking,
            )),
            Self::SpawnInPlaceTerminal(action, name, replaced, target, completion) => {
                Some(Self::SpawnInPlaceTerminal(
                    action.clone(),
                    name.clone(),
                    *replaced,
                    *target,
                    completion.clone(),
                ))
            },
            Self::FillPluginCwd(request) => {
                Some(Self::FillPluginCwd(Box::new(FillPluginCwdRequest {
                    should_float: request.should_float,
                    should_be_open_in_place: request.should_be_open_in_place,
                    close_replaced_pane: request.close_replaced_pane,
                    pane_title: request.pane_title.clone(),
                    run: request.run.clone(),
                    tab_id: request.tab_id,
                    pane_id_to_replace: request.pane_id_to_replace,
                    client_id: request.client_id,
                    size: request.size,
                    skip_cache: request.skip_cache,
                    cwd: request.cwd.clone(),
                    should_focus_plugin: request.should_focus_plugin,
                    floating_pane_coordinates: request.floating_pane_coordinates.clone(),
                    completion_tx: request.completion_tx.clone(),
                    overlay_placement: request.overlay_placement.clone(),
                })))
            },
            _ => None,
        }
    }
}
