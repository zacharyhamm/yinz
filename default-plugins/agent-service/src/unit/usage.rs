use super::*;
use crate::state::tests::{pane, payload, publish, settle, state, subscribe};
use crate::Enrichment;
use agent_proto::wire::AGENT_COUNTS;
use serde_json::json;

fn agent(id: u32, command: &str) -> PaneInfo {
    pane(TerminalId::new(id), "shell", Some(command))
}

fn watched(panes: Vec<PaneInfo>) -> State {
    let mut state = state();
    settle(&mut state, panes);
    subscribe(&mut state);
    state
}

/// The request ID for each provider asked.
fn asked(commands: Vec<PluginCommand>) -> BTreeMap<String, String> {
    commands
        .into_iter()
        .map(|command| {
            let PluginCommand::AgentControl { id, request } = command else {
                panic!("unexpected {command:?}");
            };
            let AgentRequest::Usage { provider } = serde_json::from_str(&request).unwrap() else {
                panic!("unexpected {request}");
            };
            (provider, id)
        })
        .collect()
}

fn response(usage: Value) -> std::result::Result<Value, String> {
    let mut response = serde_json::to_value(AgentResponse::default()).unwrap();
    response["usage"] = usage;
    Ok(response)
}

fn weekly(status: &str, observed: Option<u64>, label: &str, used: f64) -> Value {
    json!({
        "provider": "codex", "status": status, "observed_at_ms": observed, "plan": null,
        "message": null, "windows": [
            {"label": "5-hour limit", "used_percent": 99.0, "resets_at_ms": null},
            {"label": "Weekly Sonnet", "used_percent": 98.0, "resets_at_ms": null},
            {"label": label, "used_percent": used, "resets_at_ms": null},
        ],
    })
}

#[test]
fn only_the_account_wide_weekly_window_counts() {
    let state = watched(vec![agent(1, "codex")]);
    let now = Instant::now();
    for (usage, remaining, stale) in [
        (weekly("ok", None, "Weekly limit", 27.2), Some(72), false),
        (weekly("ok", None, "Weekly limit", 0.0), Some(100), false),
        (weekly("ok", None, "Weekly limit", 100.0), Some(0), false),
        (weekly("ok", None, "Weekly limit", 125.0), Some(0), false),
        (weekly("ok", None, "Weekly limit", -1.0), None, false),
        (weekly("ok", None, "Weekly Opus", 1.0), None, false),
        (
            weekly("error", Some(100), "Weekly limit", 27.2),
            Some(72),
            true,
        ),
        (weekly("error", None, "Weekly limit", 27.2), None, true),
        (
            weekly("expired", Some(100), "Weekly limit", 27.2),
            None,
            true,
        ),
        (Value::Null, None, true),
    ] {
        let mut usages = Usage::default();
        let ids = asked(usages.request(&state, now).unwrap());
        usages.finish(&ids["codex"], response(usage.clone()), now);
        assert_eq!(
            usages.by_pane(&state),
            (
                BTreeMap::from([(1, remaining)]),
                BTreeMap::from([(1, stale)])
            ),
            "{usage}"
        );
    }
}

#[test]
fn each_provider_is_asked_once_a_minute_even_after_failures() {
    let panes = || vec![agent(1, "codex"), agent(2, "claude"), agent(3, "codex")];
    let mut usage = Usage::default();
    let start = Instant::now();
    let mut unwatched = state();
    settle(&mut unwatched, panes());
    assert!(usage.request(&unwatched, start).unwrap().is_empty());

    let state = watched(panes());
    let ids = asked(usage.request(&state, start).unwrap());
    assert_eq!(ids.keys().collect::<Vec<_>>(), ["claude", "codex"]);
    assert_eq!(
        usage.by_pane(&state),
        (
            BTreeMap::from([(1, None), (2, None), (3, None)]),
            BTreeMap::from([(1, false), (2, false), (3, false)])
        )
    );
    let later = start + INTERVAL;
    assert!(usage.request(&state, later).unwrap().is_empty());
    for (provider, used) in [("codex", 27.2), ("claude", 59.0)] {
        let answer = response(weekly("ok", None, "Weekly limit", used));
        usage.finish(&ids[provider], answer, later);
    }
    let remaining = BTreeMap::from([(1, Some(72)), (2, Some(41)), (3, Some(72))]);
    assert_eq!(usage.by_pane(&state).0, remaining);

    // The minute runs from the answer, and then from each failed attempt.
    let almost = later + INTERVAL - Duration::from_millis(1);
    assert!(usage.request(&state, almost).unwrap().is_empty());
    let ids = asked(usage.request(&state, later + INTERVAL).unwrap());
    assert_eq!(ids.len(), 2);
    let failed = later + INTERVAL;
    usage.finish(&ids["codex"], Err("unavailable".into()), failed);
    usage.finish(&ids["claude"], Ok(json!({"usage": 7})), failed);
    assert_eq!(
        usage.by_pane(&state),
        (remaining, BTreeMap::from([(1, true), (2, true), (3, true)]))
    );
    assert!(usage.request(&state, failed).unwrap().is_empty());
    assert_eq!(usage.request(&state, failed + INTERVAL).unwrap().len(), 2);
}

