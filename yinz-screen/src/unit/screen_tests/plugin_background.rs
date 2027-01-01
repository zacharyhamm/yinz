//! Background work reported by agents whose provider a plugin registered.
use super::agent_control::*;
use super::*;
use crate::hook_fixtures::with_fields;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use yinz_ipc::ipc::EventSubscription;
use yinz_types::agent::control::{AgentOutcome, AgentRequest, AgentResponse};
use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
use yinz_types::agent::{hook_outcome, AgentHook, AgentState, HookOutcome};

/// A provider that is not built in, registered until the test ends.
pub(super) struct Provider {
    kind: &'static str,
    owner: u64,
}

impl Provider {
    pub(super) fn new(kind: &'static str, owner: u64, input: Option<AgentInput>) -> Self {
        register(
            owner,
            AgentProvider {
                kind: kind.into(),
                executable: kind.into(),
                input,
                ..Default::default()
            },
        )
        .unwrap();
        Self { kind, owner }
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        unregister_owner(self.owner);
    }
}

fn running(name: &str, task_ids: &[&str]) -> AgentHook {
    with_fields(
        &hook(name),
        json!({"background_work": {"state": "running", "task_ids": task_ids}}),
    )
}

fn ended(name: &str) -> AgentHook {
    with_fields(&hook(name), json!({"background_work": {"state": "ended"}}))
}

fn reply(messages: &CapturedClientMessages) -> AgentResponse {
    replies(messages, CLIENT).pop().expect("a reply")
}

fn idle_wait_is_pending(screen: &mut Screen, messages: &CapturedClientMessages) {
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(messages, CLIENT).is_empty());
}

/// Complete one prompted turn whose last hook is `stop`.
fn complete(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    kind: &str,
    stop: AgentHook,
) -> AgentResponse {
    report_kind(screen, kind, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, writes);
    finish_paste(writes);
    report_kind(screen, kind, hook("UserPromptSubmit"));
    report_kind(screen, kind, stop);
    reply(messages)
}

#[test]
fn plugin_background_work_holds_idle_waits_and_close_completed_until_it_ends() {
    let provider = Provider::new("background-input-test", 71_101, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, messages, writes) = setup(kind);
    let completed = complete(
        &mut screen,
        &messages,
        &writes,
        kind,
        running("Stop", &["sub-1", "sub-2"]),
    );
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.background);
    assert_eq!(completed.background_tasks, ["sub-1", "sub-2"]);
    let submission = completed.submission_id.unwrap();

    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(status.ready, "the agent can still take a prompt");
    let status = serde_json::to_value(status).unwrap();
    assert_eq!(status["background"], true);
    assert_eq!(status["background_tasks"], json!(["sub-1", "sub-2"]));

    idle_wait_is_pending(&mut screen, &messages);
    close_completed(&mut screen, &submission);
    let refused = reply(&messages);
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(
        refused.message.as_deref(),
        Some("worker background work is still running")
    );
    assert!(screen.tab_containing_pane(PANE).is_some());

    // Each report replaces the one before it, also when it names no tasks.
    report_kind(&mut screen, kind, running("BackgroundWork", &["sub-2"]));
    assert_eq!(screen.agent_status_for_test().background_tasks, ["sub-2"]);
    report_kind(
        &mut screen,
        kind,
        with_fields(
            &hook("BackgroundWork"),
            json!({"background_work": {"state": "running"}}),
        ),
    );
    assert!(screen.agent_status_for_test().background);
    assert!(screen.agent_status_for_test().background_tasks.is_empty());
    assert!(replies(&messages, CLIENT).is_empty());

    report_kind(&mut screen, kind, ended("BackgroundWork"));
    let idle = reply(&messages);
    assert_eq!(idle.outcome, AgentOutcome::Ok);
    assert!(!idle.background);
    assert!(!idle.agents[0].background);
    close_completed(&mut screen, &submission);
    assert_eq!(reply(&messages).outcome, AgentOutcome::Ok);
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn plugin_background_work_without_an_end_report_lasts_until_recovery() {
    // A provider without prompt input skips the readiness checks of an idle wait.
    for (kind, owner, input) in [
        ("background-lost-test", 71_102, Some(AgentInput::default())),
        ("background-lost-status-test", 71_103, None),
    ] {
        let provider = Provider::new(kind, owner, input);
        let kind = provider.kind;
        let (mut screen, messages, _writes) = setup(kind);
        // The hook that first creates the lifecycle can carry the report.
        report_kind(&mut screen, kind, running("SessionStart", &["lost"]));
        idle_wait_is_pending(&mut screen, &messages);
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
        let timed_out = reply(&messages);
        assert_eq!(timed_out.outcome, AgentOutcome::TimedOut, "{kind}");
        assert_eq!(timed_out.agents[0].background_tasks, ["lost"], "{kind}");
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(7 * 24 * 60 * 60));
        assert!(screen.agent_status_for_test().background, "{kind}");

        screen.agent_control(recover(), CLIENT);
        assert_eq!(reply(&messages).outcome, AgentOutcome::Ok, "{kind}");
        assert!(!screen.agent_status_for_test().background, "{kind}");
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(reply(&messages).outcome, AgentOutcome::Ok, "{kind}");
    }
}

