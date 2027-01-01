use super::*;
use crate::claude_notifications::{Launch, Source, TaskKind};
use crate::claude_permissions::Status;
use crate::composer::ComposerState;
use crate::hook_wire::{flat::FlatHook, HookEvent};
use crate::tool_capture::Payload;
use crate::HOOK_BROADCAST_MAX_BYTES;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;

/// One entry of `hook_corpus.json`: flat hook JSON copied from the existing hook tests.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    name: String,
    provider: String,
    /// `event`, or the special case it stands for: `unfamiliar`, `minimal`, `alias`, …
    kind: String,
    /// The test or source the flat JSON was collected from.
    origin: String,
    flat: Value,
    /// The canonical output of a fixture whose input spelling is lossy by design.
    #[serde(default)]
    expect: Option<Value>,
    /// `HookEvent` rejects this input.
    #[serde(default)]
    reject: bool,
    /// `flat` is exactly what `serde_json::to_value(HookEvent)` writes.
    #[serde(default)]
    hookevent_shape: bool,
}

impl Fixture {
    fn object(&self) -> Map<String, Value> {
        self.flat
            .as_object()
            .cloned()
            .unwrap_or_else(|| panic!("{} is not an object", self.name))
    }
}

fn corpus() -> Vec<Fixture> {
    serde_json::from_str(include_str!("hook_corpus.json")).expect("the corpus parses")
}

fn accepted() -> impl Iterator<Item = Fixture> {
    corpus().into_iter().filter(|fixture| !fixture.reject)
}

fn model(flat: &Value) -> AgentHook {
    AgentHook::try_from(flat.clone()).unwrap_or_else(|error| panic!("{flat}: {error}"))
}

fn round_trip(flat: &Value) -> Value {
    Value::Object(model(flat).to_flat())
}

fn hookevent(flat: &Value) -> HookEvent {
    serde_json::from_value(flat.clone()).unwrap_or_else(|error| panic!("{flat}: {error}"))
}

fn fixture(name: &str) -> Fixture {
    corpus()
        .into_iter()
        .find(|fixture| fixture.name == name)
        .unwrap_or_else(|| panic!("no fixture {name}"))
}

#[test]
fn corpus_round_trips_flat_to_model_to_flat() {
    for fixture in accepted() {
        let expected = fixture.expect.as_ref().unwrap_or(&fixture.flat);
        assert_eq!(&round_trip(&fixture.flat), expected, "{}", fixture.name);
        // Only an alias spelling may change what comes out.
        assert_eq!(
            fixture.expect.is_some(),
            fixture.kind == "alias",
            "{}",
            fixture.name
        );
        if let Some(expect) = &fixture.expect {
            assert_ne!(expect, &fixture.flat, "{}", fixture.name);
            assert_eq!(&round_trip(expect), expect, "{}", fixture.name);
        }
    }
}

/// The shape `HookEvent` writes, with `session_id: ""` and explicit nulls, reaches `raw` from
/// the agy translations and from every pruned broadcast.
#[test]
fn hookevent_serialized_shape_round_trips() {
    for fixture in accepted() {
        let shaped = serde_json::to_value(hookevent(&fixture.flat)).unwrap();
        assert_eq!(round_trip(&shaped), shaped, "{}", fixture.name);
        if fixture.hookevent_shape {
            assert_eq!(
                shaped, fixture.flat,
                "{} is not HookEvent's shape",
                fixture.name
            );
        }
    }
}

/// At the level of a parsed JSON object. See `a_repeated_key_is_merged_before_the_model_sees_it`
/// for hook text.
#[test]
fn model_accepts_exactly_what_hookevent_accepts() {
    for fixture in corpus() {
        let model = AgentHook::from_flat(fixture.object());
        let hook = serde_json::from_value::<HookEvent>(fixture.flat.clone());
        assert_eq!(model.is_ok(), hook.is_ok(), "{}: {model:?}", fixture.name);
        assert_eq!(model.is_err(), fixture.reject, "{}", fixture.name);
    }
    assert_eq!(
        AgentHook::try_from(json!(["Stop", {}])),
        Err(HookModelError::NotAnObject)
    );
}

