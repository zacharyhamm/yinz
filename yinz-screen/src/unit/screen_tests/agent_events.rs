use super::*;
use crate::hook_fixtures::with_fields;
use serde_json::{json, Value};
use yinz_ipc::ipc::EventSubscription;

const WATCHER: ClientId = ClientId::new(99);

fn events(screen: &mut Screen, messages: &CapturedClientMessages) -> Vec<Value> {
    screen.refresh_agent_events();
    screen.flush_agent_events();
    messages
        .lock()
        .unwrap()
        .remove(&WATCHER)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| {
            if let ServerToClientMsg::EventUpdate {
                event_type,
                event_json,
            } = m
            {
                assert_eq!(event_type, "agent_lifecycle");
                Some(serde_json::from_str(&event_json).unwrap())
            } else {
                None
            }
        })
        .collect()
}

fn start(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    filters: EventSubscription,
) -> Vec<Value> {
    screen.subscribe_agent_events(WATCHER, filters);
    events(screen, messages)
}

#[test]
fn lifecycle_atomic_snapshot_replay_and_filtered_checkpoints() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let filter = EventSubscription {
        lifecycle_types: vec!["turn_completed".into()],
        ..Default::default()
    };
    let initial = start(&mut screen, &messages, filter.clone());
    assert_eq!(initial.first().unwrap()["event_type"], "snapshot_begin");
    assert!(initial
        .iter()
        .any(|e| e["event_type"] == "snapshot" && e["pane_id"] == "terminal_7"));
    assert_eq!(initial.last().unwrap()["event_type"], "ready");
    let cursor = initial.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    report(&mut screen, hook("UserPromptSubmit"));
    let live = events(&mut screen, &messages);
    assert!(live.iter().all(|e| e["event_type"] == "checkpoint"));
    assert!(
        live.last().unwrap()["sequence"].as_u64() > initial.last().unwrap()["sequence"].as_u64()
    );
    screen.agents.remove_subscriber(WATCHER);
    report(&mut screen, hook("Stop"));
    let replay = start(
        &mut screen,
        &messages,
        EventSubscription {
            cursor: Some(cursor),
            ..filter
        },
    );
    assert_eq!(
        replay
            .iter()
            .filter(|e| e["event_type"] == "turn_completed")
            .count(),
        1
    );
    assert_eq!(replay.last().unwrap()["event_type"], "ready");
    assert!(!replay.iter().any(|e| e["event_type"] == "snapshot"));
    let outcome = replay
        .iter()
        .find(|e| e["event_type"] == "turn_completed")
        .unwrap();
    assert!(outcome["submission_id"].is_null()); // Human-entered turn.
    assert_eq!(outcome["turn_id"], "turn");
    assert!(!outcome.to_string().contains("review"));
    report(&mut screen, hook("Stop"));
    assert!(!events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "turn_completed"));
}

#[test]
fn lifecycle_submission_survives_detach_and_multiple_waiters() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    let mut request = prompt(false);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("chosen".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    screen.detach_agent_controls(CLIENT);
    report(&mut screen, hook("UserPromptSubmit"));
    for client in [2, 3] {
        screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                submission_id: "chosen".into(),
                timeout_ms: 30_000,
            },
            ClientId::new(client),
        );
    }
    report(&mut screen, hook("Stop"));
    report(&mut screen, hook("Stop"));
    let all = events(&mut screen, &messages);
    for name in ["submission_acknowledged", "turn_completed"] {
        let facts: Vec<_> = all.iter().filter(|e| e["event_type"] == name).collect();
        assert_eq!(facts.len(), 1, "{name}: {all:?}");
        assert_eq!(facts[0]["submission_id"], "chosen");
    }
}

#[test]
fn lifecycle_idle_is_not_completion_and_provider_confirmation_is_required() {
    for kind in ["claude", "agy", "codex"] {
        let (mut screen, messages, _writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        start(&mut screen, &messages, Default::default());
        report_kind(&mut screen, kind, hook("UserPromptSubmit"));
        let mut idle = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .pane_agent_info(PANE)
            .unwrap();
        idle.state = AgentState::Idle;
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(idle)).unwrap();
        assert!(!events(&mut screen, &messages)
            .iter()
            .any(|e| e["event_type"] == "turn_completed"));
        if kind != "codex" {
            let mut stop = hook("Stop");
            stop.claude_mut().turn_complete = None.into();
            stop.agy_mut().turn_complete = None.into();
            report_kind(&mut screen, kind, stop);
            assert!(!events(&mut screen, &messages)
                .iter()
                .any(|e| e["event_type"] == "turn_completed"));
        }
        report_kind(&mut screen, kind, hook("Stop"));
        assert_eq!(
            events(&mut screen, &messages)
                .iter()
                .filter(|e| e["event_type"] == "turn_completed")
                .count(),
            1,
            "{kind}"
        );
    }
}

#[test]
fn lifecycle_claude_failures_preserve_other_overlapping_turns() {
    for target in ["current", "older", "unknown"] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        start(&mut screen, &messages, Default::default());
        screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
        report_kind(&mut screen, "claude", steering_ack("next"));
        if target == "unknown" {
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("UserPromptSubmit")),
                    json!({
                        "prompt_id": null,
                    }),
                ),
            );
        }
        events(&mut screen, &messages);
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook("StopFailure")),
                json!({
                    "prompt_id": (target == "older").then_some("prompt"),
                }),
            ),
        );
        let all = events(&mut screen, &messages);
        let failures: Vec<_> = all
            .iter()
            .filter(|e| e["event_type"] == "turn_failed")
            .collect();
        let failed = match target {
            "current" => Some(("next", "next")),
            "older" => Some(("parent", "prompt")),
            _ => None,
        };
        assert_eq!(failures.len(), usize::from(failed.is_some()));
        if let Some((submission, prompt)) = failed {
            assert_eq!(failures[0]["submission_id"], submission);
            assert_eq!(failures[0]["provider_prompt_id"], prompt);
        }
        for (submission, prompt) in [("parent", "prompt"), ("next", "next")] {
            if failed == Some((submission, prompt)) {
                continue;
            }
            report_kind(&mut screen, "claude", claude_stop(prompt, "success", false));
            let all = events(&mut screen, &messages);
            let completed: Vec<_> = all
                .iter()
                .filter(|e| e["event_type"] == "turn_completed")
                .collect();
            assert_eq!(completed.len(), 1);
            assert_eq!(completed[0]["submission_id"], submission);
            assert_eq!(completed[0]["provider_prompt_id"], prompt);
        }
    }
}

#[test]
fn lifecycle_uncertainty_keeps_observing_and_interrupt_is_definite() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
    let uncertain = events(&mut screen, &messages);
    assert!(uncertain
        .iter()
        .any(|e| e["event_type"] == "observation_uncertain"));
    assert!(!uncertain
        .iter()
        .any(|e| e["event_type"] == "turn_completed" || e["event_type"] == "turn_interrupted"));
    report(&mut screen, hook("Interrupt"));
    report(&mut screen, hook("Interrupt"));
    report(&mut screen, hook("Stop"));
    let all = events(&mut screen, &messages);
    assert_eq!(
        all.iter()
            .filter(|e| e["event_type"] == "turn_interrupted")
            .count(),
        1
    );
    assert!(!all.iter().any(|e| e["event_type"] == "turn_completed"));
}

