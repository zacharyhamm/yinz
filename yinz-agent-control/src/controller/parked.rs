//! Prompts held behind a live claim on the same pane.
//!
//! A prompt sent while an earlier one is still being delivered or awaiting acknowledgement
//! waits here instead of being refused. It is admitted through the normal checks as soon as
//! the earlier prompt is accepted (Claude then takes it as steering and queues it itself),
//! and refused explicitly, with nothing sent, when that becomes impossible.
use super::*;

/// A held prompt is released only with at least this much of its own timeout left, so the
/// caller still observes its acknowledgement. Shorter timeouts are never held.
pub(in crate::controller) const PARK_RELEASE_BUDGET: Duration = Duration::from_secs(5);
const PARK_LIMIT: usize = 8;
const PARK_EXPIRED_MESSAGE: &str =
    "the earlier submission was still unresolved when this prompt's queue time ran out";

pub(in crate::controller) struct PromptRequest {
    pub client: Reply,
    pub now: Instant,
    pub web_command: bool,
    pub preserve_draft: bool,
    pub prompt: String,
    pub wait: bool,
    pub timeout_ms: u64,
    pub submission_id: Option<String>,
    /// The blocker a held prompt waited behind; `None` for a new request.
    pub released: Option<String>,
    pub accept_steered: bool,
}

pub(in crate::controller) struct PromptOrigin {
    pub client: Reply,
    pub submission_id: String,
    pub released: Option<String>,
}

pub(in crate::controller) enum PromptGate {
    Admit,
    Park {
        blocker: String,
    },
    Reject {
        outcome: AgentOutcome,
        message: String,
        unconfirmed: Option<String>,
    },
}

pub(in crate::controller) struct ParkedPrompt {
    pub client: Reply,
    pub kind: String,
    pub conversation: Option<String>,
    pub submission_id: String,
    pub prompt: String,
    pub preserve_draft: bool,
    pub web_command: bool,
    /// A web command that starts another conversation.
    pub resets_conversation: bool,
    pub accept_steered: bool,
    pub wait: bool,
    pub deadline: Instant,
    /// The pane's input revision when the prompt was held.
    pub parked_revision: u64,
    pub blocker: String,
    /// The provider's input settings when the prompt was held; it is sent with these.
    pub input: Option<yinz_types::agent::provider::AgentInput>,
}

/// Whether a web slash command starts another conversation by its common name. A plugin
/// provider can declare another one.
pub(in crate::controller) fn resets_conversation(command: &[u8]) -> bool {
    matches!(command, b"/clear" | b"/new" | b"/reset")
}

#[derive(Default)]
pub(in crate::controller) struct ParkedQueue {
    prompts: std::collections::VecDeque<ParkedPrompt>,
    /// Highest pane input revision Yinz itself produced or that preceded holding. A higher
    /// revision is a person's input, even one typed while a Yinz write was in flight:
    /// releasing would clear their text, so it cancels every held prompt.
    yinz_revision: u64,
}

/// A prompt that still owns the pane's input before its acknowledgement, or a web command
/// before its delivery. A conversation reset, from the web or not, is never waited behind: once
/// delivered it leaves nothing to release into but a different conversation.
fn live_prompt(pending: &Pending) -> bool {
    !pending.abandoned
        && !pending.clear
        && !pending.command_resets
        && (pending.command || pending.prompt.is_some())
        && pending.not_ready_reason() == Some(NotReadyReason::PendingSubmission)
}

pub(in crate::controller) fn not_ready_refusal(
    reason: NotReadyReason,
) -> (AgentOutcome, &'static str) {
    match reason {
        NotReadyReason::ClearingDraft => (AgentOutcome::Rejected, "the composer is being cleared"),
        NotReadyReason::PromptUnsupported => (AgentOutcome::StatusUnavailable,
            "prompt requires lifecycle hooks and a live supported agent command pane with bracketed paste enabled"),
        NotReadyReason::NotIdle => (AgentOutcome::Rejected, "agent is not idle"),
        NotReadyReason::PendingSubmission => (AgentOutcome::Rejected, "agent has an unresolved pending submission"),
        NotReadyReason::UnresolvedTurn => (AgentOutcome::Rejected, "agent has an unresolved accepted turn; inspect the pane and recover only after it has stopped and its draft is empty"),
        NotReadyReason::UnconsumedInput => (AgentOutcome::Rejected, "agent has unconsumed terminal input; inspect the pane before submitting"),
        // Unreachable: a detected agent has no record, so the lookup above refuses it.
        NotReadyReason::Unmanaged => (AgentOutcome::NotAgent, "target runs an agent that Yinz did not launch; relaunch it with agent spawn to control it"),
    }
}