#[test]
fn the_conversion_does_not_change_what_hookevent_reads() {
    for fixture in accepted() {
        let converted = round_trip(&fixture.flat);
        let original = hookevent(&fixture.flat);
        let read = hookevent(&converted);
        assert_eq!(read, original, "{}", fixture.name);
        assert_eq!(read.pruned(), original.pruned(), "{}", fixture.name);
        let (_, bytes) = read.broadcast(converted.to_string());
        assert_eq!(
            serde_json::from_str::<Value>(&bytes).unwrap(),
            converted,
            "{}",
            fixture.name
        );

        // Over the cap, the broadcast is re-serialized from a prune, with `prompt_sha256`
        // taken of the whole prompt: both see the same text either way.
        let mut oversize = fixture.object();
        oversize.insert(
            "prompt".to_owned(),
            Value::String("雪".repeat(HOOK_BROADCAST_MAX_BYTES / 2)),
        );
        let oversize = Value::Object(oversize);
        let converted = round_trip(&oversize);
        let (_, from_original) = hookevent(&oversize).broadcast(oversize.to_string());
        let (_, from_converted) = hookevent(&converted).broadcast(converted.to_string());
        assert!(from_original.len() <= HOOK_BROADCAST_MAX_BYTES);
        assert_eq!(from_converted, from_original, "{}", fixture.name);
    }
}

#[test]
fn structured_or_invalid_settings_do_not_discard_a_hook_or_become_display_text() {
    let flat = json!({"hook_event_name":"SessionStart","model":{"id":"m"},"effort":"line\nbreak"});
    assert_eq!(round_trip(&flat), flat);
    let hook = AgentHook::from_json(&flat.to_string()).unwrap();
    assert!(hook.settings().is_empty());
}

