//! `AgentHook`'s serde is the flat struct's: the same bytes out, the same inputs accepted, the
//! same errors, and deserializing gives the canonical model.

use super::*;
use crate::claude_notifications::{Evidence, Source};
use crate::claude_permissions::{Sample, Status};
use serde_json::json;

/// The parts of a `hook_corpus.json` or `hook_interpret_corpus.json` entry these tests read.
#[derive(Deserialize)]
struct Fixture {
    name: String,
    flat: Value,
    #[serde(default)]
    reject: bool,
}

fn fixtures() -> Vec<Fixture> {
    let mut fixtures: Vec<Fixture> =
        serde_json::from_str(include_str!("hook_corpus.json")).expect("the corpus parses");
    let interpret: Vec<Fixture> = serde_json::from_str(include_str!("hook_interpret_corpus.json"))
        .expect("the interpretation corpus parses");
    fixtures.extend(interpret);
    fixtures
}

/// Inputs beyond the corpora that probe the text boundary: a repeated known key, both alias
/// spellings, a wrong type, a missing name, and JSON that is not an object.
const EDGE_TEXTS: &[&str] = &[
    r#"{"hook_event_name":"Stop","session_id":"a","session_id":"b"}"#,
    r#"{"hook_event_name":"Stop","hook_event_name":"Start"}"#,
    r#"{"hook_event_name":"Stop","unknown":1,"unknown":2}"#,
    r#"{"hook_event_name":"PostToolUse","tool_use_id":"a","tool_call_id":"b"}"#,
    r#"{"hook_event_name":"PostToolUse","is_error":true,"isError":false}"#,
    r#"{"hook_event_name":"PostToolUse","tool_call_id":"a","isError":true}"#,
    r#"{"hook_event_name":"Stop","session_id":null}"#,
    r#"{"hook_event_name":"Stop","cwd":7}"#,
    r#"{"hook_event_name":"Stop","_yinz_claude_permission":{"status":"bogus"}}"#,
    r#"{"session_id":"a"}"#,
    r#"["hook_event_name","Stop"]"#,
    r#""Stop""#,
    r#"{"hook_event_name":"Stop""#,
];

fn texts() -> Vec<(String, String)> {
    fixtures()
        .into_iter()
        .map(|fixture| (fixture.name, fixture.flat.to_string()))
        .chain(
            EDGE_TEXTS
                .iter()
                .enumerate()
                .map(|(index, text)| (format!("edge {index}"), (*text).to_owned())),
        )
        .collect()
}

#[test]
fn the_model_serializes_to_the_flat_structs_bytes() {
    for fixture in fixtures().into_iter().filter(|fixture| !fixture.reject) {
        let event: HookEvent = serde_json::from_value(fixture.flat.clone()).unwrap();
        let flat = serde_json::to_string(&event).unwrap();
        assert_eq!(
            serde_json::to_string(&AgentHook::from(&event)).unwrap(),
            flat,
            "{}",
            fixture.name
        );
        let lossless = AgentHook::try_from(fixture.flat.clone()).unwrap();
        assert_eq!(
            serde_json::to_string(&lossless).unwrap(),
            flat,
            "{}",
            fixture.name
        );
        assert_eq!(
            serde_json::to_string_pretty(&lossless).unwrap(),
            serde_json::to_string_pretty(&event).unwrap(),
            "{}",
            fixture.name
        );
    }
}

#[test]
fn the_model_accepts_and_rejects_text_as_the_flat_struct_does() {
    for (name, text) in texts() {
        let flat = serde_json::from_str::<HookEvent>(&text).map_err(|error| error.to_string());
        let model = serde_json::from_str::<AgentHook>(&text).map_err(|error| error.to_string());
        let parsed = AgentHook::from_json(&text).map_err(|error| error.to_string());
        match flat {
            Ok(event) => {
                let canonical = AgentHook::from(&event);
                assert_eq!(model.as_ref(), Ok(&canonical), "{name}");
                assert_eq!(parsed.as_ref(), Ok(&canonical), "{name}");
            },
            Err(error) => {
                assert_eq!(model, Err(error.clone()), "{name}");
                assert_eq!(parsed, Err(error), "{name}");
            },
        }
    }
}

