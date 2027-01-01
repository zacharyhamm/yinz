use super::*;
use crate::hook_fixtures::{flat_hook, with_fields};
use crate::screen::thread_main::{apply_queued_agent_report, process_instruction, EventLoopState};
use serde_json::json;
use std::time::{Duration, Instant};
use yinz_types::agent::control::{
    AgentOutcome, AgentRequest, AgentResponse, NotReadyReason, PromptDelivery, WebTerminalInput,
};
use yinz_types::agent::hook_model::HookField;
use yinz_types::agent::report::{AgentReport, AgentReportState};
use yinz_types::agent::{hook_outcome, AgentEvent, AgentHook, AgentState, HookOutcome};
use yinz_types::command::PaneTarget;
use yinz_types::internal_ids::PluginId;
use yinz_types::keys::{BareKey, KeyWithModifier};

#[path = "agent_control/declared_reset.rs"]
mod declared_reset;

pub(super) const PANE: PaneId = PaneId::Terminal(TerminalId::new(7));
pub(super) const CLIENT: ClientId = ClientId::new(1);

pub(super) fn setup(
    command: &str,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    setup_on_target(command, PaneTarget::Local)
}

fn setup_on_target(
    command: &str,
    target: PaneTarget,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    setup_with_size(command, target, Size { cols: 80, rows: 24 })
}

fn setup_with_size(
    command: &str,
    target: PaneTarget,
    size: Size,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    setup_with_placement(command, target, size, NewPanePlacement::default())
}

fn setup_with_placement(
    command: &str,
    target: PaneTarget,
    size: Size,
    placement: NewPanePlacement,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    setup_with_pane_limit(command, target, size, placement, None)
}

fn setup_with_pane_limit(
    command: &str,
    target: PaneTarget,
    size: Size,
    placement: NewPanePlacement,
    max_panes: Option<usize>,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    let mut screen = create_non_mirrored_screen(size);
    screen.core.max_panes = max_panes;
    let os = FakeInputOutput::default();
    let messages = os.server_to_client_messages.clone();
    screen.core.bus.os_input = Some(Box::new(os));
    let (to_writer, writes) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(to_writer));
    new_tab(&mut screen, 1, TabId::new(0));
    let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.new_pane(
        PANE,
        Some("codex".into()),
        (!command.is_empty()).then(|| {
            Run::Command(RunCommand {
                command: PathBuf::from("env"),
                args: vec![
                    format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
                    command.into(),
                ],
                cwd: Some(PathBuf::from("/work")),
                target,
                ..Default::default()
            })
        }),
        false,
        true,
        placement,
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
        .unwrap();
    if max_panes.is_some() {
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
    }
    (screen, messages, writes)
}

fn pane_targets() -> [PaneTarget; 2] {
    [PaneTarget::Local, PaneTarget::ssh("test-host").unwrap()]
}

pub(super) fn replies(messages: &CapturedClientMessages, client: ClientId) -> Vec<AgentResponse> {
    messages
        .lock()
        .unwrap()
        .remove(&client)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|message| match message {
            ServerToClientMsg::AgentControl(response) => Some(response),
            _ => None,
        })
        .collect()
}

#[test]
fn bubblewrap_support_probe_confirms_the_exact_token() {
    let (mut screen, messages, _writes) = setup("bash");
    screen.agent_control(AgentRequest::SpawnBubblewrapSupport, CLIENT);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Ok);
    assert_eq!(response.output.as_deref(), Some("agent-bubblewrap-v1"));
}

pub(super) fn hook(name: &str) -> AgentHook {
    flat_hook(json!({
        "hook_event_name": name,
        "session_id": "conversation",
        "turn_id": "turn",
        "prompt_id": "prompt",
        "_yinz_claude_turn_complete": (name == "Stop").then_some(true),
        "_yinz_agy_turn_complete": (name == "Stop").then_some(true),
        "source": (name == "SessionStart").then_some("startup"),
        "prompt": (name == "UserPromptSubmit").then_some("review"),
    }))
}

pub(super) fn permission_wait(kind: &str) -> AgentHook {
    if kind == "claude" {
        with_fields(
            &(hook("Notification")),
            json!({
                "notification_type": "elicitation_dialog",
            }),
        )
    } else {
        hook("PermissionRequest")
    }
}

pub(super) fn report(screen: &mut Screen, hook: AgentHook) {
    report_kind(screen, "codex", hook);
}

pub(super) fn report_kind(screen: &mut Screen, kind: &str, hook: AgentHook) {
    let state = match hook_outcome(kind, &hook) {
        HookOutcome::Ended => AgentReportState::Clear,
        HookOutcome::Reported(agent) => AgentReportState::Set(agent),
        HookOutcome::Nothing => AgentReportState::Unchanged,
    };
    report_state(screen, kind, hook, state);
}

fn report_state(screen: &mut Screen, kind: &str, hook: AgentHook, state: AgentReportState) {
    queue_report(screen, TerminalId::new(7), kind, hook, state);
    screen.refresh_agent_controls();
}

fn queue_report(
    screen: &mut Screen,
    terminal: TerminalId,
    kind: &str,
    hook: AgentHook,
    state: AgentReportState,
) {
    apply_queued_agent_report(
        screen,
        &AgentReport {
            report_id: "00000000-0000-4000-8000-000000000001".into(),
            pane_id: PaneId::Terminal(terminal),
            state,
            event: Some(AgentEvent::from_hook(
                kind,
                terminal,
                &hook,
                serde_json::to_string(&hook).unwrap(),
            )),
            trace: false,
            process_id: ProcessId::new(42),
            kind: kind.into(),
        },
        Instant::now(),
    )
    .unwrap();
}

pub(super) fn reported_lifecycle(screen: &Screen, kind: &str, conversation: &str) -> bool {
    screen
        .agent_status(PANE, None)
        .and_then(|status| status.readiness)
        .is_some_and(|readiness| {
            readiness.lifecycle_kind.as_deref() == Some(kind)
                && readiness.lifecycle_session_id.as_deref() == Some(conversation)
        })
}

pub(super) fn prompt(wait: bool) -> AgentRequest {
    AgentRequest::Prompt {
        preserve_draft: false,
        submission_id: None,
        pane_id: PANE,
        expected_session_id: None,
        prompt: "review".into(),
        wait,
        timeout_ms: 30_000,
        accept_steered: false,
    }
}

/// A prompt whose timeout is too short to be held behind a live claim, so it is refused
/// immediately instead of waiting.
fn unheld_prompt(wait: bool) -> AgentRequest {
    let mut request = prompt(wait);
    if let AgentRequest::Prompt { timeout_ms, .. } = &mut request {
        *timeout_ms = 5_000;
    }
    request
}

pub(super) fn wait(until: AgentState) -> AgentRequest {
    AgentRequest::Wait {
        pane_id: PANE,
        expected_session_id: None,
        until,
        timeout_ms: 30_000,
    }
}

pub(super) fn idle_message(screen: &mut Screen) -> Option<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    screen.agent_control_with_reply(
        wait(AgentState::Idle),
        crate::screen::agent_control::Reply::Host(sender),
    );
    let response = receiver
        .try_recv()
        .unwrap_or_else(|err| panic!("idle wait {err}: {:?}", screen.agent_status_for_test()));
    assert_eq!(response.outcome, AgentOutcome::Ok);
    response.message
}

pub(super) fn send_keys(keys: Vec<BareKey>) -> AgentRequest {
    AgentRequest::SendKeys {
        pane_id: PANE,
        expected_session_id: None,
        keys: keys.into_iter().map(KeyWithModifier::new).collect(),
    }
}

#[test]
fn readiness_reports_each_failed_gate_without_writing_input() {
    for (case, expected) in [
        ("unsupported", vec!["unsupported_kind"]),
        ("unreported", vec!["not_reported"]),
        ("missing", vec!["lifecycle_missing"]),
        ("mismatch", vec!["lifecycle_mismatch"]),
        ("suspended", vec!["suspended"]),
        ("sync", vec!["sync_excluded"]),
        ("shell", vec!["command_mismatch"]),
        ("unmanaged", vec!["unmanaged"]),
        ("held", vec!["held", "pane_exited", "agent_exited"]),
        ("paste", vec!["bracketed_paste_disabled"]),
        (
            "multiple",
            vec!["lifecycle_missing", "suspended", "bracketed_paste_disabled"],
        ),
    ] {
        let kind = if case == "unsupported" {
            "gemini"
        } else {
            "codex"
        };
        let (mut screen, messages, writes) = setup(match case {
            "shell" => "bash",
            "unmanaged" => "",
            _ => kind,
        });
        report_kind(&mut screen, kind, hook("SessionStart"));
        match case {
            "missing" | "multiple" => {
                screen
                    .agents
                    .invalidate_agent_lifecycle(&screen.core, PANE, "lost test lifecycle");
            },
            "mismatch" | "unreported" => {
                // Deliberately bypass invalidation to exercise the diagnostic distinction.
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                let mut agent = tab.pane_agent_info(PANE).unwrap();
                if case == "mismatch" {
                    agent.session_id = Some("different-conversation".into());
                } else {
                    agent.source = yinz_types::agent::AgentSource::Spawned;
                }
                tab.set_pane_agent(PANE, Some(agent));
            },
            _ => {},
        }
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        if case == "held" {
            tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
        }
        if matches!(case, "suspended" | "multiple") {
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .set_suspended(true);
        }
        if case == "sync" {
            tab.toggle_sync_panes_is_active();
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .set_exclude_from_sync(true);
        }
        if matches!(case, "paste" | "multiple") {
            tab.handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
        }
        writes.try_iter().for_each(drop);
        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        let response = replies(&messages, CLIENT).pop().unwrap();
        let status = &response.agents[0];
        let readiness = status.readiness.as_ref().unwrap();
        assert_eq!(readiness.failures(), expected, "{case}");
        assert_eq!(
            readiness.status_available(),
            status.status_available,
            "{case}"
        );
        assert_eq!(
            readiness.prompt_supported(),
            status.prompt_supported,
            "{case}"
        );
        assert_eq!(response.outcome, AgentOutcome::StatusUnavailable, "{case}");
        for reason in expected {
            assert!(
                response.message.as_ref().unwrap().contains(reason),
                "{case}: {response:?}"
            );
        }
        assert!(!status.ready);
        let encoded = serde_json::to_value(status).unwrap();
        assert_eq!(
            encoded["readiness"]["bracketed_paste"],
            readiness.bracketed_paste
        );
        assert_eq!(
            serde_json::from_value::<yinz_types::agent::control::AgentStatus>(encoded).unwrap(),
            *status
        );
        assert!(
            writes
                .try_iter()
                .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))),
            "{case}"
        );
    }
}

#[test]
fn missing_lifecycle_requires_a_parent_hook_and_preserves_unknown_input() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    assert!(screen.agent_status_for_test().ready);
    // A server restart loses this map; the restored pane record is not authority.
    screen
        .agents
        .invalidate_agent_lifecycle(&screen.core, PANE, "lost test lifecycle");
    let status = screen.agent_status_for_test();
    assert_eq!(
        status.readiness.unwrap().failures(),
        vec!["lifecycle_missing"]
    );
    for event in [
        with_fields(
            &(hook("Stop")),
            json!({
                "session_id": "",
            }),
        ),
        with_fields(
            &(hook("Stop")),
            json!({
                "agent_id": "worker",
            }),
        ),
    ] {
        report(&mut screen, event);
        assert!(!screen.agent_status_for_test().status_available);
    }
    report(&mut screen, hook("Stop"));
    let status = screen.agent_status_for_test();
    assert!(status.status_available && status.prompt_supported);
    assert_eq!(
        status.not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    assert!(status.readiness.unwrap().failures().is_empty());
    writes.try_iter().for_each(drop);
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert!(writes
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
}

#[test]
fn paste_mode_only_gates_prompts_and_sync_exclusion_requires_active_sync() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.get_pane_with_id_mut(PANE)
        .unwrap()
        .set_exclude_from_sync(true);
    assert!(screen.agent_status_for_test().ready);
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
        .unwrap();
    assert_eq!(
        screen.agent_status_for_test().readiness.unwrap().failures(),
        vec!["bracketed_paste_disabled"]
    );
    screen.agent_control(send_keys(vec![BareKey::Esc]), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
}

#[test]
fn hand_started_agent_width_tracks_foreground_command_without_lifecycle_changes() {
    use crate::screen::thread_main::apply_pane_foreground_command;
    let (mut screen, _held1, _held2) = setup_with_size(
        "",
        PaneTarget::Local,
        Size {
            cols: 201,
            rows: 24,
        },
    );
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_max_agent_width(80);
    screen.render_to_clients().unwrap();
    let original = screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap()
        .render_geom();
    assert!(apply_pane_foreground_command(
        &mut screen,
        TerminalId::new(7),
        vec!["/usr/local/bin/codex".into()],
        Some("codex".into())
    ));
    screen.render_to_clients().unwrap();
    let pane = screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap();
    assert_eq!(pane.get_content_columns(), 80);
    assert!(pane.terminal().unwrap().agent_info().is_none());
    assert!(!pane.terminal().unwrap().was_an_agent());
    assert!(!reported_lifecycle(&screen, "codex", "conversation"));
    assert!(apply_pane_foreground_command(
        &mut screen,
        TerminalId::new(7),
        vec!["/bin/bash".into()],
        Some("bash".into())
    ));
    screen.render_to_clients().unwrap();
    assert_eq!(
        screen.core.tabs[&TabId::new(0)]
            .get_pane_with_id(PANE)
            .unwrap()
            .render_geom(),
        original
    );
}

#[test]
fn list_names_a_hand_started_agent_in_a_shell_as_detected_and_unmanaged() {
    let (mut screen, messages, _writes) = setup("bash");
    let list = |screen: &mut Screen| {
        screen.agent_control(AgentRequest::List { project: None }, CLIENT);
        replies(&messages, CLIENT).pop().unwrap()
    };
    assert!(list(&mut screen).agents.is_empty());
    screen.core.terminal_foreground_cmds.insert(
        TerminalId::new(7),
        vec![
            "/usr/local/bin/codex".into(),
            "--model".into(),
            "luna".into(),
        ],
    );
    let listed = list(&mut screen);
    assert_eq!(listed.agents.len(), 1);
    let status = &listed.agents[0];
    assert_eq!(status.pane_id, PANE);
    assert_eq!(status.agent.kind, "codex");
    assert_eq!(
        status.agent.source,
        yinz_types::agent::AgentSource::Detected
    );
    assert_eq!(status.not_ready_reason, Some(NotReadyReason::Unmanaged));
    assert!(!status.ready && !status.status_available && !status.prompt_supported);
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let refused = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::NotAgent);
    assert!(refused.message.unwrap().contains("did not launch"));
    // A reported record wins, and is listed once.
    report(&mut screen, hook("SessionStart"));
    let listed = list(&mut screen);
    assert_eq!(listed.agents.len(), 1);
    assert_eq!(
        listed.agents[0].agent.source,
        yinz_types::agent::AgentSource::Reported
    );
    // Something else in the foreground is not an agent.
    report(&mut screen, hook("SessionEnd"));
    screen
        .core
        .terminal_foreground_cmds
        .insert(TerminalId::new(7), vec!["vim".into(), "codex".into()]);
    assert!(list(&mut screen).agents.is_empty());
}

#[test]
fn initial_status_distinguishes_missing_non_agent_and_exited_targets() {
    for target in pane_targets() {
        for case in ["missing", "shell", "cleared-exit", "retained-exit"] {
            let (mut screen, messages, writes) = setup_on_target(
                if case == "shell" { "bash" } else { "codex" },
                target.clone(),
            );
            let (expected, message) = match case {
                "missing" => {
                    screen.close_pane_explicitly(PANE, None);
                    (AgentOutcome::TargetNotFound, "target pane does not exist")
                },
                "shell" => (AgentOutcome::NotAgent, "target does not contain an agent"),
                _ => {
                    report(&mut screen, hook("SessionStart"));
                    if case == "cleared-exit" {
                        report(&mut screen, hook("SessionEnd"));
                    }
                    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                    tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
                    (AgentOutcome::TargetExited, "agent process has exited")
                },
            };
            for conversation in [None, Some("conversation"), Some("other")] {
                screen.agent_control(
                    AgentRequest::Status {
                        pane_id: PANE,
                        expected_session_id: conversation.map(str::to_owned),
                    },
                    CLIENT,
                );
                let response = replies(&messages, CLIENT).pop().unwrap();
                let matching_pin = case == "retained-exit" && conversation == Some("conversation");
                assert_eq!(
                    response.outcome,
                    if conversation.is_none() || matching_pin {
                        expected
                    } else if case == "missing" {
                        AgentOutcome::TargetClosed
                    } else {
                        AgentOutcome::TargetChanged
                    },
                    "{target:?}, {case}, {conversation:?}"
                );
                if conversation.is_none() {
                    assert_eq!(response.message.as_deref(), Some(message));
                }
                if case == "retained-exit" {
                    assert_eq!(response.agents[0].agent.state, AgentState::Exited);
                    assert!(!response.agents[0].ready);
                    assert!(!response.agents[0].prompt_supported);
                } else {
                    assert!(response.agents.is_empty());
                }
            }
            assert!(writes
                .try_iter()
                .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
        }
    }
}

#[test]
fn an_agent_held_before_its_first_run_has_not_exited() {
    let (mut screen, messages, _writes) = setup("codex");
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.hold_pane(PANE, None, true, tab.pane_run_command(PANE).unwrap());
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::StatusUnavailable);
    assert!(response.message.is_none());
    assert!(!response.agents[0].ready);
}

#[test]
fn startup_dialog_keys_are_consumed_only_by_verified_startup() {
    for kind in ["claude", "codex", "pi"] {
        for split in [false, true] {
            let (mut screen, messages, writes) = setup(kind);
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            let key = if kind == "codex" {
                BareKey::Char('y')
            } else {
                BareKey::Down
            };
            let batches = if split {
                vec![vec![key], vec![BareKey::Enter]]
            } else {
                vec![vec![key, BareKey::Enter]]
            };
            for keys in batches {
                screen.agent_control(send_keys(keys), ClientId::new(2));
                let result = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(result.outcome, AgentOutcome::Ok, "{kind}");
                assert!(!result.agents[0].status_available);
                assert!(!result.agents[0].ready);
            }
            assert_eq!(
                finish_paste(&writes),
                if kind == "codex" {
                    &b"y\r"[..]
                } else {
                    &b"\x1b[B\r"[..]
                }
            );
            assert!(replies(&messages, CLIENT).is_empty());
            report_kind(&mut screen, kind, hook("SessionStart"));
            assert!(replies(&messages, CLIENT).is_empty());
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
                .unwrap();
            screen.refresh_agent_controls();
            let result = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(result.outcome, AgentOutcome::Ok, "{kind}, {split}");
            assert!(result.agents[0].ready);
            screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        }
    }
}

#[test]
fn permission_keys_preserve_the_accepted_prompt_until_progress_and_completion() {
    for kind in ["claude", "codex", "pi"] {
        for split in [false, true] {
            for progress in [false, true] {
                let (mut screen, messages, writes) = setup(kind);
                report_kind(&mut screen, kind, hook("SessionStart"));
                screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
                finish_paste(&writes);
                report_kind(&mut screen, kind, hook("UserPromptSubmit"));
                report_kind(&mut screen, kind, permission_wait(kind));
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::NeedsInput
                );
                let batches = if split {
                    vec![vec![BareKey::Down], vec![BareKey::Enter]]
                } else {
                    vec![vec![BareKey::Down, BareKey::Enter]]
                };
                for keys in batches {
                    screen.agent_control(send_keys(keys), ClientId::new(2));
                    assert_eq!(
                        replies(&messages, ClientId::new(2))[0].outcome,
                        AgentOutcome::Ok
                    );
                    screen.refresh_agent_controls();
                }
                assert_eq!(finish_paste(&writes), b"\x1b[B\r");
                screen.agent_control(wait(AgentState::Idle), CLIENT);
                assert!(replies(&messages, CLIENT).is_empty());
                assert_eq!(
                    screen
                        .get_pane_info(PANE)
                        .unwrap()
                        .process
                        .agent
                        .unwrap()
                        .state,
                    AgentState::Waiting
                );
                if progress {
                    report_kind(&mut screen, kind, hook("PostToolUse"));
                    assert!(replies(&messages, CLIENT).is_empty());
                }
                report_kind(
                    &mut screen,
                    kind,
                    with_fields(
                        &(hook("Stop")),
                        json!({
                            "last_assistant_message": "WROTE_OK",
                        }),
                    ),
                );
                let result = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    result.outcome,
                    AgentOutcome::Ok,
                    "{kind}, {split}, {progress}"
                );
                assert!(result.agents[0].ready);
                // The answered turn's final text reaches the wait, not only the run archive.
                assert_eq!(result.message.as_deref(), Some("WROTE_OK"));
                screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
                assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
                for name in ["UserPromptSubmit", "Stop"] {
                    report_kind(
                        &mut screen,
                        kind,
                        with_fields(
                            &(hook(name)),
                            json!({
                                "prompt_id": "next-prompt",
                            }),
                        ),
                    );
                }
                let completed = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(completed.outcome, AgentOutcome::Completed);
                assert!(completed.acknowledged);
                assert!(completed.agents[0].ready);
            }
        }
    }
}

#[test]
fn a_fresh_waiting_hook_requires_another_dialog_answer() {
    for kind in ["claude", "codex", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, kind, hook("UserPromptSubmit"));
        replies(&messages, CLIENT);
        report_kind(&mut screen, kind, permission_wait(kind));
        screen.agent_control(send_keys(vec![BareKey::Down]), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(&mut screen, kind, permission_wait(kind));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::NeedsInput
        );
        screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(&mut screen, kind, hook("Stop"));
        assert!(replies(&messages, CLIENT)[0].agents[0].ready);
        assert_eq!(finish_paste(&writes), b"\x1b[B\r");
    }
}

#[test]
fn completion_reply_accounts_for_permission_keys_before_reporting_readiness() {
    for kind in ["claude", "codex", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, kind, hook("UserPromptSubmit"));
        // A state-only update can expose the dialog before its hook finishes the prompt wait.
        let HookOutcome::Reported(waiting) = hook_outcome(kind, &permission_wait(kind)) else {
            panic!("human input prompt reports a waiting agent");
        };
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(waiting)).unwrap();
        screen.agent_control(send_keys(vec![BareKey::Enter]), ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Ok
        );
        report_kind(&mut screen, kind, hook("Stop"));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Completed);
        assert!(result.acknowledged);
        assert!(result.agents[0].ready);
    }
}

#[test]
fn worker_progress_cannot_consume_parent_dialog_keys() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    report(&mut screen, hook("PermissionRequest"));
    screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    for name in ["PostToolUse", "Stop"] {
        let mut worker = hook(name);
        worker.envelope.agent_id = (Some("worker".into())).into();
        report(&mut screen, worker);
        assert!(replies(&messages, CLIENT).is_empty());
    }
    report(&mut screen, hook("Stop"));
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
}

#[test]
fn dialog_tracking_is_cleared_on_recovery_invalidation_and_closure() {
    for cleanup in ["recover", "invalidate", "close", "unverified", "restart"] {
        let (mut screen, messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        report(&mut screen, hook("PermissionRequest"));
        screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        match cleanup {
            "recover" => {
                recover_after_quiet(
                    &mut screen,
                    AgentRequest::Recover {
                        pane_id: PANE,
                        expected_session_id: "conversation".into(),
                        confirm_empty: true,
                        interrupted: true,
                    },
                );
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
                screen.agent_write_for_test();
            },
            "invalidate" => {
                screen.invalidate_agent_lifecycle(PANE, "test");
                report(&mut screen, hook("Stop"));
                assert!(!screen.agent_status_for_test().ready);
            },
            "close" => {
                screen.agent_control(wait(AgentState::Idle), CLIENT);
                assert!(replies(&messages, CLIENT).is_empty());
                screen.close_pane_explicitly(PANE, None);
                screen.refresh_agent_controls();
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::TargetClosed
                );
            },
            "restart" => {
                report(&mut screen, hook("SessionStart"));
                report(&mut screen, hook("Stop"));
                screen.agent_control(
                    AgentRequest::Status {
                        pane_id: PANE,
                        expected_session_id: None,
                    },
                    CLIENT,
                );
                let result = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(result.outcome, AgentOutcome::Ok);
                assert!(!result.agents[0].ready);
            },
            "unverified" => {
                let mut start = hook("SessionStart");
                start.codex_mut().hooks_ready = (Some(false)).into();
                report(&mut screen, start);
                report(&mut screen, hook("Stop"));
                assert!(!screen.agent_status_for_test().ready);
            },
            _ => unreachable!(),
        }
    }
}

#[test]
fn dialog_keys_cannot_consume_manual_input_or_a_failed_batch() {
    for kind in ["claude", "codex", "pi"] {
        for startup in [false, true] {
            for interference in [
                "before",
                "after",
                "between",
                "invalid",
                "partial",
                "replacement",
            ] {
                let (mut screen, messages, writes) = setup(kind);
                if !startup {
                    report_kind(&mut screen, kind, hook("SessionStart"));
                    report_kind(&mut screen, kind, permission_wait(kind));
                }
                if interference == "before" {
                    screen
                        .tab_containing_pane_mut(PANE)
                        .unwrap()
                        .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
                        .unwrap();
                }
                screen.agent_control(send_keys(vec![BareKey::Down]), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
                if matches!(interference, "after" | "between") {
                    screen
                        .tab_containing_pane_mut(PANE)
                        .unwrap()
                        .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
                        .unwrap();
                }
                if interference == "between" {
                    screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
                    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
                } else if matches!(interference, "invalid" | "partial") {
                    let keys = if interference == "partial" {
                        vec![BareKey::Enter, BareKey::F(0)]
                    } else {
                        vec![BareKey::F(0)]
                    };
                    screen.agent_control(send_keys(keys), CLIENT);
                    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Failed);
                }
                if interference == "replacement" {
                    if startup {
                        screen.invalidate_agent_lifecycle(PANE, "test");
                    } else {
                        let mut replacement = hook("SessionStart");
                        replacement.envelope.session_id = Some("replacement".into());
                        report_kind(&mut screen, kind, replacement);
                    }
                }
                report_kind(
                    &mut screen,
                    kind,
                    hook(if startup { "SessionStart" } else { "Stop" }),
                );
                screen.agent_control(
                    AgentRequest::Status {
                        pane_id: PANE,
                        expected_session_id: None,
                    },
                    CLIENT,
                );
                let result = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    result.outcome,
                    AgentOutcome::Ok,
                    "{kind}, {startup}, {interference}"
                );
                assert!(!result.agents[0].ready);
                finish_paste(&writes);
            }
        }
    }
}

#[test]
fn permission_keys_do_not_advance_an_unacknowledged_or_delivering_prompt() {
    for acknowledged in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        if acknowledged {
            report(&mut screen, hook("UserPromptSubmit"));
        } else {
            finish_paste(&writes);
        }
        report(&mut screen, hook("PermissionRequest"));
        replies(&messages, CLIENT);
        screen.agent_control(send_keys(vec![BareKey::Enter]), ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Ok
        );
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("Stop"));
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            ClientId::new(2),
        );
        assert!(!replies(&messages, ClientId::new(2))[0].agents[0].ready);
    }
}

#[test]
fn respawn_restores_readiness_without_consuming_a_new_draft() {
    for kind in ["claude", "codex", "pi"] {
        for keep_scrollback in [false, true] {
            for replace in [false, true] {
                for draft in [false, true] {
                    let (mut screen, messages, writes) = setup(kind);
                    report_kind(&mut screen, kind, hook("SessionStart"));
                    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
                    report_kind(&mut screen, kind, hook("UserPromptSubmit"));
                    report_kind(&mut screen, kind, hook("Stop"));
                    assert_eq!(
                        replies(&messages, CLIENT)[0].outcome,
                        AgentOutcome::Completed
                    );
                    assert!(
                        screen
                            .tab_containing_pane(PANE)
                            .unwrap()
                            .agent_input_revision(PANE)
                            > 0
                    );
                    report_kind(&mut screen, kind, hook("SessionEnd"));

                    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                    let command = tab.pane_run_command(PANE).unwrap();
                    tab.hold_pane(PANE, Some(0), false, command.clone());
                    let pane = tab.get_pane_with_id_mut(PANE).unwrap();
                    pane.terminal_mut()
                        .unwrap()
                        .handle_pty_bytes(b"saved scrollback\x1b[?2004l".to_vec());
                    assert!(pane
                        .terminal_mut()
                        .unwrap()
                        .respawn(replace.then_some(command), keep_scrollback)
                        .is_some());
                    assert_eq!(pane.terminal().unwrap().agent_input_revision(), 0);
                    assert_eq!(
                        pane.dump_screen(true, None).contains("saved scrollback"),
                        keep_scrollback
                    );
                    assert!(!pane.terminal().unwrap().supports_bracketed_paste());
                    tab.handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
                        .unwrap();
                    if draft {
                        tab.write_to_active_terminal(
                            &None,
                            b"new draft".to_vec(),
                            false,
                            CLIENT,
                            None,
                        )
                        .unwrap();
                    }
                    writes.try_iter().for_each(drop);
                    let mut startup = hook("SessionStart");
                    startup.envelope.session_id = Some("new-conversation".into());
                    report_kind(&mut screen, kind, startup);
                    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
                    assert!(replies(&messages, CLIENT).is_empty());
                    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
                }
            }
        }
    }
}

#[test]
fn agent_read_limits_physical_lines_and_preserves_internal_spacing() {
    // v2-05-read-claude captured 26 blank rows before these four UI rows.
    let captured = "────\n❯\u{a0}Try \"refactor <filepath>\"\n────\n  ⏸ manual mode on · ? for shortcuts · ← for agents";
    let leading_blanks = format!("{}{captured}", "\n".repeat(26));
    let paragraphs = "\nold\n\n  first\n\u{2003}\n\n  second\n\nthird\u{a0}\n \t \n\u{2003}\n";
    for (input, lines, expected) in [
        (leading_blanks.as_str(), 30, captured),
        ("first\n\nsecond\n \t \n\u{2003}\n", 80, "first\n\nsecond"),
        (paragraphs, 1, "third\u{a0}"),
        (paragraphs, 2, "third\u{a0}"),
        (paragraphs, 3, "  second\n\nthird\u{a0}"),
        (paragraphs, 4, "  second\n\nthird\u{a0}"),
        (
            paragraphs,
            6,
            "  first\n\u{2003}\n\n  second\n\nthird\u{a0}",
        ),
        (
            paragraphs,
            80,
            "old\n\n  first\n\u{2003}\n\n  second\n\nthird\u{a0}",
        ),
        ("", 80, ""),
        ("\n \t \n\u{2003}\n\u{a0}\n", 1, ""),
    ] {
        let (mut screen, messages, _writes) = setup("codex");
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), input.replace('\n', "\r\n").into_bytes())
            .unwrap();
        screen.agent_control(
            AgentRequest::Read {
                pane_id: PANE,
                expected_session_id: None,
                lines,
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert!(result.output.as_ref().unwrap().lines().count() <= lines);
        assert_eq!(
            result.output.as_deref(),
            Some(expected),
            "{lines}: {input:?}"
        );
    }
}

#[test]
fn agent_read_returns_the_latest_lines_even_when_scrolled_up() {
    let (mut screen, messages, _writes) = setup("codex");
    let lines: Vec<_> = (1..=60).map(|n| n.to_string()).collect();
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), lines.join("\r\n").into_bytes())
        .unwrap();
    for scroll in [0, 20] {
        let pane = screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap();
        pane.terminal_mut().unwrap().scroll_up(scroll);
        pane.start_selection(&Position::new(1, 0), CLIENT);
        pane.end_selection(&Position::new(2, 2), CLIENT);
        let selection = pane.get_selected_text(CLIENT);
        let viewport = pane.dump_screen(false, Some(CLIENT));
        screen.agent_control(
            AgentRequest::Read {
                pane_id: PANE,
                expected_session_id: None,
                lines: 10,
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert_eq!(result.output, Some(lines[50..].join("\n")));
        let pane = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .get_pane_with_id(PANE)
            .unwrap();
        assert_eq!(pane.dump_screen(false, Some(CLIENT)), viewport);
        assert_eq!(pane.get_selected_text(CLIENT), selection);
    }
}

/// A scrolled pane parses nothing. An agent that supervises it still has to see what it asks.
#[test]
fn agent_read_returns_output_that_a_scrolled_pane_holds_back() {
    let (mut screen, messages, _writes) = setup("codex");
    let lines: Vec<_> = (1..=60).map(|n| n.to_string()).collect();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    let mut print = |output: String| {
        tab.handle_pty_bytes(TerminalId::new(7), output.into_bytes())
            .unwrap();
        tab.get_terminal_mut(PANE).unwrap().scroll_up(20);
    };
    print(lines.join("\r\n"));
    print("\r\nworking".to_owned());
    print("\r\x1b[2KAllow this command?".to_owned());
    assert!(tab.terminal_output_paused(PANE));
    screen.agent_control(
        AgentRequest::Read {
            pane_id: PANE,
            expected_session_id: None,
            lines: 2,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.output.as_deref(), Some("60\nAllow this command?"));
    let tab = screen.tab_containing_pane(PANE).unwrap();
    assert!(tab.terminal_output_paused(PANE));
}

#[test]
fn status_only_provider_idle_waits_observe_lifecycle_without_prompt_support() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentProvider};
    let kind = "screen-status-only-test";
    let owner = 70104;
    register(
        owner,
        AgentProvider {
            kind: kind.into(),
            executable: kind.into(),
            ..Default::default()
        },
    )
    .unwrap();
    for initially_busy in [false, true] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(
            &mut screen,
            kind,
            hook(if initially_busy {
                "UserPromptSubmit"
            } else {
                "SessionStart"
            }),
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        if initially_busy {
            assert!(replies(&messages, CLIENT).is_empty());
            report_kind(&mut screen, kind, hook("Stop"));
        }
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert!(result.agents[0].status_available);
        assert!(!result.agents[0].ready);
        assert!(!result.agents[0].prompt_supported);
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::StatusUnavailable
        );
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
    unregister_owner(owner);
}

#[test]
fn status_only_provider_idle_wait_requires_matching_lifecycle_evidence() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentProvider};
    let kind = "screen-lifecycle-evidence-test";
    let owner = 70105;
    register(
        owner,
        AgentProvider {
            kind: kind.into(),
            executable: kind.into(),
            ..Default::default()
        },
    )
    .unwrap();
    for evidence in ["missing", "state-only", "wrong-kind", "wrong-conversation"] {
        let (mut screen, messages, _writes) = setup(kind);
        if evidence.starts_with("wrong-") {
            let kind = if evidence == "wrong-kind" {
                "codex"
            } else {
                kind
            };
            report_kind(&mut screen, kind, hook("SessionStart"));
        }
        if evidence != "missing" {
            let mut startup = hook("SessionStart");
            if evidence == "wrong-conversation" {
                startup.envelope.session_id = Some("other".into());
            }
            let HookOutcome::Reported(agent) = hook_outcome(kind, &startup) else {
                panic!("startup reports an idle agent");
            };
            crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
        }
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty(), "{evidence}");
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::StatusUnavailable,
            "{evidence}"
        );
    }
    unregister_owner(owner);
}

#[test]
fn supported_idle_waits_require_readiness_even_without_prompt_support() {
    for kind in ["claude", "codex", "muse", "pi"] {
        let (mut screen, messages, _writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
            .unwrap();
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::TimedOut);
        assert!(!result.agents[0].prompt_supported);
        assert!(!result.agents[0].ready);
    }

    // Antigravity does not emit SessionStart; it bootstraps readiness from native
    // PreInvocation and Stop lifecycle events.
    let (mut screen, messages, _writes) = setup("agy");
    for name in ["UserPromptSubmit", "Stop"] {
        let mut event = hook(name);
        event.envelope.prompt_id = (Some("startup".into())).into();
        report_kind(&mut screen, "agy", event);
    }
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
        .unwrap();
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::TimedOut);
    assert!(!result.agents[0].prompt_supported);
    assert!(!result.agents[0].ready);
}

#[test]
fn agy_native_turn_bootstraps_readiness_and_allows_prompt() {
    let (mut screen, messages, writes) = setup("agy");
    let mut startup = hook("UserPromptSubmit");
    startup.envelope.prompt_id = (Some("startup".into())).into();
    report_kind(&mut screen, "agy", startup.clone());
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status_busy = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status_busy.agent.state, AgentState::Busy);
    assert!(status_busy.status_available);
    assert!(status_busy.prompt_supported);
    assert!(status_busy.ready, "a working agent can be steered");

    startup.envelope.hook_event_name = "Stop".into();
    startup.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", startup);
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status_idle = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status_idle.agent.state, AgentState::Idle);
    assert!(status_idle.status_available);
    assert!(status_idle.prompt_supported);
    assert!(status_idle.ready);

    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let wait_res = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(wait_res.outcome, AgentOutcome::Ok);
    assert!(wait_res.agents[0].ready);

    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    screen.refresh_agent_controls();
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    report_kind(&mut screen, "agy", hook("PreToolUse"));
    report_kind(&mut screen, "agy", hook("PostToolUse"));
    report_kind(&mut screen, "agy", hook("PreInvocation"));
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "agy", hook("Stop"));
    let done = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Completed);
    assert!(done.agents[0].ready);
}

#[test]
fn agy_native_turn_with_draft_leaves_agent_not_ready() {
    let (mut screen, messages, _writes) = setup("agy");
    let mut turn_hook = hook("UserPromptSubmit");
    turn_hook.envelope.session_id = Some("conversation".into());
    report_kind(&mut screen, "agy", turn_hook.clone());
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"stray draft".to_vec(), false, CLIENT, None)
        .unwrap();
    turn_hook.envelope.hook_event_name = "Stop".into();
    turn_hook.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", turn_hook);
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(status.status_available);
    assert!(status.prompt_supported);
    assert!(!status.ready);

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let prompt_res = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(prompt_res.outcome, AgentOutcome::Ok);

    // The idle wait reports the draft without blocking the replacing prompt.
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let wait_res = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(wait_res.outcome, AgentOutcome::Ok);
    assert!(!wait_res.agents[0].ready);
    assert_eq!(
        wait_res.agents[0].not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );

    screen.agent_control(recover(), CLIENT);
    let recovered = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(recovered.outcome, AgentOutcome::Ok);
    assert!(recovered.agents[0].ready);
}

#[test]
fn agy_orphan_stop_without_preinvocation_cannot_establish_readiness() {
    let (mut screen, messages, writes) = setup("agy");
    report_kind(&mut screen, "agy", hook("Stop"));
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Busy);
    assert!(!status.status_available);
    assert!(!status.prompt_supported);
    assert!(!status.ready);

    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::StatusUnavailable);
    assert!(!result.agents[0].ready);
    assert!(writes
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
}

#[test]
fn agy_late_user_prompt_submit_preserves_unconsumed_draft() {
    let (mut screen, messages, _writes) = setup("agy");
    for name in ["UserPromptSubmit", "Stop"] {
        let mut event = hook(name);
        event.envelope.prompt_id = (Some("startup".into())).into();
        report_kind(&mut screen, "agy", event);
    }
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert!(status.ready);

    // Native prompt submission
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"review\n".to_vec(), false, CLIENT, None)
        .unwrap();

    // User types a new draft before acceptance hook reaches the screen
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"unsubmitted draft".to_vec(), false, CLIENT, None)
        .unwrap();

    // Acceptance arrives late
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    report_kind(&mut screen, "agy", hook("Stop"));

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.ready, "Unconsumed draft must prevent ready status");

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(!result.agents[0].ready);
}

#[test]
fn agy_late_preinvocation_preserves_unconsumed_draft() {
    let (mut screen, messages, _writes) = setup("agy");
    for name in ["UserPromptSubmit", "Stop"] {
        let mut event = hook(name);
        event.envelope.prompt_id = (Some("startup".into())).into();
        report_kind(&mut screen, "agy", event);
    }

    // Native prompt submission
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"review\n".to_vec(), false, CLIENT, None)
        .unwrap();

    // Unsubmitted draft before hook
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"another draft".to_vec(), false, CLIENT, None)
        .unwrap();

    // PreInvocation arrives late without correlation
    report_kind(&mut screen, "agy", hook("PreInvocation"));
    let mut completed = hook("Stop");
    completed.envelope.prompt_id = (Some("startup".into())).into();
    report_kind(&mut screen, "agy", completed);

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.ready);

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(!result.agents[0].ready);
}

#[test]
fn agy_late_acceptance_after_interrupted_prompt_preserves_unconsumed_draft() {
    let (mut screen, messages, writes) = setup("agy");
    for name in ["UserPromptSubmit", "Stop"] {
        let mut event = hook(name);
        event.envelope.prompt_id = (Some("startup".into())).into();
        report_kind(&mut screen, "agy", event);
    }

    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");

    // User types new draft before acceptance
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"interrupted draft".to_vec(), false, CLIENT, None)
        .unwrap();

    screen.refresh_agent_controls();
    let interrupted = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(interrupted.outcome, AgentOutcome::Interrupted);

    // Late acceptance arrives
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    report_kind(&mut screen, "agy", hook("PreInvocation"));
    report_kind(&mut screen, "agy", hook("Stop"));

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(
        !status.ready,
        "Interrupted unsubmitted draft must not be marked consumed"
    );

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(!result.agents[0].ready);
}

#[test]
fn agy_draft_before_startup_lifecycle_leaves_agent_not_ready() {
    let (mut screen, messages, _writes) = setup("agy");
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"draft before start".to_vec(), false, CLIENT, None)
        .unwrap();
    for name in ["UserPromptSubmit", "Stop"] {
        let mut event = hook(name);
        event.envelope.prompt_id = (Some("startup".into())).into();
        report_kind(&mut screen, "agy", event);
    }

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(
        !status.ready,
        "Pane with prior input must not bootstrap readiness"
    );

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(!result.agents[0].ready);
}

/// A Muse session reports the full lifecycle - startup, turns, session ids - so once
/// it has reported, prompts are supported, idle waits complete on readiness, and a
/// submitted prompt reaches the pane.
#[test]
fn muse_prompts_are_supported_once_the_session_reports() {
    let (mut screen, messages, writes) = setup("muse");
    report_kind(&mut screen, "muse", hook("SessionStart"));
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(result.agents[0].status_available);
    assert!(result.agents[0].prompt_supported);
    assert!(result.agents[0].ready);
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    assert!(replies(&messages, CLIENT).is_empty());
    assert!(writes
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PtyWriteInstruction::Write(..))));
}

/// A Muse approval need ends a waited prompt without turn identity: the provider's
/// `Notification` carries no turn id, and the pane is blocked on a person whatever
/// turn the provider would have named. Completions still require the acknowledged turn.
#[test]
fn a_session_scoped_muse_approval_ends_a_waited_prompt() {
    let (mut screen, messages, writes) = setup("muse");
    report_kind(&mut screen, "muse", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
    assert!(replies(&messages, CLIENT).is_empty());
    // The translated shape of the provider's approval notification: `Elicitation`
    // with the session but no turn.
    let mut approval = hook("Elicitation");
    approval.envelope.turn_id = None.into();
    approval.envelope.prompt_id = None.into();
    approval.message_mut().message = HookField::Set("Allow `cargo build`?".into());
    report_kind(&mut screen, "muse", approval);
    let needs_input = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(needs_input.outcome, AgentOutcome::NeedsInput);
    assert!(needs_input.acknowledged);
    assert_eq!(needs_input.turn_id.as_deref(), Some("turn"));
    let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    assert_eq!(agent.state, AgentState::Waiting);
    assert!(agent.wait_needs_a_person);
    assert_eq!(agent.waiting_on.as_deref(), Some("Allow `cargo build`?"));
    // A completion for another turn is not this turn's end.
    let mut foreign = hook("Stop");
    foreign.envelope.turn_id = (Some("other".into())).into();
    report_kind(&mut screen, "muse", foreign);
    assert!(replies(&messages, CLIENT).is_empty());
    // The acknowledged turn's end still idles the pane, with no second reply:
    // the wait was already answered.
    report_kind(&mut screen, "muse", hook("Stop"));
    assert!(replies(&messages, CLIENT).is_empty());
    assert_eq!(
        screen
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap()
            .state,
        AgentState::Idle
    );
}

#[test]
fn startup_wait_requires_lifecycle_evidence_and_binds_the_first_conversation() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("codex", target);
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let status = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(status.outcome, AgentOutcome::StatusUnavailable);
        assert!(!status.agents[0].ready);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::StatusUnavailable
        );
        report(&mut screen, hook("SessionStart"));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert!(result.agents[0].status_available);
        assert!(result.agents[0].ready);
        assert!(result.agents[0].prompt_supported);
        assert_eq!(
            result.agents[0].agent.session_id.as_deref(),
            Some("conversation")
        );

        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        let input: Vec<_> = writes
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyWriteInstruction::Write(bytes, terminal, _)
                    if terminal == TerminalId::new(7) =>
                {
                    Some(bytes)
                },
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(input, b"\x1b[200~review\x1b[201~");
        report(&mut screen, hook("UserPromptSubmit"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Submitted
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report(&mut screen, hook("Stop"));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert!(result.agents[0].ready);
    }
}

#[test]
fn repeated_startup_keeps_a_prompt_on_the_announced_conversation() {
    for kind in ["claude", "codex", "pi"] {
        for replacement in [false, true] {
            let (mut screen, messages, writes) = setup(kind);
            // Codex's bridge announces the conversation when the UI selects it; Claude reports
            // its startup once per hook registration.
            report_kind(&mut screen, kind, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            screen.agent_control(wait(AgentState::Exited), ClientId::new(2));
            let mut repeated = hook("SessionStart");
            if replacement {
                repeated.envelope.session_id = Some("other".into());
            }
            report_kind(&mut screen, kind, repeated);
            if replacement {
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::TargetChanged,
                    "{kind}"
                );
                assert_eq!(
                    replies(&messages, ClientId::new(2))[0].outcome,
                    AgentOutcome::TargetChanged,
                    "{kind}"
                );
                continue;
            }
            assert!(replies(&messages, CLIENT).is_empty(), "{kind}");
            assert!(replies(&messages, ClientId::new(2)).is_empty(), "{kind}");
            report_kind(&mut screen, kind, hook("UserPromptSubmit"));
            report_kind(&mut screen, kind, hook("Stop"));
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                AgentOutcome::Completed,
                "{kind}"
            );
            assert!(replies(&messages, ClientId::new(2)).is_empty(), "{kind}");
        }
    }
}

#[test]
fn startup_wait_survives_a_repeated_start_before_the_composer_is_ready() {
    for kind in ["claude", "codex", "pi"] {
        for replacement in [false, true] {
            let (mut screen, messages, _writes) = setup(kind);
            // The agent reports its startup before its composer enables bracketed paste.
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            report_kind(&mut screen, kind, hook("SessionStart"));
            assert!(replies(&messages, CLIENT).is_empty(), "{kind}");
            let mut repeated = hook("SessionStart");
            if replacement {
                repeated.envelope.session_id = Some("other".into());
            }
            report_kind(&mut screen, kind, repeated);
            if replacement {
                assert_eq!(
                    replies(&messages, CLIENT).pop().unwrap().outcome,
                    AgentOutcome::TargetChanged,
                    "{kind}"
                );
                continue;
            }
            assert!(replies(&messages, CLIENT).is_empty(), "{kind}");
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
                .unwrap();
            screen.refresh_agent_controls();
            let result = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(result.outcome, AgentOutcome::Ok, "{kind}");
            assert!(result.agents[0].ready, "{kind}");
        }
    }
}

#[test]
fn invalid_function_keys_fail_without_writing_or_disrupting_screen_requests() {
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    for key in [
        KeyWithModifier::new(BareKey::F(0)),
        KeyWithModifier::new(BareKey::F(0)).with_ctrl_modifier(),
    ] {
        screen.agent_control(
            AgentRequest::SendKeys {
                pane_id: PANE,
                expected_session_id: None,
                keys: vec![key],
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Failed);
        assert!(result
            .message
            .unwrap()
            .contains("key has no terminal encoding"));
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let status = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(status.outcome, AgentOutcome::Ok);
        assert!(status.agents[0].ready);
    }
}

#[test]
fn startup_reports_preserve_consumption_without_consuming_a_newer_draft() {
    for previous in ["none", "startup", "completed", "unknown", "replacement"] {
        let (mut screen, messages, writes) = setup("codex");
        if previous != "none" {
            report(&mut screen, hook("SessionStart"));
        }
        if matches!(previous, "completed" | "replacement") {
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            report(&mut screen, hook("UserPromptSubmit"));
            report(&mut screen, hook("Stop"));
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Completed
            );
            report(&mut screen, hook("SessionStart"));
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            assert!(replies(&messages, CLIENT)[0].agents[0].ready);
        } else if previous == "unknown" {
            report(&mut screen, hook("UserPromptSubmit"));
            report(&mut screen, hook("Stop"));
        }
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
            .unwrap();
        writes.try_iter().for_each(drop);
        for source in ["startup", "resume", "fork", "startup"] {
            let mut start = hook("SessionStart");
            start.envelope.source = (Some(source.into())).into();
            if previous == "replacement" {
                start.envelope.session_id = Some("replacement".into());
            }
            report(&mut screen, start);
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            let status = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(status.outcome, AgentOutcome::Ok);
            assert!(!status.agents[0].ready, "{previous}, {source}");
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            assert!(writes
                .try_iter()
                .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
        }
    }
}

#[test]
fn worker_reports_preserve_parent_identity_claims_and_plugin_broadcasts() {
    for acknowledged in [false, true] {
        for name in ["Stop", "SessionEnd", "SubagentStart", "SubagentStop"] {
            let (mut screen, messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            if acknowledged {
                report(&mut screen, hook("UserPromptSubmit"));
            }
            writes.try_iter().for_each(drop);
            let parent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            let (to_plugin, plugins) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
            let mut worker = hook(name);
            worker.envelope.session_id = Some("worker-conversation".into());
            if matches!(name, "Stop" | "SessionEnd") {
                worker.envelope.agent_id = (Some("worker".into())).into();
            }
            report(&mut screen, worker.clone());
            // Already queued reports can carry a state computed without worker filtering.
            let mut stale_agent = parent.clone();
            stale_agent.session_id = Some(worker.session_id().to_owned());
            let stale_state = if matches!(name, "SessionEnd" | "SubagentStop") {
                AgentReportState::Clear
            } else {
                AgentReportState::Set(stale_agent)
            };
            report_state(&mut screen, "codex", worker.clone(), stale_state);
            assert!(
                replies(&messages, CLIENT).is_empty(),
                "{name}, {acknowledged}"
            );
            assert_eq!(
                screen.get_pane_info(PANE).unwrap().process.agent.as_ref(),
                Some(&parent)
            );
            if !acknowledged {
                screen.agent_control_with_clear(unheld_prompt(true), ClientId::new(2), &writes);
                let rejected = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(rejected.outcome, AgentOutcome::Rejected);
                assert!(rejected.agents[0].status_available);
            }
            assert!(writes
                .try_iter()
                .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
            let events: Vec<_> = plugins
                .try_iter()
                .flat_map(|(instruction, _)| match instruction {
                    PluginInstruction::Update(updates) => updates,
                    _ => vec![],
                })
                .filter_map(|(_, _, event)| match event {
                    Event::AgentEvent(event) => Some(event),
                    _ => None,
                })
                .collect();
            let expected = AgentEvent::from_hook(
                "codex",
                TerminalId::new(7),
                &worker,
                serde_json::to_string(&worker).unwrap(),
            );
            assert_eq!(events, vec![expected.clone(), expected]);
            report(&mut screen, hook("UserPromptSubmit"));
            assert!(replies(&messages, CLIENT).is_empty());
            report(&mut screen, hook("Stop"));
            let completed = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(completed.outcome, AgentOutcome::Completed);
            assert!(completed.acknowledged);
            assert!(completed.agents[0].ready);
        }
    }
}

#[test]
fn state_only_reports_and_worker_events_cannot_certify_readiness() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("codex", target);
        let HookOutcome::Reported(agent) = hook_outcome("codex", &hook("SessionStart")) else {
            panic!("startup reports an idle agent");
        };
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
        for name in [
            "SessionStart",
            "Stop",
            "SessionEnd",
            "SubagentStart",
            "SubagentStop",
        ] {
            let mut worker = hook(name);
            if !matches!(name, "SubagentStart" | "SubagentStop") {
                worker.envelope.agent_id = (Some("worker".into())).into();
            }
            report(&mut screen, worker);
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            let result = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(result.outcome, AgentOutcome::StatusUnavailable);
            assert!(!result.agents[0].status_available);
            assert!(!result.agents[0].ready);
        }
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn prompt_claim_precedes_input_and_acknowledgement_does_not_release_it() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "a write is not acceptance"
    );
    let input: Vec<_> = writes
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::Write(bytes, terminal, _) if terminal == TerminalId::new(7) => {
                Some(bytes)
            },
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(input, b"\x1b[200~review\x1b[201~");
    screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
    assert!(
        replies(&messages, ClientId::new(2)).is_empty(),
        "a prompt behind an unacknowledged claim waits"
    );
    screen.detach_agent_controls(ClientId::new(2));
    report(&mut screen, hook("UserPromptSubmit"));
    let submitted = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(submitted.outcome, AgentOutcome::Submitted);
    assert!(submitted.acknowledged);
    assert_eq!(submitted.turn_id.as_deref(), Some("turn"));
    report(&mut screen, hook("UserPromptSubmit"));
    assert!(replies(&messages, CLIENT).is_empty());
    let mut old_stop = hook("Stop");
    old_stop.envelope.turn_id = (Some("old-turn".into())).into();
    report(&mut screen, old_stop);
    report(&mut screen, hook("Stop"));
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "one acknowledgement reply"
    );
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
}

#[test]
fn fast_turn_hooks_preserve_completion_failure_and_interruption() {
    for (name, outcome) in [
        ("Stop", AgentOutcome::Completed),
        ("StopFailure", AgentOutcome::Failed),
        ("Interrupt", AgentOutcome::Interrupted),
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("Stop"));
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "old idle does not finish a prompt"
        );
        report(&mut screen, hook("UserPromptSubmit"));
        assert!(replies(&messages, CLIENT).is_empty());
        let mut end = hook(name);
        end.message_mut().last_assistant_message = (Some("result".into())).into();
        report(&mut screen, end);
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, outcome);
        assert!(result.message.as_deref().unwrap().starts_with("result"));
        if outcome == AgentOutcome::Interrupted {
            assert!(result
                .message
                .as_deref()
                .unwrap()
                .contains("The turn was interrupted."));
            assert_eq!(
                result.agents[0].not_ready_reason,
                Some(NotReadyReason::UnresolvedTurn)
            );
        }
        assert!(result.acknowledged);
        assert_eq!(result.agents[0].agent.state, AgentState::Idle);
        if outcome == AgentOutcome::Completed {
            assert!(result.agents[0].ready);
        }
        screen.agent_control(
            wait_submission(result.submission_id.as_deref().unwrap()),
            CLIENT,
        );
        let retained = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(retained.outcome, outcome);
        assert_eq!(retained.submission_id, result.submission_id);
    }
}

#[test]
fn manual_terminal_input_interrupts_correlation_before_a_fast_completion() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"manual".to_vec(), false, CLIENT, None)
        .unwrap();
    report(&mut screen, hook("Stop"));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Interrupted);
    assert!(result.acknowledged);
}

#[test]
fn replacement_and_closure_do_not_finish_the_original_conversation() {
    for closed in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let expected = if closed {
            screen.close_pane_explicitly(PANE, None);
            screen.refresh_agent_controls();
            AgentOutcome::TargetClosed
        } else {
            let mut restarted = hook("SessionStart");
            restarted.envelope.session_id = Some("replacement".into());
            report(&mut screen, restarted);
            AgentOutcome::TargetChanged
        };
        assert_eq!(replies(&messages, CLIENT)[0].outcome, expected);
    }
}

#[test]
fn claude_compaction_preserves_reported_state_without_a_lifecycle() {
    for (initial, expected) in [
        ("Stop", AgentState::Idle),
        ("UserPromptSubmit", AgentState::Busy),
        ("PreToolUse", AgentState::Waiting),
    ] {
        let (mut screen, _messages, _writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let mut initial_hook = hook(initial);
        initial_hook.tool_mut().tool_name = (Some("AskUserQuestion".into())).into();
        report_kind(&mut screen, "claude", initial_hook);
        // Reproduce an ordinary reported pane without managed lifecycle evidence.
        screen
            .agents
            .invalidate_agent_lifecycle(&screen.core, PANE, "lost test lifecycle");
        let before = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        assert_eq!(before.state, expected);
        for name in ["PreCompact", "PostCompact", "SessionStart"] {
            let compact: AgentHook = serde_json::from_value(serde_json::json!({
                "hook_event_name": name,
                "session_id": "conversation",
                "trigger": "auto",
                "source": (name == "SessionStart").then_some("compact"),
            }))
            .unwrap();
            report_kind(&mut screen, "claude", compact);
            assert_eq!(
                screen.get_pane_info(PANE).unwrap().process.agent,
                Some(before.clone())
            );
            assert!(!reported_lifecycle(&screen, "claude", "conversation"));
        }
    }
}

#[test]
fn claude_active_turn_compaction_does_not_finish_a_pending_prompt() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    for name in ["PreCompact", "PostCompact", "SessionStart"] {
        let mut compact = hook(name);
        compact.envelope.source = ((name == "SessionStart").then(|| "compact".into())).into();
        report_kind(&mut screen, "claude", compact);
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(
            screen
                .get_pane_info(PANE)
                .unwrap()
                .process
                .agent
                .unwrap()
                .state,
            AgentState::Busy
        );
    }
    // Compaction is also not a substitute for confirmed Stop completion.
    let mut stop = hook("Stop");
    stop.claude_mut().turn_complete = None.into();
    report_kind(&mut screen, "claude", stop);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "claude", hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn automatic_approval_and_compaction_continue_until_a_person_is_needed() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    let mut permission = hook("PermissionRequest");
    permission.tool_mut().tool_name = (Some("Bash".into())).into();
    permission.notification_mut().approvals_reviewer = (Some("auto_review".into())).into();
    report(&mut screen, permission.clone());
    let mut compact = hook("SessionStart");
    compact.envelope.source = (Some("compact".into())).into();
    report(&mut screen, compact);
    assert!(replies(&messages, CLIENT).is_empty());
    permission.notification_mut().approvals_reviewer = None.into();
    report(&mut screen, permission);
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::NeedsInput);
    assert!(result.agents[0].agent.is_waiting_on_a_person());
}

#[test]
fn waiting_state_succeeds_while_other_state_waits_need_human_input() {
    for name in ["PermissionRequest", "PreToolUse"] {
        for already_waiting in [false, true] {
            for (until, expected) in [
                (AgentState::Waiting, AgentOutcome::Ok),
                (AgentState::Idle, AgentOutcome::NeedsInput),
                (AgentState::Exited, AgentOutcome::NeedsInput),
            ] {
                let (mut screen, messages, _writes) = setup("codex");
                report(&mut screen, hook("SessionStart"));
                report(&mut screen, hook("UserPromptSubmit"));
                let mut waiting = hook(name);
                waiting.tool_mut().tool_name = (Some(if name == "PreToolUse" {
                    "AskUserQuestion".into()
                } else {
                    "Bash".into()
                }))
                .into();
                if already_waiting {
                    report(&mut screen, waiting.clone());
                }
                screen.agent_control(wait(until), CLIENT);
                if !already_waiting {
                    assert!(replies(&messages, CLIENT).is_empty());
                    report(&mut screen, waiting);
                }
                let result = replies(&messages, CLIENT);
                assert_eq!(result.len(), 1);
                assert_eq!(
                    result[0].outcome, expected,
                    "{name}, {already_waiting}, {until}"
                );
                assert!(result[0].agents[0].agent.is_waiting_on_a_person());
            }
        }
    }
}

#[test]
fn idle_wait_reports_a_manual_draft_without_blocking_submission() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
        .unwrap();
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let reply = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply.outcome, AgentOutcome::Ok);
    assert!(!reply.agents[0].ready);
    assert_eq!(
        reply.agents[0].not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    // The automatic prompt that follows replaces the draft.
    assert_eq!(finish_paste(&writes), b"manual draft");
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    assert!(replies(&messages, CLIENT).is_empty());
}

#[test]
fn exit_wait_survives_session_end_until_exit_timeout_replacement_or_closure() {
    for expected in [
        AgentOutcome::Ok,
        AgentOutcome::TimedOut,
        AgentOutcome::TargetChanged,
        AgentOutcome::TargetClosed,
    ] {
        let (mut screen, messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let start = Instant::now();
        let due = start + Duration::from_secs(30);
        screen.agent_control_at(
            wait(AgentState::Exited),
            crate::screen::agent_control::Reply::Client(CLIENT),
            start,
        );
        assert!(replies(&messages, CLIENT).is_empty());
        report(&mut screen, hook("SessionEnd"));
        assert!(replies(&messages, CLIENT).is_empty());
        let info = screen.get_pane_info(PANE).unwrap();
        assert!(info.process.agent.is_none());
        assert!(!info.process.exited);
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_some());

        match expected {
            AgentOutcome::Ok => {
                screen.tab_containing_pane_mut(PANE).unwrap().hold_pane(
                    PANE,
                    Some(0),
                    false,
                    RunCommand {
                        command: PathBuf::from("codex"),
                        ..Default::default()
                    },
                );
                let info = screen.get_pane_info(PANE).unwrap();
                assert!(info.process.exited);
                assert!(info.process.agent.is_none());
            },
            AgentOutcome::TimedOut => {
                screen.refresh_agent_controls_at(due);
            },
            AgentOutcome::TargetChanged => {
                let mut replacement = hook("SessionStart");
                replacement.envelope.session_id = Some("replacement".into());
                report(&mut screen, replacement);
            },
            AgentOutcome::TargetClosed => {
                screen.close_pane_explicitly(PANE, None);
            },
            _ => unreachable!(),
        }
        screen.refresh_agent_controls_at(if expected == AgentOutcome::TimedOut {
            due
        } else {
            start
        });
        let result = replies(&messages, CLIENT);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].outcome, expected);
        screen.refresh_agent_controls_at(due + Duration::from_secs(1));
        assert!(replies(&messages, CLIENT).is_empty());
    }
}

#[test]
fn exit_wait_ignores_worker_and_unrelated_ends_but_not_a_clear_without_an_event() {
    for unrelated in ["no-event", "conversation", "kind", "worker"] {
        let (mut screen, messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control(wait(AgentState::Exited), CLIENT);
        let mut end = hook("SessionEnd");
        if unrelated == "conversation" {
            end.envelope.session_id = Some("other-conversation".into());
        } else if unrelated == "worker" {
            end.envelope.agent_id = (Some("worker".into())).into();
        }
        let kind = if unrelated == "kind" {
            "claude"
        } else {
            "codex"
        };
        apply_queued_agent_report(
            &mut screen,
            &AgentReport {
                report_id: "00000000-0000-4000-8000-000000000002".into(),
                pane_id: PANE,
                state: AgentReportState::Clear,
                event: (unrelated != "no-event").then(|| {
                    AgentEvent::from_hook(
                        kind,
                        TerminalId::new(7),
                        &end,
                        serde_json::to_string(&end).unwrap(),
                    )
                }),
                trace: false,
                process_id: ProcessId::new(42),
                kind: kind.into(),
            },
            Instant::now(),
        )
        .unwrap();
        screen.refresh_agent_controls();
        if unrelated != "no-event" {
            assert!(replies(&messages, CLIENT).is_empty(), "{unrelated}");
            assert_eq!(
                screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .agent
                    .unwrap()
                    .session_id
                    .as_deref(),
                Some("conversation"),
                "{unrelated}"
            );
            continue;
        }
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::TargetChanged,
            "{unrelated}"
        );
        assert!(screen.get_pane_info(PANE).unwrap().process.agent.is_none());
    }
}

#[test]
fn conversation_pin_and_session_end_prevent_keys_reaching_a_replaced_agent() {
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let keys = |expected_session_id| AgentRequest::SendKeys {
        pane_id: PANE,
        expected_session_id,
        keys: vec![KeyWithModifier::new(BareKey::Esc)],
    };
    screen.agent_control(keys(Some("old-conversation".into())), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::TargetChanged
    );
    report(&mut screen, hook("SessionEnd"));
    screen.agent_control(keys(None), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::NotAgent
    );
    assert!(writes
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
}

#[test]
fn moving_an_agent_to_another_tab_preserves_pending_prompt_correlation() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    report(&mut screen, hook("UserPromptSubmit"));
    let revision = screen
        .tab_containing_pane(PANE)
        .unwrap()
        .agent_input_revision(PANE);
    assert!(revision > 0);
    new_tab(&mut screen, 2, TabId::new(1));
    let moved = screen
        .break_multiple_panes_to_tab_with_id(vec![PANE], TabId::new(1), false, CLIENT)
        .unwrap();
    assert!(moved.succeeded(), "{moved:?}");
    let destination = screen.core.tabs.get_mut(&TabId::new(1)).unwrap();
    assert_eq!(destination.agent_input_revision(PANE), revision);
    destination
        .write_to_pane_id(&None, Vec::new(), false, PANE, None, None)
        .unwrap();
    assert_eq!(destination.agent_input_revision(PANE), revision);
    screen.refresh_agent_controls();
    assert!(replies(&messages, CLIENT).is_empty());
    report(&mut screen, hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn timeout_keeps_the_claim_until_the_original_submission_is_resolved() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
    let timeout = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(timeout.outcome, AgentOutcome::TimedOut);
    assert!(!timeout.acknowledged);
    assert!(!timeout.agents[0].ready);
    assert!(screen
        .agents
        .agent_control_deadline_at(std::time::Instant::now())
        .is_none());

    let message = timeout.message.as_deref().unwrap();
    assert!(message.starts_with(&format!(
        "Run `yinz --session {} agent wait terminal_7 --submission {} --conversation conversation` first.",
        screen.core.session_name, timeout.submission_id.as_deref().unwrap()
    )), "{message}");
    assert!(message.contains("could overlap"));

    screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
    let refused = replies(&messages, ClientId::new(2)).remove(0);
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(
        refused.unconfirmed_submission, timeout.submission_id,
        "identical text names the unconfirmed submission"
    );
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "the timed-out caller is detached"
    );
    screen.agent_control(
        wait_submission(timeout.submission_id.as_deref().unwrap()),
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).remove(0).outcome,
        AgentOutcome::Completed
    );

    screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
    assert!(replies(&messages, ClientId::new(2)).is_empty());
}

#[test]
fn prompt_rejects_waiting_and_unprepared_terminals_without_writing() {
    for (phase, outcome) in [
        ("PermissionRequest", AgentOutcome::Rejected),
        ("no-paste", AgentOutcome::StatusUnavailable),
        ("sync-excluded", AgentOutcome::StatusUnavailable),
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        if phase == "no-paste" {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
        } else if phase == "sync-excluded" {
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.toggle_sync_panes_is_active();
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .set_exclude_from_sync(true);
        } else {
            report(&mut screen, hook(phase));
        }
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, outcome, "{phase}");
        assert!(!result.agents[0].ready);
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn keys_reject_shells_with_stale_reports_and_held_agents_without_writing() {
    use yinz_types::keys::{BareKey, KeyWithModifier};

    for command in ["bash", "codex"] {
        let (mut screen, messages, writes) = setup(command);
        report(&mut screen, hook("SessionStart"));
        if command == "codex" {
            screen.tab_containing_pane_mut(PANE).unwrap().hold_pane(
                PANE,
                Some(0),
                false,
                RunCommand {
                    command: PathBuf::from(command),
                    ..Default::default()
                },
            );
        }
        screen.agent_control(
            AgentRequest::SendKeys {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                keys: vec![KeyWithModifier::new(BareKey::Enter)],
            },
            CLIENT,
        );
        assert!(matches!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::StatusUnavailable | AgentOutcome::TargetChanged
        ));
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn delayed_and_duplicate_acknowledgements_do_not_clear_a_manual_draft() {
    for acknowledged_before_draft in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        if acknowledged_before_draft {
            report(&mut screen, hook("UserPromptSubmit"));
        }
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
            .unwrap();
        writes.try_iter().for_each(drop);
        screen.refresh_agent_controls();
        let interrupted = replies(&messages, CLIENT);
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].outcome, AgentOutcome::Interrupted);
        assert_eq!(interrupted[0].acknowledged, acknowledged_before_draft);
        assert!(!interrupted[0].agents[0].ready);
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_none());
        if !acknowledged_before_draft {
            screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
            assert_eq!(
                replies(&messages, ClientId::new(2))[0].outcome,
                AgentOutcome::Rejected
            );
        }
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("Stop"));
        assert!(replies(&messages, CLIENT).is_empty());

        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            ClientId::new(2),
        );
        let result = replies(&messages, ClientId::new(2)).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert_eq!(result.agents[0].agent.state, AgentState::Idle);
        assert!(!result.agents[0].ready);
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn delayed_manual_acceptance_does_not_consume_a_newer_draft() {
    for startup_reported in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        if startup_reported {
            report(&mut screen, hook("SessionStart"));
        }
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.write_to_active_terminal(&None, b"review\r".to_vec(), false, CLIENT, None)
            .unwrap();
        tab.write_to_active_terminal(&None, b"newer draft".to_vec(), false, CLIENT, None)
            .unwrap();
        writes.try_iter().for_each(drop);

        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("PreToolUse"));
        report(&mut screen, hook("Stop"));
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert_eq!(result.agents[0].agent.state, AgentState::Idle);
        assert!(result.agents[0].status_available);
        assert!(!result.agents[0].ready);
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn tool_and_completion_reports_without_startup_cannot_establish_readiness() {
    for first_hook in ["PreToolUse", "Stop"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook(first_hook));
        report(&mut screen, hook("Stop"));
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok, "{first_hook}");
        assert!(result.agents[0].status_available);
        assert!(!result.agents[0].ready);
        assert!(writes
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
    }
}

#[test]
fn a_cli_prompt_replaces_manual_input_even_when_idle_readiness_is_false() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
        .unwrap();
    writes.try_iter().for_each(drop);
    assert!(!screen.agent_status_for_test().ready);
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    assert!(replies(&messages, CLIENT).is_empty());
}

#[test]
fn tool_and_completion_reports_do_not_clear_a_draft_typed_while_busy() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    report(&mut screen, hook("UserPromptSubmit"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
        .unwrap();
    writes.try_iter().for_each(drop);
    report(&mut screen, hook("PreToolUse"));
    report(&mut screen, hook("Stop"));
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert_eq!(result.agents[0].agent.state, AgentState::Idle);
    assert!(!result.agents[0].ready);
    assert!(writes
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));

    // An uncorrelated acceptance cannot prove which input revision was consumed.
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(!result.agents[0].ready);
    assert!(writes
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))));
}

pub(super) fn finish_paste(writes: &Receiver<(PtyWriteInstruction, ErrorContext)>) -> Vec<u8> {
    writes
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::Write(bytes, _, completion) => {
                drop(completion);
                Some(bytes)
            },
            _ => None,
        })
        .flatten()
        .collect()
}

impl Screen {
    fn clearing_draft(&self, pane: PaneId) -> bool {
        self.agent_status(pane, None)
            .is_some_and(|status| status.not_ready_reason == Some(NotReadyReason::ClearingDraft))
    }

    // Tests of post-delivery behavior advance only the clearing phase; the prompt write stays pending.
    pub(super) fn agent_control_with_clear(
        &mut self,
        request: AgentRequest,
        client: ClientId,
        writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    ) {
        self.agent_control_with_clear_reply(
            request,
            crate::screen::agent_control::Reply::Client(client),
            writes,
        );
    }

    fn agent_control_with_clear_reply(
        &mut self,
        request: AgentRequest,
        client: crate::screen::agent_control::Reply,
        writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    ) {
        let pane = match &request {
            AgentRequest::Prompt { pane_id, .. } => *pane_id,
            _ => PANE,
        };
        let clearing = self.clearing_draft(pane);
        let prompt = matches!(request, AgentRequest::Prompt { .. });
        let now = Instant::now();
        let delay = if self
            .agent_status(pane, None)
            .is_some_and(|status| status.agent.kind == "pi")
        {
            600
        } else {
            0
        };
        self.agent_control_at(request, client, now - Duration::from_millis(251 + delay));
        if prompt && !clearing && self.clearing_draft(pane) {
            let marker = finish_paste(writes);
            assert_eq!(marker, PROMPT_CLEAR_SPACE);
            self.refresh_agent_controls_at(now - Duration::from_millis(250 + delay));
            self.refresh_agent_controls_at(now - Duration::from_millis(250));
            let clear = finish_paste(writes);
            let agent = self.agent_status(pane, None).unwrap().agent;
            let (kind, idle) = (agent.kind, agent.state == AgentState::Idle);
            let provider = yinz_types::agent::provider::provider(&kind);
            let key = provider
                .as_ref()
                .and_then(|p| p.input.as_ref())
                .map_or("Ctrl c", |input| input.clear_key.as_str());
            assert_eq!(
                clear,
                match key {
                    "Ctrl c" if kind == "claude" && !idle => kill_lines(),
                    "Ctrl c" => vec![3],
                    "Ctrl u" => vec![21],
                    _ => panic!("unexpected test clear key: {key}"),
                }
            );
            self.refresh_agent_controls_at(now - Duration::from_millis(250));
            self.refresh_agent_controls_at(now);
        }
    }
}

pub(super) fn recover() -> AgentRequest {
    AgentRequest::Recover {
        pane_id: PANE,
        expected_session_id: "conversation".into(),
        confirm_empty: true,
        interrupted: false,
    }
}

fn clear_prompt() -> AgentRequest {
    AgentRequest::Prompt {
        preserve_draft: false,
        submission_id: None,
        pane_id: PANE,
        expected_session_id: None,
        prompt: "/clear".into(),
        wait: true,
        timeout_ms: 30_000,
        accept_steered: false,
    }
}

fn clear_start() -> AgentHook {
    with_fields(
        &(hook("SessionStart")),
        json!({
            "source": "clear",
            "session_id": "cleared-conversation",
        }),
    )
}

fn deliver_clear(screen: &mut Screen, writes: &Receiver<(PtyWriteInstruction, ErrorContext)>) {
    screen.agent_control_with_clear(clear_prompt(), CLIENT, writes);
    assert_eq!(finish_paste(writes), b"/clear\x1b[200~\x1b[201~");
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(501));
    assert_eq!(finish_paste(writes), b"\r");
}

#[test]
fn cli_clear_restores_readiness_and_allows_the_next_prompt() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("claude", target);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        deliver_clear(&mut screen, &writes);
        report_kind(&mut screen, "claude", hook("SessionEnd"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::TargetChanged
        );
        assert!(screen.get_pane_info(PANE).unwrap().process.agent.is_none());
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_some());
        report_kind(&mut screen, "claude", hook("SessionEnd"));
        // An older installed hook can report no state before the updated inline hook.
        report_state(
            &mut screen,
            "claude",
            clear_start(),
            AgentReportState::Unchanged,
        );
        report_kind(&mut screen, "claude", clear_start());
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_none());
        // Duplicate registrations repeat the clear-start hook without losing consumption.
        report_kind(&mut screen, "claude", clear_start());
        for request in [
            AgentRequest::List { project: None },
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            wait(AgentState::Idle),
        ] {
            screen.agent_control_with_clear(request, CLIENT, &writes);
            let result = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(result.outcome, AgentOutcome::Ok);
            assert_eq!(
                result.agents[0].agent.session_id.as_deref(),
                Some("cleared-conversation")
            );
            assert_eq!(result.agents[0].agent.state, AgentState::Idle);
            assert!(result.agents[0].ready);
        }
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        for name in ["UserPromptSubmit", "Stop"] {
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook(name)),
                    json!({
                        "session_id": "cleared-conversation",
                    }),
                ),
            );
        }
        let completed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert!(completed.agents[0].ready);
    }
}

#[test]
fn cli_codex_new_restores_readiness_like_claude_clear() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("codex", target);
        report_kind(&mut screen, "codex", hook("SessionStart"));
        screen.agent_control_with_clear(
            AgentRequest::Prompt {
                preserve_draft: false,
                submission_id: None,
                pane_id: PANE,
                expected_session_id: None,
                prompt: "/new".into(),
                wait: true,
                timeout_ms: 30_000,
                accept_steered: false,
            },
            CLIENT,
            &writes,
        );
        // Typed alone: an empty paste after it would discard it in Codex's paste-burst handling.
        assert_eq!(finish_paste(&writes), b"/new");
        let now = Instant::now();
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(501));
        assert_eq!(finish_paste(&writes), b"\r");
        // The bridge reports a replaced thread as an end and a clear start.
        report_kind(&mut screen, "codex", hook("SessionEnd"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::TargetChanged
        );
        // A wait issued before the new conversation starts waits for it.
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(
            &mut screen,
            "codex",
            with_fields(
                &(clear_start()),
                json!({
                    "_yinz_codex_hooks_ready": true,
                }),
            ),
        );
        let waited = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(waited.outcome, AgentOutcome::Ok);
        assert_eq!(
            waited.agents[0].agent.session_id.as_deref(),
            Some("cleared-conversation")
        );
        assert!(waited.agents[0].ready);
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        finish_paste(&writes);
        for name in ["UserPromptSubmit", "Stop"] {
            report_kind(
                &mut screen,
                "codex",
                with_fields(
                    &(hook(name)),
                    json!({
                        "session_id": "cleared-conversation",
                    }),
                ),
            );
        }
        let completed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert!(completed.agents[0].ready);
    }
}

#[test]
fn conversation_reset_commands_are_exact_and_per_kind() {
    use yinz_types::agent::control::is_command_prompt;
    assert!(!is_command_prompt("claude", "/clear"));
    assert!(!is_command_prompt("codex", "/new"));
    for (kind, prompt) in [
        ("claude", "/new"),
        ("codex", "/clear"),
        ("codex", " /new"),
        ("codex", "/new please"),
    ] {
        assert!(is_command_prompt(kind, prompt), "{kind} {prompt:?}");
    }
}

#[test]
fn clear_start_consumes_only_the_submitted_revision() {
    for draft_at in ["before_end", "after_end", "after_start"] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        deliver_clear(&mut screen, &writes);
        let submitted = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .agent_input_revision(PANE);
        if draft_at == "before_end" {
            screen.agent_write_for_test();
        }
        report_kind(&mut screen, "claude", hook("SessionEnd"));
        replies(&messages, CLIENT);
        if draft_at == "after_end" {
            screen.agent_write_for_test();
        }
        report_kind(&mut screen, "claude", clear_start());
        if draft_at == "after_start" {
            screen.agent_write_for_test();
        }
        report_kind(&mut screen, "claude", clear_start());
        assert!(
            screen
                .tab_containing_pane(PANE)
                .unwrap()
                .agent_input_revision(PANE)
                > submitted
        );
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok, "{draft_at}");
        assert!(!result.agents[0].ready);
    }
}

#[test]
fn failed_or_unsubmitted_clear_cannot_restore_readiness() {
    for reason in [
        "delivery",
        "enter",
        "timeout",
        "manual",
        "not_exact",
        "codex",
    ] {
        let kind = if reason == "codex" { "codex" } else { "claude" };
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        if reason == "manual" {
            screen.agent_write_for_test();
        } else {
            let request = if reason == "not_exact" {
                AgentRequest::Prompt {
                    preserve_draft: false,
                    submission_id: None,
                    pane_id: PANE,
                    expected_session_id: None,
                    prompt: "/clear extra".into(),
                    wait: true,
                    timeout_ms: 30_000,
                    accept_steered: false,
                }
            } else {
                clear_prompt()
            };
            screen.agent_control_with_clear(request, CLIENT, &writes);
            if reason == "delivery" {
                for (instruction, _) in writes.try_iter() {
                    if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
                        completion.set_error_message("paste failed".into());
                    }
                }
            } else {
                finish_paste(&writes);
            }
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            if reason == "enter" {
                let (sender, receiver) = channels::unbounded();
                drop(receiver);
                let senders = &mut screen.tab_containing_pane_mut(PANE).unwrap().senders_mut();
                senders.to_pty_writer = Some(SenderWithContext::new(sender));
            }
            let delay = if reason == "timeout" {
                Duration::from_secs(30)
            } else {
                Duration::from_millis(501)
            };
            screen.refresh_agent_controls_at(now + delay);
        }
        report_kind(&mut screen, kind, hook("SessionEnd"));
        report_kind(&mut screen, kind, clear_start());
        replies(&messages, CLIENT);
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let status = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(status.outcome, AgentOutcome::Ok);
        assert_eq!(
            status.agents[0].ready,
            matches!(reason, "not_exact" | "codex"),
            "{reason}"
        );
        // Manual/raw clear still restores the record, so explicit recovery is available.
        screen.agent_control(
            AgentRequest::Recover {
                pane_id: PANE,
                expected_session_id: "cleared-conversation".into(),
                confirm_empty: true,
                interrupted: false,
            },
            CLIENT,
        );
        let recovered = replies(&messages, CLIENT).pop().unwrap();
        if reason != "enter" {
            assert_eq!(recovered.outcome, AgentOutcome::Ok, "{reason}");
            assert!(recovered.agents[0].ready);
        }
    }
}

#[test]
fn clear_tracking_is_discarded_on_unrelated_lifecycle_or_cleanup() {
    for reason in [
        "timeout",
        "recover",
        "invalidate",
        "closed",
        "process",
        "held",
        "kind",
        "wrong_end",
        "startup",
        "compact",
        "unknown",
        "empty",
        "same",
        "missing_end",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        deliver_clear(&mut screen, &writes);
        if reason == "wrong_end" {
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("SessionEnd")),
                    json!({
                        "session_id": "other",
                    }),
                ),
            );
        } else if reason != "missing_end" {
            report_kind(&mut screen, "claude", hook("SessionEnd"));
        }
        replies(&messages, CLIENT);
        match reason {
            "timeout" => screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31)),
            "recover" => {
                report_kind(&mut screen, "claude", hook("SessionStart"));
                screen.agent_control(recover(), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
                screen.agent_write_for_test();
            },
            "invalidate" => screen.invalidate_agent_lifecycle(PANE, "test"),
            "closed" => {
                screen.close_pane_explicitly(PANE, None);
            },
            "process" => {
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
                screen.run_command_in_pane_with_id(
                    TerminalId::new(7),
                    RunCommand {
                        command: "claude".into(),
                        ..Default::default()
                    },
                    false,
                );
                // The new process must enable bracketed paste for itself.
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
                    .unwrap();
            },
            "held" => {
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
            },
            "startup" | "compact" | "unknown" => report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(clear_start()),
                    json!({
                        "source": reason,
                    }),
                ),
            ),
            "kind" => report_kind(&mut screen, "codex", clear_start()),
            "empty" => report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(clear_start()),
                    json!({
                        "session_id": "",
                    }),
                ),
            ),
            "same" => report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(clear_start()),
                    json!({
                        "session_id": "conversation",
                    }),
                ),
            ),
            _ => {},
        }
        report_kind(&mut screen, "claude", clear_start());
        if reason != "closed" {
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            let result = replies(&messages, CLIENT).pop().unwrap();
            // An accepted process restart also clears the old input draft.
            assert_eq!(result.agents[0].ready, reason == "process", "{reason}");
        }
    }
}

#[test]
fn screen_paste_sends_one_preprocessed_write_with_its_completion() {
    for client in [None, Some(CLIENT)] {
        for (modes, expected) in [
            (b"\x1b[?2004l".as_slice(), b"\r".as_slice()),
            (b"\x1b[?2004l\x1b[20h".as_slice(), b"\r\n".as_slice()),
            (b"".as_slice(), b"\x1b[200~\r\x1b[201~".as_slice()),
            (b"\x1b[20h".as_slice(), b"\x1b[200~\r\n\x1b[201~".as_slice()),
        ] {
            let (mut screen, _held, writes) = setup("codex");
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), modes.to_vec())
                .unwrap();
            writes.try_iter().for_each(drop);
            let (tx, mut result) = tokio::sync::oneshot::channel();
            screen
                .paste_to_pane_id(
                    b"\r".to_vec(),
                    PANE,
                    client,
                    Some(yinz_bus::route::NotificationEnd::new(tx)),
                )
                .unwrap();
            let mut instructions = writes.try_iter().collect::<Vec<_>>();
            assert_eq!(instructions.len(), 1);
            let (PtyWriteInstruction::Write(bytes, id, Some(mut completion)), _) =
                instructions.pop().unwrap()
            else {
                panic!("paste must own one write completion");
            };
            assert_eq!(id, TerminalId::new(7));
            assert_eq!(bytes, expected);
            assert!(matches!(
                result.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            completion.set_error_message("paste failed".into());
            drop(completion);
            assert_eq!(
                result.try_recv().unwrap().error_message.as_deref(),
                Some("paste failed")
            );
        }
    }
}

#[test]
fn paste_completion_and_delay_gate_enter_without_sleeping() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    let now = Instant::now();
    screen.refresh_agent_controls_at(now + Duration::from_millis(500));
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    screen.refresh_agent_controls_at(now + Duration::from_millis(500));
    screen.refresh_agent_controls_at(now + Duration::from_millis(599));
    assert!(finish_paste(&writes).is_empty());
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    assert!(replies(&messages, CLIENT).is_empty());
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn enter_is_cancelled_on_input_failure_early_acknowledgement_or_replacement() {
    for reason in [
        "input",
        "failure",
        "overflow",
        "ack",
        "replacement",
        "closed",
        "timeout",
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        let mut instructions = writes
            .try_iter()
            .map(|(instruction, _)| instruction)
            .filter(|instruction| matches!(instruction, PtyWriteInstruction::Write(..)))
            .collect::<Vec<_>>();
        assert_eq!(instructions.len(), 1);
        let PtyWriteInstruction::Write(bytes, id, Some(mut completion)) =
            instructions.pop().unwrap()
        else {
            panic!("agent paste must own one write completion");
        };
        assert_eq!(id, TerminalId::new(7));
        assert_eq!(bytes, b"\x1b[200~review\x1b[201~");
        match reason {
            "input" => screen.agent_write_for_test(),
            "failure" => completion.set_error_message("partial write failed".into()),
            "overflow" => completion.set_error_message("PTY write queue overflow".into()),
            "ack" => report(&mut screen, hook("UserPromptSubmit")),
            "replacement" => {
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
                screen.run_command_in_pane_with_id(
                    TerminalId::new(7),
                    RunCommand {
                        command: "codex".into(),
                        ..Default::default()
                    },
                    false,
                );
            },
            "closed" => {
                screen.close_pane_explicitly(PANE, None);
            },
            "timeout" => {},
            _ => unreachable!(),
        }
        finish_paste(&writes);
        drop(completion);
        let now = Instant::now()
            + if reason == "timeout" {
                Duration::from_secs(30)
            } else {
                Duration::ZERO
            };
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(501));
        assert!(finish_paste(&writes).is_empty(), "{reason}");
        if reason == "ack" {
            assert!(replies(&messages, CLIENT).is_empty());
        } else {
            let responses = replies(&messages, CLIENT);
            assert_eq!(responses.len(), 1, "{reason}");
            if matches!(reason, "failure" | "overflow") {
                assert_eq!(responses[0].outcome, AgentOutcome::Failed, "{reason}");
            }
        }
    }
}

impl Screen {
    pub(super) fn agent_write_for_test(&mut self) {
        self.tab_containing_pane_mut(PANE)
            .unwrap()
            .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
            .unwrap();
    }
}

#[test]
fn uncertain_submission_requires_explicit_recovery_and_replies_once() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("codex", target);
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        screen.agent_control(recover(), ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Rejected
        );
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
        let timed_out = replies(&messages, CLIENT);
        assert_eq!(timed_out[0].outcome, AgentOutcome::TimedOut);
        assert!(timed_out[0]
            .message
            .as_deref()
            .unwrap()
            .contains("agent recover"));
        screen.agent_control(recover(), ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Rejected,
            "paste still in flight"
        );
        finish_paste(&writes);
        screen.refresh_agent_controls();
        assert!(screen
            .agents
            .agent_control_deadline_at(std::time::Instant::now())
            .is_none());
        report(&mut screen, hook("Stop"));
        for _ in 0..3 {
            screen.refresh_agent_controls();
        }
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Rejected
        );
        for request in [
            AgentRequest::Recover {
                pane_id: PANE,
                expected_session_id: "wrong".into(),
                confirm_empty: true,
                interrupted: false,
            },
            AgentRequest::Recover {
                pane_id: PANE,
                expected_session_id: "conversation".into(),
                confirm_empty: false,
                interrupted: false,
            },
        ] {
            screen.agent_control_with_clear(request, ClientId::new(2), &writes);
            assert_ne!(
                replies(&messages, ClientId::new(2))[0].outcome,
                AgentOutcome::Ok
            );
        }
        screen.agent_control(recover(), ClientId::new(2));
        let recovered = replies(&messages, ClientId::new(2));
        assert_eq!(recovered[0].outcome, AgentOutcome::Ok);
        assert!(recovered[0].agents[0].ready);
        assert!(!recovered[0].acknowledged);
        assert!(finish_paste(&writes).is_empty());
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    }
}

#[test]
fn claude_permission_notification_waits_even_in_auto_mode() {
    for target in pane_targets() {
        for evaluation in [false, true] {
            let (mut screen, _messages, _writes) = setup_on_target("claude", target.clone());
            report_kind(&mut screen, "claude", hook("SessionStart"));
            if evaluation {
                report_kind(
                    &mut screen,
                    "claude",
                    with_fields(
                        &(hook("PermissionRequest")),
                        json!({
                            "permission_mode": "auto",
                            "tool_name": "Bash",
                        }),
                    ),
                );
                assert_eq!(
                    screen
                        .get_pane_info(PANE)
                        .unwrap()
                        .process
                        .agent
                        .unwrap()
                        .state,
                    AgentState::Busy
                );
            }
            for _ in 0..2 {
                report_kind(
                    &mut screen,
                    "claude",
                    with_fields(
                        &(hook("Notification")),
                        json!({
                            "permission_mode": "auto",
                            "notification_type": "permission_prompt",
                            "message": "Allow Bash?",
                        }),
                    ),
                );
                let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                assert_eq!(agent.state, AgentState::Waiting);
                assert_eq!(agent.waiting_on.as_deref(), Some("Allow Bash?"));
                assert!(agent.wait_needs_a_person);
            }
            report_kind(&mut screen, "claude", hook("PostToolUse"));
            let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            assert_eq!(agent.state, AgentState::Busy);
            assert_eq!(agent.waiting_on, None);
        }
    }
}

pub(super) fn claude_permission_prompt() -> AgentHook {
    with_fields(
        &(hook("Notification")),
        json!({
            "notification_type": "permission_prompt",
            "message": "Allow Bash?",
        }),
    )
}

pub(super) fn permission_key(screen: &mut Screen, key: KeyWithModifier, cli: bool) {
    if cli {
        screen.agent_control(
            AgentRequest::SendKeys {
                pane_id: PANE,
                expected_session_id: None,
                keys: vec![key],
            },
            CLIENT,
        );
    } else {
        let bytes = match key.bare_key {
            BareKey::Enter => b"\r".to_vec(),
            BareKey::Up => b"\x1b[A".to_vec(),
            BareKey::Down => b"\x1b[B".to_vec(),
            BareKey::Char(c) => c.to_string().into_bytes(),
            _ => panic!("unsupported fixture key"),
        };
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .write_to_active_terminal(&Some(key), bytes, false, CLIENT, None)
            .unwrap();
    }
    screen.refresh_agent_controls();
}

#[test]
fn claude_permission_enter_clears_wait_before_tool_completion_in_every_placement() {
    use yinz_types::data::{OverlayKind, OverlayPlacement};
    for placement in [
        NewPanePlacement::default(),
        NewPanePlacement::Floating(None),
        NewPanePlacement::Overlay(OverlayPlacement::new(OverlayKind::Modal, None)),
    ] {
        for cli in [false, true] {
            let (mut screen, messages, writes) = setup_with_placement(
                "claude",
                PaneTarget::Local,
                Size { cols: 80, rows: 24 },
                placement.clone(),
            );
            report_kind(&mut screen, "claude", hook("SessionStart"));
            permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            let (sender, plugins) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            screen.core.background_plugin_subscriptions.insert(
                (PluginId::new(99), CLIENT),
                HashSet::from([EventType::PaneUpdate]),
            );
            for _ in 0..2 {
                report_kind(&mut screen, "claude", claude_permission_prompt());
                let waiting = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                assert_eq!(
                    waiting.state,
                    AgentState::Waiting,
                    "old Enter is not an answer"
                );
                for key in [
                    KeyWithModifier::new(BareKey::Down),
                    KeyWithModifier::new(BareKey::Up),
                    KeyWithModifier::new(BareKey::Char('y')),
                    KeyWithModifier::new(BareKey::Enter).with_shift_modifier(),
                    KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier(),
                ] {
                    permission_key(&mut screen, key, cli);
                    assert_eq!(
                        screen.get_pane_info(PANE).unwrap().process.agent,
                        Some(waiting.clone())
                    );
                }
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .paste_to_pane_id(b"yes\r\n".to_vec(), PANE, None, None)
                    .unwrap();
                screen.refresh_agent_controls();
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.agent,
                    Some(waiting)
                );
                plugins.try_iter().for_each(drop);
                finish_paste(&writes);
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(finish_paste(&writes), b"\r");
                let busy = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                assert_eq!(busy.state, AgentState::Busy);
                assert_eq!(busy.waiting_on, None);
                assert_eq!(busy.detail, None);
                assert!(!busy.wait_needs_a_person);
                assert!(plugins.try_iter().any(|(instruction, _)| {
                    let PluginInstruction::Update(updates) = instruction else { return false };
                    updates.into_iter().any(|(_, _, event)| {
                        matches!(event, Event::PaneUpdate(manifest) if manifest.panes.values().flatten()
                            .any(|pane| pane.id == PANE && pane.process.agent.as_ref() == Some(&busy)))
                    })
                }));
                report_kind(&mut screen, "claude", hook("PostToolUse"));
                assert_eq!(
                    screen
                        .get_pane_info(PANE)
                        .unwrap()
                        .process
                        .agent
                        .unwrap()
                        .state,
                    AgentState::Busy
                );
            }
            report_kind(&mut screen, "claude", hook("Stop"));
            assert_eq!(
                screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .agent
                    .unwrap()
                    .state,
                AgentState::Idle
            );
            assert!(replies(&messages, CLIENT)
                .iter()
                .all(|reply| reply.outcome == AgentOutcome::Ok));
        }
    }
}

#[test]
fn claude_permission_enter_ignores_other_waits_and_replaced_conversations() {
    for case in [
        "question",
        "elicitation",
        "conversation",
        "direct",
        "codex",
        "pi",
    ] {
        let kind = if matches!(case, "codex" | "pi") {
            case
        } else {
            "claude"
        };
        let (mut screen, _held, _writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        if kind == "claude" {
            report_kind(&mut screen, kind, claude_permission_prompt());
        }
        let mut replacement = permission_wait(kind);
        if case == "question" {
            replacement = with_fields(
                &(hook("PreToolUse")),
                json!({
                    "tool_name": "AskUserQuestion",
                }),
            );
        } else if case == "conversation" {
            replacement.envelope.session_id = Some("new-conversation".into());
        }
        if case == "direct" {
            let agent = screen.get_pane_info(PANE).unwrap().process.agent;
            crate::screen::apply_pane_agent_report(&mut screen, PANE, agent).unwrap();
        } else {
            report_kind(&mut screen, kind, replacement);
        }
        let waiting = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        assert_eq!(waiting.state, AgentState::Waiting, "{case}");
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), true);
        assert_eq!(
            screen.get_pane_info(PANE).unwrap().process.agent,
            Some(waiting),
            "{case}"
        );
    }
}

#[test]
fn claude_permission_enter_preserves_unrelated_worker_waits() {
    for worker_first in [false, true] {
        let (mut screen, _held, _writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        let worker = with_fields(
            &(hook("PreToolUse")),
            json!({
                "agent_id": "worker",
                "tool_use_id": "worker-question",
                "tool_name": "AskUserQuestion",
            }),
        );
        if worker_first {
            report_kind(&mut screen, "claude", worker.clone());
        }
        report_kind(&mut screen, "claude", claude_permission_prompt());
        if !worker_first {
            report_kind(&mut screen, "claude", worker.clone());
        }
        let waiting = screen.get_pane_info(PANE).unwrap().process.agent;
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), true);
        assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, waiting);
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &worker,
                json!({
                    "hook_event_name": "PostToolUse",
                }),
            ),
        );
        let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        assert_eq!(agent.state, AgentState::Busy);
        assert_eq!(agent.waiting_on, None);
        assert!(!agent.wait_needs_a_person);
    }
}

#[test]
fn claude_permission_wait_requires_forwarded_enter_and_stays_with_its_pane() {
    let (mut screen, _held, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", claude_permission_prompt());
    let waiting = screen.get_pane_info(PANE).unwrap().process.agent;
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .get_pane_with_id_mut(PANE)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .set_suspended(true);
    finish_paste(&writes);
    permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), false);
    assert!(finish_paste(&writes).is_empty());
    assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, waiting);
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .get_pane_with_id_mut(PANE)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .set_suspended(false);
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .unwrap()
        .write_to_active_terminal(
            &Some(KeyWithModifier::new(BareKey::Enter)),
            b"\r".to_vec(),
            false,
            CLIENT,
            None,
        )
        .unwrap();
    screen.refresh_agent_controls();
    assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, waiting);
    let moved = screen
        .break_multiple_panes_to_tab_with_id(vec![PANE], TabId::new(1), false, CLIENT)
        .unwrap();
    assert!(moved.succeeded());
    screen.refresh_agent_controls();
    assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, waiting);
    permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), true);
    assert_eq!(
        screen
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap()
            .state,
        AgentState::Busy
    );
    report_kind(&mut screen, "claude", claude_permission_prompt());
    let waiting = screen.get_pane_info(PANE).unwrap().process.agent;
    drop(writes);
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    assert!(tab
        .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Enter), None)
        .is_err());
    screen.refresh_agent_controls();
    assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, waiting);
    screen.close_pane_explicitly(PANE, None);
}

#[test]
fn claude_permission_tracking_requires_an_accepted_state_report() {
    let assert_enter_preserves_state = |screen: &mut Screen| {
        let before = screen.agent_status_for_test().agent;
        permission_key(screen, KeyWithModifier::new(BareKey::Enter), false);
        screen.refresh_agent_controls();
        assert_eq!(screen.agent_status_for_test().agent, before);
    };
    for event in [
        with_fields(
            &(claude_permission_prompt()),
            json!({
                "archive_only": true,
            }),
        ),
        with_fields(
            &(claude_permission_prompt()),
            json!({
                "agent_id": "worker",
            }),
        ),
        with_fields(
            &(claude_permission_prompt()),
            json!({
                "notification_type": "worker_permission_prompt",
            }),
        ),
    ] {
        let (mut screen, _held, _writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", event);
        assert_enter_preserves_state(&mut screen);
    }
    let (mut screen, _held, _writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("Interrupt"));
    report_kind(&mut screen, "claude", claude_permission_prompt());
    assert_enter_preserves_state(&mut screen);
}

#[test]
fn claude_worker_permission_reminders_preserve_parent_state_and_worker_waits() {
    for target in pane_targets() {
        for parent_state in [AgentState::Idle, AgentState::Busy] {
            let (mut screen, messages, _writes) = setup_on_target("claude", target.clone());
            report_kind(&mut screen, "claude", hook("SessionStart"));
            if parent_state == AgentState::Busy {
                report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            }
            let parent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            let reminder = with_fields(
                &(hook("Notification")),
                json!({
                    "notification_type": "worker_permission_prompt",
                    "message": "A teammate needs permission",
                }),
            );
            // Real teammate reminders have no agent_id; they cannot replace the parent.
            for _ in 0..2 {
                report_kind(&mut screen, "claude", reminder.clone());
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.agent,
                    Some(parent.clone())
                );
            }
            let mut worker = with_fields(
                &(hook("SubagentStop")),
                json!({
                    "agent_id": "worker",
                    "tool_name": "Bash",
                }),
            );
            report_kind(&mut screen, "claude", worker.clone());
            assert_eq!(
                screen.get_pane_info(PANE).unwrap().process.agent,
                Some(parent.clone())
            );

            // The previous worker stopped; subsequent waits belong to another worker.
            worker.envelope.agent_id = (Some("live-worker".into())).into();
            worker.envelope.hook_event_name = "PermissionRequest".into();
            for mode in ["plan", "default", "acceptEdits", "auto"] {
                worker.notification_mut().permission_mode = (Some(mode.into())).into();
                report_kind(&mut screen, "claude", worker.clone());
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.agent,
                    Some(parent.clone())
                );
            }
            for tool in ["AskUserQuestion", "ExitPlanMode"] {
                worker.tool_mut().tool_name = (Some(tool.into())).into();
                worker.tool_mut().tool_use_id = (Some(format!("input-{tool}"))).into();
                worker.envelope.hook_event_name = "PreToolUse".into();
                report_kind(&mut screen, "claude", worker.clone());
                worker.envelope.hook_event_name = "PermissionRequest".into();
                report_kind(&mut screen, "claude", worker.clone());
                let waiting = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                assert_eq!(waiting.state, AgentState::Waiting);
                report_kind(&mut screen, "claude", reminder.clone());
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.agent,
                    Some(waiting)
                );
                worker.envelope.hook_event_name = "PostToolUse".into();
                report_kind(&mut screen, "claude", worker.clone());
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.agent,
                    Some(parent.clone())
                );
            }
            worker.tool_mut().tool_use_id = (Some("eliciting-tool".into())).into();
            worker.envelope.hook_event_name = "Elicitation".into();
            report_kind(&mut screen, "claude", worker.clone());
            report_kind(&mut screen, "claude", reminder);
            assert_eq!(
                screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .agent
                    .unwrap()
                    .state,
                AgentState::Waiting
            );
            worker.envelope.hook_event_name = "ElicitationResult".into();
            report_kind(&mut screen, "claude", worker);
            assert_eq!(
                screen.get_pane_info(PANE).unwrap().process.agent,
                Some(parent)
            );
            assert!(replies(&messages, CLIENT).is_empty());
        }
    }
}

#[test]
fn concurrent_worker_waits_restore_latest_parent_and_keep_identity() {
    for target in pane_targets() {
        for name in ["PermissionRequest", "PreToolUse", "Elicitation"] {
            let (mut screen, messages, writes) = setup_on_target("codex", target.clone());
            let mut start = hook("SessionStart");
            start.envelope.cwd = (Some("/parent".into())).into();
            report(&mut screen, start.clone());
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            report(&mut screen, hook("UserPromptSubmit"));
            for id in ["one", "two"] {
                let mut worker = hook(name);
                worker.envelope.agent_id = (Some(id.into())).into();
                worker.tool_mut().tool_name = (Some("AskUserQuestion".into())).into();
                worker.envelope.cwd = (Some("/worker".into())).into();
                report(&mut screen, worker);
                let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                assert_eq!(agent.state, AgentState::Waiting);
                assert_eq!(agent.session_id.as_deref(), Some("conversation"));
                assert_ne!(agent.cwd.as_deref(), Some("/worker"));
                if id == "one" {
                    let mut updated = agent;
                    updated.run_id = Some("new-run".into());
                    updated.cwd = Some("/new-checkout".into());
                    screen
                        .tab_containing_pane_mut(PANE)
                        .unwrap()
                        .set_pane_agent(PANE, Some(updated));
                } else {
                    assert_eq!(agent.run_id.as_deref(), Some("new-run"));
                    assert_eq!(agent.cwd.as_deref(), Some("/new-checkout"));
                }
            }
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::NeedsInput
            );
            report(&mut screen, hook("Stop"));
            for (id, end, expected) in [
                ("one", "PostToolUse", AgentState::Waiting),
                ("two", "SubagentStop", AgentState::Idle),
            ] {
                let mut worker = hook(end);
                worker.envelope.agent_id = (Some(id.into())).into();
                report(&mut screen, worker);
                assert_eq!(
                    screen
                        .get_pane_info(PANE)
                        .unwrap()
                        .process
                        .agent
                        .unwrap()
                        .state,
                    expected
                );
            }
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            assert!(replies(&messages, CLIENT)[0].agents[0].ready);
            let mut automatic = hook("PermissionRequest");
            automatic.envelope.agent_id = (Some("auto".into())).into();
            automatic.notification_mut().approvals_reviewer = (Some("auto_review".into())).into();
            report(&mut screen, automatic);
            assert_eq!(
                screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .agent
                    .unwrap()
                    .state,
                AgentState::Idle
            );
        }
    }
}

#[test]
fn agent_spawn_placement_works_before_keyboard_input_and_without_clients() {
    for detached in [false, true] {
        let (mut screen, _held1, _held2) = setup("codex");
        if detached {
            screen.core.active_tab_ids.clear();
        }
        let pane = PaneId::Terminal(TerminalId::new(88));
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        screen
            .place_new_pane(
                NewPaneRequest {
                    invoked_with: Some(Run::Command(RunCommand {
                        command: "env".into(),
                        args: vec![
                            format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
                            "codex".into(),
                        ],
                        ..Default::default()
                    })),
                    completion_tx: Some(crate::route::NotificationEnd::new(tx)),
                    ..new_pane_request(
                        pane,
                        crate::pty::ClientTabIndexOrPaneId::ClientId(ClientId::new(99)),
                    )
                },
                &mut Default::default(),
            )
            .unwrap();
        assert!(screen.tab_containing_pane(pane).is_some());
        assert_eq!(rx.try_recv().unwrap().affected_pane_id, Some(pane));
    }
}

#[test]
fn programmatic_mouse_reports_do_not_interrupt_agent_but_typing_does() {
    for mode in [
        b"\x1b[?1000h\x1b[?1006h".as_slice(),
        b"\x1b[?1049h\x1b[?1000h\x1b[?1006h",
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.handle_pty_bytes(TerminalId::new(7), mode.to_vec())
            .unwrap();
        let revision = tab.agent_input_revision(PANE);
        tab.scroll_terminal_up(TerminalId::new(7)).unwrap();
        tab.scroll_terminal_down(TerminalId::new(7)).unwrap();
        assert_eq!(tab.agent_input_revision(PANE), revision);
        assert!(!finish_paste(&writes).is_empty());
        screen.refresh_agent_controls();
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_write_for_test();
        screen.refresh_agent_controls();
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Interrupted
        );
    }
}

#[test]
fn mouse_reports_preserve_agent_input_ownership() {
    use yinz_types::mouse::MouseEvent;
    use yinz_types::position::Position;
    for mode in [
        b"\x1b[?1000h\x1b[?1006h".as_slice(),
        b"\x1b[?1049h\x1b[?1000h\x1b[?1006h",
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.handle_pty_bytes(TerminalId::new(7), mode.to_vec())
            .unwrap();
        let revision = tab.agent_input_revision(PANE);
        let pane = tab.get_pane_with_id(PANE).unwrap();
        let position = Position::new((pane.y() + 2) as i32, (pane.x() + 2) as u16);
        screen.handle_mouse_event(MouseEvent::new_left_press_event(position), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_left_motion_event(position), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_left_release_event(position), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_scroll_up_event(position), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_scroll_down_event(position), CLIENT);
        assert_eq!(
            screen
                .tab_containing_pane(PANE)
                .unwrap()
                .agent_input_revision(PANE),
            revision
        );
        assert!(!finish_paste(&writes).is_empty());
        screen.refresh_agent_controls();
        assert!(replies(&messages, CLIENT).is_empty());
    }
}

#[test]
fn synthesized_scroll_arrows_interrupt_agent_before_delayed_enter() {
    use yinz_types::mouse::MouseEvent;
    use yinz_types::position::Position;

    for mouse_wheel in [false, true] {
        for up in [false, true] {
            let (mut screen, messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.handle_pty_bytes(TerminalId::new(7), b"\x1b[?1049h".to_vec())
                .unwrap();
            let revision = tab.agent_input_revision(PANE);
            if mouse_wheel {
                let pane = tab.get_pane_with_id(PANE).unwrap();
                let position = Position::new((pane.y() + 2) as i32, (pane.x() + 2) as u16);
                let event = if up {
                    MouseEvent::new_scroll_up_event(position)
                } else {
                    MouseEvent::new_scroll_down_event(position)
                };
                screen.handle_mouse_event(event, CLIENT);
            } else if up {
                tab.scroll_terminal_up(TerminalId::new(7)).unwrap();
            } else {
                tab.scroll_terminal_down(TerminalId::new(7)).unwrap();
            }
            let lines = if mouse_wheel { 3 } else { 1 };
            let arrow = if up { b"\x1b[A" } else { b"\x1b[B" };
            assert_eq!(finish_paste(&writes), arrow.repeat(lines));
            assert_eq!(
                screen
                    .tab_containing_pane(PANE)
                    .unwrap()
                    .agent_input_revision(PANE),
                revision + lines as u64
            );
            screen.refresh_agent_controls_at(now + Duration::from_millis(501));
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Interrupted
            );
            assert!(finish_paste(&writes).is_empty(), "Enter must be cancelled");
        }
    }
}

#[test]
fn lifecycle_survives_moving_a_pane_and_is_cleared_on_closure() {
    let (mut screen, messages, _held) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .agents
        .register_spawn(yinz_types::agent::SpawnedAgent {
            pane_id: PANE,
            cwd: Some("/checkout".into()),
            branch: Some("branch".into()),
            ..Default::default()
        });
    new_tab(&mut screen, 9, TabId::new(1));
    assert!(screen
        .break_multiple_panes_to_tab_with_id(vec![PANE], TabId::new(1), false, CLIENT)
        .unwrap()
        .succeeded());
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
    screen.close_pane_explicitly(PANE, None);
}

#[test]
fn recovery_rejects_busy_waiting_unreported_and_dead_targets() {
    for condition in [
        "busy",
        "waiting",
        "unreported",
        "closed",
        "unsupported",
        "exited",
    ] {
        let kind = if condition == "unsupported" {
            "samplebot"
        } else {
            "codex"
        };
        let (mut screen, messages, writes) = setup(kind);
        if condition != "unreported" {
            report_kind(&mut screen, kind, hook("SessionStart"));
        }
        match condition {
            "busy" => report(&mut screen, hook("UserPromptSubmit")),
            "waiting" => report(&mut screen, hook("PermissionRequest")),
            "closed" => {
                screen.close_pane_explicitly(PANE, None);
            },
            "exited" => {
                screen.tab_containing_pane_mut(PANE).unwrap().hold_pane(
                    PANE,
                    Some(0),
                    false,
                    RunCommand {
                        command: "codex".into(),
                        ..Default::default()
                    },
                );
            },
            _ => {},
        }
        screen.agent_control(recover(), CLIENT);
        assert_ne!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Ok,
            "{condition}"
        );
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn interrupted_recovery_resets_a_silent_busy_claude_after_a_quiet_period() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    assert!(replies(&messages, CLIENT).is_empty());
    // Claude reports nothing when Esc interrupts the turn.
    screen.agent_control(
        AgentRequest::SendKeys {
            pane_id: PANE,
            expected_session_id: None,
            keys: vec![KeyWithModifier::new(BareKey::Esc)],
        },
        ClientId::new(2),
    );
    replies(&messages, ClientId::new(2));
    screen.refresh_agent_controls();
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Interrupted
    );
    finish_paste(&writes);
    let interrupted = AgentRequest::Recover {
        pane_id: PANE,
        expected_session_id: "conversation".into(),
        confirm_empty: true,
        interrupted: true,
    };
    screen.agent_control(recover(), CLIENT);
    let plain = replies(&messages, CLIENT);
    assert_eq!(plain[0].outcome, AgentOutcome::Rejected);
    assert!(plain[0]
        .message
        .as_deref()
        .unwrap()
        .contains("--interrupted"));
    screen.agent_control(interrupted.clone(), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected,
        "a hook may still be on its way"
    );
    let (to_plugin, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    recover_after_quiet(&mut screen, interrupted);
    let recovered = replies(&messages, CLIENT);
    assert_eq!(recovered[0].outcome, AgentOutcome::Ok);
    assert_eq!(recovered[0].agents[0].agent.state, AgentState::Idle);
    assert!(recovered[0].agents[0].ready);
    let events: Vec<_> = plugins
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(updates) => Some(updates),
            _ => None,
        })
        .flatten()
        .filter_map(|(_, _, event)| match event {
            yinz_types::data::Event::AgentEvent(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 1, "plugins see the interrupted turn end");
    assert_eq!(events[0].hook, "Interrupt");
    assert_eq!(events[0].kind, "claude");
    assert_eq!(events[0].session_id.as_deref(), Some("conversation"));
    assert_eq!(events[0].state, Some(AgentState::Idle));
    let raw: AgentHook = serde_json::from_str(&events[0].raw).unwrap();
    assert_eq!(raw.hook_event_name(), "Interrupt");
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert!(replies(&messages, CLIENT).is_empty());
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
}

fn interrupted_recover() -> AgentRequest {
    AgentRequest::Recover {
        pane_id: PANE,
        expected_session_id: "conversation".into(),
        confirm_empty: true,
        interrupted: true,
    }
}

fn recover_after_quiet(screen: &mut Screen, request: AgentRequest) {
    screen.agent_control_at(
        request,
        crate::screen::agent_control::Reply::Client(CLIENT),
        Instant::now() + Duration::from_secs(4),
    );
}

pub(super) fn send_esc(screen: &mut Screen, messages: &CapturedClientMessages) {
    screen.agent_control(
        AgentRequest::SendKeys {
            pane_id: PANE,
            expected_session_id: None,
            keys: vec![KeyWithModifier::new(BareKey::Esc)],
        },
        ClientId::new(2),
    );
    assert_eq!(
        replies(messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Ok
    );
}

#[test]
fn interrupted_recovery_of_a_waiting_agent_requires_input_after_its_last_report() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    let mut permission = permission_wait("claude");
    permission.tool_mut().tool_name = (Some("Bash".into())).into();
    report_kind(&mut screen, "claude", permission);
    let state = screen
        .get_pane_info(PANE)
        .unwrap()
        .process
        .agent
        .unwrap()
        .state;
    assert_eq!(state, AgentState::Waiting);
    // A dialog nobody acted on is quiet, however long it waits.
    recover_after_quiet(&mut screen, interrupted_recover());
    let refused = replies(&messages, CLIENT);
    assert_eq!(refused[0].outcome, AgentOutcome::Rejected);
    assert!(refused[0].message.as_deref().unwrap().contains("Esc"));
    // A worker hook after the input shows the agent is still reporting.
    send_esc(&mut screen, &messages);
    let mut worker = hook("SubagentStop");
    worker.envelope.agent_id = (Some("worker".into())).into();
    report_kind(&mut screen, "claude", worker);
    recover_after_quiet(&mut screen, interrupted_recover());
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected,
        "a worker hook follows the input"
    );
    send_esc(&mut screen, &messages);
    recover_after_quiet(&mut screen, interrupted_recover());
    let recovered = replies(&messages, CLIENT);
    assert_eq!(recovered[0].outcome, AgentOutcome::Ok);
    assert_eq!(recovered[0].agents[0].agent.state, AgentState::Idle);
    assert!(recovered[0].agents[0].ready);
}

#[test]
fn recovery_rejections_name_the_check_that_failed() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    let message = |screen: &mut Screen, request| {
        screen.agent_control_with_clear(request, ClientId::new(3), &writes);
        let response = replies(&messages, ClientId::new(3)).remove(0);
        assert_eq!(response.outcome, AgentOutcome::Rejected);
        response.message.unwrap()
    };
    let unconfirmed = message(
        &mut screen,
        AgentRequest::Recover {
            pane_id: PANE,
            expected_session_id: "conversation".into(),
            confirm_empty: false,
            interrupted: true,
        },
    );
    assert!(unconfirmed.contains("--confirm-empty"), "{unconfirmed}");
    assert!(!unconfirmed.contains("--interrupted"), "{unconfirmed}");
    let in_flight = message(&mut screen, interrupted_recover());
    assert!(in_flight.contains("in flight"), "{in_flight}");
    let busy = message(&mut screen, recover());
    assert!(busy.contains("in flight"), "{busy}");
}

#[test]
fn collapsed_claude_pastes_acknowledge_the_prompt_they_wrap() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    let text = (1..=10)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    screen.agent_control_with_clear(
        AgentRequest::Prompt {
            preserve_draft: false,
            submission_id: None,
            pane_id: PANE,
            expected_session_id: None,
            prompt: text.clone(),
            wait: true,
            timeout_ms: 30_000,
            accept_steered: false,
        },
        CLIENT,
        &writes,
    );
    let lead_in = yinz_types::agent::control::PASTE_LEAD_IN;
    assert_eq!(
        finish_paste(&writes),
        format!("{lead_in} \x1b[200~{text}\x1b[201~").into_bytes(),
        "the lead-in is typed ahead of the paste"
    );
    let mut submit = hook("UserPromptSubmit");
    submit.prompt_mut().prompt = HookField::Set(format!(
        "{lead_in} \n\n<pasted_content id=\"8c9e\">\n{text}\n</pasted_content id=\"8c9e\">\n"
    ));
    report_kind(&mut screen, "claude", submit);
    report_kind(&mut screen, "claude", hook("Stop"));
    let replies = replies(&messages, CLIENT);
    assert_eq!(
        replies
            .iter()
            .map(|reply| reply.outcome)
            .collect::<Vec<_>>(),
        [AgentOutcome::Completed]
    );
    assert!(replies[0].acknowledged);
    assert!(replies[0].agents[0].ready);
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    assert_eq!(
        finish_paste(&writes),
        b"\x1b[200~review\x1b[201~",
        "a short prompt is pasted alone"
    );
}

#[test]
fn prompt_delivery_normalizes_only_claude_format_controls() {
    for kind in ["claude", "codex", "pi"] {
        for text in [
            "review \u{200b}text".into(),
            "review \u{202e}text".into(),
            "review \u{200b}\u{202e}👩\u{200d}💻 العربية".into(),
            "\u{200b}line one\nline two\u{202e}".into(),
            format!("\u{200b}{}\u{202e}", "long ".repeat(120)),
            format!("{}\u{200b}\u{202e}", "a".repeat(499)),
            "\u{200b}\u{202e} \t\n".into(),
        ] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            screen.agent_control_with_clear(
                AgentRequest::Prompt {
                    preserve_draft: false,
                    submission_id: None,
                    pane_id: PANE,
                    expected_session_id: None,
                    prompt: text.clone(),
                    wait: true,
                    timeout_ms: 30_000,
                    accept_steered: false,
                },
                CLIENT,
                &writes,
            );
            let delivered = if kind == "claude" {
                text.replace(['\u{200b}', '\u{202e}'], "")
            } else {
                text.clone()
            };
            if delivered.trim().is_empty() {
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Rejected);
                assert!(response.agents[0].ready);
                assert!(finish_paste(&writes).is_empty());
                continue;
            }
            let lead =
                kind == "claude" && (delivered.trim().contains('\n') || delivered.len() >= 500);
            let prefix = if lead {
                format!("{} ", yinz_types::agent::control::PASTE_LEAD_IN)
            } else {
                String::new()
            };
            assert_eq!(
                finish_paste(&writes),
                format!("{prefix}\x1b[200~{delivered}\x1b[201~").as_bytes()
            );
            let mut submit = hook("UserPromptSubmit");
            submit.prompt_mut().prompt = HookField::Set(if lead {
                format!("{prefix}<pasted_content id=\"1\">{delivered}</pasted_content id=\"1\">")
            } else {
                delivered
            });
            report_kind(&mut screen, kind, submit);
            report_kind(&mut screen, kind, hook("Stop"));
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Completed, "{kind}: {text}");
            assert!(response.acknowledged);
            assert!(response.agents[0].ready);
        }
    }
}

#[test]
fn commands_are_rejected_before_claiming_or_writing_input() {
    for kind in ["claude", "codex", "pi"] {
        for command in [
            "/probe",
            "/cost",
            " /probe\narguments",
            "/clear ",
            "\t/clear",
            " /préfixe ",
        ]
        .into_iter()
        .chain((kind == "claude").then_some("!printf BANG_OK"))
        .chain((kind == "claude").then_some("\u{200b} \u{202e}/probe"))
        .chain((kind == "claude").then_some("\u{200b}/clear"))
        .chain((kind == "claude").then_some("\u{202e}!printf hidden"))
        {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            screen.agent_control_with_clear(
                AgentRequest::Prompt {
                    preserve_draft: false,
                    submission_id: None,
                    pane_id: PANE,
                    expected_session_id: None,
                    prompt: command.into(),
                    wait: true,
                    timeout_ms: 30_000,
                    accept_steered: false,
                },
                CLIENT,
                &writes,
            );
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                AgentOutcome::Rejected,
                "{kind}: {command}"
            );
            assert!(response.message.unwrap().contains("send-keys"));
            assert!(response.agents[0].ready);
            assert!(finish_paste(&writes).is_empty());
        }
    }
}

#[test]
fn host_bridge_and_cli_share_readiness_identity_outcomes_and_recovery() {
    for bridge in [false, true] {
        for end in ["Stop", "StopFailure", "Interrupt", "timeout", "replacement"] {
            let (mut screen, messages, writes) = setup("codex");
            let (sender, receiver) = std::sync::mpsc::channel();
            let submit = |screen: &mut Screen, request| {
                if bridge {
                    screen.agent_control_with_clear_reply(
                        request,
                        crate::screen::agent_control::Reply::Host(sender.clone()),
                        &writes,
                    );
                } else {
                    screen.agent_control_with_clear(request, CLIENT, &writes);
                }
            };
            let answers = || {
                if bridge {
                    receiver.try_iter().collect::<Vec<_>>()
                } else {
                    replies(&messages, CLIENT)
                }
            };
            submit(&mut screen, prompt(true));
            assert_eq!(answers()[0].outcome, AgentOutcome::StatusUnavailable);
            report(&mut screen, hook("SessionStart"));
            submit(
                &mut screen,
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: Some("wrong".into()),
                },
            );
            assert_eq!(answers()[0].outcome, AgentOutcome::TargetChanged);
            submit(&mut screen, prompt(true));
            assert!(answers().is_empty(), "PTY writes are not acknowledgements");
            submit(&mut screen, unheld_prompt(true));
            assert_eq!(answers()[0].outcome, AgentOutcome::Rejected);
            finish_paste(&writes);
            if end == "timeout" {
                screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
                let result = answers().pop().unwrap();
                assert_eq!(result.outcome, AgentOutcome::TimedOut);
                assert!(!result.acknowledged);
                submit(&mut screen, prompt(true));
                assert_eq!(answers()[0].outcome, AgentOutcome::Rejected);
                report(&mut screen, hook("Stop"));
                submit(&mut screen, recover());
                let result = answers().pop().unwrap();
                assert_eq!(result.outcome, AgentOutcome::Ok);
                assert!(result.agents[0].ready);
            } else if end == "replacement" {
                let mut replacement = hook("SessionStart");
                replacement.envelope.session_id = Some("replacement".into());
                report(&mut screen, replacement);
                assert_eq!(answers()[0].outcome, AgentOutcome::TargetChanged);
            } else {
                report(&mut screen, hook("UserPromptSubmit"));
                assert!(
                    answers().is_empty(),
                    "wait observes this turn after acceptance"
                );
                report(&mut screen, hook(end));
                let result = answers().pop().unwrap();
                assert_eq!(
                    result.outcome,
                    match end {
                        "Stop" => AgentOutcome::Completed,
                        "StopFailure" => AgentOutcome::Failed,
                        _ => AgentOutcome::Interrupted,
                    }
                );
                assert!(result.acknowledged);
                assert_eq!(result.turn_id.as_deref(), Some("turn"));
            }
        }
    }
}

#[test]
fn verified_codex_bootstrap_readies_the_first_automatic_prompt() {
    let (mut screen, messages, writes) = setup("codex");
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let mut bootstrap = hook("SessionStart");
    bootstrap.codex_mut().hooks_ready = (Some(true)).into();
    report(&mut screen, bootstrap);
    let ready = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(ready.outcome, AgentOutcome::Ok);
    assert!(ready.agents[0].ready);
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    // Keep the provider's deferred first-turn SessionStart handling.
    report(&mut screen, hook("SessionStart"));
    report(&mut screen, hook("UserPromptSubmit"));
    assert!(replies(&messages, CLIENT).is_empty());
    report(&mut screen, hook("Stop"));
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.acknowledged);
}

#[test]
fn duplicate_bootstrap_cannot_overwrite_provider_state_or_an_acknowledged_prompt() {
    for waiting in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        report(&mut screen, hook("UserPromptSubmit"));
        if waiting {
            let mut permission = hook("PermissionRequest");
            permission.notification_mut().permission_mode = (Some("default".into())).into();
            report(&mut screen, permission);
            replies(&messages, CLIENT);
        }
        let parent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        assert_eq!(
            parent.state,
            if waiting {
                AgentState::Waiting
            } else {
                AgentState::Busy
            }
        );
        let (to_plugin, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let mut bootstrap = hook("SessionStart");
        bootstrap.codex_mut().hooks_ready = (Some(true)).into();
        report(&mut screen, bootstrap);
        assert_eq!(
            screen.get_pane_info(PANE).unwrap().process.agent.unwrap(),
            parent
        );
        assert!(replies(&messages, CLIENT).is_empty());
        assert!(plugins
            .try_iter()
            .all(|(instruction, _)| !matches!(instruction, PluginInstruction::Update(_))));
        if !waiting {
            report(&mut screen, hook("Stop"));
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                AgentOutcome::Completed
            );
        }
    }
}

#[test]
fn unverified_selection_cannot_inherit_lifecycle_readiness() {
    for replacement in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let mut bootstrap = hook("SessionStart");
        bootstrap.codex_mut().hooks_ready = (Some(false)).into();
        if replacement {
            bootstrap.envelope.session_id = Some("other".into());
        }
        report(&mut screen, bootstrap.clone());
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        let status = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(status.outcome, AgentOutcome::StatusUnavailable);
        assert!(!status.agents[0].ready);
        assert!(!status.agents[0].prompt_supported);
        assert_eq!(
            status.agents[0].agent.session_id.as_deref(),
            Some(bootstrap.session_id())
        );
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::StatusUnavailable
        );
        // Ordinary provider hooks can establish evidence after manual input.
        report(
            &mut screen,
            with_fields(
                &bootstrap,
                json!({
                    "_yinz_codex_hooks_ready": null,
                }),
            ),
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Ok
        );
    }
}

fn turn_hook(name: &str, turn: Option<&str>) -> AgentHook {
    with_fields(
        &(hook(name)),
        json!({
            "turn_id": turn.map(str::to_owned),
            "tool_name": name.contains("Tool").then_some("Bash"),
        }),
    )
}

fn pane_state(screen: &Screen) -> AgentState {
    screen
        .tab_containing_pane(PANE)
        .and_then(|tab| tab.pane_agent_info(PANE))
        .unwrap()
        .state
}

/// Codex finishes a cancelled tool call after its `Interrupt`, and that call's hooks carry the
/// ended turn's id. They must not make the idle agent busy with no way back but a second Esc.
#[test]
fn hooks_from_an_interrupted_codex_turn_leave_the_agent_idle() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    finish_paste(&writes);
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, turn_hook("UserPromptSubmit", Some("t1")));
    report(&mut screen, turn_hook("PreToolUse", Some("t1")));
    assert_eq!(pane_state(&screen), AgentState::Busy);
    send_esc(&mut screen, &messages);
    report(&mut screen, turn_hook("Interrupt", Some("t1")));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Interrupted
    );
    assert_eq!(pane_state(&screen), AgentState::Idle);
    for late in ["PostToolUse", "PostToolUseFailure", "PermissionRequest"] {
        report(&mut screen, turn_hook(late, Some("t1")));
        assert_eq!(pane_state(&screen), AgentState::Idle, "{late}");
    }
    screen.agent_control(recover(), CLIENT);
    let recovered = replies(&messages, CLIENT);
    assert_eq!(recovered[0].outcome, AgentOutcome::Ok);
    assert!(recovered[0].agents[0].ready);

    finish_paste(&writes);
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, turn_hook("UserPromptSubmit", Some("t2")));
    report(&mut screen, turn_hook("PostToolUse", Some("t2")));
    assert_eq!(pane_state(&screen), AgentState::Busy);
    report(&mut screen, turn_hook("Stop", Some("t2")));
    let done = replies(&messages, CLIENT);
    assert_eq!(done[0].outcome, AgentOutcome::Completed);
    assert!(done[0].agents[0].ready);
}

#[test]
fn interrupted_accepted_turn_reports_unresolved_until_recovery() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Interrupt"));
    let interrupted = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(interrupted.outcome, AgentOutcome::Interrupted);
    assert!(interrupted.acknowledged);
    assert_eq!(
        interrupted.agents[0].not_ready_reason,
        Some(NotReadyReason::UnresolvedTurn)
    );
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(41));
    for request in [
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        AgentRequest::List { project: None },
    ] {
        screen.agent_control_with_clear(request, CLIENT, &writes);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert!(!response.agents[0].ready);
        assert_eq!(
            response.agents[0].not_ready_reason,
            Some(NotReadyReason::UnresolvedTurn)
        );
    }
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(41));
    let timed_out = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(timed_out.outcome, AgentOutcome::TimedOut);
    assert_eq!(
        timed_out.agents[0].not_ready_reason,
        Some(NotReadyReason::UnresolvedTurn)
    );
    screen.agent_control(recover(), CLIENT);
    let recovered = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(recovered.outcome, AgentOutcome::Ok);
    assert!(recovered.agents[0].ready);
    assert_eq!(recovered.agents[0].not_ready_reason, None);
}

/// A blocking Stop hook continues the same turn, and a hook without a turn id cannot be
/// placed in one, so neither is dropped.
#[test]
fn work_after_a_stop_or_without_a_turn_id_still_reports_busy() {
    for (kind, turn) in [("codex", Some("t1")), ("claude", None)] {
        let (mut screen, _messages, _writes) = setup(kind);
        report_kind(&mut screen, kind, turn_hook("SessionStart", turn));
        report_kind(&mut screen, kind, turn_hook("UserPromptSubmit", turn));
        report_kind(&mut screen, kind, turn_hook("Stop", turn));
        assert_eq!(pane_state(&screen), AgentState::Idle);
        report_kind(&mut screen, kind, turn_hook("PreToolUse", turn));
        assert_eq!(pane_state(&screen), AgentState::Busy, "{kind} after Stop");
        report_kind(&mut screen, kind, turn_hook("Interrupt", turn));
        report_kind(&mut screen, kind, turn_hook("PostToolUse", turn));
        assert_eq!(
            pane_state(&screen),
            if turn.is_some() {
                AgentState::Idle
            } else {
                AgentState::Busy
            },
            "{kind} after Interrupt"
        );
    }
}

#[test]
fn claude_pastes_wait_for_settling_and_quiet_output_and_enter_only_once() {
    for text in [
        "review \u{200b}\u{202e}👩\u{200d}💻".into(),
        "review ".repeat(10000),
    ] {
        for manual in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            screen.agent_control_with_clear(
                AgentRequest::Prompt {
                    preserve_draft: false,
                    submission_id: None,
                    pane_id: PANE,
                    expected_session_id: None,
                    prompt: text.clone(),
                    wait: true,
                    timeout_ms: 30_000,
                    accept_steered: false,
                },
                CLIENT,
                &writes,
            );
            let written = finish_paste(&writes);
            let normalized = yinz_types::agent::control::claude_prompt_text(&text);
            assert!(written
                .windows(normalized.len())
                .any(|part| part == normalized.as_bytes()));
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            screen.refresh_agent_controls_at(now + Duration::from_millis(499));
            assert!(finish_paste(&writes).is_empty());
            screen
                .core
                .pane_output_activity
                .insert(PANE, now + Duration::from_millis(480));
            screen.refresh_agent_controls_at(now + Duration::from_millis(500));
            assert!(finish_paste(&writes).is_empty());
            if manual {
                screen.agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
                assert_eq!(finish_paste(&writes), b"x");
                replies(&messages, CLIENT);
            }
            screen.refresh_agent_controls_at(now + Duration::from_millis(579));
            assert!(finish_paste(&writes).is_empty());
            screen.refresh_agent_controls_at(now + Duration::from_millis(580));
            if manual {
                assert!(finish_paste(&writes).is_empty());
            } else {
                assert_eq!(finish_paste(&writes), b"\r");
                screen.refresh_agent_controls_at(now + Duration::from_secs(1));
                assert!(finish_paste(&writes).is_empty());
            }
        }
    }
}

#[test]
fn claude_blocking_stop_and_stale_confirmations_cannot_finish_a_prompt() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("claude", target);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let mut stop = hook("Stop");
        stop.claude_mut().turn_complete = None.into();
        stop.envelope.prompt_id = None.into();
        stop.message_mut().last_assistant_message = (Some("FIRST. BLOCKME".into())).into();
        // Replay an old installed reporter's Idle state.
        let mut old_idle = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        old_idle.state = AgentState::Idle;
        report_state(
            &mut screen,
            "claude",
            stop.clone(),
            AgentReportState::Set(old_idle),
        );
        assert!(replies(&messages, CLIENT).is_empty());
        let mut preserving = prompt(true);
        if let AgentRequest::Prompt { preserve_draft, .. } = &mut preserving {
            *preserve_draft = true;
        }
        screen.agent_control_with_clear(preserving, ClientId::new(2), &writes);
        let rejected = replies(&messages, ClientId::new(2)).pop().unwrap();
        assert_eq!(rejected.outcome, AgentOutcome::Rejected);
        assert!(!rejected.agents[0].ready);
        assert_eq!(rejected.agents[0].agent.state, AgentState::Busy);
        assert!(finish_paste(&writes).is_empty());
        report_kind(&mut screen, "claude", hook("PostToolUse"));
        let mut confirmation = hook("Stop");
        confirmation.envelope.prompt_id = (Some("old".into())).into();
        confirmation.message_mut().last_assistant_message = (Some("OLD".into())).into();
        report_kind(&mut screen, "claude", confirmation.clone());
        assert!(replies(&messages, CLIENT).is_empty());
        confirmation.envelope.prompt_id = (Some("prompt".into())).into();
        confirmation.message_mut().last_assistant_message = (Some("SECOND".into())).into();
        report_kind(&mut screen, "claude", confirmation.clone());
        let completed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert_eq!(completed.message.as_deref(), Some("SECOND"));
        assert!(completed.agents[0].ready);
        report_kind(&mut screen, "claude", confirmation);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(&mut screen, "claude", stop);
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        let mut next = hook("UserPromptSubmit");
        next.envelope.prompt_id = (Some("next".into())).into();
        report_kind(&mut screen, "claude", next);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(&mut screen, "claude", hook("Stop"));
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "old turn cannot finish next prompt"
        );
    }
}

#[test]
fn claude_interruption_confirmation_clears_busy_but_cannot_clear_a_newer_turn() {
    for target in pane_targets() {
        let (mut screen, _messages, _writes) = setup_on_target("claude", target);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        assert_eq!(pane_state(&screen), AgentState::Busy);

        // The transcript observer reports cancellation through the same confirmed Stop
        // path as a turn_duration boundary, preserving any assistant text collected.
        let interrupted = claude_stop("prompt", "Work so far.", false);
        report_kind(&mut screen, "claude", interrupted.clone());
        assert_eq!(pane_state(&screen), AgentState::Idle);

        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook("UserPromptSubmit")),
                json!({
                    "prompt_id": "next",
                }),
            ),
        );
        assert_eq!(pane_state(&screen), AgentState::Busy);
        report_kind(&mut screen, "claude", interrupted);
        assert_eq!(pane_state(&screen), AgentState::Busy);
        report_kind(
            &mut screen,
            "claude",
            claude_stop("next", "Next turn.", false),
        );
        assert_eq!(pane_state(&screen), AgentState::Idle);
    }
}

#[test]
fn claude_confirmation_failure_retains_the_uncertain_submission_claim() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    let mut unavailable = hook("Stop");
    unavailable.claude_mut().turn_complete = (Some(false)).into();
    report_kind(&mut screen, "claude", unavailable);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::StatusUnavailable);
    assert!(response.acknowledged);
    assert!(!response.agents[0].ready);
    // A second observer can supply valid late evidence after the first was unavailable.
    report_kind(&mut screen, "claude", hook("Stop"));
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "the caller already received unavailable"
    );
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
}

#[test]
fn readiness_reasons_follow_priority_in_status_list_and_prompt_rejections() {
    for (reason, rejection) in [
        (Some(NotReadyReason::PromptUnsupported), "lifecycle hooks"),
        (Some(NotReadyReason::NotIdle), "not idle"),
        (
            Some(NotReadyReason::PendingSubmission),
            "pending submission",
        ),
        (Some(NotReadyReason::UnconsumedInput), ""),
        (None, ""),
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        if matches!(
            reason,
            Some(
                NotReadyReason::PromptUnsupported
                    | NotReadyReason::NotIdle
                    | NotReadyReason::PendingSubmission
            )
        ) {
            screen.agent_control_with_clear(prompt(true), ClientId::new(2), &writes);
        }
        if matches!(
            reason,
            Some(NotReadyReason::PromptUnsupported | NotReadyReason::NotIdle)
        ) {
            report(&mut screen, hook("UserPromptSubmit"));
            report(&mut screen, hook("PermissionRequest"));
        }
        if reason.is_some() {
            screen.agent_write_for_test();
        }
        if reason == Some(NotReadyReason::PromptUnsupported) {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
        }
        for request in [
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            AgentRequest::List { project: None },
        ] {
            screen.agent_control_with_clear(request, CLIENT, &writes);
            let status = replies(&messages, CLIENT).pop().unwrap().agents.remove(0);
            assert_eq!(status.not_ready_reason, reason);
            assert_eq!(status.ready, reason.is_none());
        }
        if reason == Some(NotReadyReason::UnconsumedInput) {
            finish_paste(&writes);
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
            assert!(replies(&messages, CLIENT).is_empty());
        } else if reason.is_some() {
            screen.agent_control_with_clear(unheld_prompt(true), CLIENT, &writes);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.agents[0].not_ready_reason, reason);
            assert!(response.message.unwrap().contains(rejection));
        }
    }
}

#[test]
fn timeout_and_input_interruption_explain_acceptance_and_conditional_recovery() {
    for acknowledged in [false, true] {
        for interrupted in [false, true] {
            let (mut screen, messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            screen.refresh_agent_controls();
            if acknowledged {
                report(&mut screen, hook("UserPromptSubmit"));
            }
            if interrupted {
                screen.agent_write_for_test();
                screen.refresh_agent_controls();
            } else {
                screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
            }
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                if interrupted {
                    AgentOutcome::Interrupted
                } else {
                    AgentOutcome::TimedOut
                }
            );
            assert_eq!(response.acknowledged, acknowledged);
            assert_eq!(
                response.agents[0].not_ready_reason,
                match (acknowledged, interrupted) {
                    (true, true) => Some(NotReadyReason::UnconsumedInput),
                    (true, false) => None,
                    (false, _) => Some(NotReadyReason::PendingSubmission),
                }
            );
            let message = response.message.unwrap();
            assert_eq!(
                message.contains("acceptance is uncertain"),
                !acknowledged,
                "{message}"
            );
            if acknowledged && !interrupted {
                assert!(message.contains("completion was not observed"));
                assert_eq!(
                    message.matches("may still be running").count(),
                    1,
                    "{message}"
                );
            }
            let submission = response.submission_id.clone().unwrap();
            let retrieval = format!(
                "agent wait terminal_7 --submission {submission} --conversation conversation"
            );
            let retrievable = acknowledged || !interrupted;
            assert_eq!(message.contains(&retrieval), retrievable, "{message}");
            if !interrupted {
                assert!(message.starts_with("Run `yinz "), "{message}");
                assert!(message.contains("could overlap"), "{message}");
            }
            assert!(
                message.contains(if retrievable {
                    "Only if that wait cannot resolve the turn and the same live conversation has stopped"
                } else {
                    "Only if the same live conversation has stopped and unresolved input remains"
                }),
                "{message}"
            );
            assert!(message
                .contains("agent recover terminal_7 --conversation conversation --confirm-empty"));
        }
    }
}

#[test]
fn failed_turn_replies_once_releases_its_claim_and_preserves_newer_input() {
    for target in pane_targets() {
        for manual in [false, true] {
            let (mut screen, messages, writes) = setup_on_target("codex", target.clone());
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            screen.refresh_agent_controls();
            report(&mut screen, hook("UserPromptSubmit"));
            if manual {
                screen.agent_write_for_test();
            }
            let mut failure = hook("StopFailure");
            failure.message_mut().last_assistant_message =
                (Some("HTTP 400: unsupported model".into())).into();
            report(&mut screen, failure.clone());
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert!(response.acknowledged);
            assert_eq!(response.turn_id.as_deref(), Some("turn"));
            assert_eq!(
                response.outcome,
                if manual {
                    AgentOutcome::Interrupted
                } else {
                    AgentOutcome::Failed
                }
            );
            if !manual {
                let message = response.message.unwrap();
                assert!(message.contains("HTTP 400: unsupported model"));
                assert!(message.contains("accepted turn failed"));
                assert!(!message.contains("recover"));
                assert!(response.agents[0].ready);
                assert_eq!(response.agents[0].not_ready_reason, None);
            }
            report(&mut screen, failure);
            assert!(replies(&messages, CLIENT).is_empty());
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            let status = replies(&messages, CLIENT).pop().unwrap().agents.remove(0);
            assert_eq!(status.ready, !manual);
            assert_eq!(
                status.not_ready_reason,
                manual.then_some(NotReadyReason::UnconsumedInput)
            );
            finish_paste(&writes);
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert!(replies(&messages, CLIENT).is_empty());
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        }
    }
}

#[test]
fn lost_or_exited_targets_never_recommend_recovery() {
    for change in ["closed", "replaced", "exited", "session-ended"] {
        for acknowledged in [false, true] {
            let (mut screen, messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            screen.refresh_agent_controls();
            if acknowledged {
                report(&mut screen, hook("UserPromptSubmit"));
            }
            match change {
                "closed" => {
                    screen.close_pane_explicitly(PANE, None);
                },
                "replaced" => {
                    let mut start = hook("SessionStart");
                    start.envelope.session_id = Some("other".into());
                    report(&mut screen, start);
                },
                "exited" => {
                    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                    tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
                },
                _ => report(&mut screen, hook("SessionEnd")),
            }
            screen.refresh_agent_controls();
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert!(matches!(
                response.outcome,
                AgentOutcome::TargetClosed
                    | AgentOutcome::TargetChanged
                    | AgentOutcome::StatusUnavailable
            ));
            let message = response.message.unwrap_or_default();
            assert!(!message.contains("recover"), "{change}: {message}");
            assert!(!message.contains("clear"), "{change}: {message}");
        }
    }
}

pub(super) fn task_notification(prompt_id: &str, tasks: &[&str]) -> AgentHook {
    let prompt = tasks
        .iter()
        .map(|task| {
            format!(
                "<task-notification>\n<task-id>{task}</task-id>\n<status>completed</status>\n</task-notification>"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    with_fields(
        &(hook("UserPromptSubmit")),
        json!({
            "prompt_id": prompt_id,
            "prompt": prompt,
        }),
    )
}

/// A turn confirmation, with whether Claude's registry still showed background work.
pub(super) fn claude_stop(prompt_id: &str, message: &str, background: bool) -> AgentHook {
    with_fields(
        &(hook("Stop")),
        json!({
            "prompt_id": prompt_id,
            "last_assistant_message": message,
            "_yinz_claude_background": background,
        }),
    )
}

/// The background watch of `prompt_id`'s turn reporting Claude's registry idle.
pub(super) fn background_idle(prompt_id: &str) -> AgentHook {
    with_fields(
        &(hook(yinz_types::agent::CLAUDE_BACKGROUND_IDLE)),
        json!({
            "prompt_id": prompt_id,
            "_yinz_claude_background": false,
        }),
    )
}

/// Prompt Claude and confirm a turn, possibly leaving background work running.
pub(super) fn complete_with_background(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    background: bool,
) -> AgentResponse {
    report_kind(screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, writes);
    finish_paste(writes);
    report_kind(screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        screen,
        "claude",
        claude_stop("prompt", "Started.", background),
    );
    replies(messages, CLIENT).pop().unwrap()
}

#[test]
fn a_notification_after_adoption_can_confirm_its_completed_turn() {
    for target in pane_targets() {
        let (mut screen, _messages, _writes) = setup_on_target("claude", target);
        let HookOutcome::Reported(agent) = hook_outcome("claude", &hook("UserPromptSubmit")) else {
            panic!("the adopted pane has a reported agent");
        };
        // Adoption carries the visible record, but not the old server's lifecycle.
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
        assert!(!reported_lifecycle(&screen, "claude", "conversation"));

        report_kind(
            &mut screen,
            "claude",
            task_notification("notification", &["bash"]),
        );
        assert!(reported_lifecycle(&screen, "claude", "conversation"));
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_stop("notification", "Finished after restart.", false)),
                json!({
                    "_yinz_claude_turn_complete": null,
                }),
            ),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);

        report_kind(
            &mut screen,
            "claude",
            claude_stop("notification", "Finished after restart.", false),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        assert!(!screen.agent_status_for_test().background);
    }
}

#[test]
fn background_work_is_reported_and_an_idle_wait_returns_its_final_answer() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("claude", target);
        let completed = complete_with_background(&mut screen, &messages, &writes, true);
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert_eq!(completed.message.as_deref(), Some("Started."));
        assert!(completed.background);
        assert_eq!(completed.agents[0].agent.state, AgentState::Busy);
        assert!(
            !completed.agents[0].ready,
            "steering requires a visible empty composer"
        );
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        assert!(screen.agent_status_for_test().ready);
        assert!(completed.agents[0].background);

        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        // The registry still shows the agent working after the Bash notification turn.
        for (prompt_id, task, text, working) in [
            ("first", "bash", "BGDONE", true),
            ("second", "agent", "SUB=sub", false),
        ] {
            report_kind(&mut screen, "claude", task_notification(prompt_id, &[task]));
            let busy = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            assert_eq!(busy.state, AgentState::Busy);
            // Claude's own Stop is not the transcript confirmation.
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(claude_stop(prompt_id, text, working)),
                    json!({
                        "_yinz_claude_turn_complete": null,
                    }),
                ),
            );
            assert!(replies(&messages, CLIENT).is_empty());
            report_kind(&mut screen, "claude", claude_stop(prompt_id, text, working));
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                if working {
                    AgentState::Busy
                } else {
                    AgentState::Idle
                }
            );
        }
        let done = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(done.outcome, AgentOutcome::Ok);
        assert_eq!(done.message.as_deref(), Some("SUB=sub"));
        assert!(!done.background);
        assert!(done.agents[0].ready, "notification turns consume no input");
        assert!(!done.agents[0].background);

        // A duplicate hook for a confirmed notification turn is not a new turn.
        report_kind(
            &mut screen,
            "claude",
            task_notification("second", &["agent"]),
        );
        assert_eq!(
            screen
                .get_pane_info(PANE)
                .unwrap()
                .process
                .agent
                .unwrap()
                .state,
            AgentState::Idle
        );
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    }
}

#[test]
fn a_notification_can_start_before_the_previous_turn_is_confirmed() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "the prompt is not interrupted"
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "Started.", true),
    );
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert_eq!(completed.message.as_deref(), Some("Started."));
    assert_eq!(
        completed.agents[0].agent.state,
        AgentState::Busy,
        "the notification turn is still running"
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "BGDONE", false),
    );
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let done = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Ok);
    assert_eq!(done.message.as_deref(), Some("BGDONE"));
    assert!(done.agents[0].ready);
}

#[test]
fn a_notification_confirmed_before_its_launching_turn_keeps_the_newer_registry_status() {
    // Detached observers can confirm the later notification turn first.
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "BGDONE", false),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "Started.", true),
    );
    replies(&messages, CLIENT);
    let status = screen.agent_status_for_test();
    assert!(!status.background);
    assert!(!screen.agent_status_for_test().background);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let done = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Ok);
    assert_eq!(done.message.as_deref(), Some("BGDONE"));
}

#[test]
fn interrupted_recovery_ends_an_interrupted_notification_turn() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    send_esc(&mut screen, &messages);
    recover_after_quiet(&mut screen, interrupted_recover());
    let recovered = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(recovered.outcome, AgentOutcome::Ok);
    assert!(recovered.agents[0].ready);
    assert!(!screen.agent_status_for_test().background);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
}

#[test]
fn a_notification_never_consumes_a_typed_draft() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    screen.agent_write_for_test();
    // A person can type the same tags; the draft still advances the input revision.
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "BGDONE", false),
    );
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.background);
    assert!(!status.ready);
    assert_eq!(
        status.not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    // The draft is reported, but it does not hold the wait before a replacing prompt.
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let waited = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(waited.outcome, AgentOutcome::Ok);
    assert_eq!(
        waited.agents[0].not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
}

#[test]
fn an_unknown_notification_after_interrupted_recovery_leaves_the_agent_ready() {
    // Claude 2.1.286 backgrounds a Bash command on Esc instead of killing it.
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    send_esc(&mut screen, &messages);
    screen.refresh_agent_controls();
    replies(&messages, CLIENT);
    finish_paste(&writes);
    recover_after_quiet(&mut screen, interrupted_recover());
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["escaped"]),
    );
    assert!(!screen.agent_status_for_test().ready);
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "I'll wait.", false),
    );
    let status = screen.agent_status_for_test();
    assert!(status.ready);
    assert!(!status.background);
}

#[test]
fn background_tracking_ends_with_recovery_and_the_conversation() {
    for end in ["recover", "clear", "session_end"] {
        let (mut screen, messages, writes) = setup("claude");
        complete_with_background(&mut screen, &messages, &writes, true);
        match end {
            "recover" => {
                screen.agent_control(recover(), CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Rejected
                );
                send_esc(&mut screen, &messages);
                recover_after_quiet(&mut screen, interrupted_recover());
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            },
            "clear" => {
                screen.agent_control(clear_prompt(), CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Rejected
                );
                assert!(finish_paste(&writes).is_empty());
                report_kind(&mut screen, "claude", hook("SessionEnd"));
                report_kind(&mut screen, "claude", clear_start());
                replies(&messages, CLIENT);
            },
            _ => report_kind(&mut screen, "claude", hook("SessionEnd")),
        }
        if end != "session_end" {
            assert!(!screen.agent_status_for_test().background, "{end}");
            if end == "recover" {
                screen.agent_control(wait(AgentState::Idle), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            }
        }
    }
}

#[test]
fn an_idle_wait_times_out_while_background_work_runs() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
    let timed_out = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(timed_out.outcome, AgentOutcome::TimedOut);
    assert_eq!(timed_out.agents[0].agent.state, AgentState::Busy);
    assert!(timed_out.agents[0].background);
}

#[test]
fn registry_idle_ends_only_the_background_work_of_its_own_turn() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("claude", target);
        complete_with_background(&mut screen, &messages, &writes, true);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        // Another turn's watch, a worker, or a replayed archive cannot end it.
        for stale in [
            background_idle("older"),
            with_fields(
                &(background_idle("prompt")),
                json!({
                    "agent_id": "worker",
                }),
            ),
            with_fields(
                &(background_idle("prompt")),
                json!({
                    "archive_only": true,
                }),
            ),
            with_fields(
                &(background_idle("prompt")),
                json!({
                    "session_id": "other",
                }),
            ),
        ] {
            report_kind(&mut screen, "claude", stale);
            assert!(replies(&messages, CLIENT).is_empty());
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        }
        report_kind(&mut screen, "claude", background_idle("prompt"));
        let done = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(done.outcome, AgentOutcome::Ok);
        assert_eq!(done.message.as_deref(), Some("Started."));
        assert!(!done.agents[0].background);
        assert_eq!(done.agents[0].agent.state, AgentState::Idle);
        // A repeated report changes nothing.
        report_kind(&mut screen, "claude", background_idle("prompt"));
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

#[test]
fn a_newer_turn_confirmation_replaces_older_background_status() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt_id": "next",
            }),
        ),
    );
    // The older watch reporting idle cannot hide work the newer turn left running.
    report_kind(&mut screen, "claude", claude_stop("next", "NEXT", true));
    report_kind(&mut screen, "claude", background_idle("prompt"));
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Busy);
    assert!(status.background);
    // An older turn's late confirmation cannot restore its own background status either.
    report_kind(&mut screen, "claude", background_idle("next"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "Started.", true),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    // A confirmation without registry evidence degrades to hook-derived state.
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt_id": "third",
            }),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_stop("third", "THIRD", false)),
            json!({
                "_yinz_claude_background": null,
            }),
        ),
    );
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.background);
    replies(&messages, CLIENT);
}

#[test]
fn an_idle_wait_returns_the_last_completed_turn_and_a_new_prompt_clears_it() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, false);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].message.as_deref(),
        Some("Started.")
    );
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt_id": "next",
            }),
        ),
    );
    replies(&messages, CLIENT);
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    report_kind(&mut screen, "claude", claude_stop("next", "NEXT", false));
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].message.as_deref(),
        Some("NEXT")
    );
}

#[test]
fn a_failed_notification_confirmation_ends_only_that_turn() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_stop("notification", "", false)),
            json!({
                "_yinz_claude_turn_complete": false,
            }),
        ),
    );
    // An observer timeout cannot certify that background processing finished.
    let status = screen.agent_status_for_test();
    assert!(status.background);
    assert_eq!(status.agent.state, AgentState::Busy);
    assert!(screen.agent_status_for_test().background);
    send_esc(&mut screen, &messages);
    recover_after_quiet(&mut screen, interrupted_recover());
    let recovered = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(recovered.outcome, AgentOutcome::Ok);
    assert!(recovered.agents[0].ready);
}

pub(super) fn muse_bootstrap(ready: bool) -> AgentHook {
    with_fields(
        &(hook("SessionStart")),
        json!({
            "session_id": "",
            "_yinz_muse_hooks_ready": ready,
        }),
    )
}

#[test]
fn agy_bootstrap_requires_wired_hooks_and_composer_then_binds_the_first_submit() {
    let (mut screen, messages, writes) = setup("agy");
    let bootstrap = |ready| {
        with_fields(
            &hook("SessionStart"),
            json!({
                "session_id": "",
                "_yinz_agy_hooks_ready": ready,
            }),
        )
    };
    let composer = muse_composer_frame("").replace("❯ ", "> Auto mode: edits & ...");
    muse_output(&mut screen, &composer);
    report_kind(&mut screen, "agy", bootstrap(false));
    assert!(!screen.agent_status_for_test().status_available);
    muse_output(
        &mut screen,
        &muse_composer_frame("").replace("❯ ", "> saved draft"),
    );
    report_kind(&mut screen, "agy", bootstrap(true));
    assert!(!screen.agent_status_for_test().ready);
    // A prompt can replace a visible draft, but must wait through a setup dialog.
    muse_output(&mut screen, "\x1b[2J\x1b[HTrust this workspace?");
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    muse_output(&mut screen, &composer);
    let ready = replies(&messages, CLIENT).pop().unwrap();
    assert!(ready.agents[0].ready);
    assert!(ready.agents[0].agent.session_id.is_none());
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    report_kind(&mut screen, "agy", bootstrap(true));
    report_kind(
        &mut screen,
        "agy",
        with_fields(&bootstrap(true), json!({"session_id": "conversation"})),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "agy", hook("Stop"));
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.acknowledged);
    assert_eq!(
        completed.agents[0].agent.session_id.as_deref(),
        Some("conversation")
    );
}

/// Muse speaks no session id until its first turn begins, so the launcher's verified
/// startup announcement plus the empty composer readies the pane unpinned; the first submit binds it. The
/// provider's deferred SessionStart is that same turn arriving, not a replacement.
#[test]
fn verified_muse_bootstrap_readies_an_unpinned_first_prompt() {
    let (mut screen, messages, writes) = setup("muse");
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    muse_output(&mut screen, &muse_composer_frame(""));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    let ready = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(ready.outcome, AgentOutcome::Ok);
    assert!(ready.agents[0].ready);
    assert_eq!(ready.agents[0].not_ready_reason, None);
    assert!(ready.agents[0].status_available);
    assert!(ready.agents[0].prompt_supported);
    assert!(ready.agents[0].agent.session_id.is_none());
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    report_kind(&mut screen, "muse", hook("SessionStart"));
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "the deferred start must not end the submission that caused it"
    );
    report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "muse", hook("Stop"));
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.acknowledged);
    assert_eq!(completed.turn_id.as_deref(), Some("turn"));
    assert_eq!(
        completed.agents[0].agent.session_id.as_deref(),
        Some("conversation")
    );
    // The pane stays pinned afterwards: the next prompt observes its own turn.
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
    report_kind(&mut screen, "muse", hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn muse_first_prompt_replaces_a_visible_draft() {
    let (mut screen, messages, writes) = setup("muse");
    muse_output(&mut screen, &muse_composer_frame("unfinished draft"));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    assert!(!screen.agent_status_for_test().ready);
    screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Submitted
    );
}

#[test]
fn muse_bootstrap_without_verification_proves_nothing() {
    // An unmarked start with no session - however it arrived - claims no lifecycle.
    let (mut screen, messages, writes) = setup("muse");
    muse_output(&mut screen, &muse_composer_frame(""));
    report_kind(
        &mut screen,
        "muse",
        with_fields(
            &(hook("SessionStart")),
            json!({
                "session_id": "",
            }),
        ),
    );
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(status.outcome, AgentOutcome::StatusUnavailable);
    assert!(!status.agents[0].ready);
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::StatusUnavailable
    );
    // A failed verification actively clears the bootstrap it replaces.
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    report_kind(&mut screen, "muse", muse_bootstrap(false));
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(status.outcome, AgentOutcome::StatusUnavailable);
    assert!(!status.agents[0].prompt_supported);
}

#[test]
fn muse_startup_keys_require_later_evidence_before_another_prompt() {
    for (keys, bytes) in [
        (vec![BareKey::Char('x')], b"x".as_slice()),
        (vec![BareKey::Down, BareKey::Enter], b"\x1b[B\r".as_slice()),
    ] {
        for manual_draft in [false, true] {
            let (mut screen, messages, writes) = setup("muse");
            report_kind(&mut screen, "muse", muse_bootstrap(true));
            screen.agent_control(send_keys(keys.clone()), CLIENT);
            let sent = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(sent.outcome, AgentOutcome::Ok);
            assert!(!sent.agents[0].ready);
            assert_eq!(finish_paste(&writes), bytes);
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                AgentOutcome::Rejected
            );
            assert!(writes.try_recv().is_err());

            // Repeating the launcher verification cannot consume subsequent keys.
            report_kind(&mut screen, "muse", muse_bootstrap(true));
            let status = AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            };
            screen.agent_control(status.clone(), CLIENT);
            assert!(!replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
            if manual_draft {
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .write_to_active_terminal(&None, b"draft".to_vec(), false, CLIENT, None)
                    .unwrap();
                assert_eq!(finish_paste(&writes), b"draft");
            }
            // A repeated announcement cannot consume newer manual input either.
            report_kind(&mut screen, "muse", muse_bootstrap(true));
            muse_output(&mut screen, &muse_composer_frame(""));
            screen.agent_control(status, CLIENT);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().agents[0].ready,
                !manual_draft
            );
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert!(replies(&messages, CLIENT).is_empty());
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        }
    }
}

/// Sent text breaks provisional readiness, and recovery restores it: an
/// empty pin matches a pane that reports no session, and fails closed on one
/// that does.
#[test]
fn unpinned_muse_recovery_restores_readiness_after_a_cleared_draft() {
    let recover_as = |conversation: &str, confirm_empty: bool| AgentRequest::Recover {
        pane_id: PANE,
        expected_session_id: conversation.into(),
        confirm_empty,
        interrupted: false,
    };
    let (mut screen, messages, _writes) = setup("muse");
    muse_output(&mut screen, &muse_composer_frame(""));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    screen.agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
    assert!(!replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert!(!replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
    screen.agent_control(recover_as("", false), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Rejected
    );
    screen.agent_control(send_keys(vec![BareKey::Backspace]), CLIENT);
    assert!(!replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
    screen.agent_control(recover_as("", true), CLIENT);
    let recovered = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(recovered.outcome, AgentOutcome::Ok);
    assert!(recovered.agents[0].ready);
    // Once the first turn binds, the empty pin no longer matches.
    report_kind(&mut screen, "muse", hook("SessionStart"));
    screen.agent_control(recover_as("", true), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Rejected
    );
    screen.agent_control(recover_as("conversation", true), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
}

#[test]
fn muse_bootstrap_cannot_overwrite_provider_state() {
    let (mut screen, messages, writes) = setup("muse");
    report_kind(&mut screen, "muse", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
    let parent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    assert_eq!(parent.state, AgentState::Busy);
    let (to_plugin, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    assert_eq!(
        screen.get_pane_info(PANE).unwrap().process.agent.unwrap(),
        parent
    );
    assert!(replies(&messages, CLIENT).is_empty());
    assert!(plugins
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, PluginInstruction::Update(_))));
    report_kind(&mut screen, "muse", hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
}

// Terminal sequences match Muse 1.4.2: full-width rules, prompt at column 1,
// and cursor at column 3 (or after pasted text). The fixture pane is 80 columns.
pub(super) fn muse_composer_frame(text: &str) -> String {
    let rule = "─".repeat(80);
    format!(
        "\x1b[?25l\x1b[2J\x1b[H{rule}\r\n❯ {text}\r\n{rule}\x1b[2;{}H\x1b[?25h",
        3 + text.chars().count()
    )
}

pub(super) fn muse_output(screen: &mut Screen, bytes: &str) {
    screen
        .handle_pty_bytes(
            TerminalId::new(7),
            bytes.as_bytes().to_vec(),
            &mut Default::default(),
        )
        .unwrap();
    screen.refresh_agent_controls();
}

#[test]
fn muse_bootstrap_requires_a_live_empty_composer_on_every_target() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("muse", target);
        report_kind(&mut screen, "muse", muse_bootstrap(true));
        for frame in [
            "".to_owned(),
            "\x1b[?2004h\x1b[2J\x1b[HDo you trust this workspace?\r\n❯ Yes\r\n  No".to_owned(),
            format!("{}\x1b[?25l", muse_composer_frame("")),
            format!("{}\x1b[2;1H", muse_composer_frame("")),
            format!("{}\x1b[3;1H", muse_composer_frame("")),
            format!("{}\x1b[3;1H\x1b[2K\x1b[2;3H", muse_composer_frame("")),
            format!("{}\x1b[1;1H\x1b[2K\x1b[2;3H", muse_composer_frame("")),
            format!("{}\x1b[4;1Hdialog", muse_composer_frame("")),
        ] {
            muse_output(&mut screen, &frame);
            screen.agent_control(
                AgentRequest::Status {
                    pane_id: PANE,
                    expected_session_id: None,
                },
                CLIENT,
            );
            let status = replies(&messages, CLIENT).pop().unwrap();
            assert!(status.agents[0].status_available);
            assert!(!status.agents[0].ready, "{frame:?}");
            assert_eq!(
                status.agents[0].not_ready_reason,
                Some(NotReadyReason::UnconsumedInput)
            );
            screen.agent_control(AgentRequest::List { project: None }, CLIENT);
            assert!(!replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                AgentOutcome::Rejected
            );
            assert!(finish_paste(&writes).is_empty());
        }
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        muse_output(&mut screen, &muse_composer_frame(""));
        assert!(replies(&messages, CLIENT).pop().unwrap().agents[0].ready);
        // Scrolling shows historical content, even if it contains a composer.
        muse_output(
            &mut screen,
            &format!("{}{}", "\r\n".repeat(40), muse_composer_frame("")),
        );
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .scroll_terminal_up(TerminalId::new(7))
            .unwrap();
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Rejected
        );
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn muse_first_enter_requires_the_composer_to_keep_focus() {
    for target in pane_targets() {
        for dialog in [false, true] {
            let (mut screen, messages, writes) = setup_on_target("muse", target.clone());
            report_kind(&mut screen, "muse", muse_bootstrap(true));
            muse_output(&mut screen, &muse_composer_frame(""));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            muse_output(
                &mut screen,
                &if dialog {
                    "\x1b[2J\x1b[HDo you trust this workspace?\r\n❯ Yes".to_owned()
                } else {
                    muse_composer_frame("review")
                },
            );
            screen.refresh_agent_controls_at(now + Duration::from_millis(101));
            if dialog {
                assert!(finish_paste(&writes).is_empty());
                assert_eq!(
                    replies(&messages, CLIENT).pop().unwrap().outcome,
                    AgentOutcome::Interrupted
                );
                muse_output(&mut screen, &muse_composer_frame(""));
                screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
                assert_eq!(
                    replies(&messages, CLIENT).pop().unwrap().outcome,
                    AgentOutcome::Rejected
                );
                assert!(finish_paste(&writes).is_empty());
            } else {
                assert_eq!(finish_paste(&writes), b"\r");
                report_kind(&mut screen, "muse", hook("SessionStart"));
                report_kind(&mut screen, "muse", hook("UserPromptSubmit"));
                report_kind(&mut screen, "muse", hook("Stop"));
                let completed = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(completed.outcome, AgentOutcome::Completed);
                assert!(completed.acknowledged);
            }
        }
    }
}

#[test]
fn agy_permission_release_allows_waiting_for_the_same_submission() {
    let (mut screen, messages, writes) = setup("agy");
    report_kind(&mut screen, "agy", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("work", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    let status_hook =
        |name: &str| flat_hook(json!({"hook_event_name": name, "session_id": "conversation"}));
    report_kind(&mut screen, "agy", status_hook("PermissionRequest"));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::NeedsInput
    );

    // The user approved in the pane, and the tool is still waiting for the controller.
    report_kind(&mut screen, "agy", status_hook("ElicitationResult"));
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    screen.agent_control(wait_submission("work"), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "agy", hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn agy_blocking_stop_and_continuation_cannot_finish_a_prompt() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("agy", target);
        report_kind(&mut screen, "agy", hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
        let mut stop = hook("Stop");
        stop.agy_mut().turn_complete = None.into();
        stop.envelope.prompt_id = None.into();
        stop.message_mut().last_assistant_message = (Some("FIRST. BLOCKME".into())).into();
        // Replay an old installed reporter's Idle state.
        let mut old_idle = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        old_idle.state = AgentState::Idle;
        report_state(
            &mut screen,
            "agy",
            stop.clone(),
            AgentReportState::Set(old_idle),
        );
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(pane_state(&screen), AgentState::Busy);
        report_kind(&mut screen, "agy", hook("PreInvocation"));
        report_kind(&mut screen, "agy", hook("PostToolUse"));
        let mut confirmation = hook("Stop");
        confirmation.envelope.prompt_id = (Some("old".into())).into();
        confirmation.message_mut().last_assistant_message = (Some("OLD".into())).into();
        report_kind(&mut screen, "agy", confirmation.clone());
        assert!(replies(&messages, CLIENT).is_empty());
        confirmation.envelope.prompt_id = (Some("prompt".into())).into();
        confirmation.message_mut().last_assistant_message = (Some("SECOND".into())).into();
        report_kind(&mut screen, "agy", confirmation.clone());
        let completed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert_eq!(completed.message.as_deref(), Some("SECOND"));
        assert!(completed.agents[0].ready);
        report_kind(&mut screen, "agy", confirmation);
        report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
        report_kind(&mut screen, "agy", stop);
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        let mut next = hook("UserPromptSubmit");
        next.envelope.prompt_id = (Some("next".into())).into();
        report_kind(&mut screen, "agy", next);
        report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
        report_kind(&mut screen, "agy", hook("Stop"));
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "old turn cannot finish next prompt"
        );
    }
}

#[test]
fn agy_confirmation_failure_retains_the_uncertain_submission_claim() {
    let (mut screen, messages, writes) = setup("agy");
    report_kind(&mut screen, "agy", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    let mut unavailable = hook("Stop");
    unavailable.agy_mut().turn_complete = (Some(false)).into();
    report_kind(&mut screen, "agy", unavailable);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::StatusUnavailable);
    assert!(response.acknowledged);
    // A second observer can supply valid late evidence after the first was unavailable.
    report_kind(&mut screen, "agy", hook("Stop"));
    assert!(
        replies(&messages, CLIENT).is_empty(),
        "the caller already received unavailable"
    );
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert!(replies(&messages, CLIENT)[0].agents[0].ready);
}

#[test]
fn agy_subsequent_prompt_is_admitted_and_acknowledged() {
    let (mut screen, messages, writes) = setup("agy");
    report_kind(&mut screen, "agy", hook("SessionStart"));

    // Turn 1
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    let mut submit1 = hook("UserPromptSubmit");
    submit1.envelope.prompt_id = (Some("conv:1".into())).into();
    report_kind(&mut screen, "agy", submit1);

    let mut stop1 = hook("Stop");
    stop1.envelope.prompt_id = (Some("conv:1".into())).into();
    stop1.agy_mut().turn_complete = (Some(true)).into();
    stop1.message_mut().last_assistant_message = (Some("turn 1 complete".into())).into();
    report_kind(&mut screen, "agy", stop1);

    let reply1 = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply1.outcome, AgentOutcome::Completed);
    assert_eq!(reply1.message.as_deref(), Some("turn 1 complete"));
    assert!(reply1.agents[0].ready);

    // Turn 2: A different prompt ID in the same conversation must not be filtered out
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    let mut submit2 = hook("UserPromptSubmit");
    submit2.envelope.prompt_id = (Some("conv:2".into())).into();
    report_kind(&mut screen, "agy", submit2);

    let mut stop2 = hook("Stop");
    stop2.envelope.prompt_id = (Some("conv:2".into())).into();
    stop2.agy_mut().turn_complete = (Some(true)).into();
    stop2.message_mut().last_assistant_message = (Some("turn 2 complete".into())).into();
    report_kind(&mut screen, "agy", stop2);

    let reply2 = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply2.outcome, AgentOutcome::Completed);
    assert_eq!(reply2.message.as_deref(), Some("turn 2 complete"));
    assert!(reply2.agents[0].ready);
}

#[test]
fn agy_switched_conversation_is_admitted_and_acknowledged() {
    let (mut screen, messages, _writes) = setup("agy");

    // Turn 1 on conv-1
    let mut submit1 = hook("UserPromptSubmit");
    submit1.envelope.session_id = Some("conv-1".into());
    submit1.envelope.prompt_id = (Some("conv-1:1".into())).into();
    report_kind(&mut screen, "agy", submit1);

    let mut stop1 = hook("Stop");
    stop1.envelope.session_id = Some("conv-1".into());
    stop1.envelope.prompt_id = (Some("conv-1:1".into())).into();
    stop1.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", stop1.clone());

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status1 = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status1.agent.session_id.as_deref(), Some("conv-1"));
    assert_eq!(status1.agent.state, AgentState::Idle);

    // Conversation switches to conv-2: new prompt establishes identity
    // (previously discarded by the conversation check in ignore_agy_confirmation)
    let mut submit2 = hook("UserPromptSubmit");
    submit2.envelope.session_id = Some("conv-2".into());
    submit2.envelope.prompt_id = (Some("conv-2:1".into())).into();
    report_kind(&mut screen, "agy", submit2);

    let mut stop2 = hook("Stop");
    stop2.envelope.session_id = Some("conv-2".into());
    stop2.envelope.prompt_id = (Some("conv-2:1".into())).into();
    stop2.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", stop2);

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status2 = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status2.agent.session_id.as_deref(), Some("conv-2"));
    assert_eq!(status2.agent.state, AgentState::Idle);

    // Stale confirmation from old conv-1 is filtered out and ignored
    report_kind(&mut screen, "agy", stop1);
    assert_eq!(
        screen.agent_status_for_test().agent.session_id.as_deref(),
        Some("conv-2")
    );

    // Normal subsequent submission on conv-2 is admitted and acknowledged
    let mut submit3 = hook("UserPromptSubmit");
    submit3.envelope.session_id = Some("conv-2".into());
    submit3.envelope.prompt_id = (Some("conv-2:2".into())).into();
    report_kind(&mut screen, "agy", submit3);

    let mut stop3 = hook("Stop");
    stop3.envelope.session_id = Some("conv-2".into());
    stop3.envelope.prompt_id = (Some("conv-2:2".into())).into();
    stop3.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", stop3);

    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status3 = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .agents
        .pop()
        .unwrap();
    assert_eq!(status3.agent.session_id.as_deref(), Some("conv-2"));
    assert_eq!(status3.agent.state, AgentState::Idle);
}

#[test]
fn agy_confirmations_require_nonempty_matching_identities() {
    let (mut screen, messages, _writes) = setup("agy");
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    for (conversation, prompt) in [
        ("", Some("prompt")),
        ("conversation", None),
        ("conversation", Some("")),
        ("other", Some("prompt")),
        ("conversation", Some("stale")),
    ] {
        let mut confirmation = hook("Stop");
        confirmation.envelope.session_id = Some(conversation.into());
        confirmation.envelope.prompt_id = (prompt.map(str::to_owned)).into();
        report_kind(&mut screen, "agy", confirmation);
    }
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "agy", hook("Stop"));
    let done = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Ok);
    assert!(done.agents[0].ready);
}

#[test]
fn cli_pi_new_restores_readiness() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("pi", target);
        report_kind(&mut screen, "pi", hook("SessionStart"));
        screen.agent_control_with_clear(
            AgentRequest::Prompt {
                preserve_draft: false,
                submission_id: None,
                pane_id: PANE,
                expected_session_id: None,
                prompt: "/new".into(),
                wait: true,
                timeout_ms: 30_000,
                accept_steered: false,
            },
            CLIENT,
            &writes,
        );
        // Typed alone: an empty paste after it would discard it in Codex's paste-burst handling.
        assert_eq!(finish_paste(&writes), b"/new");
        let now = Instant::now();
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(501));
        assert_eq!(finish_paste(&writes), b"\r");
        // The bridge reports a replaced thread as an end and a clear start.
        report_kind(&mut screen, "pi", hook("SessionEnd"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::TargetChanged
        );
        // A wait issued before the new conversation starts waits for it.
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(&mut screen, "pi", with_fields(&(clear_start()), json!({})));
        let waited = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(waited.outcome, AgentOutcome::Ok);
        assert_eq!(
            waited.agents[0].agent.session_id.as_deref(),
            Some("cleared-conversation")
        );
        assert!(waited.agents[0].ready);
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        finish_paste(&writes);
        for name in ["UserPromptSubmit", "Stop"] {
            report_kind(
                &mut screen,
                "pi",
                with_fields(
                    &(hook(name)),
                    json!({
                        "session_id": "cleared-conversation",
                    }),
                ),
            );
        }
        let completed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed);
        assert!(completed.agents[0].ready);
    }
}

#[test]
fn pi_normalized_prompt_completes_and_allows_another_prompt() {
    let (mut screen, messages, writes) = setup("pi");
    report_kind(&mut screen, "pi", hook("SessionStart"));
    for (text, received) in [
        (
            "review\tthese\t\tfiles\nthen\treport",
            "review    these        files\nthen    report",
        ),
        ("\u{feff}review", "review"),
        (
            " \u{feff}\treview\tthese files\u{feff}\n",
            "review    these files",
        ),
        ("another prompt", "another prompt"),
    ] {
        screen.agent_control_with_clear(
            AgentRequest::Prompt {
                preserve_draft: false,
                submission_id: None,
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                prompt: text.into(),
                wait: true,
                timeout_ms: 30_000,
                accept_steered: false,
            },
            CLIENT,
            &writes,
        );
        assert_eq!(
            finish_paste(&writes),
            format!("\x1b[200~{text}\x1b[201~").as_bytes()
        );
        let now = Instant::now();
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(100));
        assert_eq!(finish_paste(&writes), b"\r");
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook("UserPromptSubmit")),
                json!({
                    "prompt": received,
                }),
            ),
        );
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(&mut screen, "pi", hook("Stop"));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Completed);
        assert!(result.acknowledged);
        assert!(result.agents[0].ready);
    }
}

#[test]
fn pi_rejects_commands_and_empty_text_after_trimming() {
    let (mut screen, messages, writes) = setup("pi");
    writes.try_iter().for_each(drop);
    report_kind(&mut screen, "pi", hook("SessionStart"));
    for text in [
        "\u{feff}!command",
        "\u{feff}/reload",
        "\u{feff}/new",
        "/new\u{feff}",
        "\u{feff}",
        " \u{feff}\t\u{feff}\n",
    ] {
        screen.agent_control_with_clear(
            AgentRequest::Prompt {
                preserve_draft: false,
                submission_id: None,
                pane_id: PANE,
                expected_session_id: None,
                prompt: text.into(),
                wait: false,
                timeout_ms: 30_000,
                accept_steered: false,
            },
            CLIENT,
            &writes,
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Rejected, "{text:?}");
        assert!(result.agents[0].ready);
        assert!(writes.try_iter().next().is_none());
    }
}

#[test]
fn pi_early_startup_dialog_consumes_only_its_answer() {
    for draft in [false, true] {
        let (mut screen, messages, writes) = setup("pi");
        if draft {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .write_to_active_terminal(&None, b"manual draft".to_vec(), false, CLIENT, None)
                .unwrap();
            writes.try_iter().for_each(drop);
        }
        // The extension announces startup before a dialog in an earlier startup handler.
        for name in ["SessionStart", "Elicitation"] {
            report_kind(
                &mut screen,
                "pi",
                with_fields(
                    &(hook(name)),
                    json!({
                        "turn_id": null,
                    }),
                ),
            );
        }
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::NeedsInput
        );
        for key in [BareKey::Down, BareKey::Enter] {
            screen.agent_control(send_keys(vec![key]), CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        }
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook("ElicitationResult")),
                json!({
                    "source": "idle",
                    "turn_id": null,
                }),
            ),
        );
        // Pi now reaches Yinz's actual startup handler.
        report_kind(&mut screen, "pi", hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        assert!(replies(&messages, CLIENT).is_empty());
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    }
}

#[test]
fn pi_dialog_before_submit_keeps_claim_and_consumes_only_its_answer() {
    for wait_for_completion in [false, true] {
        let (mut screen, messages, writes) = setup("pi");
        report_kind(&mut screen, "pi", hook("SessionStart"));
        screen.agent_control_with_clear(prompt(wait_for_completion), CLIENT, &writes);
        finish_paste(&writes);
        let now = Instant::now();
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(100));
        assert_eq!(finish_paste(&writes), b"\r");
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook("Elicitation")),
                json!({
                    "turn_id": null,
                }),
            ),
        );
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::NeedsInput);
        assert!(!result.acknowledged);
        assert_eq!(result.turn_id, None);
        assert!(!result.agents[0].ready);
        for key in [BareKey::Down, BareKey::Enter] {
            screen.agent_control(send_keys(vec![key]), ClientId::new(2));
            assert_eq!(
                replies(&messages, ClientId::new(2))[0].outcome,
                AgentOutcome::Ok
            );
        }
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook("ElicitationResult")),
                json!({
                    "turn_id": null,
                    "source": "idle",
                }),
            ),
        );
        // The idle dialog result cannot release the pending submission.
        screen.agent_control_with_clear(prompt(false), ClientId::new(2), &writes);
        let blocked = replies(&messages, ClientId::new(2)).pop().unwrap();
        assert_eq!(blocked.outcome, AgentOutcome::Rejected);
        assert_eq!(
            blocked.agents[0].not_ready_reason,
            Some(NotReadyReason::PendingSubmission)
        );
        report_kind(&mut screen, "pi", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook("Stop")),
                json!({
                    "turn_id": "stale",
                }),
            ),
        );
        report_kind(&mut screen, "pi", hook("Stop"));
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "the original caller was already answered"
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        let ready = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(ready.outcome, AgentOutcome::Ok);
        assert!(ready.agents[0].ready);
    }
}

#[test]
fn pi_unverified_dialog_keys_cannot_acquire_prompt_correlation() {
    for case in [
        "stale-turn",
        "empty-turn",
        "conversation",
        "kind",
        "pane",
        "nonhuman",
        "manual-before",
        "manual-after",
        "delivering",
        "stale-after-dialog",
    ] {
        let (mut screen, messages, writes) = setup("pi");
        report_kind(&mut screen, "pi", hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        if case != "delivering" {
            finish_paste(&writes);
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            screen.refresh_agent_controls_at(now + Duration::from_millis(100));
            assert_eq!(finish_paste(&writes), b"\r");
        }
        if case == "manual-before" {
            screen.agent_write_for_test();
        }
        let mut dialog = with_fields(
            &(hook("Elicitation")),
            json!({
                "turn_id": null,
            }),
        );
        match case {
            "stale-turn" => dialog.envelope.turn_id = (Some("stale".into())).into(),
            "empty-turn" => dialog.envelope.turn_id = (Some(String::new())).into(),
            "conversation" => dialog.envelope.session_id = Some("other".into()),
            "nonhuman" => {
                dialog.envelope.hook_event_name = "PermissionRequest".into();
                dialog.notification_mut().approvals_reviewer = (Some("auto_review".into())).into();
            },
            _ => {},
        }
        if case == "pane" {
            queue_report(
                &mut screen,
                TerminalId::new(1),
                "pi",
                dialog.clone(),
                AgentReportState::Unchanged,
            );
            let HookOutcome::Reported(waiting) = hook_outcome("pi", &dialog) else {
                panic!("dialog reports a waiting agent");
            };
            crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(waiting)).unwrap();
        } else {
            report_kind(
                &mut screen,
                if case == "kind" { "codex" } else { "pi" },
                dialog,
            );
        }
        if case == "manual-after" {
            screen.agent_write_for_test();
        } else if case == "stale-after-dialog" {
            report_kind(&mut screen, "pi", hook("Elicitation"));
        }
        replies(&messages, CLIENT);
        screen.agent_control(send_keys(vec![BareKey::Enter]), ClientId::new(2));
        let response = replies(&messages, ClientId::new(2)).pop().unwrap();
        assert_eq!(
            response.outcome,
            if case == "kind" {
                AgentOutcome::StatusUnavailable
            } else {
                AgentOutcome::Ok
            },
            "{case}"
        );
        finish_paste(&writes);
        report_kind(&mut screen, "pi", hook("UserPromptSubmit"));
        report_kind(&mut screen, "pi", hook("Stop"));
        assert!(!screen.agent_status_for_test().ready, "{case}");
    }
}

#[test]
fn pi_manual_terminal_input_interrupts_correlation_before_completion() {
    let (mut screen, messages, writes) = setup("pi");
    report_kind(&mut screen, "pi", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "pi", hook("UserPromptSubmit"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"manual".to_vec(), false, CLIENT, None)
        .unwrap();
    report_kind(&mut screen, "pi", hook("Stop"));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Interrupted);
    assert!(result.acknowledged);
}

#[test]
fn pi_needs_hooks_and_restores_idle_after_an_idle_dialog_or_compaction() {
    let (mut screen, messages, _writes) = setup("pi");
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    let status = replies(&messages, CLIENT).pop().unwrap();
    assert!(!status.agents[0].prompt_supported);
    assert!(!status.agents[0].ready);
    report_kind(&mut screen, "pi", hook("SessionStart"));
    for (start, end) in [
        ("Elicitation", "ElicitationResult"),
        ("PreCompact", "PostCompact"),
    ] {
        report_kind(&mut screen, "pi", hook(start));
        report_kind(
            &mut screen,
            "pi",
            with_fields(
                &(hook(end)),
                json!({
                    "source": "idle",
                }),
            ),
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Ok);
        assert!(result.agents[0].ready);
    }
}

#[test]
fn a_codex_plan_prompt_keeps_the_turn_complete_and_the_next_hook_clears_waiting() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let completed = replies(&messages, CLIENT);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].outcome, AgentOutcome::Completed);
    assert_eq!(completed[0].turn_id.as_deref(), Some("turn"));
    screen.forward_desktop_notifications(
        vec![crate::panes::grid::PendingNotification::Osc9 {
            body: "Plan mode prompt: Implement this plan?".into(),
        }],
        TerminalId::new(7),
    );
    assert!(screen
        .get_pane_info(PANE)
        .unwrap()
        .process
        .agent
        .unwrap()
        .is_waiting_on_a_person());
    assert!(replies(&messages, CLIENT).is_empty());
    report(
        &mut screen,
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "turn_id": "next",
            }),
        ),
    );
    let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    assert_eq!(agent.state, AgentState::Busy);
    assert_eq!(agent.waiting_on, None);
    assert!(replies(&messages, CLIENT).is_empty());
}

pub(super) fn identified_prompt(id: &str, wait: bool) -> AgentRequest {
    let mut request = prompt(wait);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some(id.into());
    }
    request
}

pub(super) fn wait_submission(id: &str) -> AgentRequest {
    AgentRequest::WaitTurn {
        pane_id: PANE,
        expected_session_id: Some("conversation".into()),
        submission_id: id.into(),
        timeout_ms: 30_000,
    }
}

#[test]
fn web_terminal_dialog_answers_preserve_only_the_verified_submission() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::control::{WebAgentAction, WebTerminalInput};

    for physical in [false, true] {
        for dialog in [false, true] {
            let (mut screen, messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            screen.agent_control_with_clear(identified_prompt("work", true), CLIENT, &writes);
            finish_paste(&writes);
            report(&mut screen, hook("UserPromptSubmit"));
            if dialog {
                report(&mut screen, permission_wait("codex"));
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::NeedsInput
                );
                // Moving the pointer over a dialog cannot answer it.
                let motion = b"\x1b[<35;1;2M";
                screen.agent_control(
                    guarded_codex_terminal(WebAgentAction::TerminalInput {
                        data: WebTerminalInput::Mouse {
                            mouse: STANDARD.encode(motion),
                        },
                    }),
                    ClientId::new(2),
                );
                assert_eq!(
                    replies(&messages, ClientId::new(2))[0].outcome,
                    AgentOutcome::Ok
                );
                assert_eq!(finish_paste(&writes), motion);
                screen.refresh_agent_controls();
                screen.agent_control(wait_submission("work"), CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::NeedsInput
                );
            }
            for (key, bytes) in [
                (BareKey::Down, b"\x1b[B".as_slice()),
                (BareKey::Enter, b"\r"),
            ] {
                let data = if physical {
                    WebTerminalInput::Key(KeyWithModifier::new(key))
                } else {
                    WebTerminalInput::Bytes(STANDARD.encode(bytes))
                };
                let request = AgentRequest::WebGuarded {
                    pane_id: PANE,
                    expected_kind: "codex".into(),
                    expected_session_id: "conversation".into(),
                    action: WebAgentAction::TerminalInput { data },
                };
                if dialog && bytes == b"\x1b[B" {
                    // A disconnected writer cannot answer the permission request.
                    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                    let writer = tab.senders_mut().to_pty_writer.take();
                    screen.agent_control(request.clone(), ClientId::new(2));
                    assert_eq!(
                        replies(&messages, ClientId::new(2))[0].outcome,
                        AgentOutcome::Failed
                    );
                    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                    tab.senders_mut().to_pty_writer = writer;
                    screen.refresh_agent_controls();
                    screen.agent_control(wait_submission("work"), CLIENT);
                    assert_eq!(
                        replies(&messages, CLIENT)[0].outcome,
                        AgentOutcome::NeedsInput
                    );
                }
                screen.agent_control(request, ClientId::new(2));
                assert_eq!(
                    replies(&messages, ClientId::new(2))[0].outcome,
                    AgentOutcome::Ok
                );
                screen.refresh_agent_controls();
            }
            assert_eq!(finish_paste(&writes), b"\x1b[B\r");
            if dialog {
                screen.agent_control(wait_submission("work"), CLIENT);
                assert!(replies(&messages, CLIENT).is_empty());
                report(&mut screen, hook("Stop"));
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Completed
                );
            } else {
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Interrupted
                );
            }
        }
    }
}

#[test]
fn submission_wait_preserves_failure_after_permission_and_later_turns() {
    for kind in ["codex", "claude", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("first", true), CLIENT, &writes);
        finish_paste(&writes);
        // Claude does not need a provider turn ID; the local receipt still identifies it.
        let turn_id = (kind != "claude").then(|| "turn".to_owned());
        report_kind(
            &mut screen,
            kind,
            with_fields(
                &(hook("UserPromptSubmit")),
                json!({
                    "turn_id": turn_id.clone(),
                }),
            ),
        );
        report_kind(&mut screen, kind, permission_wait(kind));
        let waiting = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(waiting.outcome, AgentOutcome::NeedsInput);
        assert_eq!(waiting.submission_id.as_deref(), Some("first"));
        screen.agent_control(wait_submission("first"), CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::NeedsInput
        );
        screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
        replies(&messages, CLIENT);
        assert_eq!(finish_paste(&writes), b"\r");
        screen.agent_control(wait_submission("first"), CLIENT);
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "wait for the answered dialog to advance"
        );
        report_kind(
            &mut screen,
            kind,
            with_fields(
                &(hook("StopFailure")),
                json!({
                    "turn_id": turn_id.clone(),
                    "last_assistant_message": "provider failed",
                }),
            ),
        );
        let failed = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(failed.outcome, AgentOutcome::Failed, "{kind}");
        assert_eq!(failed.submission_id.as_deref(), Some("first"));
        assert_eq!(failed.turn_id, turn_id);
        assert!(failed.acknowledged);
        assert_eq!(failed.message.as_deref(), Some("provider failed"));
        assert!(failed.agents[0].ready);

        screen.agent_control_with_clear(identified_prompt("second", true), CLIENT, &writes);
        finish_paste(&writes);
        for name in ["UserPromptSubmit", "Stop"] {
            report_kind(
                &mut screen,
                kind,
                with_fields(
                    &(hook(name)),
                    json!({
                        "prompt_id": "second-prompt",
                        "turn_id": "second-turn",
                        "last_assistant_message": "second succeeded",
                    }),
                ),
            );
        }
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Completed
        );
        screen.agent_control(wait_submission("first"), CLIENT);
        let historical = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(historical.outcome, AgentOutcome::Failed);
        assert_eq!(historical.message, failed.message);
        assert_eq!(historical.turn_id, failed.turn_id);

        screen.agent_control_with_clear(identified_prompt("first", true), CLIENT, &writes);
        let duplicate = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(duplicate.outcome, AgentOutcome::Rejected);
        assert!(duplicate.message.unwrap().contains("--submission first"));
        assert!(
            finish_paste(&writes).is_empty(),
            "duplicate IDs must not send input"
        );
    }
}

#[test]
fn submission_wait_survives_timeout_and_disconnect_without_resubmitting() {
    for ending in ["before_ack", "after_ack", "disconnect", "manual_input"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("receipt", true), CLIENT, &writes);
        finish_paste(&writes);
        screen.refresh_agent_controls();
        if ending != "before_ack" {
            report(&mut screen, hook("UserPromptSubmit"));
        }
        if ending == "disconnect" {
            screen.detach_agent_controls(CLIENT);
        } else if ending == "manual_input" {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .write_to_active_terminal(&None, b"draft".to_vec(), false, CLIENT, None)
                .unwrap();
            screen.refresh_agent_controls();
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Interrupted
            );
        } else {
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
            let timed_out = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(timed_out.outcome, AgentOutcome::TimedOut);
            assert_eq!(timed_out.submission_id.as_deref(), Some("receipt"));
            assert_eq!(timed_out.acknowledged, ending == "after_ack");
        }
        finish_paste(&writes);
        let observer = ClientId::new(2);
        screen.agent_control(wait_submission("receipt"), observer);
        assert!(replies(&messages, observer).is_empty(), "{ending}");
        if ending == "before_ack" {
            report(&mut screen, hook("UserPromptSubmit"));
        }
        report(
            &mut screen,
            with_fields(
                &(hook("Stop")),
                json!({
                    "last_assistant_message": "late completion",
                }),
            ),
        );
        let completed = replies(&messages, observer).pop().unwrap();
        assert_eq!(completed.outcome, AgentOutcome::Completed, "{ending}");
        assert_eq!(completed.submission_id.as_deref(), Some("receipt"));
        assert!(completed.acknowledged);
        assert_eq!(completed.turn_id.as_deref(), Some("turn"));
        assert_eq!(completed.message.as_deref(), Some("late completion"));
        assert!(
            finish_paste(&writes).is_empty(),
            "observing must not resubmit input"
        );
    }
}

#[test]
fn submission_wait_returns_provider_interrupt_and_explicit_recovery() {
    for provider_interrupt in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("receipt", true), CLIENT, &writes);
        finish_paste(&writes);
        if provider_interrupt {
            report(&mut screen, hook("UserPromptSubmit"));
            report(&mut screen, hook("Interrupt"));
            replies(&messages, CLIENT);
        } else {
            screen.refresh_agent_controls();
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
            replies(&messages, CLIENT);
            screen.agent_control(recover(), CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        }
        screen.agent_control(wait_submission("receipt"), CLIENT);
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Interrupted);
        assert_eq!(result.acknowledged, provider_interrupt);
        assert_eq!(result.submission_id.as_deref(), Some("receipt"));
        if !provider_interrupt {
            assert!(result.message.unwrap().contains("not verified"));
        }
    }
}

#[test]
fn submission_history_is_bounded_and_closing_a_pane_releases_it() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let limit = 32;
    for index in 0..=limit {
        screen.agent_control_with_clear(
            identified_prompt(&format!("receipt-{index}"), false),
            CLIENT,
            &writes,
        );
        finish_paste(&writes);
        for name in ["UserPromptSubmit", "Stop"] {
            report(
                &mut screen,
                with_fields(
                    &(hook(name)),
                    json!({
                        "turn_id": format!("turn-{index}"),
                    }),
                ),
            );
        }
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Submitted
        );
    }
    screen.agent_control(wait_submission("receipt-0"), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::StatusUnavailable
    );
    screen.agent_control(wait_submission(&format!("receipt-{limit}")), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
    screen.agent_control_with_clear(identified_prompt("pending", true), CLIENT, &writes);
    finish_paste(&writes);
    screen.agent_control(wait_submission("pending"), ClientId::new(2));
    screen.close_pane_explicitly(PANE, None);
    screen.refresh_agent_controls();
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::TargetClosed
    );
}

#[test]
fn submission_wait_checks_conversation_pins_and_unknown_ids() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("receipt", false), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    for (id, conversation, outcome) in [
        ("unknown", "conversation", AgentOutcome::StatusUnavailable),
        ("receipt", "replacement", AgentOutcome::TargetChanged),
    ] {
        screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                expected_session_id: Some(conversation.into()),
                submission_id: id.into(),
                timeout_ms: 30_000,
            },
            CLIENT,
        );
        assert_eq!(replies(&messages, CLIENT)[0].outcome, outcome);
    }
    assert!(finish_paste(&writes).is_empty());
    report(&mut screen, hook("Stop"));
    report(
        &mut screen,
        with_fields(
            &(hook("SessionStart")),
            json!({
                "session_id": "replacement",
            }),
        ),
    );
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: None,
            submission_id: "receipt".into(),
            timeout_ms: 30_000,
        },
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::StatusUnavailable
    );
}

#[test]
fn submission_ids_are_validated_before_terminal_input() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    for id in ["", "two words", "with/slash", &"x".repeat(129)] {
        screen.agent_control_with_clear(identified_prompt(id, true), CLIENT, &writes);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected
        );
    }
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn a_muse_submission_receipt_binds_with_the_first_conversation() {
    let (mut screen, messages, writes) = setup("muse");
    muse_output(&mut screen, &muse_composer_frame(""));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    screen.agent_control_with_clear(identified_prompt("first-muse", false), CLIENT, &writes);
    finish_paste(&writes);
    let observer = ClientId::new(2);
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: None,
            submission_id: "first-muse".into(),
            timeout_ms: 30_000,
        },
        observer,
    );
    report_kind(&mut screen, "muse", hook("SessionStart"));
    // The provider has named the conversation but has not accepted the prompt yet.
    // A new observer can already use that conversation pin with the same receipt.
    let pinned_observer = ClientId::new(3);
    screen.agent_control(wait_submission("first-muse"), pinned_observer);
    assert!(replies(&messages, pinned_observer).is_empty());
    for name in ["UserPromptSubmit", "Stop"] {
        report_kind(&mut screen, "muse", hook(name));
    }
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Submitted
    );
    let result = replies(&messages, observer).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Completed);
    assert!(result.acknowledged);
    assert_eq!(result.submission_id.as_deref(), Some("first-muse"));
    let pinned_results = replies(&messages, pinned_observer);
    assert_eq!(pinned_results.len(), 1);
    let pinned_result = &pinned_results[0];
    // Report age can advance between observers; compare the receipt and conversation.
    assert_eq!(pinned_result.outcome, result.outcome);
    assert_eq!(pinned_result.acknowledged, result.acknowledged);
    assert_eq!(pinned_result.submission_id, result.submission_id);
    assert_eq!(pinned_result.turn_id, result.turn_id);
    assert_eq!(
        pinned_result.agents[0].agent.session_id.as_deref(),
        Some("conversation")
    );
    screen.agent_control(wait_submission("first-muse"), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn literal_claude_notification_xml_is_a_caller_turn() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    let text = "<task-notification>Explain this XML tag</task-notification>";
    let mut request = identified_prompt("literal", true);
    if let AgentRequest::Prompt { prompt, .. } = &mut request {
        *prompt = text.into();
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    finish_paste(&writes);
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt": text,
            }),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "It is XML.", false),
    );
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    assert!(completed.acknowledged);
    assert!(completed.agents[0].ready);
    assert_eq!(completed.message.as_deref(), Some("It is XML."));
    assert!(!screen.agent_status_for_test().background);
}

#[test]
fn unpinned_muse_recovery_advice_quotes_the_empty_conversation() {
    let (mut screen, messages, writes) = setup("muse");
    muse_output(&mut screen, &muse_composer_frame(""));
    report_kind(&mut screen, "muse", muse_bootstrap(true));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    screen.refresh_agent_controls();
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::TimedOut);
    assert!(result.submission_id.is_some());
    assert!(result
        .message
        .unwrap()
        .contains("--conversation '' --confirm-empty"));
}

#[test]
fn plugin_agent_input_uses_declared_bytes_delay_and_correlated_hooks() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
    let kind = "screen-input-test";
    let owner = 70_101;
    let mut provider = AgentProvider {
        kind: kind.into(),
        executable: kind.into(),
        input: Some(AgentInput {
            clear_key: "Ctrl u".into(),
            submit_key: "Ctrl j".into(),
            submit_delay_ms: 375,
            paste_prefix: "Instructions: ".into(),
            newline: "\r".into(),
            command_prefixes: vec![":".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    register(owner, provider.clone()).unwrap();
    let (mut screen, messages, writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    screen.agent_control_with_clear(
        AgentRequest::Prompt {
            preserve_draft: false,
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            prompt: "review\ncode".into(),
            submission_id: None,
            wait: true,
            timeout_ms: 30_000,
            accept_steered: false,
        },
        CLIENT,
        &writes,
    );
    let now = Instant::now();
    screen.refresh_agent_controls_at(now + Duration::from_secs(1));
    assert_eq!(
        finish_paste(&writes),
        b"Instructions: \x1b[200~review\rcode\x1b[201~"
    );
    screen.refresh_agent_controls_at(now + Duration::from_secs(1));
    // Replacing a descriptor cannot change input which is already in flight.
    provider.input.as_mut().unwrap().submit_key = "Enter".into();
    provider.input.as_mut().unwrap().submit_delay_ms = 0;
    provider.input.as_mut().unwrap().paste_prefix = "Changed: ".into();
    provider.input.as_mut().unwrap().newline = "\n".into();
    register(owner, provider).unwrap();
    screen.refresh_agent_controls_at(now + Duration::from_millis(1374));
    assert!(finish_paste(&writes).is_empty());
    screen.refresh_agent_controls_at(now + Duration::from_millis(1375));
    assert_eq!(finish_paste(&writes), b"\n");
    screen.refresh_agent_controls_at(now + Duration::from_secs(2));
    assert!(finish_paste(&writes).is_empty());
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(
        &mut screen,
        kind,
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt": "Instructions: review\rcode",
            }),
        ),
    );
    report_kind(
        &mut screen,
        kind,
        with_fields(
            &(hook("Stop")),
            json!({
                "turn_id": "old",
            }),
        ),
    );
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, kind, hook("Stop"));
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Completed);
    assert!(response.acknowledged);
    assert_eq!(response.turn_id.as_deref(), Some("turn"));
    assert!(response.agents[0].ready);
    unregister_owner(owner);
}

#[test]
fn plugin_agent_capability_and_command_prefixes_refuse_unsafe_prompt_input() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
    let kind = "screen-capability-test";
    let owner = 70_102;
    for input in [
        None,
        Some(AgentInput {
            command_prefixes: vec![":".into()],
            ..Default::default()
        }),
    ] {
        let unsupported = input.is_none();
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
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(
            AgentRequest::Prompt {
                preserve_draft: false,
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                prompt: ":reset".into(),
                submission_id: None,
                wait: true,
                timeout_ms: 30_000,
                accept_steered: false,
            },
            CLIENT,
            &writes,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(
            response.outcome,
            if unsupported {
                AgentOutcome::StatusUnavailable
            } else {
                AgentOutcome::Rejected
            }
        );
        assert!(finish_paste(&writes).is_empty());
    }
    unregister_owner(owner);
}

#[test]
fn plugin_agent_delayed_submit_preserves_host_input_and_identity_guards() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
    let kind = "screen-input-guards-test";
    let owner = 70_103;
    for reason in [
        "input",
        "failure",
        "ack",
        "replacement",
        "closed",
        "timeout",
        "unload",
    ] {
        register(
            owner,
            AgentProvider {
                kind: kind.into(),
                executable: kind.into(),
                input: Some(AgentInput::default()),
                ..Default::default()
            },
        )
        .unwrap();
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        let mut completion = writes
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PtyWriteInstruction::Write(_, _, Some(completion)) => Some(completion),
                _ => None,
            })
            .unwrap();
        match reason {
            "input" => screen.agent_write_for_test(),
            "failure" => completion.set_error_message("partial write failed".into()),
            "ack" => report_kind(&mut screen, kind, hook("UserPromptSubmit")),
            "replacement" => {
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
                screen.run_command_in_pane_with_id(
                    TerminalId::new(7),
                    RunCommand {
                        command: "bash".into(),
                        ..Default::default()
                    },
                    false,
                );
            },
            "closed" => {
                screen.close_pane_explicitly(PANE, None);
            },
            "timeout" => {},
            "unload" => {
                unregister_owner(owner);
            },
            _ => unreachable!(),
        }
        finish_paste(&writes);
        drop(completion);
        let now = Instant::now()
            + if reason == "timeout" {
                Duration::from_secs(30)
            } else {
                Duration::ZERO
            };
        screen.refresh_agent_controls_at(now);
        screen.refresh_agent_controls_at(now + Duration::from_millis(101));
        assert!(finish_paste(&writes).is_empty(), "{reason}");
        if reason == "ack" {
            assert!(replies(&messages, CLIENT).is_empty());
        } else {
            assert_eq!(replies(&messages, CLIENT).len(), 1, "{reason}");
        }
    }
    unregister_owner(owner);
}

pub(super) fn draft_request(screen: &Screen) -> AgentRequest {
    AgentRequest::ClearDraft {
        pane_id: PANE,
        expected_session_id: "conversation".into(),
        input_revision: screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
        confirm_discard: true,
        interrupted: false,
        timeout_ms: 30_000,
    }
}

pub(super) fn draft_frame(
    screen: &mut Screen,
    kind: &str,
    text: &str,
    cursor: usize,
    now: Instant,
) {
    let pane = screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap();
    let border = "─".repeat(pane.get_content_columns());
    let border = if kind == "pi" {
        format!("\x1b[38;5;6m{border}\x1b[m")
    } else {
        border
    };
    // Historical labels must not affect either stage of composer verification.
    let history = "Previous response: [Image #1] [Pasted text #1] [Attached file]\r\n\r\n";
    let frame = match kind {
        "claude" => format!(
            "\x1b[2J\x1b[H{history}{border}\r\n❯ {text}\r\n{border}\r\n  auto mode on\x1b[4;{}H",
            cursor + 3
        ),
        "pi" => format!(
            "\x1b[2J\x1b[H{history}{border}\r\n{text}\r\n{border}\r\n/work\r\n0% (openai) gpt-5.5\x1b[4;{}H",
            cursor + 1
        ),
        _ => format!(
            "\x1b[2J\x1b[H{history}\r\n› {text}\r\n\r\n  GPT-6-Astra medium · /work\x1b[4;{}H",
            cursor + 3
        ),
    };
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), format!("{frame}\x1b[?25h").into_bytes())
        .unwrap();
    screen.core.pane_output_activity.insert(PANE, now);
}

#[test]
fn clear_draft_verifies_marker_then_stable_empty_before_recovery() {
    for kind in ["claude", "codex", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, kind, "old draft", 3, now);
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        let bytes = finish_paste(&writes);
        let marker = std::str::from_utf8(&bytes)
            .unwrap()
            .strip_prefix("\x1b[200~")
            .unwrap()
            .strip_suffix("\x1b[201~")
            .unwrap();
        assert!(marker.starts_with("yz"));
        screen.agent_control(
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: None,
            },
            CLIENT,
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].agents[0].not_ready_reason,
            Some(NotReadyReason::ClearingDraft)
        );
        // Delivery alone and a hidden cursor during redraw cannot authorize Ctrl+C.
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"\x1b[?25l".to_vec())
            .unwrap();
        screen.refresh_agent_controls_at(now + Duration::from_millis(1));
        assert!(finish_paste(&writes).is_empty());
        draft_frame(
            &mut screen,
            kind,
            &format!("old{marker} draft"),
            3 + marker.len(),
            now + Duration::from_millis(2),
        );
        screen.refresh_agent_controls_at(now + Duration::from_millis(3));
        assert_eq!(finish_paste(&writes), [3]);
        screen.refresh_agent_controls_at(now + Duration::from_millis(4));
        assert!(replies(&messages, CLIENT).is_empty());
        draft_frame(&mut screen, kind, "", 0, now + Duration::from_millis(5));
        screen.refresh_agent_controls_at(now + Duration::from_millis(6));
        screen.refresh_agent_controls_at(now + Duration::from_millis(255));
        assert!(replies(&messages, CLIENT).is_empty());
        screen.refresh_agent_controls_at(now + Duration::from_millis(256));
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Ok, "{kind}");
        assert!(response.agents[0].ready);
        assert_eq!(
            response.agents[0].agent.session_id.as_deref(),
            Some("conversation")
        );
        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    }
}

#[test]
fn clear_draft_rejects_guards_without_writing() {
    for reason in [
        "confirmation",
        "revision",
        "conversation",
        "timeout",
        "layout",
        "busy",
        "typing",
        "paste",
    ] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, "codex", "draft", 5, now);
        let mut request = draft_request(&screen);
        match reason {
            "confirmation" => {
                if let AgentRequest::ClearDraft {
                    confirm_discard, ..
                } = &mut request
                {
                    *confirm_discard = false;
                }
            },
            "revision" => {
                if let AgentRequest::ClearDraft { input_revision, .. } = &mut request {
                    *input_revision += 1;
                }
            },
            "conversation" => {
                if let AgentRequest::ClearDraft {
                    expected_session_id,
                    ..
                } = &mut request
                {
                    *expected_session_id = "other".into();
                }
            },
            "timeout" => {
                if let AgentRequest::ClearDraft { timeout_ms, .. } = &mut request {
                    *timeout_ms = 0;
                }
            },
            "layout" | "paste" => {
                screen
                    .core
                    .tabs
                    .get_mut(&TabId::new(0))
                    .unwrap()
                    .handle_pty_bytes(
                        TerminalId::new(7),
                        if reason == "layout" {
                            b"\x1b[?25l".to_vec()
                        } else {
                            b"\x1b[?2004l".to_vec()
                        },
                    )
                    .unwrap();
            },
            "busy" => report(&mut screen, hook("UserPromptSubmit")),
            "typing" => {
                screen.agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
                replies(&messages, CLIENT);
                finish_paste(&writes);
                request = draft_request(&screen);
            },
            _ => unreachable!(),
        }
        screen.agent_control(request, CLIENT);
        assert_ne!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Ok,
            "{reason}"
        );
        assert!(finish_paste(&writes).is_empty(), "{reason}");
    }
}

#[test]
fn clear_draft_cancellation_drains_writes_and_preserves_new_input() {
    for race in ["typing", "report", "disconnect", "timeout", "replacement"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, "codex", "draft", 5, now);
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        match race {
            "typing" => {
                screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
            },
            "report" => report(&mut screen, hook("UserPromptSubmit")),
            "disconnect" => screen.detach_agent_controls(CLIENT),
            "replacement" => screen.invalidate_agent_lifecycle(PANE, "test"),
            _ => {},
        }
        let later = now + Duration::from_secs(if race == "timeout" { 31 } else { 1 });
        screen.refresh_agent_controls_at(later);
        assert!(
            screen.clearing_draft(PANE),
            "queued writes keep ownership: {race}"
        );
        screen.agent_control(recover(), ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2)).last().unwrap().outcome,
            AgentOutcome::Rejected
        );
        finish_paste(&writes);
        screen.refresh_agent_controls_at(later);
        assert!(!screen.clearing_draft(PANE));
        assert!(
            finish_paste(&writes).is_empty(),
            "no destructive stage after {race}"
        );
        assert_eq!(
            screen.agent_status_for_test().ready,
            // The accepted prompt leaves a working agent, which can be steered.
            matches!(race, "typing" | "report" | "disconnect" | "timeout"),
            "{race}"
        );
    }
}

#[test]
fn clear_draft_never_treats_suggestions_or_continuation_rows_as_empty() {
    for kind in ["claude", "codex", "pi"] {
        for text in [
            "Try writing a test",
            "[Pasted text #1]",
            "[Image #1]",
            "[Attached file]",
            "\r\n  remaining text",
        ] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            let now = Instant::now();
            draft_frame(&mut screen, kind, text, 0, now);
            screen.agent_control_at(
                draft_request(&screen),
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            assert!(!finish_paste(&writes).is_empty());
            screen.refresh_agent_controls_at(now + Duration::from_secs(31));
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::TimedOut
            );
            // A later prompt can retry verified clearing; timeout did not prove emptiness.
            let status = screen.agent_status_for_test();
            assert!(status.clear_draft_supported);
            assert_eq!(status.ready, kind != "claude");
            if kind == "claude" {
                assert_eq!(
                    status.not_ready_reason,
                    Some(NotReadyReason::UnconsumedInput)
                );
            }
        }
    }
}

#[test]
fn clear_draft_attachment_areas_prevent_empty_verification() {
    for (kind, text, row, attachment) in [
        ("codex", "", 2, "  [Image #1]"),
        (
            "codex",
            "\x1b[2mAsk Codex to do anything\x1b[m",
            2,
            "  [Image #1]",
        ),
        ("claude", "", 7, "[Attached file]"),
        ("claude", "\x1b[2mTry \"a test\"\x1b[m", 7, "[Image #1]"),
        ("pi", "", 7, "[Attached file]"),
    ] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, kind, text, 0, now);
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(7),
                format!("\x1b7\x1b[{row};1H\x1b[2K{attachment}\x1b8").into_bytes(),
            )
            .unwrap();
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        assert!(!finish_paste(&writes).is_empty(), "{kind}: {text}");
        screen.refresh_agent_controls_at(now + Duration::from_millis(250));
        assert!(replies(&messages, CLIENT).is_empty());
        assert!(!screen.agent_status_for_test().ready);
    }
}

#[test]
fn clear_draft_empty_composer_needs_stability_but_no_keys() {
    for kind in ["claude", "codex", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, kind, "", 0, now);
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        screen.refresh_agent_controls_at(now + Duration::from_millis(249));
        assert!(replies(&messages, CLIENT).is_empty());
        // A partial redraw temporarily restores draft content: restart the stability window.
        draft_frame(
            &mut screen,
            kind,
            "draft",
            0,
            now + Duration::from_millis(249),
        );
        screen.refresh_agent_controls_at(now + Duration::from_millis(250));
        draft_frame(&mut screen, kind, "", 0, now + Duration::from_millis(251));
        screen.refresh_agent_controls_at(now + Duration::from_millis(251));
        screen.refresh_agent_controls_at(now + Duration::from_millis(500));
        assert!(replies(&messages, CLIENT).is_empty());
        screen.refresh_agent_controls_at(now + Duration::from_millis(501));
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        assert!(finish_paste(&writes).is_empty());
        assert!(screen.agent_status_for_test().ready);
    }
}

#[test]
fn clear_draft_partial_writer_failure_never_sends_ctrl_c() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let now = Instant::now();
    draft_frame(&mut screen, "codex", "draft", 5, now);
    screen.agent_control_at(
        draft_request(&screen),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    for (instruction, _) in writes.try_iter() {
        if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
            completion.set_error_message("partial write failed".into());
        }
    }
    screen.refresh_agent_controls_at(now + Duration::from_millis(1));
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Failed);
    assert!(response.message.unwrap().contains("partial clearing"));
    assert!(response.agents[0].ready);
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn clear_draft_codex_placeholder_requires_captured_dim_style() {
    for dim in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        let text = if dim {
            "\x1b[2mAsk Codex to do anything\x1b[m"
        } else {
            "Ask Codex to do anything"
        };
        draft_frame(&mut screen, "codex", text, 0, now);
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        let written = finish_paste(&writes);
        screen.refresh_agent_controls_at(now + Duration::from_millis(250));
        if dim {
            assert!(written.is_empty());
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        } else {
            assert!(!written.is_empty(), "typed placeholder is a real draft");
            assert!(replies(&messages, CLIENT).is_empty());
        }
    }
}

fn captured_composer_frame(screen: &mut Screen, fixture: &serde_json::Value, now: Instant) {
    let cursor = fixture["cursor"]
        .as_array()
        .map(|pair| (pair[0].as_u64().unwrap(), pair[1].as_u64().unwrap()));
    let mut frame = format!(
        "\x1b[2J\x1b[H{}",
        fixture["ansi"].as_str().unwrap().replace('\n', "\r\n")
    );
    if let Some((x, y)) = cursor {
        frame += &format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1);
    } else {
        frame += "\x1b[?25l";
    }
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), frame.into_bytes())
        .unwrap();
    screen.core.pane_output_activity.insert(PANE, now);
}

#[test]
fn clear_draft_captured_default_composers_do_not_confuse_suggestions_with_input() {
    for raw in [
        include_str!("../fixtures/agent-composers/claude-empty.json"),
        include_str!("../fixtures/agent-composers/claude-colored-empty.json"),
        include_str!("../fixtures/agent-composers/codex-empty.json"),
        include_str!("../fixtures/agent-composers/codex-plan-empty.json"),
        include_str!("../fixtures/agent-composers/codex-plan-two-row-footer.json"),
        include_str!("../fixtures/agent-composers/codex-default-switched.json"),
        include_str!("../fixtures/agent-composers/pi-empty.json"),
        include_str!("../fixtures/agent-composers/claude-multiline-draft.json"),
        include_str!("../fixtures/agent-composers/codex-multiline-draft.json"),
        include_str!("../fixtures/agent-composers/codex-plan-multiline-draft.json"),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(raw).unwrap();
        let kind = fixture["provider"].as_str().unwrap();
        let (mut screen, messages, writes) = setup_with_size(
            kind,
            PaneTarget::Local,
            Size {
                cols: fixture["width"].as_u64().unwrap() as usize,
                rows: (fixture["height"].as_u64().unwrap() as usize + 2) * 2,
            },
        );
        report_kind(&mut screen, kind, hook("SessionStart"));
        let now = Instant::now();
        captured_composer_frame(&mut screen, &fixture, now);
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        let written = finish_paste(&writes);
        screen.refresh_agent_controls_at(now + Duration::from_millis(250));
        let responses = replies(&messages, CLIENT);
        match kind {
            _ if fixture["draft"] == true => {
                assert!(!written.is_empty(), "{kind}: {responses:?}");
                assert!(responses.is_empty());
            },
            "codex" | "claude" if kind == "codex" || fixture["color"] == true => {
                assert!(written.is_empty());
                assert_eq!(
                    responses[0].outcome,
                    AgentOutcome::Ok,
                    "{kind}: {responses:?}"
                );
            },
            "claude" => {
                assert!(!written.is_empty(), "{responses:?}");
                assert!(responses.is_empty());
            },
            "pi" => {
                assert!(written.is_empty());
                assert_eq!(responses[0].outcome, AgentOutcome::Rejected);
            },
            _ => unreachable!(),
        }
    }
}

#[test]
fn codex_collaboration_composers_clear_and_correlate_guarded_prompts() {
    for raw in [
        include_str!("../fixtures/agent-composers/codex-plan-empty.json"),
        include_str!("../fixtures/agent-composers/codex-plan-two-row-footer.json"),
        include_str!("../fixtures/agent-composers/codex-default-switched.json"),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(raw).unwrap();
        let (mut screen, messages, writes) =
            setup_with_size("codex", PaneTarget::Local, Size { cols: 67, rows: 38 });
        report(&mut screen, hook("SessionStart"));
        // Mode changes are terminal input, with no lifecycle acknowledgement.
        screen.agent_control(
            AgentRequest::SendKeys {
                pane_id: PANE,
                expected_session_id: None,
                keys: vec![KeyWithModifier::new(BareKey::Tab).with_shift_modifier()],
            },
            ClientId::new(2),
        );
        finish_paste(&writes);
        let now = Instant::now();
        captured_composer_frame(&mut screen, &fixture, now);
        let status = screen.agent_status_for_test();
        assert!(status.ready && status.clear_draft_supported, "{raw}");
        screen.agent_control_at(
            identified_prompt("plan", true),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        let bytes = finish_paste(&writes);
        let marker = std::str::from_utf8(&bytes)
            .unwrap()
            .strip_prefix("\x1b[200~")
            .unwrap()
            .strip_suffix("\x1b[201~")
            .unwrap();
        let mut marked = fixture.clone();
        marked["ansi"] = fixture["ansi"]
            .as_str()
            .unwrap()
            .replace("Ask Codex to do anything", marker)
            .into();
        marked["cursor"][0] = (2 + marker.len()).into();
        captured_composer_frame(&mut screen, &marked, now + Duration::from_millis(1));
        screen.refresh_agent_controls_at(now + Duration::from_millis(2));
        assert_eq!(finish_paste(&writes), [3]);
        captured_composer_frame(&mut screen, &fixture, now + Duration::from_millis(3));
        screen.refresh_agent_controls_at(now + Duration::from_millis(4));
        screen.refresh_agent_controls_at(now + Duration::from_millis(254));
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        screen.refresh_agent_controls_at(now + Duration::from_millis(255));
        screen.refresh_agent_controls_at(now + Duration::from_secs(1));
        assert_eq!(finish_paste(&writes), b"\r");
        assert!(replies(&messages, CLIENT).is_empty());
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("Stop"));
        let result = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(result.outcome, AgentOutcome::Completed);
        assert!(result.acknowledged);
        assert_eq!(result.submission_id.as_deref(), Some("plan"));
        assert_eq!(result.turn_id.as_deref(), Some("turn"));
        screen.agent_control(wait_submission("plan"), CLIENT);
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Completed
        );
    }
}

#[test]
fn codex_mode_footer_does_not_authorize_hidden_composers_or_extra_panels() {
    for invalid in ["hidden", "panel", "third-footer", "not-mode"] {
        let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/agent-composers/codex-plan-two-row-footer.json"
        ))
        .unwrap();
        match invalid {
            "hidden" => fixture["cursor"] = serde_json::Value::Null,
            "panel" => {
                fixture["ansi"] =
                    format!("{}\n  Continue? (y/n)", fixture["ansi"].as_str().unwrap()).into()
            },
            "third-footer" => {
                fixture["ansi"] = format!(
                    "{}\n  GPT-6-Astra medium · /work",
                    fixture["ansi"].as_str().unwrap()
                )
                .into()
            },
            "not-mode" => {
                fixture["ansi"] = fixture["ansi"]
                    .as_str()
                    .unwrap()
                    .replace("Plan mode", "unknown panel")
                    .into()
            },
            _ => unreachable!(),
        }
        let (mut screen, messages, writes) =
            setup_with_size("codex", PaneTarget::Local, Size { cols: 67, rows: 46 });
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        captured_composer_frame(&mut screen, &fixture, now);
        assert!(
            !screen.agent_status_for_test().clear_draft_supported,
            "{invalid}"
        );
        screen.agent_control_at(
            draft_request(&screen),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected,
            "{invalid}"
        );
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn codex_startup_recovery_requires_the_already_bound_conversation() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    for (conversation, outcome) in [
        ("", AgentOutcome::Rejected),
        ("wrong", AgentOutcome::TargetChanged),
        ("conversation", AgentOutcome::Ok),
    ] {
        screen.agent_control(
            AgentRequest::Recover {
                pane_id: PANE,
                expected_session_id: conversation.into(),
                confirm_empty: true,
                interrupted: false,
            },
            CLIENT,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, outcome);
        if conversation.is_empty() {
            assert!(response
                .message
                .unwrap()
                .contains("already has a conversation"));
        }
    }
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn clear_draft_interrupted_recovery_finishes_the_abandoned_submission() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    let mut request = prompt(true);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("abandoned".into());
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    screen.agent_control(send_keys(vec![BareKey::Esc]), ClientId::new(2));
    finish_paste(&writes);
    screen.refresh_agent_controls();
    replies(&messages, CLIENT);
    let now = Instant::now() + Duration::from_secs(4);
    draft_frame(&mut screen, "claude", "", 0, now);
    let mut request = draft_request(&screen);
    screen.agent_control_at(
        request.clone(),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected
    );
    if let AgentRequest::ClearDraft { interrupted, .. } = &mut request {
        *interrupted = true;
    }
    screen.agent_control_at(
        request,
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    screen.refresh_agent_controls_at(now + Duration::from_millis(250));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Ok);
    assert!(result.agents[0].ready);
    assert_eq!(result.agents[0].agent.state, AgentState::Idle);
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: "abandoned".into(),
            timeout_ms: 1000,
        },
        CLIENT,
    );
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::Interrupted);
    assert!(result.message.unwrap().contains("not verified"));
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn clear_draft_pi_draft_rules_cannot_hide_earlier_input() {
    let (mut screen, messages, writes) = setup("pi");
    report_kind(&mut screen, "pi", hook("SessionStart"));
    let width = screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap()
        .get_content_columns();
    let now = Instant::now();
    draft_frame(
        &mut screen,
        "pi",
        &format!("draft\r\n{}\r\n", "─".repeat(width)),
        0,
        now,
    );
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), b"\x1b[6;1H".to_vec())
        .unwrap();
    screen.agent_control_at(
        draft_request(&screen),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Rejected
    );
    assert!(finish_paste(&writes).is_empty());
}

#[path = "agent_events.rs"]
mod events;

#[test]
fn warped_codex_consumption_handles_parent_reports_and_input_before_restoration() {
    for consumed in [false, true] {
        for newer_input in [false, true] {
            for parent_hook in [None, Some("Stop"), Some("SessionStart")] {
                let (mut destination, _held1, _held2) = setup("codex");
                let HookOutcome::Reported(agent) = hook_outcome("codex", &hook("UserPromptSubmit"))
                else {
                    panic!("prompt submission reports a busy agent");
                };
                crate::screen::apply_pane_agent_report(&mut destination, PANE, Some(agent))
                    .unwrap();
                if newer_input {
                    destination.agent_write_for_test();
                }
                if let Some(parent_hook) = parent_hook {
                    report(&mut destination, hook(parent_hook));
                }
                destination.restore_warped_agent_input(
                    PANE,
                    yinz_types::data::WarpedAgentInput {
                        kind: "codex".into(),
                        conversation: "conversation".into(),
                        consumed,
                    },
                );
                if parent_hook.is_none() {
                    report(&mut destination, hook("Stop"));
                }
                assert_eq!(
                    destination.agent_status_for_test().ready,
                    consumed && !newer_input,
                    "consumed={consumed}, newer_input={newer_input}, parent_hook={parent_hook:?}"
                );
            }
        }
    }
}

#[test]
fn warped_codex_consumption_waits_for_parent_and_rejects_new_input() {
    for whole_tab in [false, true] {
        for rewarp in [false, true] {
            for parent_hook in ["Stop", "SessionStart"] {
                for case in [
                    "consumed",
                    "draft",
                    "unfinished_write",
                    "destination_input",
                    "conversation",
                    "unverified",
                ] {
                    // A new conversation's startup establishes its own empty-input lifecycle.
                    if case == "conversation" && parent_hook == "SessionStart" {
                        continue;
                    }
                    let (mut source, _held, source_writes) = setup("codex");
                    report(&mut source, hook("SessionStart"));
                    source.agent_control_with_clear(prompt(false), CLIENT, &source_writes);
                    if case != "unfinished_write" {
                        finish_paste(&source_writes);
                        source.refresh_agent_controls();
                    }
                    report(&mut source, hook("UserPromptSubmit"));
                    if case == "draft" {
                        source.agent_write_for_test();
                    }
                    let before = source.warped_agent_input(PANE);
                    assert!(source
                        .take_released_pane_for_warp(
                            None,
                            TerminalId::new(7),
                            Err("destination refused adoption".into())
                        )
                        .is_err());
                    assert_eq!(source.warped_agent_input(PANE), before);
                    let warp = |source: &mut Screen| {
                        let expected = source.warped_agent_input(PANE).unwrap();
                        let command = source
                            .tab_containing_pane(PANE)
                            .unwrap()
                            .pane_run_command(PANE)
                            .unwrap()
                            .clone();
                        let released = |id| {
                            Ok(released_for_warp(ReleasedPane::Local(ReleasedPtyHost {
                                host_id: yinz_types::internal_ids::SupervisorId::new(format!(
                                    "codex-warp-{id}"
                                )),
                                host_pid: ProcessId::new(1),
                                control_socket: Some(PathBuf::from(format!(
                                    "/tmp/codex-warp-{id}.sock"
                                ))),
                            })))
                        };
                        let payload = if whole_tab {
                            let (tab, terminals, prepared) = source
                                .check_tab_can_be_warped(Some(TabId::new(0)), CLIENT)
                                .unwrap();
                            let released =
                                terminals.into_iter().map(|id| (id, released(id))).collect();
                            source
                                .take_released_tab_for_warp(None, tab, released, prepared)
                                .unwrap()
                                .tiled_panes
                                .into_iter()
                                .find(|pane| pane.agent_input.is_some())
                                .unwrap()
                        } else {
                            *source
                                .take_released_pane_for_warp(
                                    None,
                                    TerminalId::new(7),
                                    released(TerminalId::new(7)),
                                )
                                .unwrap()
                        };
                        let evidence = payload.agent_input.unwrap();
                        assert_eq!(evidence, expected);
                        let (mut destination, messages, writes) = setup("codex");
                        assert_eq!(
                            destination
                                .tab_containing_pane(PANE)
                                .unwrap()
                                .pane_run_command(PANE),
                            Some(command)
                        );
                        let replay = crate::screen::warp_ops::warp_replay(
                            payload.contents,
                            payload.bracketed_paste,
                            vec![],
                        );
                        destination
                            .tab_containing_pane_mut(PANE)
                            .unwrap()
                            .handle_pty_bytes(TerminalId::new(7), replay)
                            .unwrap();
                        crate::screen::thread_main::apply_pane_agent_report(
                            &mut destination,
                            PANE,
                            payload.agent,
                        )
                        .unwrap();
                        destination.restore_warped_agent_input(PANE, evidence);
                        assert!(!destination.agent_status_for_test().status_available);
                        report(
                            &mut destination,
                            with_fields(
                                &(hook("Stop")),
                                json!({
                                    "agent_id": "worker",
                                }),
                            ),
                        );
                        assert!(!destination.agent_status_for_test().status_available);
                        (destination, messages, writes)
                    };
                    let (mut destination, mut messages, mut writes) = warp(&mut source);
                    assert_eq!(
                        destination.warped_agent_input(PANE).unwrap().consumed,
                        !matches!(case, "draft" | "unfinished_write")
                    );
                    if case == "destination_input" {
                        destination.agent_write_for_test();
                    }
                    if rewarp {
                        assert_eq!(
                            destination.warped_agent_input(PANE).unwrap().consumed,
                            !matches!(case, "draft" | "unfinished_write" | "destination_input")
                        );
                        (destination, messages, writes) = warp(&mut destination);
                    }
                    let mut completion = hook(parent_hook);
                    if case == "conversation" {
                        completion.envelope.session_id = Some("different".into());
                    }
                    if case == "unverified" {
                        completion.codex_mut().hooks_ready = (Some(false)).into();
                    }
                    report(&mut destination, completion);
                    assert_eq!(
                        destination.agent_status_for_test().ready,
                        case == "consumed",
                        "{case}, whole_tab={whole_tab}, rewarp={rewarp}, parent_hook={parent_hook}"
                    );
                    if matches!(case, "draft" | "unfinished_write" | "destination_input") {
                        report(&mut destination, hook("SessionStart"));
                        assert_eq!(
                            destination.agent_status_for_test().not_ready_reason,
                            Some(NotReadyReason::UnconsumedInput)
                        );
                    }
                    if case == "consumed" {
                        assert_eq!(
                            destination
                                .agent_status_for_test()
                                .agent
                                .session_id
                                .as_deref(),
                            Some("conversation")
                        );
                        destination.agent_control_with_clear(prompt(false), CLIENT, &writes);
                        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
                        destination.refresh_agent_controls();
                        report(
                            &mut destination,
                            with_fields(
                                &(hook("UserPromptSubmit")),
                                json!({
                                    "turn_id": "next-turn",
                                }),
                            ),
                        );
                        assert_eq!(
                            replies(&messages, CLIENT).pop().unwrap().outcome,
                            AgentOutcome::Submitted
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn warp_replay_restores_paste_mode_and_buffered_output_wins() {
    for enabled in [false, true] {
        for contents in [None, Some(String::new()), Some("screen\x1b[?2004h".into())] {
            for buffered in [None, Some(false), Some(true)] {
                let (mut screen, _held1, _held2) = setup("codex");
                let bytes = crate::screen::warp_ops::warp_replay(
                    contents.clone(),
                    enabled,
                    match buffered {
                        None => vec![],
                        Some(true) => b"\x1b[?2004h".to_vec(),
                        Some(false) => b"\x1b[?2004l".to_vec(),
                    },
                );
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .handle_pty_bytes(TerminalId::new(7), bytes)
                    .unwrap();
                assert_eq!(
                    screen
                        .tab_containing_pane(PANE)
                        .unwrap()
                        .get_pane_with_id(PANE)
                        .unwrap()
                        .terminal()
                        .unwrap()
                        .supports_bracketed_paste(),
                    buffered.unwrap_or(enabled)
                );
            }
        }
    }
}

const PROMPT_CLEAR_SPACE: &[u8] = b"\x1b[200~ \x1b[201~";

/// Clears a working Claude's draft without the Ctrl-C that would interrupt it.
fn kill_lines() -> Vec<u8> {
    [[0x15; 16], [0x0b; 16]].concat()
}

#[test]
fn prompt_automatically_replaces_idle_drafts() {
    for kind in ["claude", "codex", "pi", "agy", "muse"] {
        for draft in ["recent", "existing", "stale-empty", "unknown", "multiline"] {
            for preserve in [false, true] {
                let (mut screen, messages, writes) = setup(kind);
                report_kind(&mut screen, kind, hook("SessionStart"));
                let now = Instant::now();
                if matches!(draft, "recent" | "stale-empty" | "unknown") {
                    screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
                    finish_paste(&writes);
                }
                if draft != "unknown" && matches!(kind, "claude" | "codex" | "pi") {
                    draft_frame(
                        &mut screen,
                        kind,
                        match draft {
                            "stale-empty" => "",
                            "multiline" => "old\nsecond line",
                            _ => "old",
                        },
                        0,
                        now,
                    );
                }
                let mut request = prompt(false);
                if let AgentRequest::Prompt { preserve_draft, .. } = &mut request {
                    *preserve_draft = preserve;
                }
                screen.agent_control_at(
                    request,
                    crate::screen::agent_control::Reply::Client(CLIENT),
                    now,
                );
                // No rendered acknowledgement of the marker or empty composer is needed.
                screen.refresh_agent_controls_at(now + Duration::from_millis(1));
                let bytes = finish_paste(&writes);
                assert_eq!(
                    bytes,
                    PROMPT_CLEAR_SPACE,
                    "{kind}/{draft}: {bytes:?}, {:?}",
                    replies(&messages, CLIENT)
                );
                screen.refresh_agent_controls_at(now + Duration::from_millis(2));
                let now = if kind == "pi" {
                    assert!(finish_paste(&writes).is_empty());
                    screen.refresh_agent_controls_at(now + Duration::from_millis(601));
                    assert!(finish_paste(&writes).is_empty());
                    screen.refresh_agent_controls_at(now + Duration::from_millis(602));
                    now + Duration::from_millis(600)
                } else {
                    now
                };
                assert_eq!(finish_paste(&writes), [3]);
                screen.refresh_agent_controls_at(now + Duration::from_millis(3));
                screen.refresh_agent_controls_at(now + Duration::from_millis(252));
                assert!(
                    finish_paste(&writes).is_empty(),
                    "clear must settle before delivery"
                );
                screen.refresh_agent_controls_at(now + Duration::from_millis(253));
                assert_eq!(
                    finish_paste(&writes),
                    b"\x1b[200~review\x1b[201~",
                    "{kind}/{draft}"
                );
                assert!(replies(&messages, CLIENT).is_empty());
                screen.refresh_agent_controls_at(now + Duration::from_millis(254));
                screen.refresh_agent_controls_at(now + Duration::from_secs(1));
                assert_eq!(finish_paste(&writes), b"\r");
                screen.refresh_agent_controls_at(now + Duration::from_secs(2));
                assert!(finish_paste(&writes).is_empty());
                assert!(
                    replies(&messages, CLIENT).is_empty(),
                    "writes do not acknowledge a prompt"
                );
                report_kind(&mut screen, kind, hook("UserPromptSubmit"));
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Submitted, "{kind}/{draft}");
                assert!(response.acknowledged);
            }
        }
    }
}

/// A freshly spawned agent reports its conversation first; the plugin keeping its run history
/// binds the derived `<kind>:<conversation>` run ID moments later, which can land while a prompt
/// is already preparing (Agenda 67: Claude prompts failed with `target_changed`).
#[test]
fn first_derived_run_id_binding_before_or_during_prompt_preparation_delivers() {
    for kind in ["codex", "claude"] {
        for binding in ["before", "marker", "clearing", "padded"] {
            let (mut screen, messages, writes) = setup(kind);
            let session = if binding == "padded" {
                " conversation "
            } else {
                "conversation"
            };
            let report = |name| with_fields(&hook(name), json!({ "session_id": session }));
            report_kind(&mut screen, kind, report("SessionStart"));
            let original = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            assert_eq!(original.run_id, None);
            assert_eq!(original.session_id.as_deref(), Some(session));
            let mut bound = original.clone();
            bound.run_id = Some(format!("{kind}:conversation"));
            if binding == "before" {
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .set_pane_agent(PANE, Some(bound.clone()));
            }
            let now = Instant::now();
            screen.agent_control_at(
                prompt(false),
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            let marker = finish_paste(&writes);
            assert_eq!(marker, PROMPT_CLEAR_SPACE);
            if binding == "clearing" {
                screen.refresh_agent_controls_at(now + Duration::from_millis(1));
                assert_eq!(finish_paste(&writes), [3]);
            }
            let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .set_pane_agent(PANE, Some(bound));
            assert_eq!(
                screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
                revision
            );
            if binding != "clearing" {
                screen.refresh_agent_controls_at(now + Duration::from_millis(1));
                assert_eq!(finish_paste(&writes), [3], "{kind}/{binding}");
            }
            screen.refresh_agent_controls_at(now + Duration::from_millis(2));
            screen.refresh_agent_controls_at(now + Duration::from_millis(252));
            assert_eq!(
                finish_paste(&writes),
                b"\x1b[200~review\x1b[201~",
                "{kind}/{binding}: {:?}",
                replies(&messages, CLIENT)
            );
            screen.refresh_agent_controls_at(now + Duration::from_millis(253));
            screen.refresh_agent_controls_at(now + Duration::from_secs(1));
            assert_eq!(finish_paste(&writes), b"\r");
            report_kind(&mut screen, kind, report("UserPromptSubmit"));
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                AgentOutcome::Submitted,
                "{kind}/{binding}"
            );
            assert_eq!(
                response.prompt_delivery,
                Some(yinz_types::agent::control::PromptDelivery::Started)
            );
            assert!(response.acknowledged);
        }
    }
}

#[test]
fn prompt_preparation_pins_identity_and_retains_unsent_failures() {
    use yinz_types::agent::control::PromptDelivery;
    for kind in ["codex", "claude"] {
        let other_kind = if kind == "codex" { "claude" } else { "codex" };
        for stage in ["marker", "clearing"] {
            for change in [
                // A run ID derived from some other conversation.
                "noncanonical",
                // Another provider's derivation for the same conversation.
                "foreign",
                // A fallback ID that is not derived from the conversation at all.
                "fallback",
                "replacement",
                "removal",
                "provider",
                "conversation",
                // A real replacement: new conversation with its own derived run ID.
                "rebound",
                "missing",
                "input",
            ] {
                let (mut screen, messages, writes) = setup(kind);
                report_kind(&mut screen, kind, hook("SessionStart"));
                let mut original = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
                if matches!(change, "replacement" | "removal") {
                    original.run_id = Some(format!("{kind}:conversation"));
                }
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .set_pane_agent(PANE, Some(original.clone()));
                let now = Instant::now();
                let mut request = prompt(false);
                if let AgentRequest::Prompt { submission_id, .. } = &mut request {
                    *submission_id = Some("identity-check".into());
                }
                screen.agent_control_at(
                    request,
                    crate::screen::agent_control::Reply::Client(CLIENT),
                    now,
                );
                finish_paste(&writes);
                if stage == "clearing" {
                    screen.refresh_agent_controls_at(now + Duration::from_millis(1));
                    assert_eq!(finish_paste(&writes), [3]);
                }
                let mut changed = original.clone();
                match change {
                    "noncanonical" | "replacement" => {
                        changed.run_id = Some(format!("{kind}:other"))
                    },
                    "foreign" => changed.run_id = Some(format!("{other_kind}:conversation")),
                    "fallback" => changed.run_id = Some(format!("{kind}:pane:7:1")),
                    "removal" => changed.run_id = None,
                    "provider" => changed.kind = other_kind.into(),
                    "conversation" => changed.session_id = Some("other".into()),
                    "rebound" => {
                        changed.session_id = Some("other".into());
                        changed.run_id = Some(format!("{kind}:other"));
                    },
                    "input" => {
                        screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2))
                    },
                    _ => {},
                }
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .set_pane_agent(PANE, (change != "missing").then_some(changed));
                screen.refresh_agent_controls_at(now + Duration::from_millis(2));
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    response.outcome,
                    match change {
                        "missing" => AgentOutcome::StatusUnavailable,
                        "input" => AgentOutcome::Interrupted,
                        _ => AgentOutcome::TargetChanged,
                    },
                    "{kind}/{stage}/{change}"
                );
                assert_eq!(response.prompt_delivery, Some(PromptDelivery::NotSent));
                assert!(!response.acknowledged);
                assert!(response.turn_id.is_none());
                // Restore status only to retrieve the retained result; never retry preparation.
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .set_pane_agent(PANE, Some(original));
                screen.agent_control(
                    AgentRequest::WaitTurn {
                        pane_id: PANE,
                        expected_session_id: Some("conversation".into()),
                        submission_id: "identity-check".into(),
                        timeout_ms: 1000,
                    },
                    CLIENT,
                );
                let retained = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(retained.outcome, response.outcome);
                assert_eq!(retained.prompt_delivery, response.prompt_delivery);
                screen.refresh_agent_controls_at(now + Duration::from_secs(1));
                let remaining = finish_paste(&writes);
                assert!(remaining.is_empty() || (change == "input" && remaining == b"x"));
            }
        }
    }
}

/// Once the derived run ID is accepted it is pinned: a later change to it still fails closed.
#[test]
fn accepted_derived_run_id_is_pinned_for_later_stages() {
    for kind in ["codex", "claude"] {
        for change in ["replacement", "removal"] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            let original = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            assert_eq!(original.run_id, None);
            let now = Instant::now();
            screen.agent_control_at(
                prompt(false),
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            finish_paste(&writes);
            let mut bound = original.clone();
            bound.run_id = Some(format!("{kind}:conversation"));
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .set_pane_agent(PANE, Some(bound.clone()));
            screen.refresh_agent_controls_at(now + Duration::from_millis(1));
            assert_eq!(finish_paste(&writes), [3], "{kind}/{change}");
            let mut changed = bound;
            changed.run_id = (change == "replacement").then(|| format!("{kind}:other"));
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .set_pane_agent(PANE, Some(changed));
            screen.refresh_agent_controls_at(now + Duration::from_millis(2));
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                AgentOutcome::TargetChanged,
                "{kind}/{change}"
            );
            screen.refresh_agent_controls_at(now + Duration::from_secs(1));
            assert!(finish_paste(&writes).is_empty(), "{kind}/{change}");
        }
    }
}

#[test]
fn pi_prompt_clear_waits_after_marker_delivery_and_honors_cancellation() {
    for cancellation in ["none", "typing", "timeout"] {
        let (mut screen, messages, writes) = setup("pi");
        report_kind(&mut screen, "pi", hook("SessionStart"));
        let now = Instant::now();
        let mut request = prompt(false);
        if cancellation == "timeout"
            && let AgentRequest::Prompt { timeout_ms, .. } = &mut request
        {
            *timeout_ms = 1500;
        }
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        // Queue time does not count: the marker is still awaiting writer acknowledgement.
        screen.refresh_agent_controls_at(now + Duration::from_millis(1000));
        let marker = finish_paste(&writes);
        assert_eq!(marker, PROMPT_CLEAR_SPACE);
        screen.refresh_agent_controls_at(now + Duration::from_millis(1000));
        assert!(finish_paste(&writes).is_empty());
        if cancellation == "typing" {
            screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
            assert_eq!(finish_paste(&writes), b"x");
        }
        screen.refresh_agent_controls_at(now + Duration::from_millis(1599));
        assert!(finish_paste(&writes).is_empty());
        screen.refresh_agent_controls_at(now + Duration::from_millis(1600));
        if cancellation == "none" {
            assert_eq!(finish_paste(&writes), [3]);
        } else {
            assert!(finish_paste(&writes).is_empty());
            assert!(!screen.clearing_draft(PANE));
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                if cancellation == "typing" {
                    AgentOutcome::Interrupted
                } else {
                    AgentOutcome::TimedOut
                }
            );
        }
    }
}

#[test]
fn pi_prompt_clear_is_spaced_after_new_or_cancelled_clear() {
    for cancelled in [false, true] {
        let (mut screen, messages, writes) = setup("pi");
        report_kind(&mut screen, "pi", hook("SessionStart"));
        let now = Instant::now();
        let mut request = prompt(false);
        if let AgentRequest::Prompt { prompt, .. } = &mut request {
            *prompt = "/new".into();
        }
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        finish_paste(&writes);
        screen.refresh_agent_controls_at(now);
        let first_clear = now + Duration::from_millis(600);
        screen.refresh_agent_controls_at(first_clear);
        assert_eq!(finish_paste(&writes), [3]);
        let retry_at = if cancelled {
            screen.detach_agent_controls(CLIENT);
            screen.refresh_agent_controls_at(first_clear);
            assert!(finish_paste(&writes).is_empty());
            first_clear
        } else {
            screen.refresh_agent_controls_at(first_clear);
            screen.refresh_agent_controls_at(first_clear + Duration::from_millis(250));
            assert_eq!(finish_paste(&writes), b"/new");
            screen.refresh_agent_controls_at(first_clear + Duration::from_millis(250));
            let submitted = first_clear + Duration::from_millis(350);
            screen.refresh_agent_controls_at(submitted);
            assert_eq!(finish_paste(&writes), b"\r");
            screen.refresh_agent_controls_at(submitted);
            report_kind(&mut screen, "pi", hook("SessionEnd"));
            report_kind(&mut screen, "pi", clear_start());
            assert!(screen.agent_status_for_test().ready);
            submitted
        };
        replies(&messages, CLIENT);
        screen.agent_control_at(
            prompt(false),
            crate::screen::agent_control::Reply::Client(CLIENT),
            retry_at,
        );
        let marker = finish_paste(&writes);
        assert_eq!(marker, PROMPT_CLEAR_SPACE);
        screen.refresh_agent_controls_at(retry_at);
        screen.refresh_agent_controls_at(retry_at + Duration::from_millis(599));
        assert!(finish_paste(&writes).is_empty());
        let second_clear = retry_at + Duration::from_millis(600);
        screen.refresh_agent_controls_at(second_clear);
        assert_eq!(finish_paste(&writes), [3]);
        assert!(second_clear.duration_since(first_clear) > Duration::from_millis(500));
        screen.refresh_agent_controls_at(second_clear);
        screen.refresh_agent_controls_at(second_clear + Duration::from_millis(250));
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    }
}

#[test]
fn automatic_draft_clear_validates_before_writing() {
    for kind in ["claude", "codex", "pi"] {
        for invalid in [
            "empty",
            "control",
            "command",
            "timeout",
            "id",
            "conversation",
        ] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            draft_frame(&mut screen, kind, "old", 3, Instant::now());
            let mut request = prompt(false);
            if let AgentRequest::Prompt {
                prompt,
                timeout_ms,
                submission_id,
                expected_session_id,
                ..
            } = &mut request
            {
                match invalid {
                    "empty" => *prompt = " ".into(),
                    "control" => *prompt = "\x03".into(),
                    "command" => *prompt = "/help".into(),
                    "timeout" => *timeout_ms = 0,
                    "id" => *submission_id = Some("".into()),
                    _ => *expected_session_id = Some("other".into()),
                }
            }
            screen.agent_control(request, CLIENT);
            assert_eq!(replies(&messages, CLIENT).len(), 1, "{kind}/{invalid}");
            assert!(finish_paste(&writes).is_empty(), "{kind}/{invalid}");
            assert!(!screen.clearing_draft(PANE));
        }
    }
}

#[test]
fn automatic_draft_clear_cancellation_retains_result_and_drains_writer() {
    for race in ["typing", "disconnect", "timeout", "replacement", "writer"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        draft_frame(&mut screen, "codex", "draft", 5, now);
        let mut request = prompt(false);
        if let AgentRequest::Prompt { submission_id, .. } = &mut request {
            *submission_id = Some("auto-clear".into());
        }
        screen.agent_control_at(
            request.clone(),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        screen.agent_control(request, ClientId::new(2));
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Rejected
        );
        match race {
            "typing" => screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2)),
            "disconnect" => screen.detach_agent_controls(CLIENT),
            "replacement" => screen.invalidate_agent_lifecycle(PANE, "test"),
            "writer" => {
                for (instruction, _) in writes.try_iter() {
                    if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
                        completion.set_error_message("test writer failure".into());
                    }
                }
            },
            _ => {},
        }
        let later = now + Duration::from_secs(if race == "timeout" { 31 } else { 1 });
        screen.refresh_agent_controls_at(later);
        if race != "writer" {
            assert!(screen.clearing_draft(PANE), "{race}");
            let status = screen.agent_status(PANE, None).unwrap();
            assert!(!status.ready);
            assert_eq!(status.not_ready_reason, Some(NotReadyReason::ClearingDraft));
        }
        finish_paste(&writes);
        screen.refresh_agent_controls_at(later);
        assert!(!screen.clearing_draft(PANE));
        assert!(finish_paste(&writes).is_empty(), "no delivery after {race}");
        if race != "replacement" {
            screen.agent_control(
                AgentRequest::WaitTurn {
                    pane_id: PANE,
                    expected_session_id: None,
                    submission_id: "auto-clear".into(),
                    timeout_ms: 1000,
                },
                ClientId::new(3),
            );
            let result = replies(&messages, ClientId::new(3)).pop().unwrap();
            assert!(!result.acknowledged);
            assert_eq!(
                result.prompt_delivery,
                Some(yinz_types::agent::control::PromptDelivery::NotSent)
            );
            assert_ne!(
                screen.agent_status(PANE, None).unwrap().not_ready_reason,
                Some(NotReadyReason::ClearingDraft)
            );
            assert_eq!(
                result.outcome,
                match race {
                    "timeout" => AgentOutcome::TimedOut,
                    "writer" => AgentOutcome::Failed,
                    _ => AgentOutcome::Interrupted,
                },
                "{race}"
            );
        }
    }
}

#[test]
fn automatic_draft_clear_and_prompt_share_the_deadline_and_submission() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    let now = Instant::now();
    draft_frame(&mut screen, "claude", "old", 3, now);
    let mut request = prompt(false);
    if let AgentRequest::Prompt {
        submission_id,
        timeout_ms,
        ..
    } = &mut request
    {
        *submission_id = Some("shared-deadline".into());
        *timeout_ms = 500;
    }
    screen.agent_control_at(
        request.clone(),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    let bytes = finish_paste(&writes);
    let marker = std::str::from_utf8(&bytes)
        .unwrap()
        .strip_prefix("\x1b[200~")
        .unwrap()
        .strip_suffix("\x1b[201~")
        .unwrap();
    draft_frame(
        &mut screen,
        "claude",
        marker,
        marker.len(),
        now + Duration::from_millis(1),
    );
    screen.refresh_agent_controls_at(now + Duration::from_millis(2));
    assert_eq!(finish_paste(&writes), [3]);
    draft_frame(&mut screen, "claude", "", 0, now + Duration::from_millis(3));
    screen.refresh_agent_controls_at(now + Duration::from_millis(4));
    screen.refresh_agent_controls_at(now + Duration::from_millis(254));
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    screen.refresh_agent_controls_at(now + Duration::from_millis(255));
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::TimedOut);
    assert_eq!(result.submission_id.as_deref(), Some("shared-deadline"));
    assert!(!result.acknowledged);
    assert!(
        finish_paste(&writes).is_empty(),
        "deadline prevents Enter after clearing"
    );
    screen.agent_control(request, ClientId::new(2));
    let duplicate = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(duplicate.outcome, AgentOutcome::Rejected);
    assert!(duplicate.message.unwrap().contains("already retained"));
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn disconnect_before_prompt_delivery_finishes_cancels_enter() {
    for drained in [false, true] {
        let (mut screen, _messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control(prompt(false), CLIENT);
        if drained {
            finish_paste(&writes);
            screen.refresh_agent_controls();
        }
        screen.detach_agent_controls(CLIENT);
        finish_paste(&writes);
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(1));
        assert!(finish_paste(&writes).is_empty(), "disconnect cancels Enter");
        assert!(
            !screen.agent_status_for_test().ready,
            "unconsumed paste retains ownership"
        );
    }
}

fn visibility(suppressed: bool, conversation: Option<&str>) -> AgentRequest {
    let expected_session_id = conversation.map(str::to_owned);
    if suppressed {
        AgentRequest::Hide {
            pane_id: PANE,
            expected_session_id,
        }
    } else {
        AgentRequest::Show {
            pane_id: PANE,
            expected_session_id,
        }
    }
}

#[test]
fn suppressed_support_probe_confirms_the_exact_token() {
    let (mut screen, messages, _writes) = setup("bash");
    screen.agent_control(AgentRequest::SpawnSuppressedSupport, CLIENT);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Ok);
    assert_eq!(response.output.as_deref(), Some("agent-suppressed-v1"));
}

#[test]
fn agent_hide_rejects_the_last_selectable_pane_before_settlement() {
    for placement in [
        NewPanePlacement::default(),
        NewPanePlacement::Floating(None),
    ] {
        for companion in ["absent", "nonselectable", "pending", "closing", "overlay"] {
            for guarded in [false, true] {
                let (mut screen, messages, _writes) = setup_with_placement(
                    "codex",
                    PaneTarget::Local,
                    Size { cols: 80, rows: 24 },
                    placement.clone(),
                );
                report(&mut screen, hook("SessionStart"));
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                let original = PaneId::Terminal(TerminalId::new(1));
                if companion == "nonselectable" {
                    tab.set_pane_selectable(original, false);
                } else {
                    tab.close_pane(original, false, None);
                }
                let other_tab = TabId::new(1);
                match companion {
                    "pending" => {
                        screen
                            .new_tab(other_tab, (vec![], vec![]), None, None)
                            .unwrap();
                        let tab = screen.core.tabs.get_mut(&other_tab).unwrap();
                        tab.new_pane(
                            PaneId::Terminal(TerminalId::new(9)),
                            None,
                            None,
                            false,
                            false,
                            NewPanePlacement::default(),
                            None,
                            None,
                        )
                        .unwrap();
                        assert!(tab.is_pending() && tab.has_selectable_panes());
                    },
                    "closing" => {
                        new_tab(&mut screen, 9, other_tab);
                        screen.core.deferred_tab_closes.insert(other_tab);
                    },
                    "overlay" => {
                        tab.new_pane(
                            PaneId::Terminal(TerminalId::new(9)),
                            None,
                            None,
                            false,
                            false,
                            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
                            Some(CLIENT),
                            None,
                        )
                        .unwrap();
                    },
                    _ => {},
                }
                screen
                    .focus_pane_with_id(PANE, false, false, CLIENT)
                    .unwrap();
                screen.set_quit_notice(PluginId::new(8), None, guarded);
                let (to_pty, pty) = channels::unbounded();
                screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
                screen
                    .core
                    .tabs
                    .get_mut(&TabId::new(0))
                    .unwrap()
                    .senders_mut()
                    .to_pty = screen.core.bus.senders.to_pty.clone();

                for (conversation, outcome) in [
                    ("conversation", AgentOutcome::Rejected),
                    ("other", AgentOutcome::TargetChanged),
                ] {
                    screen.agent_control(visibility(true, Some(conversation)), CLIENT);
                    let response = replies(&messages, CLIENT).pop().unwrap();
                    assert_eq!(
                        response.outcome, outcome,
                        "{placement:?}, {companion}, guard {guarded}"
                    );
                    if outcome == AgentOutcome::Rejected {
                        assert_eq!(
                            response.message.as_deref(),
                            Some("cannot hide the session's last selectable pane")
                        );
                    }
                    screen.settle_tabs().unwrap();
                    let info = screen.get_pane_info(PANE).unwrap();
                    assert!(!info.focus.is_suppressed && !info.process.exited);
                    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
                    assert_eq!(
                        screen.core.tabs[&TabId::new(0)].get_active_pane_id(CLIENT),
                        Some(PANE)
                    );
                    assert_eq!(
                        screen.core.tabs.len(),
                        if companion == "pending" { 2 } else { 1 }
                    );
                    assert!(
                        screen.core.replacement_tab.is_none() && !screen.core.replacement_pending
                    );
                    assert!(pty.try_iter().all(|(instruction, _)| match instruction {
                        PtyInstruction::ClosePane(id, _) => id != PANE,
                        PtyInstruction::CloseTab(ids) => !ids.contains(&PANE),
                        _ => true,
                    }));
                }
            }
        }
    }
}

#[test]
fn agent_hide_with_another_selectable_pane_survives_settlement() {
    for placement in [
        NewPanePlacement::default(),
        NewPanePlacement::Floating(None),
    ] {
        for destination in ["tiled", "floating", "tab"] {
            let (mut screen, messages, _writes) = setup_with_placement(
                "codex",
                PaneTarget::Local,
                Size { cols: 80, rows: 24 },
                placement.clone(),
            );
            report(&mut screen, hook("SessionStart"));
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.close_pane(PaneId::Terminal(TerminalId::new(1)), false, None);
            let survivor = PaneId::Terminal(TerminalId::new(9));
            let destination_tab = if destination == "tab" {
                new_tab(&mut screen, 9, TabId::new(1));
                TabId::new(1)
            } else {
                tab.new_pane(
                    survivor,
                    None,
                    None,
                    false,
                    false,
                    if destination == "floating" {
                        NewPanePlacement::Floating(None)
                    } else {
                        NewPanePlacement::default()
                    },
                    Some(CLIENT),
                    None,
                )
                .unwrap();
                TabId::new(0)
            };
            screen
                .focus_pane_with_id(PANE, false, false, CLIENT)
                .unwrap();
            let (to_pty, pty) = channels::unbounded();
            screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
            screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .senders_mut()
                .to_pty = screen.core.bus.senders.to_pty.clone();
            for _ in 0..2 {
                screen.agent_control(visibility(true, Some("conversation")), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    response.outcome,
                    AgentOutcome::Ok,
                    "{placement:?}, {destination}"
                );
                screen.settle_tabs().unwrap();
                let info = screen.get_pane_info(PANE).unwrap();
                assert!(info.focus.is_suppressed && !info.process.exited);
                assert!(info.process.agent.is_some());
                assert_eq!(screen.tab_id_containing_pane(PANE), Some(TabId::new(0)));
                assert_eq!(screen.core.active_tab_ids[&CLIENT], destination_tab);
                assert_eq!(
                    screen.core.tabs[&destination_tab].get_active_pane_id(CLIENT),
                    Some(survivor)
                );
                assert!(pty.try_recv().is_err());
            }
        }
    }
}

#[test]
fn agent_show_restores_an_overlay_hidden_through_the_screen_instruction() {
    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let received = Watched::new(vec![]);
    let receiver = mock.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(received, ServerInstruction::KillSession, receiver);
    let screen_thread = mock.run(None, vec![]);
    let send = |instruction| mock.to_screen.send(instruction).unwrap();
    let pane_info = || {
        let (tx, rx) = channels::bounded(1);
        send(ScreenInstruction::GetPaneInfo {
            pane_id: PANE,
            response_channel: tx,
        });
        rx.recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .unwrap()
    };
    let focused_pane = || {
        let (tx, rx) = channels::bounded(1);
        send(ScreenInstruction::GetFocusedPaneInfo {
            client_id: CLIENT,
            response_channel: tx,
        });
        rx.recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
    };
    send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
        pane_id: PANE,
        initial_pane_title: None,
        hold_for_command: None,
        invoked_with: Some(Run::Command(RunCommand {
            command: PathBuf::from("env"),
            args: vec![
                format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
                "codex".into(),
            ],
            ..Default::default()
        })),
        new_pane_placement: NewPanePlacement::Overlay(OverlayPlacement::dismissible(Some(
            FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Fixed(2)),
                y: Some(PercentOrFixed::Fixed(3)),
                width: Some(PercentOrFixed::Fixed(40)),
                height: Some(PercentOrFixed::Fixed(12)),
                ..Default::default()
            },
        ))),
        start_suppressed: false,
        client_or_tab_index: ClientTabIndexOrPaneId::ClientId(CLIENT),
        completion_tx: None,
        set_blocking: false,
    })));
    send(ScreenInstruction::FocusPaneWithId(
        PaneId::Terminal(TerminalId::new(0)),
        false,
        false,
        CLIENT,
        None,
    ));
    let before = pane_info();
    assert!(!before.focus.is_suppressed);
    let focus = focused_pane();
    assert_eq!(
        focus,
        yinz_types::data::GetFocusedPaneInfoResponse::Ok {
            tab_id: TabId::new(0),
            pane_id: PaneId::Terminal(TerminalId::new(0)),
        }
    );
    send(ScreenInstruction::SuppressPane(PANE, CLIENT));
    assert!(pane_info().focus.is_suppressed);

    let (tx, rx) = std::sync::mpsc::channel();
    send(ScreenInstruction::AgentControlReply(
        visibility(false, None),
        tx,
    ));
    let response = rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    assert_eq!(response.outcome, AgentOutcome::Ok, "{response:?}");
    assert!(!response.agents[0].is_suppressed);
    assert_eq!(pane_info(), before);
    assert_eq!(focused_pane(), focus);
    mock.teardown(vec![screen_thread, server_thread]);
}

#[test]
fn agent_overlay_hide_show_preserves_ownership_placement_and_client_focus() {
    let placement = OverlayPlacement::dismissible(Some(FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(2)),
        y: Some(PercentOrFixed::Fixed(3)),
        width: Some(PercentOrFixed::Fixed(40)),
        height: Some(PercentOrFixed::Fixed(12)),
        ..Default::default()
    }));
    let (mut screen, messages, _writes) = setup_with_placement(
        "codex",
        PaneTarget::Local,
        Size { cols: 80, rows: 24 },
        NewPanePlacement::Overlay(placement.clone()),
    );
    report(&mut screen, hook("SessionStart"));
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    let shell = PaneId::Terminal(TerminalId::new(1));
    for client in [CLIENT, other] {
        tab.focus_pane_with_id(shell, false, false, client).unwrap();
    }
    let geom = tab.get_pane_with_id(PANE).unwrap().position_and_size();
    let active_tabs = screen.core.active_tab_ids.clone();
    for suppressed in [true, true, false, false, true, false] {
        screen.agent_control(visibility(suppressed, Some("conversation")), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Ok, "{response:?}");
        assert_eq!(response.agents[0].is_suppressed, suppressed);
        let tab = screen.tab_containing_pane(PANE).unwrap();
        assert!(tab.pane_is_overlay(PANE));
        assert_eq!(tab.overlays_are_rendered(), !suppressed);
        assert_eq!(tab.overlay_placement_for(PANE), Some(placement.clone()));
        assert_eq!(
            tab.get_pane_with_id(PANE).unwrap().position_and_size(),
            geom
        );
        assert_eq!(screen.core.active_tab_ids, active_tabs);
        for client in [CLIENT, other] {
            assert_eq!(tab.get_active_pane_id(client), Some(shell));
        }
    }
}

#[test]
fn agent_show_rejects_hidden_modals_without_changing_client_focus_or_tabs() {
    for separate_tabs in [false, true] {
        let (mut screen, messages, _writes) = setup_with_placement(
            "codex",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::Overlay(OverlayPlacement::modal(Some(
                FloatingPaneCoordinates::default(),
            ))),
        );
        report(&mut screen, hook("SessionStart"));
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        if separate_tabs {
            new_tab(&mut screen, 9, TabId::new(1));
        }
        for hidden in [false, true] {
            if hidden {
                screen.agent_control(visibility(true, Some("conversation")), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            }
            let before = screen.get_pane_info(PANE).unwrap();
            assert_eq!(before.focus.is_suppressed, hidden);
            let placement = screen
                .tab_containing_pane(PANE)
                .unwrap()
                .overlay_placement_for(PANE);
            let active_tabs = screen.core.active_tab_ids.clone();
            let focus = [CLIENT, other].map(|client| screen.active_pane_id(client));
            assert_eq!(
                focus,
                [
                    Some(if separate_tabs {
                        PaneId::Terminal(TerminalId::new(9))
                    } else if hidden {
                        PaneId::Terminal(TerminalId::new(1))
                    } else {
                        PANE
                    }),
                    Some(if hidden {
                        PaneId::Terminal(TerminalId::new(1))
                    } else {
                        PANE
                    }),
                ]
            );

            screen.agent_control(visibility(false, Some("conversation")), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                if hidden {
                    AgentOutcome::Rejected
                } else {
                    AgentOutcome::Ok
                },
                "{response:?}"
            );
            assert_eq!(response.agents[0].is_suppressed, hidden);
            if hidden {
                assert_eq!(
                    response.message.as_deref(),
                    Some("cannot show a hidden modal overlay without changing focus; use overlay navigation to show it")
                );
            }
            for settle in [false, true] {
                if settle {
                    screen.settle_tabs().unwrap();
                }
                assert_eq!(screen.get_pane_info(PANE).unwrap(), before);
                let tab = screen.tab_containing_pane(PANE).unwrap();
                assert_eq!(tab.overlay_placement_for(PANE), placement);
                assert_eq!(tab.overlays_are_rendered(), !hidden);
                assert_eq!(screen.core.active_tab_ids, active_tabs);
                assert_eq!(
                    [CLIENT, other].map(|client| screen.active_pane_id(client)),
                    focus
                );
            }
        }
    }
}

#[test]
fn agent_hide_retained_multipane_requires_a_destination_outside_its_container() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};

    for destination in ["absent", "tiled", "floating", "tab"] {
        let (mut screen, messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let children = [PaneId::Terminal(TerminalId::new(1)), PANE];
        let placement = OverlayPlacement::dismissible(Some(FloatingPaneCoordinates::default()));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.create_multipane(
            children,
            MultipaneSplit {
                direction: MultipaneDirection::LeftRight,
                ratio: 5000,
            },
            0,
            placement.clone(),
        )
        .unwrap();
        assert_eq!(tab.get_selectable_tiled_panes_count(), 0);
        assert!(tab.has_selectable_panes());
        let container = tab.multipane_info(PANE).unwrap();
        let survivor = PaneId::Terminal(TerminalId::new(9));
        let destination_tab = if destination == "tab" {
            new_tab(&mut screen, 9, TabId::new(1));
            TabId::new(1)
        } else {
            if destination != "absent" {
                tab.new_pane(
                    survivor,
                    None,
                    None,
                    false,
                    false,
                    if destination == "floating" {
                        NewPanePlacement::Floating(None)
                    } else {
                        NewPanePlacement::default()
                    },
                    Some(CLIENT),
                    None,
                )
                .unwrap();
            }
            tab.focus_pane_with_id(PANE, false, false, CLIENT).unwrap();
            TabId::new(0)
        };
        let (to_pty, pty) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .senders_mut()
            .to_pty = screen.core.bus.senders.to_pty.clone();
        let hidden = destination != "absent";
        for _ in 0..2 {
            screen.agent_control(visibility(true, Some("conversation")), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                if hidden {
                    AgentOutcome::Ok
                } else {
                    AgentOutcome::Rejected
                },
                "{destination}: {response:?}"
            );
            assert_eq!(response.agents[0].is_suppressed, hidden);
            if !hidden {
                assert_eq!(
                    response.message.as_deref(),
                    Some("cannot hide the session's last selectable pane")
                );
            }
            screen.settle_tabs().unwrap();
            let tab = screen.tab_containing_pane(PANE).unwrap();
            assert_eq!(tab.id(), TabId::new(0));
            assert_eq!(tab.multipane_info(PANE), Some(container.clone()));
            for child in children {
                let info = tab.get_pane_info(child).unwrap();
                assert_eq!(info.focus.is_suppressed, hidden, "{destination}: {child}");
                assert!(!info.process.exited);
                assert_eq!(tab.overlay_placement_for(child), Some(placement.clone()));
            }
            assert_eq!(screen.core.active_tab_ids[&CLIENT], destination_tab);
            assert_eq!(
                screen.active_pane_id(CLIENT),
                Some(if hidden { survivor } else { PANE })
            );
            assert_eq!(
                screen.core.tabs.len(),
                if destination == "tab" { 2 } else { 1 }
            );
            assert!(screen.core.replacement_tab.is_none() && !screen.core.replacement_pending);
            assert!(pty.try_recv().is_err());
        }
    }
}

#[test]
fn agent_hide_checks_the_stack_sibling_that_suppression_will_promote() {
    let previous = PaneId::Terminal(TerminalId::new(1));
    let next = PaneId::Terminal(TerminalId::new(8));
    for has_next in [false, true] {
        for selectable in [false, true] {
            let (mut screen, messages, _writes) = setup_with_placement(
                "codex",
                PaneTarget::Local,
                Size { cols: 80, rows: 24 },
                NewPanePlacement::Stacked {
                    pane_id_to_stack_under: Some(previous),
                    borderless: None,
                },
            );
            report(&mut screen, hook("SessionStart"));
            screen.core.stacked_pane_list.set(true);
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.sync_stacked_pane_list_mode();
            if has_next {
                tab.new_pane(
                    next,
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Stacked {
                        pane_id_to_stack_under: Some(PANE),
                        borderless: None,
                    },
                    Some(CLIENT),
                    None,
                )
                .unwrap();
            }
            tab.focus_pane_with_id(PANE, false, false, CLIENT).unwrap();
            let promoted = if has_next { next } else { previous };
            tab.get_pane_with_id_mut(promoted)
                .unwrap()
                .set_selectable(selectable);
            assert!(tab.pane_is_hidden_stack_list_member(&promoted));
            assert_eq!(tab.get_selectable_tiled_panes_count(), 1);
            let (to_pty, pty) = channels::unbounded();
            tab.senders_mut().to_pty = Some(SenderWithContext::new(to_pty));
            screen.core.bus.senders.to_pty = tab.senders().to_pty.clone();

            for _ in 0..2 {
                screen.agent_control(visibility(true, Some("conversation")), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    response.outcome,
                    if selectable {
                        AgentOutcome::Ok
                    } else {
                        AgentOutcome::Rejected
                    },
                    "next {has_next}, selectable {selectable}: {response:?}"
                );
                screen.settle_tabs().unwrap();
                let tab = screen.tab_containing_pane(PANE).unwrap();
                assert_eq!(
                    tab.get_pane_info(PANE).unwrap().focus.is_suppressed,
                    selectable
                );
                assert_eq!(
                    tab.get_pane_info(promoted).unwrap().focus.is_suppressed,
                    !selectable
                );
                assert_eq!(
                    tab.get_active_pane_id(CLIENT),
                    Some(if selectable { promoted } else { PANE })
                );
                assert_eq!(tab.get_all_pane_ids().len(), if has_next { 3 } else { 2 });
                assert_eq!(screen.core.tabs.len(), 1);
                assert_eq!(screen.core.active_tab_ids[&CLIENT], tab.id());
                assert!(screen.core.replacement_tab.is_none() && !screen.core.replacement_pending);
                assert!(pty.try_recv().is_err());
            }
        }
    }
}

#[test]
fn agent_hide_already_suppressed_without_a_selectable_destination_is_idempotent() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.close_pane(PaneId::Terminal(TerminalId::new(1)), false, None);
    tab.suppress_pane(PANE, None);
    assert!(!tab.has_selectable_panes());
    for (conversation, outcome) in [
        ("conversation", AgentOutcome::Ok),
        ("other", AgentOutcome::TargetChanged),
        ("conversation", AgentOutcome::Ok),
    ] {
        screen.agent_control(visibility(true, Some(conversation)), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, outcome);
        assert!(screen.get_pane_info(PANE).unwrap().focus.is_suppressed);
    }
}

#[test]
fn agent_show_hide_preserve_focus_and_validate_live_and_held_conversations() {
    for exited in [false, true] {
        for clear_record in [false, true] {
            let (mut screen, messages, _writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            if exited {
                if clear_record {
                    report(&mut screen, hook("SessionEnd"));
                }
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
            }
            new_tab(&mut screen, 9, TabId::new(1));
            let active_tabs = screen.core.active_tab_ids.clone();
            for suppressed in [true, true, false, false, true] {
                let before = screen.get_pane_info(PANE).unwrap().focus.is_suppressed;
                screen.agent_control(visibility(suppressed, Some("other")), CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::TargetChanged
                );
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().focus.is_suppressed,
                    before
                );
                let focus = screen.core.tabs[&TabId::new(1)].get_active_pane_id(CLIENT);
                screen.agent_control(visibility(suppressed, Some("conversation")), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Ok, "{response:?}");
                let info = screen.get_pane_info(PANE).unwrap();
                assert_eq!(info.focus.is_suppressed, suppressed);
                assert!(!info.focus.is_floating);
                assert_eq!(screen.tab_id_containing_pane(PANE), Some(TabId::new(0)));
                assert_eq!(screen.core.active_tab_ids, active_tabs);
                assert_eq!(
                    screen.core.tabs[&TabId::new(1)].get_active_pane_id(CLIENT),
                    focus
                );
            }
        }
    }
}

fn mount_agent_overview(tab: &mut crate::tab::Tab) -> yinz_types::pane_tabs::PaneTabsInfo {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};

    let info = tab
        .mount_pane_tabs(
            PANE,
            PaneTabsLayout {
                active: 0,
                tabs: ["Conversation", "Overview"]
                    .map(|label| PaneTabDescriptor {
                        metadata: Default::default(),
                        label: label.into(),
                        location: "yinz:fixture-plugin-for-tests".into(),
                        configuration: BTreeMap::new(),
                        initial_cwd: None,
                    })
                    .to_vec(),
            },
            0,
            CLIENT,
        )
        .unwrap();
    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let overview = PluginId::new(100);
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.pane_tab_loaded(info.id, 1, 1, Ok((overview, run)))
        .unwrap();
    tab.pane_tabs_info(info.id).unwrap()
}

#[test]
fn agent_show_rejects_suppressed_pane_tabs_without_changing_ownership() {
    for hide_group in [false, true] {
        let (mut screen, messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let (sender, _plugins) = channels::unbounded();
        tab.senders_mut()
            .replace_to_plugin(SenderWithContext::new(sender));
        let info = mount_agent_overview(tab);
        let overview = info.pane_id;
        if hide_group {
            tab.select_pane_tab(info.id, 0, CLIENT).unwrap();
            tab.suppress_pane(PANE, None);
        }
        assert!(tab.get_pane_info(PANE).unwrap().focus.is_suppressed);
        let before = tab.pane_tabs_info(info.id).unwrap();
        let focus = tab.get_active_pane_id(CLIENT);
        let active_tabs = screen.core.active_tab_ids.clone();

        for (conversation, outcome) in [
            ("other", AgentOutcome::TargetChanged),
            ("conversation", AgentOutcome::Rejected),
        ] {
            screen.agent_control(visibility(false, Some(conversation)), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, outcome, "{response:?}");
            assert!(response.agents[0].is_suppressed);
            if outcome == AgentOutcome::Rejected {
                assert!(response.message.unwrap().contains("pane-tab"));
            }
            let tab = screen.tab_containing_pane(PANE).unwrap();
            assert_eq!(tab.pane_tabs_info(info.id).unwrap(), before);
            assert_eq!(tab.pane_tabs_of(PANE), Some(info.id));
            assert_eq!(tab.pane_tabs_of(overview), Some(info.id));
            assert_eq!(tab.get_active_pane_id(CLIENT), focus);
            assert_eq!(screen.core.active_tab_ids, active_tabs);
        }

        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.select_pane_tab(info.id, 0, CLIENT).unwrap();
        assert_eq!(tab.pane_tabs_info(info.id).unwrap().pane_id, PANE);
        if !hide_group {
            assert!(!tab.get_pane_info(PANE).unwrap().focus.is_suppressed);
            for _ in 0..2 {
                screen.agent_control(visibility(false, None), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            }
        }
    }
}

#[test]
fn agent_show_rejects_hidden_stack_members_without_changing_client_focus() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.core.stacked_pane_list.set(true);
    let visible = PaneId::Terminal(TerminalId::new(8));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .new_pane(
            visible,
            None,
            None,
            false,
            true,
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(PANE),
                borderless: None,
            },
            Some(CLIENT),
            None,
        )
        .unwrap();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let active_tabs = screen.core.active_tab_ids.clone();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    for client in [CLIENT, other] {
        tab.focus_pane_with_id(visible, false, false, client)
            .unwrap();
    }
    assert!(tab.pane_is_hidden_stack_list_member(&PANE));
    assert!(tab.get_pane_info(PANE).unwrap().focus.is_suppressed);

    screen.agent_control(visibility(false, Some("conversation")), CLIENT);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Rejected, "{response:?}");
    assert!(response.message.unwrap().contains("stack"));
    assert!(response.agents[0].is_suppressed);
    assert_eq!(screen.core.active_tab_ids, active_tabs);
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    assert!(tab.pane_is_hidden_stack_list_member(&PANE));
    assert!(tab.pane_is_stack_list_member(&visible));
    assert!(!tab.get_pane_info(visible).unwrap().focus.is_suppressed);
    for client in [CLIENT, other] {
        assert_eq!(tab.get_active_pane_id(client), Some(visible));
    }
    assert!(tab.focus_hidden_stack_list_member(PANE, CLIENT));
    for _ in 0..2 {
        screen.agent_control(visibility(false, None), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    }
}

#[test]
fn agent_visibility_rejects_missing_and_non_agent_targets() {
    for missing in [false, true] {
        let (mut screen, messages, _writes) = setup("bash");
        if missing {
            screen.close_pane_explicitly(PANE, None);
        }
        for suppressed in [false, true] {
            for pin in [None, Some("conversation")] {
                screen.agent_control(visibility(suppressed, pin), CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    match (missing, pin.is_some()) {
                        (true, false) => AgentOutcome::TargetNotFound,
                        (true, true) => AgentOutcome::TargetClosed,
                        (false, false) => AgentOutcome::NotAgent,
                        (false, true) => AgentOutcome::TargetChanged,
                    }
                );
            }
        }
    }
}

#[test]
fn agent_show_without_room_keeps_the_running_pane_suppressed() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control(visibility(true, None), CLIENT);
    replies(&messages, CLIENT);
    screen.resize_to_screen(Size { cols: 8, rows: 3 }).unwrap();
    screen.agent_control(visibility(false, None), CLIENT);
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Rejected, "{response:?}");
    assert!(response.message.unwrap().contains("no room"));
    assert!(response.agents[0].is_suppressed);
    assert!(response.agents[0].ready);
    assert!(!screen.get_pane_info(PANE).unwrap().process.exited);
    screen
        .resize_to_screen(Size { cols: 80, rows: 24 })
        .unwrap();
    screen.agent_control(visibility(false, None), CLIENT);
    assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    assert!(!screen.get_pane_info(PANE).unwrap().focus.is_suppressed);
}

#[test]
fn suppressed_agents_support_status_list_prompts_reads_keys_recovery_and_restart() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("codex", target);
        screen.agent_control(visibility(true, None), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        report(&mut screen, hook("SessionStart"));
        for request in [
            AgentRequest::List { project: None },
            AgentRequest::Status {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
            },
        ] {
            screen.agent_control(request, CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Ok);
            assert_eq!(response.agents.len(), 1);
            assert!(response.agents[0].is_suppressed && response.agents[0].ready);
        }
        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        assert!(replies(&messages, CLIENT).is_empty());
        report(&mut screen, hook("UserPromptSubmit"));
        let submitted = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(submitted.outcome, AgentOutcome::Submitted);
        assert!(submitted.acknowledged);
        screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                submission_id: submitted.submission_id.unwrap(),
                timeout_ms: 30_000,
            },
            CLIENT,
        );
        report(&mut screen, hook("Stop"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Completed
        );
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"hidden result".to_vec())
            .unwrap();
        screen.agent_control(
            AgentRequest::Read {
                pane_id: PANE,
                expected_session_id: None,
                lines: 80,
            },
            CLIENT,
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].output.as_deref(),
            Some("hidden result")
        );
        screen.agent_control(send_keys(vec![BareKey::Esc]), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        assert!(finish_paste(&writes).ends_with(b"\x1b"));
        screen.agent_control(recover(), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        report(&mut screen, hook("SessionEnd"));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
        screen.agent_control(
            AgentRequest::Restart {
                pane_id: PANE,
                prompt: None,
                session: yinz_types::agent::control::AgentRestartSession::Fresh,
            },
            CLIENT,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Ok, "{response:?}");
        assert_eq!(response.restarted.unwrap().pane_id, PANE);
        assert!(screen.get_pane_info(PANE).unwrap().focus.is_suppressed);
    }
}

#[test]
fn live_hook_recency_is_shared_repeated_and_excludes_replay_and_display_updates() {
    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let first = screen
        .get_pane_info(PANE)
        .unwrap()
        .process
        .last_hook_at_ms
        .unwrap();
    for name in [
        "UserPromptSubmit",
        "UserPromptSubmit",
        "PreCompact",
        "SubagentStart",
    ] {
        // A sentinel avoids relying on clock resolution or sleeping between identical hooks.
        screen.with_pane(PANE, |pane| {
            pane.terminal_mut().unwrap().set_last_hook_at_ms(1)
        });
        report(&mut screen, hook(name));
        let info = screen.get_pane_info(PANE).unwrap();
        let at = info.process.last_hook_at_ms.unwrap();
        assert!(at >= first);
        let cached = screen.core.peer_sessions_cache[&screen.core.session_name]
            .panes
            .panes
            .values()
            .flatten()
            .find(|pane| pane.id == PANE)
            .unwrap();
        assert_eq!(cached.process.last_hook_at_ms, Some(at));
    }
    let at = screen.get_pane_info(PANE).unwrap().process.last_hook_at_ms;
    report(
        &mut screen,
        with_fields(
            &(hook("PreCompact")),
            json!({
                "archive_only": true,
            }),
        ),
    );
    screen.with_pane(PANE, |pane| {
        pane.update_name("changed title");
    });
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), b"ordinary output".to_vec())
        .unwrap();
    screen.render().unwrap();
    assert_eq!(
        screen.get_pane_info(PANE).unwrap().process.last_hook_at_ms,
        at
    );
    let mut replacement = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    replacement.session_id = Some("replacement".into());
    crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(replacement)).unwrap();
    assert_eq!(
        screen.get_pane_info(PANE).unwrap().process.last_hook_at_ms,
        None
    );
    report(&mut screen, hook("PreCompact"));
    assert!(screen
        .get_pane_info(PANE)
        .unwrap()
        .process
        .last_hook_at_ms
        .is_some());
    crate::screen::apply_pane_agent_report(&mut screen, PANE, None).unwrap();
    assert_eq!(
        screen.get_pane_info(PANE).unwrap().process.last_hook_at_ms,
        None
    );
}

#[test]
fn hook_flash_restarts_for_identical_and_stateless_reports_and_expires_at_150_ms() {
    let (mut screen, _held1, _held2) = setup("codex");
    let start = Instant::now();
    screen.core.pinned_now = Some(start);
    report(&mut screen, hook("SessionStart"));
    let pane = screen.get_pane_info(PANE).unwrap();
    assert!(screen.agents.pane_title_hook_is_flashing(&pane, start));
    assert!(!screen.agents.agent_hook_is_flashing(&pane, start));
    for (offset, name) in [
        (0, "UserPromptSubmit"),
        (100, "UserPromptSubmit"),
        (200, "PreCompact"),
    ] {
        let now = start + Duration::from_millis(offset);
        screen.core.pinned_now = Some(now);
        report(&mut screen, hook(name));
        let pane = screen.get_pane_info(PANE).unwrap();
        assert!(screen.agents.agent_hook_is_flashing(&pane, now));
        assert!(screen
            .agents
            .agent_hook_is_flashing(&pane, now + Duration::from_millis(149)));
        assert!(!screen
            .agents
            .agent_hook_is_flashing(&pane, now + Duration::from_millis(150)));
    }
    screen.reap_agent_hook_flashes(start + Duration::from_millis(350));
    assert!(screen.agents.flash_panes().next().is_none());
}

#[test]
fn hook_flash_includes_all_title_states_but_excludes_replay_ignored_and_mismatched_reports() {
    for state in [AgentState::Idle, AgentState::Waiting, AgentState::Exited] {
        let (mut screen, _held1, _held2) = setup("codex");
        report(&mut screen, hook("UserPromptSubmit"));
        let mut agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        agent.state = state;
        report_state(
            &mut screen,
            "codex",
            hook("PreCompact"),
            AgentReportState::Set(agent),
        );
        let now = screen.frame_now();
        let pane = screen.get_pane_info(PANE).unwrap();
        assert!(
            screen.agents.pane_title_hook_is_flashing(&pane, now),
            "{state:?}"
        );
        assert!(
            !screen.agents.agent_hook_is_flashing(&pane, now),
            "{state:?}"
        );
    }
    let (mut screen, _held1, _held2) = setup("agy");
    let start = Instant::now();
    screen.core.pinned_now = Some(start);
    report_kind(&mut screen, "agy", hook("UserPromptSubmit"));
    screen.core.pinned_now = Some(start + Duration::from_millis(100));
    for event in [
        with_fields(
            &(hook("PreCompact")),
            json!({
                "archive_only": true,
            }),
        ),
        with_fields(
            &(hook("Stop")),
            json!({
                "prompt_id": "stale",
            }),
        ),
        with_fields(
            &(hook("PreCompact")),
            json!({
                "session_id": "other",
            }),
        ),
    ] {
        report_state(&mut screen, "agy", event, AgentReportState::Unchanged);
        let pane = screen.get_pane_info(PANE).unwrap();
        assert!(screen
            .agents
            .agent_hook_is_flashing(&pane, start + Duration::from_millis(149)));
        assert!(!screen
            .agents
            .agent_hook_is_flashing(&pane, start + Duration::from_millis(150)));
    }
}

#[test]
fn hook_flash_is_cleared_on_replacement_clear_and_pane_removal() {
    for change in ["kind", "session", "run", "clear", "pane"] {
        let (mut screen, _held1, _held2) = setup("codex");
        screen.core.pinned_now = Some(Instant::now());
        report(&mut screen, hook("UserPromptSubmit"));
        assert!(screen.agents.flash_panes().next().is_some());
        let mut agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        match change {
            "kind" => agent.kind = "claude".into(),
            "session" => agent.session_id = Some("replacement".into()),
            "run" => agent.run_id = Some("replacement".into()),
            "pane" => {
                screen.close_pane_explicitly(PANE, None);
            },
            _ => {},
        }
        if change != "pane" {
            crate::screen::apply_pane_agent_report(
                &mut screen,
                PANE,
                (change != "clear").then_some(agent),
            )
            .unwrap();
        }
        assert!(screen.agents.flash_panes().next().is_none(), "{change}");
    }
}

#[test]
fn hook_flash_clearing_hook_flashes_only_remaining_title_and_expires() {
    let (mut screen, _held1, _held2) = setup("codex");
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .set_pane_frames(PaneFrameStyle::Full);
    let start = Instant::now();
    screen.core.pinned_now = Some(start);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("SessionEnd"));
    let pane = screen.get_pane_info(PANE).unwrap();
    assert!(pane.process.agent.is_none());
    assert!(screen.agents.pane_title_hook_is_flashing(&pane, start));
    assert!(!screen.agents.agent_hook_is_flashing(&pane, start));
    assert!(screen.pane_title_hook_flashes_are_visible(start));
    screen.render_to_clients().unwrap();
    let title = screen
        .tab_containing_pane(PANE)
        .unwrap()
        .get_pane_with_id(PANE)
        .unwrap()
        .agent_title();
    assert_eq!(title.state, None);
    assert!(title.hook_flash);
    let expired = start + Duration::from_millis(150);
    screen.core.pinned_now = Some(expired);
    screen.on_animation_tick(expired).unwrap();
    screen.render_to_clients().unwrap();
    assert!(screen.agents.flash_panes().next().is_none());
    assert!(
        !screen
            .tab_containing_pane(PANE)
            .unwrap()
            .get_pane_with_id(PANE)
            .unwrap()
            .agent_title()
            .hook_flash
    );
}

#[test]
fn hook_flash_title_clock_with_palette_closed_and_animations_disabled() {
    use yinz_types::animation::FRAME_PERIOD;
    for floating in [false, true] {
        for enabled in [false, true] {
            for focused in [false, true] {
                let placement = if floating {
                    NewPanePlacement::Floating(None)
                } else {
                    NewPanePlacement::default()
                };
                let size = Size { cols: 80, rows: 24 };
                let (mut screen, _held1, _held2) =
                    setup_with_placement("codex", PaneTarget::Local, size, placement);
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.set_pane_frames(PaneFrameStyle::Full);
                if !focused {
                    let placement = if floating {
                        NewPanePlacement::Floating(None)
                    } else {
                        NewPanePlacement::default()
                    };
                    tab.new_pane(
                        PaneId::Terminal(TerminalId::new(8)),
                        None,
                        None,
                        false,
                        true,
                        placement,
                        Some(CLIENT),
                        None,
                    )
                    .unwrap();
                }
                tab.settle_overlay_ripples();
                screen.set_pane_animations(enabled);
                let (sender, receiver) = channels::unbounded();
                screen.core.bus.senders.to_server = Some(SenderWithContext::new(sender));
                let mut grid = grid_for_render_snapshot(size);
                let start = Instant::now();
                screen.core.pinned_now = Some(start);
                report(&mut screen, hook("SessionStart"));
                assert!(!screen.palette.has_open_palettes());
                render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
                assert_eq!(
                    screen.animation_clock_period(start),
                    enabled.then_some(FRAME_PERIOD),
                    "floating={floating}, focused={focused}, enabled={enabled}"
                );
                let colors = if focused {
                    screen.core.style.colors.text_selected
                } else {
                    screen.core.style.colors.text_unselected
                };
                let marker_color = |grid: &crate::panes::grid::Grid| {
                    grid.as_character_lines()
                        .into_iter()
                        .flatten()
                        .find(|cell| cell.character == '○')
                        .unwrap()
                        .styles
                        .foreground
                };
                assert_eq!(
                    marker_color(&grid),
                    Some(
                        if enabled {
                            colors.emphasis_0
                        } else {
                            colors.base
                        }
                        .into()
                    )
                );
                screen.core.pinned_now = Some(start + Duration::from_millis(150));
                screen.on_animation_tick(screen.frame_now()).unwrap();
                render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
                assert_eq!(screen.animation_clock_period(screen.frame_now()), None);
                assert_eq!(marker_color(&grid), Some(colors.base.into()));
            }
        }
    }
}

#[test]
fn hook_flash_pane_tab_repaints_when_terminal_is_hidden_behind_plugin_tab() {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    for plugin_selected in [false, true] {
        let size = Size { cols: 80, rows: 24 };
        let (mut screen, _held1, _held2) = setup("codex");
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.set_pane_frames(PaneFrameStyle::Full);
        let (sender, _plugins) = channels::unbounded();
        tab.senders_mut()
            .replace_to_plugin(SenderWithContext::new(sender));
        let info = tab
            .mount_pane_tabs(
                PANE,
                PaneTabsLayout {
                    active: 0,
                    tabs: ["Conversation", "Overview"]
                        .map(|label| PaneTabDescriptor {
                            metadata: Default::default(),
                            label: label.into(),
                            location: "yinz:fixture-plugin-for-tests".into(),
                            configuration: BTreeMap::new(),
                            initial_cwd: None,
                        })
                        .to_vec(),
                },
                0,
                CLIENT,
            )
            .unwrap();
        if plugin_selected {
            tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
            let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                "yinz:fixture-plugin-for-tests",
                &None,
                None,
                None,
            )
            .unwrap();
            tab.pane_tab_loaded(info.id, 1, 1, Ok((PluginId::new(100), run)))
                .unwrap();
        }
        tab.settle_overlay_ripples();
        let (sender, receiver) = channels::unbounded();
        screen.core.bus.senders.to_server = Some(SenderWithContext::new(sender));
        let mut grid = grid_for_render_snapshot(size);
        let start = Instant::now();
        screen.core.pinned_now = Some(start);
        report(&mut screen, hook("SessionStart"));
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(screen.pane_title_hook_flashes_are_visible(start));
        let color = |grid: &crate::panes::grid::Grid| {
            grid.as_character_lines()
                .into_iter()
                .find(|row| {
                    row.iter()
                        .map(|ch| ch.character)
                        .collect::<String>()
                        .contains("Conversation")
                })
                .unwrap()
                .into_iter()
                .find(|ch| ch.character == '○')
                .unwrap()
                .styles
                .foreground
        };
        assert_eq!(
            color(&grid),
            Some(screen.core.style.colors.text_unselected.emphasis_0.into())
        );
        screen.core.pinned_now = Some(start + Duration::from_millis(150));
        screen.on_animation_tick(screen.frame_now()).unwrap();
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(screen.animation_clock_period(screen.frame_now()), None);
        assert_eq!(
            color(&grid),
            Some(screen.core.style.colors.text_unselected.base.into())
        );
        assert_eq!(
            screen
                .tab_containing_pane(PANE)
                .unwrap()
                .pane_tabs_info(info.id)
                .unwrap()
                .tabs[0]
                .descriptor
                .label,
            "Conversation"
        );
    }
}

#[test]
fn hook_flash_idle_hooks_restart_title_deadline_without_arming_palette() {
    let (mut screen, _held1, _held2) = setup("codex");
    let start = Instant::now();
    screen.core.pinned_now = Some(start);
    report(&mut screen, hook("SessionStart"));
    for offset in [100, 200] {
        let now = start + Duration::from_millis(offset);
        screen.core.pinned_now = Some(now);
        report_state(
            &mut screen,
            "codex",
            hook("PreCompact"),
            AgentReportState::Unchanged,
        );
        let pane = screen.get_pane_info(PANE).unwrap();
        assert_eq!(pane.process.agent.as_ref().unwrap().state, AgentState::Idle);
        assert!(screen
            .agents
            .pane_title_hook_is_flashing(&pane, now + Duration::from_millis(149)));
        assert!(!screen
            .agents
            .pane_title_hook_is_flashing(&pane, now + Duration::from_millis(150)));
        assert!(!screen.agents.agent_hook_is_flashing(&pane, now));
    }
    let mut agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    agent.state = AgentState::Busy;
    crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
    let pane = screen.get_pane_info(PANE).unwrap();
    assert!(screen
        .agents
        .pane_title_hook_is_flashing(&pane, screen.frame_now()));
    assert!(!screen
        .agents
        .agent_hook_is_flashing(&pane, screen.frame_now()));
    report_state(
        &mut screen,
        "codex",
        hook("PreCompact"),
        AgentReportState::Unchanged,
    );
    assert!(screen
        .agents
        .agent_hook_is_flashing(&screen.get_pane_info(PANE).unwrap(), screen.frame_now()));
    for state in [AgentState::Idle, AgentState::Busy] {
        let mut agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        agent.state = state;
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(agent)).unwrap();
        let pane = screen.get_pane_info(PANE).unwrap();
        assert!(screen
            .agents
            .pane_title_hook_is_flashing(&pane, screen.frame_now()));
        assert!(!screen
            .agents
            .agent_hook_is_flashing(&pane, screen.frame_now()));
    }
}

pub(super) fn claude_worker(name: &str, id: &str) -> AgentHook {
    with_fields(
        &(hook(name)),
        json!({
            "agent_id": id,
            "tool_use_id": matches!(name, "PreToolUse" | "PostToolUse").then(|| format!("input-{id}")),
        }),
    )
}

pub(super) fn claude_worker_input(name: &str, task: &str, tool: Option<&str>) -> AgentHook {
    with_fields(
        &(claude_worker(name, task)),
        json!({
            "tool_name": "AskUserQuestion",
            "tool_use_id": tool.map(str::to_owned),
        }),
    )
}

#[test]
fn claude_worker_waits_release_only_the_matching_tool() {
    for (asking, release) in [
        ("PreToolUse", "PostToolUse"),
        ("Elicitation", "ElicitationResult"),
    ] {
        let (mut screen, messages, _held) = setup("claude");
        let task = "worker";
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", claude_worker("SubagentStart", task));
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input(asking, task, Some("question-1")),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input(release, task, Some("question-1")),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input(asking, task, Some("question-2")),
        );
        for event in [
            claude_worker("SubagentStop", task),
            // A delayed older wait cannot replace the newer pending tool.
            claude_worker_input(asking, task, Some("question-1")),
            claude_worker_input(release, task, Some("question-1")),
            claude_worker_input(release, task, None),
            with_fields(
                &(claude_worker_input(release, task, Some("question-2"))),
                json!({
                    "session_id": "foreign",
                }),
            ),
            with_fields(
                &(claude_worker_input(release, task, Some("question-2"))),
                json!({
                    "archive_only": true,
                }),
            ),
            // A release received before its wait must suppress that late wait.
            claude_worker_input(asking, task, Some("question-1")),
        ] {
            report_kind(&mut screen, "claude", event);
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
        }
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input(release, task, Some("question-2")),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        // A reordered wait must not recreate Waiting.
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input(asking, task, Some("question-2")),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
    }
}

#[test]
fn claude_late_wait_after_completion_can_release_but_missing_identity_stays_conservative() {
    for tool in [None, Some("late-question")] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStart", "worker"),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStop", "worker"),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PreToolUse", "worker", tool),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PostToolUse", "worker", tool),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            if tool.is_some() {
                AgentState::Idle
            } else {
                AgentState::Waiting
            }
        );
    }
}

#[test]
fn background_completion_preserves_draft_revision_and_independent_readiness() {
    let (mut screen, _held, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(&mut screen, "claude", claude_stop("prompt", "done", true));
    screen.agent_write_for_test();
    assert_eq!(
        screen.agent_status_for_test().not_ready_reason,
        Some(NotReadyReason::UnconsumedInput),
        "draft input before render"
    );
    draft_frame(
        &mut screen,
        "claude",
        "unsubmitted draft",
        17,
        Instant::now(),
    );
    let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
    assert_eq!(
        screen.agent_status_for_test().not_ready_reason,
        Some(NotReadyReason::UnconsumedInput),
        "draft input after render"
    );
    report_kind(&mut screen, "claude", background_idle("prompt"));
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert!(!status.background);
    assert_eq!(
        status.not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    assert_eq!(
        screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
        revision
    );
    assert!(screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap()
        .dump_screen(false, Some(CLIENT))
        .contains("unsubmitted draft"));
}

#[test]
fn claude_worker_stop_archives_without_publishing_idle_or_clearing_waits() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(
        &mut screen,
        "claude",
        claude_worker("SubagentStart", "worker"),
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_worker("PreToolUse", "worker")),
            json!({
                "tool_name": "AskUserQuestion",
            }),
        ),
    );
    let (sender, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let mut stop = claude_worker("SubagentStop", "worker");
    stop.envelope.agent_type = (Some("reviewer".into())).into();
    stop.message_mut().last_assistant_message = (Some("worker report".into())).into();
    report_kind(&mut screen, "claude", stop);
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    let events: Vec<_> = plugins
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(updates) => updates
                .into_iter()
                .map(|(_, _, event)| event)
                .collect::<Vec<_>>(),
            _ => vec![],
        })
        .collect();
    assert!(!events
        .iter()
        .any(|event| matches!(event, Event::PaneUpdate(_))));
    let archived = events
        .into_iter()
        .find_map(|event| match event {
            Event::AgentEvent(event) => {
                Some(serde_json::from_str::<AgentHook>(&event.raw).unwrap())
            },
            _ => None,
        })
        .unwrap();
    assert!(archived.archive_only());
    assert_eq!(archived.last_assistant_message(), Some("worker report"));
    assert_eq!(archived.agent_type(), Some("reviewer"));
}

fn steering_prompt(id: &str) -> AgentRequest {
    AgentRequest::Prompt {
        submission_id: Some(id.into()),
        prompt: "steer".into(),
        preserve_draft: false,
        pane_id: PANE,
        expected_session_id: Some("conversation".into()),
        wait: true,
        timeout_ms: 30_000,
        accept_steered: false,
    }
}

pub(super) fn steering_ack(id: &str) -> AgentHook {
    with_fields(
        &(hook("UserPromptSubmit")),
        json!({
            "prompt_id": id,
            "prompt": "steer",
        }),
    )
}

fn deliver_steering(
    screen: &mut Screen,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    id: &str,
    client: ClientId,
) {
    draft_frame(screen, "claude", "", 0, Instant::now());
    screen.agent_control_with_clear(steering_prompt(id), client, writes);
    assert_eq!(
        finish_paste(writes),
        b"\x1b[200~steer\x1b[201~",
        "steering preparation must deliver the requested text"
    );
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(writes), b"\r");
}

#[test]
fn claude_background_and_notifications_publish_aggregate_activity_without_idle_edges() {
    for target in pane_targets() {
        let (mut screen, messages, writes) = setup_on_target("claude", target.clone());
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        for id in ["one", "two"] {
            report_kind(&mut screen, "claude", claude_worker("SubagentStart", id));
        }
        let (sender, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        screen.core.background_plugin_subscriptions.insert(
            (PluginId::new(99), CLIENT),
            HashSet::from([EventType::PaneUpdate]),
        );
        report_kind(&mut screen, "claude", claude_stop("prompt", "parent", true));
        assert_eq!(
            replies(&messages, CLIENT)[0].agents[0].agent.state,
            AgentState::Busy
        );
        for id in ["one", "two"] {
            report_kind(&mut screen, "claude", claude_worker("SubagentStop", id));
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        }
        report_kind(
            &mut screen,
            "claude",
            task_notification("notification", &["one"]),
        );
        // The launching turn's watch reports idle only after the notification turn.
        report_kind(&mut screen, "claude", background_idle("prompt"));
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        assert!(plugins.try_iter().all(|(instruction, _)| {
            let PluginInstruction::Update(updates) = instruction else { return true };
            updates.into_iter().all(|(_, _, event)| {
                !matches!(event, Event::PaneUpdate(manifest) if manifest.panes.values().flatten()
                    .any(|pane| pane.id == PANE && pane.process.agent.as_ref().is_some_and(|a| a.state == AgentState::Idle)))
            })
        }), "parent completion must never publish an idle pane while work remains");
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(
            &mut screen,
            "claude",
            claude_stop("notification", "finished", false),
        );
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        // An uncorrelated question may belong to a resumption not yet persisted.
        // Keep that input wait conservative until the actual tool response arrives.
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_worker("PreToolUse", "one")),
                json!({
                    "tool_name": "AskUserQuestion",
                }),
            ),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
    }
}

#[test]
fn claude_worker_waits_and_foreign_events_preserve_the_underlying_parent() {
    for parent_done in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStart", "worker"),
        );
        if parent_done {
            // The worker outlives the turn, so the registry still shows it working.
            report_kind(&mut screen, "claude", claude_stop("prompt", "done", true));
        }
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_worker("PreToolUse", "worker")),
                json!({
                    "tool_name": "AskUserQuestion",
                }),
            ),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        assert!(!screen.agent_status_for_test().ready);
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_worker("SubagentStop", "worker")),
                json!({
                    "session_id": "foreign",
                }),
            ),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker("PostToolUse", "worker"),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStop", "worker"),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        if parent_done {
            report_kind(&mut screen, "claude", background_idle("prompt"));
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        }
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStart", "next"),
        );
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook("SessionStart")),
                json!({
                    "session_id": "replacement",
                }),
            ),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker("SubagentStart", "stale"),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

#[test]
fn claude_sequential_steering_keeps_each_completion_and_ignores_old_acknowledgements() {
    for target in pane_targets() {
        for managed in [false, true] {
            let (mut screen, messages, writes) = setup_on_target("claude", target.clone());
            report_kind(&mut screen, "claude", hook("SessionStart"));
            if managed {
                screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
                finish_paste(&writes);
            }
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            deliver_steering(&mut screen, &writes, "one", ClientId::new(2));
            report_kind(&mut screen, "claude", steering_ack("one"));
            assert!(
                replies(&messages, CLIENT).is_empty(),
                "steering must preserve the parent's waiter"
            );
            deliver_steering(&mut screen, &writes, "two", ClientId::new(3));
            report_kind(&mut screen, "claude", steering_ack("one"));
            assert!(
                replies(&messages, ClientId::new(3)).is_empty(),
                "a repeated hook does not acknowledge the next identical prompt"
            );
            report_kind(
                &mut screen,
                "claude",
                claude_stop("one", "first steering", false),
            );
            let first = replies(&messages, ClientId::new(2));
            assert_eq!(first[0].submission_id.as_deref(), Some("one"));
            assert_eq!(first[0].outcome, AgentOutcome::Completed);
            assert!(replies(&messages, ClientId::new(3)).is_empty());
            report_kind(&mut screen, "claude", steering_ack("two"));
            // Latest confirmation can beat the first parent confirmation.
            report_kind(
                &mut screen,
                "claude",
                claude_stop("two", "latest answer", false),
            );
            let second = replies(&messages, ClientId::new(3));
            assert_eq!(second[0].submission_id.as_deref(), Some("two"));
            assert_eq!(second[0].message.as_deref(), Some("latest answer"));
            report_kind(
                &mut screen,
                "claude",
                claude_stop("prompt", "parent answer", false),
            );
            let parent = replies(&messages, CLIENT);
            if managed {
                assert_eq!(parent.len(), 1);
                assert_eq!(parent[0].outcome, AgentOutcome::Completed);
                assert_eq!(parent[0].submission_id.as_deref(), Some("parent"));
            } else {
                assert!(parent.is_empty());
            }
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            assert_eq!(
                replies(&messages, CLIENT)[0].message.as_deref(),
                Some("latest answer")
            );
        }
    }
}

#[test]
fn claude_preserving_steering_rejects_unverified_drafts_and_invalid_targets() {
    for case in [
        "draft",
        "dialog",
        "hidden",
        "clear",
        "input",
        "conversation",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(
            identified_prompt("parent", false),
            ClientId::new(9),
            &writes,
        );
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        draft_frame(
            &mut screen,
            "claude",
            if case == "draft" { "draft" } else { "" },
            if case == "draft" { 5 } else { 0 },
            Instant::now(),
        );
        match case {
            "dialog" => report_kind(&mut screen, "claude", claude_permission_prompt()),
            "hidden" => {
                screen
                    .core
                    .tabs
                    .get_mut(&TabId::new(0))
                    .unwrap()
                    .handle_pty_bytes(TerminalId::new(7), b"\x1b[?25l".to_vec())
                    .unwrap();
            },
            _ => {},
        }
        let mut request = if case == "clear" {
            clear_prompt()
        } else if case == "conversation" {
            let mut request = steering_prompt("one");
            if let AgentRequest::Prompt {
                expected_session_id,
                ..
            } = &mut request
            {
                *expected_session_id = Some("foreign".into());
            }
            request
        } else {
            steering_prompt("one")
        };
        if let AgentRequest::Prompt { preserve_draft, .. } = &mut request {
            *preserve_draft = true;
        }
        screen.agent_control(request, CLIENT);
        if case == "input" {
            assert_eq!(finish_paste(&writes), b"\x1b[200~steer\x1b[201~");
            screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(1));
            assert_eq!(finish_paste(&writes), b"x");
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Interrupted
            );
        } else {
            assert!(finish_paste(&writes).is_empty(), "{case}");
            assert!(
                matches!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Rejected | AgentOutcome::TargetChanged
                ),
                "{case}"
            );
        }
    }
}

#[test]
fn claude_steering_timeout_or_delivery_failure_does_not_finish_the_parent() {
    for failure in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        let mut request = steering_prompt("one");
        if let AgentRequest::Prompt { timeout_ms, .. } = &mut request {
            *timeout_ms = 10_000;
        }
        screen.agent_control_with_clear(request, ClientId::new(2), &writes);
        if failure {
            for (instruction, _) in writes.try_iter() {
                if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
                    completion.set_error_message("failed steering paste".into());
                }
            }
            screen.refresh_agent_controls();
        } else {
            finish_paste(&writes);
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(11));
        }
        let response = replies(&messages, ClientId::new(2));
        assert_eq!(
            response[0].outcome,
            if failure {
                AgentOutcome::Failed
            } else {
                AgentOutcome::TimedOut
            }
        );
        assert!(!response[0].acknowledged);
        report_kind(
            &mut screen,
            "claude",
            claude_stop("prompt", "parent answer", false),
        );
        let parent = replies(&messages, CLIENT);
        assert_eq!(parent.last().unwrap().outcome, AgentOutcome::Completed);
        assert!(!screen.agent_status_for_test().ready);
        // A late acknowledgement belongs only to the steering receipt.
        report_kind(&mut screen, "claude", steering_ack("one"));
        report_kind(
            &mut screen,
            "claude",
            claude_stop("one", "steering answer", false),
        );
        assert!(replies(&messages, ClientId::new(2)).is_empty());
        screen.agent_control(wait_submission("one"), ClientId::new(2));
        let result = replies(&messages, ClientId::new(2));
        assert_eq!(result[0].outcome, AgentOutcome::Completed);
        assert_eq!(result[0].message.as_deref(), Some("steering answer"));
    }
}

#[test]
fn claude_acknowledged_timeout_keeps_its_result_without_blocking_steering() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    let mut request = identified_prompt("parent", true);
    if let AgentRequest::Prompt { timeout_ms, .. } = &mut request {
        *timeout_ms = 1_000;
    }
    screen.agent_control_with_clear(request, CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(2));
    let timeout = replies(&messages, CLIENT);
    assert_eq!(timeout[0].outcome, AgentOutcome::TimedOut);
    assert!(timeout[0].acknowledged);
    deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
    report_kind(&mut screen, "claude", steering_ack("next"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "parent answer", false),
    );
    assert!(replies(&messages, ClientId::new(2)).is_empty());
    screen.agent_control(wait_submission("parent"), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT)[0].message.as_deref(),
        Some("parent answer")
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("next", "steered answer", false),
    );
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn claude_background_notifications_cannot_acknowledge_steering_or_hide_permission_waits() {
    let (mut screen, messages, writes) = setup("claude");
    complete_with_background(&mut screen, &messages, &writes, true);
    deliver_steering(&mut screen, &writes, "next", CLIENT);
    report_kind(
        &mut screen,
        "claude",
        task_notification("notification", &["bash"]),
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_permission_prompt()),
            json!({
                "prompt_id": "notification",
            }),
        ),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("PostToolUse")),
            json!({
                "prompt_id": "notification",
            }),
        ),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    report_kind(
        &mut screen,
        "claude",
        claude_stop("notification", "background answer", false),
    );
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "claude", steering_ack("next"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("next", "steered answer", false),
    );
    let result = replies(&messages, CLIENT);
    assert_eq!(result[0].outcome, AgentOutcome::Completed);
    assert_eq!(result[0].message.as_deref(), Some("steered answer"));
    assert!(!result[0].background);
    assert!(!result[0].agents[0].background);
    assert_eq!(result[0].agents[0].agent.state, AgentState::Idle);
}

#[test]
fn claude_steering_attempts_enter_even_if_the_composer_becomes_hidden() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control_with_clear(steering_prompt("next"), CLIENT, &writes);
    finish_paste(&writes);
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(
            TerminalId::new(7),
            b"\x1b[2J\x1b[HAllow this tool?".to_vec(),
        )
        .unwrap();
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_secs(1));
    assert_eq!(finish_paste(&writes), b"\r");
    assert!(replies(&messages, CLIENT).is_empty());
    screen.refresh_agent_controls_at(now + Duration::from_secs(31));
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::TimedOut
    );
}

#[test]
fn claude_late_uncertainty_is_retained_when_a_newer_steering_turn_completes() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
    report_kind(&mut screen, "claude", steering_ack("next"));
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_stop("prompt", "", false)),
            json!({
                "_yinz_claude_turn_complete": false,
            }),
        ),
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::StatusUnavailable
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("next", "next answer", false),
    );
    let completed = replies(&messages, ClientId::new(2));
    assert_eq!(completed[0].outcome, AgentOutcome::Completed);
    assert_eq!(
        completed[0].agents[0].not_ready_reason,
        Some(NotReadyReason::UnresolvedTurn)
    );
    assert!(!screen.agent_status_for_test().ready);
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "parent answer", false),
    );
    assert!(screen.agent_status_for_test().ready);
}

#[test]
fn recent_submission_results_survive_older_unresolved_steering() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    let limit = 32;
    for index in 1..limit {
        let id = format!("old-{index}");
        deliver_steering(&mut screen, &writes, &id, CLIENT);
        report_kind(&mut screen, "claude", steering_ack(&id));
    }
    deliver_steering(&mut screen, &writes, "recent", CLIENT);
    report_kind(&mut screen, "claude", steering_ack("recent"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("recent", "recent answer", false),
    );
    replies(&messages, CLIENT);
    for index in 0..limit {
        let id = format!("new-{index}");
        deliver_steering(&mut screen, &writes, &id, CLIENT);
        report_kind(&mut screen, "claude", steering_ack(&id));
        screen.agent_control(wait_submission("recent"), ClientId::new(2));
        let result = replies(&messages, ClientId::new(2));
        assert_eq!(
            result[0].outcome,
            if index + 1 < limit {
                AgentOutcome::Completed
            } else {
                AgentOutcome::StatusUnavailable
            }
        );
        if index + 1 < limit {
            assert_eq!(result[0].message.as_deref(), Some("recent answer"));
        }
    }
    // Resolving an older claim prunes it immediately, without waiting for another admission.
    report_kind(&mut screen, "claude", claude_stop("old-1", "late", false));
    screen.agent_control(wait_submission("old-1"), ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::StatusUnavailable
    );
}

#[test]
fn claude_overlapping_failures_only_finish_the_correlated_submission() {
    for older in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
        report_kind(&mut screen, "claude", steering_ack("next"));
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook("StopFailure")),
                json!({
                    "prompt_id": older.then_some("prompt"),
                }),
            ),
        );
        let (failed, remaining, prompt_id, submission_id) = if older {
            (CLIENT, ClientId::new(2), "next", "next")
        } else {
            (ClientId::new(2), CLIENT, "prompt", "parent")
        };
        assert_eq!(replies(&messages, failed)[0].outcome, AgentOutcome::Failed);
        assert!(replies(&messages, remaining).is_empty());
        report_kind(
            &mut screen,
            "claude",
            claude_stop(prompt_id, "success", false),
        );
        let completed = replies(&messages, remaining);
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].outcome, AgentOutcome::Completed);
        assert_eq!(completed[0].submission_id.as_deref(), Some(submission_id));
        screen.agent_control(wait_submission(submission_id), remaining);
        assert_eq!(
            replies(&messages, remaining)[0].outcome,
            AgentOutcome::Completed
        );
    }
}

#[test]
fn claude_uncorrelatable_failure_leaves_older_submissions_unresolved() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    // An incomplete report of a newer human turn leaves no current prompt identity.
    for name in ["UserPromptSubmit", "StopFailure"] {
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(hook(name)),
                json!({
                    "prompt_id": null,
                }),
            ),
        );
    }
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "success", false),
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn claude_resumed_workers_can_request_input_again() {
    for target in pane_targets() {
        let (mut screen, messages, _held) = setup_on_target("claude", target);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        let mut question = with_fields(
            &(claude_worker("PreToolUse", "worker")),
            json!({
                "tool_name": "AskUserQuestion",
            }),
        );
        for run in ["first", "resumed"] {
            question.tool_mut().tool_use_id = (Some(format!("input-{run}"))).into();
            for _ in 0..2 {
                report_kind(
                    &mut screen,
                    "claude",
                    claude_worker("SubagentStart", "worker"),
                );
            }
            screen.agent_control(wait(AgentState::Waiting), CLIENT);
            report_kind(&mut screen, "claude", question.clone());
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            report_kind(
                &mut screen,
                "claude",
                claude_worker("SubagentStart", "worker"),
            );
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(claude_worker("PostToolUse", "worker")),
                    json!({
                        "tool_use_id": question.tool_use_id().map(str::to_owned),
                    }),
                ),
            );
            for _ in 0..2 {
                report_kind(
                    &mut screen,
                    "claude",
                    claude_worker("SubagentStop", "worker"),
                );
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
            }
            for stale in [
                with_fields(
                    &(claude_worker("PostToolUse", "worker")),
                    json!({
                        "tool_use_id": question.tool_use_id().map(str::to_owned),
                    }),
                ),
                with_fields(
                    &(claude_worker("SubagentStart", "worker")),
                    json!({
                        "archive_only": true,
                    }),
                ),
                with_fields(
                    &(claude_worker("SubagentStart", "worker")),
                    json!({
                        "session_id": "foreign",
                    }),
                ),
            ] {
                report_kind(&mut screen, "claude", stale);
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
            }
        }
    }
}

#[test]
fn old_submission_waiters_survive_completion_and_newer_admissions() {
    for release in ["complete", "disconnect", "timeout"] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("parent", false), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        replies(&messages, CLIENT);
        for client in [2, 3] {
            screen.agent_control(wait_submission("parent"), ClientId::new(client));
        }
        let limit = 32;
        for index in 0..=limit {
            let id = format!("next-{index}");
            deliver_steering(&mut screen, &writes, &id, CLIENT);
            report_kind(&mut screen, "claude", steering_ack(&id));
            report_kind(&mut screen, "claude", claude_stop(&id, "newer", false));
            replies(&messages, CLIENT);
        }
        assert!(replies(&messages, ClientId::new(2)).is_empty());
        if release == "timeout" {
            screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
            for client in [2, 3] {
                assert_eq!(
                    replies(&messages, ClientId::new(client))[0].outcome,
                    AgentOutcome::TimedOut
                );
            }
        }
        // Separate observation from waiter delivery, as on the screen thread, so an
        // admission or disconnect can happen while the completed result is protected.
        let stop = claude_stop("prompt", "old answer", true);
        let HookOutcome::Reported(agent) = hook_outcome("claude", &stop) else {
            panic!("expected completed report");
        };
        queue_report(
            &mut screen,
            TerminalId::new(7),
            "claude",
            stop,
            AgentReportState::Set(agent),
        );
        if release == "complete" {
            deliver_steering(&mut screen, &writes, "after-completion", CLIENT);
            for client in [2, 3] {
                let result = replies(&messages, ClientId::new(client));
                assert_eq!(result.len(), 1);
                assert_eq!(result[0].outcome, AgentOutcome::Completed);
                assert_eq!(result[0].submission_id.as_deref(), Some("parent"));
                assert_eq!(result[0].message.as_deref(), Some("old answer"));
                assert!(result[0].background);
            }
        } else if release == "disconnect" {
            screen.detach_agent_controls(ClientId::new(2));
            screen.detach_agent_controls(ClientId::new(3));
            assert!(replies(&messages, ClientId::new(2)).is_empty());
            assert!(replies(&messages, ClientId::new(3)).is_empty());
        }
        screen.agent_control(wait_submission("parent"), ClientId::new(4));
        assert_eq!(
            replies(&messages, ClientId::new(4))[0].outcome,
            AgentOutcome::StatusUnavailable
        );
    }
}

#[test]
fn claude_submission_background_is_independent_of_the_pane() {
    for next_background in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
        report_kind(&mut screen, "claude", steering_ack("next"));
        for (submission, prompt, client, background) in [
            ("parent", "prompt", CLIENT, true),
            ("next", "next", ClientId::new(2), next_background),
        ] {
            screen.agent_control(wait_submission(submission), ClientId::new(3));
            report_kind(
                &mut screen,
                "claude",
                claude_stop(prompt, submission, background),
            );
            for recipient in [client, ClientId::new(3)] {
                let result = replies(&messages, recipient);
                assert_eq!(result.len(), 1);
                assert_eq!(result[0].outcome, AgentOutcome::Completed);
                assert_eq!(result[0].background, background);
            }
        }
        // The newest confirmation carries the registry's current status for the pane.
        assert_eq!(screen.agent_status_for_test().background, next_background);
        if next_background {
            screen.agent_control(wait(AgentState::Busy), CLIENT);
            let pane_wait = replies(&messages, CLIENT);
            assert_eq!(pane_wait[0].outcome, AgentOutcome::Ok);
            assert!(pane_wait[0].background);
            report_kind(
                &mut screen,
                "claude",
                task_notification("notification", &["task"]),
            );
            report_kind(
                &mut screen,
                "claude",
                claude_stop("notification", "finished tasks", false),
            );
        }
        assert!(!screen.agent_status_for_test().background);
        for (submission, background) in [("parent", true), ("next", next_background)] {
            screen.agent_control(wait_submission(submission), CLIENT);
            let retained = replies(&messages, CLIENT);
            assert_eq!(retained[0].outcome, AgentOutcome::Completed);
            assert_eq!(retained[0].background, background);
            assert!(!retained[0].agents[0].background);
        }
    }
}

#[test]
fn notification_permission_wait_clears_only_after_delivered_enter() {
    for cli in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        complete_with_background(&mut screen, &messages, &writes, true);
        report_kind(
            &mut screen,
            "claude",
            task_notification("notification", &["bash"]),
        );
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_permission_prompt()),
                json!({
                    "prompt_id": "notification",
                }),
            ),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Down), cli);
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .set_suspended(true);
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .set_suspended(false);
        let worker = with_fields(
            &(hook("PreToolUse")),
            json!({
                "agent_id": "worker",
                "tool_use_id": "worker-question",
                "tool_name": "AskUserQuestion",
            }),
        );
        if cli {
            report_kind(&mut screen, "claude", worker.clone());
        }
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
        if cli {
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &worker,
                    json!({
                        "hook_event_name": "PostToolUse",
                    }),
                ),
            );
        }
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        // The notification is still running, and the parent's completion stays intact.
        report_kind(
            &mut screen,
            "claude",
            claude_stop("notification", "finished", false),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

pub(super) fn claude_background_permission_request(name: &str) -> AgentHook {
    with_fields(
        &(claude_worker(name, "worker")),
        json!({
            "tool_name": "Bash",
            "tool_use_id": "worker-bash",
        }),
    )
}

pub(super) fn claude_background_permission_wait(screen: &mut Screen, caller_id: bool) {
    report_kind(
        screen,
        "claude",
        claude_background_permission_request("PermissionRequest"),
    );
    report_kind(
        screen,
        "claude",
        with_fields(
            &(claude_permission_prompt()),
            json!({
                "prompt_id": caller_id.then_some("prompt"),
            }),
        ),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
}

#[test]
fn claude_background_permission_approval_restores_completed_parent_and_finishes_idle_wait() {
    for cli in [false, true] {
        for caller_id in [false, true] {
            for more_background in [false, true] {
                let (mut screen, messages, writes) = setup("claude");
                complete_with_background(&mut screen, &messages, &writes, true);
                report_kind(
                    &mut screen,
                    "claude",
                    claude_worker("SubagentStart", "worker"),
                );
                let (sender, plugins) = channels::unbounded();
                screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
                screen.core.background_plugin_subscriptions.insert(
                    (PluginId::new(99), CLIENT),
                    HashSet::from([EventType::PaneUpdate]),
                );
                claude_background_permission_wait(&mut screen, caller_id);
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
                assert!(screen.agent_status_for_test().background);
                // Terminal Enter has no CLI consumption receipt; observe the empty composer
                // so the idle wait also has independent evidence of input readiness.
                draft_frame(&mut screen, "claude", "", 0, Instant::now());
                let waiter = ClientId::new(2);
                screen.agent_control(wait(AgentState::Idle), waiter);
                assert!(replies(&messages, waiter).is_empty());
                for name in ["PreToolUse", "PostToolUse", "SubagentStop"] {
                    report_kind(
                        &mut screen,
                        "claude",
                        claude_background_permission_request(name),
                    );
                    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
                }
                report_kind(
                    &mut screen,
                    "claude",
                    task_notification("notification", &["worker"]),
                );
                // Registry idle cannot finish an in-flight notification turn.
                report_kind(&mut screen, "claude", background_idle("prompt"));
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
                assert!(replies(&messages, waiter).is_empty());
                let published: Vec<_> = plugins
                    .try_iter()
                    .flat_map(|(instruction, _)| {
                        let PluginInstruction::Update(updates) = instruction else {
                            return vec![];
                        };
                        updates
                    })
                    .filter_map(|(_, _, event)| {
                        let Event::PaneUpdate(manifest) = event else {
                            return None;
                        };
                        manifest
                            .panes
                            .values()
                            .flatten()
                            .find(|pane| pane.id == PANE)
                            .and_then(|pane| pane.process.agent.as_ref().map(|agent| agent.state))
                    })
                    .collect();
                assert!(published.contains(&AgentState::Waiting));
                assert!(published.contains(&AgentState::Busy));
                assert!(
                    !published.contains(&AgentState::Idle),
                    "permission approval must keep publishing aggregate activity"
                );
                report_kind(
                    &mut screen,
                    "claude",
                    claude_stop("notification", "Worker finished.", more_background),
                );
                if more_background {
                    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
                    assert!(screen.agent_status_for_test().background);
                    assert!(replies(&messages, waiter).is_empty());
                    report_kind(&mut screen, "claude", background_idle("notification"));
                }
                let done = replies(&messages, waiter);
                assert_eq!(done.len(), 1);
                assert_eq!(done[0].outcome, AgentOutcome::Ok);
                assert_eq!(done[0].message.as_deref(), Some("Worker finished."));
                assert!(!done[0].background);
                assert_eq!(done[0].agents[0].agent.state, AgentState::Idle);
                assert!(plugins.try_iter().any(|(instruction, _)| {
                    let PluginInstruction::Update(updates) = instruction else { return false };
                    updates.into_iter().any(|(_, _, event)| {
                        matches!(event, Event::PaneUpdate(manifest) if manifest.panes.values().flatten()
                            .any(|pane| pane.id == PANE && pane.process.agent.as_ref().is_some_and(|a| a.state == AgentState::Idle)))
                    })
                }));
            }
        }
    }
}

#[test]
fn claude_background_permission_repeated_dialogs_require_new_enter_and_preserve_drafts() {
    for cli in [false, true] {
        for early_enter in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            complete_with_background(&mut screen, &messages, &writes, true);
            if early_enter {
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
            }
            for _ in 0..2 {
                // Repeated Notifications and an earlier Enter cannot answer a new dialog.
                for _ in 0..2 {
                    claude_background_permission_wait(&mut screen, false);
                }
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Down), cli);
                assert_eq!(
                    screen.agent_status_for_test().agent.state,
                    AgentState::Waiting
                );
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
            }
            // Activity completion must not consume a draft typed after permission approval.
            screen.agent_write_for_test();
            draft_frame(
                &mut screen,
                "claude",
                "unsubmitted draft",
                17,
                Instant::now(),
            );
            let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
            report_kind(
                &mut screen,
                "claude",
                claude_background_permission_request("PostToolUse"),
            );
            report_kind(
                &mut screen,
                "claude",
                claude_worker("SubagentStop", "worker"),
            );
            report_kind(
                &mut screen,
                "claude",
                task_notification("notification", &["worker"]),
            );
            report_kind(
                &mut screen,
                "claude",
                claude_stop("notification", "finished", false),
            );
            let status = screen.agent_status_for_test();
            assert_eq!(status.agent.state, AgentState::Idle);
            assert!(!status.background);
            assert_eq!(
                status.not_ready_reason,
                Some(NotReadyReason::UnconsumedInput)
            );
            assert_eq!(
                screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
                revision
            );
            assert!(screen.core.tabs[&TabId::new(0)]
                .get_pane_with_id(PANE)
                .unwrap()
                .dump_screen(false, Some(CLIENT))
                .contains("unsubmitted draft"));
        }
    }
}

#[test]
fn claude_background_permission_unconfirmed_callers_remain_busy_after_approval() {
    for confirmation in [None, Some(false)] {
        for cli in [false, true] {
            let (mut screen, _held1, _held2) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            if let Some(complete) = confirmation {
                report_kind(
                    &mut screen,
                    "claude",
                    with_fields(
                        &(claude_stop("prompt", "still working", true)),
                        json!({
                            "_yinz_claude_turn_complete": complete,
                        }),
                    ),
                );
            }
            claude_background_permission_wait(&mut screen, true);
            permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
            report_kind(
                &mut screen,
                "claude",
                claude_stop("prompt", "finished", false),
            );
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        }
    }
}

#[test]
fn claude_background_permission_new_callers_invalidate_old_completion_evidence() {
    for recovered in [false, true] {
        for cli in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            complete_with_background(&mut screen, &messages, &writes, true);
            claude_background_permission_wait(&mut screen, false);
            if !recovered {
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                report_kind(
                    &mut screen,
                    "claude",
                    task_notification("notification", &["worker"]),
                );
            }
            report_kind(
                &mut screen,
                "claude",
                if recovered {
                    recovered_prompt("newer", "prompt")
                } else {
                    with_fields(
                        &(hook("UserPromptSubmit")),
                        json!({
                            "prompt_id": "newer",
                        }),
                    )
                },
            );
            if recovered {
                assert_eq!(
                    screen.agent_status_for_test().agent.state,
                    AgentState::Waiting
                );
            } else {
                report_kind(
                    &mut screen,
                    "claude",
                    with_fields(
                        &(claude_permission_prompt()),
                        json!({
                            "prompt_id": "newer",
                        }),
                    ),
                );
            }
            permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
            if recovered {
                report_kind(
                    &mut screen,
                    "claude",
                    task_notification("notification", &["worker"]),
                );
            }
            for stale in [
                background_idle("prompt"),
                claude_stop("notification", "older answer", false),
                claude_stop("prompt", "Started.", false),
            ] {
                report_kind(&mut screen, "claude", stale);
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
            }
            report_kind(
                &mut screen,
                "claude",
                claude_stop("newer", "new answer", false),
            );
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
            assert!(!screen.agent_status_for_test().background);
        }
    }
}

#[test]
fn claude_background_permission_approval_preserves_concurrent_worker_tools_after_stop() {
    for cli in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        complete_with_background(&mut screen, &messages, &writes, true);
        claude_background_permission_wait(&mut screen, false);
        for (worker, tool) in [
            ("one", "question-1"),
            ("one", "question-2"),
            ("two", "question-3"),
        ] {
            report_kind(
                &mut screen,
                "claude",
                claude_worker_input("PreToolUse", worker, Some(tool)),
            );
        }
        permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        report_kind(
            &mut screen,
            "claude",
            task_notification("notification", &["worker"]),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_stop("notification", "finished", false),
        );
        assert!(!screen.agent_status_for_test().background);
        let waiter = ClientId::new(2);
        for event in [
            claude_worker("SubagentStop", "one"),
            claude_worker("SubagentStop", "two"),
            claude_background_permission_request("PostToolUse"),
            claude_worker_input("PostToolUse", "one", Some("unrelated")),
            claude_worker_input("PostToolUse", "one", Some("question-1")),
            claude_worker_input("PostToolUse", "two", Some("question-3")),
        ] {
            report_kind(&mut screen, "claude", event);
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
        }
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PostToolUse", "one", Some("question-2")),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        screen.agent_control(wait(AgentState::Idle), waiter);
        let done = replies(&messages, waiter);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].message.as_deref(), Some("finished"));
    }
}

#[test]
fn claude_steering_delivery_is_bounded_during_continuous_background_output() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        claude_worker("SubagentStart", "worker"),
    );
    screen.agent_control(steering_prompt("next"), ClientId::new(2));
    assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
    let now = Instant::now();
    let mut delivered = Vec::new();
    // Advance a controlled clock; output is never quiet for the old 100 ms debounce.
    for tick in 0..=30 {
        let at = now + Duration::from_millis(tick * 50);
        screen.core.pane_output_activity.insert(PANE, at);
        if tick == 2 {
            report_kind(
                &mut screen,
                "claude",
                claude_worker("PostToolUse", "worker"),
            );
        }
        screen.refresh_agent_controls_at(at);
        delivered.extend(finish_paste(&writes));
    }
    assert_eq!(
        delivered,
        [&kill_lines()[..], b"\x1b[200~steer\x1b[201~\r"].concat()
    );
    assert!(replies(&messages, CLIENT).is_empty());
    assert!(replies(&messages, ClientId::new(2)).is_empty());
    report_kind(&mut screen, "claude", steering_ack("next"));
    // The registry still shows the worker running when the newest turn ends.
    report_kind(
        &mut screen,
        "claude",
        claude_stop("next", "next answer", true),
    );
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Completed
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "parent answer", false),
    );
    assert_eq!(
        replies(&messages, CLIENT)[0].outcome,
        AgentOutcome::Completed
    );
    assert_eq!(
        pane_state(&screen),
        AgentState::Busy,
        "worker remains active"
    );
}

#[test]
fn claude_steering_replaces_unconsumed_input_despite_unrelated_output() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", false), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(9));
    assert_eq!(finish_paste(&writes), b"x");
    // The terminal still shows the old empty editor. A spinner is not an input receipt.
    screen
        .core
        .pane_output_activity
        .insert(PANE, Instant::now() + Duration::from_millis(1));
    assert_eq!(
        screen.agent_status_for_test().not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    let mut preserving = steering_prompt("preserve");
    if let AgentRequest::Prompt { preserve_draft, .. } = &mut preserving {
        *preserve_draft = true;
    }
    screen.agent_control(preserving, ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Rejected
    );
    assert!(finish_paste(&writes).is_empty());
    screen.agent_control_with_clear(steering_prompt("replace"), ClientId::new(2), &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~steer\x1b[201~");
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    report_kind(&mut screen, "claude", steering_ack("replace"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("replace", "replaced", false),
    );
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Completed
    );
}

#[test]
fn claude_steering_preparation_stops_when_permission_or_question_hooks_arrive() {
    for waiting_hook in [
        claude_permission_prompt(),
        with_fields(
            &(hook("PreToolUse")),
            json!({
                "tool_name": "AskUserQuestion",
            }),
        ),
    ] {
        for stage in ["marker", "clear", "settling"] {
            let (mut screen, messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            screen.agent_control_with_clear(identified_prompt("parent", false), CLIENT, &writes);
            finish_paste(&writes);
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Submitted
            );

            screen.agent_control(steering_prompt("next"), ClientId::new(2));
            if stage != "marker" {
                assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
                screen.refresh_agent_controls();
            }
            // Keep the marker or clear acknowledgement pending across the hook.
            let mut queued = writes.try_iter().collect::<Vec<_>>();
            assert_eq!(queued.len(), 1);
            let PtyWriteInstruction::Write(bytes, _, Some(_)) = &queued[0].0 else {
                panic!("preparation must have a pending write");
            };
            if stage != "marker" {
                assert_eq!(bytes, &kill_lines());
            } else {
                assert_eq!(bytes, PROMPT_CLEAR_SPACE);
            }
            if stage == "settling" {
                // Acknowledge clearing before the hook; the report's initial refresh
                // starts the settling interval, with no prompt bytes delivered yet.
                queued.clear();
            }

            report_kind(&mut screen, "claude", waiting_hook.clone());
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
            let result = replies(&messages, ClientId::new(2));
            assert_eq!(result.len(), 1, "{waiting_hook:?}, stage={stage}");
            assert_eq!(result[0].outcome, AgentOutcome::Interrupted);
            assert_eq!(result[0].submission_id.as_deref(), Some("next"));
            assert!(!result[0].acknowledged);
            assert!(result[0]
                .message
                .as_ref()
                .unwrap()
                .contains("prompt was not sent"));
            assert!(finish_paste(&writes).is_empty());

            drop(queued);
            let now = Instant::now();
            for tick in 0..=3 {
                screen.refresh_agent_controls_at(now + Duration::from_millis(tick * 600));
                assert!(
                    finish_paste(&writes).is_empty(),
                    "no preparation, paste, or Enter after waiting"
                );
            }
            assert!(!screen.clearing_draft(PANE));
            assert!(replies(&messages, ClientId::new(2)).is_empty());

            report_kind(&mut screen, "claude", hook("PostToolUse"));
            report_kind(
                &mut screen,
                "claude",
                claude_stop("prompt", "parent answer", false),
            );
            screen.agent_control(wait_submission("parent"), CLIENT);
            let parent = replies(&messages, CLIENT);
            assert_eq!(parent.len(), 1);
            assert_eq!(parent[0].outcome, AgentOutcome::Completed);
            assert_eq!(parent[0].message.as_deref(), Some("parent answer"));
            assert!(finish_paste(&writes).is_empty());
        }
    }
}

#[test]
fn claude_steering_preparation_reports_failures_without_sending_the_prompt() {
    for failure in ["writer", "input", "conversation", "timeout"] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        screen.agent_control(steering_prompt("next"), CLIENT);
        for (instruction, _) in writes.try_iter() {
            if let PtyWriteInstruction::Write(bytes, _, Some(mut completion)) = instruction {
                assert_eq!(bytes, PROMPT_CLEAR_SPACE);
                if failure == "writer" {
                    completion.set_error_message("marker delivery failed".into());
                }
            }
        }
        match failure {
            "input" => {
                screen.agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
                assert_eq!(finish_paste(&writes), b"x");
            },
            "conversation" => report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("SessionStart")),
                    json!({
                        "session_id": "replacement",
                    }),
                ),
            ),
            _ => {},
        }
        screen.refresh_agent_controls_at(
            Instant::now() + Duration::from_secs(if failure == "timeout" { 31 } else { 1 }),
        );
        // Reports drain ready controls before applying their new identity. The clear
        // can already be queued, but replacement must prevent the prompt and Enter.
        assert_eq!(
            finish_paste(&writes),
            if failure == "conversation" {
                kill_lines()
            } else {
                vec![]
            },
            "{failure}"
        );
        screen.refresh_agent_controls();
        let result = replies(&messages, CLIENT);
        assert_eq!(result.len(), 1);
        assert!(!result[0].acknowledged);
        assert_eq!(
            result[0].outcome,
            match failure {
                "writer" => AgentOutcome::Failed,
                "input" => AgentOutcome::Interrupted,
                "conversation" => AgentOutcome::TargetChanged,
                _ => AgentOutcome::TimedOut,
            }
        );
        assert!(result[0]
            .message
            .as_ref()
            .unwrap()
            .contains("prompt was not sent"));
    }
}

#[test]
fn claude_terminal_hooks_retire_detached_confirmations_without_turn_ids() {
    for terminal_hook in ["StopFailure", "Interrupt"] {
        for older in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
            finish_paste(&writes);
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("UserPromptSubmit")),
                    json!({
                        "turn_id": null,
                    }),
                ),
            );
            if older {
                deliver_steering(&mut screen, &writes, "next", ClientId::new(2));
                report_kind(&mut screen, "claude", steering_ack("next"));
            }
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook(terminal_hook)),
                    json!({
                        "prompt_id": older.then_some("prompt"),
                        "turn_id": null,
                    }),
                ),
            );
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                if terminal_hook == "StopFailure" {
                    AgentOutcome::Failed
                } else {
                    AgentOutcome::Interrupted
                }
            );
            for complete in [false, true] {
                report_kind(
                    &mut screen,
                    "claude",
                    with_fields(
                        &(claude_stop("prompt", "stale", true)),
                        json!({
                            "turn_id": null,
                            "_yinz_claude_turn_complete": complete,
                        }),
                    ),
                );
                assert_eq!(
                    pane_state(&screen),
                    if older {
                        AgentState::Busy
                    } else {
                        AgentState::Idle
                    }
                );
                assert!(!screen.agent_status_for_test().background);
            }
            if older {
                assert!(replies(&messages, ClientId::new(2)).is_empty());
                report_kind(&mut screen, "claude", claude_stop("next", "success", false));
                assert_eq!(
                    replies(&messages, ClientId::new(2))[0].outcome,
                    AgentOutcome::Completed
                );
            }
            if terminal_hook == "StopFailure" {
                screen.agent_control(wait(AgentState::Idle), CLIENT);
                assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            }
        }
    }
}

#[test]
fn claude_steering_attempts_replacement_for_full_and_hidden_composers() {
    for hidden in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        draft_frame(&mut screen, "claude", "old draft", 9, Instant::now());
        if hidden {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?25l".to_vec())
                .unwrap();
        }
        screen.agent_control_with_clear(steering_prompt("next"), CLIENT, &writes);
        // A draft that stays on screen is killed again; one that cannot be read is not.
        let mut written = finish_paste(&writes);
        let now = Instant::now();
        for tick in 0..=40 {
            screen.refresh_agent_controls_at(now + Duration::from_millis(tick * 100));
            written.extend(finish_paste(&writes));
        }
        assert_eq!(
            written,
            [
                &kill_lines().repeat(if hidden { 0 } else { 7 })[..],
                b"\x1b[200~steer\x1b[201~\r"
            ]
            .concat()
        );
        assert!(replies(&messages, CLIENT).is_empty());
        report_kind(&mut screen, "claude", steering_ack("next"));
        report_kind(
            &mut screen,
            "claude",
            claude_stop("next", "delivered", false),
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Completed
        );
    }
}

#[test]
fn canonical_binding_during_preparation_is_pinned_for_later_checks() {
    for replacement in [None, Some("codex:replacement")] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        screen.agent_control_at(
            prompt(false),
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        finish_paste(&writes);
        let mut agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        agent.run_id = Some("codex:conversation".into());
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .set_pane_agent(PANE, Some(agent.clone()));
        screen.refresh_agent_controls_at(now + Duration::from_millis(1));
        assert_eq!(finish_paste(&writes), [3]);
        assert!(replies(&messages, CLIENT).is_empty());
        agent.run_id = replacement.map(str::to_owned);
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .set_pane_agent(PANE, Some(agent));
        screen.refresh_agent_controls_at(now + Duration::from_millis(2));
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::TargetChanged);
        assert_eq!(
            response.prompt_delivery,
            Some(yinz_types::agent::control::PromptDelivery::NotSent)
        );
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn attempted_prompt_writes_never_gain_unsent_evidence() {
    use yinz_types::agent::control::PromptDelivery;
    for failure in ["queue", "writer"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let now = Instant::now();
        let mut request = prompt(false);
        if let AgentRequest::Prompt { submission_id, .. } = &mut request {
            *submission_id = Some("failed-write".into());
        }
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        finish_paste(&writes);
        screen.refresh_agent_controls_at(now + Duration::from_millis(1));
        assert_eq!(finish_paste(&writes), [3]);
        screen.refresh_agent_controls_at(now + Duration::from_millis(2));
        if failure == "queue" {
            let (sender, receiver) = channels::unbounded();
            drop(receiver);
            let senders = &mut screen.tab_containing_pane_mut(PANE).unwrap().senders_mut();
            senders.to_pty_writer = Some(SenderWithContext::new(sender));
        }
        screen.refresh_agent_controls_at(now + Duration::from_millis(252));
        if failure == "writer" {
            for (instruction, _) in writes.try_iter() {
                if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
                    completion.set_error_message("prompt write failed".into());
                }
            }
            screen.refresh_agent_controls_at(now + Duration::from_millis(253));
        }
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Failed);
        assert_eq!(response.prompt_delivery, Some(PromptDelivery::Started));
        assert!(!response.acknowledged);
        screen.agent_control_at(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                submission_id: "failed-write".into(),
                timeout_ms: 1000,
            },
            crate::screen::agent_control::Reply::Client(CLIENT),
            now + Duration::from_secs(1),
        );
        screen.refresh_agent_controls_at(now + Duration::from_secs(3));
        let retained = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(retained.prompt_delivery, Some(PromptDelivery::Started));
    }
}

#[test]
fn controller_worker_stack_shares_region_and_survives_root_close() {
    use yinz_types::agent::control::AgentPlacement;
    let (mut screen, _held1, _held2) = setup("bash");
    let owner = PANE;
    let tab_id = screen.tab_id_containing_pane(owner).unwrap();
    let mut workers = vec![];
    for id in [88, 89, 90] {
        let pane = PaneId::Terminal(TerminalId::new(id));
        let destination = screen
            .resolve_agent_tab(AgentPlacement::ControllerStack(owner), None, CLIENT)
            .unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut completion = crate::route::NotificationEnd::new(tx);
        completion.agent_tab = Some(destination);
        screen
            .place_new_pane(
                NewPaneRequest {
                    completion_tx: Some(completion),
                    ..new_pane_request(
                        pane,
                        crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                    )
                },
                &mut Default::default(),
            )
            .unwrap();
        assert!(rx.try_recv().unwrap().error_message.is_none());
        workers.push(pane);
        assert_eq!(
            screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
            Some(owner)
        );
    }
    let tab = &screen.core.tabs[&tab_id];
    let first = tab
        .get_pane_with_id(workers[0])
        .unwrap()
        .position_and_size();
    for worker in &workers[1..] {
        let geom = tab.get_pane_with_id(*worker).unwrap().position_and_size();
        assert!(first.stacked.is_some());
        assert_eq!(geom.stacked, first.stacked);
        assert_eq!(geom.x, first.x);
        assert_eq!(geom.cols, first.cols);
    }
    screen.close_pane_explicitly(workers[0], None);
    assert_eq!(
        screen.core.tabs[&tab_id].owned_workers(owner),
        &workers[1..]
    );
    for worker in &workers[1..] {
        screen.close_pane_explicitly(*worker, None);
    }
    assert!(screen.core.tabs[&tab_id].owned_workers(owner).is_empty());
    assert!(screen.tab_containing_pane(owner).is_some());
}

#[test]
fn completed_worker_close_requires_latest_accepted_submission() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let submission = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .submission_id
        .unwrap();
    screen.agent_control(
        AgentRequest::CloseCompleted {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: "wrong".into(),
        },
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Rejected
    );
    assert!(screen.tab_containing_pane(PANE).is_some());
    screen.agent_control(
        AgentRequest::CloseCompleted {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: submission,
        },
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert!(screen.tab_containing_pane(PANE).is_none());
}

pub(super) fn close_completed(screen: &mut Screen, submission_id: &str) {
    screen.agent_control(
        AgentRequest::CloseCompleted {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: submission_id.into(),
        },
        CLIENT,
    );
}

#[test]
fn completed_worker_close_discards_subsequent_input() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let submission = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .submission_id
        .unwrap();
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"draft".to_vec(), false, CLIENT, None)
        .unwrap();
    screen.agent_control(
        AgentRequest::Status {
            pane_id: PANE,
            expected_session_id: None,
        },
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().agents[0].not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    // Identity guards still apply to a pane with unconsumed input.
    close_completed(&mut screen, "wrong");
    let rejected = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(rejected.outcome, AgentOutcome::Rejected);
    assert!(
        rejected
            .message
            .as_deref()
            .is_some_and(|m| m.contains("submission wrong is not the worker's latest submission")),
        "{rejected:?}"
    );
    assert!(screen.tab_containing_pane(PANE).is_some());
    close_completed(&mut screen, &submission);
    let closed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(closed.outcome, AgentOutcome::Ok);
    assert_eq!(
        closed.message.as_deref(),
        Some("closed; discarded unconsumed terminal input")
    );
    assert!(screen.tab_containing_pane(PANE).is_none());
}

/// Issue 106: input during an accepted turn ends only the prompt's observation. The
/// submission still completes, and its leftover input must not block cleanup.
#[test]
fn input_during_accepted_turn_is_retrievable_and_does_not_block_cleanup() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    screen.refresh_agent_controls();
    report(&mut screen, hook("UserPromptSubmit"));
    screen.agent_write_for_test();
    screen.refresh_agent_controls();
    let interrupted = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(interrupted.outcome, AgentOutcome::Interrupted);
    assert!(interrupted.acknowledged);
    let submission = interrupted.submission_id.clone().unwrap();
    assert!(interrupted
        .message
        .as_deref()
        .is_some_and(|m| m.contains(&format!(
            "agent wait terminal_7 --submission {submission} --conversation conversation"
        ))));
    screen.agent_write_for_test();
    report(&mut screen, hook("Stop"));
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: submission.clone(),
            timeout_ms: 1000,
        },
        CLIENT,
    );
    screen.refresh_agent_controls();
    let waited = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(waited.outcome, AgentOutcome::Completed, "{waited:?}");
    assert_eq!(
        waited.agents[0].not_ready_reason,
        Some(NotReadyReason::UnconsumedInput)
    );
    close_completed(&mut screen, &submission);
    let closed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(closed.outcome, AgentOutcome::Ok, "{closed:?}");
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn completed_worker_close_names_in_flight_control() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let submission = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .submission_id
        .unwrap();
    // Another client's observation still owns a control slot on this pane.
    screen.agent_control_with_clear(wait(AgentState::Busy), ClientId::new(2), &writes);
    close_completed(&mut screen, &submission);
    let rejected = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(rejected.outcome, AgentOutcome::Rejected);
    assert_eq!(
        rejected.message.as_deref(),
        Some("a Yinz control operation on the worker is still in flight")
    );
    assert!(screen.tab_containing_pane(PANE).is_some());
}

#[test]
fn controller_worker_stack_avoids_unrelated_stack() {
    use yinz_types::agent::control::AgentPlacement;
    let (mut screen, _held1, _held2) = setup("bash");
    let owner = PANE;
    let tab_id = screen.tab_id_containing_pane(owner).unwrap();
    let unrelated = PaneId::Terminal(TerminalId::new(87));
    screen
        .place_new_pane(
            NewPaneRequest {
                new_pane_placement: NewPanePlacement::Stacked {
                    pane_id_to_stack_under: Some(owner),
                    borderless: None,
                },
                ..new_pane_request(
                    unrelated,
                    crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                )
            },
            &mut Default::default(),
        )
        .unwrap();
    let mut workers = vec![];
    for id in [88, 89, 90] {
        let pane = PaneId::Terminal(TerminalId::new(id));
        let destination = screen
            .resolve_agent_tab(AgentPlacement::ControllerStack(owner), None, CLIENT)
            .unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut completion = crate::route::NotificationEnd::new(tx);
        completion.agent_tab = Some(destination);
        screen
            .place_new_pane(
                NewPaneRequest {
                    completion_tx: Some(completion),
                    ..new_pane_request(
                        pane,
                        crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                    )
                },
                &mut Default::default(),
            )
            .unwrap();
        assert!(rx.try_recv().unwrap().error_message.is_none());
        workers.push(pane);
        assert_eq!(
            screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
            Some(owner)
        );
    }
    let tab = &screen.core.tabs[&tab_id];
    let first = tab
        .get_pane_with_id(workers[0])
        .unwrap()
        .position_and_size();
    assert_ne!(
        first.stacked,
        tab.get_pane_with_id(unrelated)
            .unwrap()
            .position_and_size()
            .stacked
    );
    for worker in &workers[1..] {
        let geom = tab.get_pane_with_id(*worker).unwrap().position_and_size();
        assert!(first.stacked.is_some());
        assert_eq!(geom.stacked, first.stacked);
        assert_eq!(geom.x, first.x);
        assert_eq!(geom.cols, first.cols);
    }
    screen.close_pane_explicitly(workers[0], None);
    assert_eq!(
        screen.core.tabs[&tab_id].owned_workers(owner),
        &workers[1..]
    );
    for worker in &workers[1..] {
        screen.close_pane_explicitly(*worker, None);
    }
    assert!(screen.core.tabs[&tab_id].owned_workers(owner).is_empty());
    assert!(screen.tab_containing_pane(owner).is_some());
}

#[test]
fn controller_worker_stack_rejects_only_stack_space() {
    use yinz_types::agent::control::AgentPlacement;
    let (mut screen, _held1, _held2) =
        setup_with_size("bash", PaneTarget::Local, Size { cols: 20, rows: 8 });
    let owner = PANE;
    let tab_id = screen.tab_id_containing_pane(owner).unwrap();
    let unrelated = PaneId::Terminal(TerminalId::new(87));
    screen
        .place_new_pane(
            NewPaneRequest {
                new_pane_placement: NewPanePlacement::Stacked {
                    pane_id_to_stack_under: Some(owner),
                    borderless: None,
                },
                ..new_pane_request(
                    unrelated,
                    crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                )
            },
            &mut Default::default(),
        )
        .unwrap();
    screen.resize_to_screen(Size { cols: 6, rows: 5 }).unwrap();
    let pane = PaneId::Terminal(TerminalId::new(88));
    let destination = screen
        .resolve_agent_tab(AgentPlacement::ControllerStack(owner), None, CLIENT)
        .unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut completion = crate::route::NotificationEnd::new(tx);
    completion.agent_tab = Some(destination);
    screen
        .place_new_pane(
            NewPaneRequest {
                completion_tx: Some(completion),
                ..new_pane_request(
                    pane,
                    crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                )
            },
            &mut Default::default(),
        )
        .unwrap_err();
    assert!(rx.try_recv().unwrap().error_message.is_some());
    assert!(!screen.core.tabs[&tab_id]
        .owned_workers(owner)
        .contains(&pane));
    assert!(screen.get_pane_info(pane).is_none());
}

#[test]
fn completed_worker_close_preserves_related_panes() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};

    for composition in ["editor", "multipane", "pane_tabs"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        report(&mut screen, hook("Stop"));
        let submission = replies(&messages, CLIENT)
            .pop()
            .unwrap()
            .submission_id
            .unwrap();
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let editor = PaneId::Terminal(TerminalId::new(99));
        let (sender, _plugins) = channels::unbounded();
        tab.senders_mut()
            .replace_to_plugin(SenderWithContext::new(sender));
        match composition {
            "editor" => tab.replace_pane_with_editor_pane(editor, PANE).unwrap(),
            "multipane" => {
                tab.create_multipane(
                    [PaneId::Terminal(TerminalId::new(1)), PANE],
                    MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    0,
                    OverlayPlacement::dismissible(Some(FloatingPaneCoordinates::default())),
                )
                .unwrap();
            },
            _ => {
                tab.mount_pane_tabs(
                    PANE,
                    PaneTabsLayout {
                        active: 0,
                        tabs: ["Conversation", "Overview"]
                            .map(|label| PaneTabDescriptor {
                                metadata: Default::default(),
                                label: label.into(),
                                location: "yinz:fixture-plugin-for-tests".into(),
                                configuration: BTreeMap::new(),
                                initial_cwd: None,
                            })
                            .to_vec(),
                    },
                    0,
                    CLIENT,
                )
                .unwrap();
            },
        }
        screen.agent_control(
            AgentRequest::CloseCompleted {
                pane_id: PANE,
                expected_session_id: Some("conversation".into()),
                submission_id: submission,
            },
            CLIENT,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Rejected, "{composition}");
        assert_eq!(
            response.message.as_deref(),
            Some("worker cleanup would affect other panes")
        );
        let tab = screen.tab_containing_pane(PANE).unwrap();
        match composition {
            "editor" => assert!(tab.has_pane_with_pid(&editor)),
            "multipane" => assert!(tab.multipane_info(PANE).is_some()),
            _ => assert!(tab.pane_tabs_of(PANE).is_some()),
        }
    }
}

#[test]
fn controller_worker_stack_skips_hidden_workers() {
    use yinz_types::agent::control::AgentPlacement;

    for remaining_worker in [false, true] {
        for list_mode in [false, true] {
            let (mut screen, _held1, _held2) = setup("bash");
            screen.core.stacked_pane_list.set(list_mode);
            let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
            let first = PaneId::Terminal(TerminalId::new(88));
            let second = PaneId::Terminal(TerminalId::new(89));
            for id in [88, 89, 90] {
                if id == 89 && !remaining_worker {
                    continue;
                }
                if id == 90 {
                    screen
                        .core
                        .tabs
                        .get_mut(&tab_id)
                        .unwrap()
                        .suppress_pane(first, Some(CLIENT));
                }
                let destination = screen
                    .resolve_agent_tab(AgentPlacement::ControllerStack(PANE), None, CLIENT)
                    .unwrap();
                let (tx, mut rx) = tokio::sync::oneshot::channel();
                let mut completion = crate::route::NotificationEnd::new(tx);
                completion.agent_tab = Some(destination);
                screen
                    .place_new_pane(
                        NewPaneRequest {
                            completion_tx: Some(completion),
                            ..new_pane_request(
                                PaneId::Terminal(TerminalId::new(id)),
                                crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                            )
                        },
                        &mut Default::default(),
                    )
                    .unwrap();
                assert!(rx.try_recv().unwrap().error_message.is_none());
            }
            let tab = &screen.core.tabs[&tab_id];
            let newest = PaneId::Terminal(TerminalId::new(90));
            assert!(tab.can_anchor_tiled_stack(newest));
            assert!(!tab.can_anchor_tiled_stack(first));
            if remaining_worker {
                assert!(tab.can_anchor_tiled_stack(second));
                let a = tab.get_pane_with_id(second).unwrap().position_and_size();
                let b = tab.get_pane_with_id(newest).unwrap().position_and_size();
                assert_eq!((a.x, a.cols), (b.x, b.cols));
            }
        }
    }
}

#[test]
fn worker_stack_anchor_requires_a_tiled_region() {
    for floating in [false, true] {
        let placement = if floating {
            NewPanePlacement::Floating(None)
        } else {
            NewPanePlacement::default()
        };
        let (mut screen, _held1, _held2) = setup_with_placement(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            placement,
        );
        screen.core.stacked_pane_list.set(true);
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        assert_eq!(tab.can_anchor_tiled_stack(PANE), !floating);
        tab.new_pane(
            PaneId::Terminal(TerminalId::new(88)),
            None,
            None,
            false,
            true, // Focus the new member so the original anchor is hidden.
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(PANE),
                borderless: None,
            },
            Some(CLIENT),
            None,
        )
        .unwrap();
        assert_eq!(tab.can_anchor_tiled_stack(PANE), !floating);
        if !floating {
            assert!(tab.pane_is_hidden_stack_list_member(&PANE));
        }
    }
    let (mut screen, _held1, _held2) = setup("bash");
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.replace_pane_with_editor_pane(PaneId::Terminal(TerminalId::new(99)), PANE)
        .unwrap();
    assert!(!tab.can_anchor_tiled_stack(PANE));
}

#[test]
fn controller_worker_stack_preserves_focused_member() {
    use yinz_types::agent::control::AgentPlacement;

    for list_mode in [false, true] {
        for focus_worker in [false, true] {
            let (mut screen, _held1, _held2) = setup("bash");
            screen.core.stacked_pane_list.set(list_mode);
            let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
            let focused = PaneId::Terminal(TerminalId::new(89));
            for id in [88, 89, 90] {
                if id == 90 && focus_worker {
                    screen
                        .core
                        .tabs
                        .get_mut(&tab_id)
                        .unwrap()
                        .focus_pane_with_id(focused, false, false, CLIENT)
                        .unwrap();
                }
                let destination = screen
                    .resolve_agent_tab(AgentPlacement::ControllerStack(PANE), None, CLIENT)
                    .unwrap();
                let (tx, mut rx) = tokio::sync::oneshot::channel();
                let mut completion = crate::route::NotificationEnd::new(tx);
                completion.agent_tab = Some(destination);
                screen
                    .place_new_pane(
                        NewPaneRequest {
                            completion_tx: Some(completion),
                            ..new_pane_request(
                                PaneId::Terminal(TerminalId::new(id)),
                                crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                            )
                        },
                        &mut Default::default(),
                    )
                    .unwrap();
                assert!(rx.try_recv().unwrap().error_message.is_none());
                screen.render().unwrap();
            }
            let expected = if focus_worker { focused } else { PANE };
            assert_eq!(
                screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
                Some(expected)
            );
            assert!(!screen.get_pane_info(expected).unwrap().focus.is_suppressed);
            if list_mode {
                assert!(!screen.core.tabs[&tab_id]
                    .get_pane_with_id(expected)
                    .unwrap()
                    .position_and_size()
                    .rows
                    .is_fixed());
            }
        }
    }
}

#[test]
fn controller_worker_stack_respects_first_worker_pane_limit() {
    use yinz_types::agent::control::AgentPlacement;

    for limit in [1, 2] {
        let (mut screen, _held1, _held2) = setup_with_pane_limit(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::default(),
            Some(limit),
        );
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        let worker = PaneId::Terminal(TerminalId::new(88));
        let destination = screen
            .resolve_agent_tab(AgentPlacement::ControllerStack(PANE), None, CLIENT)
            .unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut completion = crate::route::NotificationEnd::new(tx);
        completion.agent_tab = Some(destination);
        let result = screen.place_new_pane(
            NewPaneRequest {
                completion_tx: Some(completion),
                ..new_pane_request(
                    worker,
                    crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                )
            },
            &mut Default::default(),
        );
        assert_eq!(result.is_err(), limit == 1);
        assert_eq!(rx.try_recv().unwrap().error_message.is_some(), limit == 1);
        assert_eq!(screen.core.tabs[&tab_id].get_tiled_pane_ids().len(), limit);
        assert_eq!(
            screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
            Some(PANE)
        );
        assert!(screen.get_pane_info(PANE).is_some());
        assert_eq!(screen.get_pane_info(worker).is_some(), limit == 2);
        assert_eq!(
            screen.core.tabs[&tab_id]
                .owned_workers(PANE)
                .contains(&worker),
            limit == 2
        );
    }
}

#[test]
fn controller_worker_stack_respects_subsequent_worker_pane_limit() {
    use yinz_types::agent::control::AgentPlacement;

    for limit in [2, 3] {
        let (mut screen, _held1, _held2) = setup_with_pane_limit(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::default(),
            Some(limit),
        );
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        let (to_pty, pty) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        screen
            .core
            .tabs
            .get_mut(&tab_id)
            .unwrap()
            .senders_mut()
            .to_pty = screen.core.bus.senders.to_pty.clone();
        let mut workers = vec![];
        for index in 0..limit {
            let worker = PaneId::Terminal(TerminalId::new(88 + index as u32));
            let destination = screen
                .resolve_agent_tab(AgentPlacement::ControllerStack(PANE), None, CLIENT)
                .unwrap();
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            let mut completion = crate::route::NotificationEnd::new(tx);
            completion.agent_tab = Some(destination);
            let result = screen.place_new_pane(
                NewPaneRequest {
                    completion_tx: Some(completion),
                    ..new_pane_request(
                        worker,
                        crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                    )
                },
                &mut Default::default(),
            );
            let at_capacity = index == limit - 1;
            assert_eq!(result.is_err(), at_capacity);
            let completion = rx.try_recv().unwrap();
            if at_capacity {
                assert!(completion.error_message.unwrap().contains("PaneLimit"));
                assert!(screen.get_pane_info(worker).is_none());
            } else {
                assert!(completion.error_message.is_none());
                workers.push(worker);
            }
            assert_eq!(screen.core.tabs[&tab_id].owned_workers(PANE), workers);
            assert_eq!(
                screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
                Some(PANE)
            );
            assert!(screen.get_pane_info(PANE).is_some());
            for existing in &workers {
                assert!(screen.get_pane_info(*existing).is_some());
            }
            assert!(pty.try_iter().all(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(id, _) => id != PANE && !workers.contains(&id),
                PtyInstruction::CloseTab(ids) => {
                    !ids.contains(&PANE) && workers.iter().all(|id| !ids.contains(id))
                },
                _ => true,
            }));
        }
    }
}

fn recovered_prompt(id: &str, predecessor: &str) -> AgentHook {
    flat_hook(json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "conversation",
        "prompt_id": id,
        "_yinz_claude_recovered_after": predecessor,
    }))
}

#[test]
fn claude_queued_prompt_recovery_finishes_the_missed_hook_fixture() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../yinz-process/src/unit/fixtures/claude-missed-queued-prompt.json"
    ))
    .unwrap();
    for background in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        for (index, raw) in fixture["reports"].as_array().unwrap().iter().enumerate() {
            let mut hook: AgentHook = serde_json::from_value(raw.clone()).unwrap();
            if background && index == 5 {
                hook.claude_mut().background = (Some(true)).into();
            }
            report_kind(&mut screen, "claude", hook);
            let expected = if index == 1 || (index == 5 && !background) {
                AgentState::Idle
            } else {
                AgentState::Busy
            };
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                expected,
                "report {index}, background {background}"
            );
        }
        if background {
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(background_idle("queued")),
                    json!({
                        "_yinz_claude_recovered_after": "prompt",
                    }),
                ),
            );
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        }
        let lifecycle = screen
            .capture_agent_tracking(PANE)
            .unwrap()
            .lifecycle
            .unwrap();
        assert_eq!(lifecycle.claude_prompt_id.as_deref(), Some("queued"));
        assert_eq!(
            lifecycle.last_message.as_deref(),
            Some("Second task finished.")
        );
    }
}

#[test]
fn claude_queued_prompt_recovery_deduplicates_native_hook_races_and_late_replay() {
    for native_first in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(&mut screen, "claude", claude_stop("prompt", "first", false));
        let native = steering_ack("queued");
        let recovered = recovered_prompt("queued", "prompt");
        let (first, second) = if native_first {
            (native, recovered.clone())
        } else {
            (recovered.clone(), native)
        };
        report_kind(&mut screen, "claude", first);
        report_kind(&mut screen, "claude", claude_stop("queued", "final", false));
        for duplicate in [second, recovered.clone(), recovered] {
            report_kind(&mut screen, "claude", duplicate);
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
            let lifecycle = screen
                .capture_agent_tracking(PANE)
                .unwrap()
                .lifecycle
                .unwrap();
            assert_eq!(lifecycle.last_message.as_deref(), Some("final"));
            assert_eq!(lifecycle.claude.turns.len(), 2);
        }
    }
}

#[test]
fn claude_queued_prompt_recovery_rejects_stale_conversations_predecessors_and_identities() {
    for change in [
        "newer_prompt",
        "conversation",
        "empty",
        "missing",
        "predecessor",
        "worker",
    ] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            claude_stop("prompt", "original", false),
        );
        let mut recovered = recovered_prompt("queued", "prompt");
        match change {
            "newer_prompt" => {
                report_kind(&mut screen, "claude", steering_ack("newer"));
                report_kind(&mut screen, "claude", claude_stop("newer", "newest", false));
            },
            "conversation" => report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("SessionStart")),
                    json!({
                        "session_id": "replacement",
                    }),
                ),
            ),
            "empty" => recovered.envelope.prompt_id = (Some(" ".into())).into(),
            "missing" => recovered.envelope.prompt_id = None.into(),
            "predecessor" => recovered.claude_mut().recovered_after = (Some("wrong".into())).into(),
            "worker" => recovered.envelope.agent_id = (Some("worker".into())).into(),
            _ => unreachable!(),
        }
        let before = screen
            .capture_agent_tracking(PANE)
            .unwrap()
            .lifecycle
            .unwrap();
        report_kind(&mut screen, "claude", recovered.clone());
        recovered.envelope.hook_event_name = "Stop".into();
        recovered.claude_mut().turn_complete = (Some(true)).into();
        recovered.message_mut().last_assistant_message = (Some("stale response".into())).into();
        report_kind(&mut screen, "claude", recovered);
        let after = screen
            .capture_agent_tracking(PANE)
            .unwrap()
            .lifecycle
            .unwrap();
        assert_eq!(after.claude_prompt_id, before.claude_prompt_id, "{change}");
        assert_eq!(after.last_message, before.last_message, "{change}");
        assert_eq!(after.conversation, before.conversation, "{change}");
        assert_eq!(
            after.claude.turns.len(),
            before.claude.turns.len(),
            "{change}"
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Idle,
            "{change}"
        );
    }
}

#[test]
fn claude_queued_prompt_recovery_cannot_acknowledge_pending_input_or_consume_a_draft() {
    for newer_draft in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("initial", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(&mut screen, "claude", claude_stop("prompt", "first", false));
        replies(&messages, CLIENT);
        if newer_draft {
            screen.agent_write_for_test();
            draft_frame(&mut screen, "claude", "new draft", 9, Instant::now());
        } else {
            deliver_steering(&mut screen, &writes, "pending", CLIENT);
        }
        let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
        // Even identical prose is not correlation evidence in a recovered report.
        let mut recovered = recovered_prompt("queued", "prompt");
        recovered.prompt_mut().prompt = HookField::Set("steer".into());
        report_kind(&mut screen, "claude", recovered.clone());
        recovered.envelope.hook_event_name = "Stop".into();
        recovered.claude_mut().turn_complete = (Some(true)).into();
        recovered.message_mut().last_assistant_message = (Some("recovered response".into())).into();
        report_kind(&mut screen, "claude", recovered);
        let responses = replies(&messages, CLIENT);
        assert!(responses.is_empty(), "{responses:?}");
        assert_eq!(
            screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
            revision
        );
        assert_ne!(
            screen
                .capture_agent_tracking(PANE)
                .unwrap()
                .lifecycle
                .unwrap()
                .input_revision,
            Some(revision)
        );
        if newer_draft {
            assert_eq!(
                screen.agent_status_for_test().not_ready_reason,
                Some(NotReadyReason::UnconsumedInput)
            );
            assert!(screen.core.tabs[&TabId::new(0)]
                .get_pane_with_id(PANE)
                .unwrap()
                .dump_screen(false, Some(CLIENT))
                .contains("new draft"));
        }
    }
}

#[test]
fn claude_queued_prompt_recovery_preserves_permission_wait_and_event_state() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(&mut screen, "claude", claude_stop("prompt", "first", false));
    report_kind(&mut screen, "claude", claude_permission_prompt());
    let before = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
    let (sender, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    report_kind(&mut screen, "claude", recovered_prompt("queued", "prompt"));
    assert_eq!(
        screen.get_pane_info(PANE).unwrap().process.agent.unwrap(),
        before
    );
    let tracking = screen.capture_agent_tracking(PANE).unwrap();
    let permission = tracking.permission_wait.unwrap();
    assert_eq!(permission.input_revision, revision);
    assert_eq!(permission.conversation, "conversation");
    let lifecycle = tracking.lifecycle.unwrap();
    assert_eq!(lifecycle.claude_prompt_id.as_deref(), Some("queued"));
    assert_eq!(lifecycle.claude.parent.unwrap().state, AgentState::Waiting);
    let events: Vec<_> = plugins
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(updates) => updates,
            _ => vec![],
        })
        .filter_map(|(_, _, event)| match event {
            Event::AgentEvent(event) => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, Some(AgentState::Waiting));
}

#[test]
fn claude_queued_prompt_recovery_native_evidence_correlates_once_without_reopening() {
    for native_first in [false, true] {
        for late in [false, true] {
            for matches in [false, true] {
                let (mut screen, messages, writes) = setup("claude");
                report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
                report_kind(&mut screen, "claude", claude_stop("prompt", "first", false));
                deliver_steering(&mut screen, &writes, "pending", CLIENT);
                replies(&messages, CLIENT);
                let (sender, plugins) = channels::unbounded();
                screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
                let mut native = steering_ack("queued");
                if !matches {
                    native.prompt_mut().prompt = HookField::Set("different input".into());
                }
                let recovered = recovered_prompt("queued", "prompt");
                let (first, second) = if native_first {
                    (native.clone(), recovered)
                } else {
                    (recovered, native.clone())
                };
                report_kind(&mut screen, "claude", first);
                if late {
                    report_kind(&mut screen, "claude", claude_stop("queued", "final", false));
                }
                report_kind(&mut screen, "claude", second);
                report_kind(&mut screen, "claude", native.clone());
                report_kind(&mut screen, "claude", native);
                if !late {
                    report_kind(&mut screen, "claude", claude_stop("queued", "final", false));
                    let responses = replies(&messages, CLIENT);
                    assert_eq!(
                        responses.len(),
                        1,
                        "native_first={native_first} late={late} matches={matches} {responses:?}"
                    );
                    assert_eq!(responses[0].acknowledged, matches);
                    assert_eq!(
                        responses[0].outcome,
                        if matches {
                            AgentOutcome::Completed
                        } else {
                            AgentOutcome::Interrupted
                        },
                        "native_first={native_first} late={late} matches={matches} {responses:?}"
                    );
                }
                // Capturing a handoff retires pending callers, so inspect it only after
                // checking the submission replies above.
                let lifecycle = screen
                    .capture_agent_tracking(PANE)
                    .unwrap()
                    .lifecycle
                    .unwrap();
                assert_eq!(lifecycle.claude.turns.len(), 2);
                assert_eq!(lifecycle.claude.sequence, 2);
                assert!(!lifecycle.claude.turns["queued"].awaiting_native_submit);
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
                assert_eq!(lifecycle.claude_confirmation, Some(true));
                assert_eq!(lifecycle.last_message.as_deref(), Some("final"));
                let accepts = plugins.try_iter().flat_map(|(instruction, _)| match instruction {
                    PluginInstruction::Update(updates) => updates,
                    _ => vec![],
                }).filter(|(_, _, event)| matches!(event, Event::AgentEvent(event) if event.hook == "UserPromptSubmit")).count();
                assert_eq!(accepts, 1);
            }
        }
    }
}

#[test]
fn claude_queued_prompt_recovery_native_replay_cannot_acknowledge_later_identical_input() {
    for native_first in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let native = steering_ack("queued");
        let recovered = recovered_prompt("queued", "prompt");
        let reports = if native_first {
            [native.clone(), recovered]
        } else {
            [recovered, native.clone()]
        };
        for report in reports {
            report_kind(&mut screen, "claude", report);
        }
        report_kind(&mut screen, "claude", claude_stop("queued", "final", false));
        deliver_steering(&mut screen, &writes, "later", CLIENT);
        replies(&messages, CLIENT);
        report_kind(&mut screen, "claude", native);
        assert!(replies(&messages, CLIENT).is_empty());
        screen.agent_control(wait_submission("later"), ClientId::new(2));
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
        let observed = replies(&messages, ClientId::new(2));
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].outcome, AgentOutcome::TimedOut);
        assert!(!observed[0].acknowledged);
    }
}

fn launch_transaction_worker(
    screen: &mut Screen,
    id: u32,
) -> (
    std::sync::Arc<yinz_bus::agent_launch::LaunchGate>,
    crate::route::ActionCompletionResult,
) {
    launch_transaction_worker_after_resolve(screen, PANE, id, |_| {})
}

fn launch_transaction_worker_after_resolve(
    screen: &mut Screen,
    controller: PaneId,
    id: u32,
    before_admission: impl FnOnce(&mut Screen),
) -> (
    std::sync::Arc<yinz_bus::agent_launch::LaunchGate>,
    crate::route::ActionCompletionResult,
) {
    launch_transaction_tagged_worker(screen, controller, id, Default::default(), before_admission)
}

fn launch_transaction_tagged_worker(
    screen: &mut Screen,
    controller: PaneId,
    id: u32,
    pane_metadata: yinz_types::data::PaneMetadataMap,
    before_admission: impl FnOnce(&mut Screen),
) -> (
    std::sync::Arc<yinz_bus::agent_launch::LaunchGate>,
    crate::route::ActionCompletionResult,
) {
    let terminal = TerminalId::new(id);
    let gate = std::sync::Arc::new(yinz_bus::agent_launch::LaunchGate::new(
        format!("test.{id}"),
        false,
    ));
    gate.allocated(terminal);
    screen
        .core
        .bus
        .senders
        .launches
        .gates
        .lock()
        .unwrap()
        .insert(terminal, gate.clone());
    let destination = screen
        .resolve_agent_tab(
            yinz_types::agent::control::AgentPlacement::ControllerStack(controller),
            None,
            CLIENT,
        )
        .unwrap();
    let tab = destination.tab_id;
    before_admission(screen);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut completion = crate::route::NotificationEnd::new(tx);
    completion.agent_tab = Some(destination);
    completion.launch = Some(gate.clone());
    completion.pane_metadata = pane_metadata;
    let _ = screen.place_new_pane(
        NewPaneRequest {
            completion_tx: Some(completion),
            ..new_pane_request(
                PaneId::Terminal(terminal),
                crate::pty::ClientTabIndexOrPaneId::TabIndexNoFocus(tab),
            )
        },
        &mut Default::default(),
    );
    (gate, rx.try_recv().unwrap())
}

#[test]
fn launch_transaction_writes_pane_metadata_on_placement() {
    let marker = serde_json::json!({
        "controller": {"session": "s", "paneId": "terminal_0"},
        "role": "implement",
        "taskId": "task",
    });
    let metadata: yinz_types::data::PaneMetadataMap =
        [("yinz.lifecycle.worker".to_owned(), marker.clone())].into();
    let worker = PaneId::Terminal(TerminalId::new(88));

    let (mut screen, _held1, _held2) = setup_with_size(
        "bash",
        PaneTarget::Local,
        Size {
            cols: 105,
            rows: 59,
        },
    );
    let (gate, result) =
        launch_transaction_tagged_worker(&mut screen, PANE, 88, metadata.clone(), |_| {});
    assert!(result.error_message.is_none(), "{result:?}");
    assert!(gate.snapshot().slot.is_some());
    assert_eq!(screen.get_pane_info(worker).unwrap().metadata, metadata);
    assert!(screen.get_pane_info(PANE).unwrap().metadata.is_empty());

    // A launch that would overflow the session budget is refused before it is placed, rather
    // than leaving an untagged worker behind.
    let (mut screen, _held1, _held2) = setup_with_size(
        "bash",
        PaneTarget::Local,
        Size {
            cols: 105,
            rows: 59,
        },
    );
    screen
        .warp
        .released_metadata_bytes
        .insert(1, yinz_types::data::MAX_SESSION_METADATA_BYTES);
    let (gate, result) = launch_transaction_tagged_worker(&mut screen, PANE, 88, metadata, |_| {});
    let error = result.error_message.unwrap_or_default();
    assert!(
        error.contains("session pane metadata exceeds 4 MiB"),
        "{error}"
    );
    assert_eq!(
        gate.snapshot().revoked,
        Some(yinz_types::agent::launch::LaunchReason::InvalidRequest)
    );
    assert!(gate.snapshot().slot.is_none());
    assert!(screen.get_pane_info(worker).is_none());
}

#[test]
fn launch_transaction_destination_rejection_has_typed_reason_and_no_side_effects() {
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};
    for (placement, expected) in [
        (
            AgentPlacement::ControllerStack(PaneId::Terminal(TerminalId::new(999))),
            LaunchReason::ControllerClosed,
        ),
        (
            AgentPlacement::Tab(TabId::new(999)),
            LaunchReason::DestinationClosed,
        ),
    ] {
        let (mut screen, _held1, _held2) = setup("bash");
        let before = screen.core.tabs.keys().copied().collect::<Vec<_>>();
        let focus = screen.core.active_tab_ids.clone();
        let gate = yinz_bus::agent_launch::LaunchGate::new("test.destination".into(), false);
        assert!(screen
            .resolve_launch_tab(placement, None, CLIENT, None, &gate)
            .is_err());
        assert_eq!(gate.snapshot().revoked, Some(expected));
        assert!(gate.snapshot().destination.is_none());
        assert_eq!(screen.core.tabs.keys().copied().collect::<Vec<_>>(), before);
        assert_eq!(screen.core.active_tab_ids, focus);
    }
}

#[test]
fn launch_transaction_controller_move_follows_before_admission_and_revokes_after_it() {
    for move_before_admission in [false, true] {
        let (mut screen, _held1, _held2) = setup("bash");
        new_tab(&mut screen, 2, TabId::new(1));
        let move_controller = |screen: &mut Screen| {
            let moved = screen
                .break_multiple_panes_to_tab_with_id(vec![PANE], TabId::new(1), false, CLIENT)
                .unwrap();
            assert!(moved.succeeded(), "{moved:?}");
        };
        let (gate, result) =
            launch_transaction_worker_after_resolve(&mut screen, PANE, 88, |screen| {
                if move_before_admission {
                    move_controller(screen);
                }
            });
        assert!(result.error_message.is_none(), "{result:?}");
        let slot = gate.snapshot().slot.unwrap();
        assert_eq!(slot.tab_id, TabId::new(usize::from(move_before_admission)));
        if !move_before_admission {
            move_controller(&mut screen);
        }
        screen.revalidate_launches();
        if move_before_admission {
            assert!(screen.validate_launch_slot(TerminalId::new(88)).is_ok());
            assert!(gate.claim());
        } else {
            assert_eq!(
                gate.snapshot().revoked,
                Some(yinz_types::agent::launch::LaunchReason::ControllerMoved)
            );
            assert!(!gate.claim());
        }
        assert_eq!(
            screen.tab_id_containing_pane(PaneId::Terminal(TerminalId::new(88))),
            Some(slot.tab_id)
        );
    }
}

#[test]
fn launch_transaction_floating_controller_admits_first_worker_in_empty_tiled_layer() {
    for list_mode in [false, true] {
        let (mut screen, _held1, _held2) = setup_with_placement(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::Floating(None),
        );
        screen.core.stacked_pane_list.set(list_mode);
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        assert!(screen.core.tabs[&tab_id].get_tiled_pane_ids().is_empty());
        let controller = screen.core.tabs[&tab_id]
            .get_pane_with_id(PANE)
            .unwrap()
            .position_and_size();
        for id in [88, 89] {
            let (gate, result) = launch_transaction_worker(&mut screen, id);
            assert!(result.error_message.is_none(), "{result:?}");
            let slot = gate.snapshot().slot.unwrap();
            assert!(screen.core.tabs[&tab_id].can_anchor_tiled_stack(slot.pane_id));
            assert!(screen.validate_launch_slot(TerminalId::new(id)).is_ok());
            assert_eq!(
                screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
                Some(PANE)
            );
            assert_eq!(
                screen.core.tabs[&tab_id]
                    .get_pane_with_id(PANE)
                    .unwrap()
                    .position_and_size(),
                controller
            );
        }
        let workers = [88, 89].map(|id| PaneId::Terminal(TerminalId::new(id)));
        assert_eq!(screen.core.tabs[&tab_id].owned_workers(PANE), workers);
        let mut members = screen
            .core
            .tabs
            .get_mut(&tab_id)
            .unwrap()
            .worker_region_members(workers[0]);
        members.sort();
        assert_eq!(members, workers);
    }
}

#[test]
fn launch_transaction_empty_tiled_worker_checks_capacity_and_size() {
    use yinz_types::agent::launch::LaunchReason;

    for (limit, size, expected) in [
        (
            Some(0),
            Size { cols: 80, rows: 24 },
            LaunchReason::PaneLimit,
        ),
        (
            None,
            Size { cols: 4, rows: 24 },
            LaunchReason::InsufficientRoom,
        ),
        (
            None,
            Size { cols: 80, rows: 4 },
            LaunchReason::InsufficientRoom,
        ),
    ] {
        let (mut screen, _held1, _held2) = setup_with_pane_limit(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::Floating(None),
            limit,
        );
        if limit.is_none() {
            screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        }
        screen.resize_to_screen(size).unwrap();
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        let focus = screen.core.tabs[&tab_id].get_active_pane_id(CLIENT);
        let (gate, result) = launch_transaction_worker(&mut screen, 88);
        assert!(result.error_message.is_some());
        assert_eq!(gate.snapshot().revoked, Some(expected));
        assert!(gate.snapshot().slot.is_none());
        assert!(screen.core.tabs[&tab_id].get_tiled_pane_ids().is_empty());
        assert_eq!(screen.core.tabs[&tab_id].get_active_pane_id(CLIENT), focus);
        assert!(screen.get_pane_info(PANE).is_some());
        assert!(screen
            .get_pane_info(PaneId::Terminal(TerminalId::new(88)))
            .is_none());
    }
}

#[test]
fn launch_transaction_floating_and_overlay_controllers_keep_both_clients_focus() {
    for placement in [
        NewPanePlacement::Floating(None),
        NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
    ] {
        let (mut screen, _held1, _held2) = setup_with_placement(
            "bash",
            PaneTarget::Local,
            Size {
                cols: 105,
                rows: 59,
            },
            placement,
        );
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        let focus =
            [CLIENT, other].map(|client| screen.core.tabs[&tab_id].get_active_pane_id(client));
        let active_tabs = screen.core.active_tab_ids.clone();
        let controller = screen.core.tabs[&tab_id]
            .get_pane_with_id(PANE)
            .unwrap()
            .position_and_size();
        let overlays = screen.core.tabs[&tab_id].overlays_are_rendered();
        for id in [88, 89] {
            let (gate, result) = launch_transaction_worker(&mut screen, id);
            assert!(result.error_message.is_none(), "{result:?}");
            let slot = gate.snapshot().slot.unwrap();
            assert_eq!(slot.tab_id, tab_id);
            assert!(screen.validate_launch_slot(TerminalId::new(id)).is_ok());
            assert_eq!(
                [CLIENT, other].map(|client| screen.core.tabs[&tab_id].get_active_pane_id(client)),
                focus
            );
            assert_eq!(screen.core.active_tab_ids, active_tabs);
            assert_eq!(
                screen.core.tabs[&tab_id]
                    .get_pane_with_id(PANE)
                    .unwrap()
                    .position_and_size(),
                controller
            );
            assert_eq!(screen.core.tabs[&tab_id].overlays_are_rendered(), overlays);
            assert!(!screen
                .core
                .tabs
                .get_mut(&tab_id)
                .unwrap()
                .worker_region_members(slot.pane_id)
                .contains(&PANE));
        }
    }
}

#[test]
fn launch_transaction_splits_only_controller_stack_in_incident_geometry() {
    for list_mode in [false, true] {
        let (mut screen, _held1, _held2) = setup_with_size(
            "bash",
            PaneTarget::Local,
            Size {
                cols: 105,
                rows: 59,
            },
        );
        screen.core.stacked_pane_list.set(list_mode);
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        let tab_id = screen.tab_id_containing_pane(PANE).unwrap();
        let old = PaneId::Terminal(TerminalId::new(87));
        screen
            .core
            .tabs
            .get_mut(&tab_id)
            .unwrap()
            .new_pane(
                old,
                None,
                None,
                false,
                false,
                NewPanePlacement::Stacked {
                    pane_id_to_stack_under: Some(PANE),
                    borderless: None,
                },
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            screen
                .core
                .tabs
                .get_mut(&tab_id)
                .unwrap()
                .worker_region_members(PANE)
                .len(),
            2
        );
        for id in [88, 89] {
            let (gate, result) = launch_transaction_worker(&mut screen, id);
            assert!(result.error_message.is_none(), "{result:?}");
            let slot = gate.snapshot().slot.unwrap();
            assert!(slot.worker_region.is_some());
            let size = screen.validate_launch_slot(TerminalId::new(id)).unwrap();
            assert!(size.cols > 1 && size.rows > 1, "{size:?}");
            assert_eq!(
                screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
                Some(PANE)
            );
            assert_eq!(
                screen
                    .core
                    .tabs
                    .get_mut(&tab_id)
                    .unwrap()
                    .worker_region_members(PANE)
                    .len(),
                2
            );
            assert!(screen
                .core
                .tabs
                .get_mut(&tab_id)
                .unwrap()
                .worker_region_members(slot.pane_id)
                .iter()
                .all(|id| ![PANE, old].contains(id)));
        }
    }
}

#[test]
fn launch_transaction_rejected_admission_keeps_layout_and_has_no_hidden_orphan() {
    for (limit, fullscreen) in [(None, false), (Some(1), false), (None, true)] {
        let (mut screen, _held1, _held2) = setup_with_pane_limit(
            "bash",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::default(),
            limit,
        );
        if !fullscreen {
            screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        }
        screen.resize_to_screen(Size { cols: 6, rows: 5 }).unwrap();
        let tab = screen.tab_id_containing_pane(PANE).unwrap();
        if fullscreen {
            screen
                .core
                .tabs
                .get_mut(&tab)
                .unwrap()
                .toggle_pane_fullscreen(PANE);
        }
        assert_eq!(screen.core.tabs[&tab].is_fullscreen_active(), fullscreen);
        let geom = screen.core.tabs[&tab]
            .get_pane_with_id(PANE)
            .unwrap()
            .position_and_size();
        let (gate, result) = launch_transaction_worker(&mut screen, 88);
        assert!(result.error_message.is_some());
        assert!(gate.snapshot().slot.is_none());
        assert!(!gate.claim());
        assert_eq!(
            gate.snapshot().revoked,
            Some(if limit.is_some() {
                yinz_types::agent::launch::LaunchReason::PaneLimit
            } else {
                yinz_types::agent::launch::LaunchReason::InsufficientRoom
            })
        );
        assert!(screen
            .get_pane_info(PaneId::Terminal(TerminalId::new(88)))
            .is_none());
        assert_eq!(
            screen.core.tabs[&tab]
                .get_pane_with_id(PANE)
                .unwrap()
                .position_and_size(),
            geom
        );
        assert_eq!(
            screen.core.tabs[&tab].get_active_pane_id(CLIENT),
            Some(PANE)
        );
        assert_eq!(screen.core.tabs[&tab].is_fullscreen_active(), fullscreen);
    }
}

#[test]
fn launch_transaction_region_survives_root_close_and_hidden_list_members() {
    for list_mode in [false, true] {
        let (mut screen, _held1, _held2) = setup("bash");
        screen.core.stacked_pane_list.set(list_mode);
        let (first, _held) = launch_transaction_worker(&mut screen, 88);
        let (second, result) = launch_transaction_worker(&mut screen, 89);
        assert!(result.error_message.is_none(), "{result:?}");
        let region = second.snapshot().slot.unwrap().worker_region;
        assert_eq!(first.snapshot().slot.unwrap().worker_region, region);
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(88)), None);
        screen.revalidate_launches();
        assert!(screen.validate_launch_slot(TerminalId::new(89)).is_ok());
        let (third, result) = launch_transaction_worker(&mut screen, 90);
        assert!(result.error_message.is_none(), "{result:?}");
        assert_eq!(third.snapshot().slot.unwrap().worker_region, region);
        assert_eq!(
            screen.core.tabs[&TabId::new(0)].get_active_pane_id(CLIENT),
            Some(PANE)
        );
    }
}

#[test]
fn launch_transaction_dissolved_group_cannot_revive_completed_region_ownership() {
    let (mut screen, _held1, _held2) = setup("bash");
    let (first, _held) = launch_transaction_worker(&mut screen, 88);
    let (second, result) = launch_transaction_worker(&mut screen, 89);
    assert!(result.error_message.is_none());
    for gate in [&first, &second] {
        assert!(gate.claim());
        gate.running();
        gate.registered();
        assert!(gate.handoff());
    }
    let key = (PANE, TabId::new(0));
    let original_region = second.snapshot().slot.unwrap().worker_region.unwrap();
    let mut original_geoms = Vec::new();
    for id in [88, 89] {
        let pane = screen
            .core
            .tabs
            .get_mut(&key.1)
            .unwrap()
            .get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(id)))
            .unwrap();
        let original = pane.position_and_size();
        original_geoms.push((id, original));
        let mut standalone = original;
        standalone.stacked = None;
        pane.set_geom(standalone);
    }
    screen.revalidate_launches();
    assert!(screen.core.tabs[&key.1].worker_region_id(key.0).is_none());
    // Even identical panes and recycled classic stack IDs cannot resurrect retired ownership.
    for (id, original) in original_geoms {
        screen
            .core
            .tabs
            .get_mut(&key.1)
            .unwrap()
            .get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(id)))
            .unwrap()
            .set_geom(original);
    }
    let (third, result) = launch_transaction_worker(&mut screen, 90);
    assert!(result.error_message.is_none(), "{result:?}");
    assert_ne!(
        third.snapshot().slot.unwrap().worker_region,
        Some(original_region)
    );
    assert_eq!(
        screen.core.tabs[&key.1].get_active_pane_id(CLIENT),
        Some(PANE)
    );
}

#[test]
fn launch_transaction_only_confirmed_warp_departure_retires_worker_ownership() {
    for whole_tab in [false, true] {
        let (mut screen, _held1, _held2) = setup("bash");
        let terminal = TerminalId::new(88);
        let pane = PaneId::Terminal(terminal);
        let (gate, result) = launch_transaction_worker(&mut screen, terminal.get());
        assert!(result.error_message.is_none());
        assert!(gate.claim());
        gate.running();
        gate.registered();
        assert!(gate.handoff());
        let released = |id| {
            Ok(released_for_warp(ReleasedPane::Local(ReleasedPtyHost {
                host_id: yinz_types::internal_ids::SupervisorId::new(format!("worker-{id}")),
                host_pid: ProcessId::new(1),
                control_socket: Some(PathBuf::from(format!("/tmp/worker-{id}.sock"))),
            })))
        };
        if whole_tab {
            let (tab, _, prepared) = screen
                .check_tab_can_be_warped(Some(TabId::new(0)), CLIENT)
                .unwrap();
            assert!(screen
                .take_released_tab_for_warp(
                    None,
                    tab,
                    vec![(terminal, Err("release failed".into()))],
                    prepared
                )
                .is_err());
        } else {
            assert!(screen
                .take_released_pane_for_warp(None, terminal, Err("release failed".into()))
                .is_err());
        }
        assert!(!gate.snapshot().departed);
        assert!(screen.get_pane_info(pane).is_some());
        if whole_tab {
            let (tab, terminals, prepared) = screen
                .check_tab_can_be_warped(Some(TabId::new(0)), CLIENT)
                .unwrap();
            let addresses = terminals.into_iter().map(|id| (id, released(id))).collect();
            screen
                .take_released_tab_for_warp(None, tab, addresses, prepared)
                .unwrap();
        } else {
            screen
                .take_released_pane_for_warp(None, terminal, released(terminal))
                .unwrap();
        }
        assert!(screen.get_pane_info(pane).is_none());
        let state = gate.snapshot();
        assert!(state.departed);
        assert!(!state.exited && !state.cleanup_started && !state.cleanup_confirmed);
    }
}

#[test]
fn controller_close_releases_workers_in_the_previous_tab() {
    let (mut screen, _held1, _held2) = setup("bash");
    let source = TabId::new(0);
    let destination = TabId::new(1);
    let (_held, result) = launch_transaction_worker(&mut screen, 88);
    assert!(result.error_message.is_none());
    new_tab(&mut screen, 2, destination);
    assert!(screen
        .break_multiple_panes_to_tab_with_id(vec![PANE], destination, false, CLIENT)
        .unwrap()
        .succeeded());
    assert_eq!(screen.core.tabs[&source].owned_workers(PANE).len(), 1);
    screen.close_pane_explicitly(PANE, None);
    assert!(screen.core.tabs[&source].owned_workers(PANE).is_empty());
}

#[test]
fn launch_transaction_controller_close_revokes_pending_but_preserves_committed_workers() {
    for committed in [false, true] {
        let (mut screen, _held1, _held2) = setup("bash");
        let (gate, result) = launch_transaction_worker(&mut screen, 88);
        assert!(result.error_message.is_none());
        if committed {
            assert!(gate.claim());
            gate.running();
            gate.registered();
            assert!(gate.handoff());
        }
        screen.close_pane_explicitly(PANE, None);
        screen.revalidate_launches();
        assert_eq!(gate.snapshot().revoked.is_none(), committed);
        if !committed {
            assert!(!gate.claim());
        } else {
            assert!(screen
                .get_pane_info(PaneId::Terminal(TerminalId::new(88)))
                .is_some());
        }
    }
}

#[test]
fn launch_transaction_pending_placeholders_serialize_capacity_and_first_region_creation() {
    for limit in [2, 3] {
        let (mut screen, _held1, _held2) = setup_with_pane_limit(
            "bash",
            PaneTarget::Local,
            Size {
                cols: 105,
                rows: 59,
            },
            NewPanePlacement::default(),
            Some(limit),
        );
        let (first, result) = launch_transaction_worker(&mut screen, 88);
        assert!(result.error_message.is_none());
        let (second, result) = launch_transaction_worker(&mut screen, 89);
        assert_eq!(result.error_message.is_none(), limit == 3);
        if limit == 3 {
            assert_eq!(
                first.snapshot().slot.unwrap().worker_region,
                second.snapshot().slot.unwrap().worker_region
            );
            assert!(
                screen
                    .validate_launch_slot(TerminalId::new(88))
                    .unwrap()
                    .rows
                    > 1
            );
        } else {
            assert!(!second.claim());
            assert_eq!(
                second.snapshot().revoked,
                Some(yinz_types::agent::launch::LaunchReason::PaneLimit)
            );
        }
    }
}

#[test]
fn launch_transaction_sweep_refreshes_one_tab_once_for_two_controllers() {
    use crate::screen::launch_transaction::OWNERSHIP_REFRESHES;
    use yinz_types::agent::launch::LaunchReason;

    let (mut screen, _held1, _held2) = setup("bash");
    let (first, result) = launch_transaction_worker(&mut screen, 88);
    assert!(result.error_message.is_none(), "{result:?}");
    let other_controller = PaneId::Terminal(TerminalId::new(1));
    let (second, result) =
        launch_transaction_worker_after_resolve(&mut screen, other_controller, 89, |_| {});
    assert!(result.error_message.is_none(), "{result:?}");
    let slot = first.snapshot().slot.unwrap();
    let other_slot = second.snapshot().slot.unwrap();
    assert_eq!(slot.tab_id, other_slot.tab_id);
    assert_ne!(slot.worker_region, other_slot.worker_region);

    let tab = screen.core.tabs.get_mut(&slot.tab_id).unwrap();
    tab.new_stacked_pane(
        PaneId::Terminal(TerminalId::new(99)),
        None,
        None,
        false,
        false,
        Some(slot.pane_id),
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(tab.worker_region_id(PANE), slot.worker_region.as_deref());
    OWNERSHIP_REFRESHES.set(0);
    screen.revalidate_launches();
    assert_eq!(OWNERSHIP_REFRESHES.get(), 1);
    assert_eq!(
        first.snapshot().revoked,
        Some(LaunchReason::PlacementRevoked)
    );
    assert_eq!(second.snapshot().revoked, None);
    assert!(!screen
        .core
        .managed_reservations
        .contains_key(&TerminalId::new(88)));
    assert!(screen
        .core
        .managed_reservations
        .contains_key(&TerminalId::new(89)));
    assert_eq!(
        screen.core.tabs[&slot.tab_id].worker_region_id(other_controller),
        other_slot.worker_region.as_deref()
    );
}

#[test]
fn launch_transaction_changed_group_or_tab_incarnation_cannot_authorize_start() {
    for reused_tab in [false, true] {
        let (mut screen, _held1, _held2) = setup("bash");
        let (gate, result) = launch_transaction_worker(&mut screen, 88);
        assert!(result.error_message.is_none());
        let slot = gate.snapshot().slot.unwrap();
        if reused_tab {
            let old = screen.core.tabs.remove(&slot.tab_id).unwrap();
            new_tab(&mut screen, 1, slot.tab_id);
            assert_ne!(
                screen.core.tabs[&slot.tab_id].agent_tab_incarnation(),
                old.agent_tab_incarnation()
            );
        } else {
            screen
                .core
                .tabs
                .get_mut(&slot.tab_id)
                .unwrap()
                .new_pane(
                    PaneId::Terminal(TerminalId::new(99)),
                    None,
                    None,
                    false,
                    false,
                    NewPanePlacement::Stacked {
                        pane_id_to_stack_under: Some(slot.pane_id),
                        borderless: None,
                    },
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(
                screen.validate_launch_slot(TerminalId::new(88)),
                Err(yinz_types::agent::launch::LaunchReason::PlacementRevoked)
            );
        }
        screen.revalidate_launches();
        assert!(gate.snapshot().revoked.is_some());
        assert!(!gate.claim());
    }
}

pub(super) fn notification_source() -> yinz_types::agent::claude_notifications::Source {
    yinz_types::agent::claude_notifications::Source {
        pid: 123,
        started: 456,
    }
}

pub(super) fn sourced_stop(prompt: &str, text: &str) -> AgentHook {
    with_fields(
        &(claude_stop(prompt, text, false)),
        json!({
            "_yinz_claude_notifications": yinz_types::agent::claude_notifications::Evidence {
            source: Some(notification_source()),
            ..Default::default()
        },
        }),
    )
}

pub(super) fn lose_notification_observation(screen: &mut Screen, loss: &str) {
    match loss {
        "budget" => {
            screen.refresh_agent_controls_at(
                Instant::now() + Duration::from_millis(yinz_types::agent::control::MAX_TIMEOUT_MS),
            );
        },
        "capacity" => {
            report_kind(
                screen,
                "claude",
                native_background_launch("overflow", "overflow-tool", "Bash"),
            );
        },
        _ => {
            let mut failed = sourced_stop(
                if loss == "launch" { "prompt" } else { "notice" },
                "not an answer",
            );
            failed.claude_mut().turn_complete = (Some(false)).into();
            failed
                .claude_mut()
                .update_notifications(|evidence| evidence.unavailable = true);
            if loss == "source" {
                failed.envelope.prompt_id = None.into();
            }
            report_kind(screen, "claude", failed);
        },
    }
}

fn fill_notification_capacity(screen: &mut Screen) {
    // Fill before any wait is established. Only the final report should trigger
    // observation loss; earlier tool progress is ordinary native hook fallback.
    for i in 1..yinz_types::agent::claude_notifications::MAX_FACTS {
        report_kind(
            screen,
            "claude",
            native_background_launch(&format!("task-{i}"), &format!("tool-{i}"), "Bash"),
        );
    }
}

#[test]
fn unavailable_notification_observation_preserves_explicit_wait_until_native_release() {
    // R69-5: input ownership is independent of failed processing observation,
    // including the direct, attributed, source-wide, expiry and capacity paths.
    for loss in ["notice", "launch", "source", "budget", "capacity"] {
        for needs_person in [false, true] {
            let (mut screen, messages, _writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            report_kind(
                &mut screen,
                "claude",
                native_background_launch("bash", "tool", "Bash"),
            );
            if loss == "capacity" {
                fill_notification_capacity(&mut screen);
            }
            report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
            report_kind(
                &mut screen,
                "claude",
                task_notification("notice", &["bash"]),
            );
            report_kind(
                &mut screen,
                "claude",
                identified_notice("notice", "bash", "tool", "run"),
            );
            let waiting_hook = with_fields(
                &(claude_permission_prompt()),
                json!({
                    "prompt_id": "notice",
                    "tool_use_id": "permission-tool",
                }),
            );
            let HookOutcome::Reported(mut waiting) = hook_outcome("claude", &waiting_hook) else {
                panic!("expected wait")
            };
            // State reports can also carry an explicit wait on a worker. Preserve
            // the complete fact, not just person waits or permission revisions.
            waiting.wait_needs_a_person = needs_person;
            waiting.waiting_on = Some(if needs_person { "permission" } else { "worker" }.into());
            report_state(
                &mut screen,
                "claude",
                waiting_hook,
                AgentReportState::Set(waiting.clone()),
            );
            lose_notification_observation(&mut screen, loss);
            assert_eq!(screen.agent_status_for_test().agent, waiting, "{loss}");
            draft_frame(&mut screen, "claude", "", 0, Instant::now());
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            let response = replies(&messages, CLIENT);
            if needs_person {
                assert_eq!(response.len(), 1);
                assert_eq!(response[0].outcome, AgentOutcome::NeedsInput);
                assert_ne!(response[0].message.as_deref(), Some("LAUNCH"));
            } else {
                assert!(response.is_empty(), "a worker wait stays pending: {loss}");
            }
            // The same real native release still finds the notification owner.
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("PostToolUse")),
                    json!({
                        "prompt_id": "notice",
                        "tool_use_id": "permission-tool",
                    }),
                ),
            );
            // Later normal use proves no failed processing latch was retained.
            report_kind(&mut screen, "claude", steering_ack("later"));
            report_kind(&mut screen, "claude", sourced_stop("later", "LATER"));
            screen.agent_control(wait(AgentState::Idle), ClientId::new(3));
            assert_eq!(
                replies(&messages, ClientId::new(3))[0].message.as_deref(),
                Some("LATER")
            );
        }
    }
}

#[test]
fn unavailable_notification_observation_preserves_worker_tool_wait_ownership() {
    for loss in ["notice", "launch", "source", "budget", "capacity"] {
        let (mut screen, _held, _writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        if loss == "capacity" {
            fill_notification_capacity(&mut screen);
        }
        report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
        report_kind(
            &mut screen,
            "claude",
            task_notification("notice", &["bash"]),
        );
        report_kind(
            &mut screen,
            "claude",
            identified_notice("notice", "bash", "tool", "run"),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PreToolUse", "worker", Some("question")),
        );
        lose_notification_observation(&mut screen, loss);
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        assert!(screen.agent_status_for_test().agent.wait_needs_a_person);
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PostToolUse", "worker", Some("unrelated")),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(
            &mut screen,
            "claude",
            claude_worker_input("PostToolUse", "worker", Some("question")),
        );
        report_kind(&mut screen, "claude", steering_ack("later"));
        report_kind(&mut screen, "claude", sourced_stop("later", "LATER"));
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

#[test]
fn unavailable_identified_notification_releases_only_its_processing_lifetime() {
    // R69-3: registry-only turn_over ends the observer without proving an answer.
    // With independent work still running, the idle waiter cannot publish the
    // intermediate answer. Check what a warp carries at each such boundary.
    for (concurrent, handoff_after) in [
        (false, None),
        (true, None),
        (true, Some("LAUNCH")),
        (true, Some("REAL_ANSWER")),
        (true, Some("LATER")),
    ] {
        'case: for budget in [false, true] {
            let (mut screen, mut messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            report_kind(
                &mut screen,
                "claude",
                native_background_launch("bash", "tool", "Bash"),
            );
            report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
            let original = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(original.outcome, AgentOutcome::Completed);
            assert_eq!(original.message.as_deref(), Some("LAUNCH"));
            let remaining = Duration::from_secs(10);
            if budget {
                // Age the first launch on the source. A second launch on the destination
                // then has a full lease when the first expires.
                let lease = Duration::from_millis(yinz_types::agent::control::MAX_TIMEOUT_MS);
                screen.refresh_agent_controls_at(Instant::now() + (lease - remaining));
                let (mut destination, destination_messages, _held) = setup("claude");
                agent_tracking_handoff::transfer_into(&mut screen, &mut destination);
                screen = destination;
                messages = destination_messages;
            }
            if concurrent {
                report_kind(
                    &mut screen,
                    "claude",
                    native_background_launch("agent", "agent-tool", "Agent"),
                );
            }
            report_kind(
                &mut screen,
                "claude",
                task_notification("notice", &["bash"]),
            );
            let accepted = identified_notice("notice", "bash", "tool", "run");
            if budget || concurrent {
                report_kind(&mut screen, "claude", accepted.clone());
            }
            // The standalone failure also carries the first structural join in its Stop.
            draft_frame(&mut screen, "claude", "", 0, Instant::now());
            let wait_at = Instant::now();
            screen.agent_control_at(
                wait(AgentState::Idle),
                crate::screen::agent_control::Reply::Client(CLIENT),
                wait_at,
            );
            if budget {
                screen.refresh_agent_controls_at(wait_at + remaining);
            } else {
                if !concurrent {
                    // A prior observer could report no answer without scoped loss.
                    // The second observer's same false confirmation is deduplicated,
                    // but its new unavailable evidence must still publish cleanup.
                    let mut unknown = sourced_stop("notice", "");
                    unknown.claude_mut().turn_complete = (Some(false)).into();
                    report_kind(&mut screen, "claude", unknown);
                    assert!(screen.agent_status_for_test().background);
                }
                let mut failed = sourced_stop("notice", "not a confirmed answer");
                failed.claude_mut().turn_complete = (Some(false)).into();
                failed.claude_mut().set_notifications(
                    accepted
                        .claude()
                        .and_then(|claude| claude.notification_evidence())
                        .cloned(),
                );
                failed
                    .claude_mut()
                    .update_notifications(|evidence| evidence.unavailable = true);
                report_kind(&mut screen, "claude", failed);
            }
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                if concurrent {
                    AgentState::Busy
                } else {
                    AgentState::Idle
                }
            );
            assert_eq!(screen.agent_status_for_test().background, concurrent);
            let mut late = sourced_stop("notice", "REAL_ANSWER");
            late.claude_mut().set_notifications(
                accepted
                    .claude()
                    .and_then(|claude| claude.notification_evidence())
                    .cloned(),
            );
            for (reports, expected) in [
                (vec![], "LAUNCH"),
                (vec![late.clone()], "REAL_ANSWER"),
                (
                    vec![steering_ack("later"), sourced_stop("later", "LATER"), late],
                    "LATER",
                ),
            ] {
                for event in reports {
                    report_kind(&mut screen, "claude", event);
                    assert_eq!(screen.agent_status_for_test().background, concurrent);
                }
                if concurrent {
                    assert!(replies(&messages, CLIENT).is_empty());
                    if handoff_after == Some(expected) {
                        let transfer = screen.capture_agent_tracking(PANE).unwrap();
                        assert_eq!(
                            transfer.lifecycle.unwrap().last_message.as_deref(),
                            Some(expected)
                        );
                        assert_eq!(
                            replies(&messages, CLIENT)[0].outcome,
                            AgentOutcome::TargetChanged
                        );
                        continue 'case;
                    }
                } else if expected == "LAUNCH" {
                    let responses = replies(&messages, CLIENT);
                    assert_eq!(responses.len(), 1);
                    assert_eq!(responses[0].outcome, AgentOutcome::Ok);
                    assert_eq!(responses[0].message.as_deref(), Some(expected));
                } else {
                    assert_eq!(idle_message(&mut screen).as_deref(), Some(expected));
                }
            }
            if concurrent {
                report_kind(
                    &mut screen,
                    "claude",
                    task_notification("other", &["agent"]),
                );
                let mut answer = sourced_stop("other", "FINAL_OTHER");
                answer.claude_mut().set_notifications(
                    identified_notice("other", "agent", "agent-tool", "other-run")
                        .claude()
                        .and_then(|claude| claude.notification_evidence())
                        .cloned(),
                );
                report_kind(&mut screen, "claude", answer);
                let responses = replies(&messages, CLIENT);
                assert_eq!(responses.len(), 1);
                assert_eq!(responses[0].outcome, AgentOutcome::Ok);
                assert_eq!(responses[0].message.as_deref(), Some("FINAL_OTHER"));
            }
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
        }
    }
}

#[test]
fn ordinary_answer_history_cannot_disable_later_notification_tracking() {
    // R69-4: neither an empty adapter nor one with independent work may accumulate
    // an unbounded dependency on unrelated foreground answers.
    for concurrent in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        if concurrent {
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            report_kind(
                &mut screen,
                "claude",
                native_background_launch("independent", "independent-tool", "Agent"),
            );
            report_kind(&mut screen, "claude", sourced_stop("prompt", "ORIGINAL"));
        }
        for i in 0..80 {
            let id = format!("ordinary-{i}");
            report_kind(&mut screen, "claude", steering_ack(&id));
            report_kind(&mut screen, "claude", sourced_stop(&id, "ordinary"));
            assert_eq!(screen.agent_status_for_test().background, concurrent);
        }
        // The real submission result remains independent of aggregate idle.
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        let mut submit = hook("UserPromptSubmit");
        submit.envelope.prompt_id = (Some("new-launch".into())).into();
        report_kind(&mut screen, "claude", submit);
        let mut launch = native_background_launch("new-task", "new-tool", "Bash");
        launch.envelope.prompt_id = (Some("new-launch".into())).into();
        launch
            .claude_mut()
            .update_notifications(|evidence| evidence.launches[0].prompt = "new-launch".into());
        report_kind(&mut screen, "claude", launch);
        report_kind(
            &mut screen,
            "claude",
            sourced_stop("new-launch", "LAUNCH_NEW"),
        );
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
            Some("LAUNCH_NEW")
        );
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(replies(&messages, CLIENT).is_empty());
        // Answer-before-acceptance remains a dependency through another >64 answers.
        report_kind(
            &mut screen,
            "claude",
            task_notification("notice", &["new-task"]),
        );
        report_kind(&mut screen, "claude", sourced_stop("notice", "NEW_ANSWER"));
        for i in 80..160 {
            let id = format!("ordinary-{i}");
            report_kind(&mut screen, "claude", steering_ack(&id));
            report_kind(&mut screen, "claude", sourced_stop(&id, "newer ordinary"));
            assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
        }
        report_kind(
            &mut screen,
            "claude",
            identified_notice("notice", "new-task", "new-tool", "new-run"),
        );
        if concurrent {
            assert!(replies(&messages, CLIENT).is_empty());
            report_kind(
                &mut screen,
                "claude",
                task_notification("other", &["independent"]),
            );
            report_kind(
                &mut screen,
                "claude",
                identified_notice(
                    "other",
                    "independent",
                    "independent-tool",
                    "independent-run",
                ),
            );
            report_kind(&mut screen, "claude", sourced_stop("other", "FINAL"));
        }
        let expected = if concurrent {
            "FINAL"
        } else {
            "newer ordinary"
        };
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
            Some(expected)
        );
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn unrelated_answer_pruning_preserves_reordered_cancellation_and_run_guards() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        native_background_launch("bash", "tool", "Bash"),
    );
    report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
    for i in 0..80 {
        let id = format!("unrelated-{i}");
        report_kind(&mut screen, "claude", steering_ack(&id));
        report_kind(&mut screen, "claude", sourced_stop(&id, "ordinary"));
    }
    report_kind(&mut screen, "claude", steering_ack("cancel"));
    report_kind(&mut screen, "claude", sourced_stop("cancel", "CANCELLED"));
    assert!(screen.agent_status_for_test().background);
    // A reordered positive cancellation joins the retained confirmed answer.
    let (mut cancel, _) = yinz_agent_runtime::hooks::parse_hook_event(
        "claude",
        serde_json::json!({
            "hook_event_name":"PostToolUse","session_id":"conversation","prompt_id":"cancel",
            "tool_use_id":"cancel-tool","tool_name":"TaskStop","tool_input":{"task_id":"bash"},
            "tool_response":{"task_id":"bash","task_type":"local_bash","command":"private"}
        })
        .to_string(),
    )
    .unwrap();
    cancel
        .claude_mut()
        .update_notifications(|evidence| evidence.source = Some(notification_source()));
    report_kind(&mut screen, "claude", cancel.clone());
    assert!(!screen.agent_status_for_test().background);
    report_kind(&mut screen, "claude", steering_ack("new"));
    let mut launch = native_background_launch("bash", "new-tool", "Bash");
    launch.envelope.prompt_id = (Some("new".into())).into();
    launch
        .claude_mut()
        .update_notifications(|evidence| evidence.launches[0].prompt = "new".into());
    report_kind(&mut screen, "claude", launch);
    report_kind(&mut screen, "claude", sourced_stop("new", "NEW_LAUNCH"));
    report_kind(&mut screen, "claude", cancel);
    assert!(
        screen.agent_status_for_test().background,
        "old cancellation cannot bind reused task"
    );
    report_kind(
        &mut screen,
        "claude",
        task_notification("notice", &["bash"]),
    );
    let mut answer = sourced_stop("notice", "FINAL");
    answer.claude_mut().set_notifications(
        identified_notice("notice", "bash", "new-tool", "new-run")
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .cloned(),
    );
    report_kind(&mut screen, "claude", answer);
    assert!(!screen.agent_status_for_test().background);
}

#[test]
fn identified_capacity_loss_does_not_orphan_an_accepted_notification() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    for i in 0..yinz_types::agent::claude_notifications::MAX_FACTS {
        report_kind(
            &mut screen,
            "claude",
            native_background_launch(&format!("task-{i}"), &format!("tool-{i}"), "Bash"),
        );
    }
    report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
    report_kind(
        &mut screen,
        "claude",
        task_notification("notice", &["task-0"]),
    );
    report_kind(
        &mut screen,
        "claude",
        identified_notice("notice", "task-0", "tool-0", "run"),
    );
    report_kind(
        &mut screen,
        "claude",
        native_background_launch("overflow", "overflow-tool", "Bash"),
    );
    // Fresh tool progress retains the hook fallback until a later confirmed turn.
    assert!(!screen.agent_status_for_test().background);
    report_kind(&mut screen, "claude", steering_ack("later"));
    report_kind(&mut screen, "claude", sourced_stop("later", "LATER"));
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    // After adapter capacity loss, ordinary accepted-turn tracking still supplies
    // the hook fallback. A future notice is not itself a new observation failure.
    report_kind(
        &mut screen,
        "claude",
        task_notification("future", &["future-task"]),
    );
    report_kind(
        &mut screen,
        "claude",
        identified_notice("future", "future-task", "future-tool", "future-run"),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    let mut failed = sourced_stop("future", "not an answer");
    failed.claude_mut().turn_complete = (Some(false)).into();
    failed
        .claude_mut()
        .update_notifications(|evidence| evidence.unavailable = true);
    report_kind(&mut screen, "claude", failed);
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
}

pub(super) fn native_background_launch(task: &str, tool: &str, kind: &str) -> AgentHook {
    let raw = serde_json::json!({"hook_event_name":"PostToolUse", "session_id":"conversation", "prompt_id":"prompt",
        "tool_name":kind,"tool_use_id":tool,"tool_response":if kind == "Bash" {
            serde_json::json!({"backgroundTaskId":task})
        } else { serde_json::json!({"isAsync":true,"status":"async_launched","agentId":task}) }});
    let (mut event, _) =
        yinz_agent_runtime::hooks::parse_hook_event("claude", raw.to_string()).unwrap();
    event
        .claude_mut()
        .update_notifications(|evidence| evidence.source = Some(notification_source()));
    event
}

pub(super) fn identified_notice(prompt: &str, task: &str, tool: &str, run: &str) -> AgentHook {
    use yinz_types::agent::claude_notifications::{Evidence, Notice};
    flat_hook(json!({
        "hook_event_name": "NotificationAccepted",
        "session_id": "conversation",
        "prompt_id": prompt,
        "_yinz_claude_notifications": Evidence {
        source: Some(notification_source()),
        notice: Some(Notice {
            task: task.into(),
            tool: tool.into(),
            run: run.into(),
            prompt: prompt.into(),
            row: format!("row-{prompt}"),
            queued: false,
        }),
        ..Default::default()
    },
    }))
}

#[test]
fn identified_launches_survive_every_sampled_idle_until_their_correlated_answers() {
    for answer_before_acceptance in [false, true] {
        for working in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", hook("SessionStart"));
            screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
            finish_paste(&writes);
            report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
            for (task, tool, kind) in [
                ("bash", "bash-tool", "Bash"),
                ("agent", "agent-tool", "Agent"),
            ] {
                report_kind(
                    &mut screen,
                    "claude",
                    native_background_launch(task, tool, kind),
                );
            }
            report_kind(
                &mut screen,
                "claude",
                claude_stop("prompt", "LAUNCH_MIX", working),
            );
            let launched = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(launched.message.as_deref(), Some("LAUNCH_MIX"));
            assert_eq!(launched.outcome, AgentOutcome::Completed);
            draft_frame(&mut screen, "claude", "", 0, Instant::now());
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            for (prompt, task, tool, run, text) in [
                ("first", "bash", "bash-tool", "run1", "FIRST"),
                ("second", "agent", "agent-tool", "run2", "FINAL_MIX"),
            ] {
                // A registry clear before acceptance and arbitrary journal delay provide no disposition.
                report_kind(&mut screen, "claude", background_idle("prompt"));
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
                assert!(screen.agent_status_for_test().background);
                assert!(replies(&messages, CLIENT).is_empty());
                report_kind(&mut screen, "claude", task_notification(prompt, &[task]));
                let notice = identified_notice(prompt, task, tool, run);
                let mut stop = claude_stop(prompt, text, false);
                // Observer failure/early-interruption cannot fabricate a successful answer.
                if !answer_before_acceptance {
                    report_kind(&mut screen, "claude", notice.clone());
                }
                stop.claude_mut().set_notifications(Some(
                    yinz_types::agent::claude_notifications::Evidence {
                        source: Some(notification_source()),
                        ..Default::default()
                    },
                ));
                report_kind(&mut screen, "claude", stop);
                if answer_before_acceptance {
                    report_kind(&mut screen, "claude", notice);
                }
                if prompt == "first" {
                    assert!(replies(&messages, CLIENT).is_empty());
                }
            }
            let done = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(done.message.as_deref(), Some("FINAL_MIX"));
            assert_eq!(done.agents[0].agent.state, AgentState::Idle);
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
                Some("FINAL_MIX")
            );
            // Duplicate run and acquisition cannot reopen settled work.
            report_kind(
                &mut screen,
                "claude",
                identified_notice("first", "bash", "bash-tool", "run1"),
            );
            report_kind(
                &mut screen,
                "claude",
                native_background_launch("bash", "bash-tool", "Bash"),
            );
            assert!(!screen.agent_status_for_test().background);
        }
    }
}

#[test]
fn exact_local_cancellation_waits_for_cancelling_answer_and_budget_loss_is_not_settlement() {
    for cancel in [true, false] {
        let (mut screen, messages, _writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_stop("prompt", "LAUNCH", false),
        );
        draft_frame(&mut screen, "claude", "", 0, Instant::now());
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        if cancel {
            let mut submit = hook("UserPromptSubmit");
            submit.envelope.prompt_id = (Some("cancel".into())).into();
            report_kind(&mut screen, "claude", submit);
            let raw = serde_json::json!({"hook_event_name":"PostToolUse","session_id":"conversation","prompt_id":"cancel",
                "tool_use_id":"cancel-tool","tool_name":"TaskStop","tool_input":{"task_id":"bash"},
                "tool_response":{"task_id":"bash","task_type":"local_bash","command":"private"}});
            let (mut post, _) =
                yinz_agent_runtime::hooks::parse_hook_event("claude", raw.to_string()).unwrap();
            post.claude_mut()
                .update_notifications(|evidence| evidence.source = Some(notification_source()));
            report_kind(&mut screen, "claude", post);
            assert!(replies(&messages, CLIENT).is_empty());
            let mut stop = claude_stop("cancel", "CANCELLED", false);
            stop.claude_mut().set_notifications(Some(
                yinz_types::agent::claude_notifications::Evidence {
                    source: Some(notification_source()),
                    ..Default::default()
                },
            ));
            report_kind(&mut screen, "claude", stop);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
                Some("CANCELLED")
            );
        } else {
            screen.refresh_agent_controls_at(
                Instant::now() + Duration::from_millis(yinz_types::agent::control::MAX_TIMEOUT_MS),
            );
            assert!(!screen.agent_status_for_test().background);
        }
    }
}

#[test]
fn unrelated_scope_old_runs_and_reused_tasks_cannot_settle_new_launches() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        native_background_launch("bash", "tool", "Bash"),
    );
    report_kind(
        &mut screen,
        "claude",
        claude_stop("prompt", "LAUNCH", false),
    );
    for mutate in ["worker", "archive", "foreign", "old-process", "wrong-tool"] {
        let mut notice = identified_notice("notice", "bash", "tool", "run");
        match mutate {
            "worker" => notice.envelope.agent_id = (Some("worker".into())).into(),
            "archive" => notice.envelope.archive_only = Some(true),
            "foreign" => notice.envelope.session_id = Some("foreign".into()),
            "old-process" => notice
                .claude_mut()
                .update_notifications(|evidence| evidence.source.as_mut().unwrap().started -= 1),
            _ => notice.claude_mut().update_notifications(|evidence| {
                evidence.notice.as_mut().unwrap().tool = "wrong-tool".into()
            }),
        }
        report_kind(&mut screen, "claude", notice);
        assert!(screen.agent_status_for_test().background);
    }
    // A journal delay longer than the historical debounce still has no clearing transition.
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(30));
    assert!(screen.agent_status_for_test().background);
    report_kind(
        &mut screen,
        "claude",
        task_notification("notice", &["bash"]),
    );
    let accepted = identified_notice("notice", "bash", "tool", "actual-run");
    report_kind(&mut screen, "claude", accepted.clone());
    let mut stop = claude_stop("notice", "FINAL", false);
    stop.claude_mut().set_notifications(
        accepted
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .cloned(),
    );
    report_kind(&mut screen, "claude", stop);
    assert!(!screen.agent_status_for_test().background);
    // Reusing a task with a different positively acquired tool is a separate obligation.
    let mut submit = hook("UserPromptSubmit");
    submit.envelope.prompt_id = (Some("new".into())).into();
    report_kind(&mut screen, "claude", submit);
    let mut launch = native_background_launch("bash", "new-tool", "Bash");
    launch.envelope.prompt_id = (Some("new".into())).into();
    launch
        .claude_mut()
        .update_notifications(|evidence| evidence.launches[0].prompt = "new".into());
    report_kind(&mut screen, "claude", launch);
    report_kind(
        &mut screen,
        "claude",
        identified_notice("notice", "bash", "tool", "actual-run"),
    );
    assert!(screen.agent_status_for_test().background);
    assert_eq!(screen.agent_status_for_test().background_tasks, ["bash"]);
}

#[test]
fn unsupported_cancellation_degrades_only_unbound_observation_without_settling() {
    for bound in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            native_background_launch("agent", "tool", "Agent"),
        );
        report_kind(
            &mut screen,
            "claude",
            claude_stop("prompt", "LAUNCH", false),
        );
        if bound {
            report_kind(
                &mut screen,
                "claude",
                task_notification("notice", &["agent"]),
            );
            report_kind(
                &mut screen,
                "claude",
                identified_notice("notice", "agent", "tool", "run"),
            );
        }
        let (mut unsupported,_)=yinz_agent_runtime::hooks::parse_hook_event("claude",serde_json::json!({
            "hook_event_name":"PostToolUse","session_id":"conversation","prompt_id":"cancel","tool_use_id":"cancel-tool",
            "tool_name":"TaskStop","tool_input":{"task_id":"agent"},"tool_response":{"task_id":"agent","task_type":"local_agent","command":"private"}
        }).to_string()).unwrap();
        unsupported
            .claude_mut()
            .update_notifications(|evidence| evidence.source = Some(notification_source()));
        report_kind(&mut screen, "claude", unsupported);
        assert_eq!(screen.agent_status_for_test().background, bound);
    }
}

pub(super) fn with_notification_source(
    mut event: AgentHook,
    source: yinz_types::agent::claude_notifications::Source,
) -> AgentHook {
    event
        .claude_mut()
        .update_notifications(|evidence| evidence.source = Some(source));
    event
}

pub(super) fn replacement_source() -> yinz_types::agent::claude_notifications::Source {
    yinz_types::agent::claude_notifications::Source {
        pid: 124,
        started: 457,
    }
}

pub(super) fn provider_resume(
    source: yinz_types::agent::claude_notifications::Source,
) -> AgentHook {
    let (event, _) = yinz_agent_runtime::hooks::parse_hook_event(
        "claude",
        serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": "conversation", "source": "resume"
        })
        .to_string(),
    )
    .unwrap();
    with_notification_source(event, source)
}

#[test]
fn claude_provider_resume_retires_old_observation_and_preserves_completed_submission() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("original", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        native_background_launch("bash", "tool", "Bash"),
    );
    report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
        Some("LAUNCH")
    );
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());

    report_kind(&mut screen, "claude", provider_resume(replacement_source()));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    assert!(!screen.agent_status_for_test().background);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(steering_ack("replacement"), replacement_source()),
    );
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(
            claude_stop("replacement", "NEW", false),
            replacement_source(),
        ),
    );
    let done = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Ok);
    assert_eq!(done.message.as_deref(), Some("NEW"));
    assert_eq!(done.agents[0].agent.state, AgentState::Idle);
    assert!(screen.agent_status_for_test().ready);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().message.as_deref(),
        Some("NEW")
    );
    recover_after_quiet(&mut screen, recover());
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    screen.agent_control(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: None,
            submission_id: "original".into(),
            timeout_ms: 30_000,
        },
        CLIENT,
    );
    let original_result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(original_result.outcome, AgentOutcome::Completed);
    assert_eq!(original_result.message.as_deref(), Some("LAUNCH"));
}

#[test]
fn claude_provider_source_adoption_rejects_unrelated_callbacks_and_old_replay() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    report_kind(
        &mut screen,
        "claude",
        native_background_launch("bash", "tool", "Bash"),
    );
    report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
    for event in [
        sourced_stop("prompt", "UNRELATED"),
        identified_notice("notice", "bash", "tool", "run"),
        task_notification("notice", &["bash"]),
        background_idle("prompt"),
        hook("SessionEnd"),
        with_fields(
            &(hook("SessionStart")),
            json!({
                "source": "compact",
            }),
        ),
        with_fields(
            &(provider_resume(replacement_source())),
            json!({
                "archive_only": true,
            }),
        ),
        with_fields(
            &(provider_resume(replacement_source())),
            json!({
                "agent_id": "worker",
            }),
        ),
    ] {
        report_kind(
            &mut screen,
            "claude",
            with_notification_source(event, replacement_source()),
        );
        assert!(screen.agent_status_for_test().background);
    }
    report_kind(&mut screen, "claude", provider_resume(replacement_source()));
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(steering_ack("new"), replacement_source()),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(claude_stop("new", "NEW", false), replacement_source()),
    );
    for event in [
        provider_resume(notification_source()),
        native_background_launch("bash", "tool", "Bash"),
        task_notification("notice", &["bash"]),
        identified_notice("notice", "bash", "tool", "run"),
        sourced_stop("new", "OLD"),
        hook("SessionEnd"),
    ] {
        report_kind(
            &mut screen,
            "claude",
            with_notification_source(event, notification_source()),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
    // The replacement can reuse a task/tool/run from the retired incarnation.
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(steering_ack("prompt"), replacement_source()),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(
            native_background_launch("bash", "tool", "Bash"),
            replacement_source(),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(sourced_stop("prompt", "NEW_LAUNCH"), replacement_source()),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(task_notification("notice", &["bash"]), replacement_source()),
    );
    let notice = with_notification_source(
        identified_notice("notice", "bash", "tool", "run"),
        replacement_source(),
    );
    report_kind(&mut screen, "claude", notice.clone());
    // Even an old-source answer naming the current prompt cannot settle it.
    report_kind(&mut screen, "claude", sourced_stop("notice", "OLD"));
    assert!(screen.agent_status_for_test().background);
    let mut answer =
        with_notification_source(sourced_stop("notice", "FINAL_NEW"), replacement_source());
    answer.claude_mut().set_notifications(
        notice
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .cloned(),
    );
    report_kind(&mut screen, "claude", answer);
    assert!(!screen.agent_status_for_test().background);
}

#[test]
fn claude_same_source_resume_preserves_available_work_and_native_waits() {
    for worker in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
        report_kind(
            &mut screen,
            "claude",
            task_notification("notice", &["bash"]),
        );
        report_kind(
            &mut screen,
            "claude",
            identified_notice("notice", "bash", "tool", "run"),
        );
        let waiting = if worker {
            claude_worker_input("PreToolUse", "worker", Some("question"))
        } else {
            with_fields(
                &(claude_permission_prompt()),
                json!({
                    "prompt_id": "notice",
                }),
            )
        };
        report_kind(
            &mut screen,
            "claude",
            with_notification_source(waiting, notification_source()),
        );
        report_kind(
            &mut screen,
            "claude",
            provider_resume(notification_source()),
        );
        assert!(screen.agent_status_for_test().background);
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(&mut screen, "claude", provider_resume(replacement_source()));
        assert!(!screen.agent_status_for_test().background);
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

#[test]
fn claude_provider_replacement_cannot_complete_an_unresolved_submission() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(
        &mut screen,
        "claude",
        provider_resume(notification_source()),
    );
    screen.agent_control_with_clear(identified_prompt("pending", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(hook("UserPromptSubmit"), notification_source()),
    );
    report_kind(&mut screen, "claude", provider_resume(replacement_source()));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    screen.agent_control(wait_submission("pending"), CLIENT);
    let result = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(result.outcome, AgentOutcome::TargetChanged);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(steering_ack("new"), replacement_source()),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(claude_stop("new", "NEW", false), replacement_source()),
    );
    screen.agent_control(wait_submission("pending"), CLIENT);
    let replay = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(replay.outcome, result.outcome);
    assert_eq!(replay.acknowledged, result.acknowledged);
    // A newer local positive launch retains the previously supported replacement route.
    let third = yinz_types::agent::claude_notifications::Source {
        pid: 125,
        started: 458,
    };
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(
            native_background_launch("next", "next-tool", "Bash"),
            third.clone(),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(sourced_stop("prompt", "NEXT"), third),
    );
    assert!(screen.agent_status_for_test().background);
}

#[test]
fn claude_provider_adoption_requires_live_local_native_authority() {
    for invalid in [
        "older",
        "same-start",
        "unavailable",
        "compact",
        "confirmation",
        "remote",
        "held",
        "foreign",
    ] {
        let target = if invalid == "remote" {
            PaneTarget::ssh("test-host").unwrap()
        } else {
            PaneTarget::Local
        };
        let (mut screen, _held1, _held2) = setup_on_target("claude", target);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut screen,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(&mut screen, "claude", sourced_stop("prompt", "LAUNCH"));
        let mut start = provider_resume(replacement_source());
        match invalid {
            "older" => start
                .claude_mut()
                .update_notifications(|evidence| evidence.source.as_mut().unwrap().started = 455),
            "same-start" => start
                .claude_mut()
                .update_notifications(|evidence| evidence.source.as_mut().unwrap().started = 456),
            "unavailable" => start
                .claude_mut()
                .update_notifications(|evidence| evidence.unavailable = true),
            "compact" => start.envelope.source = (Some("compact".into())).into(),
            "confirmation" => start.claude_mut().turn_complete = (Some(true)).into(),
            "held" => screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .hold(Some(0), true, RunCommand::default()),
            "foreign" => {
                // A foreign detached notice cannot claim this lifecycle.
                start = identified_notice("notice", "bash", "tool", "run");
                start.envelope.session_id = Some("foreign".into());
                start = with_notification_source(start, replacement_source());
            },
            _ => {},
        }
        report_kind(&mut screen, "claude", start);
        assert!(screen.agent_status_for_test().background, "{invalid}");
    }
}

#[test]
fn claude_same_source_resume_does_not_answer_the_current_parent_turn_or_permission() {
    for permission in [false, true] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(
            &mut screen,
            "claude",
            provider_resume(notification_source()),
        );
        report_kind(
            &mut screen,
            "claude",
            with_notification_source(hook("UserPromptSubmit"), notification_source()),
        );
        if permission {
            report_kind(
                &mut screen,
                "claude",
                with_notification_source(claude_permission_prompt(), notification_source()),
            );
        }
        let before = screen.agent_status_for_test().agent;
        report_kind(
            &mut screen,
            "claude",
            provider_resume(notification_source()),
        );
        assert_eq!(screen.agent_status_for_test().agent, before);
        report_kind(&mut screen, "claude", provider_resume(replacement_source()));
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
    }
}

pub(super) fn permission_sample(
    status: yinz_types::agent::claude_permissions::Status,
    updated_ms: u64,
) -> AgentHook {
    with_notification_source(
        flat_hook(json!({
            "hook_event_name": yinz_types::agent::claude_permissions::EVENT,
            "session_id": "conversation",
            "_yinz_claude_permission": yinz_types::agent::claude_permissions::Sample {
            source: notification_source(),
            updated_ms,
            observed_ms: updated_ms,
            status,
        },
        })),
        notification_source(),
    )
}

pub(super) fn permission_setup() -> Screen {
    let (mut screen, _messages, writes) = setup("claude");
    // The screen outlives this function and still writes the keys a test sends to the pane.
    keep_draining(writes);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(hook("SessionStart"), notification_source()),
    );
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(hook("UserPromptSubmit"), notification_source()),
    );
    screen
}

#[test]
fn a_run_binding_and_its_removal_travel_with_the_parent_across_handoffs() {
    let mut screen = permission_setup();
    for binding in [Some("first"), Some("replacement"), None] {
        assert!(process_instruction(
            &mut screen,
            &mut EventLoopState::default(),
            ScreenInstruction::SetPaneAgentRun(PANE, binding.map(str::to_owned), None),
        )
        .unwrap()
        .is_continue());
        let handoff = screen.capture_agent_tracking(PANE).unwrap();
        assert_eq!(handoff.agent.run_id.as_deref(), binding);
        let parent = handoff.lifecycle.unwrap().claude.parent.unwrap();
        assert_eq!(parent.run_id.as_deref(), binding);
    }
}

#[test]
fn claude_permission_overlay_keeps_the_bound_run_id() {
    use yinz_types::agent::claude_permissions::Status;
    for status in [Status::Inactive, Status::Active] {
        let mut screen = permission_setup();
        // The parent snapshot was captured from hook reports, which never carry a run id.
        let mut bound = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        bound.run_id = Some("claude:conversation".into());
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .set_pane_agent(PANE, Some(bound));
        report_kind(&mut screen, "claude", permission_sample(status, 500_000));
        // Any later Claude hook reconciles the parent through the permission overlay.
        report_kind(&mut screen, "claude", hook("PostToolUse"));
        report_kind(&mut screen, "claude", hook("Stop"));
        assert_eq!(
            screen
                .get_pane_info(PANE)
                .unwrap()
                .process
                .agent
                .unwrap()
                .run_id
                .as_deref(),
            Some("claude:conversation"),
            "{status:?}"
        );
    }
}

#[test]
fn claude_permission_registry_overlays_parent_and_normalizes_late_reminders() {
    use yinz_types::agent::claude_permissions::Status;
    let mut screen = permission_setup();
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Waiting);
    assert!(status.agent.wait_needs_a_person);
    assert_eq!(
        status.agent.waiting_on.as_deref(),
        Some("approve Claude permission request")
    );
    // Neither progress nor Enter is proof that the session-wide dialog was answered.
    report_kind(&mut screen, "claude", hook("PostToolUse"));
    permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), true);
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Inactive, 500_001),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    let (to_plugin, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    for sample in [
        permission_sample(Status::Active, 500_000),
        permission_sample(Status::Active, 500_001),
        permission_sample(Status::Inactive, 500_002),
    ] {
        let reminder = with_fields(
            &sample,
            json!({
                "hook_event_name": "Notification",
                "notification_type": "permission_prompt",
                "message": "late prompt",
            }),
        );
        report_kind(&mut screen, "claude", reminder);
        assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    }
    assert!(plugins.try_iter().all(|(instruction, _)| {
        let PluginInstruction::Update(updates) = instruction else { return true };
        updates.into_iter().all(|(_,_,event)| !matches!(event, Event::AgentEvent(event) if event.state == Some(AgentState::Waiting)))
    }));
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_003),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
}

#[test]
fn claude_permission_registry_loss_releases_only_overlay_and_fences_heartbeats() {
    use yinz_types::agent::claude_permissions::{Status, LEASE_MS};
    for independent in [false, true] {
        let mut screen = permission_setup();
        if independent {
            report_kind(
                &mut screen,
                "claude",
                with_fields(
                    &(hook("PreToolUse")),
                    json!({
                        "tool_name": "AskUserQuestion",
                    }),
                ),
            );
        }
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Active, 500_000),
        );
        // Model an accepted wait followed by a failed release report and no new native trigger.
        screen.refresh_agent_controls_at(Instant::now() + Duration::from_millis(LEASE_MS + 1));
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            if independent {
                AgentState::Waiting
            } else {
                AgentState::Busy
            }
        );
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Active, 500_000),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            if independent {
                AgentState::Waiting
            } else {
                AgentState::Busy
            }
        );
        if independent {
            assert_eq!(
                screen.agent_status_for_test().agent.waiting_on.as_deref(),
                Some("a question")
            );
        }
    }
}

#[test]
fn claude_permission_registry_worker_after_parent_completion_restores_aggregate() {
    use yinz_types::agent::claude_permissions::Status;
    for background in [false, true] {
        let mut screen = permission_setup();
        report_kind(
            &mut screen,
            "claude",
            claude_stop("prompt", "done", background),
        );
        let expected = if background {
            AgentState::Busy
        } else {
            AgentState::Idle
        };
        assert_eq!(screen.agent_status_for_test().agent.state, expected);
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Active, 500_000),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        // A worker's ordinary automatic evaluation must not hide the session-wide wait.
        report_kind(
            &mut screen,
            "claude",
            with_fields(
                &(claude_worker("PermissionRequest", "worker")),
                json!({
                    "tool_name": "Bash",
                }),
            ),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Inactive, 500_001),
        );
        assert_eq!(screen.agent_status_for_test().agent.state, expected);
    }
}

#[test]
fn claude_permission_registry_preserves_other_worker_and_notification_fallback_waits() {
    use yinz_types::agent::claude_permissions::Status;
    let mut screen = permission_setup();
    let worker = with_fields(
        &(claude_worker("PreToolUse", "worker")),
        json!({
            "tool_name": "AskUserQuestion",
            "tool_use_id": "question",
        }),
    );
    report_kind(&mut screen, "claude", worker);
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.waiting_on.as_deref(),
        Some("a question")
    );
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Inactive, 500_001),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_worker("PostToolUse", "worker")),
            json!({
                "tool_use_id": "question",
            }),
        ),
    );
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    // No usable registry sample retains the established native permission lifetime.
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("Notification")),
            json!({
                "notification_type": "permission_prompt",
                "message": "native permission",
            }),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Unavailable, 500_001),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    assert_eq!(
        screen.agent_status_for_test().agent.waiting_on.as_deref(),
        Some("native permission")
    );
}

#[test]
fn claude_permission_registry_preserves_native_enter_release_ownership() {
    use yinz_types::agent::claude_permissions::Status;
    for status in [Status::Unavailable, Status::Inactive, Status::Active] {
        for confirmed in [false, true] {
            for cli in [false, true] {
                let (mut screen, _held, writes) = setup("claude");
                for event in ["SessionStart", "UserPromptSubmit"] {
                    report_kind(
                        &mut screen,
                        "claude",
                        with_notification_source(hook(event), notification_source()),
                    );
                }
                if confirmed {
                    report_kind(&mut screen, "claude", claude_stop("prompt", "done", false));
                }
                // Old input cannot answer a newly established native fallback wait.
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                report_kind(&mut screen, "claude", claude_permission_prompt());
                let native = screen.agent_status_for_test().agent;
                for updated in [500_000, 500_001] {
                    report_kind(&mut screen, "claude", permission_sample(status, updated));
                    if status == Status::Active {
                        let reminder = with_fields(
                            &(permission_sample(status, updated)),
                            json!({
                                "hook_event_name": "Notification",
                                "notification_type": "permission_prompt",
                            }),
                        );
                        report_kind(&mut screen, "claude", reminder);
                    }
                    assert_eq!(screen.agent_status_for_test().agent, native);
                }
                let (sender, plugins) = channels::unbounded();
                screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
                screen.core.background_plugin_subscriptions.insert(
                    (PluginId::new(99), CLIENT),
                    HashSet::from([EventType::PaneUpdate]),
                );
                finish_paste(&writes);
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(finish_paste(&writes), b"\r");
                let expected = if confirmed {
                    AgentState::Idle
                } else {
                    AgentState::Busy
                };
                if status == Status::Active {
                    assert_eq!(
                        screen.agent_status_for_test().agent.state,
                        AgentState::Waiting
                    );
                    report_kind(
                        &mut screen,
                        "claude",
                        permission_sample(Status::Inactive, 500_002),
                    );
                }
                let released = screen.agent_status_for_test().agent;
                assert_eq!(released.state, expected);
                assert_eq!(released.waiting_on, None);
                assert_eq!(released.detail, None);
                assert!(!released.wait_needs_a_person);
                assert!(plugins.try_iter().any(|(instruction, _)| {
                    let PluginInstruction::Update(updates) = instruction else { return false };
                    updates.into_iter().any(|(_, _, event)| {
                        matches!(event, Event::PaneUpdate(manifest) if manifest.panes.values().flatten()
                            .any(|pane| pane.id == PANE && pane.process.agent.as_ref() == Some(&released)))
                    })
                }));
                // Presentation preservation must not retain ownership across replacement.
                report_kind(&mut screen, "claude", claude_permission_prompt());
                report_kind(&mut screen, "claude", provider_resume(replacement_source()));
                let replacement = screen.agent_status_for_test().agent;
                permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), false);
                assert_eq!(screen.agent_status_for_test().agent, replacement);
            }
        }
    }
}

#[test]
fn claude_permission_registry_native_enter_preserves_worker_question() {
    use yinz_types::agent::claude_permissions::Status;
    let mut screen = permission_setup();
    report_kind(&mut screen, "claude", claude_permission_prompt());
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(claude_worker("PreToolUse", "worker")),
            json!({
                "tool_name": "AskUserQuestion",
                "tool_use_id": "question",
            }),
        ),
    );
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Unavailable, 500_000),
    );
    permission_key(&mut screen, KeyWithModifier::new(BareKey::Enter), true);
    let agent = screen.agent_status_for_test().agent;
    assert_eq!(agent.state, AgentState::Waiting);
    assert_eq!(agent.waiting_on.as_deref(), Some("a question"));
    assert_eq!(
        agent.wait_reason,
        Some(yinz_types::agent::AgentWaitReason::Question)
    );
    assert!(agent.wait_needs_a_person);
}

#[test]
fn claude_permission_registry_rejects_unowned_sources_and_fences_cancel_and_transfer() {
    use yinz_types::agent::claude_permissions::Status;
    let mut screen = permission_setup();
    let mut foreign = permission_sample(Status::Active, 500_000);
    let mut sample = foreign
        .claude()
        .and_then(|claude| claude.permission_sample())
        .cloned()
        .unwrap();
    sample.source = replacement_source();
    foreign.claude_mut().set_permission(Some(sample));
    report_kind(&mut screen, "claude", foreign);
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    let mut screen = agent_tracking_handoff::transfer(&mut screen, "claude");
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(&mut screen, "claude", hook("Interrupt"));
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    assert_ne!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(&mut screen, "claude", provider_resume(replacement_source()));
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_001),
    );
    assert_ne!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
}

#[test]
fn claude_permission_registry_old_failure_cannot_answer_a_newer_dialog() {
    use yinz_types::agent::claude_permissions::Status;
    let mut screen = permission_setup();
    report_kind(&mut screen, "claude", steering_ack("newer"));
    report_kind(
        &mut screen,
        "claude",
        permission_sample(Status::Active, 500_000),
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("StopFailure")),
            json!({
                "prompt_id": "old",
            }),
        ),
    );
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("Interrupt")),
            json!({
                "prompt_id": "newer",
            }),
        ),
    );
    assert_ne!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
}

#[test]
fn claude_permission_registry_loss_recovers_from_fresh_read_without_a_rewrite() {
    use yinz_types::agent::claude_permissions::{Status, LEASE_MS};
    let mut screen = permission_setup();
    let sample = permission_sample(Status::Active, 500_000);
    report_kind(&mut screen, "claude", sample.clone());
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_millis(LEASE_MS + 1));
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    report_kind(&mut screen, "claude", sample.clone());
    assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Busy);
    let mut fresh = sample;
    let mut sample = fresh
        .claude()
        .and_then(|claude| claude.permission_sample())
        .cloned()
        .unwrap();
    sample.observed_ms += LEASE_MS + 10;
    fresh.claude_mut().set_permission(Some(sample));
    report_kind(&mut screen, "claude", fresh);
    assert_eq!(
        screen.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
}

// Keep the real queued-report path: it validates and normalizes the sample before
// the control timestamp and draft-clear activity checks see it.
fn permission_recovery_setup() -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(hook("SessionStart"), notification_source()),
    );
    screen.agent_control_with_clear(identified_prompt("abandoned", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(
        &mut screen,
        "claude",
        with_notification_source(hook("UserPromptSubmit"), notification_source()),
    );
    assert!(replies(&messages, CLIENT).is_empty());
    (screen, messages, writes)
}

fn permission_recovery_cancel(screen: &mut Screen, messages: &CapturedClientMessages, cli: bool) {
    if cli {
        send_esc(screen, messages);
    } else {
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .write_to_active_terminal(
                &Some(KeyWithModifier::new(BareKey::Esc)),
                b"\x1b".to_vec(),
                false,
                CLIENT,
                None,
            )
            .unwrap();
        screen.refresh_agent_controls();
    }
    screen.refresh_agent_controls();
    assert_eq!(
        replies(messages, CLIENT)[0].outcome,
        AgentOutcome::Interrupted
    );
}

fn assert_abandoned_permission_submission(screen: &mut Screen, messages: &CapturedClientMessages) {
    screen.agent_control(wait_submission("abandoned"), CLIENT);
    let response = replies(messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Interrupted);
    assert!(response.message.unwrap().contains("not verified"));
}

#[test]
fn claude_permission_registry_recovery_passive_reports_preserve_cancellation() {
    use yinz_types::agent::claude_permissions::Status;
    for (status, reordered) in [
        (Status::Inactive, false),
        (Status::Unavailable, false),
        (Status::Active, true),
    ] {
        for cli in [false, true] {
            let (mut screen, messages, writes) = permission_recovery_setup();
            if reordered {
                report_kind(
                    &mut screen,
                    "claude",
                    permission_sample(Status::Inactive, 500_002),
                );
            }
            permission_recovery_cancel(&mut screen, &messages, cli);
            finish_paste(&writes);
            let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
            let (sender, plugins) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            screen.core.background_plugin_subscriptions.insert(
                (PluginId::new(99), CLIENT),
                HashSet::from([EventType::PaneUpdate]),
            );
            report_kind(&mut screen, "claude", permission_sample(status, 500_001));
            assert_eq!(
                screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE),
                revision
            );
            let sample = if reordered {
                permission_sample(Status::Inactive, 500_002)
            } else {
                permission_sample(status, 500_001)
            }
            .claude()
            .and_then(|claude| claude.permission_sample())
            .cloned()
            .unwrap();
            assert!(plugins.try_iter().any(|(instruction, _)| {
                let PluginInstruction::Update(updates) = instruction else { return false };
                updates.into_iter().any(|(_, _, event)| {
                    matches!(event, Event::AgentEvent(event) if event.hook == "ClaudePermissionStatus"
                        && serde_json::from_str::<AgentHook>(&event.raw).unwrap().claude().and_then(|claude| claude.permission_sample()).unwrap() == &sample)
                })
            }), "accepted passive observations still reach plugin consumers");
            screen.agent_control(recover(), CLIENT);
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Rejected
            );
            screen.agent_control(interrupted_recover(), CLIENT);
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Rejected,
                "cancellation still needs the quiet interval"
            );
            recover_after_quiet(&mut screen, interrupted_recover());
            let recovered = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(recovered.outcome, AgentOutcome::Ok);
            assert!(recovered.agents[0].ready);
            assert_eq!(recovered.agents[0].agent.state, AgentState::Idle);
            let updates: Vec<_> = plugins
                .try_iter()
                .filter_map(|(instruction, _)| {
                    if let PluginInstruction::Update(updates) = instruction {
                        Some(updates)
                    } else {
                        None
                    }
                })
                .flatten()
                .map(|(_, _, event)| event)
                .collect();
            assert!(updates.iter().any(
                |event| matches!(event, Event::AgentEvent(event) if event.hook == "Interrupt")
            ));
            assert!(updates
                .iter()
                .any(|event| matches!(event, Event::PaneUpdate(manifest)
                if manifest.panes.values().flatten().any(|pane| pane.id == PANE
                    && pane.process.agent.as_ref().is_some_and(|agent| agent.state == AgentState::Idle)))));
            assert_abandoned_permission_submission(&mut screen, &messages);
            assert!(
                finish_paste(&writes).is_empty(),
                "recovery sends no extra key"
            );
        }
    }
}

#[test]
fn claude_permission_registry_recovery_clear_draft_survives_passive_reports() {
    use yinz_types::agent::claude_permissions::Status;
    for status in [Status::Inactive, Status::Unavailable] {
        for draft in ["", "old draft"] {
            let (mut screen, messages, writes) = permission_recovery_setup();
            permission_recovery_cancel(&mut screen, &messages, true);
            finish_paste(&writes);
            report_kind(&mut screen, "claude", permission_sample(status, 500_001));
            let now = Instant::now() + Duration::from_secs(4);
            draft_frame(&mut screen, "claude", draft, 3.min(draft.len()), now);
            let mut request = draft_request(&screen);
            screen.agent_control_at(
                request.clone(),
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Rejected
            );
            if let AgentRequest::ClearDraft { interrupted, .. } = &mut request {
                *interrupted = true;
            }
            screen.agent_control_at(
                request,
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            assert!(
                replies(&messages, CLIENT).is_empty(),
                "clearing starts after cancellation and quiet"
            );
            assert!(screen.clearing_draft(PANE));
            let bytes = finish_paste(&writes);
            // Deliver during the operation as well: its captured report timestamp
            // must still match through marker verification and stable-empty proof.
            report_kind(&mut screen, "claude", permission_sample(status, 500_002));
            if draft.is_empty() {
                assert!(bytes.is_empty());
            } else {
                let marker = std::str::from_utf8(&bytes)
                    .unwrap()
                    .strip_prefix("\x1b[200~")
                    .unwrap()
                    .strip_suffix("\x1b[201~")
                    .unwrap();
                draft_frame(
                    &mut screen,
                    "claude",
                    &format!("old{marker} draft"),
                    3 + marker.len(),
                    now + Duration::from_millis(1),
                );
                screen.refresh_agent_controls_at(now + Duration::from_millis(2));
                assert_eq!(
                    finish_paste(&writes),
                    [3],
                    "only verified marker authorizes clearing"
                );
                draft_frame(&mut screen, "claude", "", 0, now + Duration::from_millis(3));
                screen.refresh_agent_controls_at(now + Duration::from_millis(4));
                report_kind(&mut screen, "claude", permission_sample(status, 500_003));
            }
            screen.refresh_agent_controls_at(now + Duration::from_millis(300));
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Ok);
            assert!(response.agents[0].ready);
            assert_eq!(response.agents[0].agent.state, AgentState::Idle);
            assert!(!screen.clearing_draft(PANE));
            assert_abandoned_permission_submission(&mut screen, &messages);
            assert!(finish_paste(&writes).is_empty());
        }
    }
}

#[test]
fn claude_permission_registry_recovery_retains_real_activity_fences() {
    use yinz_types::agent::claude_permissions::Status;
    for activity in ["native", "worker", "active", "native-with-inactive"] {
        let (mut screen, messages, writes) = permission_recovery_setup();
        permission_recovery_cancel(&mut screen, &messages, true);
        finish_paste(&writes);
        let event = match activity {
            "worker" => claude_worker("SubagentStop", "worker"),
            "active" => permission_sample(Status::Active, 500_001),
            "native-with-inactive" => with_fields(
                &(permission_sample(Status::Inactive, 500_001)),
                json!({
                    "hook_event_name": "Notification",
                    "notification_type": "permission_prompt",
                }),
            ),
            _ => hook("PreToolUse"),
        };
        report_kind(&mut screen, "claude", event);
        if activity == "active" {
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
        }
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Inactive, 500_002),
        );
        recover_after_quiet(&mut screen, interrupted_recover());
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected,
            "{activity}"
        );
        let now = Instant::now() + Duration::from_secs(4);
        draft_frame(&mut screen, "claude", "", 0, now);
        let mut request = draft_request(&screen);
        if let AgentRequest::ClearDraft { interrupted, .. } = &mut request {
            *interrupted = true;
        }
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected,
            "{activity}"
        );
        assert!(!screen.clearing_draft(PANE));
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn claude_permission_registry_recovery_activity_interrupts_clearing() {
    use yinz_types::agent::claude_permissions::Status;
    for active in [false, true] {
        let (mut screen, messages, writes) = permission_recovery_setup();
        permission_recovery_cancel(&mut screen, &messages, true);
        finish_paste(&writes);
        let now = Instant::now() + Duration::from_secs(4);
        draft_frame(&mut screen, "claude", "", 0, now);
        let mut request = draft_request(&screen);
        if let AgentRequest::ClearDraft { interrupted, .. } = &mut request {
            *interrupted = true;
        }
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            now,
        );
        assert!(screen.clearing_draft(PANE));
        report_kind(
            &mut screen,
            "claude",
            if active {
                permission_sample(Status::Active, 500_001)
            } else {
                hook("PreToolUse")
            },
        );
        screen.refresh_agent_controls_at(now + Duration::from_millis(300));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Interrupted
        );
        assert!(!screen.clearing_draft(PANE));
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn claude_permission_registry_recovery_passive_reports_do_not_answer_unacted_waits() {
    use yinz_types::agent::claude_permissions::Status;
    for worker in [false, true] {
        let (mut screen, messages, writes) = permission_recovery_setup();
        // This input precedes the new wait; it has not answered that dialog.
        permission_recovery_cancel(&mut screen, &messages, true);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            if worker {
                with_fields(
                    &(claude_worker("PreToolUse", "worker")),
                    json!({
                        "tool_name": "AskUserQuestion",
                    }),
                )
            } else {
                claude_permission_prompt()
            },
        );
        report_kind(
            &mut screen,
            "claude",
            permission_sample(Status::Inactive, 500_001),
        );
        assert_eq!(
            screen.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        recover_after_quiet(&mut screen, interrupted_recover());
        let refused = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(refused.outcome, AgentOutcome::Rejected);
        assert!(refused.message.unwrap().contains("Esc"));
        assert!(finish_paste(&writes).is_empty());
    }
}

fn closeout_snapshot(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
) -> yinz_types::agent::control::CloseoutFence {
    screen.agent_control(AgentRequest::CloseoutSnapshot { pane_id: PANE }, CLIENT);
    let reply = replies(messages, CLIENT).pop().unwrap();
    assert_eq!(reply.outcome, AgentOutcome::Ok, "{:?}", reply.message);
    reply.closeout_target.unwrap()
}

#[test]
fn closeout_busy_controller_closes_only_the_correlated_pane() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    let neighbor = PaneId::Terminal(TerminalId::new(1));
    assert!(screen.tab_containing_pane(neighbor).is_some());
    let fence = closeout_snapshot(&mut screen, &messages);
    assert_eq!(
        screen.agent_status(PANE, None).unwrap().agent.state,
        AgentState::Busy
    );
    screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert!(screen.tab_containing_pane(PANE).is_none());
    assert!(screen.tab_containing_pane(neighbor).is_some());
}

#[test]
fn closeout_rejects_stale_incarnation_conversation_provider_turn_and_input() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    let original = closeout_snapshot(&mut screen, &messages);
    for field in 0..5 {
        let mut fence = original.clone();
        match field {
            0 => fence.server_instance.push_str("-stale"),
            1 => fence.conversation.push_str("-stale"),
            2 => fence.provider.push_str("-stale"),
            3 => fence.turn.push_str("-stale"),
            _ => fence.input_revision += 1,
        }
        screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::TargetChanged
        );
        assert!(screen.tab_containing_pane(PANE).is_some());
    }
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"keep draft".to_vec(), false, CLIENT, None)
        .unwrap();
    screen.agent_control(AgentRequest::CloseoutClose { fence: original }, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    assert!(screen.tab_containing_pane(PANE).is_some());
}

#[test]
fn closeout_operator_prompt_with_unverified_input_and_additional_footer_rows() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .write_to_active_terminal(&None, b"cleanup\r".to_vec(), false, CLIENT, None)
        .unwrap();
    report(&mut screen, hook("UserPromptSubmit"));
    captured_composer_frame(
        &mut screen,
        &serde_json::json!({
            "ansi": "› \n  gpt-6 · main\n  working\n  ← for agents · ? for shortcuts",
            "cursor": [2, 0]
        }),
        Instant::now(),
    );
    let fence = closeout_snapshot(&mut screen, &messages);
    screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn closeout_observes_the_controller_before_a_turn_and_while_workers_wait() {
    let (mut screen, messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    assert!(closeout_snapshot(&mut screen, &messages).turn.is_empty());
    report(&mut screen, hook("UserPromptSubmit"));
    report(
        &mut screen,
        with_fields(
            &(hook("PermissionRequest")),
            json!({
                "agent_id": "worker",
            }),
        ),
    );
    assert!(screen.agent_status_for_test().agent.wait_needs_a_person);
    let fence = closeout_snapshot(&mut screen, &messages);
    screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
}

#[test]
fn closeout_absence_observation_is_qualified_by_server_incarnation() {
    let (mut screen, messages, _writes) = setup("bash");
    screen.agent_control(AgentRequest::CloseoutSupport, CLIENT);
    let support = replies(&messages, CLIENT).pop().unwrap();
    screen.agent_control(
        AgentRequest::CloseoutSnapshot {
            pane_id: PaneId::Terminal(TerminalId::new(999)),
        },
        CLIENT,
    );
    let absent = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(absent.outcome, AgentOutcome::TargetNotFound);
    assert_eq!(absent.server_instance, support.server_instance);
    assert!(absent.server_instance.is_some());
}

#[test]
fn closeout_controller_preserves_related_panes() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};

    for composition in ["editor", "multipane", "pane_tabs"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let fence = closeout_snapshot(&mut screen, &messages);
        replies(&messages, CLIENT);
        let reference = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let editor = PaneId::Terminal(TerminalId::new(99));
        let (sender, _plugins) = channels::unbounded();
        tab.senders_mut()
            .replace_to_plugin(SenderWithContext::new(sender));
        match composition {
            "editor" => tab.replace_pane_with_editor_pane(editor, PANE).unwrap(),
            "multipane" => {
                tab.create_multipane(
                    [PaneId::Terminal(TerminalId::new(1)), PANE],
                    MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    0,
                    OverlayPlacement::dismissible(Some(FloatingPaneCoordinates::default())),
                )
                .unwrap();
            },
            _ => {
                tab.mount_pane_tabs(
                    PANE,
                    PaneTabsLayout {
                        active: 0,
                        tabs: ["Conversation", "Overview"]
                            .map(|label| PaneTabDescriptor {
                                metadata: Default::default(),
                                label: label.into(),
                                location: "yinz:fixture-plugin-for-tests".into(),
                                configuration: BTreeMap::new(),
                                initial_cwd: None,
                            })
                            .to_vec(),
                    },
                    0,
                    CLIENT,
                )
                .unwrap();
            },
        }
        assert!(
            matches!(
                screen.web_manage_agent(&reference, yinz_bus::web::WebManageAction::Close, CLIENT, Instant::now() + Duration::from_secs(5)),
                Err(yinz_bus::web::WebFocusError::Unavailable(message)) if message.contains("other panes")
            ),
            "{composition}"
        );
        screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Rejected, "{composition}");
        assert_eq!(
            response.message.as_deref(),
            Some("Controller closeout would affect other panes")
        );
        let tab = screen.tab_containing_pane(PANE).unwrap();
        match composition {
            "editor" => assert!(tab.has_pane_with_pid(&editor)),
            "multipane" => assert!(tab.multipane_info(PANE).is_some()),
            _ => assert!(tab.pane_tabs_of(PANE).is_some()),
        }
    }
}

#[test]
fn closeout_claude_busy_controller_uses_the_native_prompt_identity() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    replies(&messages, CLIENT);
    let fence = closeout_snapshot(&mut screen, &messages);
    assert_eq!(fence.turn, "prompt");
    screen.agent_control(AgentRequest::CloseoutClose { fence }, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert!(screen.tab_containing_pane(PANE).is_none());
}

pub(super) fn web_agents_snapshot(screen: &mut Screen) -> Vec<yinz_bus::web::WebLiveAgent> {
    let (tx, rx) = channels::bounded(1);
    screen.web_live_agents(tx);
    rx.recv().unwrap()
}
pub(super) fn web_agents_reference(
    live: &yinz_bus::web::WebLiveAgent,
) -> yinz_bus::web::WebAgentRef {
    let agent = live.pane.process.agent.as_ref().unwrap();
    yinz_bus::web::WebAgentRef {
        id: live.peer_detail_id().unwrap_or_else(|| live.id.clone()),
        kind: agent.kind.clone(),
        session_id: agent.session_id.clone().unwrap(),
    }
}
pub(super) fn manage_web_agent(
    screen: &mut Screen,
    reference: &yinz_bus::web::WebAgentRef,
    action: yinz_bus::web::WebManageAction,
) -> Result<yinz_bus::web::WebManageResult, yinz_bus::web::WebFocusError> {
    screen.web_manage_agent(
        reference,
        action,
        CLIENT,
        Instant::now() + Duration::from_secs(5),
    )
}

pub(super) fn web_tab_destination(screen: &Screen, tab: TabId) -> yinz_bus::web::MoveDestination {
    yinz_bus::web::MoveDestination::Tab {
        group: screen.core.tab_group_ids[&tab],
        tab,
        incarnation: screen.core.tabs[&tab].agent_tab_incarnation().to_owned(),
    }
}

fn dispatch_web_mutation(
    screen: &mut Screen,
    state: &mut EventLoopState,
    agent: yinz_bus::web::WebAgentRef,
    action: yinz_bus::web::WebManageAction,
) -> Result<yinz_bus::web::WebManageResult, yinz_bus::web::WebFocusError> {
    let (reply, result) = channels::bounded(1);
    assert!(process_instruction(
        screen,
        state,
        ScreenInstruction::WebManageAgent {
            agent,
            action,
            client: CLIENT,
            deadline: Instant::now() + Duration::from_secs(5),
            reply,
        }
    )
    .unwrap()
    .is_continue());
    result.recv().unwrap()
}

fn apply_web_move_layout(
    screen: &mut Screen,
    state: &mut EventLoopState,
    plugins: &Receiver<(PluginInstruction, ErrorContext)>,
) -> TabId {
    let (layout, floating, tab, focus, client) = plugins
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::NewTab(
                _,
                _,
                Some(layout),
                floating,
                tab,
                _,
                _,
                focus,
                client,
                _,
            ) => Some((layout, floating, tab, focus, client)),
            _ => None,
        })
        .unwrap();
    let terminals = layout
        .extract_run_instructions()
        .iter()
        .enumerate()
        .map(|(index, _)| (TerminalId::new(100 + index as u32), None))
        .collect();
    assert!(process_instruction(
        screen,
        state,
        ScreenInstruction::ApplyLayout(Box::new(ApplyLayoutRequest {
            layout,
            floating_panes_layout: floating.unwrap_or_default(),
            new_pane_pids: terminals,
            new_floating_pane_pids: vec![],
            adopted_terminals: vec![],
            new_plugin_ids: HashMap::new(),
            tab_id: tab,
            should_change_focus_to_new_tab: focus,
            client_id: client,
            completion_tx: None,
            blocking_terminal: None,
        }))
    )
    .unwrap()
    .is_continue());
    tab
}

/// A test or an agent started inside an agent's pane inherits its pane reference, so its end is
/// reported there. Claude can then work through subagents only, whose hooks restore no record.
#[test]
fn another_conversations_end_keeps_the_live_agent() {
    for (kind, session) in [("opencode", "nested"), ("claude", "nested")] {
        let (mut screen, _held, _writes) = setup("claude");
        let (to_plugin, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        report_kind(&mut screen, "claude", hook("SessionStart"));
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let before = screen.get_pane_info(PANE).unwrap().process;
        plugins.try_iter().for_each(drop);

        let end = with_fields(&hook("SessionEnd"), json!({"session_id": session}));
        report_state(&mut screen, kind, end, AgentReportState::Clear);

        let after = screen.get_pane_info(PANE).unwrap().process;
        assert_eq!(after.agent, before.agent, "{kind}");
        assert_eq!(after.last_hook_at_ms, before.last_hook_at_ms, "{kind}");
        assert!(reported_lifecycle(&screen, "claude", "conversation"));
        let live = web_agents_snapshot(&mut screen);
        assert_eq!(live.len(), 1, "{kind}");
        assert_eq!(web_agents_reference(&live[0]).session_id, "conversation");
        // Plugins still close the run of the conversation that ended.
        let ended = plugins.try_iter().any(|(instruction, _)| {
            matches!(instruction, PluginInstruction::Update(updates)
                if updates.iter().any(|(_, _, event)| matches!(event,
                    yinz_types::data::Event::AgentEvent(event)
                        if event.kind == kind
                            && event.hook == "SessionEnd"
                            && event.session_id.as_deref() == Some(session))))
        });
        assert!(ended, "{kind}");

        report_kind(&mut screen, "claude", hook("SessionEnd"));
        assert!(web_agents_snapshot(&mut screen).is_empty(), "{kind}");
    }
}

#[test]
fn web_agents_close_checks_for_hidden_terminals_during_settlement() {
    use yinz_bus::web::{WebFocusError, WebManageAction};

    for hidden_in_source in [true, false] {
        let (mut screen, _held, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let original = PaneId::Terminal(TerminalId::new(1));
        let hidden = if hidden_in_source {
            original
        } else {
            screen.close_pane_explicitly(original, None);
            new_tab(&mut screen, 8, TabId::new(1));
            PaneId::Terminal(TerminalId::new(8))
        };
        screen
            .tab_containing_pane_mut(hidden)
            .unwrap()
            .suppress_pane(hidden, None);
        screen.settle_tabs().unwrap();
        let (tx, pty) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        for tab in screen.core.tabs.values_mut() {
            tab.senders_mut().to_pty = screen.core.bus.senders.to_pty.clone();
        }
        assert!(
            matches!(manage_web_agent(&mut screen, &agent, WebManageAction::Close),
            Err(WebFocusError::Unavailable(message)) if message.contains("other panes"))
        );
        screen.settle_tabs().unwrap();
        assert!(screen.tab_containing_pane(PANE).is_some());
        assert!(screen.get_pane_info(hidden).unwrap().focus.is_suppressed);
        assert!(!pty.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PtyInstruction::ClosePane(..) | PtyInstruction::CloseTab(..)
        )));

        new_tab(&mut screen, 9, TabId::new(2));
        manage_web_agent(&mut screen, &agent, WebManageAction::Close).unwrap();
        screen.settle_tabs().unwrap();
        assert!(screen.tab_containing_pane(PANE).is_none());
        assert!(screen.get_pane_info(hidden).unwrap().focus.is_suppressed);
    }
}

fn add_web_close_test_plugin(screen: &mut Screen, location: &str, parked: bool) -> PaneId {
    let plugin = PaneId::Plugin(PluginId::new(42));
    let run =
        yinz_runtime::plugin_location::run_plugin_or_alias_from_url(location, &None, None, None)
            .unwrap();
    let sender = screen.core.bus.senders.to_plugin.clone().unwrap();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.senders_mut().replace_to_plugin(sender);
    tab.new_pane(
        plugin,
        None,
        Some(Run::Plugin(run)),
        parked,
        false,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    plugin
}

fn assert_no_plugin_closes(
    plugins: &Receiver<(PluginInstruction, ErrorContext)>,
    panes: &[PaneId],
) {
    for (instruction, _) in plugins.try_iter() {
        match instruction {
            PluginInstruction::Update(events) => {
                assert!(!events.iter().any(
                    |(_, _, event)| matches!(event, Event::PaneClosed(id) if panes.contains(id))
                ));
            },
            PluginInstruction::Unload(id) => assert!(!panes.contains(&PaneId::Plugin(id))),
            _ => {},
        }
    }
}

#[test]
fn web_agents_close_protects_plugin_panes_that_teardown_would_close() {
    use yinz_bus::web::{WebFocusError, WebManageAction};

    let (mut screen, _held, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
    let plugins = super::agent_placement::plugin_capture(&mut screen);
    let plugin = add_web_close_test_plugin(&mut screen, "file:/work/other/plugin.kdl", true);
    let (tx, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    for tab in screen.core.tabs.values_mut() {
        tab.senders_mut().to_pty = screen.core.bus.senders.to_pty.clone();
    }
    let assert_close_rejected = |screen: &mut Screen| {
        let focus = screen.active_pane_id(CLIENT);
        assert!(
            matches!(manage_web_agent(screen, &agent, WebManageAction::Close),
            Err(WebFocusError::Unavailable(message)) if message.contains("other panes"))
        );
        screen.settle_tabs().unwrap();
        assert_eq!(screen.active_pane_id(CLIENT), focus);
        assert!(screen.core.focus_before_web_mutation.is_empty());
        assert!(screen.tab_containing_pane(PANE).is_some());
        assert!(screen.get_pane_info(plugin).is_some());
        assert!(!pty.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PtyInstruction::ClosePane(..) | PtyInstruction::CloseTab(..)
        )));
        assert_no_plugin_closes(&plugins, &[plugin]);
    };

    assert!(screen.get_pane_info(plugin).unwrap().focus.is_suppressed);
    assert_close_rejected(&mut screen);
    assert!(screen.get_pane_info(plugin).unwrap().focus.is_suppressed);

    let destination = TabId::new(1);
    new_tab(&mut screen, 8, destination);
    let tab = screen.tab_containing_pane_mut(plugin).unwrap();
    tab.unsuppress_pane(plugin, false);
    tab.set_pane_selectable(plugin, false);
    assert!(!screen.get_pane_info(plugin).unwrap().focus.is_suppressed);
    assert_close_rejected(&mut screen);
    for target in [
        web_tab_destination(&screen, destination),
        yinz_bus::web::MoveDestination::NewGroup {
            name: None,
            tab_name: None,
        },
    ] {
        assert!(
            matches!(manage_web_agent(&mut screen, &agent, WebManageAction::Move(target)),
            Err(WebFocusError::Unavailable(message)) if message.contains("other panes"))
        );
        screen.settle_tabs().unwrap();
        assert_eq!(screen.core.tabs.len(), 2);
        assert_eq!(screen.core.tab_groups.len(), 1);
        assert_eq!(screen.tab_id_containing_pane(plugin), Some(TabId::new(0)));
        assert_eq!(screen.tab_id_containing_pane(PANE), Some(TabId::new(0)));
        assert_no_plugin_closes(&plugins, &[plugin]);
    }

    screen
        .tab_containing_pane_mut(plugin)
        .unwrap()
        .suppress_pane(plugin, None);
    manage_web_agent(&mut screen, &agent, WebManageAction::Close).unwrap();
    screen.settle_tabs().unwrap();
    assert!(screen.tab_containing_pane(PANE).is_none());
    assert_eq!(
        screen.tab_containing_pane(plugin).unwrap().id(),
        destination
    );
    assert!(screen.get_pane_info(plugin).unwrap().focus.is_suppressed);
    assert!(!pty.try_iter().any(|(instruction, _)| match instruction {
        PtyInstruction::CloseTab(panes) => panes.contains(&plugin),
        PtyInstruction::ClosePane(pane, _) => pane == plugin,
        _ => false,
    }));
    assert_no_plugin_closes(&plugins, &[plugin]);
}

#[test]
fn web_agents_close_allows_a_lone_agent_to_end_the_session() {
    for chrome in [
        None,
        Some("yinz:tab-bar"),
        Some("yinz:status-bar"),
        Some("yinz:compact-bar"),
    ] {
        let (mut screen, _held, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        let plugins = super::agent_placement::plugin_capture(&mut screen);
        let chrome_pane = chrome.map(|location| {
            let plugin = add_web_close_test_plugin(&mut screen, location, false);
            screen
                .tab_containing_pane_mut(plugin)
                .unwrap()
                .set_pane_selectable(plugin, false);
            plugin
        });
        manage_web_agent(&mut screen, &agent, yinz_bus::web::WebManageAction::Close).unwrap();
        screen.settle_tabs().unwrap();
        assert!(screen.core.tabs.is_empty(), "{chrome:?}");
        if let Some(chrome_pane) = chrome_pane {
            assert!(plugins
                .try_iter()
                .any(|(instruction, _)| match instruction {
                    PluginInstruction::Update(events) => events.into_iter().any(
                        |(_, _, event)| matches!(event, Event::PaneClosed(id) if id == chrome_pane)
                    ),
                    _ => false,
                }));
        }
    }
}

#[test]
fn web_agents_close_respects_overlay_lenders_and_their_restoration_chains() {
    use yinz_bus::{
        pty::ReplacedPane,
        web::{WebFocusError, WebManageAction},
    };

    use yinz_types::data::OverlayKind;

    for kind in [OverlayKind::Dismissible, OverlayKind::Modal] {
        let (mut screen, _held1, _held2) = setup("codex");
        let source = screen.tab_containing_pane(PANE).unwrap().id();
        screen.close_pane_explicitly(PANE, None);
        let plugins = super::agent_placement::plugin_capture(&mut screen);
        let sender = screen.core.bus.senders.to_plugin.clone().unwrap();
        let tab = screen.core.tabs.get_mut(&source).unwrap();
        tab.senders_mut().replace_to_plugin(sender);
        let subject = PaneId::Plugin(PluginId::new(42));
        let lender = PaneId::Plugin(PluginId::new(43));
        tab.new_pane(
            subject,
            None,
            None,
            false,
            false,
            NewPanePlacement::Overlay(OverlayPlacement::new(kind, None)),
            Some(CLIENT),
            None,
        )
        .unwrap();
        tab.suppress_pane_and_replace_with_pid(
            subject,
            lender,
            ReplacedPane::Suppress,
            None,
            None,
            None,
        )
        .unwrap();
        tab.suppress_pane_and_replace_with_pid(lender, PANE, ReplacedPane::Lend, None, None, None)
            .unwrap();
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let destination = TabId::new(1);
        new_tab(&mut screen, 8, destination);

        let outcome = manage_web_agent(&mut screen, &agent, WebManageAction::Close);
        if kind.is_modal() {
            assert!(
                matches!(outcome, Err(WebFocusError::Unavailable(message)) if message.contains("other panes"))
            );
            assert_eq!(screen.tab_containing_pane(PANE).unwrap().id(), source);
            assert!(screen.get_pane_info(lender).unwrap().focus.is_suppressed);
            assert!(screen.get_pane_info(subject).unwrap().focus.is_suppressed);
        } else {
            outcome.unwrap();
            screen.settle_tabs().unwrap();
            assert!(screen.tab_containing_pane(PANE).is_none());
            let tab = screen.tab_containing_pane(lender).unwrap();
            assert_eq!(tab.id(), destination);
            assert_eq!(tab.stands_in_for_a_pane(lender), Some(subject));
            assert!(tab.has_pane_with_pid(&subject));
        }
        assert_no_plugin_closes(&plugins, &[lender, subject]);
    }
}

#[test]
fn web_agents_new_tab_keeps_a_shell_under_an_overlay() {
    use yinz_bus::web::{MoveDestination, WebManageAction};
    for target in [
        MoveDestination::NewTab {
            group: 0,
            name: None,
        },
        MoveDestination::NewGroup {
            name: None,
            tab_name: None,
        },
    ] {
        let (mut screen, _held1, _held2) = setup_with_placement(
            "codex",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
        );
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let plugins = super::agent_placement::plugin_capture(&mut screen);
        manage_web_agent(&mut screen, &agent, WebManageAction::Move(target)).unwrap();
        let destination =
            apply_web_move_layout(&mut screen, &mut EventLoopState::default(), &plugins);
        let shell = PaneId::Terminal(TerminalId::new(100));
        assert_eq!(screen.tab_id_containing_pane(shell), Some(destination));
        screen
            .focus_pane_with_id(shell, false, false, CLIENT)
            .unwrap();
        screen.settle_tabs().unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
        assert!(screen.core.tabs[&destination].pane_is_overlay(PANE));
    }
}

#[test]
fn web_agents_background_move_layout_preserves_client_membership() {
    use yinz_bus::web::{MoveDestination, WebFocusError, WebManageAction};

    for destination in [
        MoveDestination::NewTab {
            group: 0,
            name: None,
        },
        MoveDestination::NewGroup {
            name: None,
            tab_name: None,
        },
    ] {
        for detach in [Some("before request"), Some("before layout"), None] {
            let (mut screen, _held, _writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
            let shell = PaneId::Terminal(TerminalId::new(1));
            screen
                .focus_pane_with_id(shell, false, false, CLIENT)
                .unwrap();
            if detach == Some("before request") {
                screen.remove_client(CLIENT).unwrap();
            }
            let plugins = super::agent_placement::plugin_capture(&mut screen);
            manage_web_agent(
                &mut screen,
                &agent,
                WebManageAction::Move(destination.clone()),
            )
            .unwrap();
            if detach == Some("before layout") {
                screen.remove_client(CLIENT).unwrap();
            }
            let tab = apply_web_move_layout(&mut screen, &mut EventLoopState::default(), &plugins);
            assert!(!screen.core.tabs[&tab].is_pending());
            assert_eq!(screen.tab_id_containing_pane(PANE), Some(tab));
            assert!(screen.core.tabs[&tab].has_no_connected_clients());
            if detach.is_some() {
                assert!(screen.core.active_tab_ids.is_empty());
                assert!(screen.core.connected_clients.borrow().is_empty());
                let (tx, rx) = channels::bounded(1);
                screen.web_focus_agent(
                    agent,
                    screen.core.session_name.clone(),
                    None,
                    Instant::now() + Duration::from_secs(5),
                    tx,
                );
                assert_eq!(rx.recv().unwrap(), Err(WebFocusError::NoTerminal));
            } else {
                assert_eq!(screen.active_pane_id(CLIENT), Some(shell));
            }
        }
    }
}

#[test]
fn web_agents_move_and_close_preserve_manual_scroll_mode_for_an_unaffected_client() {
    use yinz_bus::web::{MoveDestination, WebFocusError, WebManageAction};

    let (mut screen, _held, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let target = TabId::new(1);
    let desktop = TabId::new(2);
    let shell = PaneId::Terminal(TerminalId::new(9));
    new_tab(&mut screen, 8, target);
    new_tab(&mut screen, 9, desktop);
    assert_eq!(screen.active_pane_id(CLIENT), Some(shell));
    assert!(!screen.active_pane_is_scrolled(CLIENT));
    screen.core.mode_info.entry(CLIENT).or_default().mode = InputMode::Scroll;
    let server = screen_wired_to_server(&mut screen);
    let mut state = EventLoopState::default();
    let destination = web_tab_destination(&screen, target);
    let rejected = MoveDestination::Tab {
        group: screen.core.tab_group_ids[&target],
        tab: target,
        incarnation: "stale".into(),
    };

    let result = dispatch_web_mutation(
        &mut screen,
        &mut state,
        agent.clone(),
        WebManageAction::Move(rejected),
    );
    assert!(matches!(result, Err(WebFocusError::Unavailable(_))));
    assert_eq!(screen.tab_id_containing_pane(PANE), Some(TabId::new(0)));
    dispatch_web_mutation(
        &mut screen,
        &mut state,
        agent.clone(),
        WebManageAction::Move(destination),
    )
    .unwrap();
    assert_eq!(screen.tab_id_containing_pane(PANE), Some(target));
    dispatch_web_mutation(&mut screen, &mut state, agent, WebManageAction::Close).unwrap();
    assert_eq!(screen.tab_id_containing_pane(PANE), None);

    assert_eq!(screen.active_pane_id(CLIENT), Some(shell));
    assert!(!screen.active_pane_is_scrolled(CLIENT));
    assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Scroll);
    assert!(!server.try_iter().any(|(event, _)| matches!(
        event,
        ServerInstruction::ChangeMode(client, ..) if client == CLIENT
    )));
}

#[test]
fn web_agents_move_and_close_restore_nested_key_routing_for_the_affected_client() {
    use yinz_bus::screen::GuestModalOutcome;
    use yinz_bus::web::WebManageAction;

    for (close, empty_source) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mut screen, _held, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        // The stationary client once descended into the agent. Closing that guest must
        // not reset this client's current route when the stored choice is removed.
        screen.handle_nested_session_message_from_pane(PANE, guest_announce_message());
        screen.handle_guest_modal_choice(CLIENT, PANE, GuestModalOutcome::Descend);
        assert!(screen.nested.passthrough_panes.contains_key(&CLIENT));
        let guest_id = if empty_source {
            screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
            new_tab(&mut screen, 9, TabId::new(2));
            TerminalId::new(9)
        } else {
            TerminalId::new(1)
        };
        let target = TabId::new(1);
        new_tab(&mut screen, 8, target);
        let viewer = ClientId::new(2);
        let guest = PaneId::Terminal(guest_id);
        screen.add_client(viewer).unwrap();
        screen
            .focus_pane_with_id(guest, false, false, viewer)
            .unwrap();
        screen.handle_nested_session_message_from_pane(guest, guest_announce_message());
        screen.handle_guest_modal_choice(viewer, guest, GuestModalOutcome::Descend);
        assert!(screen.nested.passthrough_panes.contains_key(&viewer));
        screen
            .focus_pane_with_id(PANE, false, false, viewer)
            .unwrap();
        assert_eq!(screen.active_pane_id(viewer), Some(PANE));
        screen.report_key_passthrough_state(viewer, guest, PANE);
        assert!(!screen.nested.passthrough_panes.contains_key(&viewer));
        let other_focus = PaneId::Terminal(TerminalId::new(8));
        assert_eq!(screen.active_pane_id(CLIENT), Some(other_focus));

        let tab = screen.tab_containing_pane_mut(guest).unwrap();
        tab.handle_pty_bytes(guest_id, b"line\r\n".repeat(60))
            .unwrap();
        tab.get_pane_with_id_mut(guest)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .scroll_up(5);
        let mode = screen.base_input_mode();
        screen.core.mode_info.entry(viewer).or_default().mode = mode;
        let server = screen_wired_to_server(&mut screen);
        let action = if close {
            WebManageAction::Close
        } else {
            WebManageAction::Move(web_tab_destination(&screen, target))
        };
        dispatch_web_mutation(&mut screen, &mut EventLoopState::default(), agent, action).unwrap();
        assert_eq!(screen.active_pane_id(CLIENT), Some(other_focus));
        assert_eq!(screen.active_pane_id(viewer), Some(guest));
        assert_eq!(screen.core.tabs.contains_key(&TabId::new(0)), !empty_source);
        let mut routes = Vec::new();
        let mut modes = Vec::new();
        for (instruction, _) in server.try_iter() {
            match instruction {
                ServerInstruction::KeyPassthroughChanged(client, old, new, route, _, _) => {
                    routes.push((client, old, new, route));
                },
                ServerInstruction::ChangeMode(client, mode, _) => modes.push((client, mode)),
                _ => {},
            }
        }
        assert_eq!(routes, [(viewer, PANE, guest, true)]);
        assert_eq!(modes, [(viewer, InputMode::Scroll)]);
        assert!(screen.nested.passthrough_panes.contains_key(&viewer));
    }
}

#[test]
fn web_agents_close_waits_for_the_viewers_destination_or_detach() {
    for detach in [false, true] {
        let (mut screen, _held, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        screen.close_pane_explicitly(PaneId::Terminal(TerminalId::new(1)), None);
        let destination = TabId::new(1);
        screen
            .new_tab(destination, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        screen.core.mode_info.entry(CLIENT).or_default().mode = InputMode::Scroll;
        let base = screen.base_input_mode();
        let server = screen_wired_to_server(&mut screen);
        let mut state = EventLoopState::default();
        dispatch_web_mutation(
            &mut screen,
            &mut state,
            agent,
            yinz_bus::web::WebManageAction::Close,
        )
        .unwrap();
        assert_eq!(screen.active_pane_id(CLIENT), None);
        assert!(!server.try_iter().any(|(event, _)| matches!(
            event,
            ServerInstruction::KeyPassthroughChanged(..) | ServerInstruction::ChangeMode(..)
        )));
        if detach {
            assert!(process_instruction(
                &mut screen,
                &mut state,
                ScreenInstruction::RemoveClient(CLIENT)
            )
            .unwrap()
            .is_continue());
        }
        let terminal = TerminalId::new(9);
        assert!(process_instruction(
            &mut screen,
            &mut state,
            ScreenInstruction::ApplyLayout(Box::new(ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: vec![(terminal, None)],
                new_floating_pane_pids: vec![],
                adopted_terminals: vec![],
                new_plugin_ids: HashMap::new(),
                tab_id: destination,
                should_change_focus_to_new_tab: false,
                client_id: CLIENT,
                completion_tx: None,
                blocking_terminal: None,
            }))
        )
        .unwrap()
        .is_continue());
        let destination_pane = PaneId::Terminal(terminal);
        let mut routes = Vec::new();
        let mut modes = Vec::new();
        for (event, _) in server.try_iter() {
            match event {
                ServerInstruction::KeyPassthroughChanged(client, from, to, route, _, _) => {
                    routes.push((client, from, to, route))
                },
                ServerInstruction::ChangeMode(client, mode, _) => modes.push((client, mode)),
                _ => {},
            }
        }
        if detach {
            assert_eq!(screen.active_pane_id(CLIENT), None);
            assert!(routes.is_empty());
            assert!(modes.is_empty());
        } else {
            assert_eq!(screen.active_pane_id(CLIENT), Some(destination_pane));
            assert_eq!(routes, [(CLIENT, PANE, destination_pane, false)]);
            assert_eq!(modes, [(CLIENT, base)]);
        }
    }
}

#[test]
fn web_agents_move_restores_the_pane_replaced_by_an_in_place_agent() {
    use yinz_bus::web::WebManageAction;

    for with_editor in [true, false] {
        let original = PaneId::Terminal(TerminalId::new(1));
        let (mut screen, _held, _writes) = setup_with_placement(
            "codex",
            PaneTarget::Local,
            Size { cols: 80, rows: 24 },
            NewPanePlacement::InPlace {
                pane_id_to_replace: Some(original),
                close_replaced_pane: false,
                borderless: None,
            },
        );
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let source = TabId::new(0);
        let target = TabId::new(1);
        let slot = screen.core.tabs[&source]
            .get_pane_with_id(PANE)
            .unwrap()
            .current_geom();
        assert!(screen.get_pane_info(original).unwrap().focus.is_suppressed);
        let editor = PaneId::Terminal(TerminalId::new(99));
        if with_editor {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .replace_pane_with_editor_pane(editor, PANE)
                .unwrap();
        }
        new_tab(&mut screen, 8, target);
        let destination = web_tab_destination(&screen, target);
        manage_web_agent(&mut screen, &agent, WebManageAction::Move(destination)).unwrap();
        assert_eq!(screen.tab_id_containing_pane(PANE), Some(target));
        if with_editor {
            let tab = screen.core.tabs.get_mut(&source).unwrap();
            assert!(tab.has_non_suppressed_pane_with_pid(&editor));
            assert_eq!(tab.stands_in_for_a_pane(editor), Some(original));
            tab.close_pane(editor, false, None);
            assert_eq!(screen.tab_id_containing_pane(PANE), Some(target));
        }
        let restored = |screen: &Screen| {
            let tab = &screen.core.tabs[&source];
            assert!(tab.has_non_suppressed_pane_with_pid(&original));
            assert_eq!(tab.get_pane_with_id(original).unwrap().current_geom(), slot);
        };
        restored(&screen);
        manage_web_agent(&mut screen, &agent, WebManageAction::Close).unwrap();
        restored(&screen);
    }
}

#[test]
fn web_agents_move_rejects_in_place_multipane_member_before_creating_tab() {
    use yinz_bus::web::{MoveDestination, WebFocusError, WebManageAction};
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};

    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let source = TabId::new(0);
    let original = PaneId::Terminal(TerminalId::new(1));
    let sibling = PaneId::Terminal(TerminalId::new(8));
    new_tab(&mut screen, 1, source);
    add_pane_to_tab(&mut screen, source, sibling, false);
    let tab = screen.core.tabs.get_mut(&source).unwrap();
    tab.create_multipane(
        [original, sibling],
        MultipaneSplit {
            direction: MultipaneDirection::LeftRight,
            ratio: 5000,
        },
        0,
        OverlayPlacement::dismissible(None),
    )
    .unwrap();
    tab.suppress_pane_and_replace_with_pid(
        original,
        PANE,
        yinz_bus::pty::ReplacedPane::Suppress,
        None,
        None,
        None,
    )
    .unwrap();
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let plugins = super::agent_placement::plugin_capture(&mut screen);
    let result = manage_web_agent(
        &mut screen,
        &agent,
        WebManageAction::Move(MoveDestination::NewTab {
            group: 0,
            name: None,
        }),
    );
    assert!(
        matches!(result, Err(WebFocusError::Unavailable(message)) if message.contains("multipane"))
    );
    assert!(super::agent_placement::new_tabs_asked_for(&plugins).is_empty());
    assert_eq!(screen.core.tabs.len(), 1);
    let tab = &screen.core.tabs[&source];
    assert_eq!(tab.stands_in_for_a_pane(PANE), Some(original));
    assert!(tab.multipane_info(PANE).is_some());
}

#[test]
fn web_agents_move_inactive_floating_pane_tab_with_its_owner() {
    use crate::tab::ExtractedPanePlacement;
    use yinz_bus::web::{MoveDestination, WebManageAction};

    let (mut screen, _held, _writes) = setup_with_placement(
        "codex",
        PaneTarget::Local,
        Size { cols: 80, rows: 24 },
        NewPanePlacement::Floating(None),
    );
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    let (sender, _plugins) = channels::unbounded();
    tab.senders_mut()
        .replace_to_plugin(SenderWithContext::new(sender));
    let container = mount_agent_overview(tab);
    let owner = container.pane_id;
    let invoked = tab.get_pane_with_id(owner).unwrap().invoked_with().clone();
    assert_ne!(tab.get_pane_with_id(PANE).unwrap().invoked_with(), &invoked);
    let target = TabId::new(1);
    new_tab(&mut screen, 8, target);
    super::break_and_move_panes::fill_tab(&mut screen, target, ExtractedPanePlacement::Tiled);
    let destination = web_tab_destination(&screen, target);
    let plugins = super::agent_placement::plugin_capture(&mut screen);
    for destination in [
        destination,
        MoveDestination::NewTab {
            group: 0,
            name: None,
        },
    ] {
        manage_web_agent(&mut screen, &agent, WebManageAction::Move(destination)).unwrap();
        let tab = screen.tab_containing_pane(PANE).unwrap();
        assert!(tab.pane_id_is_floating(&owner));
        assert_eq!(tab.pane_tabs_info(container.id).unwrap(), container);
        assert!(tab.get_pane_info(PANE).unwrap().focus.is_suppressed);
    }
    let new_tab = screen.tab_id_containing_pane(PANE).unwrap();
    assert_ne!(new_tab, target);
    assert_eq!(
        super::agent_placement::new_tabs_asked_for(&plugins),
        vec![(new_tab, false, vec![invoked])]
    );
}

#[test]
fn web_agents_move_carries_the_inactive_terminals_queued_respawn() {
    use crate::tab::ExtractedPanePlacement;
    use yinz_bus::web::{MoveDestination, WebManageAction};

    for (create, refuse) in [(false, false), (true, false), (false, true)] {
        let (mut screen, _held, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        let source = screen.tab_id_containing_pane(PANE).unwrap();
        let target = TabId::new(1);
        let plugins = super::agent_placement::plugin_capture(&mut screen);
        let (tx, pty) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        let senders = screen.core.bus.senders.clone();
        let tab = screen.core.tabs.get_mut(&source).unwrap();
        *tab.senders_mut() = senders;
        let overview = mount_agent_overview(tab).pane_id;
        assert_ne!(overview, PANE);
        let replacement = RunCommand {
            command: "/usr/bin/true".into(),
            ..Default::default()
        };
        let mut state = EventLoopState::default();
        screen.run_command_in_pane_with_id(TerminalId::new(7), replacement.clone(), true);
        let landed = if create {
            dispatch_web_mutation(
                &mut screen,
                &mut state,
                agent,
                WebManageAction::Move(MoveDestination::NewTab {
                    group: 0,
                    name: None,
                }),
            )
            .unwrap();
            apply_web_move_layout(&mut screen, &mut state, &plugins)
        } else {
            new_tab(&mut screen, 8, target);
            if refuse {
                super::break_and_move_panes::fill_tab(
                    &mut screen,
                    target,
                    ExtractedPanePlacement::Tiled,
                );
                // Exercise the actual return-to-source path below the web capacity preflight.
                let outcome = screen
                    .break_multiple_panes_to_tab_with_id(vec![overview], target, false, CLIENT)
                    .unwrap();
                assert_eq!(outcome.returned_to_source, [overview]);
                source
            } else {
                let destination = web_tab_destination(&screen, target);
                dispatch_web_mutation(
                    &mut screen,
                    &mut state,
                    agent,
                    WebManageAction::Move(destination),
                )
                .unwrap();
                target
            }
        };
        assert_eq!(screen.tab_id_containing_pane(PANE), Some(landed));
        assert!(
            screen.core.tabs[&landed]
                .get_pane_info(PANE)
                .unwrap()
                .focus
                .is_suppressed
        );
        assert!(!pty
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PtyInstruction::ReRunCommandInPane(..))));
        assert!(process_instruction(
            &mut screen,
            &mut state,
            ScreenInstruction::HoldPane(PANE, Some(0), RunCommand::default())
        )
        .unwrap()
        .is_continue());
        let respawns: Vec<_> = pty
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyInstruction::ReRunCommandInPane(id, command, _) => Some((id, command)),
                _ => None,
            })
            .collect();
        assert_eq!(respawns, [(PANE, replacement)]);
        assert!(screen
            .core
            .tabs
            .values_mut()
            .all(|tab| tab.take_pending_respawn(PANE).is_none()));
    }
}

#[test]
fn web_agents_move_excludes_deferred_tab_closes() {
    use yinz_bus::web::{MoveDestination, WebManageAction, WebManageResult};

    let (mut screen, _held, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let source = TabId::new(0);
    let target = TabId::new(1);
    new_tab(&mut screen, 8, target);
    let inventory = |screen: &mut Screen| {
        let WebManageResult::Destinations(inventory) =
            manage_web_agent(screen, &agent, WebManageAction::Destinations).unwrap()
        else {
            panic!("expected move destinations");
        };
        inventory
    };
    let before = inventory(&mut screen);
    let group = &before.groups[0];
    let listed = group.tabs.iter().find(|tab| tab.id == target).unwrap();
    let stale = MoveDestination::Tab {
        group: group.id,
        tab: listed.id,
        incarnation: listed.incarnation.clone(),
    };

    let tab = screen.core.tabs.get_mut(&source).unwrap();
    tab.close_pane(PaneId::Terminal(TerminalId::new(1)), false, None);
    tab.suppress_pane(PANE, None);
    let pending = TabId::new(2);
    screen
        .new_tab(pending, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .request_close_tab(target, Some(CLIENT), &mut None)
        .unwrap();
    assert!(screen.core.deferred_tab_closes.contains(&target));
    assert!(!inventory(&mut screen)
        .groups
        .iter()
        .flat_map(|group| &group.tabs)
        .any(|tab| tab.id == target));
    assert!(matches!(
        manage_web_agent(&mut screen, &agent, WebManageAction::Move(stale)),
        Err(yinz_bus::web::WebFocusError::Unavailable(_))
    ));
    screen
        .apply_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(9), None)],
            vec![],
            HashMap::new(),
            pending,
            false,
            CLIENT,
            None,
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    assert!(!screen.core.tabs.contains_key(&target));
    assert_eq!(screen.tab_id_containing_pane(PANE), Some(source));
    assert!(screen.get_pane_info(PANE).unwrap().focus.is_suppressed);
}

#[test]
fn web_agents_manage_moves_same_pane_without_switching_clients_and_refuses_stale_targets() {
    use yinz_bus::web::{MoveDestination, WebFocusError, WebManageAction, WebManageResult};

    let (mut screen, _held, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let original = TabId::new(0);
    let same_group = TabId::new(1);
    let other_group = TabId::new(2);
    new_tab(&mut screen, 8, same_group);
    new_tab(&mut screen, 9, other_group);
    screen.start_tab_group(1, other_group, Some("Default".into()));
    screen
        .core
        .tab_projects
        .insert(original, "Web project".into());
    let focused = screen.core.active_tab_ids.clone();
    let WebManageResult::Destinations(inventory) =
        manage_web_agent(&mut screen, &agent, WebManageAction::Destinations).unwrap()
    else {
        panic!("expected move destinations");
    };
    let names = screen.plugin_tab_names();
    assert_ne!(names[&original], screen.core.tabs[&original].name());
    for tab in inventory.groups.iter().flat_map(|group| &group.tabs) {
        assert_eq!(tab.name, names[&tab.id]);
    }
    assert_eq!(
        web_agents_snapshot(&mut screen)[0]
            .local_tab
            .as_ref()
            .unwrap()
            .name,
        names[&original]
    );
    assert_eq!(inventory.current_tab, original);
    assert_eq!(inventory.groups.len(), 2);
    let tab_destination = |group: usize, tab: usize| {
        let group = &inventory.groups[group];
        let tab = &group.tabs[tab];
        MoveDestination::Tab {
            group: group.id,
            tab: tab.id,
            incarnation: tab.incarnation.clone(),
        }
    };
    for (destination, expected) in [
        (tab_destination(0, 1), same_group),
        (tab_destination(1, 0), other_group),
    ] {
        manage_web_agent(&mut screen, &agent, WebManageAction::Move(destination)).unwrap();
        assert_eq!(screen.tab_containing_pane(PANE).unwrap().id(), expected);
        assert_eq!(screen.core.active_tab_ids, focused);
        assert_eq!(
            web_agents_reference(&web_agents_snapshot(&mut screen)[0]),
            agent
        );
    }
    // The same numeric ID in the same group can belong to a replacement tab.
    screen.close_tab_by_id(same_group).unwrap();
    new_tab(&mut screen, 10, same_group);
    screen.core.tab_group_ids.insert(same_group, 0);
    assert!(manage_web_agent(
        &mut screen,
        &agent,
        WebManageAction::Move(tab_destination(0, 1))
    )
    .is_err());
    let new_group = MoveDestination::NewGroup {
        name: None,
        tab_name: None,
    };
    let before = (screen.core.tabs.len(), screen.core.tab_groups.len());
    let mut stale = agent.clone();
    stale.session_id = "replaced".into();
    for action in [
        WebManageAction::Move(new_group.clone()),
        WebManageAction::Close,
    ] {
        assert!(matches!(
            manage_web_agent(&mut screen, &stale, action),
            Err(WebFocusError::TargetChanged)
        ));
    }
    assert!(manage_web_agent(
        &mut screen,
        &agent,
        WebManageAction::Move(MoveDestination::NewTab {
            group: 42,
            name: None
        })
    )
    .is_err());
    assert_eq!(
        (screen.core.tabs.len(), screen.core.tab_groups.len()),
        before
    );
    assert_eq!(screen.tab_containing_pane(PANE).unwrap().id(), other_group);
    manage_web_agent(&mut screen, &agent, WebManageAction::Move(new_group)).unwrap();
    let first = screen.tab_containing_pane(PANE).unwrap().id();
    let id = screen.core.tab_group_ids[&first];
    assert_eq!(screen.group_tabs(id), vec![first]);
    assert_eq!(screen.tab_group_name(id).as_deref(), Some("Group 1"));
    // The real layout is supplied asynchronously by the plugin thread.
    screen
        .core
        .tabs
        .get_mut(&first)
        .unwrap()
        .finish_pending_layout();
    manage_web_agent(
        &mut screen,
        &agent,
        WebManageAction::Move(MoveDestination::NewTab {
            group: id,
            name: Some("Second".into()),
        }),
    )
    .unwrap();
    let tab = screen.tab_containing_pane(PANE).unwrap();
    assert_ne!(tab.id(), first);
    assert_eq!(screen.core.tab_group_ids[&tab.id()], id);
    assert_eq!(tab.name(), "Second");
    assert_eq!(
        web_agents_reference(&web_agents_snapshot(&mut screen)[0]),
        agent
    );
    assert!(
        matches!(manage_web_agent(&mut screen, &agent, WebManageAction::Close),
        Err(WebFocusError::Unavailable(message)) if message.contains("still loading"))
    );
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .finish_pending_layout();
    let WebManageResult::Closed { session, group } =
        manage_web_agent(&mut screen, &agent, WebManageAction::Close).unwrap()
    else {
        panic!("expected a closed agent");
    };
    assert_eq!(session, screen.core.session_name);
    assert_eq!(group, Some(id));
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn web_agents_refused_move_removes_only_the_unused_new_group() {
    use yinz_bus::web::{MoveDestination, WebManageAction};
    let (mut screen, _held, _writes) = setup_with_placement(
        "codex",
        PaneTarget::Local,
        Size { cols: 80, rows: 24 },
        NewPanePlacement::Floating(None),
    );
    report(&mut screen, hook("SessionStart"));
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    // The source still has a full-size viewport. A background tab created for
    // the current client surface is too small to accept this floating pane.
    screen
        .core
        .client_sizes
        .insert(CLIENT, Size { cols: 2, rows: 2 });
    let result = screen.web_manage_agent(
        &agent,
        WebManageAction::Move(MoveDestination::NewGroup {
            name: None,
            tab_name: None,
        }),
        CLIENT,
        Instant::now() + Duration::from_secs(5),
    );
    assert!(result.is_err());
    assert_eq!(screen.core.tabs.len(), 1);
    assert_eq!(screen.core.tab_groups.len(), 1);
    assert_eq!(
        screen.tab_containing_pane(PANE).unwrap().id(),
        TabId::new(0)
    );
    assert_eq!(
        web_agents_reference(&web_agents_snapshot(&mut screen)[0]),
        agent
    );
}

#[test]
fn web_agents_snapshot_uses_checkpoint_owner_and_checkout_host_independently() {
    use yinz_session::metadata::session_info;

    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.log_and_report_session_state().unwrap();
    let current = screen.core.session_name.clone();
    let mut peer = screen.core.peer_sessions_cache[&current].clone();
    assert_eq!(peer.host_id.as_ref(), Some(&test_context().host_id));
    let (to_pty, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    screen.save_session(None).unwrap();
    let saved = pty
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PtyInstruction::SaveSessionToDisk { session_info, .. } => Some(session_info),
            _ => None,
        })
        .unwrap();
    assert_eq!(saved.host_id, peer.host_id);
    peer.name = "peer".into();
    peer.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    let pane = peer
        .panes
        .panes
        .values_mut()
        .flatten()
        .find(|p| p.id == PANE)
        .unwrap();
    pane.process.target = PaneTarget::ssh("builder").unwrap();
    pane.process.host = Some("builder".into());
    pane.process.agent.as_mut().unwrap().cwd = Some("/work/project".into());

    for host_id in [Some("publisher".into()), None] {
        peer.host_id = host_id.clone();
        let checkpoint = session_info::to_string(&peer).unwrap();
        screen.core.peer_sessions_cache.insert(
            "renamed-socket".into(),
            session_info::from_string(&checkpoint, &current).unwrap(),
        );
        let row = web_agents_snapshot(&mut screen)
            .into_iter()
            .find(|row| !row.current_session)
            .unwrap();
        assert_eq!(row.host.as_deref(), Some("builder"));
        assert_eq!(row.label_source.host.as_deref(), Some("builder"));
        assert_eq!(row.label_source.cwd.as_deref(), Some("/work/project"));
        assert_eq!(row.session, peer.name);
        assert!(row.run.is_some());
        assert_eq!(
            row.label_source.run.as_ref().map(|run| (
                &run.host_id,
                &run.session,
                run.include_legacy
            )),
            host_id.as_ref().map(|host| (host, &peer.name, false))
        );
        let host = host_id.as_ref().map_or("", |id| id.as_str());
        assert_eq!(
            row.id,
            format!("live-agent:{}:{host}:peer:{PANE}", host.len())
        );
    }
}

#[test]
fn web_agents_snapshot_matches_palette_and_supports_detached_peers_and_exited_exclusion() {
    use yinz_types::{
        data::TabInfo,
        internal_ids::{SessionName, TabPosition},
        tab_bar::TabGroupInfo,
    };

    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .update_pane_metadata(PANE, "swamp.issue".into(), Some("local".into()))
        .unwrap();
    screen.log_and_report_session_state().unwrap();
    let mut peer = screen.core.peer_sessions_cache[&screen.core.session_name].clone();
    peer.name = "web-peer".into();
    peer.is_current_session = false;
    peer.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    let position = TabPosition::new(4);
    let mut pane = peer.panes.panes[&TabPosition::new(0)]
        .iter()
        .find(|pane| pane.id == PANE)
        .unwrap()
        .clone();
    pane.metadata
        .insert("swamp.issue".into(), "original".into());
    peer.tabs = vec![
        TabInfo {
            tab_id: TabId::new(4),
            position: TabPosition::new(1),
            group: Some(TabGroupInfo {
                id: 3,
                name: "Decoy".into(),
            }),
            ..Default::default()
        },
        TabInfo {
            tab_id: TabId::new(99),
            position,
            group: Some(TabGroupInfo {
                id: 0,
                name: "Peer Default".into(),
            }),
            ..Default::default()
        },
    ];
    let mut legacy = pane.clone();
    legacy.id = PaneId::Terminal(TerminalId::new(8));
    let mut unknown = pane.clone();
    unknown.id = PaneId::Terminal(TerminalId::new(9));
    peer.tabs.push(TabInfo {
        tab_id: TabId::new(5),
        position: TabPosition::new(2),
        ..Default::default()
    });
    peer.panes.panes = HashMap::from([
        (position, vec![pane]),
        (TabPosition::new(2), vec![legacy]),
        (TabPosition::new(3), vec![unknown]),
    ]);
    screen
        .core
        .peer_sessions_cache
        .insert(peer.name.clone(), peer.clone());
    let before = web_agents_snapshot(&mut screen);
    let original = before
        .iter()
        .find(|row| !row.current_session && row.pane.id == PANE)
        .unwrap();
    assert_eq!(original.pane.metadata["swamp.issue"], "original");
    let original_ref = web_agents_reference(original);
    for action in [
        yinz_bus::web::WebManageAction::Close,
        yinz_bus::web::WebManageAction::Move(yinz_bus::web::MoveDestination::NewGroup {
            name: None,
            tab_name: None,
        }),
    ] {
        assert!(matches!(
            screen.web_manage_agent(
                &original_ref,
                action,
                CLIENT,
                Instant::now() + Duration::from_secs(5)
            ),
            Err(yinz_bus::web::WebFocusError::TargetChanged)
        ));
    }
    assert!(screen.tab_containing_pane(PANE).is_some());

    assert_eq!(original.tab_group_session, peer.name);
    assert_eq!(original.tab_group, peer.tabs[1].group);

    // The scan finds the renamed socket before a checkpoint updates the embedded name.
    // Another live session has already published under the original socket name.
    let renamed_key = SessionName::new("renamed-web-peer");
    let mut replacement = peer.clone();
    replacement.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    replacement.panes.panes =
        HashMap::from([(position, vec![peer.panes.panes[&position][0].clone()])]);
    replacement.panes.panes.get_mut(&position).unwrap()[0]
        .metadata
        .insert("swamp.issue".into(), "replacement".into());
    replacement.tabs[1].group = Some(TabGroupInfo {
        id: 0,
        name: "Replacement Default".into(),
    });
    screen
        .core
        .peer_sessions_cache
        .insert(peer.name.clone(), replacement.clone());
    screen
        .core
        .peer_sessions_cache
        .insert(renamed_key.clone(), peer.clone());
    let live = web_agents_snapshot(&mut screen);
    let palette = screen.live_palette_agents();
    assert_eq!(live.len(), 5);
    assert_eq!(live.len(), palette.len());
    for (row, same) in live.iter().zip(&palette) {
        assert_eq!(row.id, same.id());
        assert_eq!(row.label_source, same.label_source(same.id()));
        let presentation = same.presentation().unwrap();
        assert_eq!(row.provider, presentation.provider);
        assert_eq!(row.activity, presentation.activity);
        assert_eq!(row.details, same.text());
        let mut header = yinz_bus::command_palette::HistoryHeader::default();
        same.header_overlay(&mut header, None);
        assert_eq!(row.header.name, header.name);
        assert_eq!(row.header.status, header.status);
        assert_eq!(
            row.header.session_id.as_deref(),
            Some(header.session_id.as_str())
        );
        assert_eq!(row.usage_unavailable, same.usage_unavailable());
    }
    let local = live.iter().find(|a| a.current_session).unwrap();
    let remote = live.iter().find(|row| row.matches(&original_ref)).unwrap();
    assert_ne!(
        local.id, remote.id,
        "same pane number is qualified by owning session"
    );
    assert_eq!(
        local.tab_group,
        Some(TabGroupInfo {
            id: 0,
            name: "Default".into()
        })
    );
    assert_eq!(local.tab_group_session, screen.core.session_name);
    assert_eq!(remote.session, original.session);
    assert_eq!(remote.id, original.id);
    assert_eq!(remote.tab_group, original.tab_group);
    assert_eq!(remote.tab_group_session, renamed_key);
    let reused = live
        .iter()
        .find(|row| row.tab_group_session == replacement.name)
        .unwrap();
    assert_eq!(local.pane.metadata["swamp.issue"], "local");
    assert_eq!(remote.pane.metadata["swamp.issue"], "original");
    assert_eq!(reused.pane.metadata["swamp.issue"], "replacement");
    let replacement_ref = web_agents_reference(reused);
    assert_ne!(original_ref.id, replacement_ref.id);
    assert_eq!(original_ref.session_id, replacement_ref.session_id);
    assert_eq!(reused.session, original.session);
    assert_eq!(reused.tab_group_session, peer.name);
    assert_eq!(reused.tab_group, replacement.tabs[1].group);
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        original_ref.clone(),
        renamed_key.clone(),
        original.peer_instance.as_deref(),
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert!(matches!(
        rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::Unavailable(message)) if message.contains("renamed session")
    ));
    for id in [8, 9] {
        let missing = live
            .iter()
            .find(|row| row.pane.id == PaneId::Terminal(TerminalId::new(id)))
            .unwrap();
        assert_eq!(missing.tab_group_session, renamed_key);
        assert!(missing.tab_group.is_none());
    }

    let moved = TabGroupInfo {
        id: 12,
        name: "Peer Release".into(),
    };
    peer.tabs[1].group = Some(moved.clone());
    screen
        .core
        .peer_sessions_cache
        .insert(renamed_key.clone(), peer.clone());
    screen.core.active_tab_ids.clear();
    let detached = web_agents_snapshot(&mut screen);
    assert_eq!(detached.len(), 5);
    assert!(detached.iter().all(|a| !a.focused));
    assert_eq!(
        detached
            .iter()
            .find(|a| a.matches(&original_ref))
            .unwrap()
            .tab_group
            .as_ref(),
        Some(&moved)
    );
    peer.name = renamed_key.clone();
    screen
        .core
        .peer_sessions_cache
        .insert(renamed_key.clone(), peer);
    let republished = web_agents_snapshot(&mut screen);
    let converged = republished
        .iter()
        .find(|row| row.session == renamed_key && row.pane.id == PANE)
        .unwrap();
    assert_eq!(converged.tab_group_session, renamed_key);
    assert_eq!(converged.tab_group, Some(moved));
    assert!(converged.matches(&original_ref));
    assert_eq!(converged.pane.metadata["swamp.issue"], "original");
    assert_eq!(
        republished
            .iter()
            .find(|row| row.matches(&replacement_ref))
            .unwrap()
            .pane
            .metadata["swamp.issue"],
        "replacement"
    );
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        web_agents_reference(converged),
        replacement.name,
        converged.peer_instance.as_deref(),
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert_eq!(
        rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::TargetChanged)
    );
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        web_agents_reference(converged),
        renamed_key.clone(),
        replacement.web_peer_instance.as_deref(),
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert_eq!(
        rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::TargetChanged)
    );
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        web_agents_reference(converged),
        renamed_key,
        converged.peer_instance.as_deref(),
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert_eq!(
        rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::NoTerminal)
    );
    let reference = web_agents_reference(detached.iter().find(|a| a.current_session).unwrap());
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        reference,
        screen.core.session_name.clone(),
        None,
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert_eq!(
        rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::NoTerminal)
    );
    screen.with_pane(PANE, |pane| {
        let mut a = pane.terminal().unwrap().agent_info().unwrap().clone();
        a.state = AgentState::Exited;
        pane.terminal_mut().unwrap().set_agent_info(Some(a));
    });
    let remaining = web_agents_snapshot(&mut screen);
    assert_eq!(remaining.len(), 4);
    assert!(remaining.iter().all(|a| !a.current_session));
}

#[test]
fn web_agents_snapshot_excludes_the_serving_sessions_former_self_after_rename() {
    use yinz_ipc::session_ownership::SessionOwnership;
    use yinz_types::internal_ids::SessionName;

    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    report(&mut screen, permission_wait("codex"));
    screen.log_and_report_session_state().unwrap();
    let old: SessionName = format!("web-old-{}", uuid::Uuid::new_v4()).into();
    let renamed: SessionName = format!("web-new-{}", uuid::Uuid::new_v4()).into();
    let peer: SessionName = format!("web-peer-{}", uuid::Uuid::new_v4()).into();
    let mut initial = screen.core.peer_sessions_cache[&screen.core.session_name].clone();
    screen.core.session_name = old.clone();
    initial.name = old.clone();
    initial.web_peer_instance = None;
    screen.core.peer_sessions_cache.clear();
    screen.core.peer_sessions_cache.insert(old.clone(), initial);
    screen.report_pane_state().unwrap();
    let former = screen.core.peer_sessions_cache[&old].clone();
    let instance = screen.core.instance_id.to_string();
    assert_eq!(former.web_peer_instance.as_deref(), Some(instance.as_str()));
    let scoped_self = yinz_types::agent::control::peer_web_detail_id(
        &instance,
        PANE,
        former
            .panes
            .panes
            .values()
            .flatten()
            .find(|pane| pane.id == PANE)
            .unwrap()
            .process
            .agent
            .as_ref()
            .unwrap(),
    );

    std::fs::create_dir_all(test_context().paths.socket_dir()).unwrap();
    let ownership = std::sync::Arc::new(
        SessionOwnership::acquire(&test_context().paths.socket_dir().to_path_buf().join(&old))
            .unwrap()
            .unwrap(),
    );
    let _listener = ownership.bind().unwrap();
    screen.core.bus.senders.session_ownership = Some(std::sync::Arc::downgrade(&ownership));
    screen
        .rename_session(renamed.clone(), CLIENT, None)
        .unwrap();
    assert_eq!(screen.core.session_name, renamed);
    assert!(screen.core.peer_sessions_cache.contains_key(&old));

    let mut genuine_peer = former;
    genuine_peer.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    // The peer deliberately reuses the old embedded name, pane and group IDs.
    screen
        .core
        .peer_sessions_cache
        .insert(peer.clone(), genuine_peer);
    let live = web_agents_snapshot(&mut screen);
    let palette = screen.live_palette_agents();
    assert_eq!(palette.iter().filter(|row| row.pane.id == PANE).count(), 3);
    assert_eq!(live.len(), 2);
    assert!(live
        .iter()
        .all(|row| row.pane.id == PANE && row.metadata["state"] == "waiting"));
    assert!(!live
        .iter()
        .any(|row| row.peer_detail_id().as_deref() == Some(scoped_self.as_str())));
    let local = live.iter().find(|row| row.current_session).unwrap();
    assert_eq!(local.tab_group_session, renamed);
    assert_eq!(local.tab_group.as_ref().unwrap().id, 0);
    assert_eq!(local.tab_group.as_ref().unwrap().name, "Default");
    let other = live.iter().find(|row| !row.current_session).unwrap();
    assert_eq!(other.tab_group_session, peer);
    assert_eq!(other.tab_group, local.tab_group);
    assert!(other.peer_detail_id().is_some());
}

#[test]
fn web_agents_snapshot_includes_terminal_cwd_when_agent_omits_it() {
    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .core
        .terminal_cwds
        .insert(TerminalId::new(7), "/work/source".into());

    let live = web_agents_snapshot(&mut screen).pop().unwrap();
    assert_eq!(live.pane.process.agent.unwrap().cwd, None);
    assert_eq!(live.pane.process.cwd.as_deref(), Some("/work/source"));
}

#[test]
fn web_agents_snapshot_includes_floating_and_suppressed_panes() {
    let (mut screen, _held1, _held2) = setup_with_placement(
        "codex",
        PaneTarget::Local,
        Size { cols: 80, rows: 24 },
        NewPanePlacement::Floating(None),
    );
    report(&mut screen, hook("SessionStart"));
    let floating = web_agents_snapshot(&mut screen).pop().unwrap();
    assert!(floating.pane.focus.is_floating);
    assert_eq!(floating.tab_group.as_ref().unwrap().name, "Default");
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .suppress_pane(PANE, None);
    let suppressed = web_agents_snapshot(&mut screen).pop().unwrap();
    assert!(suppressed.suppressed);
    assert_eq!(suppressed.id, floating.id);
    assert_eq!(suppressed.tab_group, floating.tab_group);
}
#[test]
fn web_agents_focus_revalidates_provider_conversation_selectability_and_peer_membership() {
    use yinz_bus::web::WebFocusError;
    for change in ["provider", "conversation", "suppressed", "peer-gone"] {
        let (mut screen, _held1, _held2) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let mut reference = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
        match change {
            "provider" => reference.kind = "claude".into(),
            "conversation" => reference.session_id = "old".into(),
            "suppressed" => {
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .suppress_pane(PANE, None);
            },
            _ => reference.id = "live-agent:unknown-peer:7".into(),
        }
        let (tx, rx) = channels::bounded(1);
        screen.web_focus_agent(
            reference,
            screen.core.session_name.clone(),
            None,
            Instant::now() + Duration::from_secs(5),
            tx,
        );
        assert_eq!(
            rx.recv().unwrap(),
            Err(WebFocusError::TargetChanged),
            "{change}"
        );
    }
}
#[test]
fn web_agents_owning_screen_rejects_replacements_and_invalid_actions_without_input() {
    use yinz_types::agent::control::WebAgentAction;
    for action in [
        WebAgentAction::Prompt {
            text: "continue".into(),
            submission_id: "retry".into(),
        },
        WebAgentAction::Terminal { after: None },
        WebAgentAction::TerminalInput {
            data: WebTerminalInput::Bytes("YQ==".into()),
        },
        WebAgentAction::Read { lines: 80 },
        WebAgentAction::SendKeys {
            keys: vec!["enter".into()],
        },
    ] {
        for change in [
            "provider",
            "conversation",
            "empty-kind",
            "empty-conversation",
            "invalid-action",
        ] {
            let (mut screen, _messages, writes) = setup("codex");
            report(&mut screen, hook("SessionStart"));
            let (tx, rx) = std::sync::mpsc::channel();
            let mut kind = "codex".to_owned();
            let mut conversation = "conversation".to_owned();
            match change {
                "provider" => kind = "claude".into(),
                "conversation" => conversation = "old".into(),
                "empty-kind" => kind.clear(),
                "empty-conversation" => conversation.clear(),
                _ => {},
            }
            let action = if change == "invalid-action" {
                WebAgentAction::SendKeys {
                    keys: vec!["Ctrl c".into()],
                }
            } else {
                action.clone()
            };
            screen.agent_control_with_reply(
                AgentRequest::WebGuarded {
                    pane_id: PANE,
                    expected_kind: kind,
                    expected_session_id: conversation,
                    action,
                },
                crate::screen::agent_control::Reply::Host(tx),
            );
            let response = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(
                response.outcome,
                if change == "invalid-action" {
                    AgentOutcome::Rejected
                } else {
                    AgentOutcome::TargetChanged
                }
            );
            assert!(response.output.is_none());
            assert!(finish_paste(&writes).is_empty());
        }
    }
}
#[test]
fn web_agents_peer_instance_guard_refuses_a_restarted_screen_before_read_or_input() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let stale = uuid::Uuid::new_v4().to_string();
    let current = screen.core.instance_id.to_string();
    let request = |instance: &str, action| AgentRequest::WebPeerGuarded {
        expected_instance: instance.into(),
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: "conversation".into(),
        action,
    };
    for action in [
        WebAgentAction::Terminal { after: None },
        WebAgentAction::TerminalInput {
            data: WebTerminalInput::Bytes("YQ==".into()),
        },
        WebAgentAction::Read { lines: 80 },
        WebAgentAction::SendKeys {
            keys: vec!["y".into()],
        },
        WebAgentAction::Prompt {
            text: "continue".into(),
            submission_id: "peer-retry".into(),
        },
    ] {
        let submission_id = action.submission_id().map(str::to_owned);
        screen.agent_control(request(&stale, action), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::TargetChanged);
        assert_eq!(response.submission_id, submission_id);
        assert!(response.output.is_none());
        assert!(finish_paste(&writes).is_empty());
    }
    screen.agent_control(
        request(&current, WebAgentAction::Read { lines: 80 }),
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    screen.agent_control(
        request(
            &current,
            WebAgentAction::SendKeys {
                keys: vec!["y".into()],
            },
        ),
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert_eq!(finish_paste(&writes), b"y");
}

#[test]
fn web_agents_peer_focus_verification_checks_live_identity_without_terminal_actions() {
    use yinz_types::agent::control::WebAgentAction::{VerifyFocus, VerifyIdentity};
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let current = screen.core.instance_id.to_string();
    let replaced = uuid::Uuid::new_v4().to_string();
    let request =
        |instance: &str, kind: &str, conversation: &str, action| AgentRequest::WebPeerGuarded {
            expected_instance: instance.into(),
            pane_id: PANE,
            expected_kind: kind.into(),
            expected_session_id: conversation.into(),
            action,
        };
    let active = screen.get_active_pane_id(&CLIENT);
    for (instance, kind, conversation, expected) in [
        (
            replaced.as_str(),
            "codex",
            "conversation",
            AgentOutcome::TargetChanged,
        ),
        (
            current.as_str(),
            "claude",
            "conversation",
            AgentOutcome::TargetChanged,
        ),
        (
            current.as_str(),
            "codex",
            "old",
            AgentOutcome::TargetChanged,
        ),
        (current.as_str(), "codex", "conversation", AgentOutcome::Ok),
    ] {
        for action in [VerifyFocus, VerifyIdentity] {
            screen.agent_control(request(instance, kind, conversation, action), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, expected);
            assert!(response.output.is_none());
            assert!(finish_paste(&writes).is_empty());
            assert_eq!(screen.get_active_pane_id(&CLIENT), active);
        }
    }
    let matching = |action| request(&current, "codex", "conversation", action);
    screen.with_pane(PANE, |pane| pane.set_selectable(false));
    screen.agent_control(matching(VerifyFocus), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Rejected
    );
    screen.with_pane(PANE, |pane| pane.set_selectable(true));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .suppress_pane(PANE, None);
    for (action, expected) in [
        (VerifyFocus, AgentOutcome::Rejected),
        (VerifyIdentity, AgentOutcome::Ok),
    ] {
        screen.agent_control(matching(action.clone()), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, expected);
        assert!(response.output.is_none());
        assert!(screen.get_pane_info(PANE).unwrap().focus.is_suppressed);
        screen.agent_control(
            AgentRequest::WebGuarded {
                pane_id: PANE,
                expected_kind: "codex".into(),
                expected_session_id: "conversation".into(),
                action,
            },
            CLIENT,
        );
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Rejected
        );
    }
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
    screen.agent_control(matching(VerifyIdentity), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TargetExited
    );
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn web_agents_focus_refuses_expired_peer_dispatch() {
    let (mut screen, messages, _held) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.log_and_report_session_state().unwrap();
    let mut peer = screen.core.peer_sessions_cache[&screen.core.session_name].clone();
    peer.name = "focus-peer".into();
    peer.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    screen
        .core
        .peer_sessions_cache
        .insert(peer.name.clone(), peer.clone());
    let snapshot = web_agents_snapshot(&mut screen);
    let target = snapshot.iter().find(|row| !row.current_session).unwrap();
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        web_agents_reference(target),
        peer.name.clone(),
        peer.web_peer_instance.as_deref(),
        Instant::now(),
        tx,
    );
    assert!(matches!(rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::Unavailable(message)) if message.contains("expired")
    ));
    assert!(!messages
        .lock()
        .unwrap()
        .values()
        .flatten()
        .any(|message| matches!(message, ServerToClientMsg::SwitchSession { .. })));
    for pane in peer.panes.panes.values_mut().flatten() {
        pane.focus.is_selectable = false;
    }
    screen
        .core
        .peer_sessions_cache
        .insert(peer.name.clone(), peer.clone());
    let (tx, rx) = channels::bounded(1);
    screen.web_focus_agent(
        web_agents_reference(target),
        peer.name,
        peer.web_peer_instance.as_deref(),
        Instant::now() + Duration::from_secs(5),
        tx,
    );
    assert!(matches!(rx.recv().unwrap(),
        Err(yinz_bus::web::WebFocusError::Unavailable(message)) if message.contains("cannot be focused")
    ));
}

pub(super) fn guarded_codex_terminal(
    action: yinz_types::agent::control::WebAgentAction,
) -> AgentRequest {
    AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: "conversation".into(),
        action,
    }
}

#[test]
fn web_terminal_guarded_cursor_limit_precedes_snapshot_and_follows_identity_checks() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, _held) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let instance = screen.core.instance_id.to_string();
    for peer in [false, true] {
        for (length, session, expected) in [
            (64, "conversation", AgentOutcome::Ok),
            (65, "conversation", AgentOutcome::Rejected),
            (65, "stale", AgentOutcome::TargetChanged),
        ] {
            let action = WebAgentAction::Terminal {
                after: Some("x".repeat(length)),
            };
            let request = if peer {
                AgentRequest::WebPeerGuarded {
                    expected_instance: instance.clone(),
                    pane_id: PANE,
                    expected_kind: "codex".into(),
                    expected_session_id: session.into(),
                    action,
                }
            } else {
                AgentRequest::WebGuarded {
                    pane_id: PANE,
                    expected_kind: "codex".into(),
                    expected_session_id: session.into(),
                    action,
                }
            };
            screen.agent_control(request, CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, expected);
            if expected == AgentOutcome::Ok {
                assert!(response.terminal.unwrap().snapshot);
            } else {
                assert!(response.terminal.is_none());
            }
        }
    }
}

#[test]
fn web_terminal_expires_idle_snapshot_even_if_the_pane_produces_no_output() {
    use crate::screen::agent_control::Reply;
    use yinz_agent_control::host::AgentHost;
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, _held) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), b"initial contents".to_vec())
        .unwrap();
    let native = screen.core.web_terminal_frame(PANE, None).unwrap();
    assert!(native.snapshot && !native.snapshot_continues);
    let snapshot = String::from_utf8(native.data).unwrap();
    assert!(snapshot.contains("initial contents"));
    let bytes = b"\x1b[3;4Hdelta";
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), bytes.to_vec())
        .unwrap();
    let delta = screen
        .core
        .web_terminal_frame(PANE, Some(&native.cursor))
        .unwrap();
    assert!(!delta.snapshot);
    assert_eq!(delta.data, bytes);
    let row = format!(
        "{}\r\n",
        "\x1b[38;2;201;202;203mA\x1b[38;2;204;205;206mB".repeat(36)
    );
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(7), row.repeat(200).into_bytes())
        .unwrap();
    let now = Instant::now();
    let read = |screen: &mut Screen, after, at| {
        screen.agent_control_at(
            guarded_codex_terminal(WebAgentAction::Terminal { after }),
            Reply::Client(CLIENT),
            at,
        );
        replies(&messages, CLIENT).pop().unwrap().terminal.unwrap()
    };
    let first = read(&mut screen, None, now);
    assert!(first.snapshot_continues);
    let deadline = now + Duration::from_secs(60);
    assert_eq!(
        screen.agents.agent_control_deadline_at(now),
        Some(Duration::from_secs(60))
    );
    screen.refresh_agent_controls_at(deadline);
    let restarted = screen
        .core
        .web_terminal_frame(PANE, Some(&first.cursor))
        .unwrap();
    assert!(restarted.snapshot && restarted.snapshot_continues);
    assert_ne!(restarted.cursor, first.cursor);
    assert_eq!(read(&mut screen, Some(first.cursor), deadline), restarted);
}

#[test]
fn web_terminal_wait_answers_after_pty_output_for_local_and_peer_readers() {
    use crate::screen::agent_control::Reply;
    use yinz_agent_control::host::AgentHost;
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, _held) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let instance = screen.core.instance_id.to_string();
    let first = screen.core.web_terminal_frame(PANE, None).unwrap();
    let now = Instant::now();
    let mut cursor = first.cursor;
    for (peer, output) in [
        (false, &b"local\xe2"[..]),
        (false, b"\x98\x83\x1b["),
        (false, b"31m\0\xff\x80"),
        (true, b"peer"),
    ] {
        let action = WebAgentAction::TerminalWait {
            after: Some(cursor.clone()),
            wait_ms: 5000,
        };
        let request = if peer {
            AgentRequest::WebPeerGuarded {
                expected_instance: instance.clone(),
                pane_id: PANE,
                expected_kind: "codex".into(),
                expected_session_id: "conversation".into(),
                action,
            }
        } else {
            guarded_codex_terminal(action)
        };
        screen.agent_control_at(request, Reply::Client(CLIENT), now);
        screen.refresh_agent_controls_at(now);
        assert!(replies(&messages, CLIENT).is_empty(), "idle read parks");
        assert!(screen
            .agents
            .agent_control_deadline_at(now)
            .is_some_and(|wake| wake <= Duration::from_secs(5)));
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), output.to_vec())
            .unwrap();
        screen.refresh_agent_controls_at(now);
        let mut answered = replies(&messages, CLIENT);
        assert_eq!(answered.len(), 1);
        let frame = answered.pop().unwrap().terminal.unwrap();
        assert!(!frame.snapshot);
        assert_eq!(frame.data, output);
        cursor = frame.cursor;
    }
    // A read that times out returns an empty delta at the same cursor.
    screen.agent_control_at(
        guarded_codex_terminal(WebAgentAction::TerminalWait {
            after: Some(cursor.clone()),
            wait_ms: 5000,
        }),
        Reply::Client(CLIENT),
        now,
    );
    screen.refresh_agent_controls_at(now + Duration::from_secs(5));
    let frame = replies(&messages, CLIENT).pop().unwrap().terminal.unwrap();
    assert_eq!((frame.cursor, frame.data), (cursor, Vec::new()));
}

#[test]
fn web_terminal_mouse_batches_preserve_the_pending_submission() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::control::WebAgentAction;

    // Legacy press, drag and release (including a non-UTF-8 column), then SGR
    // press, drag and release. The raw keyboard case pastes the very same bytes.
    let reports = b"\x1b[M \xff!\x1b[M@\xfe!\x1b[M#\xfe!\x1b[<0;1;2M\x1b[<32;2;2M\x1b[<0;2;2m";
    for keyboard in [false, true] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("work", true), CLIENT, &writes);
        finish_paste(&writes);
        report(&mut screen, hook("UserPromptSubmit"));
        let revision = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .agent_input_revision(PANE);
        let data = if keyboard {
            WebTerminalInput::Bytes(STANDARD.encode(reports))
        } else {
            WebTerminalInput::Mouse {
                mouse: STANDARD.encode(reports),
            }
        };
        screen.agent_control(
            guarded_codex_terminal(WebAgentAction::TerminalInput { data }),
            ClientId::new(2),
        );
        assert_eq!(
            replies(&messages, ClientId::new(2))[0].outcome,
            AgentOutcome::Ok
        );
        assert_eq!(finish_paste(&writes), reports);
        assert_eq!(
            screen
                .tab_containing_pane(PANE)
                .unwrap()
                .agent_input_revision(PANE),
            revision + u64::from(keyboard)
        );
        screen.refresh_agent_controls();
        report(&mut screen, hook("Stop"));
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            if keyboard {
                AgentOutcome::Interrupted
            } else {
                AgentOutcome::Completed
            }
        );
    }
}

#[test]
fn web_terminal_mouse_cells_become_the_pixels_of_a_pixel_mouse_program() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::control::WebAgentAction;

    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.update_pixel_dimensions(
        CLIENT,
        yinz_ipc::ipc::PixelDimensions {
            character_cell_size: Some(yinz_types::pane_size::SizeInPixels {
                width: 9,
                height: 18,
            }),
            ..Default::default()
        },
    );
    let cells = b"\x1b[<0;76;9M\x1b[<0;76;9m".as_slice();
    for (modes, expected) in [
        ("\x1b[?1003;1006h", cells),
        ("\x1b[?1003;1016h", b"\x1b[<0;680;154M\x1b[<0;680;154m"),
    ] {
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), modes.into())
            .unwrap();
        finish_paste(&writes);
        // Typed or pasted bytes are never converted.
        for (data, expected) in [
            (
                WebTerminalInput::Mouse {
                    mouse: STANDARD.encode(cells),
                },
                expected,
            ),
            (WebTerminalInput::Bytes(STANDARD.encode(cells)), cells),
        ] {
            screen.agent_control(
                guarded_codex_terminal(WebAgentAction::TerminalInput { data }),
                CLIENT,
            );
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            assert_eq!(finish_paste(&writes), expected, "{modes:?}");
        }
    }
}

#[test]
fn web_terminal_rejects_entire_malformed_mouse_batches() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::control::WebAgentAction;

    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let revision = screen
        .tab_containing_pane(PANE)
        .unwrap()
        .agent_input_revision(PANE);
    for mouse in [
        String::new(),
        "bad base64".into(),
        STANDARD.encode(b"\x1b[M !"),
        STANDARD.encode(b"\x1b[M \x01!"),
        STANDARD.encode(b"\x1b[<0;2;m"),
        STANDARD.encode(b"\x1b[<0;2;3"),
        STANDARD.encode(b"\x1b[<999;2;3M"),
        STANDARD.encode(b"\x1b[<0;2;3M\r"),
        STANDARD.encode(b"\x1b[M !!\x1b[<"),
    ] {
        screen.agent_control(
            guarded_codex_terminal(WebAgentAction::TerminalInput {
                data: WebTerminalInput::Mouse { mouse },
            }),
            CLIENT,
        );
        assert_eq!(
            replies(&messages, CLIENT)[0].outcome,
            AgentOutcome::Rejected
        );
        assert!(finish_paste(&writes).is_empty());
    }
    assert_eq!(
        screen
            .tab_containing_pane(PANE)
            .unwrap()
            .agent_input_revision(PANE),
        revision
    );
}

#[test]
fn web_terminal_input_encodes_negotiated_keys_and_tracks_plain_enter() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let pid = TerminalId::new(7);
    let mut cursor = None;
    for (advertised, mode, expected) in [
        (false, b"\x1b[>1u".as_slice(), b"\x1b[13;2u".as_slice()),
        (true, b"\x1b[<u", b"\r"),
    ] {
        screen.agent_control(
            guarded_codex_terminal(WebAgentAction::Terminal {
                after: cursor.clone(),
            }),
            CLIENT,
        );
        let frame = replies(&messages, CLIENT).pop().unwrap().terminal.unwrap();
        assert_eq!(frame.supports_kitty_keyboard_protocol, advertised);
        assert_eq!(frame.snapshot, cursor.is_none());
        cursor = Some(frame.cursor);
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(pid, mode.to_vec())
            .unwrap();
        screen.agent_control(
            guarded_codex_terminal(WebAgentAction::TerminalInput {
                data: WebTerminalInput::Key("Shift Enter".parse().unwrap()),
            }),
            CLIENT,
        );
        assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
        assert_eq!(finish_paste(&writes), expected);
    }
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .handle_pty_bytes(pid, b"\x1b[>1u".to_vec())
        .unwrap();
    for (name, expected) in [
        ("Shift Enter", b"\x1b[13;2u".as_slice()),
        ("Ctrl Tab", b"\x1b[9;5u"),
        ("Enter", b"\r"),
    ] {
        screen.agent_control(
            guarded_codex_terminal(WebAgentAction::TerminalInput {
                data: WebTerminalInput::Key(name.parse().unwrap()),
            }),
            CLIENT,
        );
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Ok
        );
        assert_eq!(finish_paste(&writes), expected);
        let pane = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .get_pane_with_id(PANE)
            .unwrap();
        assert_eq!(
            pane.terminal().unwrap().agent_enter_revision()
                == pane.terminal().unwrap().agent_input_revision(),
            name == "Enter"
        );
    }
}

#[test]
fn web_terminal_input_requires_live_agent_or_spawned_startup() {
    use yinz_types::agent::{control::WebAgentAction, AgentSource};
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.invalidate_agent_lifecycle(PANE, "lost test lifecycle");
    for source in [AgentSource::Reported, AgentSource::Spawned] {
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let mut agent = tab.pane_agent_info(PANE).unwrap();
        agent.source = source;
        tab.set_pane_agent(PANE, Some(agent));
        for (action, writable_outcome) in [
            (
                WebAgentAction::SendKeys {
                    keys: vec!["y".into()],
                },
                AgentOutcome::Ok,
            ),
            (
                WebAgentAction::TerminalInput {
                    data: WebTerminalInput::Bytes("eQ==".into()),
                },
                AgentOutcome::Ok,
            ),
            (
                WebAgentAction::TerminalInput {
                    data: WebTerminalInput::Bytes("bad base64".into()),
                },
                AgentOutcome::Rejected,
            ),
            (
                WebAgentAction::TerminalInput {
                    data: WebTerminalInput::Mouse {
                        mouse: "eQ==".into(),
                    },
                },
                AgentOutcome::Rejected,
            ),
        ] {
            let revision = screen
                .tab_containing_pane(PANE)
                .unwrap()
                .agent_input_revision(PANE);
            screen.agent_control(guarded_codex_terminal(action), CLIENT);
            let outcome = replies(&messages, CLIENT).pop().unwrap().outcome;
            if source == AgentSource::Reported {
                assert_eq!(outcome, AgentOutcome::StatusUnavailable);
                assert!(finish_paste(&writes).is_empty());
                assert_eq!(
                    screen
                        .tab_containing_pane(PANE)
                        .unwrap()
                        .agent_input_revision(PANE),
                    revision
                );
            } else {
                assert_eq!(outcome, writable_outcome);
                if outcome == AgentOutcome::Ok {
                    assert_eq!(finish_paste(&writes), b"y");
                } else {
                    assert!(finish_paste(&writes).is_empty());
                }
            }
        }
    }
}

#[test]
fn web_terminal_pauses_until_desktop_scrollback_is_drained() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let pid = TerminalId::new(7);
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.handle_pty_bytes(pid, b"history\r\n".repeat(60))
        .unwrap();
    let revision = tab.agent_input_revision(PANE);
    let request = |screen: &mut Screen, action| {
        screen.agent_control(guarded_codex_terminal(action), CLIENT);
        replies(&messages, CLIENT).pop().unwrap()
    };
    let frame = request(&mut screen, WebAgentAction::Terminal { after: None })
        .terminal
        .unwrap();
    let read = WebAgentAction::Terminal {
        after: Some(frame.cursor),
    };
    let raw = WebAgentAction::TerminalInput {
        data: WebTerminalInput::Bytes("eQ==".into()),
    };
    let mouse = WebAgentAction::TerminalInput {
        data: WebTerminalInput::Mouse {
            mouse: "G1tNICEh".into(),
        },
    };
    let keys = WebAgentAction::SendKeys {
        keys: vec!["y".into()],
    };
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.page_scroll_up_by_pane_id(PANE).unwrap();
    for queued in [false, true] {
        if queued {
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.handle_pty_bytes(pid, b"new".to_vec()).unwrap();
            // Even after clearing the viewport, queued output must keep input paused.
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .clear_scroll();
        }
        for action in [read.clone(), raw.clone(), mouse.clone(), keys.clone()] {
            let response = request(&mut screen, action);
            assert_eq!(response.outcome, AgentOutcome::Rejected);
            assert!(response.message.unwrap().contains("scrollback"));
            assert!(response.terminal.is_none());
        }
        let invalid = WebAgentAction::Terminal {
            after: Some("x".repeat(65)),
        };
        let response = request(&mut screen, invalid);
        assert_eq!(response.outcome, AgentOutcome::Rejected);
        assert_eq!(response.message.as_deref(), Some("invalid terminal cursor"));
        assert!(finish_paste(&writes).is_empty());
        assert_eq!(
            screen
                .tab_containing_pane(PANE)
                .unwrap()
                .agent_input_revision(PANE),
            revision
        );
    }
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .scroll_to_bottom_by_pane_id(PANE)
        .unwrap();
    let frame = request(&mut screen, read).terminal.unwrap();
    assert!(!frame.snapshot);
    assert_eq!(frame.data, b"new");
    for action in [raw, keys] {
        assert_eq!(request(&mut screen, action).outcome, AgentOutcome::Ok);
        assert_eq!(finish_paste(&writes), b"y");
    }
}

#[test]
fn web_agents_guarded_read_keys_and_prompt_retry_use_existing_control_state_machine() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let guarded = |action| AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: "conversation".into(),
        action,
    };
    screen.agent_control(
        guarded(WebAgentAction::TerminalInput {
            data: WebTerminalInput::Bytes("YQMbW0E=".into()),
        }),
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert_eq!(finish_paste(&writes), b"a\x03\x1b[A");
    screen.agent_control(guarded(WebAgentAction::Read { lines: 80 }), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    screen.agent_control(
        guarded(WebAgentAction::SendKeys {
            keys: vec!["y".into()],
        }),
        CLIENT,
    );
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert_eq!(finish_paste(&writes), b"y");
    // Reject after submission registration, during asynchronous preparation. Restoring the
    // original identity permits retrieving that retained failure, never a second preparation.
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let original = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
    let prompt = guarded(WebAgentAction::Prompt {
        text: "continue".into(),
        submission_id: "web-retry".into(),
    });
    let now = Instant::now();
    screen.agent_control_at(
        prompt.clone(),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert!(!finish_paste(&writes).is_empty());
    let mut changed = original.clone();
    changed.kind = "claude".into();
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .set_pane_agent(PANE, Some(changed));
    screen.refresh_agent_controls_at(now + Duration::from_millis(2));
    let first = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(first.outcome, AgentOutcome::TargetChanged);
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .set_pane_agent(PANE, Some(original));
    screen.agent_control(prompt, CLIENT);
    let retry = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(retry.outcome, AgentOutcome::Rejected);
    assert!(retry
        .message
        .as_deref()
        .unwrap()
        .contains("already retained"));
    assert_eq!(retry.submission_id, first.submission_id);
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn web_agents_local_focus_finishes_before_reply_in_the_validated_screen_turn() {
    let (mut screen, _held1, _held2) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (tx, _rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let reference = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    screen
        .focus_pane_with_id(PaneId::Terminal(TerminalId::new(1)), true, false, CLIENT)
        .unwrap();
    let (reply, rx) = channels::bounded(1);
    screen.web_focus_agent(
        reference,
        screen.core.session_name.clone(),
        None,
        Instant::now() + Duration::from_secs(5),
        reply,
    );
    assert_eq!(rx.recv().unwrap(), Ok(()));
    assert_eq!(
        screen.get_active_pane_id(&CLIENT),
        Some(PANE),
        "focus cannot be queued after identity validation"
    );
}

#[test]
fn web_agents_guarded_prompt_delivers_once_and_preserves_submission_identity() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let request = AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: "conversation".into(),
        action: WebAgentAction::Prompt {
            text: "review".into(),
            submission_id: "web-once".into(),
        },
    };
    let now = Instant::now();
    screen.agent_control_at(
        request.clone(),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    screen.refresh_agent_controls_at(now + Duration::from_millis(1));
    let marker = finish_paste(&writes);
    assert_eq!(marker, PROMPT_CLEAR_SPACE);
    screen.refresh_agent_controls_at(now + Duration::from_millis(2));
    assert_eq!(finish_paste(&writes), [3]);
    screen.refresh_agent_controls_at(now + Duration::from_millis(3));
    screen.refresh_agent_controls_at(now + Duration::from_millis(252));
    assert!(finish_paste(&writes).is_empty());
    screen.refresh_agent_controls_at(now + Duration::from_millis(253));
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    screen.refresh_agent_controls_at(now + Duration::from_millis(254));
    screen.refresh_agent_controls_at(now + Duration::from_secs(1));
    assert_eq!(finish_paste(&writes), b"\r");
    report(&mut screen, hook("UserPromptSubmit"));
    let response = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(response.outcome, AgentOutcome::Submitted);
    assert_eq!(response.submission_id.as_deref(), Some("web-once"));
    let lookup = WebAgentAction::SubmissionStatus {
        submission_id: "web-once".into(),
    };
    for query in [
        AgentRequest::WebGuarded {
            pane_id: PANE,
            expected_kind: "codex".into(),
            expected_session_id: "conversation".into(),
            action: lookup.clone(),
        },
        AgentRequest::WebPeerGuarded {
            expected_instance: screen.core.instance_id.to_string(),
            pane_id: PANE,
            expected_kind: "codex".into(),
            expected_session_id: "conversation".into(),
            action: lookup,
        },
    ] {
        screen.agent_control(query, CLIENT);
        let receipt = replies(&messages, CLIENT).pop().unwrap();
        assert!(receipt.acknowledged);
        assert_eq!(receipt.submission_id, response.submission_id);
        assert_eq!(receipt.turn_id, response.turn_id);
        assert!(finish_paste(&writes).is_empty());
    }
    screen.agent_control(request, CLIENT);
    let retry = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(retry.outcome, AgentOutcome::Rejected);
    assert_eq!(retry.submission_id, response.submission_id);
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn issue85_early_wait_rejections_echo_the_requested_submission() {
    let (mut screen, messages, _held) = setup("bash");
    for timeout in [0, 30_000] {
        screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PaneId::Terminal(TerminalId::new(999)),
                expected_session_id: Some("conversation".into()),
                submission_id: "issue85-original".into(),
                timeout_ms: timeout,
            },
            CLIENT,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.submission_id.as_deref(), Some("issue85-original"));
        assert_eq!(
            response.outcome,
            if timeout == 0 {
                AgentOutcome::Rejected
            } else {
                AgentOutcome::TargetClosed
            }
        );
    }
}

#[test]
fn issue85_positive_completion_survives_closure_but_activity_and_expiry_block_it() {
    for case in [
        "closed",
        "input",
        "background",
        "interrupted",
        "expired",
        "replaced",
        "legacy",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(
            identified_prompt("issue85-original", true),
            CLIENT,
            &writes,
        );
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let mut unavailable = hook("Stop");
        unavailable.claude_mut().turn_complete = (Some(false)).into();
        report_kind(&mut screen, "claude", unavailable);
        replies(&messages, CLIENT);
        let mut stop = hook("Stop");
        stop.claude_mut().answered = ((case != "legacy").then_some(case != "interrupted")).into();
        stop.claude_mut().background = (Some(case == "background")).into();
        stop.message_mut().last_assistant_message = (Some("DONE".into())).into();
        stop.envelope.cwd = (Some("/work".into())).into();
        report_kind(&mut screen, "claude", stop);
        if case == "input" {
            let mut next = hook("UserPromptSubmit");
            next.envelope.prompt_id = (Some("next".into())).into();
            next.envelope.turn_id = (Some("next".into())).into();
            report_kind(&mut screen, "claude", next);
        }
        let now = Instant::now();
        screen.retain_closed_agent(PANE, now);
        screen.invalidate_agent_lifecycle(
            PANE,
            if case == "replaced" {
                "rerun"
            } else {
                "pane_closed"
            },
        );
        // Remove the live identity without emitting another provider event.
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.close_pane(PANE, false, None);
        let query_at = if case == "expired" {
            now + Duration::from_secs(86401)
        } else {
            Instant::now()
        };
        screen.agent_control_at(
            wait_submission("issue85-original"),
            crate::screen::agent_control::Reply::Client(CLIENT),
            query_at,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        if case == "closed" {
            assert_eq!(response.outcome, AgentOutcome::Completed);
            assert!(response.agents.is_empty());
            let proof = response.retained_submission.unwrap();
            assert!(proof.answered && proof.quiescent);
            assert_eq!(proof.message.as_deref(), Some("DONE"));
            let json = serde_json::to_value(&proof).unwrap();
            assert_eq!(json["pane_id"], "terminal_7");
            assert_eq!(
                serde_json::from_value::<yinz_types::agent::control::RetainedSubmission>(json)
                    .unwrap(),
                proof
            );
        } else {
            assert_ne!(response.outcome, AgentOutcome::Completed, "{case}");
            assert!(response.retained_submission.is_none(), "{case}");
        }
    }
}

fn issue85_sourced(hook: AgentHook) -> AgentHook {
    with_notification_source(hook, notification_source())
}

fn issue85_answer(background: bool) -> AgentHook {
    issue85_sourced(with_fields(
        &(hook("Stop")),
        json!({
            "_yinz_claude_answered": true,
            "_yinz_claude_background": background,
            "cwd": "/work",
            "last_assistant_message": "DONE",
        }),
    ))
}

#[test]
fn issue85_passive_permission_reports_preserve_only_existing_completion() {
    use yinz_types::agent::claude_permissions::Status;
    for before in [false, true] {
        for status in [Status::Inactive, Status::Unavailable, Status::Active] {
            for background in [false, true] {
                let (mut screen, messages, writes) = setup("claude");
                report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
                screen.agent_control_with_clear(
                    identified_prompt("passive", true),
                    CLIENT,
                    &writes,
                );
                finish_paste(&writes);
                report_kind(
                    &mut screen,
                    "claude",
                    issue85_sourced(hook("UserPromptSubmit")),
                );
                if before {
                    report_kind(&mut screen, "claude", permission_sample(status, 500_000));
                }
                report_kind(&mut screen, "claude", issue85_answer(background));
                if !before {
                    report_kind(&mut screen, "claude", permission_sample(status, 500_001));
                    report_kind(&mut screen, "claude", permission_sample(status, 500_002));
                }
                replies(&messages, CLIENT);
                screen.close_pane_explicitly(PANE, None);
                for _ in 0..2 {
                    screen.agent_control(wait_submission("passive"), CLIENT);
                    let response = replies(&messages, CLIENT).pop().unwrap();
                    let eligible = status != Status::Active && !background;
                    assert_eq!(
                        response.outcome == AgentOutcome::Completed,
                        eligible,
                        "{before} {status:?} {background}"
                    );
                    assert_eq!(response.retained_submission.is_some(), eligible);
                    assert!(response.agents.is_empty());
                }
                assert!(finish_paste(&writes).is_empty());
            }
        }
    }
}

#[test]
fn issue85_session_end_freezes_completion_before_clearing_identity() {
    for case in [
        "closed",
        "held",
        "tab",
        "background",
        "busy",
        "input",
        "person",
        "legacy",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("shutdown", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        if case != "busy" {
            let mut stop = issue85_answer(case == "background");
            if case == "legacy" {
                stop.claude_mut().answered = None.into();
            }
            report_kind(&mut screen, "claude", stop);
        }
        if case == "input" {
            screen.agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
            finish_paste(&writes);
        }
        if case == "person" {
            report_kind(
                &mut screen,
                "claude",
                issue85_sourced(permission_wait("claude")),
            );
        }
        replies(&messages, CLIENT);
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionEnd")));
        assert!(screen.get_pane_info(PANE).unwrap().process.agent.is_none());
        let eligible = matches!(case, "closed" | "held" | "tab");
        for stage in 0..3 {
            if stage == 1 {
                report_kind(&mut screen, "claude", issue85_sourced(hook("SessionEnd")));
                screen.invalidate_agent_lifecycle(PANE, "held");
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
            } else if stage == 2 {
                if case == "tab" {
                    let id = TabId::new(0);
                    screen.close_tab_by_id(id).unwrap();
                } else {
                    screen.close_pane_explicitly(PANE, None);
                }
            }
            screen.agent_control(wait_submission("shutdown"), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome == AgentOutcome::Completed,
                eligible,
                "{case} stage {stage}"
            );
            assert_eq!(response.retained_submission.is_some(), eligible);
            if eligible {
                assert!(response.agents.is_empty());
                assert_eq!(response.message.as_deref(), Some("DONE"));
                assert_eq!(response.submission_id.as_deref(), Some("shutdown"));
            }
        }
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn issue85_hold_without_session_end_preserves_completion_through_pane_and_tab_close() {
    for close_tab in [false, true] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("held", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        report_kind(&mut screen, "claude", issue85_answer(false));
        replies(&messages, CLIENT);

        // Match HoldPane's ordering without receiving a provider SessionEnd.
        screen.invalidate_agent_lifecycle(PANE, "held");
        let held_at = Instant::now();
        let mut first_proof = None;
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
        let info = screen.get_pane_info(PANE).unwrap();
        assert!(info.process.is_held && info.process.exited);
        assert_eq!(info.process.agent.unwrap().state, AgentState::Exited);

        for closed in [false, true] {
            if closed {
                if close_tab {
                    screen.close_tab_by_id(TabId::new(0)).unwrap();
                } else {
                    screen.close_pane_explicitly(PANE, None);
                }
                assert!(screen.get_pane_info(PANE).is_none());
            } else {
                // Even a later cleanup callback must preserve the first sample's TTL.
                screen.retain_closed_agent(PANE, held_at + Duration::from_secs(1));
            }
            for _ in 0..2 {
                screen.agent_control(wait_submission("held"), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Completed);
                assert!(response.agents.is_empty());
                assert!(response.acknowledged);
                assert_eq!(response.submission_id.as_deref(), Some("held"));
                let proof = response.retained_submission.as_ref().unwrap();
                assert!(proof.answered && proof.quiescent);
                assert_eq!(response.turn_id, proof.turn_id);
                assert_eq!(response.prompt_delivery, Some(proof.prompt_delivery));
                assert_eq!(response.message.as_deref(), Some("DONE"));
                assert_eq!(first_proof.get_or_insert_with(|| proof.clone()), proof);
            }
        }
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn issue85_hold_without_session_end_preserves_completion_guards() {
    for case in [
        "busy",
        "background",
        "interrupted",
        "legacy",
        "unknown-idle",
        "input",
        "replaced",
        "expired",
        "wrong-conversation",
        "unpinned",
        "wrong-submission",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("held-guard", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        if case != "busy" {
            let mut answer = issue85_answer(case == "background");
            if case == "legacy" {
                answer.claude_mut().answered = None.into();
            } else if case == "interrupted" {
                answer.claude_mut().answered = (Some(false)).into();
            } else if case == "unknown-idle" {
                answer.claude_mut().background = None.into();
            }
            report_kind(&mut screen, "claude", answer);
        }
        replies(&messages, CLIENT);
        screen.invalidate_agent_lifecycle(PANE, "held");

        if case == "input" {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
                .unwrap();
            assert_eq!(finish_paste(&writes), b"x");
        }
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
        assert_eq!(
            screen
                .get_pane_info(PANE)
                .unwrap()
                .process
                .agent
                .unwrap()
                .state,
            AgentState::Exited
        );
        if case == "replaced" {
            screen.invalidate_agent_lifecycle(PANE, "rerun");
        }
        let query_at = if case == "expired" {
            Instant::now() + Duration::from_secs(86401)
        } else {
            Instant::now()
        };

        let mut request = wait_submission("held-guard");
        if let AgentRequest::WaitTurn {
            expected_session_id,
            submission_id,
            ..
        } = &mut request
        {
            match case {
                "wrong-conversation" => *expected_session_id = Some("other".into()),
                "unpinned" => *expected_session_id = None,
                "wrong-submission" => *submission_id = "other".into(),
                _ => {},
            }
        }
        for closed in [false, true] {
            if closed {
                screen.close_pane_explicitly(PANE, None);
            }
            for _ in 0..2 {
                screen.agent_control_at(
                    request.clone(),
                    crate::screen::agent_control::Reply::Client(CLIENT),
                    query_at,
                );
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_ne!(
                    response.outcome,
                    AgentOutcome::Completed,
                    "{case} closed={closed}"
                );
                assert!(
                    response.retained_submission.is_none(),
                    "{case} closed={closed}"
                );
            }
        }
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn issue85_positive_interruption_is_terminal_after_uncertainty_and_repeated_waits() {
    for unavailable in [false, true] {
        for waiting_client in [false, true] {
            let (mut screen, messages, writes) = setup("claude");
            report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
            screen.agent_control_with_clear(
                identified_prompt("interrupted", waiting_client),
                CLIENT,
                &writes,
            );
            finish_paste(&writes);
            report_kind(
                &mut screen,
                "claude",
                issue85_sourced(hook("UserPromptSubmit")),
            );
            replies(&messages, CLIENT);
            let uncertain = issue85_sourced(with_fields(
                &(hook("Stop")),
                json!({
                    "_yinz_claude_turn_complete": false,
                }),
            ));
            if unavailable {
                report_kind(&mut screen, "claude", uncertain.clone());
                replies(&messages, CLIENT);
            }
            let interrupted = issue85_sourced(with_fields(
                &(hook("Stop")),
                json!({
                    "_yinz_claude_turn_complete": false,
                    "_yinz_claude_interrupted": true,
                    "_yinz_claude_answered": false,
                    "_yinz_claude_background": false,
                }),
            ));
            report_kind(&mut screen, "claude", interrupted.clone());
            let first = replies(&messages, CLIENT);
            if waiting_client && !unavailable {
                assert_eq!(first.len(), 1);
                assert_eq!(first[0].outcome, AgentOutcome::Interrupted);
                assert!(first[0].acknowledged);
                assert_ne!(
                    first[0].agents[0].not_ready_reason,
                    Some(NotReadyReason::UnresolvedTurn)
                );
            }
            for later in [interrupted, uncertain, issue85_answer(false)] {
                report_kind(&mut screen, "claude", later);
                screen.agent_control(wait_submission("interrupted"), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    response.outcome,
                    AgentOutcome::Interrupted,
                    "{unavailable} {waiting_client}"
                );
                assert!(response.acknowledged);
                assert_eq!(response.submission_id.as_deref(), Some("interrupted"));
                assert!(response.turn_id.is_some());
                assert!(response.message.as_deref().unwrap().contains("interrupted"));
                assert!(response.retained_submission.is_none());
                assert_eq!(screen.agent_status_for_test().agent.state, AgentState::Idle);
                assert_ne!(
                    screen.agent_status_for_test().not_ready_reason,
                    Some(NotReadyReason::UnresolvedTurn)
                );
            }
            assert!(finish_paste(&writes).is_empty());
        }
    }
}

#[test]
fn issue85_interruption_preserves_background_and_newer_foreground_work() {
    for case in [
        "background",
        "newer",
        "newer-person",
        "worker",
        "archive",
        "wrong-source",
        "wrong-prompt",
        "wrong-conversation",
        "unavailable",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("cancel", false), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        replies(&messages, CLIENT);
        if matches!(case, "newer" | "newer-person") {
            let mut next = issue85_sourced(hook("UserPromptSubmit"));
            next.envelope.prompt_id = (Some("newer".into())).into();
            next.envelope.turn_id = (Some("newer-turn".into())).into();
            report_kind(&mut screen, "claude", next);
            if case == "newer-person" {
                report_kind(
                    &mut screen,
                    "claude",
                    issue85_sourced(permission_wait("claude")),
                );
            }
        }
        let mut stop = issue85_sourced(with_fields(
            &(hook("Stop")),
            json!({
                "_yinz_claude_turn_complete": false,
                "_yinz_claude_interrupted": true,
                "_yinz_claude_answered": false,
                "_yinz_claude_background": case == "background",
            }),
        ));
        match case {
            "worker" => stop.envelope.agent_id = (Some("worker".into())).into(),
            "archive" => stop.envelope.archive_only = Some(true),
            "wrong-source" => stop = with_notification_source(stop, replacement_source()),
            "wrong-prompt" => stop.envelope.prompt_id = (Some("foreign".into())).into(),
            "wrong-conversation" => stop.envelope.session_id = Some("foreign".into()),
            "unavailable" => stop.claude_mut().interrupted = None.into(),
            _ => {},
        }
        report_kind(&mut screen, "claude", stop);
        screen.agent_control(wait_submission("cancel"), CLIENT);
        let responses = replies(&messages, CLIENT);
        if matches!(case, "background" | "newer" | "newer-person") {
            let response = responses.last().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Interrupted);
            assert_eq!(
                screen.agent_status_for_test().agent.state,
                if case == "newer-person" {
                    AgentState::Waiting
                } else {
                    AgentState::Busy
                }
            );
            if case == "background" {
                assert!(screen.agent_status_for_test().background);
            }
        } else {
            assert!(
                !responses
                    .iter()
                    .any(|r| r.outcome == AgentOutcome::Interrupted),
                "{case}"
            );
        }
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn issue85_shutdown_proof_cannot_survive_later_input_replacement_or_clear() {
    for case in [
        "input-after",
        "replacement-after",
        "foreign-end-after",
        "clear-pending",
        "control-pending",
        "unknown-idle",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("shutdown-guard", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        let mut answer = issue85_answer(false);
        if case == "unknown-idle" {
            answer.claude_mut().background = None.into();
        }
        report_kind(&mut screen, "claude", answer);
        replies(&messages, CLIENT);
        match case {
            "clear-pending" => deliver_clear(&mut screen, &writes),
            "control-pending" => {
                screen.agent_control_with_clear(
                    identified_prompt("pending", true),
                    CLIENT,
                    &writes,
                );
                finish_paste(&writes);
            },
            _ => {},
        }
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionEnd")));
        if case == "input-after" {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
                .unwrap();
            assert_eq!(finish_paste(&writes), b"x");
        } else if case == "foreign-end-after" {
            report_kind(
                &mut screen,
                "claude",
                with_notification_source(hook("SessionEnd"), replacement_source()),
            );
        } else if case == "replacement-after" {
            let mut start = with_notification_source(hook("SessionStart"), replacement_source());
            start.envelope.session_id = Some("replacement".into());
            report_kind(&mut screen, "claude", start);
        }
        replies(&messages, CLIENT);
        screen.agent_control(wait_submission("shutdown-guard"), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        // A live replacement can still report historical failure/completion via its
        // separate live window; it cannot return this closed-target success proof.
        assert!(response.retained_submission.is_none(), "{case}");
        if case != "replacement-after" {
            assert_ne!(response.outcome, AgentOutcome::Completed, "{case}");
        }
        screen.close_pane_explicitly(PANE, None);
        screen.agent_control(wait_submission("shutdown-guard"), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_ne!(response.outcome, AgentOutcome::Completed, "{case}");
        assert!(response.retained_submission.is_none());
    }
}

#[test]
fn issue85_indirect_explicit_close_retains_each_qualified_worker() {
    use yinz_bus::pty::ReplacedPane;
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};

    for composition in [
        "multipane",
        "replacement",
        "multipane-replacement",
        "pane-tab-child",
        "pane-tab-container",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        let other = PaneId::Terminal(TerminalId::new(1));
        let editor = PaneId::Terminal(TerminalId::new(99));
        let survivor = PaneId::Terminal(TerminalId::new(98));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let (sender, _plugins) = channels::unbounded();
        tab.senders_mut()
            .replace_to_plugin(SenderWithContext::new(sender));
        tab.new_pane(
            survivor,
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(CLIENT),
            None,
        )
        .unwrap();
        let target = match composition {
            "multipane" | "multipane-replacement" => {
                tab.create_multipane(
                    [other, PANE],
                    MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    0,
                    OverlayPlacement::dismissible(None),
                )
                .unwrap();
                if composition == "multipane-replacement" {
                    tab.suppress_pane_and_replace_with_pid(
                        other,
                        editor,
                        ReplacedPane::Suppress,
                        None,
                        None,
                        None,
                    )
                    .unwrap();
                    editor
                } else {
                    other
                }
            },
            "replacement" => {
                tab.suppress_pane_and_replace_with_pid(
                    PANE,
                    editor,
                    ReplacedPane::Suppress,
                    None,
                    None,
                    None,
                )
                .unwrap();
                editor
            },
            _ => {
                let info = tab
                    .mount_pane_tabs(
                        PANE,
                        PaneTabsLayout {
                            active: 0,
                            tabs: ["Worker", "Overview"]
                                .map(|label| PaneTabDescriptor {
                                    metadata: Default::default(),
                                    label: label.into(),
                                    location: "yinz:fixture-plugin-for-tests".into(),
                                    configuration: BTreeMap::new(),
                                    initial_cwd: None,
                                })
                                .to_vec(),
                        },
                        0,
                        CLIENT,
                    )
                    .unwrap();
                tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
                let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                    "yinz:fixture-plugin-for-tests",
                    &None,
                    None,
                    None,
                )
                .unwrap();
                let plugin = PluginId::new(100);
                tab.pane_tab_loaded(info.id, 1, 1, Ok((plugin, run)))
                    .unwrap();
                if composition == "pane-tab-child" {
                    PaneId::Plugin(plugin)
                } else {
                    info.pane_id
                }
            },
        };
        // Establish the original turn only after composition, with no earlier shutdown snapshot.
        report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(identified_prompt("composed", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(
            &mut screen,
            "claude",
            issue85_sourced(hook("UserPromptSubmit")),
        );
        report_kind(&mut screen, "claude", issue85_answer(false));
        let original = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(original.outcome, AgentOutcome::Completed, "{composition}");
        assert!(screen.get_pane_info(PANE).unwrap().process.agent.is_some());
        if composition == "multipane" {
            screen
                .tab_containing_pane_mut(target)
                .unwrap()
                .focus_pane_with_id(target, false, false, CLIENT)
                .unwrap();
            assert_eq!(
                screen.close_focused_pane(CLIENT, None).unwrap(),
                Some(target)
            );
        } else {
            screen.close_pane_explicitly(target, None);
        }
        assert!(screen.get_pane_info(PANE).is_none(), "{composition}");
        assert!(screen.get_pane_info(target).is_none());
        assert!(screen.get_pane_info(survivor).is_some());
        for _ in 0..2 {
            screen.agent_control(wait_submission("composed"), CLIENT);
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Completed, "{composition}");
            assert!(response.agents.is_empty());
            assert_eq!(response.submission_id, original.submission_id);
            assert_eq!(response.turn_id, original.turn_id);
            assert_eq!(response.acknowledged, original.acknowledged);
            assert_eq!(response.prompt_delivery, original.prompt_delivery);
            assert_eq!(response.message.as_deref(), Some("DONE"));
            let proof = response.retained_submission.unwrap();
            assert_eq!(proof.pane_id, PANE);
            assert_eq!(proof.conversation_id, "conversation");
            assert!(proof.answered && proof.quiescent);
            screen.close_pane_explicitly(target, None);
            screen.cleanup_closed_pane(PANE);
        }
        assert!(finish_paste(&writes).is_empty());
    }
}

fn issue85_report_at(screen: &mut Screen, pane: PaneId, event: AgentHook) {
    let PaneId::Terminal(terminal) = pane else {
        panic!("terminal fixture required")
    };
    let state = match hook_outcome("claude", &event) {
        HookOutcome::Ended => AgentReportState::Clear,
        HookOutcome::Reported(agent) => AgentReportState::Set(agent),
        HookOutcome::Nothing => AgentReportState::Unchanged,
    };
    queue_report(screen, terminal, "claude", event, state);
    screen.refresh_agent_controls();
}

fn issue85_prompt_at(pane: PaneId, id: &str) -> AgentRequest {
    let AgentRequest::Prompt {
        expected_session_id,
        prompt,
        wait,
        timeout_ms,
        preserve_draft,
        ..
    } = identified_prompt(id, true)
    else {
        unreachable!()
    };
    AgentRequest::Prompt {
        pane_id: pane,
        submission_id: Some(id.into()),
        expected_session_id,
        prompt,
        wait,
        timeout_ms,
        preserve_draft,
        accept_steered: false,
    }
}

fn issue85_wait_at(pane: PaneId, id: &str) -> AgentRequest {
    AgentRequest::WaitTurn {
        pane_id: pane,
        expected_session_id: Some("conversation".into()),
        submission_id: id.into(),
        timeout_ms: 30_000,
    }
}

fn assert_survivor_has_no_retained_proof(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    pane: PaneId,
    submission: &str,
) {
    // WaitTurn prefers the live submission. Detach at the layout layer so a
    // retained proof can only have come from the preceding explicit close.
    screen
        .tab_containing_pane_mut(pane)
        .unwrap()
        .extract_pane(pane, false)
        .expect("survivor is still in the layout");
    screen.agent_control(issue85_wait_at(pane, submission), CLIENT);
    let responses = replies(messages, CLIENT);
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].outcome, AgentOutcome::TargetClosed);
    assert!(responses[0].retained_submission.is_none());
}

#[test]
fn issue85_composed_close_checks_each_member_and_does_not_archive_survivors() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    for case in [
        "qualified",
        "busy",
        "background",
        "person",
        "input",
        "new-turn",
        "pending",
        "replaced",
        "unknown",
        "interrupted",
    ] {
        let (mut screen, messages, writes) = setup("claude");
        let sibling = PaneId::Terminal(TerminalId::new(90));
        let unrelated = PaneId::Terminal(TerminalId::new(91));
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        let command = tab.pane_run_command(PANE).unwrap();
        for pane in [sibling, unrelated] {
            tab.new_pane(
                pane,
                None,
                Some(Run::Command(command.clone())),
                false,
                true,
                NewPanePlacement::default(),
                Some(CLIENT),
                None,
            )
            .unwrap();
            let PaneId::Terminal(terminal) = pane else {
                unreachable!()
            };
            tab.handle_pty_bytes(terminal, b"\x1b[?2004h".to_vec())
                .unwrap();
        }
        tab.create_multipane(
            [PANE, sibling],
            MultipaneSplit {
                direction: MultipaneDirection::LeftRight,
                ratio: 5000,
            },
            0,
            OverlayPlacement::dismissible(None),
        )
        .unwrap();
        for (pane, id) in [
            (PANE, "qualified"),
            (sibling, "sibling"),
            (unrelated, "unrelated"),
        ] {
            issue85_report_at(&mut screen, pane, issue85_sourced(hook("SessionStart")));
            screen.agent_control_with_clear(issue85_prompt_at(pane, id), CLIENT, &writes);
            finish_paste(&writes);
            issue85_report_at(&mut screen, pane, issue85_sourced(hook("UserPromptSubmit")));
            if pane != sibling || case != "busy" {
                let mut answer = issue85_answer(pane == sibling && case == "background");
                if pane == sibling && case == "unknown" {
                    answer.claude_mut().answered = None.into();
                }
                if pane == sibling && case == "interrupted" {
                    answer.claude_mut().turn_complete = (Some(false)).into();
                    answer.claude_mut().answered = (Some(false)).into();
                    answer.claude_mut().interrupted = (Some(true)).into();
                }
                issue85_report_at(&mut screen, pane, answer);
            }
            replies(&messages, CLIENT);
        }
        match case {
            "person" => issue85_report_at(
                &mut screen,
                sibling,
                issue85_sourced(permission_wait("claude")),
            ),
            "new-turn" => issue85_report_at(
                &mut screen,
                sibling,
                issue85_sourced(with_fields(
                    &(hook("UserPromptSubmit")),
                    json!({
                        "prompt_id": "next",
                        "turn_id": "next",
                    }),
                )),
            ),
            "input" => {
                screen
                    .tab_containing_pane_mut(sibling)
                    .unwrap()
                    .write_key_to_pane_id(sibling, KeyWithModifier::new(BareKey::Char('x')), None)
                    .unwrap();
                assert_eq!(finish_paste(&writes), b"x");
            },
            "pending" => {
                screen.agent_control_with_clear(
                    issue85_prompt_at(sibling, "pending"),
                    CLIENT,
                    &writes,
                );
                finish_paste(&writes);
            },
            "replaced" => issue85_report_at(
                &mut screen,
                sibling,
                with_notification_source(
                    with_fields(
                        &(hook("SessionStart")),
                        json!({
                            "session_id": "replacement",
                        }),
                    ),
                    replacement_source(),
                ),
            ),
            _ => {},
        }
        replies(&messages, CLIENT);
        assert_eq!(
            screen
                .tab_containing_pane(sibling)
                .unwrap()
                .explicit_close_pane_ids(sibling),
            [sibling, PANE]
        );
        screen.close_pane_explicitly(sibling, None);
        assert!(screen.get_pane_info(PANE).is_none());
        assert!(screen.get_pane_info(sibling).is_none());
        assert!(screen.get_pane_info(unrelated).is_some());
        for (pane, id, eligible) in [
            (PANE, "qualified", true),
            (sibling, "sibling", case == "qualified"),
        ] {
            for _ in 0..2 {
                screen.agent_control(issue85_wait_at(pane, id), CLIENT);
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    response.outcome == AgentOutcome::Completed,
                    eligible,
                    "{case} {pane:?}"
                );
                assert_eq!(
                    response.retained_submission.is_some(),
                    eligible,
                    "{case} {pane:?}"
                );
                assert!(response.agents.is_empty());
                if let Some(proof) = response.retained_submission {
                    assert_eq!(proof.pane_id, pane);
                    assert_eq!(proof.submission_id, id);
                }
            }
        }
        assert_survivor_has_no_retained_proof(&mut screen, &messages, unrelated, "unrelated");
        assert!(finish_paste(&writes).is_empty(), "{case}");
    }
}

#[test]
fn issue85_closing_lent_stand_in_does_not_archive_the_surviving_lender() {
    let (mut screen, messages, writes) = setup("claude");
    let stand_in = PaneId::Terminal(TerminalId::new(99));
    screen
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .suppress_pane_and_replace_with_pid(
            PANE,
            stand_in,
            yinz_bus::pty::ReplacedPane::Lend,
            None,
            None,
            None,
        )
        .unwrap();
    report_kind(&mut screen, "claude", issue85_sourced(hook("SessionStart")));
    screen.agent_control_with_clear(identified_prompt("lender", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(
        &mut screen,
        "claude",
        issue85_sourced(hook("UserPromptSubmit")),
    );
    report_kind(&mut screen, "claude", issue85_answer(false));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
    assert_eq!(
        screen
            .tab_containing_pane(stand_in)
            .unwrap()
            .explicit_close_pane_ids(stand_in),
        [stand_in]
    );
    screen.close_pane_explicitly(stand_in, None);
    assert!(screen
        .tab_containing_pane(PANE)
        .unwrap()
        .has_non_suppressed_pane_with_pid(&PANE));
    assert_survivor_has_no_retained_proof(&mut screen, &messages, PANE, "lender");
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn issue85_plugin_pane_tabs_close_retains_completion_and_cleans_up_once() {
    for selected in ["terminal", "loaded", "loading"] {
        issue85_plugin_pane_tabs_close_case(selected, "qualified");
    }
}

#[test]
fn issue85_plugin_pane_tabs_close_preserves_execution_guards() {
    for state in [
        "busy",
        "background",
        "person",
        "input",
        "replaced",
        "interrupted",
    ] {
        issue85_plugin_pane_tabs_close_case("loaded", state);
    }
}

fn issue85_plugin_pane_tabs_close_case(selected: &str, state: &str) {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsCommand, PaneTabsLayout};
    let (mut screen, messages, writes) = setup("claude");
    let survivor = PaneId::Terminal(TerminalId::new(98));
    let plugin = PluginId::new(100);
    let (plugin_tx, plugins) = channels::unbounded();
    let (pty_tx, ptys) = channels::unbounded();
    let (screen_tx, notifications) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx.clone()));
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    tab.senders_mut()
        .replace_to_plugin(SenderWithContext::new(plugin_tx));
    tab.senders_mut()
        .replace_to_pty(SenderWithContext::new(pty_tx));
    tab.senders_mut().to_screen = Some(SenderWithContext::new(screen_tx));
    let command = tab.pane_run_command(PANE).unwrap();
    tab.new_pane(
        survivor,
        None,
        Some(Run::Command(command)),
        false,
        true,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(TerminalId::new(98), b"\x1b[?2004h".to_vec())
        .unwrap();
    let info = screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: PANE,
                layout: PaneTabsLayout {
                    active: 0,
                    tabs: ["Worker", "Overview"]
                        .map(|label| PaneTabDescriptor {
                            metadata: Default::default(),
                            label: label.into(),
                            location: "yinz:fixture-plugin-for-tests".into(),
                            configuration: BTreeMap::new(),
                            initial_cwd: None,
                        })
                        .to_vec(),
                },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap();
    screen
        .pane_tabs_command(
            PaneTabsCommand::Select {
                id: info.id,
                index: 1,
            },
            CLIENT,
        )
        .unwrap();
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    if selected != "loading" {
        screen
            .pane_tab_loaded(info.id, 1, 1, Ok((plugin, run.clone())))
            .unwrap();
    }
    if selected == "terminal" {
        screen
            .pane_tabs_command(
                PaneTabsCommand::Select {
                    id: info.id,
                    index: 0,
                },
                CLIENT,
            )
            .unwrap();
    }
    let mounted = screen
        .tab_containing_pane(PANE)
        .unwrap()
        .pane_tabs_info(info.id)
        .unwrap();
    assert_eq!(mounted.active, usize::from(selected != "terminal"));
    assert_eq!(
        mounted.tabs[1].plugin_id,
        (selected != "loading").then_some(plugin)
    );

    // Compose before acknowledgement; keep the provider live without a shutdown/held snapshot.
    let mut original = None;
    for (pane, submission) in [(PANE, "plugin-close"), (survivor, "survivor")] {
        issue85_report_at(&mut screen, pane, issue85_sourced(hook("SessionStart")));
        screen.agent_control_with_clear(issue85_prompt_at(pane, submission), CLIENT, &writes);
        finish_paste(&writes);
        issue85_report_at(&mut screen, pane, issue85_sourced(hook("UserPromptSubmit")));
        if pane != PANE || state != "busy" {
            let mut answer = issue85_answer(pane == PANE && state == "background");
            if pane == PANE && state == "interrupted" {
                answer.claude_mut().turn_complete = (Some(false)).into();
                answer.claude_mut().answered = (Some(false)).into();
                answer.claude_mut().interrupted = (Some(true)).into();
            }
            issue85_report_at(&mut screen, pane, answer);
        }
        let response = replies(&messages, CLIENT).pop();
        if pane == PANE {
            original = response;
        } else {
            assert_eq!(response.unwrap().outcome, AgentOutcome::Completed);
        }
    }
    match state {
        "person" => report_kind(
            &mut screen,
            "claude",
            issue85_sourced(permission_wait("claude")),
        ),
        "input" => {
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .write_key_to_pane_id(PANE, KeyWithModifier::new(BareKey::Char('x')), None)
                .unwrap();
            assert_eq!(finish_paste(&writes), b"x");
        },
        "replaced" => report_kind(
            &mut screen,
            "claude",
            with_notification_source(
                with_fields(
                    &(hook("SessionStart")),
                    json!({
                        "session_id": "replacement",
                    }),
                ),
                replacement_source(),
            ),
        ),
        _ => {},
    }
    assert!(screen.get_pane_info(PANE).unwrap().process.agent.is_some());
    if state == "qualified" {
        assert_eq!(original.as_ref().unwrap().outcome, AgentOutcome::Completed);
    }
    let mut expected = vec![PANE, info.pane_id];
    if selected != "loading" {
        expected.push(PaneId::Plugin(plugin));
    }
    expected.sort();
    expected.dedup();
    screen
        .core
        .current_pane_group
        .borrow_mut()
        .restore_client_group(CLIENT, expected.iter().copied().chain([survivor]).collect());
    // Discard setup notifications; only closure effects below are counted.
    plugins.try_iter().for_each(drop);
    ptys.try_iter().for_each(drop);
    notifications.try_iter().for_each(drop);
    assert_eq!(
        screen
            .pane_tabs_command(PaneTabsCommand::Close { id: info.id }, CLIENT)
            .unwrap(),
        None
    );
    for pane in &expected {
        assert!(screen.get_pane_info(*pane).is_none());
        assert!(screen.core.destroyed_panes.contains(pane));
    }
    assert_eq!(
        screen
            .core
            .current_pane_group
            .borrow()
            .get_client_pane_group(&CLIENT),
        [survivor].into_iter().collect()
    );
    assert!(screen.get_pane_info(survivor).is_some());
    assert!(screen
        .tab_containing_pane(survivor)
        .unwrap()
        .pane_tabs_info(info.id)
        .is_none());
    let focused = screen.get_active_pane_id(&CLIENT).unwrap();
    assert!(!expected.contains(&focused));
    assert!(screen.get_pane_info(focused).is_some());
    let mut announced: Vec<_> = plugins
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(events) => events
                .into_iter()
                .filter_map(|(_, _, event)| match event {
                    Event::PaneClosed(id) => Some(id),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            _ => vec![],
        })
        .collect();
    announced.sort();
    assert_eq!(announced, expected);
    let mut terminated: Vec<_> = ptys
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyInstruction::ClosePane(id, _) => Some(id),
            _ => None,
        })
        .collect();
    terminated.sort();
    assert_eq!(terminated, expected);
    let mut deferred: Vec<_> = notifications
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::NotifyPaneClosedToSubscribers { pane_id } => Some(pane_id),
            _ => None,
        })
        .collect();
    deferred.sort();
    assert_eq!(deferred, expected);
    let mut first_proof = None;
    for _ in 0..2 {
        screen.agent_control(wait_submission("plugin-close"), CLIENT);
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert!(response.agents.is_empty());
        assert_eq!(response.submission_id.as_deref(), Some("plugin-close"));
        if state == "qualified" {
            let original = original.as_ref().unwrap();
            assert_eq!(response.outcome, AgentOutcome::Completed, "{selected}");
            assert_eq!(response.turn_id, original.turn_id);
            assert_eq!(response.acknowledged, original.acknowledged);
            assert_eq!(response.prompt_delivery, original.prompt_delivery);
            assert_eq!(response.message.as_deref(), Some("DONE"));
            let proof = response.retained_submission.unwrap();
            assert_eq!(&proof, first_proof.get_or_insert_with(|| proof.clone()));
            assert_eq!(proof.pane_id, PANE);
            assert_eq!(proof.conversation_id, "conversation");
            assert_eq!(
                proof.server_instance,
                yinz_bus::agent_launch::server_instance()
            );
            assert_eq!(proof.session, screen.core.session_name.to_string());
            assert_eq!(proof.kind, "claude");
            assert_eq!(proof.cwd, "/work");
            assert_eq!(proof.submission_id, "plugin-close");
            assert_eq!(proof.turn_id, original.turn_id);
            assert_eq!(proof.prompt_id, "prompt");
            assert_eq!(proof.acknowledged, original.acknowledged);
            assert_eq!(Some(proof.prompt_delivery), original.prompt_delivery);
            assert_eq!(proof.outcome, original.outcome);
            assert_eq!(proof.message, original.message);
            assert!(proof.answered && proof.quiescent);
        } else {
            assert_eq!(response.outcome, AgentOutcome::TargetClosed, "{state}");
            assert!(response.retained_submission.is_none());
        }
        // The screen loop later processes these same removal notifications.
        for pane in &deferred {
            screen.cleanup_closed_pane(*pane);
            assert!(screen.core.destroyed_panes.contains(pane));
        }
        assert_eq!(
            screen
                .pane_tabs_command(PaneTabsCommand::Close { id: info.id }, CLIENT)
                .unwrap_err()
                .to_string(),
            "unknown pane tabs"
        );
    }
    assert!(!ptys
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PtyInstruction::ClosePane(..))));
    assert!(!notifications.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::NotifyPaneClosedToSubscribers { .. }
    )));
    assert!(!plugins
        .try_iter()
        .any(|(instruction, _)| match instruction {
            PluginInstruction::Update(events) => events
                .iter()
                .any(|(_, _, event)| matches!(event, Event::PaneClosed(_))),
            _ => false,
        }));
    // A child finishing its load after removal must be disposed, never resurrect the tabs.
    screen
        .pane_tab_loaded(info.id, 1, 1, Ok((PluginId::new(101), run)))
        .unwrap();
    assert!(plugins
        .try_iter()
        .any(|(instruction, _)| matches!(instruction,
        PluginInstruction::Unload(id) if id == PluginId::new(101))));
    assert!(screen
        .get_pane_info(PaneId::Plugin(PluginId::new(101)))
        .is_none());
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn osc7501_correlated_completion_retires_status_after_removing_pending_control() {
    for kind in ["claude", "agy", "codex"] {
        for state in ["working", "blocked"] {
            for wait in [false, true] {
                let (mut screen, messages, writes) = setup(kind);
                report_kind(&mut screen, kind, hook("SessionStart"));
                screen.agent_control_with_clear(prompt(wait), CLIENT, &writes);
                finish_paste(&writes);
                report_kind(&mut screen, kind, hook("UserPromptSubmit"));
                replies(&messages, CLIENT);
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .get_pane_with_id_mut(PANE)
                    .unwrap()
                    .terminal_mut()
                    .unwrap()
                    .handle_pty_bytes(
                        format!("\x1b]7501;state={state}:app={kind}\x07").into_bytes(),
                    );
                assert!(screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .program_status
                    .current
                    .is_some());

                report_kind(&mut screen, kind, hook("Stop"));

                let pane = screen.get_pane_info(PANE).unwrap();
                assert!(
                    pane.process.program_status.current.is_none(),
                    "{kind}, {state}, wait={wait}"
                );
                assert_eq!(pane.process.program_status.records.len(), 1);
                assert_eq!(pane.process.agent.unwrap().state, AgentState::Idle);
                if wait {
                    assert_eq!(
                        replies(&messages, CLIENT).pop().unwrap().outcome,
                        AgentOutcome::Completed
                    );
                }
            }
        }
    }
}

#[test]
fn osc7501_unaccepted_stops_preserve_status() {
    for kind in ["claude", "agy", "codex"] {
        for case in [
            "unsubmitted",
            "uncorrelated",
            "unconfirmed",
            "worker",
            "archive",
        ] {
            for state in ["working", "blocked"] {
                let (mut screen, _messages, writes) = setup(kind);
                report_kind(&mut screen, kind, hook("SessionStart"));
                screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
                finish_paste(&writes);
                if case != "unsubmitted" {
                    report_kind(&mut screen, kind, hook("UserPromptSubmit"));
                }
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .get_pane_with_id_mut(PANE)
                    .unwrap()
                    .terminal_mut()
                    .unwrap()
                    .handle_pty_bytes(
                        format!("\x1b]7501;state={state}:app={kind}\x07").into_bytes(),
                    );
                let status = screen.get_pane_info(PANE).unwrap().process.program_status;
                let mut stop = hook("Stop");
                match case {
                    "uncorrelated" => {
                        stop.envelope.prompt_id = (Some("other-prompt".into())).into();
                        stop.envelope.turn_id = (Some("other-turn".into())).into();
                    },
                    "unconfirmed" => {
                        stop.claude_mut().turn_complete = None.into();
                        stop.agy_mut().turn_complete = None.into();
                        if kind == "codex" {
                            stop.envelope.turn_id = None.into();
                        }
                    },
                    "worker" => stop.envelope.agent_id = (Some("worker".into())).into(),
                    "archive" => stop.envelope.archive_only = Some(true),
                    _ => {},
                }
                report_kind(&mut screen, kind, stop);
                assert_eq!(
                    screen.get_pane_info(PANE).unwrap().process.program_status,
                    status,
                    "{kind}, {case}, {state}"
                );
            }
        }
    }
}

#[test]
fn osc7501_correlated_prompt_submission_retires_status() {
    for kind in ["claude", "agy", "codex"] {
        let (mut screen, _messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
        finish_paste(&writes);
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(format!("\x1b]7501;state=blocked:app={kind}\x07").into_bytes());
        let status = screen.get_pane_info(PANE).unwrap().process.program_status;
        report_kind(
            &mut screen,
            kind,
            with_fields(
                &(hook("UserPromptSubmit")),
                json!({
                    "agent_id": "worker",
                }),
            ),
        );
        assert_eq!(
            screen.get_pane_info(PANE).unwrap().process.program_status,
            status
        );
        report_kind(&mut screen, kind, hook("UserPromptSubmit"));
        let pane = screen.get_pane_info(PANE).unwrap();
        assert!(pane.process.program_status.current.is_none(), "{kind}");
        assert_eq!(pane.process.program_status.records.len(), 1);
    }
}

#[test]
fn osc7501_enter_publishes_retirement_without_pty_output() {
    for sync in [false, true] {
        let (mut screen, _messages, _writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let (to_plugin, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        screen.core.background_plugin_subscriptions.insert(
            (PluginId::new(99), CLIENT),
            HashSet::from([EventType::PaneUpdate]),
        );
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        if sync {
            tab.toggle_sync_panes_is_active();
        }
        tab.get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\x1b]7501;state=blocked:app=codex\x07".to_vec());
        screen.log_and_report_session_state().unwrap();
        let published = |plugins: &Receiver<(PluginInstruction, ErrorContext)>| {
            plugins
                .try_iter()
                .flat_map(|(instruction, _)| match instruction {
                    PluginInstruction::Update(updates) => updates,
                    _ => vec![],
                })
                .filter_map(|(_, _, event)| {
                    let Event::PaneUpdate(manifest) = event else {
                        return None;
                    };
                    manifest
                        .panes
                        .values()
                        .flatten()
                        .find(|pane| pane.id == PANE)
                        .cloned()
                })
                .collect::<Vec<_>>()
        };
        assert!(published(&plugins).iter().any(|pane| pane
            .process
            .program_status
            .current
            .is_some()));
        let fallback = screen
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap()
            .state;
        for (key, bytes, changed) in [
            (BareKey::Char('a'), b"a".to_vec(), false),
            (BareKey::Enter, b"\r".to_vec(), true),
            (BareKey::Enter, b"\r".to_vec(), false),
        ] {
            screen
                .write_character(
                    Some(KeyWithModifier::new(key)),
                    bytes,
                    false,
                    CLIENT,
                    &HashMap::new(),
                    None,
                )
                .unwrap();
            let updates = published(&plugins);
            if changed {
                assert!(updates
                    .iter()
                    .any(|pane| pane.process.program_status.current.is_none()
                        && pane.process.program_status.records.len() == 1
                        && pane.process.agent.as_ref().unwrap().state == fallback));
            } else {
                assert!(updates.is_empty());
            }
        }
    }
}

#[test]
fn osc_status_replay_requests_a_manifest_with_the_parsed_status() {
    for forwarded in [false, true] {
        let (mut screen, _messages, _writes) = setup("codex");
        let (to_plugin, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        screen.core.background_plugin_subscriptions.insert(
            (PluginId::new(99), CLIENT),
            HashSet::from([EventType::PaneUpdate]),
        );
        let (to_screen, instructions) = channels::unbounded();
        let tab = screen.tab_containing_pane_mut(PANE).unwrap();
        tab.senders_mut().to_screen = Some(SenderWithContext::new(to_screen));
        let pid = TerminalId::new(7);
        if forwarded {
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .arm_forward_pause();
        } else {
            tab.handle_pty_bytes(pid, b"line\r\n".repeat(60)).unwrap();
            tab.scroll_terminal_up(pid).unwrap();
            assert!(tab
                .get_pane_with_id(PANE)
                .unwrap()
                .terminal()
                .unwrap()
                .is_scrolled());
        }
        tab.handle_pty_bytes(pid, b"\x1b]7501;state=blocked:app=codex\x07".to_vec())
            .unwrap();
        assert!(instructions.try_iter().all(|(instruction, _)| !matches!(
            instruction,
            ScreenInstruction::RequestStateUpdateForPlugins
        )));
        if forwarded {
            screen.resume_pane_after_forward(PANE, vec![]).unwrap();
        } else {
            tab.get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .clear_scroll();
            tab.process_pending_vte_events(pid).unwrap();
        }
        let mut published = false;
        for (instruction, _) in instructions.try_iter() {
            if matches!(instruction, ScreenInstruction::RequestStateUpdateForPlugins) {
                // Dispatch the status publication requested by Tab, as the screen loop does.
                screen.log_and_report_session_state().unwrap();
                published = true;
            }
        }
        assert!(published);
        assert!(plugins.try_iter().any(|(instruction, _)| {
            let PluginInstruction::Update(updates) = instruction else {
                return false;
            };
            updates.into_iter().any(|(_, _, event)| {
                let Event::PaneUpdate(manifest) = event else {
                    return false;
                };
                manifest
                    .panes
                    .values()
                    .flatten()
                    .any(|pane| pane.id == PANE && pane.process.program_status.current.is_some())
            })
        }));
    }
}

#[test]
fn osc7501_programmatic_enter_publishes_retirement_without_pty_output() {
    use yinz_types::agent::control::WebAgentAction;
    let web_enter = guarded_codex_terminal(WebAgentAction::TerminalInput {
        data: WebTerminalInput::Bytes("DQ==".into()),
    });
    // A pending prompt sends its own submit key after delivery.
    for enter in [Some(send_keys(vec![BareKey::Enter])), Some(web_enter), None] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        let (to_plugin, plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        screen.core.background_plugin_subscriptions.insert(
            (PluginId::new(99), CLIENT),
            HashSet::from([EventType::PaneUpdate]),
        );
        let (to_screen, instructions) = channels::unbounded();
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .senders_mut()
            .to_screen = Some(SenderWithContext::new(to_screen));
        if enter.is_none() {
            screen.agent_control_with_clear(prompt(false), CLIENT, &writes);
            finish_paste(&writes);
        }
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\x1b]7501;state=blocked:app=codex\x07".to_vec());
        screen.log_and_report_session_state().unwrap();
        plugins.try_iter().for_each(drop);
        instructions.try_iter().for_each(drop);
        if let Some(request) = &enter {
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            let writer = tab.senders_mut().to_pty_writer.take();
            screen.agent_control(request.clone(), CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Failed);
            let tab = screen.tab_containing_pane_mut(PANE).unwrap();
            tab.senders_mut().to_pty_writer = writer;
            assert!(tab
                .get_pane_with_id(PANE)
                .unwrap()
                .terminal()
                .unwrap()
                .program_status()
                .current
                .is_some());
            screen.agent_control(send_keys(vec![BareKey::Char('a')]), CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            assert!(instructions.try_iter().all(|(instruction, _)| !matches!(
                instruction,
                ScreenInstruction::RequestStateUpdateForPlugins
            )));
            assert!(screen
                .get_pane_info(PANE)
                .unwrap()
                .process
                .program_status
                .current
                .is_some());
            screen.agent_control(request.clone(), CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            assert_eq!(finish_paste(&writes), b"a\r");
        } else {
            let now = Instant::now();
            screen.refresh_agent_controls_at(now);
            screen.refresh_agent_controls_at(now + Duration::from_secs(1));
            assert_eq!(finish_paste(&writes), b"\r");
        }
        let mut requested = false;
        for (instruction, _) in instructions.try_iter() {
            if matches!(instruction, ScreenInstruction::RequestStateUpdateForPlugins) {
                requested = true;
                screen.log_and_report_session_state().unwrap();
            }
        }
        assert!(requested, "{enter:?}");
        assert!(plugins.try_iter().any(|(instruction, _)| {
            let PluginInstruction::Update(updates) = instruction else {
                return false;
            };
            updates.into_iter().any(|(_, _, event)| {
                let Event::PaneUpdate(manifest) = event else {
                    return false;
                };
                manifest.panes.values().flatten().any(|pane| {
                    pane.id == PANE
                        && pane.process.program_status.current.is_none()
                        && pane.process.program_status.records.len() == 1
                })
            })
        }));
        if let Some(request) = enter {
            screen.agent_control(request, CLIENT);
            assert_eq!(replies(&messages, CLIENT)[0].outcome, AgentOutcome::Ok);
            assert_eq!(finish_paste(&writes), b"\r");
            assert!(instructions.try_iter().all(|(instruction, _)| !matches!(
                instruction,
                ScreenInstruction::RequestStateUpdateForPlugins
            )));
        }
    }
}

fn sourced(hook: AgentHook) -> AgentHook {
    with_fields(
        &hook,
        json!({
            "_yinz_claude_notifications": yinz_types::agent::claude_notifications::Evidence {
            source: Some(notification_source()),
            ..Default::default()
        },
        }),
    )
}

/// Claude's native root `Stop`, listing the background work still in flight.
fn native_stop(prompt: &str, tasks: &[&str]) -> AgentHook {
    let tasks: Vec<_> = tasks
        .iter()
        .map(|id| serde_json::json!({"id":id, "type":"local_bash", "status":"running"}))
        .collect();
    let raw = serde_json::json!({"hook_event_name":"Stop", "session_id":"conversation",
        "prompt_id":prompt, "background_tasks":tasks});
    let (mut event, _) =
        yinz_agent_runtime::hooks::parse_hook_event("claude", raw.to_string()).unwrap();
    assert!(
        event
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .unwrap()
            .snapshot
    );
    event
        .claude_mut()
        .update_notifications(|evidence| evidence.source = Some(notification_source()));
    event
}

/// Start a prompt whose turn launches background `tasks`.
fn launch_background(
    tasks: &[(&str, &str, &str)],
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    for (task, tool, kind) in tasks {
        report_kind(
            &mut screen,
            "claude",
            native_background_launch(task, tool, kind),
        );
    }
    (screen, messages, writes)
}

/// Covers the screen's binding of a queued notice to the caller's turn. Detecting the
/// queued attachment row and confirming the turn are covered by yinz-process's
/// `queued_notification_*` and `a_queued_notice_keeps_a_registry_ended_turn_complete`.
#[test]
fn a_notification_queued_into_the_running_turn_is_answered_by_that_turn() {
    for queued in [true, false] {
        let (mut screen, messages, _writes) =
            launch_background(&[("bsi01ktyo", "toolu_01Jx9ciai1vWWaWKKUMRgD6t", "Bash")]);
        let status = screen.agent_status_for_test();
        assert!(status.background);
        assert_eq!(status.background_tasks, ["bsi01ktyo"]);
        if queued {
            let mut notice = identified_notice(
                "prompt",
                "bsi01ktyo",
                "toolu_01Jx9ciai1vWWaWKKUMRgD6t",
                "0mwgkinw9-7de56f80",
            );
            notice
                .claude_mut()
                .update_notifications(|evidence| evidence.notice.as_mut().unwrap().queued = true);
            report_kind(&mut screen, "claude", notice);
            // Binding alone is not the answer; the turn is still running.
            assert!(screen.agent_status_for_test().background);
            assert!(replies(&messages, CLIENT).is_empty());
        }
        report_kind(&mut screen, "claude", sourced_stop("prompt", "SUBMITTED"));
        let reply = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::Completed);
        assert_eq!(reply.message.as_deref(), Some("SUBMITTED"));
        // The caller's prompt never became a separate notification turn.
        let status = screen.agent_status_for_test();
        if queued {
            assert!(!status.background);
            assert!(status.background_tasks.is_empty());
            assert_eq!(status.agent.state, AgentState::Idle);
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            let idle = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(idle.outcome, AgentOutcome::Ok);
            assert_eq!(idle.message.as_deref(), Some("SUBMITTED"));
        } else {
            // Without the queued notice (and no snapshot), the identified launch stays
            // pending: the original stuck-lifecycle incident.
            assert!(status.background);
            assert_eq!(status.background_tasks, ["bsi01ktyo"]);
            assert_eq!(status.agent.state, AgentState::Busy);
        }
    }
}

#[test]
fn a_queued_notice_settles_only_its_own_launch() {
    let (mut screen, messages, _writes) = launch_background(&[
        ("done", "done-tool", "Bash"),
        ("running", "running-tool", "Bash"),
    ]);
    let mut notice = identified_notice("prompt", "done", "done-tool", "run-done");
    notice
        .claude_mut()
        .update_notifications(|evidence| evidence.notice.as_mut().unwrap().queued = true);
    report_kind(&mut screen, "claude", notice);
    report_kind(&mut screen, "claude", sourced_stop("prompt", "SUBMITTED"));
    let reply = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply.outcome, AgentOutcome::Completed);
    assert_eq!(reply.message.as_deref(), Some("SUBMITTED"));
    let status = screen.agent_status_for_test();
    assert!(status.background);
    assert_eq!(status.background_tasks, ["running"]);
    assert_eq!(status.agent.state, AgentState::Busy);
}

/// Let a drained obligation's idle reading outlast its grace.
fn outlast_drain_grace(screen: &mut Screen) {
    // Some cases intentionally cancel the provider drain before it is due.
    let now = Instant::now();
    let drain = now
        + screen
            .agents
            .agent_control_deadline_at(now)
            .unwrap_or_default();
    screen.refresh_agent_controls_at(drain);
}

#[test]
fn a_stop_snapshot_drains_absent_tasks_only_with_that_turns_registry_idle() {
    let tasks = [
        ("bash", "bash-tool", "Bash"),
        ("agent", "agent-tool", "Agent"),
    ];
    // Absence followed by the confirming turn's idle registry settles every drained task.
    let (mut screen, messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    let status = screen.agent_status_for_test();
    assert!(status.background, "a snapshot alone settles nothing");
    assert_eq!(status.background_tasks, ["bash", "agent"]);
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    let reply = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply.message.as_deref(), Some("DONE"));
    // One idle reading can precede a notification turn Claude still owes.
    let status = screen.agent_status_for_test();
    assert!(status.background, "the idle reading must outlast its grace");
    assert_eq!(status.background_tasks, ["bash", "agent"]);
    assert_eq!(status.agent.state, AgentState::Busy);
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    outlast_drain_grace(&mut screen);
    let idle = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(idle.outcome, AgentOutcome::Ok);
    assert_eq!(idle.message.as_deref(), Some("DONE"));
    let status = screen.agent_status_for_test();
    assert!(!status.background && status.background_tasks.is_empty());
    assert_eq!(status.agent.state, AgentState::Idle);

    // The registry can read idle before the snapshot arrives.
    let (mut screen, _messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    assert!(screen.agent_status_for_test().background);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    assert!(screen.agent_status_for_test().background);
    outlast_drain_grace(&mut screen);
    assert!(!screen.agent_status_for_test().background);

    // A notification turn submitted within the grace supersedes the idle reading.
    let (mut screen, messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    let reply = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(reply.message.as_deref(), Some("DONE"));
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    let now = Instant::now();
    let original_drain = now + screen.agents.agent_control_deadline_at(now).unwrap();
    report_kind(&mut screen, "claude", task_notification("owed", &["bash"]));
    // Reach the superseded drain deadline without timing out the idle waiter.
    screen.refresh_agent_controls_at(original_drain);
    assert!(replies(&messages, CLIENT).is_empty());
    assert_eq!(
        screen.agent_status_for_test().background_tasks,
        ["bash", "agent"]
    );
    report_kind(&mut screen, "claude", native_stop("owed", &[]));
    report_kind(&mut screen, "claude", sourced_stop("owed", "OWED"));
    assert!(replies(&messages, CLIENT).is_empty());
    outlast_drain_grace(&mut screen);
    let idle = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(idle.outcome, AgentOutcome::Ok);
    assert_eq!(idle.message.as_deref(), Some("OWED"));

    // Absence without idle keeps the work; the turn's background watch later settles it.
    let (mut screen, messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    report_kind(
        &mut screen,
        "claude",
        sourced(claude_stop("prompt", "STARTED", true)),
    );
    let reply = replies(&messages, CLIENT).pop().unwrap();
    assert!(reply.background);
    assert_eq!(reply.background_tasks, ["bash", "agent"]);
    let status = screen.agent_status_for_test();
    assert_eq!(status.background_tasks, ["bash", "agent"]);
    assert_eq!(status.agent.state, AgentState::Busy);
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    assert!(replies(&messages, CLIENT).is_empty());
    report_kind(&mut screen, "claude", sourced(background_idle("prompt")));
    assert!(replies(&messages, CLIENT).is_empty());
    outlast_drain_grace(&mut screen);
    let idle = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(idle.outcome, AgentOutcome::Ok);
    assert_eq!(idle.agents[0].agent.state, AgentState::Idle);
    assert!(!idle.agents[0].background && idle.agents[0].background_tasks.is_empty());

    // A task the snapshot still lists stays pending; only the absent one settles.
    let (mut screen, _messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &["bash"]));
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    outlast_drain_grace(&mut screen);
    let status = screen.agent_status_for_test();
    assert!(status.background);
    assert_eq!(status.background_tasks, ["bash"]);
    assert_eq!(status.agent.state, AgentState::Busy);

    // A later snapshot of the same turn that lists the task again supersedes the drain.
    let (mut screen, _messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    report_kind(
        &mut screen,
        "claude",
        native_stop("prompt", &["bash", "agent"]),
    );
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    outlast_drain_grace(&mut screen);
    assert_eq!(
        screen.agent_status_for_test().background_tasks,
        ["bash", "agent"]
    );

    // A newer turn makes the older turn's snapshot and idleness stale.
    let (mut screen, _messages, _writes) = launch_background(&tasks);
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    report_kind(
        &mut screen,
        "claude",
        sourced(claude_stop("prompt", "STARTED", true)),
    );
    report_kind(&mut screen, "claude", task_notification("next", &["other"]));
    report_kind(&mut screen, "claude", sourced(background_idle("prompt")));
    outlast_drain_grace(&mut screen);
    assert_eq!(
        screen.agent_status_for_test().background_tasks,
        ["bash", "agent"]
    );
    // Its own snapshot and idle can still drain the work.
    report_kind(&mut screen, "claude", native_stop("next", &[]));
    report_kind(&mut screen, "claude", sourced_stop("next", "NEXT"));
    outlast_drain_grace(&mut screen);
    let status = screen.agent_status_for_test();
    assert!(!status.background && status.background_tasks.is_empty());
    assert_eq!(status.agent.state, AgentState::Idle);

    // Another process's snapshot cannot drain this process's launches.
    let (mut screen, _messages, _writes) = launch_background(&tasks);
    let mut foreign = native_stop("prompt", &[]);
    foreign
        .claude_mut()
        .update_notifications(|evidence| evidence.source.as_mut().unwrap().pid = 999);
    report_kind(&mut screen, "claude", foreign);
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    outlast_drain_grace(&mut screen);
    assert_eq!(
        screen.agent_status_for_test().background_tasks,
        ["bash", "agent"]
    );
}

#[test]
fn background_task_ids_are_listed_in_status_json_while_pending() {
    let (mut screen, _messages, _writes) = launch_background(&[
        ("bsi01ktyo", "tool", "Bash"),
        ("agent-1", "agent-tool", "Agent"),
    ]);
    let json = serde_json::to_value(screen.agent_status_for_test()).unwrap();
    assert_eq!(json["background"], true);
    assert_eq!(
        json["background_tasks"],
        serde_json::json!(["bsi01ktyo", "agent-1"])
    );
    report_kind(&mut screen, "claude", native_stop("prompt", &[]));
    report_kind(&mut screen, "claude", sourced_stop("prompt", "DONE"));
    outlast_drain_grace(&mut screen);
    let json = serde_json::to_value(screen.agent_status_for_test()).unwrap();
    assert_eq!(json["background"], false);
    assert_eq!(json["background_tasks"], serde_json::json!([]));
}

#[test]
fn web_agents_slash_commands_use_command_input_and_never_claim_prompt_completion() {
    use yinz_types::agent::control::WebAgentAction;
    for kind in ["codex", "claude", "pi"] {
        for text in [
            "/plan",
            "/review check the diff",
            "/custom:task argument\nmore",
            "/new",
            "/clear",
            "/unknown-command",
        ] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            let request = AgentRequest::WebGuarded {
                pane_id: PANE,
                expected_kind: kind.into(),
                expected_session_id: "conversation".into(),
                action: WebAgentAction::Prompt {
                    text: text.into(),
                    submission_id: "web-command".into(),
                },
            };
            let now = Instant::now();
            screen.agent_control_at(
                request.clone(),
                crate::screen::agent_control::Reply::Client(CLIENT),
                now,
            );
            let marker = finish_paste(&writes);
            assert_eq!(marker, PROMPT_CLEAR_SPACE, "{kind}: {text}");
            // Advance the existing draft-clear protocol, acknowledging each queued write.
            screen.refresh_agent_controls_at(now + Duration::from_millis(1));
            screen.refresh_agent_controls_at(now + Duration::from_secs(1));
            assert_eq!(finish_paste(&writes), [3]);
            screen.refresh_agent_controls_at(now + Duration::from_millis(1001));
            screen.refresh_agent_controls_at(now + Duration::from_secs(2));
            screen.refresh_agent_controls_at(now + Duration::from_millis(2001));
            let input_writes: Vec<_> = writes
                .try_iter()
                .filter_map(|(instruction, _)| {
                    if let PtyWriteInstruction::Write(bytes, _, completion) = instruction {
                        Some((bytes, completion))
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(
                input_writes.len(),
                1,
                "command and arguments share one write receipt"
            );
            let (input, mut completion) = input_writes.into_iter().next().unwrap();
            let input_failed = text.starts_with("/custom:");
            if input_failed {
                completion
                    .as_mut()
                    .unwrap()
                    .set_error_message("command input write failed".into());
            }
            drop(completion);
            let (typed, args) =
                yinz_types::agent::control::web_slash_input(kind, None, text).unwrap();
            let expected = if args.is_empty() {
                typed
            } else {
                [typed, b"\x1b[200~".to_vec(), args, b"\x1b[201~".to_vec()].concat()
            };
            assert_eq!(input, expected, "{kind}: {text}");
            assert!(replies(&messages, CLIENT).is_empty());
            screen.refresh_agent_controls_at(now + Duration::from_millis(2002));
            if input_failed {
                let response = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Failed);
                assert!(response
                    .message
                    .unwrap()
                    .contains("command input write failed"));
                screen.refresh_agent_controls_at(now + Duration::from_secs(3));
                assert!(
                    finish_paste(&writes).is_empty(),
                    "failed input must not be submitted"
                );
                screen.agent_control(request, CLIENT);
                assert_eq!(
                    replies(&messages, CLIENT).pop().unwrap().outcome,
                    AgentOutcome::Failed
                );
                assert!(finish_paste(&writes).is_empty());
                continue;
            }
            screen.refresh_agent_controls_at(now + Duration::from_secs(3));
            let write_failed = text == "/unknown-command";
            if write_failed {
                for (instruction, _) in writes.try_iter() {
                    if let PtyWriteInstruction::Write(bytes, _, Some(mut completion)) = instruction
                    {
                        assert_eq!(bytes, b"\r");
                        completion.set_error_message("submit writer failed".into());
                    }
                }
            } else {
                assert_eq!(finish_paste(&writes), b"\r");
            }
            assert!(
                replies(&messages, CLIENT).is_empty(),
                "must wait for submit write completion"
            );
            // Reset/select commands can change identity before the submit-write receipt.
            let switches = matches!(text, "/new" | "/clear");
            if switches {
                let mut changed = hook("SessionStart");
                changed.envelope.session_id = Some("replacement".into());
                report_kind(&mut screen, kind, changed);
                screen.invalidate_agent_lifecycle(PANE, "conversation_changed");
            } else {
                // A dialog/prompt hook must not turn command delivery into Submitted.
                report_kind(&mut screen, kind, hook("UserPromptSubmit"));
            }
            screen.refresh_agent_controls_at(now + Duration::from_millis(3001));
            let response = replies(&messages, CLIENT).pop().unwrap();
            assert_eq!(
                response.outcome,
                if write_failed {
                    AgentOutcome::Failed
                } else {
                    AgentOutcome::CommandSent
                },
                "{kind}: {text}"
            );
            assert!(!response.acknowledged);
            assert_eq!(response.submission_id.as_deref(), Some("web-command"));
            assert!(response.message.unwrap().contains(if write_failed {
                "submit writer failed"
            } else {
                "not verified"
            }));
            if !switches {
                screen.agent_control(request, CLIENT);
                let retry = replies(&messages, CLIENT).pop().unwrap();
                assert_eq!(
                    retry.outcome,
                    if write_failed {
                        AgentOutcome::Failed
                    } else {
                        AgentOutcome::CommandSent
                    }
                );
                assert!(finish_paste(&writes).is_empty());
            }
        }
    }
}

#[test]
fn web_agents_command_delivery_blocks_recovery() {
    use crate::screen::agent_control::Reply;
    use yinz_types::agent::control::WebAgentAction;

    for kind in ["codex", "claude", "pi"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        let request = AgentRequest::WebGuarded {
            pane_id: PANE,
            expected_kind: kind.into(),
            expected_session_id: "conversation".into(),
            action: WebAgentAction::Prompt {
                text: "/plan".into(),
                submission_id: "web-command".into(),
            },
        };
        let now = Instant::now();
        screen.agent_control_at(request.clone(), Reply::Client(CLIENT), now);
        assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
        // Complete draft clearing before testing the command delivery itself.
        screen.refresh_agent_controls_at(now + Duration::from_millis(1));
        screen.refresh_agent_controls_at(now + Duration::from_secs(1));
        assert_eq!(finish_paste(&writes), [3]);
        screen.refresh_agent_controls_at(now + Duration::from_millis(1001));
        screen.refresh_agent_controls_at(now + Duration::from_secs(2));
        screen.refresh_agent_controls_at(now + Duration::from_millis(2001));
        let input_writes: Vec<_> = writes
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyWriteInstruction::Write(bytes, _, completion) => Some((bytes, completion)),
                _ => None,
            })
            .collect();
        assert_eq!(input_writes.len(), 1);
        let (input, completion) = input_writes.into_iter().next().unwrap();
        assert_eq!(input, b"/plan");
        assert!(completion.is_some());

        let reject_recovery = |screen: &mut Screen, at| {
            for recovery in [recover(), interrupted_recover()] {
                screen.agent_control_at(recovery, Reply::Client(ClientId::new(2)), at);
                let response = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(response.outcome, AgentOutcome::Rejected, "{kind}");
                assert!(response.message.unwrap().contains("in flight"));
            }
            assert!(replies(&messages, CLIENT).is_empty());
        };
        // Keep the input receipt alive so recovery races with a pending write.
        reject_recovery(&mut screen, now + Duration::from_millis(2001));
        drop(completion);
        screen.refresh_agent_controls_at(now + Duration::from_millis(2002));
        assert!(finish_paste(&writes).is_empty());
        // The input is written, but the delayed submit key is still pending.
        reject_recovery(&mut screen, now + Duration::from_millis(2002));
        screen.refresh_agent_controls_at(now + Duration::from_secs(3));
        assert_eq!(finish_paste(&writes), b"\r");
        screen.refresh_agent_controls_at(now + Duration::from_millis(3001));
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::CommandSent, "{kind}");
        assert_eq!(response.submission_id.as_deref(), Some("web-command"));

        // The durable result also remains successful, without resubmitting input.
        screen.agent_control_at(request, Reply::Client(CLIENT), now + Duration::from_secs(4));
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::CommandSent
        );
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn web_agents_command_retry_does_not_execute_twice_and_guards_still_apply() {
    use yinz_types::agent::control::WebAgentAction;
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let request = AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: "conversation".into(),
        action: WebAgentAction::Prompt {
            text: "/plan".into(),
            submission_id: "web-command".into(),
        },
    };
    let now = Instant::now();
    screen.agent_control_at(
        request.clone(),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    finish_paste(&writes);
    screen.agent_control(request.clone(), CLIENT);
    let retry = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(retry.outcome, AgentOutcome::TimedOut);
    assert!(finish_paste(&writes).is_empty());
    // Replacing a target before dispatch is still rejected without input.
    let mut wrong = request.clone();
    if let AgentRequest::WebGuarded { expected_kind, .. } = &mut wrong {
        *expected_kind = "claude".into();
    }
    screen.agent_control(wrong, CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn web_agents_unsupported_slash_commands_fail_without_writing_input() {
    use yinz_types::agent::control::WebAgentAction;
    for kind in ["agy", "muse"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control(
            AgentRequest::WebGuarded {
                pane_id: PANE,
                expected_kind: kind.into(),
                expected_session_id: "conversation".into(),
                action: WebAgentAction::Prompt {
                    text: "/plan something".into(),
                    submission_id: "unsupported".into(),
                },
            },
            CLIENT,
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.outcome, AgentOutcome::Rejected);
        assert!(response.message.unwrap().contains("unsupported"));
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn web_agents_snapshot_annotation_pane_lifetime() {
    let (mut screen, _held, _writes) = setup("codex");
    let set = |screen: &mut Screen, value: Option<&str>| {
        screen
            .update_pane_metadata(PANE, "swamp.issue".into(), value.map(Into::into))
            .unwrap();
    };
    let snapshot = |screen: &mut Screen| {
        web_agents_snapshot(screen)
            .into_iter()
            .find(|a| a.pane.id == PANE)
    };
    report(&mut screen, hook("SessionStart"));
    set(&mut screen, Some("first"));
    let original = snapshot(&mut screen).unwrap();
    let tab = screen.tab_containing_pane_mut(PANE).unwrap();
    let mut command = tab.pane_run_command(PANE).unwrap();
    tab.hold_pane(PANE, Some(0), false, command.clone());
    *command.args.last_mut().unwrap() = "claude".into();
    screen.run_command_in_pane_with_id(TerminalId::new(7), command.clone(), false);
    let spawned = snapshot(&mut screen).unwrap();
    assert_eq!(spawned.pane.process.agent.as_ref().unwrap().kind, "claude");
    assert!(spawned
        .pane
        .process
        .agent
        .as_ref()
        .unwrap()
        .session_id
        .is_none());
    assert_eq!(spawned.pane.metadata["swamp.issue"], "first");
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("SessionStart")),
            json!({
                "session_id": "second",
            }),
        ),
    );
    let reported = snapshot(&mut screen).unwrap();
    assert_ne!(reported.run, original.run);
    assert_eq!(
        reported
            .pane
            .process
            .agent
            .as_ref()
            .unwrap()
            .session_id
            .as_deref(),
        Some("second")
    );
    assert_eq!(reported.pane.metadata, original.pane.metadata);
    set(&mut screen, Some("updated"));
    assert_eq!(
        snapshot(&mut screen).unwrap().pane.metadata["swamp.issue"],
        "updated"
    );
    set(&mut screen, None);
    assert!(snapshot(&mut screen).unwrap().pane.metadata.is_empty());
    set(&mut screen, Some("removed-with-pane"));
    screen.close_pane_explicitly(PANE, None);
    assert!(snapshot(&mut screen).is_none());
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .new_pane(
            PANE,
            None,
            Some(Run::Command(command)),
            false,
            true,
            NewPanePlacement::default(),
            Some(CLIENT),
            None,
        )
        .unwrap();
    assert!(snapshot(&mut screen).unwrap().pane.metadata.is_empty());
    set(&mut screen, Some("fresh"));
    assert_eq!(
        snapshot(&mut screen).unwrap().pane.metadata["swamp.issue"],
        "fresh"
    );
}

fn text_prompt(id: &str, text: &str, wait: bool) -> AgentRequest {
    let mut request = identified_prompt(id, wait);
    if let AgentRequest::Prompt { prompt, .. } = &mut request {
        *prompt = text.into();
    }
    request
}

/// Deliver a prompt, press Enter, and let it time out before any acknowledgement.
fn time_out_unacknowledged(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    id: &str,
    text: &str,
) {
    screen.agent_control_with_clear(text_prompt(id, text, true), CLIENT, writes);
    assert_eq!(
        finish_paste(writes),
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    );
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(writes), b"\r");
    screen.refresh_agent_controls_at(now + Duration::from_secs(31));
    let timeout = replies(messages, CLIENT).pop().unwrap();
    assert_eq!(timeout.outcome, AgentOutcome::TimedOut);
    assert!(!timeout.acknowledged);
}

pub(super) fn submit_hook(text: &str, prompt_id: &str) -> AgentHook {
    with_fields(
        &(hook("UserPromptSubmit")),
        json!({
            "prompt": text,
            "prompt_id": prompt_id,
        }),
    )
}

#[test]
fn superseding_prompt_survives_the_old_prompts_late_submit() {
    for old_first in [true, false] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");
        assert_eq!(
            screen.agent_status_for_test().not_ready_reason,
            Some(NotReadyReason::PendingSubmission)
        );

        let client = ClientId::new(2);
        screen.agent_control_with_clear(text_prompt("new", "other", false), client, &writes);
        assert!(
            replies(&messages, client).is_empty(),
            "different text is admitted"
        );
        assert_eq!(finish_paste(&writes), b"\x1b[200~other\x1b[201~");

        let hooks = [
            submit_hook("review", "old-p"),
            submit_hook("other", "new-p"),
        ];
        let ordered: Vec<_> = if old_first {
            hooks.into_iter().collect()
        } else {
            hooks.into_iter().rev().collect()
        };
        for submit in ordered {
            let new = submit.prompt_text() == Some("other");
            report_kind(&mut screen, "claude", submit);
            let answers = replies(&messages, client);
            if new {
                assert_eq!(answers.len(), 1, "{old_first}");
                assert_eq!(answers[0].outcome, AgentOutcome::Submitted);
                assert!(answers[0].acknowledged);
            } else {
                assert!(
                    answers.is_empty(),
                    "the old prompt's acceptance must not interrupt the new one ({old_first})"
                );
            }
        }
        report_kind(
            &mut screen,
            "claude",
            claude_stop("old-p", "old answer", false),
        );
        screen.agent_control(wait_submission("old"), ClientId::new(3));
        let old = replies(&messages, ClientId::new(3)).pop().unwrap();
        assert_eq!(old.outcome, AgentOutcome::Completed, "{old_first}");
        assert_eq!(old.message.as_deref(), Some("old answer"));
        assert!(old.acknowledged);
    }
}

#[test]
fn identical_text_is_refused_while_an_unconfirmed_submission_exists() {
    for kind in ["codex", "claude"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");

        let client = ClientId::new(2);
        screen.agent_control_with_clear(text_prompt("again", "review", true), client, &writes);
        let refused = replies(&messages, client).pop().unwrap();
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{kind}");
        assert_eq!(refused.unconfirmed_submission.as_deref(), Some("old"));
        assert!(
            refused.message.as_deref().unwrap().contains("same text"),
            "{:?}",
            refused.message
        );
        assert!(finish_paste(&writes).is_empty(), "nothing is written");

        screen.agent_control_with_clear(text_prompt("next", "other", true), client, &writes);
        assert!(replies(&messages, client).is_empty(), "{kind}");
        assert_eq!(finish_paste(&writes), b"\x1b[200~other\x1b[201~");
        // The superseded claim no longer blocks; the same text still cannot be told apart.
        screen.agent_control_with_clear(
            text_prompt("third", "review", true),
            ClientId::new(3),
            &writes,
        );
        let refused = replies(&messages, ClientId::new(3)).pop().unwrap();
        assert_eq!(refused.unconfirmed_submission.as_deref(), Some("old"));
    }
}

#[test]
fn settled_agent_releases_an_unconfirmed_claim_after_quiet() {
    for case in ["settled", "no-report", "input-after-report", "busy"] {
        let (mut screen, messages, writes) = setup("claude");
        report_kind(&mut screen, "claude", hook("SessionStart"));
        time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");
        match case {
            "no-report" => {},
            "busy" => report_kind(&mut screen, "claude", submit_hook("unrelated", "other-p")),
            // Another turn ran and ended after the claim's input: a non-matching submit,
            // which cannot acknowledge the claim, then its Stop.
            _ => {
                report_kind(&mut screen, "claude", submit_hook("unrelated", "other-p"));
                report_kind(&mut screen, "claude", claude_stop("other-p", "done", false));
            },
        }
        if case == "input-after-report" {
            screen.agent_write_for_test();
        }
        let reported = Instant::now();
        if case == "settled" {
            // The only pending wake is the settling proof, one quiet period after the Stop.
            let wake = screen.agents.agent_control_deadline_at(reported).unwrap();
            assert!(
                wake <= RECOVER_QUIET_FOR_TEST && wake > RECOVER_QUIET_FOR_TEST / 2,
                "{wake:?}"
            );
        }
        screen.refresh_agent_controls_at(reported + Duration::from_secs(2));
        assert_eq!(
            screen.agent_status_for_test().not_ready_reason,
            Some(NotReadyReason::PendingSubmission),
            "{case}: still claimed before the quiet period"
        );
        screen.refresh_agent_controls_at(reported + Duration::from_secs(4));
        if case == "settled" {
            assert_ne!(
                screen.agent_status_for_test().not_ready_reason,
                Some(NotReadyReason::PendingSubmission)
            );
            screen.agent_control(wait_submission("old"), ClientId::new(3));
            let result = replies(&messages, ClientId::new(3)).pop().unwrap();
            assert_eq!(result.outcome, AgentOutcome::Interrupted);
            assert!(
                result
                    .message
                    .as_deref()
                    .unwrap()
                    .starts_with("Unconfirmed:"),
                "{:?}",
                result.message
            );
            screen.agent_control_with_clear(
                text_prompt("again", "review", true),
                ClientId::new(2),
                &writes,
            );
            assert!(replies(&messages, ClientId::new(2)).is_empty());
            assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
        } else {
            assert_eq!(
                screen.agent_status_for_test().not_ready_reason,
                Some(NotReadyReason::PendingSubmission),
                "{case}: no settling proof"
            );
        }
    }
}

const RECOVER_QUIET_FOR_TEST: Duration = Duration::from_secs(3);

#[test]
fn held_prompt_is_released_once_the_steering_prompt_ahead_of_it_is_submitted() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control_with_clear(steering_prompt("one"), ClientId::new(2), &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~steer\x1b[201~");
    let mut held = text_prompt("two", "second", true);
    if let AgentRequest::Prompt {
        expected_session_id,
        ..
    } = &mut held
    {
        *expected_session_id = Some("conversation".into());
    }
    screen.agent_control(held, ClientId::new(3));
    assert!(replies(&messages, ClientId::new(3)).is_empty(), "held");
    assert!(
        finish_paste(&writes).is_empty(),
        "nothing is written while held"
    );
    screen.agent_control(
        AgentRequest::WebGuarded {
            pane_id: PANE,
            expected_kind: "claude".into(),
            expected_session_id: "conversation".into(),
            action: yinz_types::agent::control::WebAgentAction::SubmissionStatus {
                submission_id: "two".into(),
            },
        },
        ClientId::new(4),
    );
    let status = replies(&messages, ClientId::new(4)).pop().unwrap();
    assert!(
        status
            .message
            .as_deref()
            .unwrap()
            .contains("queued behind submission one"),
        "{:?}",
        status.message
    );

    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert!(replies(&messages, ClientId::new(3)).is_empty());
    assert_eq!(finish_paste(&writes), b"\r\x1b[200~second\x1b[201~");
    report_kind(&mut screen, "claude", submit_hook("second", "two"));
    report_kind(
        &mut screen,
        "claude",
        claude_stop("two", "second answer", false),
    );
    let done = replies(&messages, ClientId::new(3)).pop().unwrap();
    assert_eq!(done.outcome, AgentOutcome::Completed);
    assert_eq!(done.message.as_deref(), Some("second answer"));
}

#[test]
fn held_prompt_is_refused_when_its_queue_time_runs_out() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    let mut held = text_prompt("held", "other", true);
    if let AgentRequest::Prompt { timeout_ms, .. } = &mut held {
        *timeout_ms = 10_000;
    }
    screen.agent_control(held, ClientId::new(2));
    assert!(replies(&messages, ClientId::new(2)).is_empty());
    // Finish the blocker's Enter so its delivery wake cannot satisfy the bound below.
    let delivered = Instant::now();
    screen.refresh_agent_controls_at(delivered);
    screen.refresh_agent_controls_at(delivered + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    // The held prompt wakes when 5s of its 10s remain.
    let wake = screen
        .agents
        .agent_control_deadline_at(Instant::now())
        .unwrap();
    assert!(
        wake <= Duration::from_secs(5) && wake > Duration::from_secs(4),
        "{wake:?}"
    );
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_millis(5_100));
    let refused = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
    assert_eq!(refused.submission_id.as_deref(), Some("held"));
    assert!(
        refused.message.as_deref().unwrap().contains("queue time"),
        "{:?}",
        refused.message
    );
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn a_held_prompt_behind_a_longer_lived_one_is_refused_when_its_own_time_runs_out() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    for (client, id, timeout) in [(2, "first", 60_000), (3, "second", 10_000)] {
        let mut held = text_prompt(id, id, true);
        if let AgentRequest::Prompt { timeout_ms, .. } = &mut held {
            *timeout_ms = timeout;
        }
        screen.agent_control(held, ClientId::new(client));
        assert!(replies(&messages, ClientId::new(client)).is_empty(), "{id}");
    }
    let delivered = Instant::now();
    screen.refresh_agent_controls_at(delivered);
    screen.refresh_agent_controls_at(delivered + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    let expired = Instant::now() + Duration::from_millis(5_100);
    screen.refresh_agent_controls_at(expired);
    let refused = replies(&messages, ClientId::new(3)).pop().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
    assert_eq!(refused.submission_id.as_deref(), Some("second"));
    assert!(
        replies(&messages, ClientId::new(2)).is_empty(),
        "the longer-lived head is still held"
    );
    // The expired prompt no longer holds the wake deadline in the past.
    let wake = screen.agents.agent_control_deadline_at(expired).unwrap();
    assert!(wake > Duration::from_secs(1), "{wake:?}");
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn held_prompts_are_cancelled_without_writing() {
    for cause in ["input", "replacement", "overflow", "retry"] {
        let (mut screen, messages, writes) = setup("codex");
        report(&mut screen, hook("SessionStart"));
        screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
        finish_paste(&writes);
        screen.agent_control(text_prompt("held", "other", true), ClientId::new(2));
        assert!(replies(&messages, ClientId::new(2)).is_empty(), "{cause}");
        match cause {
            "input" => {
                screen.agent_write_for_test();
                writes.try_iter().for_each(drop);
                screen.refresh_agent_controls();
                let refused = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(refused.outcome, AgentOutcome::Rejected);
                assert!(refused
                    .message
                    .as_deref()
                    .unwrap()
                    .contains("terminal input"));
                assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
            },
            "replacement" => {
                let mut replacement = hook("SessionStart");
                replacement.envelope.session_id = Some("replacement".into());
                report(&mut screen, replacement);
                let refused = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(refused.outcome, AgentOutcome::TargetChanged);
                assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
            },
            "overflow" => {
                for index in 0..7 {
                    screen.agent_control(
                        text_prompt(&format!("more-{index}"), "other", true),
                        ClientId::new(3),
                    );
                }
                assert!(replies(&messages, ClientId::new(3)).is_empty());
                screen.agent_control(text_prompt("ninth", "other", true), ClientId::new(4));
                let refused = replies(&messages, ClientId::new(4)).pop().unwrap();
                assert_eq!(refused.outcome, AgentOutcome::Rejected);
                assert!(refused
                    .message
                    .as_deref()
                    .unwrap()
                    .contains("already queued"));
            },
            "retry" => {
                screen.agent_control(text_prompt("held", "other", true), ClientId::new(3));
                let replaced = replies(&messages, ClientId::new(2)).pop().unwrap();
                assert_eq!(replaced.outcome, AgentOutcome::StatusUnavailable);
                assert!(replies(&messages, ClientId::new(3)).is_empty());
                screen.agent_control(text_prompt("held", "changed", true), ClientId::new(4));
                let refused = replies(&messages, ClientId::new(4)).pop().unwrap();
                assert_eq!(refused.outcome, AgentOutcome::Rejected);
            },
            _ => unreachable!(),
        }
        assert!(
            writes
                .try_iter()
                .all(|(instruction, _)| !matches!(instruction, PtyWriteInstruction::Write(..))),
            "{cause}"
        );
    }
}

#[test]
fn web_discard_releases_only_an_unconfirmed_claim() {
    let discard = |id: &str, session: &str| AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: "codex".into(),
        expected_session_id: session.into(),
        action: yinz_types::agent::control::WebAgentAction::DiscardUnconfirmed {
            submission_id: id.into(),
        },
    };
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");

    screen.agent_control(discard("old", "wrong"), ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::TargetChanged
    );
    screen.agent_control(discard("missing", "conversation"), ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::StatusUnavailable
    );

    // While a newer prompt awaits acknowledgement the old one cannot be discarded.
    screen.agent_control_with_clear(text_prompt("new", "other", true), ClientId::new(3), &writes);
    finish_paste(&writes);
    screen.agent_control(discard("old", "conversation"), ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Rejected
    );
    screen.agent_control(discard("new", "conversation"), ClientId::new(2));
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::StatusUnavailable,
        "a live claim is never discarded"
    );
    report(&mut screen, submit_hook("other", "prompt"));
    report(&mut screen, hook("Stop"));
    assert_eq!(
        replies(&messages, ClientId::new(3)).pop().unwrap().outcome,
        AgentOutcome::Completed
    );

    screen.agent_control(discard("old", "conversation"), ClientId::new(2));
    let discarded = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(discarded.outcome, AgentOutcome::Ok);
    assert_eq!(discarded.submission_id.as_deref(), Some("old"));
    assert!(
        finish_paste(&writes).is_empty(),
        "discarding writes nothing"
    );
    screen.agent_control(wait_submission("old"), ClientId::new(4));
    let old = replies(&messages, ClientId::new(4)).pop().unwrap();
    assert_eq!(old.outcome, AgentOutcome::Interrupted);
    assert!(old.message.as_deref().unwrap().starts_with("Discarded"));
    // A claim that already ended is reported as gone, never as its recorded outcome, so
    // clients drop their discard offer.
    screen.agent_control(discard("old", "conversation"), ClientId::new(2));
    let again = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(again.outcome, AgentOutcome::StatusUnavailable);
    assert!(
        again
            .message
            .as_deref()
            .unwrap()
            .contains("already ended as interrupted"),
        "{:?}",
        again.message
    );

    screen.agent_control_with_clear(
        text_prompt("again", "review", true),
        ClientId::new(5),
        &writes,
    );
    assert!(
        replies(&messages, ClientId::new(5)).is_empty(),
        "identical text is admitted"
    );
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
}

#[test]
fn a_held_prompt_refused_unsent_does_not_block_closing_the_completed_turn() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    screen.agent_control(timed_prompt("held", "other", 6_000), ClientId::new(2));
    assert!(replies(&messages, ClientId::new(2)).is_empty(), "held");
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(2));
    let refused = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let completed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(completed.outcome, AgentOutcome::Completed);
    close_completed(&mut screen, &completed.submission_id.unwrap());
    let closed = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(closed.outcome, AgentOutcome::Ok, "{closed:?}");
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn settling_keeps_a_superseded_claim_while_the_newer_prompt_awaits_acknowledgement() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");
    let client = ClientId::new(2);
    screen.agent_control_with_clear(text_prompt("new", "other", false), client, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~other\x1b[201~");
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    // A report after both writes (Claude repeats SessionStart once per hook registration),
    // then idle quiet, while the newer prompt is unacknowledged.
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(4));
    assert!(replies(&messages, client).is_empty());
    // The old prompt's late acceptance still belongs to its own claim.
    report_kind(&mut screen, "claude", submit_hook("review", "old-p"));
    assert!(
        replies(&messages, client).is_empty(),
        "the old prompt's acceptance must not interrupt the newer prompt"
    );
    report_kind(&mut screen, "claude", submit_hook("other", "new-p"));
    let submitted = replies(&messages, client).pop().unwrap();
    assert_eq!(submitted.outcome, AgentOutcome::Submitted);
}

#[test]
fn a_prompt_being_prepared_blocks_identical_text_and_discarding() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");
    screen.agent_control(text_prompt("prep", "other", true), ClientId::new(3));
    assert!(
        screen.clearing_draft(PANE),
        "the newer prompt is being prepared"
    );
    screen.agent_control(
        AgentRequest::WebGuarded {
            pane_id: PANE,
            expected_kind: "codex".into(),
            expected_session_id: "conversation".into(),
            action: yinz_types::agent::control::WebAgentAction::DiscardUnconfirmed {
                submission_id: "old".into(),
            },
        },
        ClientId::new(2),
    );
    assert_eq!(
        replies(&messages, ClientId::new(2))[0].outcome,
        AgentOutcome::Rejected,
        "a prompt still being prepared awaits acknowledgement"
    );
    // Identical text is refused at once instead of waiting behind the preparation.
    screen.agent_control(text_prompt("same", "review", true), ClientId::new(4));
    let refused = replies(&messages, ClientId::new(4)).pop().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert_eq!(refused.unconfirmed_submission.as_deref(), Some("old"));
}

#[test]
fn input_during_an_in_flight_write_cancels_every_held_prompt() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    // The prompt's paste stays in flight while its completion is held.
    let in_flight: Vec<_> = writes.try_iter().collect();
    assert!(!in_flight.is_empty());
    for (id, client) in [("first", ClientId::new(2)), ("second", ClientId::new(3))] {
        screen.agent_control(text_prompt(id, "other", true), client);
        assert!(replies(&messages, client).is_empty(), "{id} is held");
    }
    screen.agent_write_for_test();
    screen.refresh_agent_controls();
    drop(in_flight);
    screen.refresh_agent_controls();
    screen.refresh_agent_controls();
    for client in [ClientId::new(2), ClientId::new(3)] {
        let refused = replies(&messages, client).pop().unwrap();
        assert_eq!(refused.outcome, AgentOutcome::Rejected);
        assert!(
            refused
                .message
                .as_deref()
                .unwrap()
                .contains("terminal input"),
            "{:?}",
            refused.message
        );
        assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
    }
    assert!(
        writes.try_iter().all(|(instruction, _)| !matches!(
            instruction,
            PtyWriteInstruction::Write(bytes, ..) if bytes.starts_with(b"\x1b[200~")
        )),
        "nothing is pasted over the person's input"
    );
}

#[test]
fn a_reset_refused_for_activity_does_not_offer_the_unconfirmed_claim() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    time_out_unacknowledged(&mut screen, &messages, &writes, "old", "review");
    report_kind(&mut screen, "claude", submit_hook("unrelated", "other-p"));
    screen.agent_control_with_clear(
        text_prompt("busy", "/clear", true),
        ClientId::new(2),
        &writes,
    );
    let busy = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(busy.outcome, AgentOutcome::Rejected);
    assert_eq!(busy.unconfirmed_submission, None, "{busy:?}");
    report_kind(&mut screen, "claude", claude_stop("other-p", "done", false));
    screen.agent_control_with_clear(
        text_prompt("idle", "/clear", true),
        ClientId::new(3),
        &writes,
    );
    let blocked = replies(&messages, ClientId::new(3)).pop().unwrap();
    assert_eq!(blocked.outcome, AgentOutcome::Rejected);
    assert_eq!(blocked.unconfirmed_submission.as_deref(), Some("old"));
}

fn timed_prompt(id: &str, text: &str, timeout: u64) -> AgentRequest {
    let mut request = text_prompt(id, text, true);
    if let AgentRequest::Prompt {
        timeout_ms,
        expected_session_id,
        ..
    } = &mut request
    {
        *timeout_ms = timeout;
        *expected_session_id = Some("conversation".into());
    }
    request
}

#[test]
fn a_dialog_before_the_blocker_is_submitted_keeps_the_held_prompt() {
    let (mut screen, messages, writes) = setup("claude");
    report_kind(&mut screen, "claude", hook("SessionStart"));
    screen.agent_control_with_clear(identified_prompt("parent", true), CLIENT, &writes);
    finish_paste(&writes);
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    draft_frame(&mut screen, "claude", "", 0, Instant::now());
    screen.agent_control_with_clear(steering_prompt("one"), ClientId::new(2), &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~steer\x1b[201~");
    screen.agent_control(timed_prompt("two", "second", 30_000), ClientId::new(3));
    assert!(replies(&messages, ClientId::new(3)).is_empty(), "held");
    // The running turn asks for permission before the steering prompt's Enter is due.
    report_kind(
        &mut screen,
        "claude",
        with_fields(
            &(hook("Notification")),
            json!({
                "permission_mode": "auto",
                "notification_type": "permission_prompt",
                "message": "Allow Bash?",
            }),
        ),
    );
    assert_eq!(
        screen
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap()
            .state,
        AgentState::Waiting
    );
    screen.refresh_agent_controls();
    assert!(
        replies(&messages, ClientId::new(3)).is_empty(),
        "a dialog before the blocker is submitted does not refuse the held prompt"
    );
    assert!(
        finish_paste(&writes).is_empty(),
        "nothing is written while held"
    );
    report_kind(&mut screen, "claude", hook("PostToolUse"));
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert!(replies(&messages, ClientId::new(3)).is_empty());
    assert_eq!(
        finish_paste(&writes),
        b"\r\x1b[200~second\x1b[201~",
        "the held prompt is released after the blocker's Enter"
    );
}

#[test]
fn a_released_prompt_whose_preparation_fails_keeps_later_held_prompts() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(text_prompt("old", "review", true), CLIENT, &writes);
    assert_eq!(finish_paste(&writes), b"\x1b[200~review\x1b[201~");
    screen.agent_control(timed_prompt("first", "first", 60_000), ClientId::new(2));
    screen.agent_control(timed_prompt("second", "second", 300_000), ClientId::new(3));
    assert!(
        replies(&messages, ClientId::new(2)).is_empty(),
        "first is held"
    );
    assert!(
        replies(&messages, ClientId::new(3)).is_empty(),
        "second is held"
    );
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    // The blocker times out unacknowledged, so the first held prompt is released past it.
    screen.refresh_agent_controls_at(now + Duration::from_secs(31));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::TimedOut
    );
    assert!(screen.clearing_draft(PANE), "first is being prepared");
    let marker = finish_paste(&writes);
    assert_eq!(marker, PROMPT_CLEAR_SPACE);
    // Its preparation runs out of time before any later pass saw it.
    screen.refresh_agent_controls_at(now + Duration::from_secs(62));
    let first = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(
        first.prompt_delivery,
        Some(PromptDelivery::NotSent),
        "{first:?}"
    );
    // Yinz's own marker is not a person's input, so the second prompt is released next.
    assert!(
        replies(&messages, ClientId::new(3)).is_empty(),
        "{:?}",
        replies(&messages, ClientId::new(3))
    );
    assert!(screen.clearing_draft(PANE), "second is being prepared");
}

#[test]
fn a_prompt_behind_a_pending_reset_is_refused_at_once() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(text_prompt("reset", "/new", true), CLIENT, &writes);
    finish_paste(&writes);
    screen.agent_control(timed_prompt("after", "next", 30_000), ClientId::new(2));
    let refused = replies(&messages, ClientId::new(2)).pop().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::Rejected, "{refused:?}");
    assert_eq!(
        refused.agents[0].not_ready_reason,
        Some(NotReadyReason::PendingSubmission)
    );
}

pub(super) const PROBE: &str = "screen-probe";
pub(super) const PROBE_COMMAND: &str = "screen-runner";

pub(super) fn probe_registry(mode: &str) -> Vec<yinz_types::agent::provider::AgentProvider> {
    use yinz_types::agent::provider::{AgentInput, AgentProvider};
    let mut provider = AgentProvider {
        kind: PROBE.into(),
        executable: "/opt/screen-executable".into(),
        aliases: vec![PROBE_COMMAND.into()],
        input: Some(AgentInput {
            paste_prefix: "Probe: ".into(),
            newline: "\r".into(),
            clear_key: "Ctrl u".into(),
            submit_key: "Ctrl j".into(),
            submit_delay_ms: 375,
            ..Default::default()
        }),
        ..Default::default()
    };
    match mode {
        "missing" => return vec![],
        "alias" | "basename" => {
            provider.kind = "screen-foreign".into();
            if mode == "alias" {
                provider.aliases.push(PROBE.into());
            } else {
                provider.executable = format!("/opt/{PROBE}");
            }
        },
        "status" => provider.input = None,
        "exact" => {},
        _ => unreachable!(),
    }
    provider.validate().unwrap();
    vec![provider]
}

pub(super) fn check_probe(screen: &Screen, mode: &str) {
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.kind, PROBE);
    assert_eq!(status.agent.state, AgentState::Idle);
    assert_eq!(status.agent.session_id.as_deref(), Some("conversation"));
    assert!(status.status_available);
    let readiness = status.readiness.unwrap();
    assert!(readiness.lifecycle_matches && readiness.bracketed_paste);
    let (command, failures) = match mode {
        "missing" => (None, vec!["unsupported_kind", "command_mismatch"]),
        "alias" | "basename" => (
            Some("screen-foreign"),
            vec!["unsupported_kind", "command_mismatch"],
        ),
        "status" => (Some(PROBE), vec!["unsupported_kind"]),
        "exact" => (Some(PROBE), vec![]),
        _ => unreachable!(),
    };
    assert_eq!(readiness.command_kind.as_deref(), command);
    assert_eq!(readiness.failures(), failures);
    assert_eq!(status.ready, mode == "exact");
}

pub(super) fn finish_probe(
    screen: &mut Screen,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    text: &str,
) {
    let now = Instant::now();
    assert_eq!(
        finish_paste(writes),
        format!("Probe: \x1b[200~{text}\x1b[201~").as_bytes()
    );
    for offset in [0, 374, 375, 500] {
        screen.refresh_agent_controls_at(now + Duration::from_millis(offset));
        assert_eq!(
            finish_paste(writes),
            if offset == 375 { vec![10] } else { vec![] }
        );
    }
}

#[test]
fn recorded_kind_controls_direct_and_parked_prompts() {
    use yinz_types::agent::provider::with_snapshot;
    for mode in ["missing", "alias", "basename", "status", "exact"] {
        let providers = probe_registry(mode);
        with_snapshot(&providers, || {
            let (mut screen, messages, writes) = setup(PROBE_COMMAND);
            report_kind(&mut screen, PROBE, hook("SessionStart"));
            check_probe(&screen, mode);
            screen.agent_control_with_clear(
                text_prompt("direct", "review\ncode", false),
                CLIENT,
                &writes,
            );
            if mode == "exact" {
                finish_probe(&mut screen, &writes, "review\rcode");
                report_kind(
                    &mut screen,
                    PROBE,
                    submit_hook("Probe: review\rcode", "direct"),
                );
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Submitted
                );
            } else {
                screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(2));
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::StatusUnavailable
                );
                assert!(finish_paste(&writes).is_empty());
                if mode == "status" {
                    screen.agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
                    assert_eq!(finish_paste(&writes), b"x");
                }
            }
        });
        let (mut screen, messages, writes) = with_snapshot(&probe_registry("exact"), || {
            let (mut screen, messages, writes) = setup(PROBE_COMMAND);
            report_kind(&mut screen, PROBE, hook("SessionStart"));
            check_probe(&screen, "exact");
            screen.agent_control_with_clear(text_prompt("first", "first", false), CLIENT, &writes);

            screen.agent_control(
                text_prompt("second", "second\nline", false),
                ClientId::new(2),
            );
            assert!(replies(&messages, ClientId::new(2)).is_empty());
            // Keep the writer completion outstanding until both hooks have arrived.
            report_kind(&mut screen, PROBE, submit_hook("Probe: first", "first"));
            let stop = hook("Stop");
            let HookOutcome::Reported(idle) = hook_outcome(PROBE, &stop) else {
                unreachable!()
            };
            queue_report(
                &mut screen,
                TerminalId::new(7),
                PROBE,
                stop,
                AgentReportState::Set(idle),
            );
            assert_eq!(finish_paste(&writes), b"Probe: \x1b[200~first\x1b[201~");
            (screen, messages, writes)
        });
        with_snapshot(&providers, || {
            screen.refresh_agent_controls();
            assert_eq!(
                replies(&messages, CLIENT)[0].outcome,
                AgentOutcome::Submitted
            );
            let now = Instant::now();
            if mode == "exact" {
                assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
                screen.refresh_agent_controls_at(now + Duration::from_millis(300));
                assert_eq!(finish_paste(&writes), vec![21]);
                for offset in [600, 900] {
                    screen.refresh_agent_controls_at(now + Duration::from_millis(offset));
                }
                finish_probe(&mut screen, &writes, "second\rline");
                report_kind(
                    &mut screen,
                    PROBE,
                    submit_hook("Probe: second\rline", "second"),
                );
            } else {
                check_probe(&screen, mode);
                screen.refresh_agent_controls_at(now + Duration::from_secs(2));
                assert!(finish_paste(&writes).is_empty());
            }
            let response = replies(&messages, ClientId::new(2)).pop().unwrap();
            assert_eq!(response.submission_id.as_deref(), Some("second"));
            assert_eq!(
                response.outcome,
                if mode == "exact" {
                    AgentOutcome::Submitted
                } else {
                    AgentOutcome::StatusUnavailable
                }
            );
        });
    }
}

/// The prompt editor as each provider draws it while a turn runs.
fn working_frame(screen: &mut Screen, kind: &str, text: &str) {
    let columns = screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(PANE)
        .unwrap()
        .get_content_columns();
    let rule = "─".repeat(columns);
    let cyan = |row: &str| format!("\x1b[38;5;6m{row}\x1b[m");
    let cursor = text.chars().count() + 1;
    let frame = match kind {
        "codex" => format!(
            "• Working (3s • esc to interrupt)\r\n\r\n› {text}\r\n\r\n  GPT-6.2-Sol low · /work\r\n  {}\x1b[3;{}H",
            if text.is_empty() { "← for agents · ? for shortcuts" } else { "tab to queue message" },
            cursor + 2
        ),
        "pi" => {
            let label = "── ⠹ Working ";
            let top = format!("{label}{}", "─".repeat(columns - label.chars().count()));
            format!(
                "running\r\n\r\n{}\r\n{text}\r\n{}\r\n/work\r\n0% (openai) gpt-5.5\x1b[4;{cursor}H",
                cyan(&top),
                cyan(&rule)
            )
        },
        "claude" => format!(
            "running\r\n\r\n{rule}\r\n❯ {text}\r\n{rule}\r\n  auto mode on\x1b[4;{}H",
            cursor + 2
        ),
        "muse" => format!(
            "running\r\n\r\n{rule}\r\n❯ {text}\r\n{rule}\r\n  muse\x1b[4;{}H",
            cursor + 2
        ),
        _ => format!(
            "running\r\n\r\n{rule}\r\n> {text}\r\n{rule}\r\n  esc to cancel\x1b[4;{}H",
            cursor + 2
        ),
    };
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(
            TerminalId::new(7),
            format!("\x1b[2J\x1b[H{frame}\x1b[?25h").into_bytes(),
        )
        .unwrap();
}

fn working(
    kind: &str,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    let (mut screen, messages, writes) = setup(kind);
    report_kind(&mut screen, kind, hook("SessionStart"));
    report_kind(
        &mut screen,
        kind,
        submit_hook("typed by a person", "running"),
    );
    working_frame(&mut screen, kind, "");
    writes.try_iter().for_each(drop);
    (screen, messages, writes)
}

fn opened_dialog(kind: &str) -> AgentHook {
    if kind == "claude" {
        claude_permission_prompt()
    } else {
        hook("PermissionRequest")
    }
}

fn web_prompt(kind: &str, id: &str, text: &str) -> AgentRequest {
    AgentRequest::WebGuarded {
        pane_id: PANE,
        expected_kind: kind.into(),
        expected_session_id: "conversation".into(),
        action: yinz_types::agent::control::WebAgentAction::Prompt {
            text: text.into(),
            submission_id: id.into(),
        },
    }
}

/// Send one web prompt to a working agent and return its answer and every byte written.
fn steer(
    screen: &mut Screen,
    messages: &CapturedClientMessages,
    writes: &Receiver<(PtyWriteInstruction, ErrorContext)>,
    request: AgentRequest,
) -> (Option<AgentResponse>, Vec<u8>) {
    let client = ClientId::new(5);
    let start = Instant::now();
    screen.agent_control_at(
        request,
        crate::screen::agent_control::Reply::Client(client),
        start,
    );
    let mut written = finish_paste(writes);
    for step in 1..=20 {
        screen.refresh_agent_controls_at(start + Duration::from_millis(step * 250));
        written.extend(finish_paste(writes));
    }
    (replies(messages, client).pop(), written)
}

#[test]
fn a_working_agent_receives_web_prompts_without_a_clear_key() {
    for kind in ["claude", "codex", "pi", "muse", "agy"] {
        let (mut screen, messages, writes) = working(kind);
        assert_eq!(pane_state(&screen), AgentState::Busy, "{kind}");
        for (id, text) in [("one", "first"), ("two", "second"), ("three", "second")] {
            let (answer, written) =
                steer(&mut screen, &messages, &writes, web_prompt(kind, id, text));
            let answer = answer.unwrap_or_else(|| panic!("{kind}: no answer to {id}"));
            assert_eq!(answer.outcome, AgentOutcome::Steered, "{kind}: {answer:?}");
            assert!(!answer.acknowledged);
            assert_eq!(answer.submission_id.as_deref(), Some(id));
            assert_eq!(
                written,
                format!("\x1b[200~{text}\x1b[201~\r").into_bytes(),
                "{kind}: exactly the text and Enter"
            );
        }
        let (retry, written) = steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt(kind, "one", "first"),
        );
        assert_eq!(retry.unwrap().outcome, AgentOutcome::Steered, "{kind}");
        assert!(written.is_empty(), "{kind}: a retry never resends");
    }
}

#[test]
fn a_working_agents_draft_is_cleared_only_behind_the_marker() {
    for kind in ["codex", "pi"] {
        let (mut screen, messages, writes) = working(kind);
        working_frame(&mut screen, kind, "draft");
        let (answer, written) = steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt(kind, "one", "first"),
        );
        assert_eq!(answer.unwrap().outcome, AgentOutcome::Steered, "{kind}");
        assert_eq!(
            written,
            [PROMPT_CLEAR_SPACE, &[3], b"\x1b[200~first\x1b[201~\r"].concat(),
            "{kind}"
        );
    }
}

/// Claude interrupts its turn on Ctrl-C whatever its editor holds.
#[test]
fn a_working_claudes_draft_is_killed_line_by_line_until_it_is_gone() {
    // The draft is gone after this many writes, or never seen to go.
    for (gone_after, expected) in [(1, 1), (3, 3), (usize::MAX, 8)] {
        let (mut screen, messages, writes) = working("claude");
        working_frame(&mut screen, "claude", "draft");
        let client = ClientId::new(5);
        let start = Instant::now();
        screen.agent_control_at(
            web_prompt("claude", "one", "first"),
            crate::screen::agent_control::Reply::Client(client),
            start,
        );
        let mut written = finish_paste(&writes);
        let mut kills = 0;
        for tick in 1..=80 {
            screen.refresh_agent_controls_at(start + Duration::from_millis(tick * 100));
            let bytes = finish_paste(&writes);
            if bytes == kill_lines() {
                kills += 1;
                if kills == gone_after {
                    working_frame(&mut screen, "claude", "");
                }
            }
            written.extend(bytes);
        }
        assert_eq!(kills, expected);
        assert_eq!(
            written,
            [
                PROMPT_CLEAR_SPACE,
                &kill_lines().repeat(expected),
                b"\x1b[200~first\x1b[201~\r"
            ]
            .concat(),
            "gone after {gone_after}"
        );
        assert_eq!(
            replies(&messages, client).pop().unwrap().outcome,
            AgentOutcome::Steered
        );
    }
}

/// Claude 2.1.354 reports text taken up mid-turn under the running turn's prompt ID, and
/// repeats every hook once per registration.
#[test]
fn claude_steers_are_acknowledged_under_the_running_turn() {
    let (mut screen, messages, writes) = working("claude");
    for (id, text) in [("one", "first"), ("two", "second"), ("three", "second")] {
        steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt("claude", id, text),
        )
        .0
        .unwrap();
    }
    for text in ["first", "first", "second", "second"] {
        report_kind(&mut screen, "claude", submit_hook(text, "running"));
    }
    report_kind(&mut screen, "claude", claude_stop("running", "done", false));
    let mut outcome = |id: &str| {
        screen.agent_control(
            AgentRequest::WebGuarded {
                pane_id: PANE,
                expected_kind: "claude".into(),
                expected_session_id: "conversation".into(),
                action: yinz_types::agent::control::WebAgentAction::SubmissionStatus {
                    submission_id: id.into(),
                },
            },
            CLIENT,
        );
        replies(&messages, CLIENT).pop().unwrap().outcome
    };
    assert_eq!(outcome("one"), AgentOutcome::Completed);
    assert_eq!(outcome("two"), AgentOutcome::Completed);
    // A second copy of the same text cannot be told from a repeated hook.
    assert_eq!(outcome("three"), AgentOutcome::Steered);
}

#[test]
fn late_acknowledgements_credit_steered_prompts_in_order() {
    let (mut screen, messages, writes) = working("codex");
    for (id, text) in [("one", "same"), ("two", "same"), ("three", "other")] {
        steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt("codex", id, text),
        )
        .0
        .unwrap();
    }
    let status = |screen: &mut Screen, id: &str| {
        screen.agent_control(
            AgentRequest::WebGuarded {
                pane_id: PANE,
                expected_kind: "codex".into(),
                expected_session_id: "conversation".into(),
                action: yinz_types::agent::control::WebAgentAction::SubmissionStatus {
                    submission_id: id.into(),
                },
            },
            CLIENT,
        );
        replies(&messages, CLIENT).pop().unwrap()
    };
    // Codex accepts every steer under the running turn.
    let accepted = |text: &str| submit_hook(text, "running");
    for (text, outcomes) in [
        ("typed in the terminal", [AgentOutcome::Steered; 3]),
        (
            "same",
            [
                AgentOutcome::Submitted,
                AgentOutcome::Steered,
                AgentOutcome::Steered,
            ],
        ),
        (
            "same",
            [
                AgentOutcome::Submitted,
                AgentOutcome::Submitted,
                AgentOutcome::Steered,
            ],
        ),
        ("other", [AgentOutcome::Submitted; 3]),
    ] {
        report(&mut screen, accepted(text));
        for (id, outcome) in ["one", "two", "three"].into_iter().zip(outcomes) {
            let answer = status(&mut screen, id);
            assert_eq!(answer.outcome, outcome, "{id} after {text}: {answer:?}");
        }
    }
    report(
        &mut screen,
        with_fields(&hook("Stop"), json!({"prompt_id": "running"})),
    );
    for id in ["one", "two", "three"] {
        assert_eq!(
            status(&mut screen, id).outcome,
            AgentOutcome::Completed,
            "{id}"
        );
    }
}

#[test]
fn an_unacknowledged_steer_ends_once_the_agent_settles() {
    // agy merges queued messages into one turn, so no hook matches either of them.
    let (mut screen, messages, writes) = working("agy");
    for id in ["one", "two"] {
        steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt("agy", id, "same"),
        )
        .0
        .unwrap();
    }
    report_kind(&mut screen, "agy", submit_hook("same\nsame", "merged"));
    let mut stop = with_fields(&hook("Stop"), json!({"prompt_id": "merged"}));
    stop.agy_mut().turn_complete = (Some(true)).into();
    report_kind(&mut screen, "agy", stop);
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(10));
    let status = screen.agent_status_for_test();
    assert_eq!(status.agent.state, AgentState::Idle);
    assert_ne!(
        status.not_ready_reason,
        Some(NotReadyReason::PendingSubmission)
    );
    screen.agent_control(wait_submission("one"), CLIENT);
    let settled = replies(&messages, CLIENT).pop().unwrap();
    assert_eq!(settled.outcome, AgentOutcome::Steered);
    assert!(settled
        .message
        .unwrap()
        .contains("settled without reporting"));
    let (retry, written) = steer(
        &mut screen,
        &messages,
        &writes,
        web_prompt("agy", "one", "same"),
    );
    assert_eq!(retry.unwrap().outcome, AgentOutcome::Steered);
    assert!(written.is_empty(), "a retry after settling never resends");
}

#[test]
fn an_unacknowledged_steer_is_not_ended_or_credited_by_the_next_idle_prompt() {
    let (mut screen, messages, writes) = working("muse");
    let observer = ClientId::new(2);
    screen.agent_control(text_prompt("one", "same", true), observer);
    assert_eq!(finish_paste(&writes), b"\x1b[200~same\x1b[201~");
    let now = Instant::now();
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    assert_eq!(finish_paste(&writes), b"\r");
    // Muse never reports text taken up during a turn.
    report_kind(&mut screen, "muse", hook("Stop"));
    assert_eq!(pane_state(&screen), AgentState::Idle);
    screen.agent_control_with_clear(text_prompt("two", "same", true), CLIENT, &writes);
    finish_paste(&writes);
    screen.refresh_agent_controls();
    assert!(
        replies(&messages, observer).is_empty(),
        "preparing the next prompt is not input that interrupts the steer"
    );
    report_kind(&mut screen, "muse", submit_hook("same", "next"));
    assert!(screen.agent_status_for_test().ready);
    report_kind(&mut screen, "muse", hook("Stop"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
    assert!(
        replies(&messages, observer).is_empty(),
        "the later turn belongs to the prompt that started it"
    );
}

#[test]
fn an_idle_claude_with_queued_text_never_receives_ctrl_c() {
    let (mut screen, messages, writes) = working("claude");
    steer(
        &mut screen,
        &messages,
        &writes,
        web_prompt("claude", "one", "first"),
    )
    .0
    .unwrap();
    // Claude reports the end of its turn before it takes up the queued text.
    report_kind(&mut screen, "claude", claude_stop("running", "done", false));
    assert_eq!(pane_state(&screen), AgentState::Idle);
    working_frame(&mut screen, "claude", "draft");
    let now = Instant::now();
    screen.agent_control_at(
        web_prompt("claude", "two", "second"),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
    screen.refresh_agent_controls_at(now + Duration::from_millis(250));
    assert_eq!(finish_paste(&writes), kill_lines());
}

#[test]
fn a_worker_wait_does_not_keep_an_unacknowledged_steer_forever() {
    let (mut screen, messages, writes) = working("codex");
    steer(
        &mut screen,
        &messages,
        &writes,
        web_prompt("codex", "one", "first"),
    )
    .0
    .unwrap();
    for name in ["PermissionRequest", "PostToolUse"] {
        let mut worker = hook(name);
        worker.envelope.agent_id = (Some("worker".into())).into();
        report(&mut screen, worker);
    }
    report(&mut screen, hook("Stop"));
    assert_eq!(pane_state(&screen), AgentState::Idle);
    screen.refresh_agent_controls_at(Instant::now() + Duration::from_secs(10));
    screen.agent_control(wait_submission("one"), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Steered
    );
}

#[test]
fn a_retry_of_a_held_web_command_takes_over_its_reply() {
    let (mut screen, messages, writes) = working("codex");
    let now = Instant::now();
    let send = |screen: &mut Screen, id: &str, text: &str, client: ClientId| {
        screen.agent_control_at(
            web_prompt("codex", id, text),
            crate::screen::agent_control::Reply::Client(client),
            now,
        );
    };
    send(&mut screen, "one", "first", CLIENT);
    send(&mut screen, "two", "/compact", ClientId::new(2));
    send(&mut screen, "two", "/compact", ClientId::new(3));
    assert!(replies(&messages, ClientId::new(3)).is_empty(), "held");
    assert!(replies(&messages, ClientId::new(2))[0]
        .message
        .as_deref()
        .unwrap()
        .contains("still queued"));
    let mut written = finish_paste(&writes);
    for step in 1..=20 {
        screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
        written.extend(finish_paste(&writes));
    }
    assert_eq!(
        replies(&messages, ClientId::new(3)).pop().unwrap().outcome,
        AgentOutcome::CommandSent
    );
    assert_eq!(written, b"\x1b[200~first\x1b[201~\r/compact\r");
}

#[test]
fn typing_in_the_terminal_does_not_block_later_prompts() {
    for kind in ["codex", "claude", "pi", "muse", "agy"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        screen.agent_control_with_clear(text_prompt("one", "review", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, kind, submit_hook("review", "running"));
        screen.agent_write_for_test();
        screen.refresh_agent_controls();
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Interrupted
        );
        finish_paste(&writes);
        working_frame(&mut screen, kind, "");
        let (answer, written) = steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt(kind, "two", "more"),
        );
        assert_eq!(answer.unwrap().outcome, AgentOutcome::Steered, "{kind}");
        assert!(written.ends_with(b"\x1b[200~more\x1b[201~\r"), "{kind}");
    }
}

#[test]
fn a_dialog_that_opens_after_the_paste_never_receives_enter() {
    for kind in ["codex", "claude", "pi", "muse", "agy"] {
        let (mut screen, messages, writes) = working(kind);
        let client = ClientId::new(5);
        screen.agent_control_with_clear(web_prompt(kind, "one", "first"), client, &writes);
        let now = Instant::now();
        for step in 1..=8 {
            if finish_paste(&writes).ends_with(b"\x1b[200~first\x1b[201~") {
                break;
            }
            assert!(step < 8, "{kind}: the text is never pasted");
            screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
        }
        report_kind(&mut screen, kind, opened_dialog(kind));
        assert_eq!(pane_state(&screen), AgentState::Waiting, "{kind}");
        for step in 1..=8 {
            screen.refresh_agent_controls_at(now + Duration::from_secs(2 + step));
            assert!(finish_paste(&writes).is_empty(), "{kind}");
        }
        assert_eq!(
            replies(&messages, client).pop().unwrap().outcome,
            AgentOutcome::Interrupted,
            "{kind}"
        );
    }
}

#[test]
fn a_waiting_agent_is_steered_only_through_its_visible_editor() {
    for kind in ["codex", "claude", "pi", "muse"] {
        for editor in [true, false] {
            let (mut screen, messages, writes) = working(kind);
            report_kind(&mut screen, kind, opened_dialog(kind));
            assert_eq!(pane_state(&screen), AgentState::Waiting, "{kind}");
            if !editor {
                screen
                    .core
                    .tabs
                    .get_mut(&TabId::new(0))
                    .unwrap()
                    .handle_pty_bytes(
                        TerminalId::new(7),
                        b"\x1b[2J\x1b[HAllow Bash?\r\n> 1. Yes\r\n  2. No".to_vec(),
                    )
                    .unwrap();
            }
            let later = Instant::now() + Duration::from_secs(2);
            let client = ClientId::new(5);
            screen.agent_control_at(
                web_prompt(kind, "one", "first"),
                crate::screen::agent_control::Reply::Client(client),
                later,
            );
            let mut written = finish_paste(&writes);
            for step in 1..=8 {
                screen.refresh_agent_controls_at(later + Duration::from_millis(step * 250));
                written.extend(finish_paste(&writes));
            }
            let answer = replies(&messages, client).pop().unwrap();
            if editor {
                assert_eq!(answer.outcome, AgentOutcome::Steered, "{kind}: {answer:?}");
                assert_eq!(written, b"\x1b[200~first\x1b[201~\r", "{kind}");
            } else {
                assert_eq!(answer.outcome, AgentOutcome::Rejected, "{kind}");
                assert!(written.is_empty(), "{kind}");
            }
        }
    }
}

#[test]
fn a_wait_reported_just_now_may_still_hide_its_dialog() {
    let (mut screen, messages, writes) = working("codex");
    report(&mut screen, hook("PermissionRequest"));
    screen.agent_control(web_prompt("codex", "one", "first"), CLIENT);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Rejected
    );
    assert!(finish_paste(&writes).is_empty());
}

#[test]
fn web_commands_reach_a_working_agent_and_cli_resets_do_not() {
    for kind in ["codex", "claude", "pi"] {
        for text in ["/compact", "/clear", "/new"] {
            let (mut screen, messages, writes) = working(kind);
            // An earlier steer nobody acknowledged does not hold the command back.
            steer(
                &mut screen,
                &messages,
                &writes,
                web_prompt(kind, "one", "first"),
            )
            .0
            .unwrap();
            let (answer, written) = steer(
                &mut screen,
                &messages,
                &writes,
                web_prompt(kind, "two", text),
            );
            assert_eq!(
                answer.unwrap().outcome,
                AgentOutcome::CommandSent,
                "{kind}: {text}"
            );
            assert!(written.ends_with(b"\r"), "{kind}: {text}");
        }
        let (mut screen, messages, writes) = working(kind);
        let reset = if kind == "claude" { "/clear" } else { "/new" };
        screen.agent_control(text_prompt("reset", reset, true), CLIENT);
        let refused = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{kind}");
        assert!(finish_paste(&writes).is_empty());
    }
}

#[test]
fn a_prompt_sent_while_a_command_is_prepared_follows_it() {
    let (mut screen, messages, writes) = working("codex");
    let now = Instant::now();
    screen.agent_control_at(
        web_prompt("codex", "one", "/compact"),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    let mut written = finish_paste(&writes);
    screen.agent_control_at(
        web_prompt("codex", "two", "next"),
        crate::screen::agent_control::Reply::Client(ClientId::new(2)),
        now,
    );
    for step in 1..=20 {
        screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
        written.extend(finish_paste(&writes));
    }
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::CommandSent
    );
    assert_eq!(
        replies(&messages, ClientId::new(2)).pop().unwrap().outcome,
        AgentOutcome::Steered
    );
    assert_eq!(written, b"/compact\r\x1b[200~next\x1b[201~\r");
}

#[test]
fn a_turn_that_starts_while_the_draft_is_cleared_does_not_stop_the_prompt() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let now = Instant::now();
    draft_frame(&mut screen, "codex", "draft", 5, now);
    screen.agent_control_at(
        web_prompt("codex", "one", "first"),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert_eq!(finish_paste(&writes), PROMPT_CLEAR_SPACE);
    report(&mut screen, submit_hook("typed by a person", "running"));
    let mut written = Vec::new();
    for step in 1..=12 {
        screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
        written.extend(finish_paste(&writes));
    }
    assert_eq!(written, b"\x03\x1b[200~first\x1b[201~\r");
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Steered
    );
}

#[test]
fn an_idle_wait_covers_text_the_agent_has_yet_to_take_up() {
    for taken_up in [true, false] {
        let (mut screen, messages, writes) = working("claude");
        steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt("claude", "one", "first"),
        )
        .0
        .unwrap();
        // Claude reports the end of its turn before it takes up the queued text.
        report_kind(&mut screen, "claude", claude_stop("running", "old", false));
        assert_eq!(pane_state(&screen), AgentState::Idle);
        screen.agent_control(wait(AgentState::Idle), CLIENT);
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "the queued text may still start a turn"
        );
        assert!(screen
            .agents
            .agent_control_deadline_at(Instant::now())
            .is_some_and(|wake| wake <= RECOVER_QUIET_FOR_TEST));
        if taken_up {
            report_kind(&mut screen, "claude", submit_hook("first", "next"));
            assert!(replies(&messages, CLIENT).is_empty());
            report_kind(&mut screen, "claude", claude_stop("next", "new", false));
            screen.refresh_agent_controls();
        } else {
            screen.refresh_agent_controls_at(Instant::now() + RECOVER_QUIET_FOR_TEST);
        }
        let idle = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(idle.outcome, AgentOutcome::Ok);
        assert_eq!(
            idle.message.as_deref(),
            Some(if taken_up { "new" } else { "old" })
        );
    }
}

#[test]
fn a_failed_submit_key_is_never_reported_as_steered() {
    let (mut screen, messages, writes) = working("codex");
    let now = Instant::now();
    screen.agent_control_at(
        web_prompt("codex", "one", "first"),
        crate::screen::agent_control::Reply::Client(CLIENT),
        now,
    );
    assert_eq!(finish_paste(&writes), b"\x1b[200~first\x1b[201~");
    screen.refresh_agent_controls_at(now);
    screen.refresh_agent_controls_at(now + Duration::from_millis(600));
    for (instruction, _) in writes.try_iter() {
        if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
            completion.set_error_message("test writer failure".into());
        }
    }
    screen.refresh_agent_controls_at(now + Duration::from_millis(700));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Failed
    );
    let (retry, written) = steer(
        &mut screen,
        &messages,
        &writes,
        web_prompt("codex", "one", "first"),
    );
    assert_eq!(retry.unwrap().outcome, AgentOutcome::Rejected);
    assert!(written.is_empty());
}

#[test]
fn a_retry_after_the_agent_took_the_text_up_reports_it_submitted() {
    let (mut screen, messages, writes) = working("codex");
    let request = || web_prompt("codex", "one", "first");
    steer(&mut screen, &messages, &writes, request()).0.unwrap();
    report(&mut screen, submit_hook("first", "running"));
    for finished in [false, true] {
        if finished {
            report(&mut screen, hook("Stop"));
        }
        let (retry, written) = steer(&mut screen, &messages, &writes, request());
        let retry = retry.unwrap();
        assert_eq!(retry.outcome, AgentOutcome::Submitted);
        assert!(retry.acknowledged);
        assert!(written.is_empty(), "a retry never resends");
    }
}

#[test]
fn a_working_agent_whose_editor_cannot_be_read_gets_no_clear_key() {
    for kind in ["codex", "pi", "muse"] {
        let (mut screen, messages, writes) = working(kind);
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"\x1b[2J\x1b[Htranscript".to_vec())
            .unwrap();
        let (answer, written) = steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt(kind, "one", "first"),
        );
        assert_eq!(answer.unwrap().outcome, AgentOutcome::Steered, "{kind}");
        assert_eq!(written, b"\x1b[200~first\x1b[201~\r", "{kind}");
    }
}

/// A skill or template command joins the running turn and is reported like other text.
#[test]
fn a_command_taken_up_mid_turn_does_not_interrupt_an_accepted_prompt() {
    for kind in ["codex", "pi"] {
        let (mut screen, messages, writes) = working(kind);
        let mut request = steering_prompt("one");
        if let AgentRequest::Prompt { prompt, wait, .. } = &mut request {
            *prompt = "first".into();
            *wait = true;
        }
        let start = Instant::now();
        screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(CLIENT),
            start,
        );
        finish_paste(&writes);
        for step in 1..=4 {
            screen.refresh_agent_controls_at(start + Duration::from_millis(step * 250));
            finish_paste(&writes);
        }
        report_kind(&mut screen, kind, submit_hook("first", "running"));
        let (answer, _) = steer(
            &mut screen,
            &messages,
            &writes,
            web_prompt(kind, "two", "/skill:review"),
        );
        assert_eq!(answer.unwrap().outcome, AgentOutcome::CommandSent, "{kind}");
        report_kind(&mut screen, kind, submit_hook("/skill:review", "running"));
        assert!(
            replies(&messages, CLIENT).is_empty(),
            "{kind}: the accepted prompt is still running"
        );
        report_kind(&mut screen, kind, hook("Stop"));
        assert_eq!(
            replies(&messages, CLIENT).pop().unwrap().outcome,
            AgentOutcome::Completed,
            "{kind}"
        );
    }
}

#[test]
fn no_prompt_is_held_behind_a_web_command_that_resets_the_conversation() {
    for (kind, reset) in [("claude", "/clear"), ("codex", "/new"), ("pi", "/new")] {
        // Empty and filled editors take different paths to delivery.
        for draft in ["", "draft"] {
            let (mut screen, messages, writes) = working(kind);
            working_frame(&mut screen, kind, draft);
            let now = Instant::now();
            for (id, text, client) in [("one", reset, 1), ("two", "next", 2)] {
                screen.agent_control_at(
                    web_prompt(kind, id, text),
                    crate::screen::agent_control::Reply::Client(ClientId::new(client)),
                    now,
                );
            }
            let refused = replies(&messages, ClientId::new(2)).pop();
            let refused = refused.unwrap_or_else(|| panic!("held: {kind} {draft:?}"));
            assert_eq!(refused.outcome, AgentOutcome::Rejected, "{kind} {draft:?}");
            let mut written = finish_paste(&writes);
            // The drawn draft never changes, so Claude's is killed as often as Yinz allows.
            for step in 1..=60 {
                screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
                written.extend(finish_paste(&writes));
            }
            assert_eq!(
                replies(&messages, ClientId::new(1)).pop().unwrap().outcome,
                AgentOutcome::CommandSent,
                "{kind} {draft:?}"
            );
            assert!(
                written.ends_with(format!("{reset}\r").as_bytes()),
                "{kind} {draft:?}"
            );
        }
    }
}

#[test]
fn a_later_turn_resolves_an_interrupted_one() {
    let (mut screen, messages, writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(text_prompt("one", "first", true), CLIENT, &writes);
    finish_paste(&writes);
    let turn = |name: &str, text: Option<&str>, turn: &str| {
        with_fields(&hook(name), json!({ "prompt": text, "turn_id": turn }))
    };
    report(&mut screen, turn("UserPromptSubmit", Some("first"), "a"));
    report(&mut screen, turn("Interrupt", None, "a"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Interrupted
    );
    assert_eq!(
        screen.agent_status_for_test().not_ready_reason,
        Some(NotReadyReason::UnresolvedTurn)
    );
    screen.agent_control_with_clear(text_prompt("two", "second", true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, turn("UserPromptSubmit", Some("second"), "b"));
    report(&mut screen, turn("Stop", None, "b"));
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Completed
    );
    assert_eq!(screen.agent_status_for_test().not_ready_reason, None);
    screen.agent_control(wait(AgentState::Idle), CLIENT);
    screen.refresh_agent_controls();
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
}

#[test]
fn no_prompt_is_held_behind_a_web_reset_that_is_itself_held() {
    for (kind, reset) in [("claude", "/clear"), ("codex", "/new"), ("pi", "/new")] {
        let (mut screen, messages, writes) = working(kind);
        let now = Instant::now();
        for (id, text, client) in [("one", "first", 1), ("two", reset, 2), ("three", "next", 3)] {
            screen.agent_control_at(
                web_prompt(kind, id, text),
                crate::screen::agent_control::Reply::Client(ClientId::new(client)),
                now,
            );
        }
        assert!(replies(&messages, ClientId::new(2)).is_empty(), "{kind}");
        let refused = replies(&messages, ClientId::new(3)).pop();
        let refused = refused.unwrap_or_else(|| panic!("held: {kind}"));
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{kind}");
        let mut written = finish_paste(&writes);
        for step in 1..=60 {
            screen.refresh_agent_controls_at(now + Duration::from_millis(step * 250));
            written.extend(finish_paste(&writes));
        }
        assert_eq!(
            replies(&messages, ClientId::new(2)).pop().unwrap().outcome,
            AgentOutcome::CommandSent,
            "{kind}"
        );
        assert!(written.ends_with(format!("{reset}\r").as_bytes()), "{kind}");
    }
}

#[test]
fn a_dialog_answer_is_recorded_beside_an_unacknowledged_steer() {
    for kind in ["claude", "codex", "pi", "muse", "agy"] {
        for steered in [false, true] {
            let (mut screen, messages, writes) = setup(kind);
            report_kind(&mut screen, kind, hook("SessionStart"));
            working_frame(&mut screen, kind, "");
            let (_, _) = steer(
                &mut screen,
                &messages,
                &writes,
                web_prompt(kind, "work", "task"),
            );
            report_kind(&mut screen, kind, submit_hook("task", "running"));
            assert_eq!(pane_state(&screen), AgentState::Busy, "{kind}");
            if steered {
                let (answer, _) = steer(
                    &mut screen,
                    &messages,
                    &writes,
                    web_prompt(kind, "steer", "also"),
                );
                assert_eq!(answer.unwrap().outcome, AgentOutcome::Steered, "{kind}");
            }
            report_kind(&mut screen, kind, opened_dialog(kind));
            assert_eq!(pane_state(&screen), AgentState::Waiting, "{kind}");
            screen.agent_control(send_keys(vec![BareKey::Enter]), CLIENT);
            assert_eq!(
                replies(&messages, CLIENT).pop().unwrap().outcome,
                AgentOutcome::Ok
            );
            screen.agent_control(wait(AgentState::Idle), CLIENT);
            screen.refresh_agent_controls();
            assert!(
                replies(&messages, CLIENT).is_empty(),
                "{kind} steered={steered}: the answered dialog must not end the wait"
            );
        }
    }
}

#[path = "agent_mid_turn_providers.rs"]
mod mid_turn_providers;

#[test]
fn session_usage_tracks_only_the_live_plugin_conversation() {
    const KIND: &str = "screen-session-usage-test";
    let _provider = super::plugin_background::Provider::new(KIND, 70_106, None);
    let (mut screen, _messages, _writes) = setup(KIND);
    let (sender, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let plugin = PluginId::new(99);
    screen
        .core
        .background_plugin_subscriptions
        .insert((plugin, CLIENT), HashSet::from([EventType::PaneUpdate]));
    screen.generate_and_report_tab_state().unwrap();
    let start = |id| with_fields(&hook("SessionStart"), json!({"session_id":id}));
    report_kind(&mut screen, KIND, start("one"));
    let other = TerminalId::new(1);
    let second = with_fields(&start("two"), json!({"session_usage":{"total_tokens":99}}));
    let HookOutcome::Reported(agent) = hook_outcome(KIND, &second) else {
        panic!()
    };
    queue_report(
        &mut screen,
        other,
        KIND,
        second,
        AgentReportState::Set(agent),
    );
    let snapshot = |screen: &Screen, pane| {
        let local = screen.get_pane_info(pane).unwrap().process.session_usage;
        let cached = screen.core.peer_sessions_cache[&screen.core.session_name]
            .panes
            .panes
            .values()
            .flatten()
            .find(|p| p.id == pane)
            .unwrap();
        assert_eq!(local, cached.process.session_usage);
        local
    };
    let usage = |total| {
        flat_hook(
            json!({"hook_event_name":"Usage","session_id":"one","session_usage":{"total_tokens":total}}),
        )
    };
    let priced = flat_hook(
        json!({"hook_event_name":"Usage","session_id":"one","session_usage":{
        "total_tokens":10,"cost":{"micros":50,"currency":"USD","estimated":false}}}),
    );
    let before = screen.get_pane_info(PANE).unwrap().process.agent;
    report_kind(&mut screen, KIND, priced.clone());
    assert_eq!(snapshot(&screen, PANE).unwrap().cost.unwrap().micros, 50);
    report_kind(&mut screen, KIND, usage(20));
    assert_eq!(screen.get_pane_info(PANE).unwrap().process.agent, before);
    let expected = usage(20).session_usage().cloned();
    assert!(expected.is_some());
    for event in [
        usage(20),
        priced.clone(),
        with_fields(&usage(30), json!({"agent_id":"child"})),
        with_fields(&usage(40), json!({"session_id":"two"})),
        with_fields(&usage(50), json!({"archive_only":true})),
        with_fields(&hook("UserPromptSubmit"), json!({"session_id":"one"})),
        with_fields(&start("one"), json!({"source":"compact"})),
        with_fields(&start("one"), json!({"source":"resume"})),
    ] {
        report_kind(&mut screen, KIND, event);
        assert_eq!(snapshot(&screen, PANE), expected);
    }
    report_kind(&mut screen, KIND, start("replacement"));
    report_kind(&mut screen, KIND, usage(60));
    assert!(snapshot(&screen, PANE).is_none());
    assert_eq!(
        snapshot(&screen, PaneId::Terminal(other))
            .unwrap()
            .total_tokens,
        99
    );
    screen.toggle_command_palette(CLIENT);
    let live = screen
        .live_palette_agents()
        .into_iter()
        .find(|live| live.pane.id == PANE)
        .unwrap();
    screen.open_palette_history(CLIENT, Some(live), None);
    let replacement = |event: &AgentHook| with_fields(event, json!({"session_id":"replacement"}));
    let priced = replacement(&priced);
    let stale = with_fields(
        &hook("Stop"),
        json!({"session_id":"one","session_usage":{
        "total_tokens":1,"cost":{"micros":1,"currency":"USD","estimated":false}}}),
    );
    let delayed = |fields| (with_fields(&stale, fields), priced.session_usage().cloned());
    let mut published = vec![];
    for (event, expected) in [
        (priced.clone(), priced.session_usage().cloned()),
        delayed(json!({"hook_event_name":"Stop"})),
        delayed(json!({"hook_event_name":"PostToolUse"})),
        delayed(json!({"hook_event_name":"PreToolUse"})),
        delayed(json!({"hook_event_name":"Elicitation"})),
        delayed(json!({"hook_event_name":"PermissionRequest"})),
        delayed(json!({"hook_event_name":"Notification","notification_type":"elicitation_dialog"})),
        (replacement(&usage(20)), expected),
        (with_fields(&start("one"), json!({"source":"resume"})), None),
    ] {
        report_kind(&mut screen, KIND, event);
        screen.prepare_command_palette_render();
        let widget = screen.palette.palettes()[&CLIENT].widget();
        assert_eq!(
            widget.agent_header().unwrap().session_usage(),
            expected.as_ref()
        );
        assert_eq!(snapshot(&screen, PANE), expected);
        if expected.is_some() {
            assert_eq!(
                screen
                    .get_pane_info(PANE)
                    .unwrap()
                    .process
                    .agent
                    .unwrap()
                    .session_id
                    .as_deref(),
                Some("replacement")
            );
        }
        for (instruction, _) in plugins.try_iter() {
            let PluginInstruction::Update(updates) = instruction else {
                continue;
            };
            for (target, client, event) in updates {
                if target != Some(plugin) || client != Some(CLIENT) {
                    continue;
                }
                if let Event::PaneUpdate(manifest) = event {
                    let pane = manifest
                        .panes
                        .values()
                        .flatten()
                        .find(|p| p.id == PANE)
                        .unwrap();
                    assert!(pane.focus.is_focused);
                    published.push(pane.process.session_usage.clone());
                }
            }
        }
        assert_eq!(published.last().unwrap(), &expected);
    }
    let cycle = vec![
        priced.session_usage().cloned(),
        usage(20).session_usage().cloned(),
        None,
    ];
    published.dedup();
    assert_eq!(published, [vec![None], cycle.clone(), cycle].concat());

    report_kind(&mut screen, KIND, usage(5));
    assert_eq!(snapshot(&screen, PANE).unwrap().total_tokens, 5);
    let clear = with_fields(&start("one"), json!({"source":"clear"}));
    report_kind(&mut screen, KIND, clear);
    assert!(snapshot(&screen, PANE).is_none());
}
