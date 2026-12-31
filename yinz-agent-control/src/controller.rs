mod background;
mod close_completed;
mod composer;
pub mod dispatch;
mod events;
mod handoff;
use crate::host;
mod input;
mod lifecycle;
mod reports;
use crate::worktrees;
use host::AgentHost;
pub use reports::AgentUpdate;
use reports::ReportDecision;
mod providers;
mod status;
mod submissions;
use crate::providers::MidTurn;
use providers::Provider;
mod notifications;
mod read;
mod recover;
mod request;
mod reset;
mod restart;
mod yielded;
pub use close_completed::AgentClose;
use request::Completion;
mod parked;
mod permissions;
mod unconfirmed;
mod wait;
use parked::{ParkedPrompt, PromptGate, PromptOrigin, PromptRequest};
// Agent control is serialized with state reports and terminal input on the screen thread.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::background::BackgroundWork;
use yinz_types::agent::composer::{ComposerReport, ComposerState};
use yinz_types::agent::control::{
    is_claude_task_notification, supports_prompt, validate_submission_id, AgentOutcome,
    AgentReadiness, AgentRequest, AgentResponse, AgentStatus, NotReadyReason, PromptDelivery,
    PromptObservation, MAX_PROMPT_BYTES, MAX_TIMEOUT_MS,
};
use yinz_types::agent::tracking::{
    ClaudeActivity, ClaudeNotification, ClaudeTurn, DialogInput, LifecycleState, PermissionWait,
    Submission, SubmissionResult, WorkerWaits,
};
use yinz_types::agent::{AgentEvent, AgentHook, AgentInfo, AgentSource, AgentState};
use yinz_types::internal_ids::ClientId;
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::pane_id::PaneId;

fn cli_option(name: &str, value: &str) -> String {
    let separator = if value.starts_with('-') { "=" } else { " " };
    let value = if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    };
    format!("--{name}{separator}{value}")
}

