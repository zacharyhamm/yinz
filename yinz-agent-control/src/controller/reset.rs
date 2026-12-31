//! Conversation resets that a plugin provider declares.
//!
//! The agent may report the new conversation at once, only with its first prompt, or never. A
//! reset is therefore answered soon after its delivery, and the next prompt may follow the
//! agent into the conversation that the reset started.
use super::*;

/// How long a delivered reset waits for the agent to report a conversation change.
pub(super) const SETTLE: Duration = Duration::from_secs(2);
pub(super) const SENT_MESSAGE: &str = "Reset command sent. The agent reported no new conversation yet, so acceptance is not verified. The next prompt can still start one.";

const REPORTED_MESSAGE: &str =
    "Reset command sent. The old conversation is no longer open in this pane.";

/// A delivered reset whose conversation the agent has not left.
pub(super) struct DeclaredReset {
    kind: String,
    conversation: String,
}

/// Whether a hook starts another conversation instead of continuing an existing one.
pub(super) fn starts_conversation(hook: &AgentHook) -> bool {
    hook.hook_event_name() == "SessionStart" && !matches!(hook.source(), Some("compact" | "resume"))
}

/// The answer to a reset whose submit key was delivered. Later terminal input no longer
/// matters: the command has left the editor.
pub(super) fn outcome(
    host: &impl AgentHost,
    pending: &Pending,
    status: Option<&AgentStatus>,
    now: Instant,
) -> Option<AgentOutcome> {
    if status.is_none() && host.tab_for_pane(pending.pane).is_none() {
        return Some(AgentOutcome::TargetClosed);
    }
    if !same_conversation(pending, status) {
        return Some(AgentOutcome::TargetChanged);
    }
    pending
        .settle_at
        .is_some_and(|settle| now >= settle)
        .then_some(AgentOutcome::CommandSent)
}

fn same_conversation(pending: &Pending, status: Option<&AgentStatus>) -> bool {
    status.is_some_and(|status| {
        status.agent.kind == pending.kind
            && status.agent.session_id == pending.conversation
            && status.agent.state != AgentState::Exited
    })
}

impl Pending {
    pub(super) fn can_move(&self) -> bool {
        self.after_reset
            && self
                .prompt
                .as_ref()
                .is_some_and(|prompt| !prompt.acknowledged())
    }

    fn move_to(&mut self, conversation: &str) {
        self.after_reset = false;
        // Turn IDs may start over in each conversation.
        self.beside_turn = None;
        self.conversation = Some(conversation.to_owned());
        if let Some(prompt) = &mut self.prompt {
            prompt.move_to_conversation(conversation);
        }
    }
}

impl DraftClear {
    /// Prepares a prompt sent after a declared reset that ended the old conversation.
    pub(super) fn awaits_new_conversation(&self) -> bool {
        self.failure.is_none()
            && self
                .prompt
                .as_ref()
                .is_some_and(|(pending, _, _)| pending.can_move())
    }
}

impl super::AgentController {
    /// Remember a delivered declared reset while the agent still reports the old conversation.
    pub(super) fn note_declared_reset(&mut self, host: &impl AgentHost, pending: &Pending) {
        let Some(conversation) = pending.conversation.clone().filter(|_| {
            pending.declared_reset
                && same_conversation(
                    pending,
                    self.agent_status(host, pending.pane, None).as_ref(),
                )
        }) else {
            return;
        };
        self.declared_resets.insert(
            pending.pane,
            DeclaredReset {
                kind: pending.kind.clone(),
                conversation,
            },
        );
    }

    /// Remember that a reset answered with `target_changed` was delivered. The same outcome
    /// answers a reset that never left the composer.
    pub(super) fn note_reported_reset(&mut self, pending: &Pending) {
        if pending.settle_at.is_some()
            && let Some(id) = &pending.submission_id
        {
            self.reported_resets.insert(pending.pane, id.clone());
        }
    }

