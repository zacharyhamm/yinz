use super::*;
use yinz_types::agent::control::{CloseoutFence, ControllerTarget, ControllerYield};
use yinz_types::agent::report::{AgentReport, AgentReportState};
use yinz_types::agent::{hook_state_for, hook_wait_reason, AgentWaitReason};
use yinz_types::internal_ids::SupervisorId;

pub(super) struct ControllerQuestion {
    token: String,
    payload_loss_sequence: u64,
    fence: CloseoutFence,
}

impl ControllerQuestion {
    pub(super) fn matches_event(&self, event: &serde_json::Value) -> bool {
        let fence = &self.fence;
        event["kind"] == fence.provider
            && event["conversation_id"] == fence.conversation
            && Provider::for_kind(&fence.provider).closeout_id(
                event["turn_id"].as_str(),
                event["provider_prompt_id"].as_str(),
            ) == Some(fence.turn.as_str())
    }
}

pub(super) fn human_question(agent: &AgentInfo) -> bool {
    agent.is_waiting_on_a_person() && agent.wait_reason == Some(AgentWaitReason::Question)
}

impl AgentController {
    pub(super) fn capture_controller(
        &self,
        host: &impl AgentHost,
        reference: &SupervisorId,
        pane: PaneId,
    ) -> std::result::Result<AgentResponse, AgentOutcome> {
        if !matches!(pane, PaneId::Terminal(_))
            || host
                .resolve_pane_ref(reference)
                .to_log()
                .map_err(|_| AgentOutcome::Failed)?
                != Some(pane)
        {
            return Err(AgentOutcome::TargetChanged);
        }
        let info = host.pane_info(pane).ok_or(AgentOutcome::TargetChanged)?;
        if info.metadata.contains_key("yinz.lifecycle.worker") {
            return Err(AgentOutcome::Rejected);
        }
        let unavailable = AgentResponse {
            controller_location: Some((host.session_name().to_owned(), pane.to_string())),
            ownership_verified: Some(true),
            ..AgentResponse::new(AgentOutcome::StatusUnavailable)
        };
        let Ok(fence) = self.closeout_fence(host, pane) else {
            return Ok(unavailable);
        };
        if fence.turn.is_empty() {
            return Ok(unavailable);
        }
        let Ok(cursor) = self.agent_events.journal.pane_cursor(host, pane).to_log() else {
            return Ok(unavailable);
        };
        Ok(AgentResponse {
            outcome: AgentOutcome::Ok,
            closeout_target: Some(fence),
            watch_cursor: Some(cursor),
            ..unavailable
        })
    }

    pub(super) fn record_controller_question(
        &mut self,
        host: &impl AgentHost,
        report: &AgentReport,
        hook: &HookEvent,
    ) -> Option<String> {
        let event = report.event.as_ref()?;
        if !matches!(&report.state, AgentReportState::Set(agent) if human_question(agent))
            || hook_state_for(&report.kind, hook) != Some(AgentState::Waiting)
            || hook_wait_reason(&report.kind, hook) != AgentWaitReason::Question
            || event.kind != report.kind
            || PaneId::Terminal(event.pane_id) != report.pane_id
            || event.hook != hook.hook_event_name
            || event.session_id.as_deref() != Some(&hook.session_id)
        {
            return None;
        }
        let fence = self.closeout_fence(host, report.pane_id).ok()?;
        let turn = Provider::for_kind(&event.kind)
            .closeout_id(hook.turn_id.as_deref(), hook.prompt_id.as_deref());
        if fence.turn.is_empty()
            || turn != Some(&fence.turn)
            || fence.provider != event.kind
            || fence.conversation != hook.session_id
            || !host
                .pane_agent(report.pane_id)
                .is_some_and(|agent| human_question(&agent))
        {
            return None;
        }
        let token = uuid::Uuid::new_v4().to_string();
        self.controller_questions.insert(
            report.pane_id,
            ControllerQuestion {
                token: token.clone(),
                payload_loss_sequence: self
                    .agent_events
                    .journal
                    .payload_loss_sequence(report.pane_id),
                fence,
            },
        );
        Some(token)
    }

    pub(super) fn check_controller_yield(
        &self,
        host: &impl AgentHost,
        reference: &SupervisorId,
        target: &ControllerTarget,
        expected: &ControllerYield,
    ) -> std::result::Result<(), AgentOutcome> {
        let pane = target.pane_id;
        let resolved = host
            .resolve_pane_ref(reference)
            .to_log()
            .map_err(|_| AgentOutcome::Rejected)?;
        let fence = self
            .closeout_fence(host, pane)
            .map_err(|_| AgentOutcome::TargetChanged)?;
        if resolved != Some(pane)
            || fence.server_instance != target.server_instance
            || fence.provider != target.provider
            || fence.conversation != target.conversation
            || fence.turn.is_empty()
            || fence.turn != target.turn
        {
            return Err(AgentOutcome::TargetChanged);
        }
        let status = self
            .agent_status(host, pane, None)
            .filter(|status| status.status_available)
            .ok_or(AgentOutcome::Rejected)?;
        match expected {
            ControllerYield::Question { token } => (human_question(&status.agent)
                && self
                    .controller_questions
                    .get(&pane)
                    .is_some_and(|question| {
                        question.token == *token
                            && question.fence == fence
                            && question.payload_loss_sequence
                                == self.agent_events.journal.payload_loss_sequence(pane)
                    }))
            .then_some(())
            .ok_or(AgentOutcome::Rejected),
            ControllerYield::Completion { input_revision } => {
                if status.agent.state != AgentState::Idle
                    || status.background
                    || !status.background_tasks.is_empty()
                    || !self.agent_events.completed_controller_turn(target)
                {
                    return Err(AgentOutcome::Rejected);
                }
                (fence.input_revision == *input_revision)
                    .then_some(())
                    .ok_or(AgentOutcome::InputRevisionMismatch)
            },
        }
    }
}