#[derive(Clone, Debug)]
pub enum Reply {
    Client(ClientId),
    Host(std::sync::mpsc::Sender<AgentResponse>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Lifecycle {
    kind: String,
    conversation: String,
    prompt_id: Option<String>,
    previous_prompt_id: Option<String>,
    claude: providers::ClaudeLifecycle,
    agy: providers::AgyLifecycle,
    input_revision: Option<u64>,
    /// When the last hook from this pane arrived, worker and stateless hooks included.
    last_report: Instant,
    /// The provider turn last reported as interrupted or failed, until the next prompt. Codex
    /// finishes a cancelled turn's tool call after its `Interrupt`, and that hook must not make
    /// the idle agent busy again. `Stop` is not an end here: a blocking Stop hook continues
    /// the same turn.
    ended_turn: Option<String>,
    closeout_turn: Option<String>,
    /// The final assistant text of the last completed turn, until the next caller prompt.
    last_message: Option<String>,
    /// Work a provider other than Claude reported running. No timer ends it: closing a pane
    /// that still works loses more than waiting on one that forgot to report the end.
    background_work: Option<BackgroundWork>,
    /// The last composer report of a plugin's provider. Its hook can be delayed, so this shows
    /// that the hook reports composers, never what the composer holds now.
    composer: Option<ComposerReport>,
}

impl Lifecycle {
    fn event_background(&self) -> bool {
        self.background_work.is_some()
            || self.claude.background.is_some()
            || self.claude.activity.obligations.active()
    }

    /// IDs of the identified background tasks that are still pending.
    fn background_tasks(&self) -> Vec<String> {
        self.background_work.as_ref().map_or_else(
            || self.claude.activity.obligations.unresolved_tasks(),
            |work| work.task_ids.clone(),
        )
    }

    /// The notification turn a Claude hook belongs to, by its prompt ID.
    fn claude_notification(&self, hook: &AgentHook) -> Option<&ClaudeNotification> {
        hook.prompt_id()
            .and_then(|prompt| self.claude.notifications.get(prompt))
    }
}

impl Lifecycle {
    fn handoff(&self) -> LifecycleState {
        let mut claude = self.claude.activity.clone();
        claude.obligations.elapse(
            self.claude
                .observed_at
                .elapsed()
                .as_millis()
                .min(u64::MAX as u128) as u64,
        );
        if let Some(permission) = &mut claude.permission {
            permission.elapse(
                self.claude
                    .observed_at
                    .elapsed()
                    .as_millis()
                    .min(u64::MAX as u128) as u64,
            );
        }
        LifecycleState {
            kind: self.kind.clone(),
            conversation: self.conversation.clone(),
            claude,
            input_revision: self.input_revision,
            ended_turn: self.ended_turn.clone(),
            closeout_turn: self.closeout_turn.clone(),
            claude_prompt_id: self.prompt_id.clone(),
            claude_confirmation: self.claude.confirmation,
            claude_previous_prompt_id: self.previous_prompt_id.clone(),
            agy_confirmation: self.agy.confirmation(),
            claude_background: self.claude.background.clone(),
            background_work: self.background_work.clone(),
            composer: self.composer.clone(),
            claude_notifications: self.claude.notifications.clone(),
            last_message: self.last_message.clone(),
        }
    }
}
impl From<LifecycleState> for Lifecycle {
    fn from(state: LifecycleState) -> Self {
        Self {
            last_report: Instant::now(),
            kind: state.kind,
            conversation: state.conversation,
            input_revision: state.input_revision,
            ended_turn: state.ended_turn,
            closeout_turn: state.closeout_turn,
            last_message: state.last_message,
            background_work: state.background_work,
            composer: state.composer,
            prompt_id: state.claude_prompt_id,
            previous_prompt_id: state.claude_previous_prompt_id,
            claude: providers::ClaudeLifecycle {
                observed_at: Instant::now(),
                activity: state.claude,
                confirmation: state.claude_confirmation,
                background: state.claude_background,
                notifications: state.claude_notifications,
            },
            agy: providers::AgyLifecycle::from_confirmation(state.agy_confirmation),
        }
    }
}

/// Input evidence carried without a lifecycle (including provisional startup).
/// None records unknown consumption and remains unknown across repeated warps.
struct TransferredInput {
    kind: String,
    conversation: String,
    input_revision: u64,
    consumed: Option<bool>,
}

struct ClearInput {
    kind: String,
    conversation: String,
    input_revision: u64,
    deadline: Instant,
    session_ended: bool,
    /// A plugin agent's declared reset. It may start the new conversation without ending the
    /// old one, and need not name the start `clear`.
    declared: bool,
}

/// How long an agent must go without reporting after input before an interrupted recovery may
/// reset it to idle, so recovery cannot overtake a hook that is still on its way.
const RECOVER_QUIET: Duration = Duration::from_secs(3);

/// One conversation retains a small recent result window; replacing it releases its history.
const SUBMISSION_HISTORY_LIMIT: usize = 32;

/// Keep the recent admission window independently of older unresolved claims.
fn prune_submissions(
    submissions: &mut std::collections::VecDeque<Submission>,
    protected: Option<&BTreeSet<String>>,
) {
    let old = submissions.len().saturating_sub(SUBMISSION_HISTORY_LIMIT);
    let mut index = 0;
    submissions.retain(|submission| {
        let keep = index >= old
            || submission.result.is_none()
            || protected.is_some_and(|ids| ids.contains(&submission.id));
        index += 1;
        keep
    });
}

struct Pending {
    client: Option<Reply>,
    pane: PaneId,
    kind: String,
    conversation: Option<String>,
    deadline: Option<Instant>,
    input_revision: u64,
    prompt: Option<PromptObservation>,
    command: bool,
    command_enter_sent: bool,
    submission_id: Option<String>,
    clear: bool,
    steering: bool,
    wait: bool,
    until: AgentState,
    session_ended: bool,
    abandoned: bool,
    blocks_steering: bool,
    resolved: bool,
    delivery: Option<tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>>,
    enter_at: Option<Instant>,
    submit_key: KeyWithModifier,
    submit_delay: Duration,
    /// When Yinz last wrote this claim's prompt or Enter, on the pane input clock that
    /// lifecycle reports also use. Settling proof requires a report after it.
    last_write_at: Option<Instant>,
    /// A newer prompt with different text was admitted past this unconfirmed claim. It keeps
    /// observing its own late hooks but no longer blocks prompts.
    superseded: bool,
    /// Why the claim was kept after its observation ended.
    abandon: Option<AgentOutcome>,
    /// The caller takes `steered` as its answer.
    accept_steered: bool,
    /// The submit key was written while the agent worked. The provider queues such text and
    /// acknowledges it when it takes it up, possibly much later or never, so the claim keeps
    /// observing its own submit but neither blocks nor is ended by other prompts.
    queued: bool,
    /// `delivery` tracks the submit key of a queued prompt, not its text.
    submit_receipt: bool,
    /// Admitted during a wait that left the prompt editor usable: the report that began it.
    /// A later report may have opened a dialog, which must never receive the submit key.
    waiting_report: Option<Instant>,
    /// A web command that starts another conversation. Unlike `clear`, only its delivery is
    /// observed.
    command_resets: bool,
    /// Sends exactly the reset command that a plugin provider declares.
    declared_reset: bool,
    /// When a delivered declared reset is answered although the agent reported nothing.
    settle_at: Option<Instant>,
    /// Written after a declared reset whose new conversation was not reported. The prompt may
    /// follow the agent into that conversation once.
    after_reset: bool,
    mid_turn: MidTurn,
    /// The latest turn known to have started without this queued prompt.
    beside_turn: Option<String>,
    /// The pane input revision at which this claim's own submit key emptied the editor.
    /// `input_revision` also follows later prompts, whose text may never be submitted.
    submitted_revision: Option<u64>,
}

impl Pending {
    /// Later input on the pane belongs to another prompt, not to this one's composer.
    fn past_composer(&self) -> bool {
        self.mid_turn.accepted()
            && (self.queued
                || self
                    .prompt
                    .as_ref()
                    .is_some_and(PromptObservation::acknowledged))
    }

    /// Submitted to a working agent that has not reported taking it up. The agent may report
    /// idle first: Claude reports Stop before it dequeues text entered during the turn.
    fn awaits_take_up(&self) -> bool {
        self.queued
            && self
                .prompt
                .as_ref()
                .is_some_and(|prompt| !prompt.acknowledged())
    }

    /// The input revision up to which this submitted prompt proves that the editor was emptied.
    fn emptied_editor_at(&self) -> Option<u64> {
        if self.mid_turn.declared() {
            self.submitted_revision
        } else {
            Some(self.input_revision)
        }
    }

    /// Whether this submit hook can be the agent taking the prompt up. Text declared to wait
    /// for the next turn is not taken up by a turn that was already running.
    fn may_acknowledge(&self, hook: &AgentHook) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|prompt| !prompt.acknowledged() && prompt.matches_submission(hook))
            && !(self.mid_turn.queues()
                && self.awaits_take_up()
                && self.beside_turn.is_some()
                && self.beside_turn.as_deref() == hook.turn_id())
    }

