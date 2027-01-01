//! Completion payloads carried by the thread bus. Action dispatch lives in `yinz-routing`.
use crate::PaneId;
use std::path::Path;
use tokio::sync::oneshot;
use yinz_types::{data::UnblockCondition, internal_ids::TabId};

/// A size is insufficient evidence for a managed provider launch.
#[derive(Clone, Debug)]
pub enum ManagedPlacementDecision {
    Accepted {
        launch_id: String,
        slot: yinz_types::agent::launch::LaunchSlot,
        size: yinz_types::pane_size::TerminalSize,
    },
    Rejected {
        launch_id: String,
        reason: yinz_types::agent::launch::LaunchReason,
    },
}

/// A NewTab reservation follows its work through the plugin host and PTY.
/// Only an adoption has a claim for terminals that already exist.
#[derive(Debug, Clone)]
pub struct LayoutReservation {
    pub lifetime: std::sync::Weak<()>,
    pub adoption: Option<String>,
}

/// A weak reference pins a tab incarnation without keeping a closed tab alive.
#[derive(Debug, Clone)]
pub struct AgentTabPlacement {
    pub tab_id: TabId,
    pub lifetime: std::sync::Weak<()>,
    pub created: bool,
    pub controller_ref: Option<yinz_types::internal_ids::SupervisorId>,
    pub stack_controller: Option<PaneId>,
}

#[derive(Debug, Clone)]
pub struct ActionCompletionResult {
    /// True only when the action owner acknowledged completion.
    pub confirmed: bool,
    /// The switch reached its viewer and the source socket remains interactive.
    pub switch_source_retained: bool,
    pub agent_tab: Option<AgentTabPlacement>,
    pub exit_status: Option<i32>,
    pub affected_pane_id: Option<PaneId>,
    pub affected_tab_id: Option<TabId>,
    pub created_tab_id: Option<TabId>,
    pub error_message: Option<String>,
    pub stdout_message: Option<String>,
}

// This is used to wait for actions that span multiple threads until they logically end
// dropping this struct sends a notification through the oneshot channel to the receiver, letting
// it know the action is ended and thus releasing it
//
// Note: Cloning this struct DOES NOT clone that internal receiver, it only implements Clone so
// that it can be included in various other larger structs - DO NOT RELY ON CLONING IT!
pub struct NotificationEnd {
    channel: Option<oneshot::Sender<ActionCompletionResult>>,
    /// Direct agent control waits for both placement and process startup.
    pub wait_for_agent_start: bool,
    pub launch: Option<std::sync::Arc<crate::agent_launch::LaunchGate>>,
    /// Entries a managed launch writes to its pane when Screen places it.
    pub pane_metadata: yinz_types::data::PaneMetadataMap,
    /// The source of a duplicate or fork, checked by Screen before placement.
    pub agent_source: Option<crate::os_input_output::TerminalSource>,
    /// Focus at launch, before a manifest build releases the action barrier.
    pub plugin_build_target: Option<PaneId>,
    /// The tab reserved for a NewTab request, even for a detached caller.
    pub layout_tab: Option<Box<LayoutReservation>>,
    placement_pending: bool,
    /// Reported as the error when the handle drops before an owner confirms: see
    /// `require_confirmation`.
    unconfirmed_failure: Option<String>,
    /// An owner said the work is done: see `confirm`.
    done: bool,
    pub switch_source_retained: bool,
    pub agent_tab: Option<AgentTabPlacement>,
    pub created_tab_id: Option<TabId>,
    requires_input_barrier: bool,
    /// See `complete_when_queued`.
    completes_when_queued: bool,
    exit_status: Option<i32>,
    unblock_condition: Option<UnblockCondition>,
    affected_pane_id: Option<PaneId>, // optional payload of the pane id affected by this action
    affected_tab_id: Option<TabId>,   // optional payload of the tab id affected by this action
    error_message: Option<String>,
    stdout_message: Option<String>,
    /// Handles answered together with this one, with its payload: see `join`.
    followers: Vec<NotificationEnd>,
}

