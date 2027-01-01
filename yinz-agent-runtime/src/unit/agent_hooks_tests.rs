use super::*;
use crate::hook_fixtures::{flat_hook, with_fields};
use serde_json::json;
use std::io::Write;
use yinz_types::agent::hook_model::{AgentHook, HookField};
use yinz_types::{agent::AgentState, input::actions::hook_report_actions, input::actions::Action};

const META: &str = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n";
/// Prose that cannot fit the broadcast ceiling wherever the ceiling moves: `雪` is three bytes
/// in UTF-8 and unescaped in JSON, so half the ceiling in characters is half again over it in
/// bytes. Sized off the constant so raising the ceiling cannot quietly stop these tests from
/// exercising a prune.
const OVERSIZE_CHARS: usize = yinz_types::agent::HOOK_BROADCAST_MAX_BYTES / 2;

const AUTO: &str = "{\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"turn\",\"approvals_reviewer\":\"auto_review\"}}\n";

fn fixture(contents: &str) -> (tempfile::NamedTempFile, Value) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(contents.as_bytes()).unwrap();
    let hook = json!({
        "hook_event_name": "PermissionRequest", "session_id": "session", "turn_id": "turn",
        "transcript_path": file.path(), "permission_mode": "default",
        "tool_name": "Bash", "tool_input": {"command": "git status"}, "future_field": [1, 2]
    });
    (file, hook)
}

#[test]
fn codex_settings_follow_only_the_reported_turn_and_survive_pruning() {
    let (_file, mut hook) = fixture(&format!(
        "{META}{}\n{}\n",
        json!({"type":"turn_context", "payload":{"turn_id":"turn", "model":"gpt-5", "effort":"high"}}),
        json!({"type":"turn_context", "payload":{"turn_id":"other", "model":"other", "effort":"low"}}),
    ));
    hook["tool_input"]["command"] = "x".repeat(OVERSIZE_CHARS * 3).into();
    let (_, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
    let event = AgentHook::from_json(&raw).unwrap();
    assert_eq!(event.settings().summary(), "gpt-5 · high");
}

#[test]
fn codex_permission_uses_the_newest_matching_turn_and_preserves_the_payload() {
    for reviewer in ["auto_review", "user", "future_reviewer"] {
        let contents = format!(
            "{META}{AUTO}{}{}",
            AUTO.replace("auto_review", reviewer),
            AUTO.replace("turn\"", "other-turn\"")
        );
        let (_file, hook) = fixture(&contents);
        let (event, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
        assert_eq!(event.approvals_reviewer(), Some(reviewer));
        let mut expected = hook;
        expected["approvals_reviewer"] = reviewer.into();
        assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), expected);
        assert_eq!(
            yinz_types::agent::waiting_needs_a_person(&event),
            reviewer != "auto_review"
        );
    }
}