    /// Abandoned before acknowledgement with nothing left to write: only a late hook can
    /// still resolve it. Claims kept for a person (`NeedsInput`) remain live, unless their
    /// submit key was already written to a working agent.
    fn unconfirmed(&self) -> bool {
        self.abandoned
            && !self.command
            && !self.resolved
            && self.delivery.is_none()
            && self.enter_at.is_none()
            && (self.queued || self.abandon != Some(AgentOutcome::NeedsInput))
            && self
                .prompt
                .as_ref()
                .is_some_and(|prompt| !prompt.acknowledged())
    }

    /// Keep the claim after its caller's observation ended; only its lifecycle, a late hook,
    /// settling proof, superseding, or an explicit discard can remove it.
    fn abandon(&mut self, outcome: AgentOutcome, blocks_steering: bool, reason: &str) {
        self.client = None;
        self.deadline = None;
        self.enter_at = None;
        self.abandoned = true;
        self.blocks_steering = blocks_steering;
        self.abandon = Some(outcome);
        log::warn!(
            "agent prompt claim abandoned: submission={:?} pane={} kind={} acknowledged={} outcome={outcome:?} delivery_pending={} reason={reason}",
            self.submission_id,
            self.pane,
            self.kind,
            self.prompt.as_ref().is_some_and(PromptObservation::acknowledged),
            self.delivery.is_some(),
        );
    }