// Hand-written so that `followers`, empty on every handle that was not `join`ed, does not show
// up in the many snapshots that hold a `NotificationEnd`.
impl std::fmt::Debug for NotificationEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("NotificationEnd");
        s.field("channel", &self.channel)
            .field("exit_status", &self.exit_status)
            .field("unblock_condition", &self.unblock_condition)
            .field("affected_pane_id", &self.affected_pane_id)
            .field("affected_tab_id", &self.affected_tab_id)
            .field("error_message", &self.error_message)
            .field("stdout_message", &self.stdout_message);
        if !self.followers.is_empty() {
            s.field("followers", &self.followers);
        }
        s.finish()
    }
}

impl Clone for NotificationEnd {
    fn clone(&self) -> Self {
        // Always clone as None - only the original holder should signal completion
        NotificationEnd {
            channel: None,
            wait_for_agent_start: self.wait_for_agent_start,
            launch: self.launch.clone(),
            pane_metadata: self.pane_metadata.clone(),
            agent_source: self.agent_source.clone(),
            plugin_build_target: self.plugin_build_target,
            layout_tab: self.layout_tab.clone(),
            placement_pending: self.placement_pending,
            unconfirmed_failure: self.unconfirmed_failure.clone(),
            done: self.done,
            switch_source_retained: self.switch_source_retained,
            agent_tab: self.agent_tab.clone(),
            created_tab_id: self.created_tab_id,
            requires_input_barrier: self.requires_input_barrier,
            completes_when_queued: self.completes_when_queued,
            exit_status: self.exit_status,
            unblock_condition: self.unblock_condition,
            affected_pane_id: self.affected_pane_id,
            affected_tab_id: self.affected_tab_id,
            error_message: self.error_message.clone(),
            stdout_message: self.stdout_message.clone(),
            followers: vec![],
        }
    }
}

impl NotificationEnd {
    pub fn new(sender: oneshot::Sender<ActionCompletionResult>) -> Self {
        NotificationEnd {
            channel: Some(sender),
            wait_for_agent_start: false,
            launch: None,
            pane_metadata: Default::default(),
            agent_source: None,
            plugin_build_target: None,
            layout_tab: None,
            placement_pending: false,
            unconfirmed_failure: None,
            done: false,
            switch_source_retained: false,
            agent_tab: None,
            created_tab_id: None,
            requires_input_barrier: false,
            completes_when_queued: false,
            exit_status: None,
            unblock_condition: None,
            affected_pane_id: None,
            affected_tab_id: None,
            error_message: None,
            stdout_message: None,
            followers: vec![],
        }
    }

    pub fn detached() -> Self {
        let (sender, _) = oneshot::channel();
        let mut notification = Self::new(sender);
        notification.channel = None;
        notification
    }

    pub fn layout_lifetime(&self) -> Option<&std::sync::Weak<()>> {
        self.layout_tab
            .as_ref()
            .map(|tab| &tab.lifetime)
            .or_else(|| self.agent_tab.as_ref().map(|tab| &tab.lifetime))
    }

    /// Avoid starting more work for a cancelled layout. Screen still verifies
    /// the reservation when applying a result, since the tab can close in flight.
    pub fn cancel_if_layout_closed(&mut self, tab_id: TabId) -> bool {
        if self
            .layout_lifetime()
            .is_some_and(|tab| tab.strong_count() == 0)
        {
            self.set_exit_status(1);
            self.set_error_message(format!("Tab {tab_id} closed while the layout was loading"));
            return true;
        }
        false
    }

    pub fn for_agent_layout(placement: AgentTabPlacement) -> Self {
        let (sender, _) = oneshot::channel();
        let mut notification = Self::new(sender);
        notification.channel = None;
        notification.agent_tab = Some(placement);
        notification
    }

    /// Input from an interactive client. The client's next message waits for it, so it completes
    /// once its bytes are queued.
    pub fn new_client_input(sender: oneshot::Sender<ActionCompletionResult>) -> Self {
        let mut completion = Self::new_cli_input(sender);
        completion.complete_when_queued();
        completion
    }

    /// Input that a CLI command writes to a pane. It completes only when the terminal has accepted
    /// it, because the command reports whether it was delivered.
    pub fn new_cli_input(sender: oneshot::Sender<ActionCompletionResult>) -> Self {
        let mut completion = Self::new(sender);
        completion.requires_input_barrier = true;
        completion
    }

    pub fn requires_input_barrier(&self) -> bool {
        self.requires_input_barrier
    }

