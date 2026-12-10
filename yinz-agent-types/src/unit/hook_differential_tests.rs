//! Differential goldens for hook interpretation.
//!
//! `hook_interpret_goldens.json` holds what the hook readers in `hooks.rs` and `control.rs`
//! returned for every accepted `hook_corpus.json` fixture and every `hook_interpret_corpus.json`
//! fixture when the goldens were recorded: each interpretation function under every kind,
//! `pruned_to` bytes at five budgets, broadcast bytes, and prompt-observation outcomes. The
//! comparison test fails on any difference and names the fixture, kind and field.
//!
//! The goldens were recorded from `main` before interpretation moved onto
//! [`AgentHook`](crate::hook_model::AgentHook), and they are never re-recorded to make a
//! rewrite pass. Recording is explicit: [`record_hook_interpret_goldens`] is ignored and also
//! does nothing unless `YINZ_RECORD_HOOK_INTERPRET_GOLDENS=1` is set, so an ordinary
//! `--run-ignored` run cannot rewrite the file. The comparison reads the file through
//! `include_str!`, at compile time, so it cannot observe a recording half written either.
//!
//! Text outputs longer than [`VERBATIM_BYTES`] are stored as their length and SHA-256.

use super::*;
use crate::control::{is_claude_task_notification, PromptObservation};
use crate::hook_model::AgentHook;
use crate::hook_wire::{flat::FlatHook, HookEvent};
use serde::Deserialize;
use serde_json::Map;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use yinz_core::internal_ids::TerminalId;

const GOLDENS: &str = include_str!("hook_interpret_goldens.json");
const GOLDENS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/unit/hook_interpret_goldens.json"
);
const RECORD_ENV: &str = "YINZ_RECORD_HOOK_INTERPRET_GOLDENS";

/// Text outputs up to this many bytes are stored exactly; longer ones as length and hash.
const VERBATIM_BYTES: usize = 4096;

const BUDGETS: [usize; 5] = [0, 16, 64, 512, PRUNED_INPUT_BUDGET];

/// Every kind is read for every fixture, not only the fixture's provider, because many
/// branches are kind-gated.
fn kinds() -> Vec<&'static str> {
    KINDS
        .iter()
        .copied()
        .chain(["opencode", "custom"])
        .collect()
}

/// The kinds `PromptObservation` tells apart: the five with built-in prompt support, and one
/// without, which is unsupported whatever the hook says.
const OBSERVED_KINDS: [&str; 6] = ["claude", "codex", "muse", "agy", "pi", "custom"];

/// Fixtures the oversize broadcast variants are built on.
const OVERSIZE_BASES: [&str; 5] = [
    "claude-user-prompt-submit",
    "interp-prose-assistant-messages",
    "interp-exit-plan-mode-long-plan",
    "interp-submit-preset-fingerprint",
    "interp-wide-nested-tool-input",
];

/// One fixture entry, in the shape `hook_corpus.json` uses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    name: String,
    provider: String,
    #[expect(dead_code, reason = "part of the shared corpus entry shape")]
    kind: String,
    origin: String,
    flat: Value,
    #[serde(default)]
    expect: Option<Value>,
    #[serde(default)]
    reject: bool,
    #[serde(default)]
    hookevent_shape: bool,
}

fn parse(text: &str, file: &str) -> Vec<Fixture> {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{file} parses: {error}"))
}

fn supplementary() -> Vec<Fixture> {
    parse(
        include_str!("hook_interpret_corpus.json"),
        "hook_interpret_corpus.json",
    )
}

/// Every accepted `hook_corpus.json` fixture, then every supplementary one.
fn inputs() -> Vec<Fixture> {
    parse(include_str!("hook_corpus.json"), "hook_corpus.json")
        .into_iter()
        .filter(|fixture| !fixture.reject)
        .chain(supplementary())
        .collect()
}