/// Built as a struct literal with no base, so a field added to `HookEvent` stops this from
/// compiling until it is given a value here and an owner in the model.
#[test]
fn every_hookevent_key_has_exactly_one_owner() {
    let every_field = HookEvent {
        model: Some("opus".into()),
        effort: Some("high".into()),
        hook_event_name: "Stop".into(),
        session_id: "session".into(),
        turn_id: Some("turn".into()),
        prompt_id: Some("prompt".into()),
        transcript_path: Some("/tmp/t.jsonl".into()),
        claude_turn_complete: Some(true),
        claude_answered: Some(true),
        claude_interrupted: Some(false),
        claude_recovered_after: Some("previous".into()),
        claude_background: Some(true),
        claude_notifications: Some(Default::default()),
        claude_permission: Some(PermissionSample {
            source: Source { pid: 1, started: 2 },
            updated_ms: 3,
            observed_ms: 4,
            status: Status::Active,
        }),
        agy_turn_complete: Some(true),
        agy_hooks_ready: Some(true),
        prompt_sha256: Some("sha".into()),
        codex_hooks_ready: Some(true),
        muse_hooks_ready: Some(true),
        source: Some("startup".into()),
        cwd: Some("/work".into()),
        notification_type: Some("idle_prompt".into()),
        pi_dialog_kind: Some("select".into()),
        tool_use_id: Some("tool".into()),
        tool_name: Some("Bash".into()),
        tool_input: Some(json!({"command": "ls"})),
        tool_response: Some(json!("listing")),
        error: Some(json!("failure")),
        is_interrupt: Some(false),
        is_error: Some(true),
        duration_ms: Some(5),
        parent_tool_use_id: Some("parent".into()),
        tool_capture: Some(ToolCapture {
            name: "Bash".into(),
            call_id: Some("tool".into()),
            turn_id: None,
            worker_id: None,
            parent_call_id: None,
            source_event: "PostToolUse".into(),
            status: "succeeded".into(),
            arguments: Some(Payload {
                text: "ls".into(),
                format: "text".into(),
                original_bytes: 2,
                redacted: false,
                truncated: false,
                attachments_omitted: false,
            }),
            output: None,
            error: None,
            duration_ms: Some(5),
            output_unavailable: false,
            metadata_truncated: false,
            metadata_redacted: false,
            identity: None,
            payload_omitted: false,
        }),
        archive_only: true,
        background_work: Some(BackgroundReport::Running {
            task_ids: vec!["task".into()],
        }),
        session_usage: crate::SessionUsage::parse(r#"{"total_tokens":5}"#),
        composer: Some(ComposerReport {
            state: ComposerState::Empty,
            marker: Some("yz0123abcd".into()),
        }),
        last_assistant_message: Some("done".into()),
        message: Some("note".into()),
        permission_mode: Some("default".into()),
        approvals_reviewer: Some("user".into()),
        prompt: Some("do it".into()),
        agent_id: Some("worker".into()),
        agent_type: Some("general-purpose".into()),
        message_id: Some("message".into()),
        message_created_at_ms: Some(5),
        message_sha256: Some("digest".into()),
        index: Some(1),
        final_batch: Some(true),
        delta: Some("chunk".into()),
        message_incomplete: true,
        assistant_messages: vec![CapturedMessage::default()],
        messages_omitted: true,
    };
    let Value::Object(flat) = serde_json::to_value(&every_field).unwrap() else {
        panic!("a hook serializes as an object")
    };
    // Every field is set to a value its skip_serializing_if keeps.
    assert_eq!(flat.len(), 53);
    let hook = AgentHook::from_flat(flat.clone()).unwrap();
    assert!(hook.unrecognised.is_empty(), "{:?}", hook.unrecognised);

    let section = |write: &dyn Fn(&mut Map<String, Value>)| {
        let mut keys = Map::new();
        write(&mut keys);
        keys.keys().cloned().collect::<BTreeSet<_>>()
    };
    let tool = hook.tool.as_ref().unwrap();
    let prompt = hook.prompt.as_ref().unwrap();
    let message = hook.message.as_ref().unwrap();
    let notification = hook.notification.as_ref().unwrap();
    let evidence = &hook.evidence;
    let (claude, agy) = (
        evidence.claude.as_ref().unwrap(),
        evidence.agy.as_ref().unwrap(),
    );
    let (codex, muse) = (
        evidence.codex.as_ref().unwrap(),
        evidence.muse.as_ref().unwrap(),
    );
    let owners = [
        section(&|keys| hook.envelope.write(keys)),
        section(&|keys| tool.write(keys)),
        section(&|keys| prompt.write(keys)),
        section(&|keys| message.write(keys)),
        section(&|keys| notification.write(keys)),
        section(&|keys| claude.write(keys)),
        section(&|keys| agy.write(keys)),
        section(&|keys| codex.write(keys)),
        section(&|keys| muse.write(keys)),
    ];
    for key in flat.keys() {
        let count = owners.iter().filter(|owner| owner.contains(key)).count();
        assert_eq!(count, 1, "{key} has {count} owners");
    }
    let owned: BTreeSet<_> = owners.into_iter().flatten().collect();
    assert_eq!(owned, flat.keys().cloned().collect());
    assert_eq!(Value::Object(hook.to_flat()), Value::Object(flat));
}

#[test]
fn an_unfamiliar_hook_keeps_every_field() {
    let fixture = fixture("unfamiliar-event");
    let hook = model(&fixture.flat);
    assert_eq!(hook.envelope.hook_event_name, "SomethingNewInAYearsTime");
    assert_eq!(hook.envelope.session_id.as_deref(), Some("s1"));
    // A known key stays typed under an unfamiliar name.
    assert_eq!(
        hook.tool
            .as_ref()
            .unwrap()
            .tool_name
            .get()
            .map(String::as_str),
        Some("Calendar")
    );
    let unrecognised: Vec<_> = hook.unrecognised.keys().map(String::as_str).collect();
    assert_eq!(unrecognised, ["attendees", "nested", "odd_null"]);
    assert_eq!(hook.unrecognised["odd_null"], Value::Null);
    assert_eq!(round_trip(&fixture.flat), fixture.flat);
}

#[test]
fn an_event_with_only_its_name() {
    let flat = json!({"hook_event_name": "Stop"});
    let hook = model(&flat);
    assert_eq!(
        hook,
        AgentHook {
            envelope: HookEnvelope {
                hook_event_name: "Stop".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    );
    assert_eq!(round_trip(&flat), flat);
    // Unlike HookEvent's own serialization, which writes `session_id` and eleven nulls.
    assert_ne!(serde_json::to_value(hookevent(&flat)).unwrap(), flat);
}

#[test]
fn tool_call_id_in_tool_use_id_out() {
    let flat = json!({"hook_event_name": "PreToolUse", "tool_call_id": "tool-2"});
    let hook = model(&flat);
    assert_eq!(
        hook.tool.as_ref().unwrap().tool_use_id,
        HookField::Set("tool-2".into())
    );
    let out = Value::Object(hook.to_flat());
    assert_eq!(
        out,
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "tool-2"})
    );
    assert_eq!(hookevent(&out), hookevent(&flat));
}

#[test]
fn is_error_alias_in_is_error_out() {
    let flat = json!({"hook_event_name": "PostToolUse", "isError": true});
    let hook = model(&flat);
    assert_eq!(hook.tool.as_ref().unwrap().is_error, HookField::Set(true));
    let out = Value::Object(hook.to_flat());
    assert_eq!(
        out,
        json!({"hook_event_name": "PostToolUse", "is_error": true})
    );
    assert_eq!(hookevent(&out), hookevent(&flat));
}

#[test]
fn both_alias_spellings_are_rejected() {
    let both = |flat: Value| AgentHook::try_from(flat).unwrap_err();
    assert_eq!(
        both(json!({"hook_event_name": "PreToolUse", "tool_use_id": "a", "tool_call_id": "b"})),
        HookModelError::Duplicate {
            field: "tool_use_id",
            alias: "tool_call_id"
        }
    );
    assert_eq!(
        both(json!({"hook_event_name": "PostToolUse", "is_error": null, "isError": true})),
        HookModelError::Duplicate {
            field: "is_error",
            alias: "isError"
        }
    );
}

#[test]
fn each_providers_evidence_round_trips_under_its_yinz_name() {
    let notifications = json!({"launches": [
        {"task": "task", "tool": "tool", "prompt": "prompt", "kind": "Bash"}
    ]});
    let permission = json!({
        "source": {"pid": 1, "started": 2}, "updated_ms": 3, "observed_ms": 4, "status": "Inactive"
    });
    let flat = json!({
        "hook_event_name": "Stop",
        "_yinz_claude_turn_complete": true,
        "_yinz_claude_answered": false,
        "_yinz_claude_interrupted": null,
        "_yinz_claude_recovered_after": "previous",
        "_yinz_claude_background": true,
        "_yinz_claude_notifications": notifications,
        "_yinz_claude_permission": permission,
        "_yinz_agy_turn_complete": true,
        "_yinz_agy_hooks_ready": true,
        "_yinz_codex_hooks_ready": false,
        "_yinz_muse_hooks_ready": true,
    });
    let hook = model(&flat);
    assert!(hook.unrecognised.is_empty());
    let claude = hook.evidence.claude.as_ref().unwrap();
    assert_eq!(claude.turn_complete, HookField::Set(true));
    assert_eq!(claude.answered, HookField::Set(false));
    assert_eq!(claude.interrupted, HookField::Null);
    assert_eq!(claude.recovered_after, HookField::Set("previous".into()));
    assert_eq!(claude.background, HookField::Set(true));
    assert_eq!(
        claude.notifications.get().unwrap().parsed().launches,
        [Launch {
            task: "task".into(),
            tool: "tool".into(),
            prompt: "prompt".into(),
            kind: TaskKind::Bash,
        }]
    );
    assert_eq!(
        claude.permission.get().unwrap().parsed().status,
        Status::Inactive
    );
    let agy = hook.evidence.agy.as_ref().unwrap();
    assert_eq!(agy.turn_complete, HookField::Set(true));
    assert_eq!(agy.hooks_ready, HookField::Set(true));
    let codex = hook.evidence.codex.as_ref().unwrap();
    assert_eq!(codex.hooks_ready, HookField::Set(false));
    let muse = hook.evidence.muse.as_ref().unwrap();
    assert_eq!(muse.hooks_ready, HookField::Set(true));
    assert_eq!(round_trip(&flat), flat);

    // One provider's evidence opens its section alone.
    for key in [
        "_yinz_agy_turn_complete",
        "_yinz_agy_hooks_ready",
        "_yinz_codex_hooks_ready",
        "_yinz_muse_hooks_ready",
    ] {
        let single = json!({"hook_event_name": "SessionStart", key: true});
        let evidence = model(&single).evidence;
        let open = [
            evidence.claude.is_some(),
            evidence.agy.is_some(),
            evidence.codex.is_some(),
            evidence.muse.is_some(),
        ];
        assert_eq!(open.iter().filter(|open| **open).count(), 1, "{key}");
        assert_eq!(round_trip(&single), single);
    }
}

#[test]
fn a_streaming_delta_with_final() {
    let flat = json!({
        "hook_event_name": "MessageDisplay", "session_id": "session", "turn_id": "turn",
        "message_id": "message", "index": 2, "final": true, "delta": "chunk",
    });
    let hook = model(&flat);
    let message = hook.message.as_ref().unwrap();
    assert_eq!(message.final_batch, HookField::Set(true));
    assert_eq!(message.index, HookField::Set(2));
    assert_eq!(message.delta, HookField::Set("chunk".into()));
    assert_eq!(message.message_incomplete, None);
    let out = hook.to_flat();
    assert_eq!(out.get("final"), Some(&Value::Bool(true)));
    assert!(!out.contains_key("final_batch"));
    assert_eq!(Value::Object(out), flat);
}

#[test]
fn absent_null_and_value_stay_distinct() {
    let absent = json!({"hook_event_name": "Stop"});
    let null = json!({"hook_event_name": "Stop", "cwd": null, "tool_name": null});
    let value = json!({"hook_event_name": "Stop", "cwd": "/work", "tool_name": "Bash"});
    let (a, n, v) = (model(&absent), model(&null), model(&value));
    assert_eq!(a.envelope.cwd, HookField::Absent);
    assert_eq!(n.envelope.cwd, HookField::Null);
    assert_eq!(v.envelope.cwd, HookField::Set("/work".into()));
    // Absent and null read alike, as on HookEvent.
    assert_eq!(a.envelope.cwd.get(), None);
    assert_eq!(n.envelope.cwd.get(), None);
    // A section with only a null in it is still present.
    assert!(a.tool.is_none());
    assert_eq!(n.tool.as_ref().unwrap().tool_name, HookField::Null);
    for flat in [absent, null, value] {
        assert_eq!(round_trip(&flat), flat);
    }

    // An explicit false or [] on a defaulted field is present, not absent.
    let defaults = fixture("explicit-defaults");
    let hook = model(&defaults.flat);
    assert_eq!(hook.envelope.archive_only, Some(false));
    let message = hook.message.as_ref().unwrap();
    assert_eq!(message.message_incomplete, Some(false));
    assert_eq!(message.messages_omitted, Some(false));
    assert!(message
        .assistant_messages
        .as_ref()
        .unwrap()
        .parsed()
        .is_empty());
    assert_eq!(round_trip(&defaults.flat), defaults.flat);
}

#[test]
fn cross_family_fields_on_a_known_event_survive() {
    let fixture = fixture("cross-family-on-stop");
    let hook = model(&fixture.flat);
    assert_eq!(
        hook.tool.as_ref().unwrap().tool_name,
        HookField::Set("Bash".into())
    );
    assert_eq!(
        hook.prompt.as_ref().unwrap().prompt,
        HookField::Set("what was asked".into())
    );
    let notification = hook.notification.as_ref().unwrap();
    assert_eq!(
        notification.notification_type,
        HookField::Set("idle_prompt".into())
    );
    assert_eq!(notification.permission_mode, HookField::Set("plan".into()));
    assert!(hook.message.is_none());
    assert_eq!(round_trip(&fixture.flat), fixture.flat);
}

/// Nested evidence is written back as it arrived, not as its own type would write it.
#[test]
fn nested_values_are_written_back_as_they_arrived() {
    let fixture = fixture("claude-notifications-old-evidence");
    let hook = model(&fixture.flat);
    let notifications = hook.evidence.claude.as_ref().unwrap().notifications.get();
    let checked = notifications.unwrap();
    assert_eq!(checked.value(), &json!({"tasks": []}));
    assert_ne!(
        &serde_json::to_value(checked.parsed()).unwrap(),
        checked.value()
    );
    assert_eq!(round_trip(&fixture.flat), fixture.flat);
}

#[test]
fn a_rejection_names_the_field_and_never_quotes_its_value() {
    let fixture = fixture("reject-string-duration");
    let error = AgentHook::from_flat(fixture.object()).unwrap_err();
    assert_eq!(error, HookModelError::Invalid("duration_ms"));
    assert!(!error.to_string().contains("confidential-value"), "{error}");
    assert_eq!(
        AgentHook::try_from(json!({"session_id": "s"})),
        Err(HookModelError::Missing("hook_event_name"))
    );
}

/// The acceptance boundary is stated for parsed objects. Hook text with a repeated key is
/// rejected by today's `from_str::<HookEvent>` but merges to its last value when parsed into
/// a `Map`, so a reader moving to the model has to keep that rejection itself.
#[test]
fn a_repeated_key_is_merged_before_the_model_sees_it() {
    let text = r#"{"hook_event_name":"Stop","session_id":"a","session_id":"b"}"#;
    assert!(serde_json::from_str::<HookEvent>(text).is_err());
    let flat: Map<String, Value> = serde_json::from_str(text).unwrap();
    let hook = AgentHook::from_flat(flat).unwrap();
    assert_eq!(hook.envelope.session_id.as_deref(), Some("b"));
}

#[test]
fn corpus_covers_each_provider_and_event_kind() {
    let corpus = corpus();
    let names: BTreeSet<_> = corpus.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names.len(), corpus.len(), "fixture names are unique");
    assert!(corpus.iter().all(|f| !f.origin.is_empty()));

    let providers: BTreeSet<_> = corpus.iter().map(|f| f.provider.as_str()).collect();
    for provider in ["claude", "codex", "agy", "muse", "pi"] {
        assert!(providers.contains(provider), "no {provider} fixture");
    }
    let kinds: BTreeSet<_> = corpus.iter().map(|f| f.kind.as_str()).collect();
    for kind in [
        "event",
        "unfamiliar",
        "minimal",
        "hookevent-shape",
        "explicit-null",
        "explicit-defaults",
        "unknown-fields",
        "cross-family",
        "alias",
        "reject",
    ] {
        assert!(kinds.contains(kind), "no {kind} fixture");
    }
    let events: BTreeSet<_> = corpus
        .iter()
        .filter(|f| !f.reject)
        .filter_map(|f| f.flat.get("hook_event_name").and_then(Value::as_str))
        .collect();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "MessageDisplay",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PermissionRequest",
        "PermissionDenied",
        "Notification",
        "Elicitation",
        "ElicitationResult",
        "SubagentStart",
        "SubagentStop",
        "PreCompact",
        "PostCompact",
        "Interrupt",
        "Stop",
        "StopFailure",
        "SessionEnd",
        "BackgroundIdle",
        "ClaudePermissionStatus",
    ] {
        assert!(events.contains(event), "no {event} fixture");
    }
    // Each of the ten `_yinz_*` names arrives in some fixture.
    let keys: BTreeSet<_> = corpus
        .iter()
        .filter(|f| !f.reject)
        .flat_map(|f| f.object().into_iter().map(|(key, _)| key))
        .collect();
    assert_eq!(
        keys.iter().filter(|key| key.starts_with("_yinz_")).count(),
        10,
        "{keys:?}"
    );
}

