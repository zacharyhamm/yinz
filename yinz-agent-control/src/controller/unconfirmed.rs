//! Unconfirmed prompt claims: kept after their observation ended without acknowledgement.
//!
//! Such a claim exists so that the first prompt's late acceptance cannot be credited to an
//! identical retry. It must not block the agent forever: it ends when the agent provably
//! settles past it, when a prompt with different text supersedes it, or when it is discarded.
use super::*;

const SETTLED_MESSAGE: &str = "Unconfirmed: the agent settled without acknowledging this prompt. It may have run without a report; check the timeline before resending.";
const STEERED_SETTLED_MESSAGE: &str = "Sent while the agent was working. It settled without reporting that it took the message up; check the timeline.";
const DISCARDED_MESSAGE: &str = "Discarded without confirmation. If the agent runs it later, that turn appears in the timeline without a submission.";

impl super::AgentController {
    /// When the latest report after this claim's last write will have been quiet long enough,
    /// or `None` when no report has followed the write or input arrived after it.
    fn unconfirmed_quiet_at(&self, host: &impl AgentHost, pending: &Pending) -> Option<Instant> {
        if !pending.unconfirmed() {
            return None;
        }
        let written = pending.last_write_at?;
        let lifecycle = self.agent_lifecycle.get(&pending.pane)?;
        (lifecycle.kind == pending.kind
            && pending
                .conversation
                .as_deref()
                .is_none_or(|conversation| conversation == lifecycle.conversation)
            && lifecycle.last_report > written
            && host
                .agent_input_at(pending.pane)
                .is_none_or(|at| at <= lifecycle.last_report))
        .then(|| lifecycle.last_report + RECOVER_QUIET)
    }