#[test]
fn lifecycle_expiry_restart_and_cursor_rejection() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let initial = start(&mut screen, &messages, Default::default());
    let cursor = initial.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    screen.agents.remove_subscriber(WATCHER);
    for i in 0..4100 {
        screen.publish_agent_event(PANE, "state_changed", json!({"test":i}));
    }
    let expired = start(
        &mut screen,
        &messages,
        EventSubscription {
            cursor: Some(cursor.clone()),
            ..Default::default()
        },
    );
    assert_eq!(expired[0]["event_type"], "gap");
    assert_eq!(expired[1]["event_type"], "snapshot_begin");
    let (mut restarted, messages2, _writes) = setup("codex");
    let gap = start(
        &mut restarted,
        &messages2,
        EventSubscription {
            cursor: Some(cursor.clone()),
            ..Default::default()
        },
    );
    assert_eq!(gap[0]["event_type"], "gap");
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_server = Some(SenderWithContext::new(tx));
    for (key, value) in [
        ("host", json!("wrong")),
        ("session", json!("wrong")),
        ("sequence", json!(u64::MAX)),
        ("filters", json!({})),
    ] {
        let mut invalid: Value = serde_json::from_str(&cursor).unwrap();
        invalid[key] = value;
        screen.subscribe_agent_events(
            WATCHER,
            EventSubscription {
                cursor: Some(invalid.to_string()),
                ..Default::default()
            },
        );
        assert!(
            rx.try_iter()
                .any(|(m, _)| matches!(m, ServerInstruction::LogError(..))),
            "{key}"
        );
    }
}

#[test]
fn lifecycle_replacement_retains_old_identity_and_uses_new_generation() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let initial = start(&mut screen, &messages, Default::default());
    let generation = initial
        .iter()
        .find(|e| e["event_type"] == "snapshot" && e["pane_id"] == "terminal_7")
        .unwrap()["pane_generation"]
        .clone();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
    screen.rerun_command_pane_with_id(TerminalId::new(7), None);
    let all = events(&mut screen, &messages);
    let replaced = all
        .iter()
        .find(|e| e["event_type"] == "pane_replaced")
        .unwrap();
    assert_eq!(replaced["conversation_id"], "conversation");
    assert_eq!(replaced["pane_generation"], generation);
    let new = all
        .iter()
        .find(|e| e["event_type"] == "pane_spawned")
        .unwrap();
    assert_ne!(new["pane_generation"], generation);
}

#[test]
fn lifecycle_project_probe_rejects_stale_result_before_ready() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let filters = EventSubscription {
        projects: vec!["yinz".into()],
        ..Default::default()
    };
    assert!(start(&mut screen, &messages, filters.clone()).is_empty());
    let old_version = rx
        .try_iter()
        .find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
            _ => None,
        })
        .unwrap();
    // A second subscription refreshes external assignments and invalidates the first probe.
    screen.subscribe_agent_events(WATCHER, filters);
    screen.apply_agent_event_projects(old_version, BTreeMap::from([("yinz".into(), Ok(None))]));
    assert!(events(&mut screen, &messages).is_empty());
    let new_version = rx
        .try_iter()
        .find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
            _ => None,
        })
        .unwrap();
    assert!(new_version > old_version);
    screen.apply_agent_event_projects(
        new_version,
        BTreeMap::from([("yinz".into(), Ok(Some(vec![PANE])))]),
    );
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "snapshot" && e["pane_id"] == "terminal_7"));
    assert_eq!(all.last().unwrap()["event_type"], "ready");
}

#[test]
fn lifecycle_slow_subscriber_is_removed_without_affecting_history() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_server = Some(SenderWithContext::new(tx));
    start(&mut screen, &messages, Default::default());
    // The test deliberately never drains this subscriber while producing facts.
    for i in 0..4100 {
        screen.publish_agent_event(PANE, "state_changed", json!({"test":i}));
    }
    assert!(rx
        .try_iter()
        .any(|(m, _)| matches!(m, ServerInstruction::RemoveClient(id) if id == WATCHER)));
    let fresh = start(&mut screen, &messages, Default::default());
    assert_eq!(fresh.last().unwrap()["event_type"], "ready");
}

#[test]
fn lifecycle_conversation_reset_closure_exit_and_background_notifications() {
    let (mut screen, messages, _writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "private answer", true),
    );
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "background_changed" && e["background"] == true));
    assert!(!all.iter().any(|e| e.to_string().contains("private answer")));
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["task-1"]),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "private background", false),
    );
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "background_changed" && e["background"] == false));
    assert!(all.iter().any(|e| e["event_type"] == "turn_completed"
        && e["provider_prompt_id"] == "notification"
        && e["submission_id"].is_null()));
    let mut changed = hook("SessionStart");
    changed.envelope.session_id = Some("new-conversation".into());
    report_kind(&mut screen, "claude", changed);
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "conversation_replaced"
            && e["conversation_id"] == "conversation"
            && e["next_conversation_id"] == "new-conversation"));
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "state_changed" && e["state"] == "exited"));
    screen.core.tabs.clear();
    let all = events(&mut screen, &messages);
    assert!(all.iter().any(|e| e["event_type"] == "pane_closed"
        && e["pane_id"] == "terminal_7"
        && e["conversation_id"] == "new-conversation"));
}

#[test]
fn lifecycle_filters_combine_or_with_and_and_replay_precedes_live() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let filters = EventSubscription {
        panes: vec!["terminal_7".into(), "terminal_8".into()],
        kinds: vec!["codex".into(), "claude".into()],
        ..Default::default()
    };
    let initial = start(&mut screen, &messages, filters.clone());
    let cursor = initial.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    screen.agents.remove_subscriber(WATCHER);
    for i in 0..70 {
        screen.publish_agent_event(PANE, "state_changed", json!({"test":i}));
    }
    screen.subscribe_agent_events(
        WATCHER,
        EventSubscription {
            cursor: Some(cursor),
            ..filters
        },
    );
    screen.publish_agent_event(PANE, "state_changed", json!({"test":70}));
    let mut all = Vec::new();
    for _ in 0..4 {
        all.extend(events(&mut screen, &messages));
    }
    let values: Vec<_> = all.iter().filter_map(|e| e["test"].as_u64()).collect();
    assert_eq!(values, (0..=70).collect::<Vec<_>>());
    let ready = all.iter().position(|e| e["event_type"] == "ready").unwrap();
    assert_eq!(all[ready - 1]["test"], 69);
    assert_eq!(all[ready + 1]["test"], 70);
    let mismatch = start(
        &mut screen,
        &messages,
        EventSubscription {
            panes: vec!["terminal_8".into()],
            kinds: vec!["codex".into()],
            ..Default::default()
        },
    );
    assert!(!mismatch.iter().any(|e| e["event_type"] == "snapshot"));
}

#[test]
fn lifecycle_identical_human_prompt_does_not_inherit_a_submission_id() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    let mut request = prompt(false);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("chosen".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    events(&mut screen, &messages);
    let human = with_fields(
        &(hook("UserPromptSubmit")),
        json!({
            "turn_id": "human-turn",
            "prompt_id": "human-prompt",
        }),
    );
    report(&mut screen, human.clone());
    report(
        &mut screen,
        with_fields(
            &human,
            json!({
                "hook_event_name": "Stop",
            }),
        ),
    );
    let all = events(&mut screen, &messages);
    for name in ["submission_acknowledged", "turn_completed"] {
        let fact = all.iter().find(|e| e["event_type"] == name).unwrap();
        assert_eq!(fact["turn_id"], "human-turn");
        assert!(fact["submission_id"].is_null(), "{fact}");
    }
}