    fn not_ready_reason(&self) -> Option<NotReadyReason> {
        if self.command {
            return Some(NotReadyReason::PendingSubmission);
        }
        if self.superseded && self.unconfirmed() {
            return None;
        }
        self.prompt.as_ref().and_then(|prompt| {
            if self.awaits_take_up() {
                return None;
            }
            if !prompt.acknowledged() || self.delivery.is_some() || self.enter_at.is_some() {
                Some(NotReadyReason::PendingSubmission)
            } else if self.kind == "claude" && !self.blocks_steering {
                None
            } else {
                Some(NotReadyReason::UnresolvedTurn)
            }
        })
    }
}

fn deadline(now: Instant, timeout_ms: u64) -> Option<Instant> {
    (1..=MAX_TIMEOUT_MS)
        .contains(&timeout_ms)
        .then(|| now + Duration::from_millis(timeout_ms))
}

struct DraftClear {
    client: Option<Reply>,
    agent: AgentInfo,
    revision: u64,
    /// The last report when clearing began, or `None` to adopt the first one of the
    /// conversation that a declared reset started.
    report: Option<Instant>,
    /// Moved to that conversation, whose run ID may be bound at any time.
    after_reset: bool,
    deadline: Instant,
    marker: String,
    stage: DraftStage,
    wrote_at: Option<Instant>,
    delivery: Option<tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>>,
    failure: Option<(AgentOutcome, String)>,
    prompt: Option<(Pending, Vec<u8>, Vec<u8>)>,
    /// All input before the preparation was known to be consumed. The preparation itself
    /// discards that record.
    consumed: bool,
}

#[derive(Debug)]
enum DraftStage {
    Marker,
    Empty {
        since: Option<Instant>,
    },
    PromptMarker {
        clear_key: KeyWithModifier,
        since: Option<Instant>,
    },
    PromptCleared {
        since: Option<Instant>,
        /// How often the clearing bytes may be written again while the draft is still visible.
        repeats: u8,
    },
    /// The marker was pasted into a plugin agent's composer.
    PluginMarker {
        clear_key: KeyWithModifier,
        /// The hook reported a composer that holds the marker.
        reported: bool,
    },
    /// The clear key was sent to a plugin agent.
    PluginCleared {
        /// The hook reported that the composer which held the marker is empty.
        reported: bool,
    },
}

/// Called only after source/conversation and permission-sample admission.
fn passive_claude_permission(event: &AgentEvent, hook: Option<&AgentHook>) -> bool {
    event.kind == "claude"
        && event.hook == yinz_types::agent::claude_permissions::EVENT
        && hook.is_some_and(|hook| {
            hook.hook_event_name() == event.hook
                && event.session_id.as_deref() == Some(hook.session_id())
                && hook
                    .claude()
                    .and_then(|claude| claude.permission_sample())
                    .is_some_and(|sample| {
                        matches!(
                            sample.status,
                            yinz_types::agent::claude_permissions::Status::Inactive
                                | yinz_types::agent::claude_permissions::Status::Unavailable
                        )
                    })
        })
}