#[test]
fn from_json_keeps_the_error_position() {
    let text = "{\n  \"hook_event_name\": \"Stop\",\n  \"session_id\": 7\n}";
    let flat = serde_json::from_str::<HookEvent>(text).unwrap_err();
    let model = AgentHook::from_json(text).unwrap_err();
    assert_eq!((model.line(), model.column()), (flat.line(), flat.column()));
    assert_eq!(model.line(), 3);
}

#[test]
fn a_repeated_known_key_is_rejected_at_text_ingress() {
    let error =
        AgentHook::from_json(r#"{"hook_event_name":"Stop","session_id":"a","session_id":"b"}"#)
            .unwrap_err();
    assert!(error.to_string().contains("duplicate field"), "{error}");
}

#[test]
fn repeated_session_usage_does_not_mask_duplicate_control_fields() {
    let fields = r#""session_usage":null,"session_usage":{"total_tokens":1},"session_usage":{"total_tokens":2}"#;
    let text = format!(r#"{{"hook_event_name":"Stop",{fields},"session_id":"a"}}"#);
    let hook = AgentHook::from_json(&text).unwrap();
    assert!(hook.session_usage().is_none());
    assert_eq!(hook.session_id(), "a");
    let duplicate =
        format!(r#"{{"hook_event_name":"Stop",{fields},"session_id":"a","session_id":"b"}}"#);
    assert!(AgentHook::from_json(&duplicate).is_err());
}

#[test]
fn values_deserialize_as_text_does() {
    for fixture in fixtures() {
        let flat = serde_json::from_value::<HookEvent>(fixture.flat.clone())
            .map_err(|error| error.to_string());
        let model = serde_json::from_value::<AgentHook>(fixture.flat.clone())
            .map_err(|error| error.to_string());
        assert_eq!(
            model,
            flat.map(|event| AgentHook::from(&event)),
            "{}",
            fixture.name
        );
    }
}

#[test]
fn new_is_the_canonical_hook_with_only_its_name() {
    let hook = AgentHook::new("Stop");
    assert_eq!(
        hook,
        AgentHook::from_json(r#"{"hook_event_name":"Stop"}"#).unwrap()
    );
    assert_eq!(hook.canonical(), hook);
    assert_eq!(
        serde_json::to_string(&hook).unwrap(),
        serde_json::to_string(&HookEvent {
            hook_event_name: "Stop".into(),
            ..HookEvent::default()
        })
        .unwrap()
    );
}

#[test]
fn a_hook_edited_through_its_sections_serializes_as_its_canonical_form() {
    let mut hook = AgentHook::new("Stop");
    hook.envelope.session_id = Some("conversation".into());
    hook.prompt_mut().prompt = HookField::Absent;
    hook.claude_mut().turn_complete = Some(true).into();
    hook.agy_mut();
    hook.message_mut().last_assistant_message = Some("done".to_owned()).into();
    let canonical = hook.canonical();
    assert_ne!(hook, canonical, "an empty Agy section is not canonical");
    let json = serde_json::to_string(&hook).unwrap();
    assert_eq!(serde_json::to_string(&canonical).unwrap(), json);
    assert_eq!(AgentHook::from_json(&json).unwrap(), canonical);
    assert_eq!(
        json,
        r#"{"hook_event_name":"Stop","session_id":"conversation","_yinz_claude_turn_complete":true,"source":null,"cwd":null,"notification_type":null,"tool_use_id":null,"tool_name":null,"tool_input":null,"last_assistant_message":"done","message":null,"permission_mode":null,"prompt":null,"agent_id":null}"#
    );
}

fn sample() -> Sample {
    Sample {
        source: Source {
            pid: 7,
            started: 11,
        },
        updated_ms: 13,
        observed_ms: 17,
        status: Status::Active,
    }
}

#[test]
fn local_claude_evidence_is_always_written() {
    let mut raw = json!({"hook_event_name": "Stop", "extra": 1, "_yinz_claude_permission": {}});
    AgentHook::new("Stop")
        .write_claude_local_evidence(&mut raw)
        .unwrap();
    assert_eq!(
        raw,
        json!({
            "hook_event_name": "Stop", "extra": 1,
            "_yinz_claude_permission": null, "_yinz_claude_notifications": null,
        })
    );

    let mut hook = AgentHook::new("Stop");
    let sample = sample();
    hook.claude_mut().permission = HookField::Set(sample.clone().into());
    hook.claude_mut().notifications = HookField::Set(Evidence::default().into());
    let mut raw = json!({"hook_event_name": "Stop"});
    hook.write_claude_local_evidence(&mut raw).unwrap();
    assert_eq!(
        raw["_yinz_claude_permission"],
        serde_json::to_value(&sample).unwrap()
    );
    assert_eq!(
        raw["_yinz_claude_notifications"],
        serde_json::to_value(Evidence::default()).unwrap()
    );
}

#[test]
fn the_permission_sample_is_rewritten_only_when_either_side_names_it() {
    let bare = AgentHook::new("PreToolUse");
    let mut raw = json!({"hook_event_name": "PreToolUse"});
    assert!(!bare.write_claude_permission(&mut raw).unwrap());
    assert_eq!(raw, json!({"hook_event_name": "PreToolUse"}));

    let mut raw = json!({"hook_event_name": "PreToolUse", "_yinz_claude_permission": {"x": 1}});
    assert!(bare.write_claude_permission(&mut raw).unwrap());
    assert_eq!(raw["_yinz_claude_permission"], Value::Null);

    let mut sampled = AgentHook::new("PreToolUse");
    sampled.claude_mut().permission = HookField::Set(sample().into());
    let mut raw = json!({"hook_event_name": "PreToolUse"});
    assert!(sampled.write_claude_permission(&mut raw).unwrap());
    assert_eq!(
        raw["_yinz_claude_permission"],
        serde_json::to_value(sample()).unwrap()
    );
}

#[test]
fn claude_enrichment_writes_only_what_the_hook_has() {
    let mut raw = json!({"hook_event_name": "Stop", "extra": true, "turn_id": "old"});
    AgentHook::new("Stop")
        .write_claude_enrichment(&mut raw)
        .unwrap();
    assert_eq!(
        raw,
        json!({"hook_event_name": "Stop", "extra": true, "turn_id": "old"})
    );

    let mut hook = AgentHook::new("Stop");
    hook.envelope.turn_id = Some("turn".to_owned()).into();
    hook.envelope.prompt_id = Some("prompt".to_owned()).into();
    hook.claude_mut().notifications = HookField::Set(Evidence::default().into());
    let message = CapturedMessage {
        source_id: "s".into(),
        turn_id: "turn".into(),
        text: "hello".into(),
        ..CapturedMessage::default()
    };
    hook.message_mut().assistant_messages = Some(vec![message.clone()].into());
    let mut raw = json!({"hook_event_name": "Stop", "extra": true});
    hook.write_claude_enrichment(&mut raw).unwrap();
    assert_eq!(
        raw,
        json!({
            "hook_event_name": "Stop", "extra": true, "turn_id": "turn", "prompt_id": "prompt",
            "_yinz_claude_notifications": serde_json::to_value(Evidence::default()).unwrap(),
            "assistant_messages": [serde_json::to_value(&message).unwrap()],
        })
    );
}

#[test]
fn the_native_agy_confirmation_is_read_from_its_flat_name() {
    assert_eq!(
        native_agy_turn_complete(&json!({"_yinz_agy_turn_complete": true})),
        Some(true)
    );
    assert_eq!(native_agy_turn_complete(&json!({})), None);
    assert_eq!(
        native_agy_turn_complete(&json!({"_yinz_agy_turn_complete": "yes"})),
        None
    );
}

#[test]
fn the_codex_bridge_readiness_is_read_from_its_flat_name() {
    assert_eq!(
        codex_hooks_ready(&json!({"_yinz_codex_hooks_ready": true})),
        Some(true)
    );
    assert_eq!(
        codex_hooks_ready(&json!({"_yinz_codex_hooks_ready": false})),
        Some(false)
    );
    assert_eq!(codex_hooks_ready(&json!({"session_id": "first"})), None);
    assert_eq!(
        codex_hooks_ready(&json!({"_yinz_codex_hooks_ready": "true"})),
        None
    );
}
