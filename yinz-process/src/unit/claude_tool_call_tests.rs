use super::*;
use crate::hook_fixtures::{flat_hook, with_fields};
use serde_json::json;
use std::cell::Cell;
use std::fs::File;
use yinz_types::agent::AgentHook;

const PROCESS: (u32, u64) = (123, 456);
const PANE: &str = "0123456789ab";
const RECORDED_MS: u64 = 1_000;

fn before(path: &Path, id: &str, input: Value) -> AgentHook {
    flat_hook(json!({
        "hook_event_name": "PreToolUse",
        "session_id": "conversation",
        "transcript_path": path.to_str().unwrap(),
        "tool_name": "Bash",
        "tool_use_id": id,
        "tool_input": input,
    }))
}

fn permission(before: &AgentHook, input: &Value) -> AgentHook {
    with_fields(
        before,
        json!({
            "hook_event_name": "PermissionRequest",
            "tool_use_id": null,
            "tool_input": input.clone(),
        }),
    )
}

fn write_call(path: &Path, id: &str, input: &Value) {
    let row = json!({
        "sessionId":"conversation", "type":"assistant", "message":{"content":[
            {"type":"tool_use", "name":"Bash", "id":id, "input":input}
        ]}
    });
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{row}").unwrap();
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
        RECORDED_MS,
        || Some(PROCESS),
        || Ok(RECORDED_MS + 100),
    )
    .unwrap();
    let scope = scope(PROCESS, PANE, &before, &file.metadata().unwrap()).unwrap();
    let ScopedCall::Unique(call) = scoped(dir.path(), RECORDED_MS, scope) else {
        panic!("expected the recorded call");
    };
    assert_eq!(call.input, input_digest(&input));
    assert_eq!(call.recorded_ms, RECORDED_MS);
    assert!(!std::fs::read_to_string(dir.path().join(FILE))
        .unwrap()
        .contains("private-fixture"));
    let fresh_until = RECORDED_MS + DISCOVERY_AGE_MS;
    assert!(matches!(
        scoped(dir.path(), fresh_until - 1, scope),
        ScopedCall::Unique(_)
    ));
    assert!(matches!(
        scoped(dir.path(), fresh_until, scope),
        ScopedCall::Absent
    ));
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
        let explicit = with_fields(
            &exact,
            json!({
                "tool_use_id": before.tool_use_id().map(str::to_owned),
            }),
        );
        let now = Cell::new(RECORDED_MS);
        let clock = || Ok(now.get());
        let record = |pane, hook: &AgentHook| {
            observe_with_clock(dir.path(), pane, hook, now.get(), || Some(PROCESS), clock).unwrap();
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
            &with_fields(
                &before,
                json!({
                    "hook_event_name": terminal_event,
                    "tool_use_id": id,
                }),
            ),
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
    let record = |pane, hook: &AgentHook| {
        observe_with_clock(dir.path(), pane, hook, RECORDED_MS, || Some(PROCESS), clock).unwrap();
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
    assert_eq!(current(), None);
    let denial = with_fields(
        &denied,
        json!({
            "hook_event_name": "PermissionDenied",
            "tool_name": null,
            "tool_input": null,
        }),
    );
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
            &with_fields(
                &denial,
                json!({
                    "tool_use_id": id,
                }),
            ),
        );
        assert_eq!(std::fs::read(&cache).unwrap(), snapshot);
    }
    record(PANE, &denial);

    assert_eq!(current(), Some(true));
    let metadata = std::fs::metadata(&path).unwrap();
    let other_scope = scope(PROCESS, other_pane, &denial, &metadata).unwrap();
    assert_eq!(
        by_id(dir.path(), RECORDED_MS, other_scope, "Bash", "denied", None)
            .unwrap()
            .id,
        "denied"
    );
}