impl AgentController {
    pub fn agent_control_deadline_at(&self, now: Instant) -> Option<Duration> {
        self.agent_controls
            .iter()
            .flat_map(|pending| {
                [
                    pending
                        .deadline
                        .map(|deadline| deadline.saturating_duration_since(now)),
                    pending
                        .enter_at
                        .map(|enter| enter.saturating_duration_since(now)),
                    pending.delivery.as_ref().map(|_| Duration::from_millis(10)),
                    pending
                        .settle_at
                        .map(|settle| settle.saturating_duration_since(now)),
                ]
            })
            .flatten()
            .chain(
                self.agent_clear_inputs
                    .values()
                    .map(|input| input.deadline.saturating_duration_since(now)),
            )
            .chain(
                self.agent_draft_clears
                    .values()
                    .map(|_| Duration::from_millis(10)),
            )
            .chain(
                self.web_snapshot_deadlines
                    .values()
                    .map(|deadline| deadline.saturating_duration_since(now)),
            )
            .chain(self.web_terminal_wait_deadline(now))
            .chain(self.unconfirmed_deadlines(now))
            .chain(self.parked_deadlines(now))
            // A result recorded later in the same tick (a retired unconfirmed claim or a
            // refused held prompt) must reach its submission waiters now, not at their timeout.
            .chain(
                self.agent_controls
                    .iter()
                    .any(|pending| {
                        pending.prompt.is_none()
                            && !pending.command
                            && pending
                                .submission_id
                                .as_deref()
                                .and_then(|id| self.submission(pending.pane, id))
                                .is_some_and(|submission| submission.result.is_some())
                    })
                    .then_some(Duration::ZERO),
            )
            .chain(self.agent_events.deadline())
            .chain(
                self.claude_drain_at()
                    .map(|at| at.saturating_duration_since(now)),
            )
            .min()
    }
}

impl AgentController {
    fn agent_reply(&self, host: &impl AgentHost, reply: &Reply, mut response: AgentResponse) {
        response.server_instance = Some(yinz_bus::agent_launch::server_instance().to_owned());
        let client = match reply {
            Reply::Client(client) => *client,
            Reply::Host(sender) => {
                let _ = sender.send(response);
                return;
            },
        };
        host.send_control_reply(client, response);
    }

