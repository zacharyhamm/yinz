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