    /// Complete once the PTY writer has queued the bytes, even if the terminal accepts none of
    /// them yet. Nobody learns of a failure after that, so this is only for interactive input.
    pub fn complete_when_queued(&mut self) {
        self.completes_when_queued = true;
    }

    pub fn completes_when_queued(&self) -> bool {
        self.completes_when_queued
    }

    /// Wait for every input target, reporting any target's write failure to the original caller.
    pub fn split_for_input(mut self, count: usize) -> Vec<Self> {
        if count == 0 {
            return vec![];
        }
        if count == 1 {
            return vec![self];
        }
        let mut completions = Vec::with_capacity(count);
        let mut results = Vec::with_capacity(count);
        for _ in 0..count {
            let (tx, rx) = oneshot::channel();
            let mut completion = Self::new(tx);
            completion.requires_input_barrier = self.requires_input_barrier;
            completion.completes_when_queued = self.completes_when_queued;
            completions.push(completion);
            results.push(rx);
        }
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            for result in results {
                let error = match result.await {
                    Ok(result) => result.error_message,
                    Err(error) => Some(format!("input completion lost: {error}")),
                };
                if self.error_message.is_none() {
                    self.error_message = error;
                }
            }
        });
        completions
    }

    /// Keep Screen's placement result and
    /// acknowledge only after the process has started as well. Each owner gets
    /// its own handle, so neither can complete the caller on its own.
    pub fn split_for_startup(mut self) -> (Self, Self) {
        let (placed_tx, placed_rx) = oneshot::channel();
        let mut placement = self.clone();
        placement.channel = Some(placed_tx);
        let (started_tx, started_rx) = oneshot::channel();
        let startup = Self::new(started_tx);
        let mut channel = self.channel.take();
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            let (placed, started) = tokio::select! {
                _ = async {
                    if let Some(channel) = channel.as_mut() {
                        channel.closed().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => return,
                results = async { (placed_rx.await, started_rx.await) } => results,
            };
            self.channel = channel;
            match placed {
                Ok(placed) => {
                    self.agent_tab = placed.agent_tab;
                    self.created_tab_id = placed.created_tab_id;
                    self.affected_pane_id = placed.affected_pane_id;
                    self.affected_tab_id = placed.affected_tab_id;
                    self.exit_status = placed.exit_status;
                    self.stdout_message = placed.stdout_message;
                    self.error_message = placed.error_message;
                    self.placement_pending = false;
                },
                Err(error) => self.set_error_message(format!("pane placement reply lost: {error}")),
            }
            if self.error_message.is_none() {
                match started {
                    Ok(started) => {
                        self.exit_status = started.exit_status.or(self.exit_status);
                        self.error_message = started.error_message;
                    },
                    Err(error) => {
                        self.set_exit_status(1);
                        self.set_error_message(format!("command startup reply lost: {error}"));
                    },
                }
            }
            drop(self);
        });
        (placement, startup)
    }

    pub fn new_with_condition(
        sender: oneshot::Sender<ActionCompletionResult>,
        unblock_condition: UnblockCondition,
    ) -> Self {
        NotificationEnd {
            channel: Some(sender),
            wait_for_agent_start: false,
            launch: None,
            pane_metadata: Default::default(),
            agent_source: None,
            plugin_build_target: None,
            layout_tab: None,
            placement_pending: false,
            unconfirmed_failure: None,
            done: false,
            switch_source_retained: false,
            agent_tab: None,
            created_tab_id: None,
            requires_input_barrier: false,
            completes_when_queued: false,
            exit_status: None,
            unblock_condition: Some(unblock_condition),
            affected_pane_id: None,
            affected_tab_id: None,
            error_message: None,
            stdout_message: None,
            followers: vec![],
        }
    }

    pub fn set_exit_status(&mut self, exit_status: i32) {
        self.exit_status = Some(exit_status);
    }

    pub fn clear_exit_status(&mut self) {
        self.exit_status = None;
    }

    pub fn set_affected_pane_id(&mut self, pane_id: PaneId) {
        self.affected_pane_id = Some(pane_id);
    }

    pub fn clear_affected_pane_id(&mut self) {
        self.affected_pane_id = None;
    }

    pub fn set_affected_tab_id(&mut self, tab_id: TabId) {
        self.affected_tab_id = Some(tab_id);
        self.placement_pending = false;
    }

    pub fn complete_pane_placement(&mut self, tab_id: TabId) {
        self.placement_pending = false;
        // General new-pane actions print a pane ID. Adding a tab ID changes their output.
        if self.wait_for_agent_start {
            self.set_affected_tab_id(tab_id);
        }
    }

    pub fn wait_for_placement(&mut self) {
        self.placement_pending = true;
    }

    /// Report `failure` unless an owner calls `confirm` before the handle drops. A request whose
    /// handle can be dropped on an error path before its work is done (a save that never reached
    /// the disk) uses this so that dropping it cannot read as success.
    pub fn require_confirmation(&mut self, failure: String) {
        self.unconfirmed_failure = Some(failure);
    }

    /// The work is done: what `require_confirmation` waits for, and whatever becomes of the rest
    /// of the request ([`answer_after`]).
    pub fn confirm(&mut self) {
        self.unconfirmed_failure = None;
        self.done = true;
    }

    pub fn set_error_message(&mut self, message: String) {
        self.error_message = Some(message);
    }

    pub fn is_cancelled(&self) -> bool {
        self.channel
            .as_ref()
            .is_some_and(|channel| channel.is_closed())
    }

    pub fn set_stdout_message(&mut self, message: String) {
        self.stdout_message = Some(message);
    }

    pub fn unblock_condition(&self) -> Option<UnblockCondition> {
        self.unblock_condition
    }

    /// One handle standing for several waiters. When several requests were satisfied by running
    /// one of them (a run of identical plugin reloads collapsed into one), the survivor's handle
    /// is passed along the same path as before and the others ride inside it: they are answered
    /// when it is, with whatever it was told - the pane id an `AddPlugin` set on it, not the
    /// empty result a dropped handle reports. With no `primary`, the first of `others` stands in
    /// for it; with nothing at all, `None`.
    pub fn join(primary: Option<NotificationEnd>, others: Vec<NotificationEnd>) -> Option<Self> {
        let mut others = others.into_iter();
        let mut primary = primary.or_else(|| others.next())?;
        primary.followers.extend(others);
        Some(primary)
    }
}