/// Every accepted fixture of both corpora: `hook_corpus.json` and the interpretation goldens'
/// `hook_interpret_corpus.json`.
fn every_accepted_fixture() -> impl Iterator<Item = Fixture> {
    let interpret: Vec<Fixture> = serde_json::from_str(include_str!("hook_interpret_corpus.json"))
        .expect("the interpretation corpus parses");
    accepted().chain(interpret)
}

/// The direct conversion is the model of the JSON `HookEvent` writes, so a reader of the
/// converted model sees what a reader of that JSON would.
#[test]
fn from_hookevent_is_the_model_of_its_serialized_json() {
    for fixture in every_accepted_fixture() {
        let event = hookevent(&fixture.flat);
        let direct = AgentHook::from(&event);
        let Value::Object(shaped) = serde_json::to_value(&event).unwrap() else {
            panic!("{} serializes as an object", fixture.name)
        };
        assert_eq!(
            direct,
            AgentHook::from_flat(shaped).unwrap(),
            "{}",
            fixture.name
        );
    }
}

#[test]
fn hookevent_to_model_and_back_is_the_same_event() {
    for fixture in every_accepted_fixture() {
        let event = hookevent(&fixture.flat);
        assert_eq!(
            HookEvent::from(&AgentHook::from(&event)),
            event,
            "{}",
            fixture.name
        );
    }
}