    /// The notice for a `target_changed` reply to this submission if it was a declared reset
    /// whose delivery is certain. Answers once.
    pub fn take_reported_reset(
        &mut self,
        pane: PaneId,
        submission_id: &str,
    ) -> Option<&'static str> {
        if self.reported_resets.get(&pane)? != submission_id {
            return None;
        }
        self.reported_resets.remove(&pane);
        Some(REPORTED_MESSAGE)
    }

    /// Release a reset whose submit key was delivered after its observation ended.
    pub(super) fn release_abandoned_reset(&mut self, host: &impl AgentHost, pending: &Pending) {
        self.note_declared_reset(host, pending);
        self.record_submission(
            pending,
            Some(SubmissionResult {
                outcome: AgentOutcome::CommandSent,
                message: Some(SENT_MESSAGE.into()),
                background: false,
            }),
        );
    }

    pub(super) fn follows_declared_reset(&self, pane: PaneId, status: &AgentStatus) -> bool {
        self.declared_resets.get(&pane).is_some_and(|reset| {
            reset.kind == status.agent.kind
                && status.agent.session_id.as_deref() == Some(reset.conversation.as_str())
        })
    }

    /// Whether this report may move prompts sent after a declared reset: the old conversation
    /// ends, a new one starts, or one of those prompts is accepted in it. Everything else that
    /// names another conversation is an ordinary mismatch.
    pub(super) fn report_moves_prompts(
        &mut self,
        pane: PaneId,
        kind: &str,
        hook: Option<&AgentHook>,
    ) -> bool {
        let Some(hook) = hook.filter(|hook| !hook.is_worker() && !hook.archive_only()) else {
            return false;
        };
        let conversation = hook.session_id();
        if hook.hook_event_name() == "UserPromptSubmit" {
            // A turn in the old conversation proves that the reset did not replace it.
            if self
                .declared_resets
                .get(&pane)
                .is_some_and(|reset| reset.conversation == conversation)
            {
                self.declared_resets.remove(&pane);
            }
            let drafts = self
                .agent_draft_clears
                .get_mut(&pane)
                .and_then(|operation| operation.prompt.as_mut())
                .map(|(pending, _, _)| pending);
            for pending in self
                .agent_controls
                .iter_mut()
                .filter(|pending| pending.pane == pane)
                .chain(drafts)
                .filter(|pending| pending.conversation.as_deref() == Some(conversation))
            {
                pending.after_reset = false;
            }
        }
        match hook.hook_event_name() {
            "SessionEnd" => true,
            "SessionStart" => starts_conversation(hook),
            "UserPromptSubmit" => self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && pending.kind == kind
                    && pending.can_move()
                    && pending
                        .prompt
                        .as_ref()
                        .is_some_and(|prompt| prompt.matches_text(hook))
            }),
            _ => false,
        }
    }

    /// Move the prompts sent after a declared reset to the conversation that the agent now
    /// reports, or keep them while it reports none. Returns the submissions that survive the
    /// change. Any later change invalidates them as usual.
    pub(super) fn move_prompts_after_reset(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
    ) -> BTreeSet<String> {
        self.declared_resets.remove(&pane);
        let mut moved = BTreeSet::new();
        if self.reset_move != Some(pane) {
            return moved;
        }
        let agent = host.pane_agent(pane);
        let target = match &agent {
            None => None,
            Some(agent) => match agent.session_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) if agent.state != AgentState::Exited => Some((agent, id)),
                _ => return moved,
            },
        };
        let follows = |pending: &Pending| {
            pending.can_move()
                && host.agent_process_matches(pane, &pending.kind)
                && target.is_none_or(|(agent, _)| agent.kind == pending.kind)
        };
        if let Some(operation) = self.agent_draft_clears.get_mut(&pane)
            && let Some((pending, _, _)) = &mut operation.prompt
            && follows(pending)
        {
            moved.extend(pending.submission_id.clone());
            if let Some((agent, conversation)) = target {
                pending.move_to(conversation);
                operation.agent = agent.clone();
                operation.report = None;
                operation.after_reset = true;
            }
        }
        for pending in self
            .agent_controls
            .iter_mut()
            .filter(|pending| pending.pane == pane)
        {
            if follows(pending) {
                moved.extend(pending.submission_id.clone());
                if let Some((_, conversation)) = target {
                    pending.move_to(conversation);
                }
            }
        }
        if let Some((_, conversation)) = target {
            // Callers that wait for one of these submissions follow it.
            for pending in self.agent_controls.iter_mut().filter(|pending| {
                pending.pane == pane
                    && pending.prompt.is_none()
                    && pending
                        .submission_id
                        .as_ref()
                        .is_some_and(|id| moved.contains(id))
            }) {
                pending.conversation = Some(conversation.to_owned());
            }
            for submission in self
                .agent_submissions
                .get_mut(&pane)
                .into_iter()
                .flatten()
                .filter(|submission| moved.contains(&submission.id))
            {
                submission.conversation = Some(conversation.to_owned());
            }
        }
        if !moved.is_empty() {
            log::info!(
                "agent prompts follow a declared reset: pane={pane} submissions={moved:?} conversation={:?}",
                target.map(|(_, conversation)| conversation)
            );
        }
        moved
    }
}