impl Drop for NotificationEnd {
    fn drop(&mut self) {
        if self.placement_pending && self.error_message.is_none() {
            self.error_message = Some("pane was not placed in a live destination; the destination may have closed before its layout completed".into());
        }
        if self.error_message.is_none() {
            self.error_message = self.unconfirmed_failure.take();
        }
        // Followers are fields, dropped after this body: each sends the copy it is given here.
        for follower in self.followers.iter_mut() {
            follower.switch_source_retained = self.switch_source_retained;
            follower.agent_tab = self.agent_tab.clone();
            follower.created_tab_id = self.created_tab_id;
            follower.exit_status = self.exit_status;
            follower.affected_pane_id = self.affected_pane_id;
            follower.affected_tab_id = self.affected_tab_id;
            follower.error_message = self.error_message.clone();
            follower.stdout_message = self.stdout_message.clone();
        }
        if let Some(tx) = self.channel.take() {
            let result = ActionCompletionResult {
                confirmed: true,
                switch_source_retained: self.switch_source_retained,
                agent_tab: self.agent_tab.clone(),
                exit_status: self.exit_status,
                affected_pane_id: self.affected_pane_id,
                affected_tab_id: self.affected_tab_id,
                created_tab_id: self.created_tab_id,
                error_message: self.error_message.take(),
                stdout_message: self.stdout_message.take(),
            };
            let says_nothing = !self.done
                && !result.switch_source_retained
                && result.agent_tab.is_none()
                && result.exit_status.is_none()
                && result.affected_pane_id.is_none()
                && result.affected_tab_id.is_none()
                && result.created_tab_id.is_none()
                && result.error_message.is_none()
                && result.stdout_message.is_none();
            if says_nothing {
                RequestAnswers::hold_or_send(tx, result);
            } else {
                let _ = tx.send(result);
            }
        }
    }
}