    fn finish_agent_control(
        &mut self,
        host: &impl AgentHost,
        pending: &Pending,
        outcome: AgentOutcome,
        message: Option<String>,
        pending_claim: Option<NotReadyReason>,
    ) {
        if outcome == AgentOutcome::TargetChanged {
            self.note_reported_reset(pending);
        }
        let reported_interrupt = pending
            .submission_id
            .as_deref()
            .and_then(|id| self.submission(pending.pane, id))
            .and_then(|submission| submission.result.as_ref())
            .is_some_and(|result| result.outcome == AgentOutcome::Interrupted);
        if pending.prompt.is_some()
            && !pending.resolved
            && (matches!(
                outcome,
                AgentOutcome::TimedOut | AgentOutcome::StatusUnavailable | AgentOutcome::Failed
            ) || (outcome == AgentOutcome::Interrupted && !reported_interrupt))
        {
            self.agent_observation_uncertain(
                host,
                pending.pane,
                pending.submission_id.clone(),
                outcome,
            );
        }
        let completed = pending.command
            || pending.resolved
            || matches!(
                outcome,
                AgentOutcome::TargetChanged
                    | AgentOutcome::TargetClosed
                    | AgentOutcome::CommandSent
            );
        let background = pending.prompt.as_ref().map_or_else(
            || {
                self.agent_status(host, pending.pane, pending_claim)
                    .is_some_and(|status| status.background)
            },
            |prompt| {
                prompt.background()
                    || (outcome == AgentOutcome::Completed
                        && self.reported_background(pending.pane))
            },
        );
        self.record_submission(
            pending,
            completed.then(|| SubmissionResult {
                outcome,
                message: message.clone(),
                background,
            }),
        );
        if let Some(client) = &pending.client {
            let mut response = AgentResponse::new(outcome);
            response.submission_id = pending.submission_id.clone();
            response.prompt_delivery = pending
                .submission_id
                .as_deref()
                .and_then(|id| self.submission(pending.pane, id))
                .and_then(|submission| submission.prompt_delivery);
            response
                .agents
                .extend(self.agent_status(host, pending.pane, pending_claim));
            response.message = message;
            if matches!(outcome, AgentOutcome::Completed | AgentOutcome::Ok) {
                response.background = background;
            }
            if pending.prompt.is_none()
                && let Some(submission) = pending
                    .submission_id
                    .as_deref()
                    .and_then(|id| self.submission(pending.pane, id))
            {
                response.acknowledged = submission.acknowledged;
                response.turn_id = submission.turn_id.clone();
                if let Some(result) = &submission.result {
                    response.outcome = result.outcome;
                    response.message = result.message.clone();
                    response.background = result.background;
                }
            }
            if response.background {
                // Current identities, even for a retained result: they say what is still
                // pending now, not what was pending when that turn ended.
                response.background_tasks = response
                    .agents
                    .first()
                    .map(|status| status.background_tasks.clone())
                    .unwrap_or_default();
            }
            if let Some(prompt) = &pending.prompt {
                response.acknowledged = prompt.acknowledged();
                response.turn_id = prompt.turn_id().map(str::to_owned);
                let explanation = match outcome {
                    _ if pending.resolved && !prompt.acknowledged() => "",
                    AgentOutcome::TimedOut if prompt.acknowledged() =>
                        "The agent accepted this turn, but completion was not observed before the timeout. The turn may still be running.",
                    AgentOutcome::TimedOut if pending.queued =>
                        "The prompt was delivered to the working agent, which has not reported taking it up; acceptance is uncertain. It may do so later, and some agents never report it.",
                    AgentOutcome::TimedOut =>
                        "Prompt acceptance was not acknowledged; acceptance is uncertain.",
                    AgentOutcome::Interrupted if prompt.acknowledged() =>
                        "Observation of the accepted turn was interrupted.",
                    AgentOutcome::Interrupted =>
                        "Submission was interrupted before acknowledgement; acceptance is uncertain.",
                    AgentOutcome::Failed if pending.resolved => "The accepted turn failed.",
                    AgentOutcome::Failed => "Prompt delivery failed; inspect the pane to check acceptance.",
                    AgentOutcome::StatusUnavailable if prompt.acknowledged() =>
                        "The turn was accepted, but its outcome could not be verified.",
                    AgentOutcome::StatusUnavailable =>
                        "Prompt acceptance could not be verified.",
                    _ => "",
                };
                if !explanation.is_empty() {
                    let mut message = response.message.take().unwrap_or_default();
                    if !message.is_empty() {
                        message.push(' ');
                    }
                    message.push_str(explanation);
                    if outcome == AgentOutcome::TimedOut {
                        message.push_str(" Sending another prompt, even with different text, could overlap with the original work.");
                    }
                    // A claim whose write is still in flight is not yet unconfirmed; a failed
                    // write's completion is already closed and settles on the next pass.
                    // An unconfirmed reset keeps blocking every prompt, so it gets no such hint.
                    if !prompt.acknowledged()
                        && !pending.resolved
                        && !pending.clear
                        && !pending.queued
                        && (pending.delivery.is_none() || outcome == AgentOutcome::Failed)
                        && matches!(
                            outcome,
                            AgentOutcome::TimedOut
                                | AgentOutcome::Interrupted
                                | AgentOutcome::Failed
                                | AgentOutcome::StatusUnavailable
                        )
                    {
                        message.push_str(
                            " Identical text is refused while this submission remains unconfirmed.",
                        );
                    }
                    let conversation = cli_option(
                        "conversation",
                        pending.conversation.as_deref().unwrap_or_default(),
                    );
                    // A late acknowledgement can still resolve the original submission.
                    let retrievable = !pending.resolved
                        && (outcome == AgentOutcome::TimedOut
                            || (prompt.acknowledged()
                                && matches!(
                                    outcome,
                                    AgentOutcome::Interrupted | AgentOutcome::StatusUnavailable
                                )));
                    if let Some(submission) =
                        pending.submission_id.as_deref().filter(|_| retrievable)
                    {
                        // An empty wait pin never matches; an unpinned turn wait omits it.
                        let pin = if pending
                            .conversation
                            .as_deref()
                            .is_some_and(|c| !c.is_empty())
                        {
                            format!(" {conversation}")
                        } else {
                            String::new()
                        };
                        let wait = format!(
                            "yinz {} agent wait {} {}{pin}",
                            cli_option("session", host.session_name()),
                            pending.pane,
                            cli_option("submission", submission)
                        );
                        if outcome == AgentOutcome::TimedOut {
                            message.insert_str(0, &format!("Run `{wait}` first. "));
                        } else {
                            message.push_str(&format!(" The turn may still be running. Retrieve its outcome with `{wait}`. Pane input does not end that wait."));
                        }
                    }
                    let unresolved = response.agents.first().is_some_and(|status| {
                        status.prompt_supported
                            && status.agent.kind == pending.kind
                            && status.agent.session_id == pending.conversation
                            && (pending_claim.is_some()
                                || status.not_ready_reason == Some(NotReadyReason::UnconsumedInput))
                    });
                    if unresolved {
                        let condition = if retrievable {
                            "Only if that wait cannot resolve the turn and the same live conversation has stopped"
                        } else {
                            "Only if the same live conversation has stopped and unresolved input remains"
                        };
                        message.push_str(&format!(" Inspect with agent read {}. {condition}, clear its draft and use agent recover {} {conversation} --confirm-empty. Add --interrupted if it stopped without reporting idle.",
                            pending.pane, pending.pane));
                    }
                    response.message = Some(message);
                }
            }
            self.agent_reply(host, client, response);
        }
    }
}