    /// Another prompt on the pane still awaits acknowledgement, including one whose draft is
    /// still being cleared. An unconfirmed claim that disappeared now would leave its late
    /// acceptance to that prompt's observation, which would take it as an interruption.
    fn newer_prompt_unacknowledged(&self, pane: PaneId) -> bool {
        self.agent_draft_clears
            .get(&pane)
            .is_some_and(|operation| operation.prompt.is_some())
            || self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && !pending.abandoned
                    && pending
                        .prompt
                        .as_ref()
                        .is_some_and(|prompt| !prompt.acknowledged())
            })
    }

    /// A report followed the claim's last write, no input followed that report, and the agent
    /// has stayed idle and quiet since. Claude reports Stop before it dequeues prompts queued
    /// during the turn, so a report alone proves nothing; quiet idle afterwards does.
    fn unconfirmed_settled(&self, host: &impl AgentHost, pending: &Pending, now: Instant) -> bool {
        let pane = pending.pane;
        self.unconfirmed_quiet_at(host, pending)
            .is_some_and(|quiet| now >= quiet)
            && !self.agent_draft_clears.contains_key(&pane)
            && !self.newer_prompt_unacknowledged(pane)
            && !self.agent_controls.iter().any(|other| {
                other.pane == pane && (other.delivery.is_some() || other.enter_at.is_some())
            })
            && !self.claude_background_pending(pane)
            && self.agent_status(host, pane, None).is_some_and(|status| {
                status.status_available
                    && status.agent.kind == pending.kind
                    && (pending.conversation.is_none()
                        || status.agent.session_id == pending.conversation)
                    && status.agent.state == AgentState::Idle
                    && !status.background
            })
    }

    /// Whether an agent that reports idle may be about to take up text entered mid-turn. Quiet
    /// after its last report ends the doubt, because some agents never acknowledge such text.
    pub(in crate::controller) fn may_take_up_queued(&self, pane: PaneId, now: Instant) -> bool {
        self.agent_controls
            .iter()
            .any(|pending| pending.pane == pane && pending.awaits_take_up())
            && self
                .agent_lifecycle
                .get(&pane)
                .is_some_and(|lifecycle| now < lifecycle.last_report + RECOVER_QUIET)
    }

    /// Wake when an unconfirmed claim's settling proof may complete, or when queued text can no
    /// longer be taken up. Only future instants:
    /// a passed one that did not retire the claim waits for the next report or input.
    pub(in crate::controller) fn unconfirmed_deadlines(&self, now: Instant) -> Option<Duration> {
        self.agent_controls
            .iter()
            .filter(|pending| pending.unconfirmed() || pending.awaits_take_up())
            .filter_map(|pending| {
                let lifecycle = self.agent_lifecycle.get(&pending.pane)?;
                (lifecycle.last_report > pending.last_write_at?)
                    .then(|| lifecycle.last_report + RECOVER_QUIET)
            })
            .filter(|quiet| *quiet > now)
            .map(|quiet| quiet.saturating_duration_since(now))
            .min()
    }

    /// Release unconfirmed claims the agent has provably settled past.
    pub(in crate::controller) fn retire_settled_unconfirmed(
        &mut self,
        host: &impl AgentHost,
        now: Instant,
    ) {
        let settled: Vec<usize> = self
            .agent_controls
            .iter()
            .enumerate()
            .filter(|(_, pending)| self.unconfirmed_settled(host, pending, now))
            .map(|(index, _)| index)
            .collect();
        if settled.is_empty() {
            return;
        }
        for index in settled.into_iter().rev() {
            let pending = self.agent_controls.remove(index);
            self.record_submission(
                &pending,
                Some(if pending.queued {
                    SubmissionResult {
                        outcome: AgentOutcome::Steered,
                        message: Some(STEERED_SETTLED_MESSAGE.into()),
                        background: false,
                    }
                } else {
                    SubmissionResult {
                        outcome: AgentOutcome::Interrupted,
                        message: Some(SETTLED_MESSAGE.into()),
                        background: false,
                    }
                }),
            );
            log::info!(
                "agent prompt claim retired: submission={:?} pane={} kind={} superseded={} abandoned_for={:?} reason=settled_unacknowledged",
                pending.submission_id,
                pending.pane,
                pending.kind,
                pending.superseded,
                pending.abandon,
            );
        }
        self.prune_agent_submissions(&self.protected_submissions());
    }

    /// Unconfirmed claims on the pane whose fingerprint a new prompt shares.
    pub(in crate::controller) fn identical_unconfirmed(
        &self,
        pane: PaneId,
        observation: &PromptObservation,
    ) -> Option<String> {
        self.agent_controls
            .iter()
            // Queued text is acknowledged in order, so identical copies can be told apart.
            .filter(|pending| pending.pane == pane && pending.unconfirmed() && !pending.queued)
            .find(|pending| {
                pending
                    .prompt
                    .as_ref()
                    .is_some_and(|prompt| prompt.shares_fingerprint(observation))
            })
            .and_then(|pending| pending.submission_id.clone())
    }

    /// The oldest unconfirmed claim on the pane, superseded or not.
    pub(in crate::controller) fn oldest_unconfirmed(&self, pane: PaneId) -> Option<String> {
        self.agent_controls
            .iter()
            .find(|pending| pending.pane == pane && pending.unconfirmed())
            .and_then(|pending| pending.submission_id.clone())
    }

    /// Let a prompt with different text past every unconfirmed claim on the pane. An
    /// unconfirmed reset is never superseded; the gate refuses prompts behind it.
    pub(in crate::controller) fn supersede_unconfirmed(&mut self, pane: PaneId, by: &str) {
        for pending in &mut self.agent_controls {
            if pending.pane == pane
                && pending.unconfirmed()
                && !pending.clear
                && !pending.superseded
            {
                pending.superseded = true;
                log::info!(
                    "agent prompt claim superseded: submission={:?} pane={pane} by={by}",
                    pending.submission_id
                );
            }
        }
    }

    /// Drop one identified unconfirmed claim at a person's request. Nothing is written to
    /// the pane. Refused while a newer prompt still awaits acknowledgement, because the
    /// discarded prompt's late acceptance would then be indistinguishable from it.
    pub(in crate::controller) fn discard_unconfirmed(
        &mut self,
        pane: PaneId,
        status: &AgentStatus,
        submission_id: &str,
    ) -> AgentResponse {
        let reply = |outcome, message: String| {
            let mut response = AgentResponse::new(outcome);
            response.message = Some(message);
            response.submission_id = Some(submission_id.to_owned());
            response
        };
        let Some(index) = self.agent_controls.iter().position(|pending| {
            pending.pane == pane
                && pending.submission_id.as_deref() == Some(submission_id)
                && pending.unconfirmed()
                && pending.kind == status.agent.kind
                && (pending.conversation.is_none()
                    || pending.conversation == status.agent.session_id)
        }) else {
            // Always `status_unavailable`: clients drop their discard offer on it. A retained
            // result only explains why no claim remains.
            let mut message =
                "No unconfirmed claim with this submission ID remains; nothing was discarded."
                    .to_owned();
            if let Some(outcome) = self
                .submission(pane, submission_id)
                .and_then(|submission| submission.result.as_ref())
                .and_then(|result| {
                    serde_json::to_value(result.outcome)
                        .context("serialize a retained submission outcome")
                        .to_log()
                        .ok()
                })
                .and_then(|value| value.as_str().map(str::to_owned))
            {
                message.push_str(&format!(" It already ended as {outcome}."));
            }
            return reply(AgentOutcome::StatusUnavailable, message);
        };
        // The claim being discarded is abandoned, so the check never counts it.
        if self.newer_prompt_unacknowledged(pane) || self.parked_on(pane) {
            return reply(
                AgentOutcome::Rejected,
                "A newer prompt is still awaiting acknowledgement; discard after it is accepted."
                    .into(),
            );
        }
        let pending = self.agent_controls.remove(index);
        self.record_submission(
            &pending,
            Some(SubmissionResult {
                outcome: AgentOutcome::Interrupted,
                message: Some(DISCARDED_MESSAGE.into()),
                background: false,
            }),
        );
        log::info!(
            "agent prompt claim discarded: submission={submission_id} pane={pane} kind={} superseded={}",
            pending.kind,
            pending.superseded,
        );
        self.prune_agent_submissions(&self.protected_submissions());
        reply(
            AgentOutcome::Ok,
            "Discarded the unconfirmed submission.".into(),
        )
    }
}