#[test]
fn plugin_background_recovery_without_prompt_input_requires_reported_work() {
    let provider = Provider::new("background-recover-test", 71_104, None);
    let (mut screen, messages, _writes) = setup(provider.kind);
    report_kind(&mut screen, provider.kind, hook("SessionStart"));
    screen.agent_control(recover(), CLIENT);
    let refused = reply(&messages);
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(
        refused.message.as_deref(),
        Some("recovery requires an agent that accepts prompts")
    );
}

#[test]
fn plugin_background_reports_from_elsewhere_change_nothing() {
    let provider = Provider::new("background-other-test", 71_105, Some(AgentInput::default()));
    let kind = provider.kind;
    let elsewhere = |report: AgentHook| {
        [
            (
                "conversation",
                kind,
                with_fields(&report, json!({"session_id": "other"})),
            ),
            (
                "worker",
                kind,
                with_fields(&report, json!({"agent_id": "worker"})),
            ),
            (
                "archive",
                kind,
                with_fields(&report, json!({"archive_only": true})),
            ),
            ("kind", "codex", report),
        ]
    };
    let (mut screen, _messages, _writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    for (case, kind, report) in elsewhere(running("BackgroundWork", &["foreign"])) {
        report_kind(&mut screen, kind, report);
        assert!(!screen.agent_status_for_test().background, "{case}");
    }
    report_kind(&mut screen, kind, running("BackgroundWork", &["own"]));
    for report in [
        ended("BackgroundWork"),
        running("BackgroundWork", &["foreign"]),
    ] {
        for (case, kind, report) in elsewhere(report) {
            report_kind(&mut screen, kind, report);
            let status = screen.agent_status_for_test();
            assert!(status.background, "{case}");
            assert_eq!(status.background_tasks, ["own"], "{case}");
        }
    }
}

#[test]
fn plugin_background_work_ends_with_the_conversation_and_the_agent() {
    let provider = Provider::new("background-end-test", 71_106, Some(AgentInput::default()));
    let kind = provider.kind;
    for end in ["session_end", "replaced", "exited"] {
        let (mut screen, messages, _writes) = setup(kind);
        report_kind(&mut screen, kind, running("SessionStart", &["task"]));
        assert!(screen.agent_status_for_test().background, "{end}");
        match end {
            "session_end" => report_kind(&mut screen, kind, hook("SessionEnd")),
            "replaced" => {},
            _ => {
                let HookOutcome::Reported(mut agent) = hook_outcome(kind, &hook("SessionStart"))
                else {
                    panic!("startup reports an agent");
                };
                agent.state = AgentState::Exited;
                crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
                assert!(!screen.agent_status_for_test().background, "{end}");
            },
        }
        let session = if end == "replaced" {
            "next"
        } else {
            "conversation"
        };
        report_kind(
            &mut screen,
            kind,
            with_fields(&hook("SessionStart"), json!({"session_id": session})),
        );
        assert!(!screen.agent_status_for_test().background, "{end}");
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(reply(&messages).outcome, AgentOutcome::Ok, "{end}");
    }
}

#[test]
fn plugin_background_work_survives_later_turns_and_still_takes_prompts() {
    let provider = Provider::new("background-later-test", 71_107, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, messages, writes) = setup(kind);
    report_kind(&mut screen, kind, running("SessionStart", &["task"]));
    // These hooks say nothing about background work.
    let completed = complete(&mut screen, &messages, &writes, kind, hook("Stop"));
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.background);
    assert_eq!(completed.background_tasks, ["task"]);

    // A turn that ends together with the work leaves nothing pending.
    let completed = complete(&mut screen, &messages, &writes, kind, ended("Stop"));
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(!completed.background);
}