#[test]
fn codex_permission_finds_the_newest_turn_context_before_the_message_tail() {
    let line = "{\"type\":\"event_msg\",\"payload\":{\"type\":\"progress\"}}\n";
    let padding = line.repeat(TAIL_BYTES as usize / line.len() + 2);
    for reviewer in [Some("auto_review"), Some("user"), None] {
        let latest = json!({"type":"turn_context", "payload":{
            "turn_id":"turn", "approvals_reviewer": reviewer,
        }});
        let (_file, mut hook) = fixture(&format!("{META}{AUTO}{latest}\n{padding}"));
        hook.as_object_mut().unwrap().remove("permission_mode");
        let (event, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
        assert_eq!(event.approvals_reviewer(), reviewer);
        assert_eq!(
            yinz_types::agent::waiting_needs_a_person(&event),
            reviewer != Some("auto_review"),
        );
        let broadcast: AgentHook = serde_json::from_str(&raw).unwrap();
        assert_eq!(broadcast.approvals_reviewer(), event.approvals_reviewer());
        assert!(!event.messages_omitted());
    }
}

#[test]
fn codex_permission_without_a_mode_uses_verified_reviewer_evidence() {
    let (_file, mut hook) = fixture(&format!("{META}{AUTO}"));
    hook.as_object_mut().unwrap().remove("permission_mode");
    let (event, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
    let actions = hook_report_actions(
        "codex",
        yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
        &event,
        raw,
    );
    let [Action::SetPaneAgent {
        agent: Some(agent), ..
    }, Action::AgentEvent(broadcast)] = &actions[..]
    else {
        panic!("{actions:?}")
    };
    assert_eq!(agent.state, AgentState::Busy);
    assert!(!agent.wait_needs_a_person);
    assert_eq!(agent.detail.as_deref(), Some("Bash git"));
    assert_eq!(broadcast.state, Some(AgentState::Busy));
    // Missing evidence is not proof of automatic approval. Preserve a possible real dialog.
    hook.as_object_mut().unwrap().remove("transcript_path");
    let (event, _) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(
        yinz_types::agent::hook_state_for("codex", &event),
        Some(AgentState::Waiting)
    );
    assert!(yinz_types::agent::waiting_needs_a_person(&event));
}

#[test]
fn codex_permission_falls_back_when_transcript_identity_or_context_is_missing() {
    for contents in [
        String::new(),
        META.to_owned(),
        format!("{}{AUTO}", META.replace("session\"", "other\"")),
        format!("{META}{}", AUTO.replace("turn\"", "other\"")),
        format!("{META}{}", AUTO.trim_end()),
        format!("{META}{AUTO}{{\"type\":\"turn_context\""),
        format!("{META}{AUTO}{{broken}}\n"),
        format!("{META}{AUTO}{{\"type\":\"turn_context\",\"payload\":{{\"turn_id\":\"turn\"}}}}\n"),
        format!("{META}{}", AUTO.replace("\"auto_review\"", "null")),
    ] {
        let (_file, hook) = fixture(&contents);
        let raw = hook.to_string();
        let (event, unchanged) = parse_hook_event("codex", raw.clone()).unwrap();
        assert_eq!(event.approvals_reviewer(), None, "{contents}");
        assert_eq!(unchanged, raw);
    }
    let (file, hook) = fixture(&format!("{META}{AUTO}"));
    for key in ["session_id", "turn_id", "transcript_path"] {
        for missing in [Value::Null, json!("")] {
            let mut incomplete = hook.clone();
            if missing.is_null() {
                incomplete.as_object_mut().unwrap().remove(key);
            } else {
                incomplete[key] = missing;
            }
            assert_eq!(
                parse_hook_event("codex", incomplete.to_string())
                    .unwrap()
                    .0
                    .approvals_reviewer(),
                None
            );
        }
    }
    drop(file);
    assert_eq!(
        parse_hook_event("codex", hook.to_string())
            .unwrap()
            .0
            .approvals_reviewer(),
        None
    );
    let dir = tempfile::tempdir().unwrap();
    let mut hook = hook;
    hook["transcript_path"] = json!(dir.path());
    assert_eq!(
        parse_hook_event("codex", hook.to_string())
            .unwrap()
            .0
            .approvals_reviewer(),
        None
    );
}

#[test]
fn codex_permission_only_reads_bounded_complete_records() {
    let padding =
        json!({"type": "response_item", "payload": "x".repeat(TAIL_BYTES as usize)}).to_string();
    let oversized_metadata = json!({
        "type": "session_meta", "payload": {"id": "session", "instructions": "x".repeat(METADATA_BYTES as usize)}
    });
    for (contents, expected) in [
        (format!("{META}{AUTO}{padding}\n"), None),
        (format!("{META}{padding}\n{AUTO}"), Some("auto_review")),
        (format!("{padding}\n{META}{AUTO}"), None),
        (format!("{oversized_metadata}\n{AUTO}"), None),
    ] {
        let (_file, hook) = fixture(&contents);
        assert_eq!(
            parse_hook_event("codex", hook.to_string())
                .unwrap()
                .0
                .approvals_reviewer(),
            expected
        );
    }
}

#[test]
fn codex_permission_enrichment_does_not_change_other_events_or_explicit_reviewers() {
    let (_file, hook) = fixture(&format!("{META}{AUTO}"));
    for (kind, name, reviewer) in [
        ("claude", "PermissionRequest", Value::Null),
        ("codex", "PreToolUse", Value::Null),
        ("codex", "Elicitation", Value::Null),
        ("codex", "PermissionRequest", json!("user")),
    ] {
        let mut hook = hook.clone();
        hook["hook_event_name"] = name.into();
        hook["approvals_reviewer"] = reviewer;
        let raw = hook.to_string();
        let (_, enriched) = parse_hook_event(kind, raw.clone()).unwrap();
        let mut enriched: Value = serde_json::from_str(&enriched).unwrap();
        enriched.as_object_mut().unwrap().remove("tool_capture");
        assert_eq!(enriched, serde_json::from_str::<Value>(&raw).unwrap());
    }
}

#[test]
fn codex_permission_state_and_broadcast_agree_even_after_pruning() {
    let (_file, hook) = fixture(&format!("{META}{AUTO}"));
    for size in [0, 128 * 1024] {
        let mut hook = hook.clone();
        hook["tool_input"]["content"] = "x".repeat(size).into();
        let (event, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
        let actions = hook_report_actions(
            "codex",
            yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            &event,
            raw,
        );
        let [Action::SetPaneAgent {
            agent: Some(agent), ..
        }, Action::AgentEvent(broadcast)] = &actions[..]
        else {
            panic!("{actions:?}")
        };
        assert_eq!(agent.state, AgentState::Busy);
        assert_eq!(agent.waiting_on, None);
        assert!(!agent.wait_needs_a_person);
        assert_eq!(broadcast.state, Some(AgentState::Busy));
        assert!(broadcast.raw.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        let received: AgentHook = serde_json::from_str(&broadcast.raw).unwrap();
        assert_eq!(received.approvals_reviewer(), Some("auto_review"));
        assert_eq!(
            yinz_types::agent::hook_state(&received),
            Some(AgentState::Busy)
        );
    }
    for (name, tool) in [
        ("PreToolUse", "request_user_input"),
        ("Elicitation", "Bash"),
    ] {
        let mut hook = hook.clone();
        hook["hook_event_name"] = name.into();
        hook["tool_name"] = tool.into();
        hook["approvals_reviewer"] = "auto_review".into();
        let (event, _) = parse_hook_event("codex", hook.to_string()).unwrap();
        assert_eq!(
            yinz_types::agent::hook_state(&event),
            Some(AgentState::Waiting)
        );
        assert!(yinz_types::agent::waiting_needs_a_person(&event));
    }
}

fn assistant(id: Option<&str>, phase: &str, text: &str) -> String {
    format!(
        "{}\n",
        json!({"type":"response_item","payload":{
            "type":"message","role":"assistant","id":id,"phase":phase,
            "content":[{"type":"output_text","text":text}]
        }})
    )
}

#[test]
fn codex_messages_replay_completed_prose_in_turn_order_and_ignore_partial_writes() {
    let commentary = assistant(Some("m1"), "commentary", "checking 雪\n");
    let final_answer = assistant(None, "final_answer", "done");
    let contents = format!(
        "{META}{AUTO}{commentary}{}{}{}{}{}",
        json!({"type":"response_item","payload":{"type":"function_call_output","output":"secret"}})
            .to_string()
            + "\n",
        assistant(Some("reason"), "analysis", "reasoning"),
        final_answer,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"turn\"}}\n",
        assistant(Some("orphan"), "commentary", "not in a turn")
    );
    let (mut file, mut hook) = fixture(&contents);
    hook["hook_event_name"] = "PostToolUse".into();
    let (event, _) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(
        event
            .assistant_messages()
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["checking 雪\n", "done"]
    );
    assert!(event
        .assistant_messages()
        .iter()
        .all(|m| m.turn_id == "turn"));
    assert!(event.assistant_messages()[1].source_id.contains("offset:"));
    file.write_all(b"{\"type\":\"response_item\"").unwrap();
    let (partial, _) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(partial.assistant_messages(), event.assistant_messages());
    hook["session_id"] = "wrong".into();
    assert!(parse_hook_event("codex", hook.to_string())
        .unwrap()
        .0
        .assistant_messages()
        .is_empty());
}

#[test]
fn codex_long_turns_keep_their_boundary_and_forward_complete_ordered_batches() {
    let padding = json!({"type":"unused","text":"x".repeat(TAIL_BYTES as usize)});
    let (_file, hook) = fixture(&format!(
        "{META}{AUTO}{padding}\n{}",
        assistant(None, "commentary", "still in this turn")
    ));
    let (event, _) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(event.assistant_messages()[0].text, "still in this turn");
    assert!(!event.messages_omitted());
    let body: String = (0..100)
        .map(|n| {
            assistant(
                Some(&format!("m{n}")),
                "commentary",
                &"雪".repeat(OVERSIZE_CHARS / 25),
            )
        })
        .collect();
    let (_file, hook) = fixture(&format!("{META}{padding}\n{AUTO}{body}"));
    let mut cursor = None;
    let mut messages = Vec::new();
    let mut windows = 0;
    loop {
        let (reports, next) = codex_reports(&hook.to_string(), cursor).unwrap();
        windows += 1;
        cursor = next;
        let more = cursor.as_ref().unwrap().more;
        for (index, raw) in reports.iter().enumerate() {
            assert!(raw.len() <= HOOK_BROADCAST_MAX_BYTES);
            let (event, _) = parse_hook_event("codex", raw.clone()).unwrap();
            assert_eq!(event.archive_only(), index + 1 < reports.len());
            if more && !event.archive_only() {
                assert!(event.assistant_messages().is_empty());
            }
            assert!(!event.messages_omitted());
            messages.extend_from_slice(event.assistant_messages());
        }
        if !more {
            break;
        }
    }
    assert!(windows > 1);
    assert_eq!(messages.len(), 100);
    for (n, message) in messages.iter().enumerate() {
        assert_eq!(message.source_id, format!("session:m{n}"));
        assert!(!message.incomplete);
        assert_eq!(message.text, "雪".repeat(OVERSIZE_CHARS / 25));
    }
    let (reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    assert_eq!(reports.len(), 1);
    assert!(AgentHook::from_json(&reports[0])
        .unwrap()
        .assistant_messages()
        .is_empty());
}

#[test]
fn codex_incremental_reports_retry_partial_lines_and_split_one_long_reply() {
    let (mut file, mut hook) = fixture(&format!(
        "{META}{AUTO}{}",
        assistant(None, "commentary", "early")
    ));
    hook["hook_event_name"] = "Stop".into();
    let text = "雪\"\n".repeat(OVERSIZE_CHARS);
    let last = assistant(None, "final_answer", &text).replacen(
        '{',
        r#"{"timestamp":"1970-01-01T00:00:00.005Z","#,
        1,
    );
    let offset = file.as_file().metadata().unwrap().len();
    file.write_all(last.trim_end().as_bytes()).unwrap();
    let (reports, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    assert_eq!(
        AgentHook::from_json(&reports[0])
            .unwrap()
            .assistant_messages()[0]
            .text,
        "early"
    );
    file.write_all(b"\n").unwrap();
    let (mut reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    let stop = AgentHook::from_json(&reports.pop().unwrap()).unwrap();
    assert_eq!(stop.hook_event_name(), "Stop");
    let mut reply = String::new();
    for (index, raw) in reports.iter().enumerate() {
        assert!(raw.len() <= HOOK_BROADCAST_MAX_BYTES);
        let event = AgentHook::from_json(raw).unwrap();
        assert!(event.archive_only());
        assert_eq!(event.message_id().unwrap(), format!("offset:{offset}"));
        assert_eq!(event.message_created_at_ms(), Some(5));
        assert_eq!(event.index(), Some(index as u64));
        assert_eq!(event.final_batch(), Some(index + 1 == reports.len()));
        reply.push_str(event.delta().unwrap());
    }
    assert_eq!(reply, text);
}

#[test]
fn codex_messages_require_known_records_and_explicit_turn_boundaries() {
    for middle in [
        "{broken}\n".to_owned(),
        "{\"type\":\"turn_context\",\"payload\":{}}\n".to_owned(),
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_interrupted\"}}\n".to_owned(),
    ] {
        let (_file, hook) = fixture(&format!(
            "{META}{AUTO}{middle}{}",
            assistant(None, "commentary", "unattributed")
        ));
        assert!(parse_hook_event("codex", hook.to_string())
            .unwrap()
            .0
            .assistant_messages()
            .is_empty());
    }
    let (_file, hook) = fixture(&format!(
        "{META}{AUTO}{}{}",
        assistant(Some("one"), "commentary", "same"),
        AUTO.replace("turn\"", "second\"") + &assistant(Some("two"), "final_answer", "same")
    ));
    let messages = parse_hook_event("codex", hook.to_string())
        .unwrap()
        .0
        .assistant_messages()
        .to_vec();
    assert_eq!(messages.len(), 2);
    assert_ne!(messages[0].turn_id, messages[1].turn_id);
}

#[test]
fn display_message_bursts_only_broadcast_events_and_preserve_pruned_batch_metadata() {
    // Every assertion below is per-batch, so the burst is only as long as it takes to have a
    // run of pruned batches followed by the empty final one. Each oversize delta costs a
    // binary-search prune over a quarter-megabyte, which is not free in a debug build.
    const BATCHES: u64 = 8;
    for index in 0..BATCHES {
        let event = flat_hook(json!({
            "hook_event_name": "MessageDisplay",
            "session_id": "session",
            "turn_id": "turn",
            "message_id": "message",
            "index": index,
            "final": index == BATCHES - 1,
            "delta": if index == BATCHES - 1 {
            String::new()
        } else {
            "雪".repeat(OVERSIZE_CHARS)
        },
        }));
        let actions = hook_report_actions(
            "claude",
            yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            &event,
            serde_json::to_string(&event).unwrap(),
        );
        let [Action::AgentEvent(broadcast)] = &actions[..] else {
            panic!("display batches must not set pane state: {actions:?}")
        };
        assert_eq!(broadcast.state, None);
        assert_eq!(broadcast.detail, None);
        assert!(broadcast.raw.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        let received: AgentHook = serde_json::from_str(&broadcast.raw).unwrap();
        assert_eq!(received.turn_id(), event.turn_id());
        assert_eq!(received.message_id(), event.message_id());
        assert_eq!(received.index(), event.index());
        assert_eq!(received.final_batch(), event.final_batch());
        assert_eq!(received.message_incomplete(), index != BATCHES - 1);
    }
}

/// A Muse `Notification` fires when the agent needs approval, where Claude Code's
/// notification kinds are mostly not waits. It is translated to the unconditional
/// wait on the way in, so the record, the daemon's feed and a waited prompt all
/// read it the same way; everything else parses as the Claude Code shape it is.
#[test]
fn muse_notifications_are_translated_to_the_wait_they_name() {
    let notification = json!({
        "hook_event_name": "Notification",
        "session_id": "ses_1",
        "cwd": "/work",
        "model": "muse-spark",
        "permission_mode": "default",
        "message": "Allow `cargo build`?",
        "transcript_path": null,
    })
    .to_string();
    let (event, raw) = parse_hook_event("muse", notification).unwrap();
    assert_eq!(event.hook_event_name(), "Elicitation");
    assert_eq!(event.session_id(), "ses_1");
    assert_eq!(event.message_text(), Some("Allow `cargo build`?"));
    let raw_event: AgentHook = serde_json::from_str(&raw).unwrap();
    assert_eq!(raw_event, event);

    let actions = hook_report_actions(
        "muse",
        yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
        &event,
        raw,
    );
    let [Action::SetPaneAgent { agent, .. }, Action::AgentEvent(broadcast)] = &actions[..] else {
        panic!("an approval need sets the record and broadcasts: {actions:?}")
    };
    let agent = agent.as_ref().unwrap();
    assert_eq!(agent.kind, "muse");
    assert_eq!(
        agent.wait_reason,
        Some(yinz_types::agent::AgentWaitReason::Permission)
    );
    assert_eq!(agent.state, AgentState::Waiting);
    assert!(agent.wait_needs_a_person);
    assert_eq!(broadcast.kind, "muse");
    assert_eq!(broadcast.state, Some(AgentState::Waiting));

    // The rest of the feed parses untouched: a Claude Code shape under a muse kind.
    let submit = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "ses_1",
        "cwd": "/work",
        "prompt": "fix it",
        "turn_id": "turn_1",
        "permission_mode": "default",
        "transcript_path": null,
    })
    .to_string();
    let (event, unchanged) = parse_hook_event("muse", submit.clone()).unwrap();
    assert_eq!(event.hook_event_name(), "UserPromptSubmit");
    assert_eq!(event.turn_id(), Some("turn_1"));
    assert_eq!(unchanged, submit);
}

#[test]
fn agy_events_are_translated_and_enriched_from_transcript() {
    let mut transcript = tempfile::NamedTempFile::new().unwrap();
    writeln!(
        transcript,
        r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nfix authentication timeout\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime\n</ADDITIONAL_METADATA>"}}"#
    )
    .unwrap();
    writeln!(
        transcript,
        r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"I fixed the timeout in auth.rs."}}"#
    )
    .unwrap();

    // 1. PreInvocation at turn start (invocationNum == 0) translates to UserPromptSubmit and extracts prompt
    let (event, raw) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "PreInvocation",
            "conversationId": "agy-conv-1",
            "workspacePaths": ["/home/user/code"],
            "transcriptPath": transcript.path(),
            "invocationNum": 0,
            "stepIdx": 1,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.hook_event_name(), "UserPromptSubmit");
    assert_eq!(event.session_id(), "agy-conv-1");
    assert_eq!(event.cwd(), Some("/home/user/code"));
    assert_eq!(event.prompt_text(), Some("fix authentication timeout"));
    assert!(event.prompt_sha256().is_some());
    let raw_event: AgentHook = serde_json::from_str(&raw).unwrap();
    assert_eq!(raw_event, event);

    // 2. Stop translates to Stop and extracts last assistant message
    let (event, _) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "Stop",
            "conversationId": "agy-conv-1",
            "workspacePaths": ["/home/user/code"],
            "transcriptPath": transcript.path(),
            "terminationReason": "model_stop",
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.hook_event_name(), "Stop");
    assert_eq!(
        event.last_assistant_message(),
        Some("I fixed the timeout in auth.rs.")
    );

    // 3. PreToolUse with ask_question translates to Waiting state
    let (event, raw) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "PreToolUse",
            "conversationId": "agy-conv-1",
            "workspacePaths": ["/home/user/code"],
            "toolCall": {
                "name": "ask_question",
                "args": {
                    "questions": [{ "question": "Apply migration?" }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.hook_event_name(), "PreToolUse");
    let actions = hook_report_actions(
        "agy",
        yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(3)),
        &event,
        raw,
    );
    let [Action::SetPaneAgent { agent, .. }, Action::AgentEvent(broadcast)] = &actions[..] else {
        panic!("unexpected actions: {actions:?}");
    };
    assert_eq!(agent.as_ref().unwrap().state, AgentState::Waiting);
    assert_eq!(broadcast.state, Some(AgentState::Waiting));
}

#[test]
fn agy_last_assistant_message_is_bounded_to_current_turn() {
    let mut transcript = tempfile::NamedTempFile::new().unwrap();
    // Turn 1 completes successfully
    writeln!(
        transcript,
        r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nfirst request\n</USER_REQUEST>"}}"#
    )
    .unwrap();
    writeln!(
        transcript,
        r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"first turn answer"}}"#
    )
    .unwrap();

    // Turn 2: User prompt submitted, but fails before any PLANNER_RESPONSE
    writeln!(
        transcript,
        r#"{{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nresumed request that fails\n</USER_REQUEST>"}}"#
    )
    .unwrap();

    let (event, _) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "Stop",
            "conversationId": "agy-conv-1",
            "workspacePaths": ["/home/user/code"],
            "transcriptPath": transcript.path(),
            "terminationReason": "error",
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.hook_event_name(), "StopFailure");
    assert_eq!(event.last_assistant_message(), None);

    // If Turn 2 later produces a PLANNER_RESPONSE, it should be extracted
    writeln!(
        transcript,
        r#"{{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"second turn answer"}}"#
    )
    .unwrap();

    let (event, _) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "Stop",
            "conversationId": "agy-conv-1",
            "workspacePaths": ["/home/user/code"],
            "transcriptPath": transcript.path(),
            "terminationReason": "model_stop",
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.hook_event_name(), "Stop");
    assert_eq!(event.last_assistant_message(), Some("second turn answer"));

    writeln!(
        transcript,
        "{}",
        json!({
            "step_index": 4, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "  "
        })
    )
    .unwrap();
    let (event, _) = parse_hook_event(
        "agy",
        json!({
            "hook_event_name": "Stop",
            "conversationId": "agy-conv-1",
            "transcriptPath": transcript.path(),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(event.last_assistant_message(), None);
}

#[test]
fn agy_prompt_preserves_request_delimiters_in_submitted_prompt() {
    let test_prompts = [
        "Explain the </USER_REQUEST> closing tag",
        "Explain the <USER_REQUEST> opening tag",
        "<USER_REQUEST>nested</USER_REQUEST> and more </USER_REQUEST>",
        "prompt ending with </USER_REQUEST>",
        "Explain </USER_REQUEST> and how <ADDITIONAL_METADATA> works",
    ];

    for expected_prompt in test_prompts {
        let mut transcript = tempfile::NamedTempFile::new().unwrap();
        // Transcript contains the wrapper, the prompt containing literal delimiters,
        // and trailing metadata sections.
        let record = json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "content": format!(
                "<USER_REQUEST>\n{expected_prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime: 2026-10-01\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nmodel\n</USER_SETTINGS_CHANGE>"
            )
        });
        writeln!(transcript, "{record}").unwrap();

        let (event, raw) = parse_hook_event(
            "agy",
            json!({
                "hook_event_name": "PreInvocation",
                "conversationId": "agy-conv-1",
                "workspacePaths": ["/home/user/code"],
                "transcriptPath": transcript.path(),
                "invocationNum": 0,
                "stepIdx": 1,
            })
            .to_string(),
        )
        .unwrap();

        assert_eq!(event.hook_event_name(), "UserPromptSubmit");
        assert_eq!(
            event.prompt_text(),
            Some(expected_prompt),
            "Extracted prompt must match original prompt without truncating at delimiters"
        );
        let expected_sha256 = yinz_types::agent::control::prompt_sha256(expected_prompt);
        assert_eq!(
            event.prompt_sha256(),
            Some(expected_sha256.as_str()),
            "Fingerprint must match full submitted prompt"
        );

        // Verify PromptObservation accepts the prompt as Submitted instead of Interrupted
        let mut observation = yinz_types::agent::control::PromptObservation::new(
            "agy",
            "agy-conv-1",
            expected_prompt,
        );
        let agent_event = yinz_types::agent::AgentEvent::from_hook(
            "agy",
            yinz_types::internal_ids::TerminalId::new(1),
            &event,
            raw,
        );
        assert_eq!(
            observation.observe(&agent_event, Some(&event)),
            Some(yinz_types::agent::control::AgentOutcome::Submitted),
            "PromptObservation must report Submitted when prompt delimiters are preserved"
        );
    }
}