fn hook_event(fixture: &Fixture) -> HookEvent {
    serde_json::from_value(fixture.flat.clone())
        .unwrap_or_else(|error| panic!("{} is not a HookEvent: {error}", fixture.name))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A text output: exact when short, length and hash when long.
fn text(text: &str) -> Value {
    if text.len() <= VERBATIM_BYTES {
        Value::String(text.to_owned())
    } else {
        json!({"bytes": text.len(), "sha256": sha256(text.as_bytes())})
    }
}

fn optional_text(value: Option<String>) -> Value {
    value.as_deref().map_or(Value::Null, text)
}

fn to_value(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("golden values serialize")
}

fn to_string(value: impl Serialize) -> String {
    serde_json::to_string(&value).expect("golden values serialize")
}

/// `tool_summary` is private to `hooks.rs`; this is the one place the goldens reach it.
fn tool_summary_of(event: &HookEvent) -> Option<String> {
    AgentHook::from(event).tool_summary()
}

/// `HookOutcome` has no `Serialize`. The reported record's `kind` is the kind asked for, so it
/// is written as `<kind>` and kinds that read an event alike share one golden entry.
fn outcome(kind: &str, outcome: HookOutcome) -> Value {
    match outcome {
        HookOutcome::Ended => json!("ended"),
        HookOutcome::Nothing => json!("nothing"),
        HookOutcome::Reported(info) => {
            let mut info = to_value(info);
            if info["kind"] == kind {
                info["kind"] = json!("<kind>");
            }
            Value::String(format!("reported {info}"))
        },
    }
}

/// Entries with identical values share one, keyed by their names joined with `,`. The
/// comparison splits them again with [`ungrouped`].
fn grouped<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    let mut groups: Vec<(Vec<&str>, Value)> = Vec::new();
    for (name, value) in entries {
        match groups.iter_mut().find(|(_, shared)| *shared == value) {
            Some((names, _)) => names.push(name),
            None => groups.push((vec![name], value)),
        }
    }
    Value::Object(
        groups
            .into_iter()
            .map(|(names, value)| (names.join(","), value))
            .collect(),
    )
}

fn ungrouped(grouped: &Value) -> Value {
    let mut split = Map::new();
    for (names, value) in grouped.as_object().expect("a grouped entry is an object") {
        for name in names.split(',') {
            split.insert(name.to_owned(), value.clone());
        }
    }
    split.sort_keys();
    Value::Object(split)
}

/// What one `observe` call did, from one starting observation: its outcome, what
/// `matches_submission` and `acknowledges` said beforehand, and each field of the observation
/// the call changed.
fn observe_from(mut observation: PromptObservation, kind: &str, event: &HookEvent) -> Value {
    let before = to_value(&observation);
    let matches = observation.matches_submission(&event.model());
    let acknowledges = observation.acknowledges(&event.model());
    let agent_event = AgentEvent {
        kind: kind.to_owned(),
        hook: event.hook_event_name.clone(),
        session_id: Some(event.session_id.clone()).filter(|id| !id.is_empty()),
        ..Default::default()
    };
    let result = observation.observe(&agent_event, Some(&event.model()));
    let mut summary = format!(
        "{} matches={matches} acknowledges={acknowledges}",
        to_value(result)
    );
    let after = to_value(&observation);
    let changed: Map<String, Value> = after
        .as_object()
        .expect("an observation is an object")
        .iter()
        .filter(|(field, value)| before[field.as_str()] != **value)
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();
    if !changed.is_empty() {
        summary.push_str(&format!(" changed={}", Value::Object(changed)));
    }
    Value::String(summary)
}

fn observations(kind: &str, event: &HookEvent) -> Value {
    let prompt = event.prompt.as_deref().unwrap_or("prompt");
    let other_turn = HookEvent {
        hook_event_name: "UserPromptSubmit".into(),
        session_id: event.session_id.clone(),
        turn_id: Some("other-turn".into()),
        prompt_id: Some("other-prompt".into()),
        prompt: Some("another prompt".into()),
        ..Default::default()
    };
    let starts = [
        (
            "new",
            PromptObservation::new(kind, &event.session_id, prompt),
        ),
        (
            "new-other-prompt",
            PromptObservation::new(kind, &event.session_id, "a different prompt"),
        ),
        ("new-unpinned", PromptObservation::new(kind, "", prompt)),
        (
            "accepted",
            PromptObservation::from_accepted_hook(kind, &event.model()),
        ),
        (
            "accepted-other-turn",
            PromptObservation::from_accepted_hook(kind, &other_turn.model()),
        ),
    ];
    Value::Object(
        starts
            .into_iter()
            .map(|(name, observation)| (name.to_owned(), observe_from(observation, kind, event)))
            .collect(),
    )
}

fn kind_results(kind: &str, event: &HookEvent) -> Value {
    json!({
        "hook_state_for": to_value(hook_state_for(kind, &event.model())),
        "hook_wait_reason": to_value(hook_wait_reason(kind, &event.model())),
        "hook_detail_for": optional_text(hook_detail_for(kind, &event.model())),
        "hook_outcome": outcome(kind, hook_outcome(kind, &event.model())),
        "is_claude_task_notification": is_claude_task_notification(kind, &event.model()),
    })
}