#[test]
fn lifecycle_pi_question_and_permission_publish_distinct_waits() {
    let (mut screen, messages, _writes) = setup("pi");
    report_kind(&mut screen, "pi", hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report_kind(&mut screen, "pi", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "pi",
        with_fields(
            &(hook("PreToolUse")),
            json!({
                "tool_name": "bash",
            }),
        ),
    );
    for (dialog_kind, title, reason) in [
        (Some("confirm"), "Approve?", "other"),
        (Some("input"), "What filename?", "question"),
        (Some("select"), "Which file?", "question"),
        (Some("permission"), "Approve?", "permission"),
        (Some("unknown"), "Continue?", "other"),
        (None, "Approve?", "other"),
    ] {
        let dialog = with_fields(
            &(hook("Elicitation")),
            json!({
                "pi_dialog_kind": dialog_kind.map(str::to_owned),
                "message": title,
            }),
        );
        if dialog_kind.is_none() {
            let HookOutcome::Reported(mut legacy) = hook_outcome("pi", &dialog) else {
                unreachable!()
            };
            legacy.wait_reason = Some(yinz_types::agent::AgentWaitReason::Question);
            report_state(&mut screen, "pi", dialog, AgentReportState::Set(legacy));
        } else {
            report_kind(&mut screen, "pi", dialog);
        }
        let status = screen.agent_status_for_test();
        assert!(status.agent.is_waiting_on_a_person());
        assert_eq!(status.agent.detail, None);
        assert_eq!(json!(status.agent.wait_reason), reason);
        let updates = events(&mut screen, &messages);
        assert!(
            updates
                .iter()
                .any(|e| e["event_type"] == "needs_input" && e["wait_reason"] == reason),
            "{updates:?}"
        );
        let tokens: Vec<_> = updates
            .iter()
            .filter(|e| e["event_type"] == "controller_question")
            .collect();
        assert_eq!(
            tokens.len(),
            usize::from(reason == "question"),
            "{updates:?}"
        );
        assert!(tokens
            .iter()
            .all(|e| e["question_token"].as_str().is_some_and(|t| !t.is_empty())));
        report_kind(&mut screen, "pi", hook("ElicitationResult"));
        assert_eq!(screen.agent_status_for_test().agent.wait_reason, None);
    }
}

#[test]
fn lifecycle_wait_needs_a_person_and_stale_hook_rejection() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report(&mut screen, hook("UserPromptSubmit"));
    let mut waiting = screen
        .tab_containing_pane(PANE)
        .unwrap()
        .pane_agent_info(PANE)
        .unwrap();
    waiting.state = AgentState::Waiting;
    waiting.wait_needs_a_person = false;
    crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(waiting.clone())).unwrap();
    assert!(!events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "needs_input"));
    waiting.wait_needs_a_person = true;
    crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(waiting)).unwrap();
    assert_eq!(
        events(&mut screen, &messages)
            .iter()
            .filter(|e| e["event_type"] == "needs_input")
            .count(),
        1
    );
    report(&mut screen, hook("Interrupt"));
    events(&mut screen, &messages);
    report(&mut screen, hook("PreToolUse"));
    assert!(events(&mut screen, &messages).is_empty());
}

#[test]
fn lifecycle_invalid_project_does_not_reject_other_subscriptions() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.subscribe_agent_events(
        WATCHER,
        EventSubscription {
            projects: vec!["yinz".into()],
            ..Default::default()
        },
    );
    let old = rx
        .try_iter()
        .find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
            _ => None,
        })
        .unwrap();
    screen.subscribe_agent_events(
        ClientId::new(98),
        EventSubscription {
            projects: vec!["typo".into()],
            ..Default::default()
        },
    );
    screen.apply_agent_event_projects(old, BTreeMap::from([("yinz".into(), Ok(Some(vec![PANE])))]));
    let current = rx
        .try_iter()
        .find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
            _ => None,
        })
        .unwrap();
    screen.apply_agent_event_projects(
        current,
        BTreeMap::from([
            ("yinz".into(), Ok(Some(vec![PANE]))),
            ("typo".into(), Err("unknown project".into())),
        ]),
    );
    assert_eq!(
        events(&mut screen, &messages).last().unwrap()["event_type"],
        "ready"
    );
    screen.invalidate_agent_event_projects();
    let projects = rx
        .try_iter()
        .find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { projects, .. } => Some(projects),
            _ => None,
        })
        .unwrap();
    assert_eq!(projects, ["yinz"]);
}

#[test]
fn lifecycle_oversized_payload_is_explicit_even_for_filtered_readers() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(
        &mut screen,
        &messages,
        EventSubscription {
            kinds: vec!["claude".into()],
            ..Default::default()
        },
    );
    screen.publish_agent_event(
        PANE,
        "state_changed",
        json!({"detail":"x".repeat(64 * 1024)}),
    );
    let all = events(&mut screen, &messages);
    let fact = all
        .iter()
        .find(|e| e["event_type"] == "observation_uncertain")
        .unwrap();
    assert_eq!(fact["reason"], "payload_limit");
    assert!(fact.to_string().len() <= 64 * 1024);
}

#[test]
fn lifecycle_close_releases_generation_before_pane_id_reuse() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    // Cleanup is immediate, even if replacement reuses the ID before the next screen tick.
    screen.cleanup_closed_pane(PANE);
    let all = events(&mut screen, &messages);
    let closed = all
        .iter()
        .find(|e| e["event_type"] == "pane_closed")
        .unwrap();
    let reused = all
        .iter()
        .find(|e| e["event_type"] == "pane_spawned")
        .unwrap();
    assert_eq!(closed["pane_id"], reused["pane_id"]);
    assert_ne!(closed["pane_generation"], reused["pane_generation"]);
    assert_eq!(reused["pane_sequence"], 1);
}

#[test]
fn lifecycle_turn_window_eviction_is_explicit() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    for turn in 0..33 {
        report(
            &mut screen,
            with_fields(
                &(hook("UserPromptSubmit")),
                json!({
                    "turn_id": format!("turn-{turn}"),
                    "prompt_id": format!("prompt-{turn}"),
                }),
            ),
        );
    }
    let mut all = events(&mut screen, &messages);
    all.extend(events(&mut screen, &messages));
    let evicted = all
        .iter()
        .find(|e| e["reason"] == "turn_tracking_limit")
        .unwrap();
    assert_eq!(evicted["event_type"], "observation_uncertain");
    assert_eq!(evicted["turn_id"], "turn-0");
    assert!(!all.iter().any(|e| e["event_type"] == "turn_interrupted"));
}

#[test]
fn lifecycle_outcomes_use_the_same_provider_identity_as_wait() {
    for kind in ["codex", "claude"] {
        let (mut screen, messages, _writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        start(&mut screen, &messages, Default::default());
        report_kind(&mut screen, kind, hook("UserPromptSubmit"));
        let mut complete = hook("Stop");
        if kind == "codex" {
            complete.envelope.prompt_id = None.into();
        } else {
            complete.envelope.turn_id = None.into();
        }
        report_kind(&mut screen, kind, complete);
        assert_eq!(
            events(&mut screen, &messages)
                .iter()
                .filter(|e| e["event_type"] == "turn_completed")
                .count(),
            1,
            "{kind}"
        );
    }
}

#[test]
fn lifecycle_missing_provider_identity_is_uncertain_not_acknowledged() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report(
        &mut screen,
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "turn_id": null,
            }),
        ),
    );
    let all = events(&mut screen, &messages);
    assert!(all
        .iter()
        .any(|e| e["event_type"] == "observation_uncertain"));
    assert!(!all
        .iter()
        .any(|e| e["event_type"] == "submission_acknowledged"));
}

#[test]
fn lifecycle_restart_of_the_same_conversation_reports_uncertain_observation() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report(&mut screen, hook("UserPromptSubmit"));
    events(&mut screen, &messages);
    report(
        &mut screen,
        with_fields(
            &(hook("SessionStart")),
            json!({
                "source": "resume",
            }),
        ),
    );
    let reset = events(&mut screen, &messages);
    assert!(reset
        .iter()
        .any(|e| e["event_type"] == "observation_uncertain"));
    report(&mut screen, hook("Stop"));
    assert!(!events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "turn_completed"));
}

#[test]
fn lifecycle_busy_edge_uses_the_new_turns_correlation() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    let mut request = prompt(false);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("old-submission".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    events(&mut screen, &messages);
    report(
        &mut screen,
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "turn_id": "human-turn",
                "prompt_id": "human-prompt",
            }),
        ),
    );
    let all = events(&mut screen, &messages);
    let busy = all
        .iter()
        .find(|e| e["event_type"] == "state_changed" && e["state"] == "busy")
        .unwrap();
    assert!(busy["submission_id"].is_null());
    assert_eq!(busy["turn_id"], "human-turn");
}

