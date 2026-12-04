use super::*;
use serde_json::json;
use std::cell::Cell;
use std::fs::File;

const PROCESS: (u32, u64) = (123, 456);
const PANE: &str = "0123456789ab";
const RECORDED_MS: u64 = 1_000;

fn before(path: &Path, id: &str, input: Value) -> HookEvent {
    HookEvent {
        hook_event_name: "PreToolUse".into(),
        session_id: "conversation".into(),
        transcript_path: Some(path.to_str().unwrap().into()),
        tool_name: Some("Bash".into()),
        tool_use_id: Some(id.into()),
        tool_input: Some(input),
        ..Default::default()
    }
}

fn permission(before: &HookEvent, input: &Value) -> HookEvent {
    HookEvent {
        hook_event_name: "PermissionRequest".into(),
        tool_use_id: None,
        tool_input: Some(input.clone()),
        ..before.clone()
    }
}

fn write_call(path: &Path, id: &str, input: &Value) {
    let row = json!({
        "sessionId":"conversation", "type":"assistant", "message":{"content":[
            {"type":"tool_use", "name":"Bash", "id":id, "input":input}
        ]}
    });
    std::fs::write(path, format!("{row}\n")).unwrap();
}

#[test]
fn claude_permission_evidence_expires_and_keeps_only_the_input_digest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let file = File::create(&path).unwrap();
    let input = json!({"command":"printf private-fixture"});
    let before = before(&path, "call", input.clone());
    observe_with_clock(
        dir.path(),
        PANE,
        &before,
        || Some(PROCESS),
        || Ok(RECORDED_MS),
    )
    .unwrap();
    let scope = scope(PROCESS, PANE, &before, &file.metadata().unwrap()).unwrap();
    let call = unique(dir.path(), RECORDED_MS, scope, "Bash").unwrap();
    assert_eq!(call.input, input_digest(&input));
    assert!(!std::fs::read_to_string(dir.path().join(FILE))
        .unwrap()
        .contains("private-fixture"));
    let fresh_until = RECORDED_MS + DISCOVERY_AGE_MS;
    assert!(unique(dir.path(), fresh_until - 1, scope, "Bash").is_some());
    assert!(unique(dir.path(), fresh_until, scope, "Bash").is_none());
    let retained_until = RECORDED_MS + RETENTION_AGE_MS;
    assert!(bound_is_live(dir.path(), retained_until - 1, &call));
    assert!(!bound_is_live(dir.path(), retained_until, &call));
}

#[test]
fn claude_permission_bound_rewrite_outlives_discovery() {
    let input = json!({"command":"printf original"});
    let revised = json!({"command":"printf revised"});
    for terminal_event in ["PostToolUseFailure", "PreToolUse"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        write_call(&path, "call", &input);
        let before = before(&path, "call", input.clone());
        let hook = permission(&before, &revised);
        let exact = permission(&before, &input);
        let explicit = HookEvent {
            tool_use_id: before.tool_use_id.clone(),
            ..exact.clone()
        };
        let now = Cell::new(RECORDED_MS);
        let clock = || Ok(now.get());
        let record = |pane, hook: &HookEvent| {
            observe_with_clock(dir.path(), pane, hook, || Some(PROCESS), clock).unwrap();
        };
        record(PANE, &before);
        let open = |hook, input| {
            question::Request::open(hook, "Bash", input)
                .unwrap()
                .with_evidence(dir.path(), PANE, PROCESS, hook, &clock)
        };
        let mut bound = open(&hook, &revised);
        assert_eq!(bound.current(), Some(true));
        assert_eq!(bound.recorded_ms(), Some(RECORDED_MS));
        let mut ordinary = open(&exact, &input);

        now.set(RECORDED_MS + DISCOVERY_AGE_MS + 1);
        record("ba9876543210", &before);
        assert_eq!(bound.current(), Some(true));
        assert_eq!(open(&hook, &revised).current(), Some(false));
        assert_eq!(ordinary.current(), Some(true));
        assert_eq!(ordinary.recorded_ms(), None);
        assert_eq!(open(&explicit, &input).recorded_ms(), None);

        let id = if terminal_event == "PreToolUse" {
            "competing"
        } else {
            "call"
        };
        record(
            PANE,
            &HookEvent {
                hook_event_name: terminal_event.into(),
                tool_use_id: Some(id.into()),
                ..before
            },
        );
        assert_eq!(bound.current(), None, "retire on {terminal_event}");
    }
}

#[test]
fn claude_permission_denial_clears_only_the_identified_call_and_unblocks_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let input = json!({"command":"printf original"});
    let revised = json!({"command":"printf revised"});
    write_call(&path, "pending", &input);
    let denied = before(&path, "denied", input.clone());
    let pending = before(&path, "pending", input);
    let clock = || Ok(RECORDED_MS);
    let record = |pane, hook: &HookEvent| {
        observe_with_clock(dir.path(), pane, hook, || Some(PROCESS), clock).unwrap();
    };
    let other_pane = "ba9876543210";
    record(PANE, &denied);
    record(PANE, &pending);
    record(other_pane, &denied);

    let hook = permission(&pending, &revised);
    let current = || {
        question::Request::open(&hook, "Bash", &revised)
            .unwrap()
            .with_evidence(dir.path(), PANE, PROCESS, &hook, &clock)
            .current()
    };
    assert_eq!(current(), Some(false));
    let denial = HookEvent {
        hook_event_name: "PermissionDenied".into(),
        tool_name: None,
        tool_input: None,
        ..denied
    };
    let cache = dir.path().join(FILE);
    let snapshot = std::fs::read(&cache).unwrap();
    for id in [
        None,
        Some(String::new()),
        Some(" ".into()),
        Some("x".repeat(METADATA_LIMIT + 1)),
    ] {
        record(
            PANE,
            &HookEvent {
                tool_use_id: id,
                ..denial.clone()
            },
        );
        assert_eq!(std::fs::read(&cache).unwrap(), snapshot);
    }
    record(PANE, &denial);

    assert_eq!(current(), Some(true));
    let metadata = std::fs::metadata(&path).unwrap();
    let other_scope = scope(PROCESS, other_pane, &denial, &metadata).unwrap();
    assert_eq!(
        unique(dir.path(), RECORDED_MS, other_scope, "Bash")
            .unwrap()
            .id,
        "denied"
    );
}