#[test]
fn hidden_stopped_remote_and_other_panes_have_no_local_quota() {
    let mut hidden = agent(1, "codex");
    hidden.focus.is_suppressed = true;
    let mut held = agent(2, "codex");
    held.process.is_held = true;
    let mut remote = agent(3, "codex");
    remote.process.host = Some("builder".into());
    let state = watched(vec![hidden, held, remote, agent(4, "samplebot")]);
    let mut usage = Usage::default();
    assert!(usage.request(&state, Instant::now()).unwrap().is_empty());
    assert_eq!(usage.by_pane(&state), Default::default());
}

#[test]
fn late_and_repeated_answers_cannot_restore_a_remote_pane_or_change_the_quota() {
    let mut state = watched(vec![agent(1, "codex"), agent(2, "claude")]);
    let now = Instant::now();
    let mut usage = Usage::default();
    let ids = asked(usage.request(&state, now).unwrap());
    let used = |used| response(weekly("ok", None, "Weekly limit", used));
    usage.finish("agent-service:usage:999", used(1.0), now);
    usage.finish(&ids["codex"], used(30.0), now);
    usage.finish(&ids["codex"], used(90.0), now);

    let mut remote = agent(2, "claude");
    remote.process.host = Some("builder".into());
    settle(&mut state, vec![agent(1, "codex"), remote]);
    usage.finish(&ids["claude"], used(10.0), now);
    assert_eq!(
        usage.by_pane(&state),
        (
            BTreeMap::from([(1, Some(70))]),
            BTreeMap::from([(1, false)])
        )
    );
}

#[test]
fn recovery_with_the_same_percentage_republishes_the_counts() {
    let mut state = watched(vec![agent(1, "codex")]);
    let mut usage = Usage::default();
    let mut now = Instant::now();
    publish(&mut state);
    let good = || response(weekly("ok", None, "Weekly limit", 27.2));
    for (result, stale) in [
        (good(), false),
        (Err("unavailable".into()), true),
        (good(), false),
    ] {
        let mut commands = Vec::new();
        usage
            .dispatch(&state, now, |cmd| {
                commands.push(cmd);
                result
                    .as_ref()
                    .map(|_| crate::TypedReply::Unit(()))
                    .map_err(Clone::clone)
            })
            .unwrap();
        assert_eq!(commands.len(), 1);
        let ids = asked(commands);
        if result.is_ok() {
            usage.finish(&ids["codex"], result, now);
        }
        assert!(usage
            .request(&state, now + INTERVAL - Duration::from_millis(1))
            .unwrap()
            .is_empty());
        let (weekly_remaining_by_pane, weekly_stale_by_pane) = usage.by_pane(&state);
        let enrichment = Enrichment {
            weekly_remaining_by_pane,
            weekly_stale_by_pane,
            ..Default::default()
        };
        let messages = state.publish(enrichment, false, None).unwrap();
        let counts = payload(&messages, AGENT_COUNTS);
        assert_eq!(counts["weekly_remaining_by_pane"], json!({"1": 72}));
        assert_eq!(counts["weekly_stale_by_pane"], json!({"1": stale}));
        now += INTERVAL;
    }
}