/// Bytes that are exactly the input are written as `<input>`.
fn output(bytes: &str, input: &str) -> Value {
    if bytes == input {
        json!("<input>")
    } else {
        text(bytes)
    }
}

fn broadcast_results(event: &HookEvent, json: String) -> Value {
    let input = json.clone();
    let (bounded, raw) = event.broadcast(json);
    json!({
        "input_bytes": input.len(),
        "borrowed": matches!(bounded, Cow::Borrowed(_)),
        "raw": output(&raw, &input),
        "event": text(&to_string(&*bounded)),
    })
}

/// The `AgentEvent` the fixture's own provider reports, with its `raw` beside it.
fn agent_event(fixture: &Fixture, event: &HookEvent, json: String) -> Value {
    let input = json.clone();
    let mut reported = to_value(AgentEvent::from_hook(
        &fixture.provider,
        TerminalId::new(7),
        &event.model(),
        json,
    ));
    let raw = output(reported["raw"].as_str().expect("raw is text"), &input);
    reported["raw"] = raw;
    reported
}

fn fixture_results(fixture: &Fixture) -> Value {
    let event = hook_event(fixture);
    let json = to_string(&fixture.flat);
    json!({
        "hook_state": to_value(hook_state(&event.model())),
        "waiting_needs_a_person": waiting_needs_a_person(&event.model()),
        "hook_detail": optional_text(hook_detail(&event.model())),
        "tool_summary": optional_text(tool_summary_of(&event)),
        "waiting_detail": optional_text(waiting_detail(&event.model())),
        "question_text": optional_text(question_text(&event.model())),
        "is_claude_interruption": event.is_claude_interruption(),
        "is_worker": event.is_worker(),
        "pruned": pruned(&event),
        "broadcast": broadcast_results(&event, json.clone()),
        "agent_event": agent_event(fixture, &event, json),
        "kinds": grouped(kinds().into_iter().map(|kind| (kind, kind_results(kind, &event)))),
        "observe": grouped(
            OBSERVED_KINDS
                .into_iter()
                .map(|kind| (kind, observations(kind, &event))),
        ),
    })
}

/// `pruned()` and `pruned_to` at each of [`BUDGETS`], grouped where the bytes agree.
fn pruned(event: &HookEvent) -> Value {
    let budgets: Vec<String> = BUDGETS.iter().map(usize::to_string).collect();
    grouped(
        std::iter::once(("pruned()", text(&to_string(event.pruned())))).chain(
            BUDGETS
                .iter()
                .zip(&budgets)
                .map(|(budget, name)| (name.as_str(), text(&to_string(event.pruned_to(*budget))))),
        ),
    )
}

/// Oversize variants of a fixture, each past [`HOOK_BROADCAST_MAX_BYTES`] in a different way.
fn oversize_variants(fixture: &Fixture) -> Vec<(&'static str, Map<String, Value>)> {
    let base = fixture.flat.as_object().expect("a fixture is an object");
    let with = |key: &str, value: Value| {
        let mut flat = base.clone();
        flat.insert(key.to_owned(), value);
        flat
    };
    let paste = format!(
        "{} \n\n<pasted_content id=\"8c9e\">\n{}\n</pasted_content id=\"8c9e\">\n",
        crate::control::PASTE_LEAD_IN,
        "x\n".repeat(HOOK_BROADCAST_MAX_BYTES)
    );
    let wide: Map<String, Value> = (0..2048)
        .map(|index| (format!("key{index:04}"), json!("v".repeat(200))))
        .collect();
    vec![
        // The prompt hash is taken of the whole prompt, before the cut.
        (
            "prompt-snow",
            with("prompt", json!("雪".repeat(HOOK_BROADCAST_MAX_BYTES / 2))),
        ),
        // Six bytes of JSON for each control character.
        (
            "message-controls",
            with(
                "message",
                json!("\u{1}é".repeat(HOOK_BROADCAST_MAX_BYTES / 2)),
            ),
        ),
        // Pathological metadata: no prose budget makes this fit.
        (
            "cwd-pathological",
            with("cwd", json!("c".repeat(HOOK_BROADCAST_MAX_BYTES + 1))),
        ),
        // Unwrapped before it is cut.
        ("pasted-prompt", with("prompt", json!(paste))),
        ("wide-tool-input", with("tool_input", Value::Object(wide))),
    ]
}