#[test]
fn claude_permission_idless_input_match_cannot_override_ambiguous_hooks() {
    let matching = json!({"command":"printf matching"});
    let original = json!({"command":"printf original"});
    for competitor_at_open in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        write_call(&path, "matching", &matching);
        write_call(&path, "rewritten", &original);
        let matching_call = before(&path, "matching", matching.clone());
        let rewritten_call = before(&path, "rewritten", original.clone());
        let hook = permission(&rewritten_call, &matching);
        let clock = || Ok(RECORDED_MS);
        let record = |hook: &AgentHook| {
            observe_with_clock(dir.path(), PANE, hook, RECORDED_MS, || Some(PROCESS), clock)
                .unwrap();
        };
        record(&matching_call);
        if competitor_at_open {
            record(&rewritten_call);
        }
        let open = || {
            question::Request::open(&hook, "Bash", &matching)
                .unwrap()
                .with_evidence(dir.path(), PANE, PROCESS, &hook, &clock)
        };
        let mut request = open();
        if !competitor_at_open {
            record(&rewritten_call);
        }
        assert_eq!(request.current(), None);
        assert_eq!(request.recorded_ms(), None);

        let mut opened_ambiguous = open();
        record(&with_fields(
            &rewritten_call,
            json!({
                "hook_event_name": "PostToolUse",
            }),
        ));
        assert_eq!(opened_ambiguous.current(), None);
        assert_eq!(opened_ambiguous.recorded_ms(), None);
    }
}

#[test]
fn claude_permission_cache_and_clock_failures_are_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let input = json!({"command":"printf original"});
    write_call(&path, "call", &input);
    let hook = permission(&before(&path, "call", input.clone()), &input);
    let clock_failed = Cell::new(false);
    let clock = || {
        ensure!(!clock_failed.get(), "test clock failure");
        Ok(RECORDED_MS)
    };
    let open = || {
        question::Request::open(&hook, "Bash", &input)
            .unwrap()
            .with_evidence(dir.path(), PANE, PROCESS, &hook, &clock)
    };
    assert_eq!(open().current(), Some(true));
    let mut bad_clock_at_bind = open();
    clock_failed.set(true);
    let mut bad_clock_at_open = open();
    assert_eq!(bad_clock_at_bind.current(), None);
    clock_failed.set(false);
    assert_eq!(bad_clock_at_open.current(), None);

    let mut bad_cache_at_bind = open();
    let cache = dir.path().join(FILE);
    std::fs::write(&cache, b"invalid snapshot").unwrap();
    let mut bad_cache_at_open = open();
    assert_eq!(bad_cache_at_bind.current(), None);
    std::fs::remove_file(cache).unwrap();
    assert_eq!(bad_cache_at_open.current(), None);
}

#[test]
fn claude_permission_overflow_fences_discovery_and_rewritten_liveness_by_scope() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let input = json!({"command":"printf original"});
    let revised = json!({"command":"printf revised"});
    write_call(&path, "call", &input);
    let original = before(&path, "call", input.clone());
    let competitor = before(&path, "competing", revised.clone());
    let rewritten = permission(&original, &revised);
    let exact = permission(&original, &input);
    let explicit = with_fields(
        &exact,
        json!({
            "tool_use_id": original.tool_use_id().map(str::to_owned),
        }),
    );
    let now = Cell::new(RECORDED_MS);
    let clock = || Ok(now.get());
    let record = |pane: &str, hook: &AgentHook| {
        observe_with_clock(dir.path(), pane, hook, now.get(), || Some(PROCESS), clock).unwrap();
    };
    let open = |pane, hook, input| {
        question::Request::open(hook, "Bash", input)
            .unwrap()
            .with_evidence(dir.path(), pane, PROCESS, hook, &clock)
    };
    let other_pane = "ba9876543210";
    record(PANE, &original);
    record(other_pane, &original);
    for i in 2..CALL_LIMIT {
        record(&format!("other-pane-{i}"), &original);
    }
    assert_eq!(read(dir.path(), now.get()).unwrap().calls.len(), CALL_LIMIT);

    record(PANE, &original);
    let mut bound = open(PANE, &rewritten, &revised);
    assert_eq!(
        bound.current(),
        Some(true),
        "duplicate must not fence the scope"
    );
    let mut open_exact = open(PANE, &exact, &input);

    now.set(RECORDED_MS + 1);
    record(PANE, &competitor);
    assert_eq!(bound.current(), None);
    assert_eq!(open_exact.current(), None);
    assert_eq!(open_exact.recorded_ms(), None);
    assert_eq!(open(PANE, &exact, &input).current(), None);
    assert_eq!(open(PANE, &rewritten, &revised).current(), None);
    assert_eq!(open(other_pane, &rewritten, &revised).current(), Some(true));
    let mut direct = open(PANE, &explicit, &input);
    assert_eq!(direct.current(), Some(true));
    assert_eq!(direct.recorded_ms(), Some(RECORDED_MS));

    now.set(RECORDED_MS + 2);
    record(PANE, &competitor);
    record(
        PANE,
        &with_fields(
            &competitor,
            json!({
                "hook_event_name": "PostToolUse",
            }),
        ),
    );
    now.set(RECORDED_MS + RETENTION_AGE_MS + 1);
    assert_eq!(open(PANE, &exact, &input).current(), None);
    now.set(now.get() + 1);
    let mut expired = open(PANE, &exact, &input);
    assert_eq!(expired.current(), Some(true));
    assert_eq!(expired.recorded_ms(), None);
}

