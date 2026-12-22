use super::*;
use serde_json::json;

fn status(session: &str) -> Status {
    serde_json::from_value(json!({
        "agent_state": "idle", "conversation_id": session, "cwd": "/repo",
    }))
    .unwrap()
}

fn event(name: &str) -> AgentHook {
    let mut hook = AgentHook::new(name);
    hook.envelope.session_id = Some("session".into());
    hook
}

#[test]
fn agy_idle_requires_a_matching_stop_after_the_last_invocation() {
    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    let file = marker.with_extension("status");
    assert!(update(&marker, status(""), || Ok(false)).unwrap().is_none());
    assert!(!file.exists());
    let startup = update(&marker, status(""), || Ok(true)).unwrap().unwrap();
    assert_eq!(startup.hook_event_name(), "SessionStart");
    assert_eq!(startup.agy().unwrap().hooks_ready.value(), Some(true));
    assert!(update(&marker, status(""), || Ok(true)).unwrap().is_none());
    let submit = |id: &str| {
        let mut hook = event("UserPromptSubmit");
        hook.envelope.prompt_id = HookField::Set(id.to_owned());
        update_conversation_marker(&marker, "agy", &hook).unwrap();
        conversation_marker("agy", &hook)
    };
    let first = submit("session:1");
    let report = |s| update(&marker, s, || panic!("already bound")).unwrap();
    let state = || std::fs::read_to_string(&file).unwrap();
    report(status("session"));
    assert_eq!(state(), "");
    observe_hook(&marker, &event("Stop")).unwrap();
    observe_hook(&marker, &event("PreInvocation")).unwrap();
    report(status("session"));
    assert_eq!(state(), format!("working {first}"));
    observe_hook(&marker, &event("Stop")).unwrap();
    report(status("another"));
    report(Status {
        agent_state: "working".into(),
        ..status("session")
    });
    report(Status {
        task_count: 1,
        ..status("session")
    });
    report(Status {
        pending_input_count: 1,
        ..status("session")
    });
    report(Status {
        subagents: vec![Subagent {
            status: "running".into(),
        }],
        ..status("session")
    });
    assert_eq!(state(), format!("stopped {first}"));
    let second = submit("session:5");
    report(status("session"));
    assert_eq!(state(), format!("stopped {first}"));
    let permission = report(Status {
        tool_confirmation_pending: true,
        ..status("session")
    })
    .unwrap();
    assert_eq!(permission.hook_event_name(), "PermissionRequest");
    assert!(permission.needs_a_person());
    observe_hook(&marker, &event("Stop")).unwrap();
    report(status("session"));
    assert_eq!(state(), format!("idle {second}"));
}

#[test]
fn agy_concurrent_idle_and_continuation_leave_the_turn_working() {
    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    let file = marker.with_extension("status");
    update(&marker, status(""), || Ok(true)).unwrap();
    let mut prompt = event("UserPromptSubmit");
    prompt.envelope.prompt_id = HookField::Set("session:1".into());
    update_conversation_marker(&marker, "agy", &prompt).unwrap();
    let identity = conversation_marker("agy", &prompt);
    let idle = || update(&marker, status("session"), || panic!("already bound")).unwrap();
    observe_hook(&marker, &event("Stop")).unwrap();
    let lock = lock_marker(&marker).unwrap();
    let ready = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            ready.wait();
            idle();
        });
        scope.spawn(|| {
            ready.wait();
            observe_hook(&marker, &event("PreInvocation")).unwrap();
        });
        ready.wait();
        drop(lock);
    });
    // Either lock order must leave the continuation working.
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("working {identity}")
    );
    observe_hook(&marker, &event("Stop")).unwrap();
    idle();
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        format!("idle {identity}")
    );
}

#[test]
fn agy_status_preserves_local_references_and_skips_unmanaged_panes() {
    let sockets = Path::new("/sockets");
    assert!(status_route(sockets, None, None).is_none());
    assert!(matches!(
        status_route(sockets, Some(String::new()), Some("host/session/terminal_7".into())),
        Some(Route::Pane { reference, pane: None }) if reference == "host/session/terminal_7"
    ));
}