/// The order docs/AGENT_CLI.md asks for when the agent starts a turn with the work's result.
#[test]
fn plugin_background_end_on_the_follow_up_turn_keeps_the_final_answer() {
    let provider = Provider::new(
        "background-follow-up-test",
        71_113,
        Some(AgentInput::default()),
    );
    let kind = provider.kind;
    let says = |report: AgentHook, turn: &str, message: &str| {
        with_fields(
            &report,
            json!({"turn_id": turn, "last_assistant_message": message}),
        )
    };
    for end_on_stop in [false, true] {
        let (mut screen, messages, writes) = setup(kind);
        let stop = says(running("Stop", &["task"]), "turn", "INTERIM");
        let completed = complete(&mut screen, &messages, &writes, kind, stop);
        assert_eq!(completed.message.as_deref(), Some("INTERIM"));
        let submission = completed.submission_id.unwrap();
        idle_wait_is_pending(&mut screen, &messages);
        close_completed(&mut screen, &submission);
        assert_eq!(reply(&messages).outcome, AgentOutcome::Rejected);

        let (submit, stop) = if end_on_stop {
            (hook("UserPromptSubmit"), ended("Stop"))
        } else {
            (ended("UserPromptSubmit"), hook("Stop"))
        };
        let submit = with_fields(&submit, json!({"turn_id": "follow-up"}));
        report_kind(&mut screen, kind, submit);
        assert!(replies(&messages, CLIENT).is_empty());
        close_completed(&mut screen, &submission);
        assert_eq!(reply(&messages).outcome, AgentOutcome::Rejected);

        report_kind(&mut screen, kind, says(stop, "follow-up", "FINAL"));
        let idle = reply(&messages);
        assert_eq!(idle.outcome, AgentOutcome::Ok);
        assert_eq!(idle.message.as_deref(), Some("FINAL"));
        assert!(!idle.background);
    }
}

#[test]
fn plugin_background_report_on_a_late_hook_of_an_interrupted_turn_counts() {
    let provider = Provider::new("background-late-test", 71_108, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, messages, _writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    report_kind(&mut screen, kind, hook("UserPromptSubmit"));
    report_kind(&mut screen, kind, running("PreToolUse", &["task"]));
    report_kind(&mut screen, kind, hook("Interrupt"));
    assert!(screen.agent_status_for_test().background);
    report_kind(&mut screen, kind, ended("PostToolUse"));
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.background);
    assert!(replies(&messages, CLIENT).is_empty());
}

#[test]
fn plugin_background_work_keeps_an_unconfirmed_prompt_from_settling() {
    let provider = Provider::new("background-claim-test", 71_109, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, messages, writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
    let submission_id = reply(&messages).submission_id.unwrap();
    report_kind(&mut screen, kind, running("BackgroundWork", &[]));
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            submission_id,
            expected_session_id: None,
            timeout_ms: 60_000,
        },
        CLIENT,
    );
    let settle = |screen: &mut Screen| {
        // The first pass retires the claim. The second answers its waiter.
        for _ in 0..2 {
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(10));
        }
    };
    settle(&mut screen);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, kind, ended("BackgroundWork"));
    settle(&mut screen);
    assert_eq!(reply(&messages).outcome, AgentOutcome::Interrupted);
}