/// Reading a model straight into a `HookEvent` agrees with deserializing its flat JSON,
/// including for models read from flat JSON with nested values as they arrived.
#[test]
fn model_to_hookevent_reads_what_its_flat_json_says() {
    for fixture in every_accepted_fixture() {
        let hook = model(&fixture.flat);
        let from_flat: HookEvent = serde_json::from_value(Value::Object(hook.to_flat())).unwrap();
        assert_eq!(HookEvent::from(&hook), from_flat, "{}", fixture.name);
        let pruned = hook.pruned_to(64);
        let from_pruned_flat: HookEvent =
            serde_json::from_value(Value::Object(pruned.to_flat())).unwrap();
        assert_eq!(
            HookEvent::from(&pruned),
            from_pruned_flat,
            "{}",
            fixture.name
        );
    }
}

/// A pruned model holds nested values as `HookEvent` writes them, never as they arrived.
#[test]
fn a_pruned_model_rebuilds_nested_values_from_their_types() {
    let fixture = fixture("claude-notifications-old-evidence");
    let hook = model(&fixture.flat);
    let arrived = hook.evidence.claude.as_ref().unwrap().notifications.get();
    assert_eq!(arrived.unwrap().value(), &json!({"tasks": []}));
    let pruned = hook.pruned();
    let rebuilt = pruned.evidence.claude.as_ref().unwrap().notifications.get();
    let rebuilt = rebuilt.unwrap();
    assert_eq!(
        rebuilt.value(),
        &serde_json::to_value(rebuilt.parsed()).unwrap()
    );
    assert_ne!(rebuilt.value(), &json!({"tasks": []}));
    let checked = Checked::from_parsed(rebuilt.parsed().clone());
    assert_eq!(&checked, rebuilt);
}