#[test]
fn lifecycle_older_turn_uncertainty_preserves_identity_and_outcome() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    let mut request = prompt(false);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("older-submission".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(task_notification("background", &["task"])),
            json!({
                "turn_id": "background-turn",
            }),
        ),
    );
    events(&mut screen, &messages);
    let uncertain = with_fields(
        &(hook("Stop")),
        json!({
            "_yinz_claude_turn_complete": false,
        }),
    );
    report_kind(&mut screen, "claude", uncertain.clone());
    let all = events(&mut screen, &messages);
    let facts: Vec<_> = all
        .iter()
        .filter(|e| e["event_type"] == "observation_uncertain")
        .collect();
    assert!(!facts.is_empty());
    // Submission observation may also report uncertainty; every record must use the old identity.
    for fact in &facts {
        assert_eq!(fact["submission_id"], "older-submission");
        assert_eq!(fact["turn_id"], "turn");
        assert_eq!(fact["provider_prompt_id"], "prompt");
    }
    assert_eq!(
        facts
            .iter()
            .filter(|e| e["outcome"] == json!(AgentOutcome::StatusUnavailable))
            .count(),
        1
    );
    report_kind(&mut screen, "claude", uncertain);
    assert!(!events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "observation_uncertain"));

    // Session restart has a different outcome and must retain it, not map it to unavailable.
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("SessionStart")),
            json!({
                "turn_id": null,
                "prompt_id": null,
                "source": "resume",
            }),
        ),
    );
    let all = events(&mut screen, &messages);
    let fact = all
        .iter()
        .find(|e| {
            e["event_type"] == "observation_uncertain" && e["submission_id"] == "older-submission"
        })
        .unwrap();
    assert_eq!(fact["outcome"], json!(AgentOutcome::TargetChanged));
    assert_eq!(fact["provider_prompt_id"], "prompt");
}

#[test]
fn lifecycle_human_and_background_uncertainty_is_deduplicated_per_turn() {
    let (mut screen, messages, _writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        task_notification("background", &["task"]),
    );
    events(&mut screen, &messages);
    for prompt in ["prompt", "background", "prompt", "background"] {
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook("Stop")),
                json!({
                    "prompt_id": prompt,
                    "_yinz_claude_turn_complete": false,
                }),
            ),
        );
    }
    let all = events(&mut screen, &messages);
    let facts: Vec<_> = all
        .iter()
        .filter(|e| e["event_type"] == "observation_uncertain")
        .collect();
    assert_eq!(facts.len(), 2, "{all:?}");
    for (fact, prompt) in facts.iter().zip(["prompt", "background"]) {
        assert_eq!(fact["provider_prompt_id"], prompt);
        assert!(fact["submission_id"].is_null());
    }
}

#[test]
fn lifecycle_submission_uncertainty_never_inherits_the_latest_turn() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, Default::default());
    let mut request = prompt(false);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("older-submission".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(
        &mut screen,
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "turn_id": "new-turn",
                "prompt_id": "new-prompt",
            }),
        ),
    );
    events(&mut screen, &messages);
    for submission in [Some("older-submission"), Some("unacknowledged"), None] {
        screen.agent_observation_uncertain(
            PANE,
            submission.map(str::to_owned),
            AgentOutcome::TimedOut,
        );
        let all = events(&mut screen, &messages);
        let fact = all
            .iter()
            .find(|e| e["event_type"] == "observation_uncertain")
            .unwrap();
        assert_eq!(fact["submission_id"], json!(submission));
        assert_eq!(fact["reason"], json!(AgentOutcome::TimedOut));
        if submission == Some("older-submission") {
            assert_eq!(fact["turn_id"], "turn");
            assert_eq!(fact["provider_prompt_id"], "prompt");
        } else {
            assert!(fact["turn_id"].is_null());
            assert!(fact["provider_prompt_id"].is_null());
        }
    }
}

#[test]
fn lifecycle_project_uncertainty_is_immediate_and_replayed_after_resolution() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let probe = || {
        rx.try_iter()
            .find_map(|(message, _)| match message {
                PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
                _ => None,
            })
            .unwrap()
    };
    let pane = PaneId::Terminal(TerminalId::new(8));
    let filters = EventSubscription {
        projects: vec!["yinz".into()],
        panes: vec![pane.to_string()],
        kinds: vec!["codex".into()],
        lifecycle_types: vec!["submission_acknowledged".into(), "turn_completed".into()],
        ..Default::default()
    };
    assert!(start(&mut screen, &messages, filters.clone()).is_empty());
    screen.apply_agent_event_projects(probe(), BTreeMap::from([("yinz".into(), Ok(Some(vec![])))]));
    let initial = events(&mut screen, &messages);
    let cursor = initial.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .new_pane(
            pane,
            None,
            Some(Run::Command(RunCommand {
                command: PathBuf::from("codex"),
                cwd: Some(PathBuf::from("/work")),
                ..Default::default()
            })),
            false,
            true,
            NewPanePlacement::default(),
            Some(CLIENT),
            None,
        )
        .unwrap();
    let HookOutcome::Reported(agent) = hook_outcome("codex", &hook("SessionStart")) else {
        panic!("session start must report an agent");
    };
    crate::screen::apply_pane_agent_report(&mut screen, pane, Some(agent)).unwrap();
    screen.refresh_agent_events();
    let stale = probe();
    for name in ["UserPromptSubmit", "Stop"] {
        let hook = hook(name);
        let event = AgentEvent::from_hook(
            "codex",
            TerminalId::new(8),
            &hook,
            serde_json::to_string(&hook).unwrap(),
        );
        screen.observe_agent_event(&event, Some(&hook), Some("new-submission".into()));
    }
    screen.publish_agent_event(PANE, "turn_completed", json!({}));
    screen.publish_agent_event(pane, "turn_completed", json!({"kind":"claude"}));
    screen.publish_agent_event(pane, "state_changed", json!({}));
    let live = events(&mut screen, &messages);
    let uncertain: Vec<_> = live
        .iter()
        .filter(|e| e["event_type"] == "observation_uncertain")
        .cloned()
        .collect();
    assert_eq!(uncertain.len(), 2, "{live:?}");
    for (fact, observed) in uncertain
        .iter()
        .zip(["submission_acknowledged", "turn_completed"])
    {
        assert_eq!(fact["reason"], "project_membership_unresolved");
        assert_eq!(fact["observed_event_type"], observed);
        assert_eq!(fact["projects_resolved_for"], json!([]));
        assert_eq!(fact["submission_id"], "new-submission");
        assert_eq!(fact["turn_id"], "turn");
        assert_eq!(fact["provider_prompt_id"], "prompt");
    }
    screen.invalidate_agent_event_projects();
    screen.apply_agent_event_projects(
        stale,
        BTreeMap::from([("yinz".into(), Ok(Some(vec![pane])))]),
    );
    let current = probe();
    assert!(current > stale);
    screen.publish_agent_event(pane, "turn_completed", json!({}));
    assert!(events(&mut screen, &messages)
        .iter()
        .any(|e| e["reason"] == "project_membership_unresolved"));
    screen.apply_agent_event_projects(current, BTreeMap::from([("yinz".into(), Ok(Some(vec![])))]));
    events(&mut screen, &messages);
    screen.publish_agent_event(pane, "turn_completed", json!({}));
    let resolved = events(&mut screen, &messages);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["event_type"], "checkpoint");

    assert!(start(
        &mut screen,
        &messages,
        EventSubscription {
            cursor: Some(cursor),
            ..filters
        }
    )
    .is_empty());
    screen.apply_agent_event_projects(
        probe(),
        BTreeMap::from([("yinz".into(), Ok(Some(vec![pane])))]),
    );
    let replay = events(&mut screen, &messages);
    for fact in &uncertain {
        assert_eq!(
            replay.iter().find(|e| e["sequence"] == fact["sequence"]),
            Some(fact)
        );
    }
    assert!(!replay.iter().any(|e| e["event_type"] == "turn_completed"));
    screen.publish_agent_event(pane, "turn_completed", json!({}));
    assert!(events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "turn_completed"
            && e["projects_resolved_for"] == json!(["yinz"])));

    // A reader without project filters still sees the original historical facts.
    let raw = start(&mut screen, &messages, Default::default());
    let mut cursor: Value =
        serde_json::from_str(raw.last().unwrap()["cursor"].as_str().unwrap()).unwrap();
    cursor["sequence"] = 0.into();
    let raw = start(
        &mut screen,
        &messages,
        EventSubscription {
            cursor: Some(cursor.to_string()),
            ..Default::default()
        },
    );
    for fact in uncertain {
        let original = raw
            .iter()
            .find(|e| e["sequence"] == fact["sequence"])
            .unwrap();
        assert_eq!(original["event_type"], fact["observed_event_type"]);
        assert_eq!(original["projects_resolved_for"], json!([]));
    }
}

