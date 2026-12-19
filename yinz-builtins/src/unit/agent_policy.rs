use super::*;
use serde_json::{json, Value as Json};
use yinz_plugin_sdk::{
    protocol,
    testing::{parent, Harness},
    types::internal_ids::TerminalId,
    v1::{Finished, Port, Value},
    Actor, TypedReply,
};

type Policy = Harness<AgentPolicy>;

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}

fn expect(policy: &mut Policy, command: PluginCommand) {
    policy.expect(command, TypedReply::Unit(())).unwrap();
}

fn open() -> Policy {
    let configuration = BTreeMap::from([("shared".into(), "true".into())]);
    assert!(!AgentPolicy::pane(&configuration));
    let mut policy = Harness::start(AgentPolicy, parent()).unwrap();
    expect(
        &mut policy,
        PluginCommand::Subscribe([EventType::Hook].into()),
    );
    let loaded = policy.load(actor(), configuration, false).unwrap();
    assert!(!loaded.render_requested);
    assert_eq!(loaded.diagnostics, Port::default());
    policy.verify().unwrap();
    policy
}

fn hook(point: &str, payload: &Json) -> Event {
    protocol::decode_event(json!({"Hook": {"point": point, "payload": payload}})).unwrap()
}

/// Deliver an event that must succeed without requesting a redraw, and return its log.
fn update(policy: &mut Policy, event: Event) -> String {
    let Finished {
        value,
        render_requested,
        diagnostics,
        ..
    } = policy.update(actor(), event).unwrap();
    assert_eq!(value, Ok(Value::Unit));
    assert!(!render_requested);
    let Port::Text(log) = diagnostics else {
        panic!("expected diagnostic text")
    };
    log
}

/// Deliver a hook firing and return the payload the plugin logged for it.
fn fire(policy: &mut Policy, point: &str, payload: &Json) -> Json {
    let log = update(policy, hook(point, payload));
    let line = log.strip_suffix('\n').unwrap();
    line.strip_prefix(&format!("hook {point} "))
        .unwrap_or_else(|| panic!("unexpected log {line:?}"))
        .parse()
        .unwrap()
}

fn expect_notify(policy: &mut Policy, message: &str, pane: u32) {
    expect(
        policy,
        PluginCommand::Notify(
            message.into(),
            Some(PaneId::Terminal(TerminalId::new(pane))),
            None,
        ),
    );
}

fn agent(pane: u32, kind: &str, detail: Json) -> Json {
    json!({
        "pane_id": pane,
        "agent": {"kind": kind, "state": "Waiting", "detail": detail},
        "previous_state": "Busy",
        "command": null,
    })
}

#[test]
fn agent_policy_waiting_notifies_with_display_fallbacks_and_the_agent_pane() {
    let mut policy = open();
    for (pane, kind, detail, message) in [
        (
            7,
            "codex",
            json!("needs an answer"),
            "codex in pane 7: needs an answer",
        ),
        (9, "", json!(""), "agent in pane 9: is waiting for you"),
        (
            11,
            "claude",
            json!(null),
            "claude in pane 11: is waiting for you",
        ),
        (12, " ", json!(" "), "  in pane 12:  "),
    ] {
        expect_notify(&mut policy, message, pane);
        let logged = fire(
            &mut policy,
            "agent_waiting",
            &agent(pane, kind, detail.clone()),
        );
        assert_eq!(logged["pane_id"], pane);
        assert_eq!(logged["agent"]["kind"], kind);
        assert_eq!(logged["agent"]["detail"], detail);
    }
    let mut absent = agent(13, "codex", json!(null));
    absent["agent"].as_object_mut().unwrap().remove("detail");
    expect_notify(&mut policy, "codex in pane 13: is waiting for you", 13);
    fire(&mut policy, "agent_waiting", &absent);
    policy.verify().unwrap();
}

#[test]
fn agent_policy_logs_complete_payloads() {
    let mut policy = open();
    let waiting = json!({
        "pane_id": 7,
        "agent": {
            "kind": "codex",
            "state": "Waiting",
            "source": "Reported",
            "detail": "Bash",
            "waiting_on": "run the tests?",
            "wait_reason": "permission",
            "wait_needs_a_person": true,
            "cwd": "/work",
            "session_id": "conversation",
            "run_id": "run",
        },
        "previous_state": "Busy",
        "command": "codex --model fixture",
    });
    expect_notify(&mut policy, "codex in pane 7: Bash", 7);
    assert_eq!(fire(&mut policy, "agent_waiting", &waiting), waiting);
    let started = json!({"session_name": "test", "client_id": 1});
    assert_eq!(fire(&mut policy, "session_start", &started), started);
    policy.verify().unwrap();
}

#[test]
fn agent_policy_only_logs_other_hooks_and_waits_without_an_agent() {
    let mut policy = open();
    let record = agent(7, "codex", json!("needs an answer"));
    let exit = json!({
        "pane_id": 7, "exit_code": 1, "cwd": "/work", "command": "make", "held": true,
    });
    for (point, payload) in [
        ("agent_start", &record),
        ("agent_idle", &record),
        ("pane_exit", &exit),
        (
            "session_start",
            &json!({"session_name": "test", "client_id": 1}),
        ),
        ("agent_waiting", &json!({"agent_pane_id": "7"})),
        ("agent_waiting", &json!({})),
    ] {
        let logged = fire(&mut policy, point, payload);
        for (key, value) in payload.as_object().unwrap() {
            if key != "agent" {
                assert_eq!(&logged[key], value, "{point} {key}");
            }
        }
    }
    assert_eq!(policy.commands().len(), 1, "only Subscribe");
    policy.verify().unwrap();
}

#[test]
fn agent_policy_ignores_other_events() {
    let mut policy = open();
    assert_eq!(update(&mut policy, Event::InputReceived), "");
    assert_eq!(policy.commands().len(), 1, "only Subscribe");
    policy.verify().unwrap();
}

#[test]
fn agent_policy_logs_host_errors_and_keeps_running() {
    let mut policy = Harness::start(AgentPolicy, parent()).unwrap();
    policy.expect_raw(
        json!({"Subscribe": ["Hook"]}),
        Err("subscription refused".into()),
    );
    let loaded = policy.load(actor(), BTreeMap::new(), false).unwrap();
    let Port::Text(log) = loaded.diagnostics else {
        panic!("expected diagnostic text")
    };
    assert!(log.contains("subscription refused"), "{log}");

    policy.expect_raw(
        json!({"Notify": ["codex in pane 7: needs an answer", {"Terminal": 7}, null]}),
        Err("notification refused".into()),
    );
    let waiting = agent(7, "codex", json!("needs an answer"));
    let log = update(&mut policy, hook("agent_waiting", &waiting));
    assert!(log.starts_with("hook agent_waiting "), "{log}");
    assert!(log.contains("notification refused"), "{log}");

    expect_notify(&mut policy, "codex in pane 7: needs an answer", 7);
    fire(&mut policy, "agent_waiting", &waiting);
    policy.verify().unwrap();
}