#[test]
fn claude_permission_scoped_fence_limit_uses_a_bounded_global_fence() {
    let dir = tempfile::tempdir().unwrap();
    let mut snapshot = Snapshot::default();
    let dropped_scope = |index| input_digest(&json!({"index":index}));
    for i in 0..CALL_LIMIT {
        snapshot.record_drop(dropped_scope(i), RECORDED_MS);
    }
    assert_eq!(snapshot.fences.len(), CALL_LIMIT);
    assert!(snapshot.global_fence_ms.is_none());
    let overflow_ms = RECORDED_MS + 1;
    snapshot.record_drop(dropped_scope(CALL_LIMIT), overflow_ms);
    assert!(snapshot.fences.is_empty());
    let recent = dropped_scope(CALL_LIMIT + 1);
    snapshot.record_drop(recent, overflow_ms + 1);
    let file = File::create(dir.path().join(FILE)).unwrap();
    serde_json::to_writer(file, &snapshot).unwrap();
    let unaffected = dropped_scope(CALL_LIMIT + 2);
    let expires = overflow_ms + RETENTION_AGE_MS;
    assert!(matches!(
        scoped(dir.path(), expires - 1, unaffected),
        ScopedCall::Ambiguous
    ));
    assert!(matches!(
        scoped(dir.path(), expires, unaffected),
        ScopedCall::Absent
    ));
    assert!(matches!(
        scoped(dir.path(), expires, recent),
        ScopedCall::Ambiguous
    ));
}

#[test]
fn claude_permission_reads_legacy_call_array_without_fences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let input = json!({"command":"printf original"});
    write_call(&path, "call", &input);
    let original = before(&path, "call", input.clone());
    let clock = || Ok(RECORDED_MS);
    let record = |pane| {
        observe_with_clock(
            dir.path(),
            pane,
            &original,
            RECORDED_MS,
            || Some(PROCESS),
            clock,
        )
        .unwrap();
    };
    record(PANE);
    let snapshot = read(dir.path(), RECORDED_MS).unwrap();
    let cache = File::create(dir.path().join(FILE)).unwrap();
    serde_json::to_writer(cache, &snapshot.calls).unwrap();

    let hook = permission(&original, &input);
    let open = || {
        question::Request::open(&hook, "Bash", &input)
            .unwrap()
            .with_evidence(dir.path(), PANE, PROCESS, &hook, &clock)
    };
    let mut legacy = open();
    assert_eq!(legacy.current(), Some(true));
    assert_eq!(legacy.recorded_ms(), Some(RECORDED_MS));
    record("ba9876543210");
    let updated = read(dir.path(), RECORDED_MS).unwrap();
    assert_eq!(updated.calls.len(), 2);
    assert!(updated.fences.is_empty());
    assert!(updated.global_fence_ms.is_none());
}