#[test]
fn lifecycle_queued_replacements_and_rejected_reruns_preserve_the_turn() {
    for queued in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        start(&mut screen, &messages, Default::default());
        let mut request = prompt(false);
        if let AgentRequest::Prompt { submission_id, .. } = &mut request {
            *submission_id = Some("chosen".into());
        }
        screen.agent_control_with_clear(request, CLIENT, &writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let acknowledged = events(&mut screen, &messages)
            .into_iter()
            .find(|e| e["event_type"] == "submission_acknowledged")
            .unwrap();
        let waiter = ClientId::new(2);
        screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                submission_id: "chosen".into(),
                timeout_ms: 30_000,
            },
            waiter,
        );
        let replacement = |command: &str| RunCommand {
            command: command.into(),
            ..Default::default()
        };
        if queued {
            for command in ["first", "last"] {
                screen.run_command_in_pane_with_id(TerminalId::new(7), replacement(command), true);
            }
        } else {
            screen.rerun_command_pane_with_id(TerminalId::new(7), None);
        }
        screen.refresh_agent_controls();
        assert!(replies(&messages, waiter).is_empty());
        assert!(events(&mut screen, &messages).is_empty());
        report(&mut screen, hook("Stop"));
        let completed = events(&mut screen, &messages)
            .into_iter()
            .find(|e| e["event_type"] == "turn_completed")
            .unwrap();
        for field in [
            "submission_id",
            "pane_generation",
            "turn_id",
            "conversation_id",
        ] {
            assert_eq!(completed[field], acknowledged[field], "{field}");
        }
        assert_eq!(
            replies(&messages, waiter)[0].outcome,
            AgentOutcome::Completed
        );
        let (tx, rx) = channels::unbounded();
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.senders_mut().to_pty = Some(SenderWithContext::new(tx));
        let pending = tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
        if queued {
            let (id, command, keep_scrollback) = pending.unwrap();
            assert_eq!(command, replacement("last"));
            assert!(keep_scrollback);
            screen.run_command_in_pane_with_id(id, command, keep_scrollback);
        } else {
            assert!(pending.is_none());
            screen.rerun_command_pane_with_id(TerminalId::new(7), None);
        }
        assert_eq!(
            rx.try_iter()
                .filter(|(i, _)| matches!(i, PtyInstruction::ReRunCommandInPane(..)))
                .count(),
            1
        );
        let all = events(&mut screen, &messages);
        let replaced: Vec<_> = all
            .iter()
            .filter(|e| e["event_type"] == "pane_replaced")
            .collect();
        assert_eq!(replaced.len(), 1);
        for field in [
            "submission_id",
            "pane_generation",
            "turn_id",
            "conversation_id",
        ] {
            assert_eq!(replaced[0][field], acknowledged[field], "{field}");
        }
        let spawned: Vec<_> = all
            .iter()
            .filter(|e| e["event_type"] == "pane_spawned")
            .collect();
        assert_eq!(spawned.len(), 1);
        assert_ne!(
            spawned[0]["pane_generation"],
            acknowledged["pane_generation"]
        );
        assert!(spawned[0]["sequence"].as_u64() > replaced[0]["sequence"].as_u64());
    }
}

#[test]
fn lifecycle_pending_projects_retry_without_invalidation() {
    for member in [true, false] {
        let (mut screen, messages, _writes) =
            setup_on_target("codex", PaneTarget::ssh("test-host").unwrap());
        report(&mut screen, hook("SessionStart"));
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let probe = || {
            rx.try_iter().find_map(|(m, _)| match m {
                PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
                _ => None,
            })
        };
        assert!(start(
            &mut screen,
            &messages,
            EventSubscription {
                projects: vec!["yinz".into()],
                ..Default::default()
            }
        )
        .is_empty());
        let version = probe().unwrap();
        for _ in 0..3 {
            let before = Instant::now();
            screen.apply_agent_event_projects(version, BTreeMap::from([("yinz".into(), Ok(None))]));
            assert!(events(&mut screen, &messages).is_empty());
            let timeout = screen
                .agents
                .agent_control_deadline_at(std::time::Instant::now())
                .unwrap();
            assert!(timeout <= Duration::from_millis(100));
            screen.retry_agent_event_projects(before);
            assert!(probe().is_none());
            // Advance the retry clock explicitly: no cwd change, dirty flag, or sleep.
            screen.retry_agent_event_projects(Instant::now() + Duration::from_millis(100));
            assert_eq!(probe(), Some(version));
            screen.retry_agent_event_projects(Instant::now() + Duration::from_secs(1));
            assert!(probe().is_none(), "only one probe may be in flight");
        }
        screen.apply_agent_event_projects(
            version,
            BTreeMap::from([(
                "yinz".into(),
                Ok(Some(if member { vec![PANE] } else { vec![] })),
            )]),
        );
        let initial = events(&mut screen, &messages);
        assert_eq!(
            initial.iter().any(|e| e["event_type"] == "snapshot"),
            member
        );
        assert_eq!(initial.last().unwrap()["event_type"], "ready");
        report(&mut screen, hook("UserPromptSubmit"));
        assert_eq!(
            events(&mut screen, &messages)
                .iter()
                .any(|e| e["event_type"] == "submission_acknowledged"),
            member
        );
        screen.retry_agent_event_projects(Instant::now() + Duration::from_secs(1));
        assert!(probe().is_none());

        // A later unresolved probe preserves membership and can be cancelled.
        screen.invalidate_agent_event_projects();
        let version = probe().unwrap();
        screen.apply_agent_event_projects(version, BTreeMap::from([("yinz".into(), Ok(None))]));
        assert!(!events(&mut screen, &messages)
            .iter()
            .any(|e| e["event_type"] == "project_membership_changed"));
        screen.publish_agent_event(PANE, "state_changed", json!({}));
        let unresolved = events(&mut screen, &messages);
        let fact = unresolved
            .iter()
            .find(|e| e["reason"] == "project_membership_unresolved")
            .unwrap();
        assert_eq!(
            fact["projects"],
            if member { json!(["yinz"]) } else { json!([]) }
        );
        screen.agents.remove_subscriber(WATCHER);
        screen.retry_agent_event_projects(Instant::now() + Duration::from_secs(1));
        assert!(probe().is_none());
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_none());
    }
}