#[test]
fn readers_treat_absent_and_null_alike() {
    let absent = model(&json!({"hook_event_name": "Stop"}));
    let null = model(&json!({
        "hook_event_name": "Stop", "cwd": null, "tool_name": null, "prompt": null,
        "_yinz_claude_turn_complete": null,
    }));
    for hook in [&absent, &null] {
        assert_eq!(hook.session_id(), "");
        assert!(!hook.archive_only());
        assert_eq!(hook.cwd(), None);
        assert_eq!(hook.tool_name(), None);
        assert_eq!(hook.prompt_text(), None);
        assert_eq!(
            hook.claude()
                .and_then(|claude| claude.turn_complete.value()),
            None
        );
    }
    let explicit =
        model(&json!({"hook_event_name": "Stop", "session_id": "", "archive_only": false}));
    assert_eq!(explicit.session_id(), "");
    assert!(!explicit.archive_only());
}

#[test]
fn background_reports_round_trip_and_reject_unknown_states() {
    let flat = |report: Value| json!({"hook_event_name": "Stop", "session_id": "conversation", "background_work": report});
    let running = |task_ids: &[&str]| BackgroundReport::Running {
        task_ids: task_ids.iter().map(|id| (*id).to_owned()).collect(),
    };
    for (report, expected) in [
        (
            json!({"state": "running", "task_ids": ["one", "two"]}),
            running(&["one", "two"]),
        ),
        (json!({"state": "running"}), running(&[])),
        (json!({"state": "ended"}), BackgroundReport::Ended),
    ] {
        let flat = flat(report);
        assert_eq!(round_trip(&flat), flat);
        let hook = AgentHook::from_json(&flat.to_string()).unwrap();
        assert_eq!(hook.background_work(), Some(&expected));
        assert_eq!(hook.pruned_to(0).background_work(), Some(&expected));
        let written = serde_json::to_string(&hook).unwrap();
        assert_eq!(AgentHook::from_json(&written).unwrap(), hook);
    }
    assert!(model(&flat(Value::Null)).background_work().is_none());
    for report in [
        json!({"state": "paused"}),
        json!({"task_ids": []}),
        json!(true),
    ] {
        let flat = flat(report);
        assert!(AgentHook::from_json(&flat.to_string()).is_err());
        assert_eq!(
            AgentHook::try_from(flat),
            Err(HookModelError::Invalid("background_work"))
        );
    }
}

