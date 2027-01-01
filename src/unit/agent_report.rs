use super::{journal_data_dir, prepare_claude_event, session_name_moving};
use std::path::Path;

/// The journal stays filed under the name that the session had when its update started. Only the
/// session that has its recorded name now is moving.
#[test]
fn hooks_of_a_renamed_session_know_that_its_name_is_moving() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let sockets = root.path().canonicalize().unwrap();
    let data = root.path().join("data");
    let started = sockets.join("started");
    let operation = uuid::Uuid::new_v4().to_string();
    let journal = data.join("updates").join(&operation).join("journal.json");
    std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
    std::fs::write(
        yinz_runtime::session_update::record(&data, &started).unwrap(),
        serde_json::to_vec(&operation).unwrap(),
    )
    .unwrap();
    for (phase, moving) in [
        ("Prepare", false),
        ("Transfer", true),
        ("Recovering", true),
        ("Reconnect", false),
        ("Complete", false),
    ] {
        std::fs::write(
            &journal,
            serde_json::to_vec(&serde_json::json!({
                "phase": phase, "source_socket": started, "source": {"session": "renamed"},
            }))
            .unwrap(),
        )
        .unwrap();
        for (session, expected) in [("renamed", moving), ("other", false)] {
            assert_eq!(
                session_name_moving(&paths, Some(&data), &sockets.join(session)),
                expected,
                "{session} in {phase}"
            );
        }
    }
}

#[test]
fn hooks_find_the_journal_in_their_server_s_data_directory() {
    let default = yinz_runtime::RuntimePaths::from_process()
        .unwrap()
        .data_dir()
        .to_path_buf();
    let session = || Some("/srv/session-data".into());
    // An explicit `--data-dir` wins over the pane's server.
    assert_eq!(
        journal_data_dir(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            Some(Path::new("/explicit")),
            session()
        ),
        Path::new("/explicit")
    );
    assert_eq!(
        journal_data_dir(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            None,
            session()
        ),
        Path::new("/srv/session-data")
    );
    // An unconfigured server exports an empty value, and only absolute paths are trusted:
    // a hook runs in its pane's working directory, not the server's.
    for unusable in [None, Some("".into()), Some("relative/data".into())] {
        assert_eq!(
            journal_data_dir(
                &yinz_runtime::RuntimePaths::from_process().unwrap(),
                None,
                unusable
            ),
            default
        );
    }
}

/// The Claude observer is handed the hook `event.raw` reads back as, whether the event fits
/// the broadcast cap or local evidence pushes it over and it goes out pruned.
#[test]
fn a_claude_report_observes_what_its_bounded_bytes_say() {
    use yinz_types::agent::{AgentEvent, AgentHook, HOOK_BROADCAST_MAX_BYTES};
    for prompt in ["short".to_owned(), "p".repeat(HOOK_BROADCAST_MAX_BYTES)] {
        let native = serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "conversation",
            "prompt_id": "prompt",
            "prompt": prompt,
        })
        .to_string();
        let hook = AgentHook::from_json(&native).unwrap();
        let mut event = AgentEvent::from_hook(
            "claude",
            yinz_types::internal_ids::TerminalId::new(7),
            &hook,
            native,
        );
        let observed = prepare_claude_event(&mut event, false).unwrap();
        let read_back = AgentHook::from_json(&event.raw).unwrap();
        assert!(event.raw.len() <= HOOK_BROADCAST_MAX_BYTES);
        assert_eq!(
            serde_json::to_string(&observed).unwrap(),
            serde_json::to_string(&read_back).unwrap()
        );
        assert_eq!(observed.canonical(), read_back);
        assert_eq!(
            observed.prompt_text().unwrap().len() < prompt.len(),
            prompt.len() > 5,
            "only the oversized prompt is pruned"
        );
        let evidence = observed
            .claude()
            .and_then(|claude| claude.notification_evidence());
        assert!(evidence.is_some_and(|evidence| evidence.unavailable && evidence.source.is_none()));
    }
}

#[test]
fn claude_usage_survives_local_and_forwarded_report_bounds() {
    use serde_json::json;
    use yinz_agent_runtime::hooks::parse_hook_event;
    use yinz_types::agent::{AgentEvent, HOOK_BROADCAST_MAX_BYTES};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("root.jsonl");
    let row = json!({"type":"assistant","sessionId":"root","message":{
        "id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":2}
    }});
    std::fs::write(&path, format!("{row}\n")).unwrap();
    for local in [true, false] {
        let mut native = json!({"hook_event_name":"Stop","session_id":"root","prompt_id":"p",
            "transcript_path":path,"last_assistant_message":"x".repeat(HOOK_BROADCAST_MAX_BYTES)});
        let report = |native: &serde_json::Value| {
            let (hook, json) = parse_hook_event("claude", native.to_string()).unwrap();
            let mut event = AgentEvent::from_hook(
                "claude",
                yinz_types::internal_ids::TerminalId::new(7),
                &hook,
                json,
            );
            let observed = prepare_claude_event(&mut event, local).unwrap();
            let usage = event.session_usage().unwrap();
            assert!(event.raw.len() <= HOOK_BROADCAST_MAX_BYTES);
            assert_eq!(observed.session_usage(), Some(&usage));
            assert_eq!(observed.prompt_id(), Some("p"));
            usage
        };
        let tokens = report(&native);
        assert_eq!(tokens.total_tokens, 12);
        assert_eq!(tokens.cost, None);

        native["cost"] = json!({"total_cost_usd":0.01234});
        native["session_usage"] = json!({"total_tokens":51});
        let supplied = report(&native);
        assert_eq!(supplied.total_tokens, 51);
        let cost = supplied.cost.unwrap();
        assert!(cost.estimated);
        assert_eq!(cost.micros, 12340);

        native["session_usage"]["cost"] = json!({"micros":100,"currency":"USD","estimated":false});
        let measured = report(&native).cost.unwrap();
        assert!(!measured.estimated);
        assert_eq!(measured.micros, 100);
    }
}

#[test]
fn claude_usage_rejects_bad_wrapper_prices_without_losing_stop() {
    use yinz_agent_runtime::hooks::parse_hook_event;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("root.jsonl");
    let row = serde_json::json!({"type":"assistant","sessionId":"root","message":{
        "id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":2}
    }});
    std::fs::write(&path, format!("{row}\n")).unwrap();
    for price in [
        r#""cost":{"total_cost_usd":1e400}"#,
        r#""cost":{"total_cost_usd":1,"total_cost_usd":2}"#,
        r#""cost":{"total_cost_usd":1},"cost":{"total_cost_usd":2}"#,
        r#""cost":{"total_cost_usd":1e400},"cost":{"total_cost_usd":2}"#,
        r#""cost":{"total_cost_usd":1e20}"#,
        r#""cost":{"total_cost_usd":-1}"#,
    ] {
        for (snapshot, total) in [("", 12), (r#""session_usage":{"total_tokens":51},"#, 51)] {
            let path = serde_json::to_string(&path).unwrap();
            let raw = format!(
                r#"{{"hook_event_name":"Stop","session_id":"root","transcript_path":{path},{snapshot}{price}}}"#
            );
            let (hook, forwarded) = parse_hook_event("claude", raw).unwrap();
            for event in [hook, parse_hook_event("claude", forwarded).unwrap().0] {
                assert_eq!(event.hook_event_name(), "Stop");
                let usage = event.session_usage().unwrap();
                assert_eq!(usage.total_tokens, total);
                assert_eq!(usage.cost, None);
            }
        }
    }
}