impl super::AgentController {
    /// Decide whether a prompt may be written now, must wait behind a live claim, or is
    /// refused. Unconfirmed claims never block a prompt with different text.
    #[expect(
        clippy::too_many_arguments,
        reason = "one admission decision over the pane, the prompt and its place in the queue"
    )]
    pub(in crate::controller) fn prompt_gate(
        &self,
        host: &impl AgentHost,
        now: Instant,
        pane: PaneId,
        status: &AgentStatus,
        observation: &PromptObservation,
        mid_turn: MidTurn,
        reset: bool,
        timeout_ms: u64,
        released: Option<&str>,
    ) -> PromptGate {
        let can_park = !reset && Duration::from_millis(timeout_ms) > PARK_RELEASE_BUDGET;
        let reject = |reason| {
            let (outcome, message) = not_ready_refusal(reason);
            PromptGate::Reject {
                outcome,
                message: message.into(),
                unconfirmed: None,
            }
        };
        let identical = || {
            self.identical_unconfirmed(pane, observation).map(|old| PromptGate::Reject {
                outcome: AgentOutcome::Rejected,
                message: format!("earlier submission {old} with the same text was never confirmed. Wait for it with yinz agent wait {pane} {}. Changing the text could start overlapping work.", super::cli_option("submission", &old)),
                unconfirmed: Some(old),
            })
        };
        // A web reset may itself be held. A prompt queued after it would only be refused later.
        if released.is_none()
            && self.agent_parked_prompts.get(&pane).is_some_and(|queue| {
                queue
                    .prompts
                    .iter()
                    .any(|parked| parked.resets_conversation)
            })
        {
            return reject(NotReadyReason::PendingSubmission);
        }
        let mut live_blocker = None;
        match status.not_ready_reason {
            Some(NotReadyReason::ClearingDraft) => {
                // A prompt held behind a reset would find another conversation.
                let preparing = self.preparing_prompt(pane);
                return match preparing {
                    // Identical text could never be released; holding it would also block
                    // discarding the claim it waits on.
                    Some(blocker) if can_park => {
                        identical().unwrap_or(PromptGate::Park { blocker })
                    },
                    _ => reject(NotReadyReason::ClearingDraft),
                };
            },
            Some(reason @ (NotReadyReason::PromptUnsupported | NotReadyReason::Unmanaged)) => {
                return reject(reason)
            },
            _ if status.agent.state != AgentState::Idle
                && !self.can_steer(host, pane, &status.agent, mid_turn, now) =>
            {
                if released.is_some() && status.agent.state == AgentState::Busy {
                    return PromptGate::Reject {
                        outcome: AgentOutcome::Rejected,
                        message: "agent is busy with the earlier submission; this provider accepts one prompt at a time, so send again when it is idle".into(),
                        unconfirmed: None,
                    };
                }
                return reject(NotReadyReason::NotIdle);
            },
            // Every remaining reason is a claim or leftover input. An accepted turn with an
            // unknown outcome is no obstacle: its identity is known, so it cannot be confused
            // with this prompt. Leftover input is replaced.
            _ => {
                let blocking: Vec<&Pending> = self
                    .agent_controls
                    .iter()
                    .filter(|pending| {
                        pending.pane == pane
                            && pending.not_ready_reason() == Some(NotReadyReason::PendingSubmission)
                    })
                    .collect();
                // An unconfirmed reset still blocks: its late acceptance would start another
                // conversation under any prompt admitted past it. It can still settle or be
                // discarded, so the refusal names it.
                if let Some(other) = blocking.iter().find(|pending| {
                    !live_prompt(pending) && (!pending.unconfirmed() || pending.clear)
                }) {
                    let (outcome, message) = not_ready_refusal(
                        other
                            .not_ready_reason()
                            .unwrap_or(NotReadyReason::PendingSubmission),
                    );
                    return PromptGate::Reject {
                        outcome,
                        message: message.into(),
                        unconfirmed: other
                            .unconfirmed()
                            .then(|| other.submission_id.clone())
                            .flatten(),
                    };
                }
                if let Some(first) = blocking.iter().find(|pending| live_prompt(pending)) {
                    match first.submission_id.clone() {
                        Some(blocker) if can_park => live_blocker = Some(blocker),
                        _ => return reject(NotReadyReason::PendingSubmission),
                    }
                }
                // Otherwise only unconfirmed claims remain: different text supersedes them.
            },
        }
        if let Some(refusal) = identical() {
            return refusal;
        }
        // Identical text is refused first: it could never be released.
        if let Some(blocker) = live_blocker {
            return PromptGate::Park { blocker };
        }
        if released.is_none()
            && let Some(head) = self
                .agent_parked_prompts
                .get(&pane)
                .and_then(|queue| queue.prompts.front())
        {
            // Keep order behind prompts that are already held.
            return if can_park {
                PromptGate::Park {
                    blocker: head.blocker.clone(),
                }
            } else {
                PromptGate::Reject {
                    outcome: AgentOutcome::Rejected,
                    message: "earlier prompts are still queued for this agent".into(),
                    unconfirmed: None,
                }
            };
        }
        // Nothing may empty this editor beside the turn, so a draft there would be sent too.
        if matches!(
            mid_turn,
            MidTurn::Declared {
                clear_key: false,
                ..
            }
        ) && self.beside_turn(pane, &status.agent, now)
            && !self.input_consumed(host, pane, &status.agent)
        {
            return PromptGate::Reject {
                outcome: not_ready_refusal(NotReadyReason::UnconsumedInput).0,
                message: "agent may have unconsumed terminal input that Yinz cannot clear during a turn; wait until the agent is idle and send again".into(),
                unconfirmed: None,
            };
        }
        PromptGate::Admit
    }

    /// Refuse a prompt. A released prompt was already given a receipt and a held reply, so
    /// its refusal records that nothing was sent.
    pub(in crate::controller) fn refuse_prompt(
        &mut self,
        host: &impl AgentHost,
        origin: &PromptOrigin,
        pane: PaneId,
        outcome: AgentOutcome,
        message: &str,
        unconfirmed: Option<String>,
    ) {
        let Some(blocker) = &origin.released else {
            if unconfirmed.is_none() {
                self.reject_control(host, &origin.client, pane, None, outcome, message);
                return;
            }
            let mut response = self.agent_result(host, pane, outcome, Some(message.into()));
            response.submission_id = Some(origin.submission_id.clone());
            response.unconfirmed_submission = unconfirmed;
            self.agent_reply(host, &origin.client, response);
            return;
        };
        let message = format!("Queued behind submission {blocker}: {message}; not sent.");
        if let Some(submission) = self.submission_mut(pane, &origin.submission_id) {
            submission
                .prompt_delivery
                .get_or_insert(PromptDelivery::NotSent);
            submission.result.get_or_insert(SubmissionResult {
                outcome,
                message: Some(message.clone()),
                background: false,
            });
        }
        log::info!(
            "agent held prompt refused: submission={} pane={pane} blocker={blocker} outcome={outcome:?}",
            origin.submission_id
        );
        let mut response = self.agent_result(host, pane, outcome, Some(message));
        response.submission_id = Some(origin.submission_id.clone());
        response.prompt_delivery = Some(PromptDelivery::NotSent);
        response.unconfirmed_submission = unconfirmed;
        self.agent_reply(host, &origin.client, response);
    }

    /// The prompt or web command whose draft is being cleared before delivery, if any.
    fn preparing_prompt(&self, pane: PaneId) -> Option<String> {
        self.agent_draft_clears
            .get(&pane)
            .and_then(|operation| operation.prompt.as_ref())
            .filter(|(pending, _, _)| !pending.clear && !pending.command_resets)
            .and_then(|(pending, _, _)| pending.submission_id.clone())
    }

    /// The prompt a held prompt still waits behind: one being prepared, delivered, or
    /// awaiting its acknowledgement.
    fn live_blocker(&self, pane: PaneId) -> Option<String> {
        self.preparing_prompt(pane).or_else(|| {
            self.agent_controls
                .iter()
                .find(|pending| pending.pane == pane && live_prompt(pending))
                .and_then(|pending| pending.submission_id.clone())
        })
    }

    pub(in crate::controller) fn parked_on(&self, pane: PaneId) -> bool {
        self.agent_parked_prompts
            .get(&pane)
            .is_some_and(|queue| !queue.prompts.is_empty())
    }

    /// The blocker a held receipt waits behind.
    pub(in crate::controller) fn parked_blocker(&self, pane: PaneId, id: &str) -> Option<&str> {
        self.agent_parked_prompts
            .get(&pane)?
            .prompts
            .iter()
            .find(|parked| parked.submission_id == id)
            .map(|parked| parked.blocker.as_str())
    }

    /// Hold a prompt. A prompt that was released and must wait again keeps its place.
    pub(in crate::controller) fn park_prompt(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
        parked: ParkedPrompt,
        front: bool,
    ) {
        let queued = self
            .agent_parked_prompts
            .get(&pane)
            .map_or(0, |queue| queue.prompts.len());
        if !front && queued >= PARK_LIMIT {
            let origin = PromptOrigin {
                client: parked.client.clone(),
                submission_id: parked.submission_id.clone(),
                released: None,
            };
            let message = format!(
                "not sent: {PARK_LIMIT} prompts are already queued for this agent behind submission {}",
                parked.blocker
            );
            self.refuse_prompt(host, &origin, pane, AgentOutcome::Rejected, &message, None);
            return;
        }
        if !front {
            let protected = self.protected_submissions();
            let submissions = self.agent_submissions.entry(pane).or_default();
            submissions.push_back(Submission {
                prompt_delivery: None,
                id: parked.submission_id.clone(),
                kind: parked.kind.clone(),
                conversation: parked.conversation.clone(),
                acknowledged: false,
                turn_id: None,
                result: None,
                steered: false,
            });
            prune_submissions(submissions, protected.get(&pane));
        }
        log::info!(
            "agent prompt held: submission={} pane={pane} blocker={} queued={}",
            parked.submission_id,
            parked.blocker,
            queued + 1
        );
        let queue = self.agent_parked_prompts.entry(pane).or_default();
        queue.yinz_revision = queue.yinz_revision.max(parked.parked_revision);
        if front {
            queue.prompts.push_front(parked);
        } else {
            queue.prompts.push_back(parked);
        }
    }

    /// A retry of a held submission takes over its reply instead of queuing it twice.
    pub(in crate::controller) fn take_over_parked(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
        client: &Reply,
        id: &str,
        prompt: &str,
    ) -> bool {
        let Some(parked) = self.agent_parked_prompts.get_mut(&pane).and_then(|queue| {
            queue
                .prompts
                .iter_mut()
                .find(|parked| parked.submission_id == id)
        }) else {
            return false;
        };
        let reply = |outcome, message: &str| {
            let mut response = AgentResponse::new(outcome);
            response.submission_id = Some(id.to_owned());
            response.message = Some(message.into());
            response
        };
        if parked.prompt != prompt {
            let response = reply(
                AgentOutcome::Rejected,
                "submission ID is already queued with different text; no input was sent",
            );
            self.agent_reply(host, client, response);
            return true;
        }
        let previous = std::mem::replace(&mut parked.client, client.clone());
        let response = reply(
            AgentOutcome::StatusUnavailable,
            "replaced by a retry of the same submission; the prompt is still queued",
        );
        self.agent_reply(host, &previous, response);
        true
    }

    /// Refuse every held prompt on the pane; nothing was sent for any of them.
    pub(in crate::controller) fn cancel_parked(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
        outcome: AgentOutcome,
        message: &str,
    ) {
        let Some(queue) = self.agent_parked_prompts.remove(&pane) else {
            return;
        };
        for parked in queue.prompts {
            let origin = PromptOrigin {
                client: parked.client,
                submission_id: parked.submission_id,
                released: Some(parked.blocker),
            };
            self.refuse_prompt(host, &origin, pane, outcome, message, None);
        }
    }

    /// A disconnected caller's held prompts are dropped unsent; there is no one to reply to.
    pub(in crate::controller) fn detach_parked(&mut self, client: ClientId) {
        let mut dropped = Vec::new();
        for (pane, queue) in &mut self.agent_parked_prompts {
            queue.prompts.retain(|parked| {
                let detached = matches!(parked.client, Reply::Client(id) if id == client);
                if detached {
                    dropped.push((*pane, parked.submission_id.clone()));
                }
                !detached
            });
        }
        self.agent_parked_prompts
            .retain(|_, queue| !queue.prompts.is_empty());
        for (pane, id) in dropped {
            if let Some(submission) = self.submission_mut(pane, &id) {
                submission
                    .prompt_delivery
                    .get_or_insert(PromptDelivery::NotSent);
                submission.result.get_or_insert(SubmissionResult {
                    outcome: AgentOutcome::Interrupted,
                    message: Some(
                        "caller disconnected while the prompt was queued; not sent".into(),
                    ),
                    background: false,
                });
            }
        }
    }

    pub(in crate::controller) fn parked_deadlines(&self, now: Instant) -> Option<Duration> {
        self.agent_parked_prompts
            .values()
            .flat_map(|queue| &queue.prompts)
            .map(|parked| {
                parked
                    .deadline
                    .checked_sub(PARK_RELEASE_BUDGET)
                    .unwrap_or(now)
                    .saturating_duration_since(now)
            })
            .min()
    }

    /// Release or refuse the first held prompt of each pane.
    pub(in crate::controller) fn advance_parked_prompts(
        &mut self,
        host: &mut impl AgentHost,
        now: Instant,
    ) {
        let panes: Vec<PaneId> = self.agent_parked_prompts.keys().copied().collect();
        for pane in panes {
            self.advance_parked_pane(host, pane, now);
        }
        self.agent_parked_prompts
            .retain(|_, queue| !queue.prompts.is_empty());
    }

    fn advance_parked_pane(&mut self, host: &mut impl AgentHost, pane: PaneId, now: Instant) {
        // Prompt and command claims record the pane revision after each of their writes, and a
        // draft clear after each stage; those revisions are Yinz's own input. A person's
        // input during an in-flight write is not, so it is never absorbed by timing.
        let owned = self
            .agent_draft_clears
            .get(&pane)
            .map(|operation| operation.revision)
            .into_iter()
            .chain(
                self.agent_controls
                    .iter()
                    .filter(|pending| {
                        pending.pane == pane && (pending.prompt.is_some() || pending.command)
                    })
                    .map(|pending| pending.input_revision),
            )
            .max();
        let revision = host.agent_input_revision(pane);
        let Some(queue) = self.agent_parked_prompts.get_mut(&pane) else {
            return;
        };
        queue.yinz_revision = queue.yinz_revision.max(owned.unwrap_or_default());
        if revision > queue.yinz_revision {
            self.cancel_parked(
                host,
                pane,
                AgentOutcome::Rejected,
                "terminal input arrived while this prompt was queued",
            );
            return;
        }
        // Refuse every held prompt whose queue time ran out, wherever it waits: one behind a
        // longer-lived head would otherwise outlive its own timeout and leave the wake
        // deadline in the past, so the screen loop would spin until the head moved.
        let expired = self
            .agent_parked_prompts
            .get_mut(&pane)
            .map(|queue| {
                let (expired, kept): (std::collections::VecDeque<_>, _) =
                    std::mem::take(&mut queue.prompts)
                        .into_iter()
                        .partition(|parked| now + PARK_RELEASE_BUDGET >= parked.deadline);
                queue.prompts = kept;
                expired
            })
            .unwrap_or_default();
        for parked in expired {
            let origin = PromptOrigin {
                client: parked.client,
                submission_id: parked.submission_id,
                released: Some(parked.blocker),
            };
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                PARK_EXPIRED_MESSAGE,
                None,
            );
        }
        // A released prompt that is refused writes nothing and takes no input, so the next
        // held prompt can be tried in the same pass instead of waiting for another wake.
        let mut attempts = self
            .agent_parked_prompts
            .get(&pane)
            .map_or(0, |queue| queue.prompts.len());
        while attempts > 0
            && yinz_types::agent::provider::with_current_snapshot(|| {
                self.release_parked_head(host, pane, now)
            })
        {
            attempts -= 1;
        }
    }

    /// Refuse expired or retargeted held prompts, then release the first one once nothing
    /// it waits behind still owns the input. Returns whether the released prompt was refused
    /// without taking the pane, so the next one may be tried now.
    fn release_parked_head(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        now: Instant,
    ) -> bool {
        loop {
            let Some(head) = self
                .agent_parked_prompts
                .get(&pane)
                .and_then(|queue| queue.prompts.front())
            else {
                return false;
            };
            let refusal = if now + PARK_RELEASE_BUDGET >= head.deadline {
                Some((AgentOutcome::Rejected, PARK_EXPIRED_MESSAGE))
            } else if self.agent_status(host, pane, None).is_none_or(|status| {
                // A conversation that was not yet bound may bind while the prompt waits,
                // as for a live claim; only a different bound conversation retargets.
                status.agent.kind != head.kind
                    || (head.conversation.is_some() && status.agent.session_id != head.conversation)
            }) {
                Some((
                    AgentOutcome::TargetChanged,
                    "the agent changed while this prompt was queued",
                ))
            } else {
                None
            };
            if let Some((outcome, message)) = refusal {
                let Some(parked) = self
                    .agent_parked_prompts
                    .get_mut(&pane)
                    .and_then(|queue| queue.prompts.pop_front())
                else {
                    return false;
                };
                let origin = PromptOrigin {
                    client: parked.client,
                    submission_id: parked.submission_id,
                    released: Some(parked.blocker),
                };
                self.refuse_prompt(host, &origin, pane, outcome, message, None);
                continue;
            }
            break;
        }
        // Only the earlier prompt's acknowledgement releases the next one. Until then a
        // transient state, such as a permission dialog during the running turn, is not a
        // reason to refuse it; the checks run again at release.
        if let Some(blocker) = self.live_blocker(pane) {
            if let Some(head) = self
                .agent_parked_prompts
                .get_mut(&pane)
                .and_then(|queue| queue.prompts.front_mut())
            {
                head.blocker = blocker;
            }
            return false;
        }
        // A failed preparation keeps its draft clear, without its prompt, until every queued
        // byte is acknowledged. Neither a reset nor explicit clearing can start while prompts
        // are held, so that remnant is the earlier prompt's: wait for it instead of refusing
        // this one as `clearing_draft`.
        if self.agent_draft_clears.contains_key(&pane) {
            return false;
        }
        let Some(status) = self.agent_status(host, pane, None) else {
            return false;
        };
        let Some(head) = self
            .agent_parked_prompts
            .get(&pane)
            .and_then(|queue| queue.prompts.front())
        else {
            return false;
        };
        let observation = PromptObservation::with_input(
            &status.agent.kind,
            status.agent.session_id.as_deref().unwrap_or_default(),
            &head.prompt,
            head.input.as_ref(),
        );
        let mid_turn = MidTurn::new(&status.agent.kind, head.input.as_ref());
        let remaining = head.deadline.saturating_duration_since(now);
        if let PromptGate::Park { blocker } = self.prompt_gate(
            host,
            now,
            pane,
            &status,
            &observation,
            mid_turn,
            false,
            u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
            Some(head.blocker.as_str()),
        ) {
            if let Some(head) = self
                .agent_parked_prompts
                .get_mut(&pane)
                .and_then(|queue| queue.prompts.front_mut())
            {
                head.blocker = blocker;
            }
            return false;
        }
        let Some(parked) = self
            .agent_parked_prompts
            .get_mut(&pane)
            .and_then(|queue| queue.prompts.pop_front())
        else {
            return false;
        };
        log::info!(
            "agent held prompt released: submission={} pane={pane} blocker={}",
            parked.submission_id,
            parked.blocker
        );
        let released = parked.submission_id.clone();
        self.submit_prompt(
            host,
            pane,
            status,
            parked.input.as_ref(),
            PromptRequest {
                client: parked.client,
                now,
                web_command: parked.web_command,
                accept_steered: parked.accept_steered,
                preserve_draft: parked.preserve_draft,
                prompt: parked.prompt,
                wait: parked.wait,
                timeout_ms: u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
                submission_id: Some(parked.submission_id),
                released: Some(parked.blocker),
            },
        );
        // The release may already have written (its draft-clear marker). That is Yinz's own
        // input even if the preparation fails and disappears before the next pass sees it.
        let revision = host.agent_input_revision(pane);
        if let Some(queue) = self.agent_parked_prompts.get_mut(&pane) {
            queue.yinz_revision = queue.yinz_revision.max(revision);
        }
        // Refused: nothing is preparing, claimed or held again for it. A submission waiter
        // (`agent wait --submission`) for it is not a claim on the pane.
        !self.agent_draft_clears.contains_key(&pane)
            && !self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && (pending.prompt.is_some() || pending.command)
                    && pending.submission_id.as_deref() == Some(released.as_str())
            })
            && self.parked_blocker(pane, &released).is_none()
    }
}
