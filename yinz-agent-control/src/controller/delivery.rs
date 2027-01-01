//! Writes can outlive the caller or the turn that acknowledged the prompt.
use super::*;
use tokio::sync::oneshot::{self, error::TryRecvError};
use yinz_bus::route::{ActionCompletionResult, NotificationEnd};

pub(super) enum DeliveryStage {
    None,
    WritingText(oneshot::Receiver<ActionCompletionResult>),
    EnterDue(Instant),
    WritingEnter(oneshot::Receiver<ActionCompletionResult>),
    SettlingReset(Instant),
}

impl Pending {
    pub(super) fn active_or_writing(&self) -> bool {
        !self.abandoned || self.stage.writing()
    }

    pub(super) fn awaiting_command_delivery(&self) -> bool {
        self.command && matches!(self.stage, DeliveryStage::WritingEnter(_))
    }

    fn needs_enter(&self) -> bool {
        !self.abandoned && (self.command || self.prompt.as_ref().is_some_and(|p| !p.acknowledged()))
    }
}

impl DeliveryStage {
    pub(super) fn writing(&self) -> bool {
        matches!(self, Self::WritingText(_) | Self::WritingEnter(_))
    }

    pub(super) fn input_pending(&self) -> bool {
        self.writing() || matches!(self, Self::EnterDue(_))
    }

    pub(super) fn cancel_enter(&mut self) {
        if matches!(self, Self::EnterDue(_)) {
            *self = Self::None;
        }
    }

    pub(super) fn wake_in(&self, now: Instant) -> Option<Duration> {
        match self {
            Self::None => None,
            Self::WritingText(_) | Self::WritingEnter(_) => Some(Duration::from_millis(10)),
            Self::EnterDue(at) | Self::SettlingReset(at) => Some(at.saturating_duration_since(now)),
        }
    }

    pub(super) fn finish_write(
        pending: &mut Pending,
        agents: &mut AgentController,
        now: Instant,
    ) -> Option<(AgentOutcome, String)> {
        let receipt = match &mut pending.stage {
            Self::WritingText(rx) | Self::WritingEnter(rx) => rx,
            _ => return None,
        };
        let error = match receipt.try_recv() {
            Ok(result) => result.error_message,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => Some("paste writer disconnected".into()),
        };
        let written = std::mem::replace(&mut pending.stage, Self::None);
        if let Some(error) = error {
            if pending.queued {
                // The submit key failed, so the working agent never received this prompt.
                pending.queued = false;
                pending.submitted_revision = None;
                if let Some(submission) = pending
                    .submission_id
                    .as_deref()
                    .and_then(|id| agents.submission_mut(pending.pane, id))
                {
                    submission.steered = false;
                }
            }
            return Some((AgentOutcome::Failed, error));
        }
        match written {
            Self::WritingText(_) if pending.needs_enter() => {
                pending.stage = Self::EnterDue(now + pending.submit_delay);
            },
            Self::WritingEnter(_) if pending.command => {
                return Some((AgentOutcome::CommandSent, "Command sent to the agent. Acceptance and completion are not verified; check pane output for errors or dialogs. Available commands depend on the provider.".into()));
            },
            Self::WritingEnter(_) if pending.declared_reset => {
                let settle = now + reset::SETTLE;
                pending.stage =
                    Self::SettlingReset(pending.deadline.map_or(settle, |d| d.min(settle)));
            },
            Self::WritingEnter(_) if pending.prompt.as_ref().is_some_and(|p| !p.acknowledged()) => {
                return Some((AgentOutcome::Steered, wait::STEERED_MESSAGE.into()));
            },
            _ => {},
        }
        None
    }

    pub(super) fn submit_if_due(
        pending: &mut Pending,
        agents: &mut AgentController,
        host: &mut impl AgentHost,
        status: Option<&AgentStatus>,
        now: Instant,
        behind_idle: bool,
        advances: &mut Vec<(PaneId, u64, u64)>,
    ) -> Option<(AgentOutcome, Option<String>)> {
        let Self::EnterDue(at) = &mut pending.stage else {
            return None;
        };
        // Steering shares the PTY with running work. Background output must not delay it.
        let working = status.is_some_and(|status| {
            status.agent.state == AgentState::Busy && pending.mid_turn.accepted()
        }) && !pending.clear;
        if working {
            pending.steering = true;
        }
        if pending.kind == "claude"
            && !pending.steering
            && let Some(output) = host.last_output(pending.pane)
        {
            *at = (*at).max(output + Duration::from_millis(100));
        }
        if status.is_none() && pending.after_reset {
            // Between two conversations. Press the submit key once the new one starts.
            *at = now + pending.submit_delay.max(Duration::from_millis(50));
        }
        if now < *at {
            return None;
        }
        pending.stage = Self::None;
        if !pending.needs_enter() {
            return None;
        }

        // A dialog that opened after the text was typed must not be answered.
        let lifecycle = agents.agent_lifecycle.get(&pending.pane);
        let editor_open_in_wait = pending.waiting_report.is_some()
            && pending.waiting_report == lifecycle.map(|l| l.last_report)
            && crate::providers::visible_composer(host, pending.pane, &pending.kind);
        let mid_turn = status.is_some_and(|status| {
            working
                // The agent has a turn, or queued text to take up first, although it reports idle.
                || (pending.mid_turn.declared() && status.agent.state == AgentState::Idle && behind_idle)
                || (status.agent.state == AgentState::Waiting && editor_open_in_wait)
        });
        if status.is_none_or(|status| status.agent.state != AgentState::Idle && !mid_turn)
            || (Provider::for_kind(&pending.kind).reports_before_conversation()
                && pending.conversation.is_none()
                && !providers::startup_composer(host, pending.pane, &pending.kind, false))
        {
            return Some((AgentOutcome::Interrupted, None));
        }

        pending.queued = !pending.command && mid_turn;
        if pending.queued {
            pending.beside_turn = lifecycle.and_then(|l| l.closeout_turn.clone());
        }
        let receipt = (pending.command
            || pending.declared_reset
            || (mid_turn && pending.accept_steered && !pending.wait))
            .then(|| {
                let (tx, rx) = oneshot::channel();
                pending.stage = Self::WritingEnter(rx);
                NotificationEnd::new(tx)
            });
        if let Err(error) = host.write_key(pending.pane, pending.submit_key.clone(), receipt) {
            // The text is still in the editor. Nothing was submitted.
            pending.queued = false;
            pending.stage = Self::None;
            return Some((AgentOutcome::Failed, Some(error.to_string())));
        }

        let revision = host.agent_input_revision(pending.pane);
        advances.push((pending.pane, pending.input_revision, revision));
        pending.input_revision = revision;
        pending.submitted_revision = Some(revision);
        if pending.queued
            && let Some(submission) = pending
                .submission_id
                .as_deref()
                .and_then(|id| agents.submission_mut(pending.pane, id))
        {
            submission.steered = true;
        }
        pending.last_write_at = Some(
            host.agent_input_at(pending.pane)
                .unwrap_or_else(Instant::now),
        );
        if pending.clear
            && let (Some(conversation), Some(deadline)) = (&pending.conversation, pending.deadline)
        {
            agents.agent_clear_inputs.insert(
                pending.pane,
                ClearInput {
                    kind: pending.kind.clone(),
                    conversation: conversation.clone(),
                    input_revision: pending.input_revision,
                    deadline,
                    session_ended: false,
                    declared: pending.declared_reset,
                },
            );
        }
        None
    }
}