/// Only builtin providers can reset or clear, and any provider but Claude can report.
#[test]
fn plugin_background_reports_refuse_resets_and_draft_clearing() {
    let (mut screen, messages, writes) = setup("codex");
    report_kind(&mut screen, "codex", running("SessionStart", &["task"]));
    let mut reset = prompt(true);
    if let AgentRequest::Prompt { prompt, .. } = &mut reset {
        *prompt = "/new".into();
    }
    screen.agent_control(reset, CLIENT);
    assert_eq!(reply(&messages).outcome, AgentOutcome::Rejected);
    let input_revision = screen.agent_status_for_test().input_revision.unwrap();
    screen.agent_control(
        AgentRequest::ClearDraft {
            pane_id: PANE,
            expected_session_id: "conversation".into(),
            input_revision,
            confirm_discard: true,
            interrupted: false,
            timeout_ms: 30_000,
        },
        CLIENT,
    );
    let refused = reply(&messages);
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(
        refused.message.as_deref(),
        Some("background work is still running")
    );
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn plugin_background_changes_publish_agent_events() {
    const WATCHER: ClientId = ClientId::new(99);
    fn events(screen: &mut Screen, messages: &CapturedClientMessages) -> Vec<Value> {
        if screen.agents.event_snapshot_dirty() {
            screen.refresh_agent_events();
        }
        screen.flush_agent_events();
        messages
            .lock()
            .unwrap()
            .remove(&WATCHER)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|message| match message {
                ServerToClientMsg::EventUpdate { event_json, .. } => {
                    Some(serde_json::from_str(&event_json).unwrap())
                },
                _ => None,
            })
            .collect()
    }
    fn changes(events: &[Value]) -> Vec<bool> {
        events
            .iter()
            .filter(|event| event["event_type"] == "background_changed")
            .map(|event| event["background"].as_bool().unwrap())
            .collect()
    }
    let provider = Provider::new("background-event-test", 71_110, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, messages, _writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    screen.subscribe_agent_events(WATCHER, EventSubscription::default());
    events(&mut screen, &messages);

    report_kind(&mut screen, kind, hook("UserPromptSubmit"));
    report_kind(&mut screen, kind, running("Stop", &["task"]));
    let stopped = events(&mut screen, &messages);
    assert_eq!(changes(&stopped), [true]);
    let turn = stopped
        .iter()
        .find(|event| event["event_type"] == "turn_completed")
        .unwrap();
    assert_eq!(turn["background"], true);
    assert_eq!(turn["state"], "idle");
    report_kind(&mut screen, kind, ended("BackgroundWork"));
    assert_eq!(changes(&events(&mut screen, &messages)), [false]);

    report_kind(&mut screen, kind, running("BackgroundWork", &["lost"]));
    assert_eq!(changes(&events(&mut screen, &messages)), [true]);
    screen.agent_control(recover(), CLIENT);
    assert_eq!(changes(&events(&mut screen, &messages)), [false]);
}

#[test]
fn plugin_background_reports_leave_claude_and_silent_providers_alone() {
    let (mut screen, messages, writes) = setup("claude");
    let completed = complete(
        &mut screen,
        &messages,
        &writes,
        "claude",
        running("Stop", &["task"]),
    );
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(!completed.background, "Claude has its own evidence");
    assert!(!screen.agent_status_for_test().background);

    let provider = Provider::new(
        "background-silent-test",
        71_111,
        Some(AgentInput::default()),
    );
    let (mut screen, messages, writes) = setup(provider.kind);
    let completed = complete(&mut screen, &messages, &writes, provider.kind, hook("Stop"));
    assert!(!completed.background);
    assert!(completed.background_tasks.is_empty());
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(reply(&messages).outcome, AgentOutcome::Ok);
    close_completed(&mut screen, &completed.submission_id.unwrap());
    assert_eq!(reply(&messages).outcome, AgentOutcome::Ok);
}

#[test]
fn plugin_background_task_ids_are_bounded_without_losing_the_report() {
    let provider = Provider::new("background-bound-test", 71_112, Some(AgentInput::default()));
    let kind = provider.kind;
    let (mut screen, _messages, _writes) = setup(kind);
    let mut task_ids = vec![
        String::new(),
        "line\nbreak".into(),
        "x".repeat(257),
        "kept".into(),
        "kept".into(),
    ];
    report_kind(
        &mut screen,
        kind,
        with_fields(
            &hook("SessionStart"),
            json!({"background_work": {"state": "running", "task_ids": task_ids}}),
        ),
    );
    assert_eq!(screen.agent_status_for_test().background_tasks, ["kept"]);
    task_ids.extend((0..100).map(|index| format!("task-{index}")));
    report_kind(
        &mut screen,
        kind,
        with_fields(
            &hook("BackgroundWork"),
            json!({"background_work": {"state": "running", "task_ids": task_ids}}),
        ),
    );
    let status = screen.agent_status_for_test();
    assert!(status.background);
    assert_eq!(status.background_tasks.len(), 64);
}

#[test]
fn plugin_background_reports_leave_a_prompt_in_preparation_running() {
    let provider = Provider::new(
        "background-prepare-test",
        71_114,
        Some(AgentInput::default()),
    );
    let kind = provider.kind;
    let composer = json!({"composer": {"state": "empty"}});
    for (case, reports, sent) in [
        ("running", vec![running("BackgroundWork", &["task"])], true),
        ("ended", vec![ended("BackgroundWork")], true),
        (
            "repeated",
            vec![
                running("BackgroundWork", &["task"]),
                ended("BackgroundWork"),
            ],
            true,
        ),
        ("another hook", vec![hook("Unrecognized")], false),
        (
            "another hook first",
            vec![hook("Unrecognized"), ended("BackgroundWork")],
            false,
        ),
        ("on a turn's end", vec![ended("Stop")], false),
        (
            "with a composer",
            vec![with_fields(&ended("BackgroundWork"), composer)],
            false,
        ),
        (
            "worker",
            vec![with_fields(
                &ended("BackgroundWork"),
                json!({"agent_id": "worker"}),
            )],
            false,
        ),
    ] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        let now = Instant::now();
        screen.agent_control_at(
            prompt(true),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        finish_paste(&writes);
        for report in reports {
            report_kind(&mut screen, kind, report);
        }
        let mut written = finish_paste(&writes);
        for step in 1..=20 {
            screen.refresh_agent_controls_at(now + Duration::from_millis(step * 100));
            written.extend(finish_paste(&writes));
        }
        assert_eq!(
            written.ends_with(b"\x1b[200~review\x1b[201~\r"),
            sent,
            "{case}: {written:?}"
        );
        if sent {
            assert!(replies(&messages, CLIENT).is_empty(), "{case}");
        } else {
            let cancelled = reply(&messages);
            assert_eq!(cancelled.outcome, AgentOutcome::Interrupted, "{case}");
            assert!(cancelled.message.unwrap().contains("activity changed"));
        }
    }
}