#[test]
fn agy_script_envelopes_require_an_event_string_and_object_payload() {
    for raw in [
        r#"["Stop"]"#,
        r#"["Stop", {}, {}]"#,
        r#"[null, {}]"#,
        r#"["Stop", null]"#,
        r#"["Stop", []]"#,
        r#"["Stop", "payload"]"#,
    ] {
        assert!(parse_hook_event("agy", raw.into()).is_err(), "{raw}");
    }
    let (event, _) = parse_hook_event("agy", r#"["Stop", {}]"#.into()).unwrap();
    assert_eq!(event.hook_event_name(), "Stop");
    let raw = r#"["Stop", {"hook_event_name":"PostToolUse","session_id":"conversation","future_field":true}]"#;
    let (event, normalized) = parse_hook_event("agy", raw.into()).unwrap();
    assert_eq!(event.hook_event_name(), "PostToolUse");
    assert_eq!(event.session_id(), "conversation");
    assert_eq!(
        serde_json::from_str::<Value>(&normalized).unwrap()["future_field"],
        true
    );
}

#[test]
fn agy_native_submissions_and_normalized_confirmations_round_trip() {
    let (submission, normalized) = parse_hook_event(
        "agy",
        serde_json::json!({
            "hook_event_name":"PreInvocation", "conversationId":"conversation", "initialNumSteps":3,
            "invocationNum":0
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(submission.prompt_id(), Some("conversation:3"));
    assert_eq!(submission.turn_id(), Some("3"));
    assert_eq!(parse_hook_event("agy", normalized).unwrap().0, submission);
    for complete in [false, true] {
        let confirmation = with_fields(
            &submission,
            json!({
                "hook_event_name": "Stop",
                "_yinz_agy_turn_complete": complete,
                "last_assistant_message": "final answer",
            }),
        );
        let json = serde_json::to_string(&confirmation).unwrap();
        let (parsed, raw) = parse_hook_event("agy", json).unwrap();
        assert_eq!(parsed, confirmation);
        assert_eq!(parse_hook_event("agy", raw).unwrap().0, confirmation);
    }
}

#[test]
fn tool_payload_survives_host_normalization_and_broadcast_pruning() {
    for provider in ["claude", "codex", "muse", "pi", "custom"] {
        let raw = json!({"hook_event_name":"PostToolUse", "session_id":"s", "tool_use_id":"c", "tool_name":"shell", "agent_id":"worker", "tool_response":{"text":"雪".repeat(200000), "password":"must-not-persist"}}).to_string();
        let (event, raw) = parse_hook_event(provider, raw).unwrap();
        let capture = event.tool_capture().cloned().unwrap();
        let mut bounded = event.broadcast_json(raw);
        assert!(bounded.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        for _ in 0..2 {
            let (decoded, raw) = parse_hook_event(provider, bounded).unwrap();
            assert_eq!(decoded.tool_capture(), Some(&capture), "{provider}");
            let serialized: AgentHook = serde_json::from_str(&raw).unwrap();
            assert_eq!(serialized.tool_capture(), Some(&capture), "{provider}");
            bounded = decoded.broadcast_json(raw);
            assert!(bounded.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        }
        assert!(!capture.text().contains("must-not-persist"));
    }
}

#[test]
fn forwarding_preserves_redacted_payload_at_serialized_limit() {
    let raw = json!({
        "hook_event_name":"PostToolUse", "tool_name":"shell", "tool_use_id":"call",
        "tool_response":format!("PASSWORD=a {}", "x".repeat(65_413))
    })
    .to_string();
    let (event, raw) = parse_hook_event("codex", raw).unwrap();
    let capture = event.tool_capture().cloned().unwrap();
    let output = capture.output.as_ref().unwrap();
    assert!(output.redacted);
    assert!(!output.truncated);
    assert_eq!(serde_json::to_vec(output).unwrap().len(), 64 * 1024);
    let mut bounded = event.broadcast_json(raw);
    for _ in 0..2 {
        let (decoded, raw) = parse_hook_event("codex", bounded).unwrap();
        let forwarded = decoded.tool_capture().unwrap();
        assert_eq!(forwarded.output.as_ref().unwrap().text.len(), 65_424);
        assert_eq!(forwarded, &capture);
        let serialized: AgentHook = serde_json::from_str(&raw).unwrap();
        assert_eq!(serialized.tool_capture(), Some(&capture));
        bounded = decoded.broadcast_json(raw);
    }
}

#[test]
fn malformed_tool_metadata_diagnostics_do_not_quote_payload_values() {
    let raw = json!({"hook_event_name":"PostToolUse", "tool_name":"shell", "duration_ms":"confidential-value"});
    let error = parse_hook_event("claude", raw.to_string())
        .unwrap_err()
        .to_string();
    assert!(!error.contains("confidential-value"));
    assert!(error.contains("bytes"));
}

#[test]
fn supplied_tool_captures_are_bounded_and_sanitized_before_broadcast() {
    use yinz_types::agent::{
        report::{AgentReport, AgentReportState},
        tool_capture::Payload,
        AgentEvent,
    };
    use yinz_types::{
        internal_ids::{ProcessId, TerminalId},
        pane_id::PaneId,
    };

    let (mut hook, _) = parse_hook_event(
        "codex",
        json!({"hook_event_name":"PostToolUse", "session_id":"s", "tool_name":"shell",
            "tool_use_id":"call", "agent_id":"worker", "tool_response":{"exit_code":1}})
        .to_string(),
    )
    .unwrap();
    // Forwarded hooks may no longer carry the evidence used to prepare the capture.
    hook.tool_mut().tool_response = HookField::Absent;
    hook.prompt_mut().prompt = HookField::Set("prose".repeat(100000));
    let mut capture = hook.tool_capture().cloned().unwrap();
    let identity = capture.identity.clone();
    let metadata = format!(
        "\x1b[31mPASSWORD=metadata-secret\x1b[0m {}",
        "\"\\雪".repeat(10000)
    );
    capture.name = metadata.clone();
    capture.call_id = Some(metadata.clone());
    capture.turn_id = Some(metadata.clone());
    capture.worker_id = Some(metadata.clone());
    capture.parent_call_id = Some(metadata.clone());
    capture.source_event = metadata;
    capture.arguments = Some(Payload {
        text: json!({"nested":{"api_key":"argument-secret"},
            "image":{"type":"image", "data":"image-body"},
            "text":"\"\\雪\t".repeat(30000)})
        .to_string(),
        format: "json".into(),
        original_bytes: 1_000_000,
        redacted: false,
        truncated: false,
        attachments_omitted: false,
    });
    capture.output = Some(Payload {
        text: format!(
            "\x1b[31mPASSWORD=output-secret\x1b[0m {}",
            "x".repeat(300 * 1024)
        ),
        format: "text".into(),
        original_bytes: 1_000_000,
        redacted: false,
        truncated: false,
        attachments_omitted: true,
    });
    capture.error = Some(Payload {
        text: format!("PASSWORD=error-secret {}", "\"\\雪\t".repeat(30000)),
        format: "untrusted-format".repeat(30000),
        original_bytes: 1_000_000,
        redacted: true,
        truncated: true,
        attachments_omitted: false,
    });
    hook.tool_mut().tool_capture = HookField::Set(capture.into());

    for provider in ["claude", "codex", "muse", "pi", "agy", "custom"] {
        let (event, raw) =
            parse_hook_event(provider, serde_json::to_string(&hook).unwrap()).unwrap();
        let capture = event.tool_capture().unwrap();
        assert_eq!(capture.identity, identity);
        assert_eq!(capture.status, "failed");
        assert!(!capture.output_unavailable);
        assert!(capture.metadata_redacted && capture.metadata_truncated);
        for field in [
            Some(&capture.name),
            capture.call_id.as_ref(),
            capture.turn_id.as_ref(),
            capture.worker_id.as_ref(),
            capture.parent_call_id.as_ref(),
            Some(&capture.source_event),
        ] {
            assert!(serde_json::to_vec(field.unwrap()).unwrap().len() <= 512);
        }
        for (payload, limit) in [
            (&capture.arguments, 16 * 1024),
            (&capture.output, 64 * 1024),
            (&capture.error, 8 * 1024),
        ] {
            let payload = payload.as_ref().unwrap();
            assert!(serde_json::to_vec(payload).unwrap().len() <= limit);
            assert_eq!(payload.original_bytes, 1_000_000);
            assert!(payload.redacted && payload.truncated);
            assert!(matches!(payload.format.as_str(), "json" | "text"));
        }
        assert!(capture.arguments.as_ref().unwrap().attachments_omitted);
        assert!(capture.output.as_ref().unwrap().attachments_omitted);
        let text = capture.text();
        for forbidden in [
            "metadata-secret",
            "argument-secret",
            "output-secret",
            "error-secret",
            "image-body",
            "\x1b",
            "[31m",
        ] {
            assert!(!text.contains(forbidden), "{provider}: {forbidden}");
        }
        let serialized: AgentHook = serde_json::from_str(&raw).unwrap();
        assert_eq!(serialized.tool_capture(), Some(capture));
        let mut bounded = event.broadcast_json(raw);
        assert!(bounded.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        for _ in 0..2 {
            let (decoded, raw) = parse_hook_event(provider, bounded).unwrap();
            assert_eq!(decoded.tool_capture(), Some(capture), "{provider}");
            bounded = decoded.broadcast_json(raw);
        }
        let report = AgentReport {
            report_id: uuid::Uuid::new_v4().to_string(),
            pane_id: PaneId::Terminal(TerminalId::new(1)),
            state: AgentReportState::Unchanged,
            event: Some(AgentEvent::from_hook(
                provider,
                TerminalId::new(1),
                &event,
                bounded,
            )),
            trace: false,
            process_id: ProcessId::new(1),
            kind: provider.into(),
        };
        crate::report::validate_report(&report).unwrap();
    }
}

#[test]
fn supplied_tool_capture_identity_and_status_errors_do_not_quote_values() {
    let (_, raw) = parse_hook_event(
        "codex",
        json!({"hook_event_name":"PostToolUse", "tool_name":"shell", "tool_use_id":"call"})
            .to_string(),
    )
    .unwrap();
    for field in ["identity", "status"] {
        let mut hook: Value = serde_json::from_str(&raw).unwrap();
        hook["tool_capture"][field] = "confidential-value".repeat(30000).into();
        for provider in ["claude", "codex"] {
            let Err(error) = parse_hook_event(provider, hook.to_string()) else {
                panic!("invalid capture must be rejected");
            };
            let error = error.to_string();
            assert!(!error.contains("confidential-value"));
            assert!(error.contains("tool capture"));
        }
    }
}

#[test]
fn claude_native_notification_facts_survive_pruning_and_relay() {
    for (tool, response) in [
        ("Bash", json!({"backgroundTaskId":"task"})),
        (
            "Agent",
            json!({"isAsync":true,"status":"async_launched","agentId":"task"}),
        ),
    ] {
        let native = json!({"hook_event_name":"PostToolUse", "session_id":"conversation", "prompt_id":"launch",
            "tool_use_id":"tool", "tool_name":tool, "tool_response":response, "message":"雪".repeat(OVERSIZE_CHARS)});
        let (event, raw) = parse_hook_event("claude", native.to_string()).unwrap();
        let facts = event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .unwrap();
        assert_eq!(facts.launches[0].task, "task");
        assert_eq!(
            event
                .pruned_to(0)
                .claude()
                .and_then(|claude| claude.notifications.get())
                .map(|checked| checked.parsed()),
            Some(&facts)
        );
        let forwarded = prune_for_forward("claude", raw).unwrap();
        assert!(forwarded.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        let forwarded: AgentHook = serde_json::from_str(&forwarded).unwrap();
        assert_eq!(
            forwarded
                .claude()
                .and_then(|claude| claude.notifications.get())
                .map(|checked| checked.parsed().clone()),
            Some(facts)
        );
        assert!(forwarded.tool_response().is_none());
    }
}

#[test]
fn claude_native_notification_mapping_rejects_unsupported_or_invalid_launches() {
    for patch in [
        json!({"tool_name":"Task"}),
        json!({"is_error":true}),
        json!({"agent_id":"worker"}),
        json!({"tool_response":{}}),
        json!({"hook_event_name":"PreToolUse"}),
    ] {
        let mut native = json!({"hook_event_name":"PostToolUse", "session_id":"conversation", "prompt_id":"launch",
            "tool_use_id":"tool", "tool_name":"Bash", "tool_response":{"backgroundTaskId":"task"}});
        native
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (event, _) = parse_hook_event("claude", native.to_string()).unwrap();
        assert!(event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .is_none());
    }
    for task in ["".to_owned(), "x".repeat(257), "task with space".into()] {
        let native = json!({"hook_event_name":"PostToolUse", "prompt_id":"launch", "tool_use_id":"tool",
            "tool_name":"Bash", "tool_response":{"backgroundTaskId":task}});
        let (event, _) = parse_hook_event("claude", native.to_string()).unwrap();
        let facts = event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .unwrap();
        assert!(facts.unavailable);
        assert!(facts.launches.is_empty());
    }
}

#[test]
fn claude_cancellation_requires_exact_successful_local_result_and_snapshots_are_positive() {
    let native = json!({"hook_event_name":"PostToolUse", "session_id":"conversation", "prompt_id":"cancel", "tool_use_id":"stop-tool",
        "tool_name":"TaskStop", "tool_input":{"task_id":"task"},
        "tool_response":{"task_id":"task","task_type":"local_bash","command":"private"}});
    let (event, _) = parse_hook_event("claude", native.to_string()).unwrap();
    assert_eq!(
        event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .unwrap()
            .cancellation
            .unwrap()
            .task,
        "task"
    );
    for patch in [
        json!({"tool_response":{"task_id":"task","task_type":"local_bash"}}),
        json!({"tool_input":{"task_id":"tas"}}),
        json!({"is_error":true}),
        json!({"tool_response":{"task_id":"task","task_type":"local_agent","command":"private"}}),
    ] {
        let mut rejected = native.clone();
        rejected
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (event, _) = parse_hook_event("claude", rejected.to_string()).unwrap();
        assert!(event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .as_ref()
            .is_none_or(|e| e.cancellation.is_none()));
    }
    let (event, _) = parse_hook_event(
        "claude",
        json!({"hook_event_name":"Stop", "background_tasks":[
        {"id":"task", "type":"local_bash", "status":"running"}]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        event
            .pruned_to(0)
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .unwrap()
            .tasks
            .len(),
        1
    );
}

#[test]
fn claude_stop_snapshot_distinguishes_empty_from_missing_or_malformed() {
    let stop = |patch: serde_json::Value| {
        let mut raw = json!({"hook_event_name":"Stop", "session_id":"conversation",
            "prompt_id":"prompt"});
        raw.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        parse_hook_event("claude", raw.to_string())
            .unwrap()
            .0
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
    };
    // Empty is Claude's positive "nothing in flight" answer, not missing evidence.
    let empty = stop(json!({"background_tasks":[]})).unwrap();
    assert!(empty.snapshot && empty.tasks.is_empty() && !empty.unavailable);
    let listed = stop(json!({"background_tasks":[
        {"id":"bsi01ktyo", "type":"local_bash", "status":"running"}]}))
    .unwrap();
    assert!(listed.snapshot);
    assert_eq!(listed.tasks[0].id, "bsi01ktyo");
    // Survives the reporter's serialization into the screen's hook.
    let (_, json) = parse_hook_event(
        "claude",
        json!({"hook_event_name":"Stop", "session_id":"conversation", "background_tasks":[]})
            .to_string(),
    )
    .unwrap();
    let event: AgentHook = serde_json::from_str(&json).unwrap();
    assert!(
        event
            .claude()
            .and_then(|claude| claude.notifications.get())
            .map(|checked| checked.parsed().clone())
            .unwrap()
            .snapshot
    );
    assert!(stop(json!({})).is_none_or(|e| !e.snapshot));
    for malformed in [
        json!({"background_tasks":[{"id":"task", "type":"local_bash"}]}),
        json!({"background_tasks":[{"id":"bad id", "type":"local_bash", "status":"running"}]}),
        json!({"background_tasks":(0..=yinz_types::agent::claude_notifications::MAX_FACTS)
            .map(|i| json!({"id":format!("t{i}"), "type":"local_bash", "status":"running"}))
            .collect::<Vec<_>>()}),
    ] {
        let evidence = stop(malformed).unwrap();
        assert!(evidence.unavailable && !evidence.snapshot);
    }
    // Worker and served Stops never describe the root session's in-flight list.
    assert!(stop(json!({"agent_id":"worker", "background_tasks":[]})).is_none());
    assert!(stop(json!({"session_id":"served:x", "background_tasks":[]})).is_none());
    let mut native = json!({"hook_event_name":"PostToolUse", "background_tasks":[]});
    native["session_id"] = "conversation".into();
    assert!(parse_hook_event("claude", native.to_string())
        .unwrap()
        .0
        .claude()
        .and_then(|claude| claude.notifications.get())
        .map(|checked| checked.parsed().clone())
        .is_none_or(|e| !e.snapshot));
}

#[test]
fn secret_question_result_is_removed_before_archiving() {
    let raw = json!({"hook_event_name":"PostToolUse","tool_name":"request_user_input","session_id":"s",
        "tool_input":{"questions":[{"id":"x","isSecret":true}]},
        "tool_response":{"answers":{"x":{"answers":["fixture-private-value"]}}}});
    let (event, normalized) = parse_hook_event("codex", raw.to_string()).unwrap();
    assert!(event.tool_response().is_none());
    assert!(!normalized.contains("fixture-private-value"));
}

#[test]
fn failed_question_diagnostic_is_archived_only_for_nonsecret_groups() {
    let sentinel = "fixture-private-diagnostic";
    for flag in ["is_secret", "isSecret"] {
        for secret in [true, false] {
            let raw = json!({"hook_event_name":"PostToolUseFailure","tool_name":"request_user_input",
                "session_id":"s","tool_input":{"questions":[{"id":"public"},{"id":"x",flag:secret}]},
                "error":sentinel});
            let (event, normalized) = parse_hook_event("codex", raw.to_string()).unwrap();
            let capture = yinz_types::agent::tool_capture::prepare("codex", &event).unwrap();
            assert_eq!(capture.status, "failed");
            assert_eq!(event.error().is_some(), !secret);
            assert_eq!(capture.error.is_some(), !secret);
            assert_eq!(normalized.contains(sentinel), !secret);
        }
    }
}

#[test]
fn retired_provider_only_accepts_flat_reports() {
    let raw = r#"{"hook_event_name":"Stop","session_id":"saved"}"#;
    assert_eq!(
        crate::hooks::parse_hook_event("opencode", raw.into())
            .unwrap()
            .1,
        raw
    );
    assert!(crate::hooks::parse_hook_event(
        "opencode",
        r#"{"type":"session.created","properties":{}}"#.into()
    )
    .is_err());
}

#[test]
fn codex_completed_item_continues_beyond_one_archive_stream() {
    let text = "雪".repeat(yinz_types::agent::MESSAGE_STREAM_BYTES / 3 + 8);
    let item = json!({"type":"agentMessage","id":"item","text":text,"phase":"final_answer"});
    let reports = codex_item_reports("session", "turn", &item).unwrap();
    let observed = reports[0]["message_created_at_ms"].as_i64().unwrap();
    let mut actual = String::new();
    let mut ids = Vec::new();
    for report in reports {
        let raw = report.to_string();
        assert!(raw.len() <= HOOK_BROADCAST_MAX_BYTES);
        let event = AgentHook::from_json(&raw).unwrap();
        assert_eq!(event.message_created_at_ms(), Some(observed));
        if event.index() == Some(0) {
            ids.push(event.message_id().unwrap().to_owned());
        }
        actual.push_str(event.delta().unwrap());
    }
    assert_eq!(ids, ["item", "item:part:1"]);
    assert_eq!(actual, text);
}

#[test]
fn codex_incremental_interrupted_turn_backfills_before_discardable_tool_hook() {
    let line = assistant(None, "commentary", "before Esc");
    let (mut file, mut hook) = fixture(&format!("{META}{AUTO}{}", line.trim_end()));
    hook["hook_event_name"] = json!("Interrupt");
    let (reports, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    assert_eq!(reports.len(), 1);
    assert!(AgentHook::from_json(&reports[0])
        .unwrap()
        .assistant_messages()
        .is_empty());

    writeln!(file).unwrap();
    hook["hook_event_name"] = json!("PostToolUse");
    let (reports, cursor) = codex_reports(&hook.to_string(), cursor).unwrap();
    let [archive, late] = reports.as_slice() else {
        panic!("expected separate backfill")
    };
    let archived = AgentHook::from_json(archive).unwrap();
    assert!(archived.archive_only());
    assert_eq!(archived.state_for("codex"), None);
    assert_eq!(archived.assistant_messages().len(), 1);
    assert_eq!(archived.assistant_messages()[0].turn_id, "turn");
    assert_eq!(archived.assistant_messages()[0].text, "before Esc");
    let late = AgentHook::from_json(late).unwrap();
    assert_eq!(late.hook_event_name(), "PostToolUse");
    assert!(late.assistant_messages().is_empty());

    hook["turn_id"] = json!("next");
    hook["hook_event_name"] = json!("UserPromptSubmit");
    let (reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    assert_eq!(reports.len(), 1);
    assert!(AgentHook::from_json(&reports[0])
        .unwrap()
        .assistant_messages()
        .is_empty());
}

#[test]
fn codex_incremental_marks_clipped_stops_with_or_without_backfill() {
    let (mut file, mut hook) = fixture(&format!("{META}{AUTO}"));
    let text = "a".repeat(300 * 1024);
    hook["hook_event_name"] = json!("Stop");
    hook["last_assistant_message"] = json!(text);
    let mut cursor = None;
    for state in ["empty", "partial", "complete", "replay", "unavailable"] {
        match state {
            "partial" => write!(
                file,
                "{}",
                assistant(None, "final_answer", &text).trim_end()
            )
            .unwrap(),
            "complete" => writeln!(file).unwrap(),
            "unavailable" => hook["transcript_path"] = Value::Null,
            _ => {},
        }
        let (mut reports, next) = codex_reports(&hook.to_string(), cursor).unwrap();
        cursor = next;
        let raw = reports.pop().unwrap();
        assert!(raw.len() <= HOOK_BROADCAST_MAX_BYTES);
        let stop = AgentHook::from_json(&raw).unwrap();
        assert!(stop.message_incomplete(), "{state}");
        assert_eq!(stop.state_for("codex"), Some(AgentState::Idle));
        assert!(stop.last_assistant_message().unwrap().len() < text.len());
        let mut answer = String::new();
        let digest = yinz_types::agent::message_sha256(&text);
        for (index, raw) in reports.iter().enumerate() {
            assert!(raw.len() <= HOOK_BROADCAST_MAX_BYTES);
            let (event, _) = parse_hook_event("codex", raw.clone()).unwrap();
            assert!(event.archive_only());
            assert_eq!(event.state_for("codex"), None);
            assert_eq!(event.turn_id(), Some("turn"));
            assert_eq!(event.message_sha256(), Some(digest.as_str()));
            assert_eq!(event.index(), Some(index as u64));
            assert_eq!(event.final_batch(), Some(index + 1 == reports.len()));
            if state == "complete" {
                assert_eq!(event.source(), None);
            } else {
                assert_eq!(event.source(), Some("codex-stop"));
                assert_eq!(event.message_id(), Some(digest.as_str()));
            }
            answer.push_str(event.delta().unwrap());
        }
        assert_eq!(answer, text, "{state}");
    }
    hook["agent_id"] = json!("worker");
    assert_eq!(codex_reports(&hook.to_string(), None).unwrap().0.len(), 1);
}

// Sanitized API-key rollout. No quota or session price accompanies the counts.
const TOKEN_COUNT: &str = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":120,"cached_input_tokens":80,"output_tokens":30,"reasoning_output_tokens":10,"total_tokens":150},"last_token_usage":{"total_tokens":25},"model_context_window":200000},"rate_limits":null}}
"#;

#[test]
fn codex_session_usage_replaces_counts_across_turns_and_resume() {
    let (mut file, hook) = fixture(&format!("{META}{AUTO}{TOKEN_COUNT}{TOKEN_COUNT}"));
    let (direct, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(direct.approvals_reviewer(), Some("auto_review"));
    let usage = direct.session_usage().unwrap();
    assert_eq!(usage.total_tokens, 150);
    assert_eq!(usage.input_tokens, Some(120));
    assert_eq!(usage.output_tokens, Some(30));
    assert_eq!(usage.cached_input_tokens, Some(80));
    assert_eq!(usage.reasoning_tokens, Some(10));
    assert!(usage.cost.is_none());
    assert_eq!(
        AgentHook::from_json(&raw).unwrap().session_usage(),
        Some(usage)
    );

    let (reports, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    let native = AgentHook::from_json(reports.last().unwrap()).unwrap();
    assert_eq!(native.session_usage(), Some(usage));
    assert_eq!(native.approvals_reviewer(), Some("auto_review"));
    let next = TOKEN_COUNT.replace("120", "220").replace("150", "250");
    write!(
        file,
        "{}{}{}",
        AUTO.replace(r#""turn""#, r#""second""#),
        TOKEN_COUNT.replace("120", "1"),
        next.trim_end()
    )
    .unwrap();
    let mut stop = json!({"hook_event_name":"Stop","session_id":"session","turn_id":"second",
        "transcript_path":file.path()});
    let (reports, cursor) = codex_reports(&stop.to_string(), cursor).unwrap();
    assert_eq!(
        AgentHook::from_json(&reports[0]).unwrap().session_usage(),
        Some(usage)
    );
    writeln!(file).unwrap();
    let (reports, _) = codex_reports(&stop.to_string(), cursor).unwrap();
    let native = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(native.hook_event_name(), "Stop");
    assert_eq!(native.session_usage().unwrap().total_tokens, 250);
    stop["session_usage"] = json!({"total_tokens":250,
        "cost":{"micros":4200,"currency":"USD","estimated":false}});
    let (direct, raw) = parse_hook_event("codex", stop.to_string()).unwrap();
    let priced = direct.session_usage().unwrap();
    assert_eq!(priced.cost.as_ref().unwrap().micros, 4200);
    assert_eq!(
        AgentHook::from_json(&raw).unwrap().session_usage(),
        direct.session_usage()
    );
    let (reports, _) = codex_reports(&stop.to_string(), None).unwrap();
    assert_eq!(
        AgentHook::from_json(&reports[0]).unwrap().session_usage(),
        direct.session_usage()
    );
}

#[test]
fn codex_worker_saves_verified_usage_for_root_stop_at_eof() {
    let (_file, mut hook) = fixture(&format!("{META}{AUTO}{TOKEN_COUNT}"));
    hook["agent_id"] = json!("worker");
    let (reports, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    assert!(serde_json::from_str::<Value>(&reports[0]).unwrap()["session_usage"].is_null());

    hook.as_object_mut().unwrap().remove("agent_id");
    hook["hook_event_name"] = json!("Stop");
    let cursor = serde_json::from_str(&serde_json::to_string(&cursor).unwrap()).unwrap();
    let (reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    let root = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(root.session_usage().unwrap().total_tokens, 150);
}

#[test]
fn codex_priced_stop_survives_a_lagging_transcript() {
    let (mut file, mut hook) = fixture(&format!("{META}{AUTO}{TOKEN_COUNT}"));
    let (_, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    let next = TOKEN_COUNT.replace("120", "220").replace("150", "250");
    write!(file, "{}", next.trim_end()).unwrap();
    hook["hook_event_name"] = json!("Stop");
    hook["session_usage"] = json!({"total_tokens":250,
        "cost":{"micros":4200,"currency":"USD","estimated":false}});
    let expected = AgentHook::from_json(&hook.to_string()).unwrap();
    let (direct, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
    assert_eq!(direct.session_usage(), expected.session_usage());
    let (reports, cursor) = codex_reports(&hook.to_string(), cursor).unwrap();
    for report in [&raw, &reports[0]] {
        assert_eq!(
            AgentHook::from_json(report).unwrap().session_usage(),
            expected.session_usage()
        );
    }

    hook.as_object_mut().unwrap().remove("session_usage");
    let cursor = serde_json::from_str(&serde_json::to_string(&cursor).unwrap()).unwrap();
    let (reports, cursor) = codex_reports(&hook.to_string(), cursor).unwrap();
    assert_eq!(
        AgentHook::from_json(&reports[0]).unwrap().session_usage(),
        expected.session_usage()
    );
    writeln!(file).unwrap();
    let (reports, cursor) = codex_reports(&hook.to_string(), cursor).unwrap();
    let caught_up = AgentHook::from_json(&reports[0]).unwrap();
    let usage = caught_up.session_usage().unwrap();
    assert_eq!(usage.input_tokens, Some(220));
    assert_eq!(usage.cost.as_ref().unwrap().micros, 4200);

    write!(file, "{}", next.replace("220", "320").replace("250", "350")).unwrap();
    let (reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    let later = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(later.session_usage().unwrap().total_tokens, 350);
    assert!(later.session_usage().unwrap().cost.is_none());
}

#[test]
fn codex_session_usage_requires_a_verified_root_and_cumulative_counts() {
    for (record, fields) in [
        (TOKEN_COUNT.to_owned(), json!({"session_id":"other"})),
        (TOKEN_COUNT.to_owned(), json!({"agent_id":"worker"})),
        (TOKEN_COUNT.replace("total_token_usage", "other"), json!({})),
        (TOKEN_COUNT.replace("120", "null"), json!({})),
    ] {
        let (_file, mut hook) = fixture(&format!("{META}{AUTO}{record}"));
        hook.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let (direct, raw) = parse_hook_event("codex", hook.to_string()).unwrap();
        assert!(direct.session_usage().is_none());
        let (reports, _) = codex_reports(&hook.to_string(), None).unwrap();
        for report in [&raw, &reports[0]] {
            let event = AgentHook::from_json(report).unwrap();
            assert_eq!(event.hook_event_name(), "PermissionRequest");
            assert!(event.session_usage().is_none());
        }
    }
}

#[test]
fn codex_incremental_skips_oversized_tool_lines_in_resumable_windows() {
    let (mut file, mut hook) = fixture(&format!("{META}{AUTO}{TOKEN_COUNT}"));
    hook["hook_event_name"] = json!("Stop");
    file.write_all(&vec![b'x'; 2 * TAIL_BYTES as usize])
        .unwrap();
    // Even a valid record at the next window boundary is part of the tool line.
    write!(
        file,
        "{}{}",
        assistant(None, "commentary", "tool"),
        assistant(None, "final_answer", "visible")
    )
    .unwrap();
    let (reports, cursor) = codex_reports(&hook.to_string(), None).unwrap();
    assert!(cursor.as_ref().unwrap().more);
    assert_eq!(reports.len(), 1);
    let cursor = serde_json::from_str(&serde_json::to_string(&cursor).unwrap()).unwrap();
    let (reports, _) = codex_reports(&hook.to_string(), cursor).unwrap();
    let event = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(event.assistant_messages().len(), 1);
    assert_eq!(event.assistant_messages()[0].text, "visible");
    assert_eq!(event.session_usage().unwrap().total_tokens, 150);
}

#[test]
fn codex_incremental_expired_budget_preserves_permission_and_retry_position() {
    let (_file, hook) = fixture(&format!(
        "{META}{AUTO}{}",
        assistant(None, "commentary", "pending")
    ));
    let raw = hook.to_string();
    let (reports, cursor) =
        codex_reports_until(&raw, None, Some(std::time::Instant::now())).unwrap();
    assert_eq!(reports.len(), 1);
    let native = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(native.hook_event_name(), "PermissionRequest");
    assert!(native.assistant_messages().is_empty());
    assert!(native.transcript_path().is_none());
    let (reports, _) = codex_reports(&raw, cursor).unwrap();
    assert_eq!(reports.len(), 2);
    let archive = AgentHook::from_json(&reports[0]).unwrap();
    assert_eq!(archive.assistant_messages()[0].text, "pending");
    let native = AgentHook::from_json(&reports[1]).unwrap();
    assert_eq!(native.approvals_reviewer(), Some("auto_review"));
}

#[test]
fn session_usage_survives_forwarding_and_broadcast_pruning() {
    for prose in ["ok".into(), "雪".repeat(OVERSIZE_CHARS)] {
        let raw = json!({"hook_event_name":"Stop","session_id":"root",
            "last_assistant_message":prose,"session_usage":{"total_tokens":42}})
        .to_string();
        let forwarded = prune_for_forward("demo-agent", raw).unwrap();
        assert!(forwarded.len() <= HOOK_BROADCAST_MAX_BYTES);
        let (hook, raw) = parse_hook_event("demo-agent", forwarded).unwrap();
        let actions = hook_report_actions(
            "demo-agent",
            yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            &hook,
            raw,
        );
        let [Action::SetPaneAgent { .. }, Action::AgentEvent(event)] = &actions[..] else {
            panic!("{actions:?}")
        };
        assert_eq!(event.state, Some(AgentState::Idle));
        assert_eq!(event.session_usage().unwrap().total_tokens, 42);
        let mut mismatched = event.clone();
        mismatched.session_id = Some("other".into());
        assert!(mismatched.session_usage().is_none());
    }
}

#[test]
fn session_usage_duplicates_do_not_change_stop_or_revive_rejected_values() {
    for (fields, total) in [
        (
            r#""session_usage":{"total_tokens":1},"session_usage":{"total_tokens":2}"#,
            None,
        ),
        (
            r#""session_usage":{"total_tokens":1,"total_tokens":2}"#,
            None,
        ),
        (
            r#""session_usage":{"total_tokens":155,"cost":null,"cost":{"micros":20,"currency":"USD","estimated":true}}"#,
            Some(155),
        ),
        (
            r#""session_usage":{"total_tokens":7,"cost":{"micros":-1,"micros":20,"currency":"USD","estimated":true}}"#,
            Some(7),
        ),
    ] {
        for capture in ["", r#""tool_capture":null,"#] {
            let raw =
                format!(r#"{{"hook_event_name":"Stop","session_id":"demo-42",{capture}{fields}}}"#);
            let (hook, raw) = parse_hook_event("demo-agent", raw).unwrap();
            assert_eq!(hook.session_usage().map(|u| u.total_tokens), total);
            assert!(hook.session_usage().is_none_or(|u| u.cost.is_none()));
            let actions = hook_report_actions(
                "demo-agent",
                yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
                &hook,
                raw,
            );
            let [Action::SetPaneAgent { .. }, Action::AgentEvent(event)] = &actions[..] else {
                panic!("{actions:?}")
            };
            assert_eq!(event.state, Some(AgentState::Idle));
            assert_eq!(event.session_usage().as_ref(), hook.session_usage());
        }
    }
}

#[test]
fn session_usage_extreme_price_does_not_block_stop() {
    let raw = r#"{"hook_event_name":"Stop","session_id":"root","extra":true,"session_usage":{"total_tokens":7,"cost":{"micros":1e400,"currency":"USD","estimated":true}}}"#;
    let (hook, forwarded) = parse_hook_event("demo-agent", raw.into()).unwrap();
    assert_eq!(hook.state_for("demo-agent"), Some(AgentState::Idle));
    assert_eq!(hook.session_usage().unwrap().total_tokens, 7);
    assert!(hook.session_usage().unwrap().cost.is_none());
    assert_eq!(
        serde_json::from_str::<Value>(&forwarded).unwrap()["extra"],
        true
    );
    assert_eq!(
        AgentHook::from_json(&forwarded).unwrap().session_usage(),
        hook.session_usage()
    );
}