#[test]
fn lifecycle_waits_for_all_requested_projects_and_cancels_pending_subscriptions() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let probe = || {
        rx.try_iter().find_map(|(m, _)| match m {
            PluginInstruction::ResolveAgentEventProjects { version, .. } => Some(version),
            _ => None,
        })
    };
    assert!(start(
        &mut screen,
        &messages,
        EventSubscription {
            projects: vec!["ready".into(), "pending".into()],
            ..Default::default()
        }
    )
    .is_empty());
    let version = probe().unwrap();
    screen.apply_agent_event_projects(
        version,
        BTreeMap::from([
            ("ready".into(), Ok(Some(vec![PANE]))),
            ("pending".into(), Ok(None)),
        ]),
    );
    assert!(events(&mut screen, &messages).is_empty());
    screen.retry_agent_event_projects(Instant::now() + Duration::from_millis(100));
    assert_eq!(probe(), Some(version));
    screen.agents.remove_subscriber(WATCHER);
    screen.apply_agent_event_projects(
        version,
        BTreeMap::from([
            ("ready".into(), Ok(Some(vec![PANE]))),
            ("pending".into(), Ok(None)),
        ]),
    );
    screen.retry_agent_event_projects(Instant::now() + Duration::from_secs(1));
    assert!(probe().is_none());
    assert!(events(&mut screen, &messages).is_empty());
    assert!(screen
        .agents
        .agent_control_deadline_at(std::time::Instant::now())
        .is_none());
}

#[test]
fn lifecycle_warp_preserves_turn_observation_without_migrating_subscribers() {
    for kind in ["claude", "codex", "agy", "muse", "pi"] {
        for completed in [false, true] {
            let (mut source, source_messages, _held) = setup(kind);
            report_kind(&mut source, kind, hook("SessionStart"));
            start(&mut source, &source_messages, EventSubscription::default());
            report_kind(&mut source, kind, hook("UserPromptSubmit"));
            if completed {
                report_kind(&mut source, kind, hook("Stop"));
            }
            let handoff = source.capture_agent_tracking(PANE).unwrap();
            assert!(!handoff.events.turns.is_empty());
            // The source's journal watermark has no meaning on the destination.
            // In-process transfers bypass the wire codec and its serde(skip).
            assert!(handoff
                .events
                .turns
                .iter()
                .all(|turn| turn.payload_loss_sequence.is_none()));
            let (mut destination, messages, _held) = setup(kind);
            destination.agents.stage_transfer_identity(
                PANE,
                (
                    Some(handoff.agent.clone()),
                    Some(handoff),
                    Default::default(),
                ),
            );
            destination.restore_staged_transfer_state(PANE);
            assert!(events(&mut destination, &messages).is_empty());
            start(&mut destination, &messages, EventSubscription::default());
            report_kind(&mut destination, kind, hook("Stop"));
            let observed = events(&mut destination, &messages);
            assert_eq!(
                observed
                    .iter()
                    .filter(|e| e["event_type"] == "turn_completed")
                    .count(),
                usize::from(!completed),
                "{kind}: {observed:?}"
            );
            report_kind(&mut destination, kind, hook("Stop"));
            assert!(!events(&mut destination, &messages)
                .iter()
                .any(|e| e["event_type"] == "turn_completed"));
        }
    }
}

#[test]
fn lifecycle_identified_notification_gap_never_publishes_idle() {
    let (mut screen, messages, _held) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    start(&mut screen, &messages, Default::default());
    let mut trace = Vec::new();
    for hook in [
        native_background_launch("bash", "tool", "Bash"),
        claude_stop("prompt", "LAUNCH", false),
        background_idle("prompt"),
        task_notification("notice", &["bash"]),
        identified_notice("notice", "bash", "tool", "run"),
    ] {
        report_kind(&mut screen, "claude", hook);
        trace.extend(events(&mut screen, &messages));
    }
    assert!(
        !trace.iter().any(|event| event["state"] == "idle"),
        "{trace:?}"
    );
    assert!(trace.iter().any(|event| event["background"] == true));
    let mut stop = claude_stop("notice", "FINAL", false);
    stop.claude_mut().set_notifications(
        identified_notice("notice", "bash", "tool", "run")
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .cloned(),
    );
    report_kind(&mut screen, "claude", stop);
    assert!(events(&mut screen, &messages)
        .iter()
        .any(|event| event["state"] == "idle"));
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].message.as_deref(),
        Some("FINAL")
    );
}

#[test]
fn osc7501_done_does_not_complete_a_correlated_provider_turn() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    start(&mut screen, &messages, EventSubscription::default());
    report(&mut screen, hook("UserPromptSubmit"));
    events(&mut screen, &messages);
    let pane_id = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7));
    screen
        .tab_containing_pane_mut(pane_id)
        .unwrap()
        .get_pane_with_id_mut(pane_id)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b]7501;state=done:app=codex\x07".to_vec());
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, yinz_types::agent::AgentState::Busy);
    assert_eq!(
        status.program_status.current.unwrap().state(),
        yinz_types::program_status::ProgramState::Done
    );
    assert!(!events(&mut screen, &messages)
        .iter()
        .any(|e| e["event_type"] == "turn_completed"));
    report(&mut screen, hook("Stop"));
    assert_eq!(
        events(&mut screen, &messages)
            .iter()
            .filter(|e| e["event_type"] == "turn_completed")
            .count(),
        1
    );
}

const PANE_REF: &str = "123456abcdef";

fn set_controller_source(screen: &mut Screen, messages: &CapturedClientMessages, reference: &str) {
    use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};
    screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
        server_to_client_messages: messages.clone(),
        pane_source: Arc::new(Mutex::new(Some(TerminalSource {
            terminal_id: TerminalId::new(7),
            reference: TerminalSourceRef::Supervisor(reference.into()),
        }))),
        ..Default::default()
    }));
}

fn guarded_controller(
    kind: &str,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    let (mut screen, messages, writes) = setup(kind);
    set_controller_source(&mut screen, &messages, PANE_REF);
    for name in ["SessionStart", "UserPromptSubmit"] {
        let mut event = hook(name);
        if kind == "claude" {
            event = with_notification_source(event, notification_source());
        }
        report_kind(&mut screen, kind, event);
    }
    start(&mut screen, &messages, Default::default());
    (screen, messages, writes)
}

#[test]
fn controller_ref_placement_resolves_on_the_launch_server() {
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};
    let (mut screen, messages, _writes) = guarded_controller("codex");
    for stack in [true, false] {
        let gate = yinz_bus::agent_launch::LaunchGate::new("test.controller".into(), false);
        let destination = screen
            .resolve_launch_tab(
                AgentPlacement::ControllerRef {
                    reference: PANE_REF.into(),
                    stack,
                },
                None,
                CLIENT,
                None,
                &gate,
            )
            .unwrap();
        assert_eq!(
            Some(destination.tab_id),
            screen.tab_id_containing_pane(PANE)
        );
        assert_eq!(destination.stack_controller, stack.then_some(PANE));
    }
    set_controller_source(&mut screen, &messages, "000000000000");
    let gate = yinz_bus::agent_launch::LaunchGate::new("test.moved".into(), false);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::ControllerRef {
                reference: PANE_REF.into(),
                stack: true
            },
            None,
            CLIENT,
            None,
            &gate
        )
        .is_err());
    assert_eq!(
        gate.snapshot().revoked,
        Some(LaunchReason::ControllerClosed)
    );
}

#[test]
fn capture_controller_requires_the_original_pane_ref_and_excludes_workers() {
    let (mut screen, messages, _writes) = guarded_controller("codex");
    let request = AgentRequest::CaptureController {
        pane_ref: PANE_REF.into(),
        pane_id: PANE,
    };
    screen.core.bus.os_input = None;
    let (sender, receiver) = std::sync::mpsc::channel();
    screen.agent_control_with_reply(
        request.clone(),
        crate::screen::agent_control::Reply::Host(sender),
    );
    assert_eq!(receiver.try_recv().unwrap().outcome, AgentOutcome::Failed);

    // The launcher resolved terminal_7. The original pane then moved,
    // and this session assigned terminal_7 to a different supervisor.
    set_controller_source(&mut screen, &messages, "000000000000");
    screen.agent_control(request.clone(), CLIENT);
    let refusal = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(refusal.outcome, AgentOutcome::TargetChanged);
    assert!(refusal.watch_cursor.is_none() && refusal.closeout_target.is_none());

    set_controller_source(&mut screen, &messages, PANE_REF);
    screen.with_pane(PANE, |pane| {
        pane.metadata_mut()
            .insert("yinz.lifecycle.worker".into(), json!({}));
    });
    screen.agent_control(request, CLIENT);
    let worker = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(worker.outcome, AgentOutcome::Rejected);
    assert!(worker.watch_cursor.is_none() && worker.closeout_target.is_none());
}

