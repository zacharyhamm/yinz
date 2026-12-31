pub(super) mod agy;
pub(super) use crate::providers::agy::AgyLifecycle;
pub(in crate::controller) mod claude;
pub(in crate::controller) use crate::providers::codex;
pub(super) use claude::{ClaudeLifecycle, ClaudeState};
mod pi;
pub(super) mod provisional;
pub(super) use crate::providers::{
    draft_composer, encode_prompt, is_command, startup_composer, Provider,
};

use super::{
    reports::ReportDecision, AgentController, AgentHook, AgentHost, AgentState, PaneId, Result,
};
use yinz_types::agent::report::{AgentReport, AgentReportState};
impl AgentController {
    pub(in crate::controller) fn prepare_report(
        &mut self,
        host: &impl AgentHost,
        report: &mut AgentReport,
        hook: Option<&AgentHook>,
    ) -> Result<ReportDecision> {
        let pane_id = report.pane_id;
        if report.kind == "claude" {
            let decision = self.filter_claude_report(host, report, hook)?;
            if !matches!(decision, ReportDecision::Apply) {
                return Ok(decision);
            }
        }
        if report.kind == "agy"
            && hook.is_some_and(|hook| self.ignore_agy_confirmation(pane_id, hook))
        {
            log::debug!(
                "agent report ignored report={:?} reason=agy_confirmation",
                report.report_id
            );
            return Ok(ReportDecision::Ignore);
        }
        // Older Pi reporters classified every dialog as a question in their pane record.
        if report.kind == "pi"
            && let Some(dialog) = hook.filter(|h| h.hook_event_name() == "Elicitation")
            && let AgentReportState::Set(agent) = &mut report.state
            && agent.state == AgentState::Waiting
        {
            agent.wait_reason = Some(yinz_types::agent::hook_wait_reason(&report.kind, dialog));
        }
        let preserved = report.kind == "claude" && self.normalize_claude_state(host, report, hook);
        if !preserved
            && hook.is_some_and(|hook| Provider::for_kind(&report.kind).incomplete_stop(hook))
        {
            if let AgentReportState::Set(agent) = &mut report.state {
                agent.state = AgentState::Busy;
                agent.wait_reason = None;
            }
            if let Some(event) = &mut report.event {
                event.state = Some(AgentState::Busy);
            }
        }
        // Bootstrap must not overwrite newer provider evidence or observe/broadcast stale startup.
        if report.kind == "codex"
            && codex::duplicate_bootstrap(hook, |session| {
                self.has_agent_lifecycle(pane_id, &report.kind, session)
            })
        {
            log::debug!(
                "agent report ignored report={:?} reason=duplicate_codex_bootstrap",
                report.report_id
            );
            return Ok(ReportDecision::Ignore);
        }
        if hook.is_some_and(|hook| provisional::late_bootstrap(host, pane_id, &report.kind, hook)) {
            log::debug!(
                "agent report ignored report={:?} reason=late_bootstrap",
                report.report_id
            );
            return Ok(ReportDecision::Ignore);
        }
        // Work finishing after its turn was interrupted must not make the idle agent busy again.
        if hook.is_some_and(|hook| self.is_after_ended_turn(pane_id, &report.kind, hook)) {
            log::debug!(
                "agent report ignored report={:?} reason=ended_turn",
                report.report_id
            );
            // Its state is stale, but background work and the composer outlive the turn.
            if let Some(hook) = hook {
                self.track_background_report(pane_id, &report.kind, hook);
                self.track_composer_report(pane_id, &report.kind, hook);
                self.invalidate_event_snapshot();
            }
            return Ok(ReportDecision::Ignore);
        }
        // An agent or test started inside this pane inherits its `YINZ_PANE_REF`. The end of that
        // conversation says nothing about the one in the record. Plugins still hear of it.
        if let Some(event) = &report.event
            && matches!(report.state, AgentReportState::Clear)
            && hook.is_some_and(|hook| ends_other_conversation(host, pane_id, &report.kind, hook))
        {
            log::debug!(
                "agent report archived report={:?} reason=other_conversation_ended",
                report.report_id
            );
            return Ok(ReportDecision::Archive(event.clone()));
        }
        Ok(ReportDecision::Apply)
    }
}

/// Whether `hook` ends a conversation other than the one that the pane's record names. A record
/// or a hook without a conversation id can only differ by its kind.
fn ends_other_conversation(
    host: &impl AgentHost,
    pane: PaneId,
    kind: &str,
    hook: &AgentHook,
) -> bool {
    hook.hook_event_name() == "SessionEnd"
        && !hook.is_worker()
        && host.pane_agent(pane).is_some_and(|agent| {
            agent.kind != kind
                || agent.session_id.as_deref().is_some_and(|current| {
                    !current.is_empty()
                        && !hook.session_id().is_empty()
                        && current != hook.session_id()
                })
        })
}
