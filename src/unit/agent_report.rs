use super::{journal_data_dir, prepare_claude_event};
use std::path::Path;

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