/// Runs `request`, holding back the answer of each completion this thread drops meanwhile without
/// saying how its work went. Dropping a completion otherwise reads as success, and a request that
/// returns early drops the one it was given: if it fails, those completions carry its error and
/// exit status 1. A completion that already says something, or was handed to another thread, is
/// left alone. Nested requests answer for their own completions.
pub fn answer_after<T>(request: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut answers = RequestAnswers::begin();
    let result = request();
    answers.failure = result.as_ref().err().map(|error| format!("{error:#}"));
    result
}

type HeldAnswer = (
    oneshot::Sender<ActionCompletionResult>,
    ActionCompletionResult,
);

thread_local! {
    static HELD_ANSWERS: std::cell::RefCell<Vec<Vec<HeldAnswer>>> = const { std::cell::RefCell::new(vec![]) };
}

struct RequestAnswers {
    failure: Option<String>,
}

impl RequestAnswers {
    fn begin() -> Self {
        HELD_ANSWERS.with_borrow_mut(|requests| requests.push(vec![]));
        RequestAnswers {
            // What a request that panics leaves behind.
            failure: Some("the request ended before it was finished".into()),
        }
    }

    fn hold_or_send(
        sender: oneshot::Sender<ActionCompletionResult>,
        result: ActionCompletionResult,
    ) {
        let mut answer = Some((sender, result));
        // A thread that is exiting has no request to wait for.
        let _ = HELD_ANSWERS.try_with(|requests| {
            if let Some(request) = requests.borrow_mut().last_mut() {
                request.extend(answer.take());
            }
        });
        if let Some((sender, result)) = answer {
            let _ = sender.send(result);
        }
    }
}

impl Drop for RequestAnswers {
    fn drop(&mut self) {
        let held = HELD_ANSWERS.with_borrow_mut(Vec::pop).unwrap_or_default();
        for (sender, mut result) in held {
            if let Some(failure) = &self.failure {
                result.exit_status = Some(1);
                result.error_message = Some(failure.clone());
            }
            let _ = sender.send(result);
        }
    }
}

#[cfg(test)]
#[path = "unit/route.rs"]
mod tests;

use yinz_types::input::actions::Action;

/// Why an action's layout cannot be opened, if it cannot. Callers that know the folder of the
/// layouts tell the user more with [`explain_unresolved_layout`].
pub fn validate_action_layout(action: &Action) -> Result<(), String> {
    if let Some(layout) = action.unresolved_layout() {
        return Err(unresolved_layout_error(layout));
    }
    validate_layout_actions(action).map_err(|error| error.to_string())
}

fn unresolved_layout_error(layout: &Path) -> String {
    format!(
        "The layout {layout:?} could not be loaded when the binding was read. The session log has \
         the reason."
    )
}

/// Replace the error of a refused action that names `layout` by the reason: the file in
/// `layout_dir` that is missing or broken, or that it loads by now. Another error, such as one
/// from a session update, stays.
pub fn explain_unresolved_layout(
    error: String,
    layout: &Path,
    layout_dir: Option<&Path>,
) -> String {
    if error == unresolved_layout_error(layout) {
        yinz_config::layout_problems::refusal(layout, layout_dir)
    } else {
        error
    }
}

fn validate_layout_actions(
    action: &Action,
) -> Result<(), yinz_types::input::plugins::PluginsConfigError> {
    use yinz_runtime::plugin_location::{
        validate_layout_plugins, validate_override, validate_request, validate_swaps,
    };
    let aliases = Default::default();
    match action {
        Action::NewTab {
            tiled_layout,
            floating_layouts,
            swap_tiled_layouts,
            swap_floating_layouts,
            initial_panes,
            ..
        } => {
            validate_layout_plugins(tiled_layout.as_ref(), floating_layouts, &aliases)?;
            validate_swaps(
                swap_tiled_layouts.as_deref().unwrap_or_default(),
                swap_floating_layouts.as_deref().unwrap_or_default(),
                &aliases,
            )?;
            for pane in initial_panes.iter().flatten() {
                if let yinz_types::data::CommandOrPlugin::Plugin(plugin) = pane {
                    validate_request(plugin)?;
                }
            }
        },
        Action::OverrideLayout { tabs, .. } => {
            for tab in tabs {
                validate_override(tab, &aliases)?;
            }
        },
        Action::AdoptTab { payload } => validate_layout_plugins(
            Some(&payload.tiled_layout),
            &payload.floating_layout,
            &aliases,
        )?,
        _ => {},
    }
    Ok(())
}