impl AgentController {
    fn agent_result(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
        outcome: AgentOutcome,
        message: Option<String>,
    ) -> AgentResponse {
        let mut response = AgentResponse::new(outcome);
        response.agents.extend(self.agent_status(host, pane, None));
        response.message = message;
        response
    }

    fn reject_control(
        &self,
        host: &impl AgentHost,
        client: &Reply,
        pane: PaneId,
        requested_submission: Option<&str>,
        outcome: AgentOutcome,
        message: &str,
    ) {
        let mut response = self.agent_result(host, pane, outcome, Some(message.into()));
        response.submission_id = requested_submission.map(str::to_owned);
        if outcome == AgentOutcome::TargetClosed && requested_submission.is_some() {
            response.message = Some(format!("{message}; no qualifying retained completion (missing proof, expired retention, or server restart)"));
        }
        if outcome == AgentOutcome::StatusUnavailable
            && let Some(readiness) = response.agents.first().and_then(|s| s.readiness.as_ref())
        {
            let failures = readiness.failures();
            if !failures.is_empty() {
                response.message = Some(format!("{message}: {}", failures.join(", ")));
            }
        }
        self.agent_reply(host, client, response);
    }

    fn closeout_fence(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
    ) -> std::result::Result<yinz_types::agent::control::CloseoutFence, String> {
        // Closing this conversation is an explicit operator action. A prompt
        // may have arrived directly through the terminal, with no Yinz
        // submission or parseable composer to attest to its consumption.
        let agent = host
            .pane_info(pane)
            .and_then(|info| info.process.agent)
            .ok_or("Controller identity unavailable")?;
        let lifecycle = self
            .agent_lifecycle
            .get(&pane)
            .filter(|lifecycle| {
                matches!(pane, PaneId::Terminal(_))
                    && agent.kind == lifecycle.kind
                    && agent.session_id.as_ref() == Some(&lifecycle.conversation)
                    && !lifecycle.conversation.is_empty()
            })
            .ok_or("Controller conversation unavailable")?;
        Ok(yinz_types::agent::control::CloseoutFence {
            server_instance: yinz_bus::agent_launch::server_instance().to_owned(),
            pane_id: pane,
            provider: agent.kind,
            conversation: lifecycle.conversation.clone(),
            input_revision: host.agent_input_revision(pane),
            turn: lifecycle.closeout_turn.clone().unwrap_or_default(),
        })
    }
}

