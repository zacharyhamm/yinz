use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{EventType, HookPayload, PaneId},
        input::hooks::HookPoint,
    },
    Event, Host, Plugin, PluginCommand,
};

/// Headless hook: log each firing and notify when an agent waits, targeting its pane.
pub struct AgentPolicy;

impl Plugin for AgentPolicy {
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        if let Err(error) = host.command(PluginCommand::Subscribe([EventType::Hook].into())) {
            host.log(&error.to_string());
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let Event::Hook { point, payload } = event else {
            return false;
        };
        match serde_json::to_string(&payload) {
            Ok(payload) => host.log(&format!("hook {point} {payload}")),
            Err(error) => host.log(&format!("hook {point}: cannot serialize payload: {error}")),
        }
        // A firing without an agent record decodes to another payload variant.
        let (HookPoint::AgentWaiting, HookPayload::Agent { pane_id, agent, .. }) = (point, payload)
        else {
            return false;
        };
        let nonempty = |text: String| (!text.is_empty()).then_some(text);
        let kind = nonempty(agent.kind).unwrap_or_else(|| "agent".into());
        let detail = agent
            .detail
            .and_then(nonempty)
            .unwrap_or_else(|| "is waiting for you".into());
        let notify = PluginCommand::Notify(
            format!("{kind} in pane {pane_id}: {detail}"),
            Some(PaneId::Terminal(pane_id)),
            None,
        );
        if let Err(error) = host.command(notify) {
            host.log(&error.to_string());
        }
        false
    }
}

#[cfg(test)]
#[path = "unit/agent_policy.rs"]
mod tests;