#[test]
fn capture_controller_replays_events_after_the_captured_turn_boundary() {
    let (mut screen, messages, _held) = setup("codex");
    set_controller_source(&mut screen, &messages, PANE_REF);
    let request = AgentRequest::CaptureController {
        pane_ref: PANE_REF.into(),
        pane_id: PANE,
    };
    report(&mut screen, hook("SessionStart"));
    screen.agent_control(request.clone(), CLIENT);
    let no_turn = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(no_turn.ownership_verified, Some(true));
    assert_eq!(no_turn.outcome, AgentOutcome::StatusUnavailable);
    assert!(no_turn.watch_cursor.is_none() && no_turn.closeout_target.is_none());

    report(&mut screen, hook("UserPromptSubmit"));
    screen.agent_control(request, CLIENT);
    let capture = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(capture.outcome, AgentOutcome::Ok);
    let fence = capture.closeout_target.unwrap();
    assert_eq!(fence, closeout_snapshot(&mut screen, &messages));
    report(&mut screen, hook("Stop"));
    let replay = start(
        &mut screen,
        &messages,
        EventSubscription {
            panes: vec![PANE.to_string()],
            cursor: Some(capture.watch_cursor.unwrap()),
            ..Default::default()
        },
    );
    assert_eq!(replay.last().unwrap()["event_type"], "ready");
    assert!(replay
        .iter()
        .any(|e| e["event_type"] == "turn_completed" && e["turn_id"] == fence.turn));
    assert!(replay
        .iter()
        .all(|e| e["event_type"] != "submission_acknowledged"));
}

fn notify_request(
    fence: &yinz_types::agent::control::CloseoutFence,
    expected: yinz_types::agent::control::ControllerYield,
) -> AgentRequest {
    use yinz_types::agent::control::ControllerTarget;
    AgentRequest::NotifyIfYielded {
        pane_ref: PANE_REF.into(),
        target: ControllerTarget {
            server_instance: fence.server_instance.clone(),
            pane_id: fence.pane_id,
            provider: fence.provider.clone(),
            conversation: fence.conversation.clone(),
            turn: fence.turn.clone(),
        },
        expected,
        expires_at_unix_ms: yinz_types::units::UnixMillis::new(u64::MAX),
        message: "Review the plan".into(),
    }
}

fn question_request(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    kind: &str,
) -> AgentRequest {
    let question = if kind == "claude" {
        with_fields(
            &(hook("PreToolUse")),
            json!({
                "tool_name": "AskUserQuestion",
            }),
        )
    } else {
        with_fields(
            &(hook("Elicitation")),
            json!({
                "pi_dialog_kind": "input",
            }),
        )
    };
    report_kind(screen, kind, question);
    let facts = events(screen, messages);
    let questions: Vec<_> = facts
        .iter()
        .filter(|e| e["event_type"] == "controller_question")
        .collect();
    assert_eq!(questions.len(), 1, "{facts:?}");
    let token = questions[0]["question_token"].as_str().unwrap().to_owned();
    notify_request(
        &closeout_snapshot(screen, messages),
        yinz_types::agent::control::ControllerYield::Question { token },
    )
}

#[test]
fn notify_if_yielded_matching_controller_questions_deliver_once() {
    for kind in ["claude", "pi"] {
        let (mut screen, messages, _writes) = guarded_controller(kind);
        let request = question_request(&mut screen, &messages, kind);
        if kind == "pi" {
            assert!(screen.agent_status_for_test().agent.detail.is_none());
        }
        screen.agent_control(request, CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        assert_eq!(screen.notices.notification_history.len(), 1);
        assert_eq!(
            screen.notices.notification_history[0].info.message,
            "Review the plan"
        );
    }
}

#[test]
fn notify_if_yielded_question_survives_an_older_claude_stop() {
    for name in ["Stop", "StopFailure"] {
        let (mut screen, messages, _writes) = guarded_controller("claude");
        let request = question_request(&mut screen, &messages, "claude");
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook(name)),
                json!({
                    "prompt_id": "older",
                }),
            ),
        );
        screen.agent_control(request, CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Ok,
            "{name}"
        );
    }
}

