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

fn submit(marker: &Path, id: &str) -> String {
    let mut hook = event("UserPromptSubmit");
    hook.envelope.prompt_id = HookField::Set(id.to_owned());
    update_conversation_marker(marker, "agy", &hook).unwrap();
    conversation_marker("agy", &hook)
}

fn update(
    marker: &Path,
    status: Status,
    hooks_ready: impl FnOnce() -> Result<bool>,
) -> Option<AgentHook> {
    let mut sent = None;
    apply_status(marker, status, hooks_ready, |hook| {
        sent = Some(hook);
        Ok(())
    })
    .unwrap();
    sent
}

fn working() -> Status {
    Status {
        agent_state: "working".into(),
        ..status("session")
    }
}

fn pending() -> Status {
    Status {
        tool_confirmation_pending: true,
        ..working()
    }
}

fn fail_delivery(_: AgentHook) -> Result<()> {
    Err(anyhow!("delivery failed"))
}

#[test]
fn agy_permission_release_is_prompt_scoped_and_retries_until_delivered() {
    use yinz_types::agent::AgentState;

    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    claim_status(&marker).unwrap();
    let identity = submit(&marker, "session:1");
    let report = |s| update(&marker, s, || panic!("already bound"));
    assert!(report(working()).is_none());
    let request = report(pending()).unwrap();
    assert_eq!(request.state_for("agy"), Some(AgentState::Waiting));
    assert!(report(pending()).is_none());
    assert!(report(status("another")).is_none());
    assert!(report(Status {
        agent_state: "waiting".into(),
        ..status("session")
    })
    .is_none());
    assert!(apply_status(&marker, working(), || Ok(true), fail_delivery).is_err());
    let release = report(working()).unwrap();
    assert_eq!(release.hook_event_name(), "ElicitationResult");
    assert_eq!(release.session_id(), "session");
    assert_eq!(release.state_for("agy"), Some(AgentState::Busy));
    assert!(report(working()).is_none());
    report(status("session"));
    assert_eq!(
        std::fs::read_to_string(marker.with_extension("status")).unwrap(),
        format!("working {identity}")
    );

    assert!(report(pending()).is_some());
    submit(&marker, "session:2");
    assert!(report(working()).is_none());
}

#[test]
fn agy_idle_requires_a_matching_stop_after_the_last_invocation() {
    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    let file = marker.with_extension("status");
    assert!(update(&marker, status(""), || Ok(false)).is_none());
    assert!(!file.exists());
    assert!(apply_status(&marker, status(""), || Ok(true), fail_delivery).is_err());
    assert!(!file.exists());
    let startup = update(&marker, status(""), || Ok(true)).unwrap();
    assert_eq!(startup.hook_event_name(), "SessionStart");
    assert_eq!(startup.agy().unwrap().hooks_ready.value(), Some(true));
    assert!(update(&marker, status(""), || Ok(true)).is_none());
    let first = submit(&marker, "session:1");
    let report = |s| update(&marker, s, || panic!("already bound"));
    let state = || std::fs::read_to_string(&file).unwrap();
    report(status("session"));
    assert_eq!(state(), "");
    observe_hook(&marker, &event("Stop")).unwrap();
    observe_hook(&marker, &event("PreInvocation")).unwrap();
    report(status("session"));
    assert_eq!(state(), format!("working {first}"));
    observe_hook(&marker, &event("Stop")).unwrap();
    report(status("another"));
    report(working());
    assert_eq!(state(), format!("stopped {first}"));
    let second = submit(&marker, "session:5");
    report(status("session"));
    assert_eq!(state(), format!("stopped {first}"));
    let permission = report(pending()).unwrap();
    assert_eq!(permission.hook_event_name(), "PermissionRequest");
    assert!(permission.needs_a_person());
    observe_hook(&marker, &event("Stop")).unwrap();
    report(status("session"));
    assert_eq!(state(), format!("idle {second}"));
}

#[test]
fn agy_new_work_revokes_idle_until_a_fresh_idle_report() {
    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    claim_status(&marker).unwrap();
    let identity = submit(&marker, "session:1");
    let report = |s| update(&marker, s, || panic!("already bound"));
    let state = || std::fs::read_to_string(marker.with_extension("status")).unwrap();
    observe_hook(&marker, &event("Stop")).unwrap();
    report(status("session"));
    report(Status {
        conversation_id: "another".into(),
        ..working()
    });
    assert_eq!(state(), format!("idle {identity}"));
    for busy in [
        working(),
        Status {
            task_count: 1,
            ..status("session")
        },
        Status {
            pending_input_count: 1,
            ..status("session")
        },
        Status {
            subagents: vec![Subagent {
                status: "running".into(),
            }],
            ..status("session")
        },
        Status {
            tool_confirmation_pending: true,
            ..status("session")
        },
    ] {
        report(busy);
        assert_ne!(state(), format!("idle {identity}"));
        report(working());
        assert_eq!(state(), format!("stopped {identity}"));
        report(status("session"));
        assert_eq!(state(), format!("idle {identity}"));
    }
    assert!(apply_status(&marker, pending(), || Ok(true), fail_delivery).is_err());
    assert_eq!(state(), format!("stopped {identity}"));
    assert!(report(pending()).is_some());
    report(status("session"));
    assert_eq!(state(), format!("idle {identity}"));
    observe_hook(&marker, &event("StopFailure")).unwrap();
    assert!(report(pending()).is_none());
    report(status("session"));
    assert_eq!(state(), format!("failed {identity}"));
}

#[test]
fn agy_concurrent_idle_and_continuation_leave_the_turn_working() {
    let root = tempfile::tempdir().unwrap();
    let marker = marker_path(root.path(), "agy", (1, 42));
    let file = marker.with_extension("status");
    update(&marker, status(""), || Ok(true)).unwrap();
    let identity = submit(&marker, "session:1");
    let idle = || update(&marker, status("session"), || panic!("already bound"));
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