#[test]
fn composer_reports_round_trip_and_reject_unknown_states() {
    let flat = |report: Value| json!({"hook_event_name": "Composer", "session_id": "conversation", "composer": report});
    for (report, state, marker) in [
        (json!({"state": "empty"}), ComposerState::Empty, None),
        (json!({"state": "not_empty"}), ComposerState::NotEmpty, None),
        (
            json!({"state": "empty", "marker": "yz0123abcd"}),
            ComposerState::Empty,
            Some("yz0123abcd".to_owned()),
        ),
    ] {
        let flat = flat(report);
        assert_eq!(round_trip(&flat), flat);
        let hook = AgentHook::from_json(&flat.to_string()).unwrap();
        let expected = ComposerReport { state, marker };
        assert_eq!(hook.composer(), Some(&expected));
        assert_eq!(hook.pruned_to(0).composer(), Some(&expected));
        let written = serde_json::to_string(&hook).unwrap();
        assert_eq!(AgentHook::from_json(&written).unwrap(), hook);
    }
    assert!(model(&flat(Value::Null)).composer().is_none());
    for report in [
        json!({"state": "full"}),
        json!({"marker": "yz0123abcd"}),
        json!({"state": "not_empty", "text": "draft"}),
        json!({"state": "not_empty", "marker": null}),
        json!({"state": "not_empty", "marker": "draft"}),
        json!({"state": "not_empty", "marker": "yz0123abc"}),
        json!({"state": "not_empty", "marker": "yz0123abcde"}),
        json!({"state": "not_empty", "marker": "yz0123ABCD"}),
        json!({"state": "not_empty", "marker": "yz0123abcd draft"}),
        json!("empty"),
        json!(true),
    ] {
        let flat = flat(report);
        assert!(AgentHook::from_json(&flat.to_string()).is_err(), "{flat}");
        assert_eq!(
            AgentHook::try_from(flat),
            Err(HookModelError::Invalid("composer"))
        );
    }
}