#[test]
fn notify_if_yielded_question_requires_fresh_evidence_after_eviction() {
    let (mut screen, messages, _writes) = guarded_controller("claude");
    let request = question_request(&mut screen, &messages, "claude");
    screen.publish_agent_event(
        PANE,
        "observation_uncertain",
        json!({"turn_id":"turn","provider_prompt_id":"other","reason":"turn_tracking_limit"}),
    );
    screen.agent_control(request.clone(), CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    for index in 0..33 {
        let hook = task_notification(&format!("background-{index}"), &["task"]);
        let event = AgentEvent::from_hook(
            "claude",
            TerminalId::new(7),
            &hook,
            serde_json::to_string(&hook).unwrap(),
        );
        screen.observe_agent_event(&event, Some(&hook), None);
    }
    screen.agent_control(request, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected
    );
    // Flush the bounded watch batches before asking for a fresh question.
    let mut lost = false;
    loop {
        let batch = events(&mut screen, &messages);
        if batch.is_empty() {
            break;
        }
        lost |= batch.iter().any(|event| {
            event["reason"] == "turn_tracking_limit" && event["provider_prompt_id"] == "prompt"
        });
    }
    assert!(lost);
    let fresh = question_request(&mut screen, &messages, "claude");
    screen.agent_control(fresh, CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
}

#[test]
fn notify_if_yielded_rechecks_payload_loss_at_dispatch() {
    use yinz_types::agent::control::ControllerYield;
    for question in [false, true] {
        let (mut screen, messages, _writes) = guarded_controller("pi");
        let stale = if question {
            question_request(&mut screen, &messages, "pi")
        } else {
            report_kind(
                &mut screen,
                "pi",
                with_fields(
                    &(hook("Stop")),
                    json!({
                        "source": "idle",
                    }),
                ),
            );
            let fence = closeout_snapshot(&mut screen, &messages);
            notify_request(
                &fence,
                ControllerYield::Completion {
                    input_revision: fence.input_revision,
                },
            )
        };
        screen.publish_agent_event(
            PANE,
            "state_changed",
            json!({"detail":"x".repeat(64 * 1024)}),
        );
        screen.agent_control(stale, CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected
        );
        assert!(screen.notices.notification_history.is_empty());
        events(&mut screen, &messages);
        let fresh = question_request(&mut screen, &messages, "pi");
        screen.agent_control(fresh, CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    }
}

#[test]
fn notify_if_yielded_claude_permission_overlay_preserves_the_foreground_question() {
    use yinz_types::agent::{
        claude_permissions::{Status, DETAIL},
        AgentWaitReason,
    };
    let (mut screen, messages, _writes) = guarded_controller("claude");
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    let permission = screen.agent_status_for_test().agent;
    assert_eq!(permission.wait_reason, Some(AgentWaitReason::Permission));
    assert_eq!(permission.waiting_on.as_deref(), Some(DETAIL));
    let request = question_request(&mut screen, &messages, "claude");
    let question = screen.agent_status_for_test().agent;
    assert_eq!(question.wait_reason, Some(AgentWaitReason::Question));
    assert_eq!(question.waiting_on.as_deref(), Some("a question"));
    assert_eq!(question.detail.as_deref(), Some("AskUserQuestion"));
    screen.agent_control(request, CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    assert_eq!(screen.notices.notification_history.len(), 1);
}

#[test]
fn notify_if_yielded_worker_background_and_unidentified_questions_stay_silent_on_replay_and_live() {
    for source in ["worker", "notification", "unknown"] {
        let (mut screen, messages, _writes) = guarded_controller("claude");
        let snapshot = start(&mut screen, &messages, Default::default());
        let cursor = snapshot.last().unwrap()["cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut question = match source {
            "worker" => claude_worker("PreToolUse", "worker"),
            "notification" => {
                report_kind(
                    &mut screen,
                    "claude",
                    task_notification("background", &["one"]),
                );
                with_fields(
                    &(hook("PreToolUse")),
                    json!({
                        "prompt_id": "background",
                    }),
                )
            },
            _ => with_fields(
                &(hook("PreToolUse")),
                json!({
                    "prompt_id": null,
                }),
            ),
        };
        question.tool_mut().tool_name = (Some("AskUserQuestion".into())).into();
        report_kind(&mut screen, "claude", question);
        let live = events(&mut screen, &messages);
        let replay = start(
            &mut screen,
            &messages,
            EventSubscription {
                cursor: Some(cursor),
                ..Default::default()
            },
        );
        for facts in [live, replay] {
            assert!(
                facts.iter().any(|e| e["event_type"] == "needs_input"),
                "{source}: {facts:?}"
            );
            assert!(
                facts
                    .iter()
                    .all(|e| e["event_type"] != "controller_question"),
                "{source}: {facts:?}"
            );
        }
    }
}

#[test]
fn notify_if_yielded_rechecks_question_after_intervening_screen_updates() {
    for change in ["input", "permission", "replacement", "turn"] {
        let (mut screen, messages, _writes) = guarded_controller("pi");
        let request = question_request(&mut screen, &messages, "pi");
        match change {
            "input" => {
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .write_to_active_terminal(&None, b"x".to_vec(), false, CLIENT, None)
                    .unwrap();
            },
            "permission" => report_kind(&mut screen, "pi", hook("PermissionRequest")),
            "replacement" => {
                let replacement = question_request(&mut screen, &messages, "pi");
                assert_ne!(request, replacement);
            },
            _ => report_kind(
                &mut screen,
                "pi",
                with_fields(
                    &(hook("UserPromptSubmit")),
                    json!({
                        "turn_id": "new",
                    }),
                ),
            ),
        }
        screen.agent_control(request, CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            if change == "turn" {
                AgentOutcome::TargetChanged
            } else {
                AgentOutcome::Rejected
            },
            "{change}"
        );
        assert!(screen.notices.notification_history.is_empty());
    }
}

#[test]
fn notify_if_yielded_idle_checks_pane_reference_instance_and_input_revision() {
    use yinz_types::agent::control::ControllerYield;
    let (mut screen, messages, _writes) = guarded_controller("codex");
    report(&mut screen, hook("Stop"));
    let fence = closeout_snapshot(&mut screen, &messages);
    let revision = screen.agent_status_for_test().input_revision.unwrap();
    let matching = notify_request(
        &fence,
        ControllerYield::Completion {
            input_revision: revision,
        },
    );
    for field in ["reference", "instance", "pane"] {
        let mut request = matching.clone();
        let AgentRequest::NotifyIfYielded {
            pane_ref, target, ..
        } = &mut request
        else {
            unreachable!()
        };
        match field {
            "reference" => *pane_ref = "000000000000".into(),
            "instance" => target.server_instance.push_str("-previous"),
            _ => target.pane_id = PaneId::Terminal(TerminalId::new(1)),
        }
        screen.agent_control(request, CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::TargetChanged
        );
        assert!(screen.notices.notification_history.is_empty());
    }
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"draft".to_vec(), false, CLIENT, None)
        .unwrap();
    screen.agent_control(matching, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::InputRevisionMismatch
    );
    assert!(screen.notices.notification_history.is_empty());

    let live = screen.agent_status_for_test();
    assert_eq!(live.agent.state, AgentState::Idle);
    screen.agent_control(
        notify_request(
            &fence,
            ControllerYield::Completion {
                input_revision: live.input_revision.unwrap(),
            },
        ),
        CLIENT,
    );
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    assert_eq!(screen.notices.notification_history.len(), 1);
    let toast = &screen.notices.notification_history[0].info;
    assert_eq!(toast.outcome.as_ref().unwrap().original.pane_id, Some(PANE));
}

#[test]
fn notify_if_yielded_requires_recorded_success_even_when_idle() {
    use yinz_types::agent::control::ControllerYield;
    for name in ["Stop", "Interrupt", "StopFailure", "ElicitationResult"] {
        let (mut screen, messages, _writes) = guarded_controller("pi");
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook(name)),
                json!({
                    "source": "idle",
                }),
            ),
        );
        let fence = closeout_snapshot(&mut screen, &messages);
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        for revision in [fence.input_revision, fence.input_revision + 1] {
            let request = notify_request(
                &fence,
                ControllerYield::Completion {
                    input_revision: revision,
                },
            );
            screen.agent_control(request, CLIENT);
            let expected = match (name, revision == fence.input_revision) {
                ("Stop", true) => AgentOutcome::Ok,
                ("Stop", false) => AgentOutcome::InputRevisionMismatch,
                _ => AgentOutcome::Rejected,
            };
            assert_eq!(replies(&messages, CLIENT)[0].outcome, expected, "{name}");
        }
        assert_eq!(
            screen.notices.notification_history.len(),
            usize::from(name == "Stop")
        );
    }
}

#[test]
fn notify_if_yielded_expires_before_enqueue() {
    use yinz_types::agent::control::ControllerYield;
    let (mut screen, messages, _writes) = guarded_controller("codex");
    let fence = closeout_snapshot(&mut screen, &messages);
    report(&mut screen, hook("Stop"));
    let mut request = notify_request(
        &fence,
        ControllerYield::Completion {
            input_revision: fence.input_revision,
        },
    );
    let AgentRequest::NotifyIfYielded {
        expires_at_unix_ms, ..
    } = &mut request
    else {
        unreachable!()
    };
    *expires_at_unix_ms = yinz_types::units::UnixMillis::new(1);
    screen.agent_control(request, CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Expired);
    assert!(screen.notices.notification_history.is_empty());
}

#[test]
fn notify_if_yielded_refuses_an_evicted_claude_completion() {
    use yinz_types::agent::control::ControllerYield;
    let (mut screen, messages, _writes) = guarded_controller("claude");
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "finished", false),
    );
    let fence = closeout_snapshot(&mut screen, &messages);
    let request = notify_request(
        &fence,
        ControllerYield::Completion {
            input_revision: fence.input_revision,
        },
    );
    screen.agent_control(request.clone(), CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);

    // Fill the event history independently of the live controller state. These
    // Claude observations share the turn_id but have distinct prompt IDs.
    for index in 0..33 {
        let hook = task_notification(&format!("background-{index}"), &["task"]);
        let event = AgentEvent::from_hook(
            "claude",
            TerminalId::new(7),
            &hook,
            serde_json::to_string(&hook).unwrap(),
        );
        screen.observe_agent_event(&event, Some(&hook), None);
    }
    assert_eq!(closeout_snapshot(&mut screen, &messages), fence);
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    screen.agent_control(request, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected
    );
    assert_eq!(screen.notices.notification_history.len(), 1);
}

#[test]
fn notify_if_yielded_completion_refuses_background_work() {
    use yinz_types::agent::control::ControllerYield;
    let (mut screen, messages, _writes) = guarded_controller("claude");
    let fence = closeout_snapshot(&mut screen, &messages);
    let request = notify_request(
        &fence,
        ControllerYield::Completion {
            input_revision: fence.input_revision,
        },
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "finished", true),
    );
    assert!(screen.agent_status_for_test().background);
    screen.agent_control(request, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected
    );
    assert!(screen.notices.notification_history.is_empty());
}