fn oversize_results() -> Value {
    let inputs = inputs();
    let mut results = Map::new();
    for base in OVERSIZE_BASES {
        let fixture = inputs
            .iter()
            .find(|fixture| fixture.name == base)
            .unwrap_or_else(|| panic!("no fixture {base}"));
        for (variant, flat) in oversize_variants(fixture) {
            let json = to_string(&flat);
            let event: HookEvent = serde_json::from_str(&json).expect("a variant is a HookEvent");
            results.insert(
                format!("{base}/{variant}"),
                json!({
                    "broadcast": broadcast_results(&event, json),
                    "pruned": text(&to_string(event.pruned())),
                    "pruned_to_512": text(&to_string(event.pruned_to(512))),
                }),
            );
        }
    }
    Value::Object(results)
}

fn record() -> Value {
    let fixtures = inputs()
        .iter()
        .map(|fixture| (fixture.name.clone(), fixture_results(fixture)))
        .collect();
    json!({
        "version": 1,
        "verbatim_bytes": VERBATIM_BYTES,
        "fixtures": Value::Object(fixtures),
        "oversize": oversize_results(),
    })
}

/// The goldens with every grouped entry split back into one entry per kind or budget, so a
/// difference is reported for the kind or budget it is in.
fn per_kind(mut goldens: Value) -> Value {
    for (_, fixture) in goldens["fixtures"]
        .as_object_mut()
        .expect("fixtures is an object")
    {
        for field in ["pruned", "kinds", "observe"] {
            fixture[field] = ungrouped(&fixture[field]);
        }
    }
    goldens
}

fn differences(expected: &Value, actual: &Value, path: &str, found: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for (key, value) in expected {
                let path = format!("{path}.{key}");
                match actual.get(key) {
                    Some(actual) => differences(value, actual, &path, found),
                    None => found.push(format!("{path}: missing")),
                }
            }
            for key in actual.keys().filter(|key| !expected.contains_key(*key)) {
                found.push(format!("{path}.{key}: not in the goldens"));
            }
        },
        _ if expected == actual => {},
        _ => found.push(format!("{path}: expected {expected}, got {actual}")),
    }
}

#[test]
fn interpretation_matches_the_goldens_recorded_from_main() {
    let expected: Value = serde_json::from_str(GOLDENS).expect("the goldens parse");
    let mut found = Vec::new();
    differences(&per_kind(expected), &per_kind(record()), "", &mut found);
    assert!(
        found.is_empty(),
        "{} differences from the goldens:\n{}",
        found.len(),
        found
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_fixture_is_read() {
    let supplementary = supplementary();
    for fixture in &supplementary {
        assert!(!fixture.origin.is_empty(), "{} has no origin", fixture.name);
        assert!(
            fixture.expect.is_none() && !fixture.reject && !fixture.hookevent_shape,
            "{} uses a corpus-only field",
            fixture.name
        );
        // A fixture HookEvent rejects would silently drop out of the differential.
        hook_event(fixture);
        AgentHook::try_from(fixture.flat.clone())
            .unwrap_or_else(|error| panic!("{}: {error}", fixture.name));
    }
    let inputs = inputs();
    let names: BTreeSet<_> = inputs.iter().map(|fixture| fixture.name.as_str()).collect();
    assert_eq!(names.len(), inputs.len(), "fixture names are unique");
    let goldens: Value = serde_json::from_str(GOLDENS).expect("the goldens parse");
    let recorded: BTreeSet<_> = goldens["fixtures"]
        .as_object()
        .expect("fixtures is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(recorded, names, "every input has goldens");
}

/// Writes the goldens. Ignored, and inert without the opt-in variable; see the module docs.
#[test]
#[ignore = "rewrites hook_interpret_goldens.json; opt in with YINZ_RECORD_HOOK_INTERPRET_GOLDENS=1"]
fn record_hook_interpret_goldens() {
    if std::env::var_os(RECORD_ENV).is_none_or(|value| value != "1") {
        eprintln!("{RECORD_ENV} is not 1; the goldens are left as they are");
        return;
    }
    let mut goldens = serde_json::to_string_pretty(&record()).expect("the goldens serialize");
    goldens.push('\n');
    let staged = format!("{GOLDENS_PATH}.recording");
    std::fs::write(&staged, goldens).expect("the goldens are written");
    std::fs::rename(&staged, GOLDENS_PATH).expect("the goldens are replaced");
}
