//! Clearing the draft of an agent whose provider a plugin registered. Yinz cannot read an
//! unknown composer on the screen, so every step needs a report from the agent's hook.
use super::*;

/// The input settings' key that clears the whole composer. Built-in agents are cleared by what
/// their screen shows instead.
pub(in crate::controller) fn plugin_clear_key(kind: &str) -> Option<KeyWithModifier> {
    if Provider::for_kind(kind) != Provider::Other {
        return None;
    }
    yinz_types::agent::provider::registered_provider(kind)?
        .input
        .as_ref()?
        .clear_key
        .parse()
        .ok()
}

impl DraftClear {
    /// Take a report as evidence for the stage the operation is in. Hooks can be delayed or
    /// reordered, so only a report that names this operation's marker says anything.
    fn observe_composer(&mut self, report: &ComposerReport) {
        if report.marker.as_deref() != Some(self.marker.as_str()) {
            return;
        }
        match (&mut self.stage, report.state) {
            (DraftStage::PluginMarker { reported, .. }, ComposerState::NotEmpty) => {
                *reported = true;
            },
            // The key must not reach an empty composer, where it can exit the agent.
            (DraftStage::PluginMarker { .. }, ComposerState::Empty) => {
                self.failure.get_or_insert((
                    AgentOutcome::Interrupted,
                    "the composer was emptied before Yinz sent the clear key".into(),
                ));
            },
            // A report that overtook the write cannot describe what the key did.
            (DraftStage::PluginCleared { reported }, ComposerState::Empty)
                if self.delivery.is_none() =>
            {
                *reported = true;
            },
            _ => {},
        }
    }

    /// What a failed clear leaves behind, claiming no more than was proven.
    pub(in crate::controller) fn failure_message(&self, message: &str) -> String {
        let proven = match self.stage {
            DraftStage::PluginMarker { .. } => "Yinz did not send the clear key",
            DraftStage::PluginCleared { .. } => {
                "the clear key may have been sent, but the agent's hook did not confirm an empty composer"
            },
            _ => {
                return format!("{message}; partial clearing may have occurred. Inspect the composer before manual recovery.")
            },
        };
        format!("{message}; {proven}. The draft or Yinz's marker may remain. Inspect the composer before manual recovery.")
    }
}

impl AgentController {
    /// Whether the hook of the pane's plugin agent has reported its composer in the current
    /// conversation. An older hook never does.
    pub(in crate::controller) fn composer_reported(&self, pane: PaneId, agent: &AgentInfo) -> bool {
        self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
            lifecycle.kind == agent.kind
                && agent.session_id.as_ref() == Some(&lifecycle.conversation)
                && lifecycle.composer.is_some()
        })
    }

    /// The composer report of this hook, if it is a root hook of the pane's tracked plugin
    /// agent and conversation.
    fn accepted_composer<'a>(
        &self,
        pane: PaneId,
        kind: &str,
        hook: &'a AgentHook,
    ) -> Option<&'a ComposerReport> {
        hook.composer().filter(|_| {
            Provider::for_kind(kind) == Provider::Other
                && !hook.is_worker()
                && !hook.archive_only()
                && self.has_agent_lifecycle(pane, kind, hook.session_id())
        })
    }

    /// Whether this hook reports the composer and nothing else, so that it is no agent activity.
    pub(in crate::controller) fn composer_only(
        &self,
        pane: PaneId,
        kind: &str,
        hook: &AgentHook,
    ) -> bool {
        self.accepted_composer(pane, kind, hook).is_some()
            && hook.background_work().is_none()
            && matches!(
                yinz_types::agent::hook_outcome(kind, hook),
                yinz_types::agent::HookOutcome::Nothing
            )
    }

    pub(in crate::controller) fn track_composer_report(
        &mut self,
        pane: PaneId,
        kind: &str,
        hook: &AgentHook,
    ) {
        let Some(report) = self.accepted_composer(pane, kind, hook) else {
            return;
        };
        log::debug!("agent composer report pane={pane:?} kind={kind:?} report={report:?}");
        if let Some(operation) = self.agent_draft_clears.get_mut(&pane) {
            operation.observe_composer(report);
        }
        if let Some(lifecycle) = self.agent_lifecycle.get_mut(&pane) {
            lifecycle.composer = Some(report.clone());
        }
    }
}
