use crate::agent::{hook_outcome, AgentHook, HookOutcome};

#[test]
fn worker_hooks_only_broadcast_without_a_parent_state_change() {
    for kind in ["claude", "codex", "muse"] {
        for name in [
            "SubagentStart",
            "SubagentStop",
            "Stop",
            "SessionEnd",
            "SessionStart",
        ] {
            let mut event = event(name);
            if !matches!(name, "SubagentStart" | "SubagentStop") {
                event.envelope.agent_id = (Some("worker".into())).into();
                event.envelope.source = (Some("startup".into())).into();
            }
            assert!(matches!(hook_outcome(kind, &event), HookOutcome::Nothing));
            let actions = crate::input::actions::hook_report_actions(
                kind,
                crate::pane_id::PaneId::Terminal(crate::internal_ids::TerminalId::new(9)),
                &event,
                serde_json::to_string(&event).unwrap(),
            );
            assert!(
                matches!(actions.as_slice(), [crate::input::actions::Action::AgentEvent(event)]
                    if event.hook == name)
            );
        }
    }
}

fn event(name: &str) -> AgentHook {
    let mut hook = AgentHook::new(name);
    hook.envelope.session_id = Some("s1".to_owned());
    hook.envelope.cwd = Some("/work".to_owned()).into();
    hook
}