#[cfg(test)]
#[path = "unit/controller_tests.rs"]
mod controller_tests;
/// Pane identity and observations staged before asynchronous pane creation.
type PendingAgentTracking = (
    Option<yinz_types::agent::AgentInfo>,
    Option<yinz_types::agent::tracking::AgentTrackingHandoff>,
    yinz_types::agent::AgentSettings,
);

#[derive(Default)]
pub struct AgentController {
    controller_questions: HashMap<PaneId, yielded::ControllerQuestion>,
    agent_events: events::AgentEvents,
    agent_worktrees: worktrees::Worktrees,
    agent_controls: Vec<Pending>,
    /// Prompts waiting behind a live claim on the same pane, in arrival order.
    agent_parked_prompts: HashMap<PaneId, parked::ParkedQueue>,
    web_snapshot_deadlines: HashMap<PaneId, Instant>,
    web_terminal_waits: Vec<request::TerminalWait>,
    agent_draft_clears: HashMap<PaneId, DraftClear>,
    agent_terminal_claims: HashMap<PaneId, (u64, String, String)>,
    closed_agent_submissions: std::collections::VecDeque<(
        std::time::Instant,
        yinz_types::agent::control::RetainedSubmission,
        u64, // Input revision frozen before normal provider shutdown.
        Option<yinz_types::agent::claude_notifications::Source>,
    )>,
    agent_submissions: HashMap<PaneId, std::collections::VecDeque<Submission>>,
    agent_launches: HashMap<PaneId, yinz_types::agent::SpawnedAgent>,
    pending_agent_tracking: HashMap<PaneId, PendingAgentTracking>,
    pending_terminal_states: HashMap<PaneId, String>,
    warped_agent_inputs: HashMap<PaneId, TransferredInput>,
    agent_lifecycle: HashMap<PaneId, Lifecycle>,
    claude: providers::ClaudeState,
    agent_dialog_inputs: HashMap<PaneId, DialogInput>,
    agent_clear_inputs: HashMap<PaneId, ClearInput>,
    /// Declared resets sent to a conversation that the agent has not left yet.
    declared_resets: HashMap<PaneId, reset::DeclaredReset>,
    /// The latest submission in each pane whose delivered declared reset was answered with
    /// `target_changed`.
    reported_resets: HashMap<PaneId, String>,
    /// The pane whose current report may move prompts sent after a declared reset.
    reset_move: Option<PaneId>,
    agent_worker_waits: HashMap<PaneId, WorkerWaits>,
    /// Local hook activity, guarded by agent identity and sampled with monotonic frame time.
    agent_hook_flashes: HashMap<PaneId, reports::HookFlash>,
}

impl AgentController {
    pub fn refresh_agent_worktrees(&mut self, host: &mut impl AgentHost) {
        self.agent_worktrees.refresh_agent_worktrees(host);
    }

    pub fn resolve_agent_worktree(
        &mut self,
        host: &mut impl AgentHost,
        cwd: std::path::PathBuf,
        generation: u64,
        root: Option<std::path::PathBuf>,
    ) -> bool {
        self.agent_worktrees
            .resolve_agent_worktree(host, cwd, generation, root)
    }
}