#[test]
fn session_usage_is_checked_independently_of_stop() {
    let stop =
        |usage: Value| json!({"hook_event_name":"Stop","session_id":"root","session_usage":usage});
    for invalid in [
        Value::Null,
        json!("bad"),
        json!({}),
        json!({"total_tokens":-1}),
        json!({"total_tokens":1.5}),
        json!({"input_tokens":u64::MAX,"output_tokens":1}),
        json!({"input_tokens":2,"output_tokens":1,"total_tokens":4}),
        json!({"input_tokens":2,"output_tokens":1,"cached_input_tokens":3}),
        json!({"input_tokens":2,"output_tokens":1,"reasoning_tokens":2}),
    ] {
        let flat = stop(invalid);
        assert_eq!(round_trip(&flat), flat);
        for hook in [
            model(&flat),
            AgentHook::from_json(&flat.to_string()).unwrap(),
        ] {
            assert_eq!(hook.state_for("demo-agent"), Some(crate::AgentState::Idle));
            assert!(hook.session_usage().is_none());
        }
    }
    for cost in [
        json!({"micros":1,"currency":"usd","estimated":true}),
        json!({"micros":1,"currency":"USD"}),
        json!({"micros":1,"currency":"USD","estimated":true,"unit":"cents"}),
    ] {
        let hook = model(&stop(json!({"total_tokens":7,"cost":cost})));
        let usage = hook.session_usage().unwrap();
        assert_eq!(usage.total_tokens, 7);
        assert!(usage.cost.is_none());
    }
    for cost in ["-1", "0.5", "1e400", "18446744073709551616", r#""1""#] {
        let raw = format!(
            r#"{{"hook_event_name":"Stop","session_id":"s","session_usage":{{"total_tokens":0,"cost":{{"micros":{cost},"currency":"USD","estimated":false}}}}}}"#
        );
        let hook = AgentHook::from_json(&raw).unwrap();
        assert_eq!(hook.state_for("demo-agent"), Some(crate::AgentState::Idle));
        let usage = hook.session_usage().unwrap();
        assert_eq!(usage.total_tokens, 0);
        assert_eq!(usage.input_tokens, None);
        assert_eq!(usage.cost, None);
    }
}

#[test]
fn session_usage_repeated_cost_keeps_valid_counts() {
    let raw = r#"{"hook_event_name":"Stop","session_id":"root","session_usage":{"total_tokens":7,"cost":null,"cost":{"micros":20,"currency":"USD","estimated":true}}}"#;
    let hook = AgentHook::from_json(raw).unwrap();
    assert_eq!(hook.state_for("demo-agent"), Some(crate::AgentState::Idle));
    let usage = hook.session_usage().unwrap();
    assert_eq!(usage.total_tokens, 7);
    assert_eq!(usage.cost, None);
}

#[test]
fn session_usage_requires_a_root_and_preserves_explicit_zero() {
    let usage = json!({"input_tokens":2,"output_tokens":0,"cached_input_tokens":1,"reasoning_tokens":0,
        "cost":{"micros":0,"currency":"USD","estimated":false}});
    let mut flat = json!({"hook_event_name":"Stop","session_usage":usage});
    assert!(model(&flat).session_usage().is_none());
    flat["session_id"] = json!("root");
    let hook = model(&flat);
    let report = hook.session_usage().unwrap();
    let from_value: AgentHook = serde_json::from_value(flat.clone()).unwrap();
    assert_eq!(from_value.session_usage(), Some(report));
    assert_eq!(report.total_tokens, 2);
    assert_eq!(report.output_tokens, Some(0));
    assert_eq!(report.cost.as_ref().unwrap().micros, 0);
    assert_eq!(hook.pruned_to(0).session_usage(), Some(report));
    assert_eq!(hook.canonical().session_usage(), Some(report));
    for patch in [
        json!({"agent_id":"worker"}),
        json!({"hook_event_name":"SubagentStop"}),
        json!({"session_id":" "}),
    ] {
        let mut worker = flat.clone();
        worker
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(AgentHook::from_json(&worker.to_string())
            .unwrap()
            .session_usage()
            .is_none());
    }
}
