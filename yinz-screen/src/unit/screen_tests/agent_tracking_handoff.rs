use super::agent_control::*;
use super::*;
use crate::hook_fixtures::with_fields;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use serde_json::json;
use std::time::{Duration, Instant};
use yinz_types::agent::control::{AgentOutcome, AgentRequest};
use yinz_types::agent::report::{AgentReport, AgentReportState};
use yinz_types::agent::{hook_outcome, AgentEvent, AgentState, HookOutcome};
use yinz_types::input::hooks::HookPoint;
use yinz_types::keys::{BareKey, KeyWithModifier};

/// Drive the screen side of adoption, including the layout reply and held-state replay.
fn adopt_tracking(
    source: &mut Screen,
    path: &str,
    fail_layout: bool,
    include_tracking: bool,
) -> (Screen, Receiver<(PluginInstruction, ErrorContext)>) {
    let (destination, plugins, _held) =
        adopt_with_observer(source, path, fail_layout, include_tracking, None);
    (destination, plugins)
}

fn adopt_with_observer(
    source: &mut Screen,
    path: &str,
    fail_layout: bool,
    include_tracking: bool,
    observer: Option<crate::RestoredAgentObserver>,
) -> (
    Screen,
    Receiver<(PluginInstruction, ErrorContext)>,
    Option<yinz_types::agent::tracking::AgentTrackingHandoff>,
) {
    let command = source
        .tab_containing_pane(PANE)
        .unwrap()
        .pane_run_command(PANE)
        .unwrap();
    let terminal = source.tab_containing_pane(PANE).unwrap().get_terminal(PANE);
    let held = terminal.unwrap().held_for_warp();
    let payload = WarpedPane {
        launch_settings: Screen::untracked_launch_settings(terminal, held.as_ref()),
        held,
        agent: source.get_pane_info(PANE).unwrap().process.agent,
        agent_tracking: include_tracking
            .then(|| source.capture_agent_tracking(PANE))
            .flatten(),
        ..Default::default()
    };
    let outgoing = payload.agent_tracking.clone();
    let (destination, plugins) = adopt_payload(path, fail_layout, command, payload, observer);
    (destination, plugins, outgoing)
}

fn adopt_payload(
    path: &str,
    fail_layout: bool,
    command: RunCommand,
    payload: WarpedPane,
    observer: Option<crate::RestoredAgentObserver>,
) -> (Screen, Receiver<(PluginInstruction, ErrorContext)>) {
    use yinz_types::data::{WarpHiddenPane, WarpPlacement, WarpRelationships, WarpedTab};

    let held = payload.held.clone();
    let (mut destination, _held1, _held2) = setup("bash");
    destination.core.restored_observer = observer;
    destination
        .tab_containing_pane_mut(PANE)
        .unwrap()
        .extract_warp_panes(&[PANE]);
    let (to_plugin, plugins) = channels::unbounded();
    destination.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    let mut pending = crate::screen::thread_main::PendingEvents::default();
    let (to_screen, instructions) = channels::unbounded();
    destination.core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
    if path == "pane" {
        destination
            .place_adopted_pane(
                TerminalId::new(7),
                payload,
                WarpPlacement::FocusedTab,
                CLIENT,
                command,
                vec![],
                held.as_ref().map(|held| held.exit_status),
                &mut None,
            )
            .unwrap();
        for (instruction, _) in instructions.try_iter() {
            match instruction {
                ScreenInstruction::NewPane(request) => {
                    let NewPaneRequest {
                        pane_id: id,
                        initial_pane_title: title,
                        hold_for_command: hold,
                        invoked_with: run,
                        new_pane_placement: placement,
                        start_suppressed: suppressed,
                        client_or_tab_index: target,
                        completion_tx: completion,
                        set_blocking: first,
                    } = *request;
                    destination
                        .place_new_pane(
                            NewPaneRequest {
                                initial_pane_title: title,
                                hold_for_command: hold,
                                invoked_with: run,
                                new_pane_placement: placement,
                                start_suppressed: suppressed,
                                completion_tx: completion,
                                set_blocking: first,
                                ..new_pane_request(id, target)
                            },
                            &mut pending,
                        )
                        .unwrap();
                },
                ScreenInstruction::RestoreHeldPane(id, held) => {
                    assert!(destination.restore_held_pane(id, &held));
                },
                _ => {},
            }
        }
    } else {
        let companion = path == "companion";
        let cover = TerminalId::new(8);
        let cover_command = RunCommand {
            command: "bash".into(),
            ..Default::default()
        };
        let pane_layout = TiledPaneLayout {
            run: Some(Run::Command(if companion {
                cover_command.clone()
            } else {
                command.clone()
            })),
            ..Default::default()
        };
        let floating = if companion {
            vec![FloatingPaneLayout {
                run: Some(Run::Command(command.clone())),
                ..Default::default()
            }]
        } else {
            vec![]
        };
        let adopted = crate::pty::AdoptedPane {
            terminal_id: TerminalId::new(7),
            cmd: command.clone(),
            buffered: vec![],
            child_exit_status: held.as_ref().map(|held| held.exit_status),
        };
        let (tiled_panes, floating_panes, tiled, floating_adopted) = if companion {
            (
                vec![WarpedPane::default()],
                vec![payload],
                vec![crate::pty::AdoptedPane {
                    terminal_id: cover,
                    cmd: cover_command.clone(),
                    buffered: vec![],
                    child_exit_status: None,
                }],
                vec![adopted],
            )
        } else {
            (vec![payload], vec![], vec![adopted], vec![])
        };
        let tab_id = destination.get_new_tab_id();
        let (receipt_tx, receipt) = crossbeam::channel::bounded(1);
        destination
            .place_adopted_tab(
                WarpedTab {
                    tiled_layout: pane_layout.clone(),
                    floating_layout: floating.clone(),
                    tiled_panes,
                    floating_panes,
                    relationships: Some(WarpRelationships {
                        hidden: if companion {
                            vec![WarpHiddenPane {
                                pane: 1,
                                restored_by: Some(0),
                                is_scrollback_editor: false,
                            }]
                        } else {
                            vec![]
                        },
                        stacks: vec![],
                    }),
                    ..Default::default()
                },
                crate::pty::AdoptedTabPanes {
                    tiled,
                    floating: floating_adopted,
                },
                CLIENT,
                false,
                companion.then_some(WarpPlacement::FocusedTab),
                Some(receipt_tx),
                None,
            )
            .unwrap();
        let layout = if fail_layout {
            TiledPaneLayout {
                children: vec![
                    TiledPaneLayout {
                        split_size: Some(yinz_types::geometry::SplitSize::Fixed(10_000)),
                        ..Default::default()
                    },
                    TiledPaneLayout::default(),
                ],
                ..Default::default()
            }
        } else {
            pane_layout
        };
        let hold = held.as_ref().map(|_| command.clone());
        let (tiled_ids, floating_ids, adopted_commands) = if companion {
            (
                vec![(cover, None)],
                vec![(TerminalId::new(7), hold)],
                vec![
                    (cover, cover_command, None),
                    (TerminalId::new(7), command, None),
                ],
            )
        } else {
            (
                vec![(TerminalId::new(7), hold)],
                vec![],
                vec![(TerminalId::new(7), command, None)],
            )
        };
        let (completion_tx, completion) = tokio::sync::oneshot::channel();
        destination
            .land_layout(
                layout,
                floating,
                tiled_ids,
                floating_ids,
                adopted_commands,
                HashMap::new(),
                tab_id,
                true,
                CLIENT,
                Some(crate::route::NotificationEnd::new(completion_tx)),
                None,
                &mut pending,
            )
            .unwrap();
        assert_eq!(
            completion.blocking_recv().unwrap().exit_status == Some(1),
            fail_layout
        );
        assert!(
            receipt.try_recv().unwrap().is_ok(),
            "adoption must acknowledge retained panes"
        );
        if let Some(held) = held {
            assert!(destination.restore_held_pane(PANE, &held));
        }
    }
    assert!(
        !destination.restore_staged_transfer_state(PANE),
        "the staged identity must be consumed exactly once"
    );
    (destination, plugins)
}

fn arrival_hooks(plugins: &Receiver<(PluginInstruction, ErrorContext)>) -> Vec<HookPoint> {
    plugins
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::RunHook {
                point,
                pane_id: Some(PANE),
                payload,
                ..
            } if matches!(point, HookPoint::AgentStart | HookPoint::AgentWaiting) => {
                let crate::plugins::HookFiring::Headless(yinz_types::data::HookPayload::Agent {
                    agent,
                    ..
                }) = payload
                else {
                    panic!("agent hook payload")
                };
                assert_eq!(
                    agent.state,
                    AgentState::Waiting,
                    "hooks must see the restored identity"
                );
                Some(point)
            },
            _ => None,
        })
        .collect()
}

#[test]
fn warp_tracking_session_end_stays_absent_in_held_panes_tabs_and_companions() {
    cleared_restart(true);
}

#[test]
fn warp_tracking_session_end_before_live_move_keeps_launch_settings_for_restart() {
    cleared_restart(false);
}

#[test]
fn warp_tracking_exit_during_release_keeps_restart_choices() {
    use yinz_types::agent::{control::AgentRestartSession, AgentSettings};
    use yinz_types::data::WarpPlacement;

    let settings = AgentSettings::new(Some("gpt-5"), Some("high"));
    for path in ["pane", "tab"] {
        let (mut source, _messages, _writes) = setup("codex");
        let tab = source.tab_containing_pane_mut(PANE).unwrap();
        let mut command = tab.pane_run_command(PANE).unwrap();
        command.hold_on_close = true;
        command.args.extend(
            ["-c", r#"model_reasoning_effort="high""#, "--model", "gpt-5"].map(String::from),
        );
        tab.get_terminal_mut(PANE)
            .unwrap()
            .set_launch_command(command.clone(), settings.clone());
        report(&mut source, hook("SessionStart"));
        report(&mut source, hook("SessionEnd"));

        let (to_pty, pty) = channels::unbounded();
        source.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let (pane_tx, pane_rx) = yinz_bus::warp::pane_warp_reply();
        let (tab_tx, tab_rx) = crossbeam::channel::bounded(1);
        if path == "pane" {
            source
                .warp_pane(
                    true,
                    true,
                    true,
                    true,
                    Some(PANE),
                    "destination".into(),
                    WarpPlacement::FocusedTab,
                    CLIENT,
                    pane_tx,
                    deadline,
                )
                .unwrap();
        } else {
            source
                .warp_tab(
                    true,
                    true,
                    true,
                    true,
                    Some(TabId::new(0)),
                    CLIENT,
                    tab_tx,
                    deadline,
                )
                .unwrap();
        }
        let request = pty.try_recv().unwrap().0;
        // HoldPane reaches Screen after the live request but before the supervisor replies.
        let hold = |screen: &mut Screen| {
            assert!(process_instruction(
                screen,
                &mut EventLoopState::default(),
                ScreenInstruction::HoldPane(PANE, Some(0), command.clone()),
            )
            .unwrap()
            .is_continue());
        };
        hold(&mut source);
        assert!(source.get_pane_info(PANE).unwrap().process.is_held);
        let local = |id| {
            Ok(yinz_bus::warp::ReleasedPaneForWarp {
                pane: ReleasedPane::Local(ReleasedPtyHost {
                    host_id: format!("host-{id}").into(),
                    host_pid: ProcessId::new(1),
                    control_socket: Some(format!("/tmp/warp-{id}.sock").into()),
                }),
                run_command: command.clone(),
            })
        };
        let payload = match request {
            PtyInstruction::ReleaseTerminalForWarp {
                terminal_id,
                held: None,
                ..
            } => {
                source.pane_released_for_warp(terminal_id, local(terminal_id));
                *pane_rx.try_recv().unwrap().unwrap().0
            },
            PtyInstruction::ReleaseTerminalsForWarp {
                tab_index,
                terminal_ids,
                held,
                ..
            } => {
                assert!(held.is_empty());
                source.tab_released_for_warp(
                    tab_index,
                    terminal_ids.into_iter().map(|id| (id, local(id))).collect(),
                );
                tab_rx
                    .try_recv()
                    .unwrap()
                    .unwrap()
                    .0
                    .tiled_panes
                    .into_iter()
                    .find(|pane| pane.host_id.as_str() == "host-7")
                    .unwrap()
            },
            other => panic!("expected live release, got {other:?}"),
        };
        assert!(
            payload.held.is_none() && payload.agent.is_none() && payload.agent_tracking.is_none()
        );
        let (mut destination, plugins) = adopt_payload(path, false, command.clone(), payload, None);
        let arrived = destination.get_pane_info(PANE).unwrap();
        assert!(arrived.process.agent.is_none());
        assert!(arrival_hooks(&plugins).is_empty());
        hold(&mut destination);
        destination
            .restart_agent_pane(PANE, None, AgentRestartSession::Fresh, None)
            .unwrap();
        let restarted = destination.get_pane_info(PANE).unwrap();
        assert_eq!(restarted.process.agent_settings, settings, "{path}");
        assert!(restarted.process.agent.unwrap().session_id.is_none());
    }
}

fn cleared_restart(held_at_source: bool) {
    use yinz_types::agent::{control::AgentRestartSession, AgentSettings};
    let settings = AgentSettings::new(Some("gpt-5"), Some("high"));
    for path in ["pane", "tab", "companion"] {
        for fail_layout in [false, true]
            .into_iter()
            .filter(|failed| !failed || path != "pane")
        {
            let (mut source, _held1, _held2) = setup("codex");
            let tab = source.tab_containing_pane_mut(PANE).unwrap();
            let mut command = tab.pane_run_command(PANE).unwrap();
            command.args.extend(["--model".into(), "gpt-5".into()]);
            tab.get_terminal_mut(PANE)
                .unwrap()
                .set_launch_command(command, settings.clone());
            report(&mut source, hook("SessionStart"));
            report(&mut source, hook("SessionEnd"));
            let hold = |screen: &mut Screen| {
                let tab = screen.tab_containing_pane_mut(PANE).unwrap();
                tab.hold_pane(PANE, Some(0), false, tab.pane_run_command(PANE).unwrap());
            };
            if held_at_source {
                hold(&mut source);
            }
            assert!(source.get_pane_info(PANE).unwrap().process.agent.is_none());
            assert!(source.capture_agent_tracking(PANE).is_none());
            let (mut destination, plugins) = adopt_tracking(&mut source, path, fail_layout, true);
            let info = destination.get_pane_info(PANE).unwrap();
            assert_eq!(info.process.is_held, held_at_source);
            if !held_at_source {
                hold(&mut destination);
            }
            assert!(
                info.process.agent.is_none(),
                "{path}, recovery={fail_layout}"
            );
            assert!(arrival_hooks(&plugins).is_empty());
            destination
                .restart_agent_pane(PANE, None, AgentRestartSession::Fresh, None)
                .unwrap();
            let restarted = destination.get_pane_info(PANE).unwrap();
            assert_eq!(restarted.process.agent_settings, settings, "{path}");
            assert!(restarted.process.agent.unwrap().session_id.is_none());
        }
    }
}

#[test]
fn warp_tracking_arrival_hooks_fire_once_after_restoring_waiting_identity() {
    for path in ["pane", "tab", "companion"] {
        for fail_layout in [false, true]
            .into_iter()
            .filter(|failed| !failed || path != "pane")
        {
            for include_tracking in [false, true] {
                let (mut source, _held1, _held2) = setup("codex");
                report(&mut source, hook("SessionStart"));
                report(&mut source, permission_wait("codex"));
                let expected = source.capture_agent_tracking(PANE).unwrap();
                let (mut destination, plugins) =
                    adopt_tracking(&mut source, path, fail_layout, include_tracking);
                assert_eq!(
                    destination
                        .get_pane_info(PANE)
                        .unwrap()
                        .process
                        .agent
                        .as_ref(),
                    Some(&expected.agent)
                );
                if include_tracking {
                    assert_eq!(
                        destination.capture_agent_tracking(PANE).unwrap().lifecycle,
                        expected.lifecycle
                    );
                }
                assert_eq!(
                    arrival_hooks(&plugins),
                    vec![HookPoint::AgentStart, HookPoint::AgentWaiting],
                    "{path}, recovery={fail_layout}, tracking={include_tracking}"
                );
                report(&mut destination, permission_wait("codex"));
                report(&mut destination, permission_wait("codex"));
                assert!(!destination.restore_staged_transfer_state(PANE));
                assert!(arrival_hooks(&plugins).is_empty());
            }
        }
    }
}

#[test]
fn warp_tracking_preserves_launch_defaults_and_current_agent_settings() {
    use yinz_types::agent::AgentSettings;
    for path in ["pane", "tab", "companion"] {
        let (mut source, _held1, _held2) = setup("codex");
        report(
            &mut source,
            with_fields(
                &hook("SessionStart"),
                json!({"session_usage":{"total_tokens":42}}),
            ),
        );
        let launch = AgentSettings::new(Some("gpt-5"), Some("high"));
        let term = source
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_terminal_mut(PANE)
            .unwrap();
        term.set_launch_settings(launch.clone());
        term.update_agent_settings(&AgentSettings::new(None, Some("low")));

        let (mut destination, _plugins) = adopt_tracking(&mut source, path, false, true);
        let info = destination.get_pane_info(PANE).unwrap();
        assert_eq!(info.process.session_usage.unwrap().total_tokens, 42);
        assert_eq!(
            info.process.agent_settings.summary(),
            "gpt-5 · low",
            "{path}"
        );
        let term = destination
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_terminal_mut(PANE)
            .unwrap();
        term.clear_agent_session_id();
        assert_eq!(term.agent_settings(), &launch, "{path}");
    }
}

#[test]
fn warp_tracking_explicit_held_agent_records_survive_all_adoption_paths() {
    for path in ["pane", "tab", "companion"] {
        for fail_layout in [false, true]
            .into_iter()
            .filter(|failed| !failed || path != "pane")
        {
            let (mut source, _held1, _held2) = setup("codex");
            report(&mut source, hook("SessionStart"));
            let tab = source.tab_containing_pane_mut(PANE).unwrap();
            tab.hold_pane(PANE, Some(3), false, tab.pane_run_command(PANE).unwrap());
            // An explicit record can accompany a held snapshot; restoring it isn't a new exit.
            report(&mut source, permission_wait("codex"));
            let expected = source.get_pane_info(PANE).unwrap().process.agent;
            let (destination, plugins) = adopt_tracking(&mut source, path, fail_layout, true);
            let info = destination.get_pane_info(PANE).unwrap();
            assert!(info.process.is_held);
            assert_eq!(
                info.process.agent, expected,
                "{path}, recovery={fail_layout}"
            );
            assert_eq!(
                arrival_hooks(&plugins),
                vec![HookPoint::AgentStart, HookPoint::AgentWaiting]
            );
        }
    }
}

fn setup_tracking(
    kind: &str,
) -> (
    Screen,
    CapturedClientMessages,
    Receiver<(PtyWriteInstruction, ErrorContext)>,
) {
    if kind == "samplebot" {
        yinz_types::agent::provider::register(
            71009,
            yinz_types::agent::provider::AgentProvider {
                kind: kind.into(),
                executable: kind.into(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    setup(kind)
}

pub(super) fn transfer(source: &mut Screen, kind: &str) -> Screen {
    let (mut destination, _messages, writes) = setup_tracking(kind);
    // The destination outlives this function and may still write to its pane.
    keep_draining(writes);
    transfer_into(source, &mut destination);
    destination
}

pub(super) fn transfer_into(
    source: &mut Screen,
    destination: &mut Screen,
) -> yinz_types::agent::tracking::AgentTrackingHandoff {
    let handoff = source.capture_agent_tracking(PANE).unwrap();
    adopt_handoff(destination, &handoff);
    handoff
}

fn adopt_handoff(
    destination: &mut Screen,
    handoff: &yinz_types::agent::tracking::AgentTrackingHandoff,
) {
    // Exercise the wire representation, including the deliberate absence of process clocks.
    let json = serde_json::to_string(handoff).unwrap();
    assert!(!json.contains("last_report"));
    let decoded = serde_json::from_str(&json).unwrap();
    assert_eq!(handoff, &decoded);
    destination.agents.stage_transfer_identity(
        PANE,
        (
            Some(handoff.agent.clone()),
            Some(decoded),
            Default::default(),
        ),
    );
    assert!(destination.restore_staged_transfer_state(PANE));
}

#[test]
fn warp_tracking_restores_osc_status_after_identity_and_without_tracking() {
    use yinz_types::{agent::AgentSource, program_status::ProgramState};

    for mode in [
        "tracking",
        "identity only",
        "no identity",
        "cleared identity",
        "invalid tracking",
    ] {
        let (mut source, _held1, _held2) = setup_tracking("codex");
        report(&mut source, hook("SessionStart"));
        report(&mut source, hook("UserPromptSubmit"));
        source
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(7),
                b"\x1b]7501;state=blocked:app=codex:kind=permission\x07".to_vec(),
            )
            .unwrap();
        let expected = source.get_pane_info(PANE).unwrap().process.program_status;
        assert_eq!(
            expected.current.as_ref().unwrap().state(),
            ProgramState::Blocked
        );
        let state = source
            .tab_containing_pane(PANE)
            .unwrap()
            .get_pane_with_id(PANE)
            .unwrap()
            .terminal()
            .unwrap()
            .terminal_state()
            .unwrap();
        let mut tracking = source.capture_agent_tracking(PANE).unwrap();
        assert_eq!(tracking.agent.session_id.as_deref(), Some("conversation"));
        let (mut destination, _held1, _held2) = setup_tracking("codex");
        let spawned = destination
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap();
        assert_eq!(spawned.source, AgentSource::Spawned);
        assert!(spawned.session_id.is_none());
        let agent = tracking.agent.clone();
        if mode == "invalid tracking" {
            tracking.agent.session_id = Some("other conversation".into());
        }
        if mode != "no identity" {
            destination.agents.stage_transfer_identity(
                PANE,
                (
                    (mode != "cleared identity").then_some(agent.clone()),
                    matches!(mode, "tracking" | "invalid tracking").then_some(tracking),
                    Default::default(),
                ),
            );
        }
        destination.agents.stage_terminal_state(PANE, state);
        assert_eq!(
            destination.restore_staged_transfer_state(PANE),
            mode != "no identity"
        );
        let restored = destination.get_pane_info(PANE).unwrap();
        assert_eq!(restored.process.program_status, expected, "{mode}");
        if matches!(mode, "tracking" | "identity only" | "invalid tracking") {
            assert_eq!(restored.process.agent, Some(agent));
        }
        assert_eq!(
            reported_lifecycle(&destination, "codex", "conversation"),
            mode == "tracking"
        );
        assert!(!destination.agents.has_staged_terminal(PANE));
        assert!(!destination.restore_staged_transfer_state(PANE));
        assert_eq!(
            destination
                .get_pane_info(PANE)
                .unwrap()
                .process
                .program_status,
            expected
        );
    }
}

#[test]
fn warp_tracking_legacy_worker_wait_cannot_be_released_by_a_newer_tool() {
    let (mut source, _held1, _held2) = setup_tracking("claude");
    report_kind(&mut source, "claude", hook("SessionStart"));
    report_kind(
        &mut source,
        "claude",
        claude_worker_input("PreToolUse", "worker", Some("old-question")),
    );
    let handoff = source.capture_agent_tracking(PANE).unwrap();
    let mut legacy = serde_json::to_value(&handoff).unwrap();
    legacy["lifecycle"]["claude"]
        .as_object_mut()
        .unwrap()
        .remove("worker_wait_tools");
    let decoded = serde_json::from_value(legacy).unwrap();
    let (mut destination, _held1, _held2) = setup_tracking("claude");
    destination.agents.stage_transfer_identity(
        PANE,
        (Some(handoff.agent), Some(decoded), Default::default()),
    );
    assert!(destination.restore_staged_transfer_state(PANE));
    for event in [
        claude_worker_input("PreToolUse", "worker", Some("new-question")),
        claude_worker_input("PostToolUse", "worker", Some("new-question")),
        claude_worker_input("PostToolUse", "worker", Some("old-question")),
    ] {
        report_kind(&mut destination, "claude", event);
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
    }
}

#[test]
fn warp_tracking_keeps_worker_tool_releases() {
    let (mut source, _held1, _held2) = setup_tracking("claude");
    report_kind(&mut source, "claude", hook("SessionStart"));
    let task = "worker";
    report_kind(&mut source, "claude", claude_worker("SubagentStart", task));
    for (name, tool) in [
        ("PreToolUse", "question-1"),
        ("PostToolUse", "question-1"),
        ("PreToolUse", "question-2"),
    ] {
        report_kind(
            &mut source,
            "claude",
            claude_worker_input(name, task, Some(tool)),
        );
    }
    let mut destination = transfer(&mut source, "claude");
    for event in [
        claude_worker("SubagentStop", task),
        claude_worker_input("PostToolUse", task, Some("question-1")),
        claude_worker_input("PreToolUse", task, Some("question-1")),
    ] {
        report_kind(&mut destination, "claude", event);
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
    }
    report_kind(
        &mut destination,
        "claude",
        claude_worker_input("PostToolUse", task, Some("question-2")),
    );
    assert_eq!(
        destination.agent_status_for_test().agent.state,
        AgentState::Idle
    );
}

#[test]
fn warp_tracking_claude_background_and_waits_survive_transfer() {
    let (mut source, messages, writes) = setup_tracking("claude");
    complete_with_background(&mut source, &messages, &writes, true);
    report_kind(
        &mut source,
        "claude",
        with_fields(
            &(claude_worker("PreToolUse", "worker")),
            json!({
                "tool_name": "AskUserQuestion",
            }),
        ),
    );
    let (mut destination, _held1, _held2) = setup_tracking("claude");
    let outgoing = transfer_into(&mut source, &mut destination);
    assert_eq!(
        outgoing.lifecycle.unwrap().claude_background.as_deref(),
        Some("prompt")
    );
    report_kind(
        &mut destination,
        "claude",
        claude_worker("SubagentStop", "worker"),
    );
    assert_eq!(
        destination.agent_status_for_test().agent.state,
        AgentState::Waiting
    );
    report_kind(
        &mut destination,
        "claude",
        claude_worker("PostToolUse", "worker"),
    );
    assert_eq!(
        destination.agent_status_for_test().agent.state,
        AgentState::Busy
    );
    let mut again = transfer(&mut destination, "claude");
    report_kind(&mut again, "claude", background_idle("prompt"));
    assert_eq!(again.agent_status_for_test().agent.state, AgentState::Idle);
    let mut legacy = serde_json::to_value(again.capture_agent_tracking(PANE).unwrap()).unwrap();
    legacy["lifecycle"]
        .as_object_mut()
        .unwrap()
        .remove("claude_background");
    for field in [
        "worker_wait_tools",
        "uncorrelated_worker_waits",
        "released_worker_tools",
    ] {
        legacy["lifecycle"]["claude"]
            .as_object_mut()
            .unwrap()
            .remove(field);
    }
    let decoded: yinz_types::agent::tracking::AgentTrackingHandoff =
        serde_json::from_value(legacy).unwrap();
    let lifecycle = decoded.lifecycle.unwrap();
    assert!(lifecycle.claude_background.is_none());
    assert!(lifecycle.claude.worker_wait_tools.is_empty());
    assert!(lifecycle.claude.uncorrelated_worker_waits.is_empty());
    assert!(lifecycle.claude.released_worker_tools.is_empty());
}

#[test]
fn warp_tracking_preserves_provider_states_and_completion_correlation() {
    for kind in [
        "claude",
        "codex",
        "agy",
        "muse",
        "pi",
        "samplebot",
        "cursor",
        "qwen",
        "gemini",
        "aider",
        "cline",
    ] {
        for state in ["busy", "idle", "waiting", "interrupted"] {
            let (mut source, _held1, _held2) = setup_tracking(kind);
            report_kind(&mut source, kind, hook("SessionStart"));
            report_kind(&mut source, kind, hook("UserPromptSubmit"));
            match state {
                "idle" => report_kind(&mut source, kind, hook("Stop")),
                "waiting" => report_kind(&mut source, kind, permission_wait(kind)),
                "interrupted" => report_kind(&mut source, kind, hook("Interrupt")),
                _ => {},
            }
            let before = source.agent_status_for_test();
            let expected = source.capture_agent_tracking(PANE).unwrap();
            let mut destination = transfer(&mut source, kind);
            let after = destination.agent_status_for_test();
            assert_eq!(after.agent, before.agent, "{kind}/{state}");
            assert_eq!(
                after.status_available, before.status_available,
                "{kind}/{state}"
            );
            assert_eq!(
                after.not_ready_reason, before.not_ready_reason,
                "{kind}/{state}"
            );
            assert_eq!(
                destination.capture_agent_tracking(PANE).unwrap().lifecycle,
                expected.lifecycle,
                "{kind}/{state}"
            );
            // Repeated transfers and a rollback use exactly this same snapshot.
            destination = transfer(&mut destination, kind);
            if state == "interrupted" {
                report_kind(&mut destination, kind, hook("PreToolUse"));
                report_kind(&mut source, kind, hook("PreToolUse"));
                assert_eq!(
                    destination.agent_status_for_test().agent,
                    source.agent_status_for_test().agent,
                    "late tool {kind}"
                );
            }
            report_kind(&mut destination, kind, hook("Stop"));
            report_kind(&mut source, kind, hook("Stop"));
            assert_eq!(
                destination.agent_status_for_test().agent,
                source.agent_status_for_test().agent,
                "{kind}/{state}"
            );
            let completed = destination.capture_agent_tracking(PANE).unwrap().lifecycle;
            report_kind(&mut destination, kind, hook("Stop"));
            assert_eq!(
                destination.capture_agent_tracking(PANE).unwrap().lifecycle,
                completed,
                "duplicate {kind}/{state}"
            );
        }
    }
}

#[test]
fn warp_tracking_preserves_provisional_muse_and_rejects_mismatched_identity() {
    let (mut source, _held1, _held2) = setup_tracking("muse");
    muse_output(&mut source, &muse_composer_frame(""));
    report_kind(
        &mut source,
        "muse",
        with_fields(&muse_bootstrap(true), json!({"model": "reported"})),
    );
    let mut destination = transfer(&mut source, "muse");
    assert!(destination.agent_status_for_test().status_available);
    assert!(destination
        .agent_status_for_test()
        .agent
        .session_id
        .is_none());
    report_kind(
        &mut destination,
        "muse",
        with_fields(&hook("UserPromptSubmit"), json!({"effort": "high"})),
    );
    assert!(reported_lifecycle(&destination, "muse", "conversation"));
    let original = destination.capture_agent_tracking(PANE).unwrap();
    assert_eq!(original.agent_settings.summary(), "reported · high");
    for mismatch in ["kind", "conversation", "process"] {
        let mut handoff = original.clone();
        match mismatch {
            "kind" => handoff.lifecycle.as_mut().unwrap().kind = "claude".into(),
            "conversation" => handoff.lifecycle.as_mut().unwrap().conversation = "other".into(),
            _ => {},
        }
        let (mut rejected, _held1, _held2) = setup_tracking(if mismatch == "process" {
            "bash"
        } else {
            "muse"
        });
        rejected.agents.stage_transfer_identity(
            PANE,
            (
                Some(handoff.agent.clone()),
                Some(handoff),
                Default::default(),
            ),
        );
        rejected.restore_staged_transfer_state(PANE);
        assert!(
            !reported_lifecycle(&rejected, "muse", "conversation"),
            "{mismatch}"
        );
    }
}

#[test]
fn warp_tracking_keeps_overlapping_claude_turns_workers_and_background() {
    let (mut source, messages, writes) = setup_tracking("claude");
    complete_with_background(&mut source, &messages, &writes, true);
    report_kind(
        &mut source,
        "claude",
        task_notification("notification", &["task"]),
    );
    report_kind(
        &mut source,
        "claude",
        with_fields(
            &(hook("UserPromptSubmit")),
            json!({
                "prompt_id": "new-prompt",
            }),
        ),
    );
    report_kind(
        &mut source,
        "claude",
        with_fields(
            &(hook("PreToolUse")),
            json!({
                "agent_id": "worker",
            }),
        ),
    );
    report_kind(
        &mut source,
        "claude",
        with_fields(
            &(permission_wait("claude")),
            json!({
                "agent_id": "worker",
            }),
        ),
    );
    let expected = source.capture_agent_tracking(PANE).unwrap();
    let mut destination = transfer(&mut source, "claude");
    let restored = destination.capture_agent_tracking(PANE).unwrap();
    assert_eq!(restored.worker_waits, expected.worker_waits);
    assert_eq!(restored.lifecycle, expected.lifecycle);
    for completion in [
        claude_stop("unrelated", "ignored", false),
        claude_stop("notification", "background done", false),
        claude_stop("new-prompt", "finished", false),
    ] {
        report_kind(&mut source, "claude", completion.clone());
        report_kind(&mut destination, "claude", completion);
        assert_eq!(
            destination.agent_status_for_test().agent,
            source.agent_status_for_test().agent
        );
        assert_eq!(
            destination.capture_agent_tracking(PANE).unwrap().lifecycle,
            source.capture_agent_tracking(PANE).unwrap().lifecycle
        );
    }
}

#[test]
fn warp_tracking_rebases_consumed_draft_and_permission_revisions() {
    for kind in ["claude", "codex", "agy", "muse", "pi", "samplebot"] {
        for draft in [false, true] {
            let (mut source, _held1, _held2) = setup_tracking(kind);
            report_kind(&mut source, kind, hook("SessionStart"));
            if draft {
                source.agent_write_for_test();
            }
            let mut destination = transfer(&mut source, kind);
            report_kind(&mut destination, kind, hook("SessionStart"));
            assert_eq!(
                destination.agent_status_for_test().not_ready_reason,
                source.agent_status_for_test().not_ready_reason,
                "{kind} draft={draft}"
            );
            if draft {
                assert!(!destination.agent_status_for_test().ready, "{kind}");
            }
        }
    }
    let (mut source, _held1, _held2) = setup_tracking("claude");
    report_kind(&mut source, "claude", hook("SessionStart"));
    source.agent_write_for_test();
    report_kind(&mut source, "claude", claude_permission_prompt());
    let mut destination = transfer(&mut source, "claude");
    assert_eq!(
        destination
            .capture_agent_tracking(PANE)
            .unwrap()
            .permission_wait
            .unwrap()
            .input_revision,
        0
    );
    destination.agent_write_for_test();
    let mut again = transfer(&mut destination, "claude");
    assert_eq!(
        again
            .capture_agent_tracking(PANE)
            .unwrap()
            .permission_wait
            .unwrap()
            .input_revision,
        0
    );
}

fn permission_wait_survives_transfers(notification: bool) {
    for cli in [false, true] {
        for prior_destination_enter in [false, true] {
            for transfers in [1, 2] {
                let (mut source, messages, mut writes) = setup_tracking("claude");
                if notification {
                    complete_with_background(&mut source, &messages, &writes, true);
                    report_kind(
                        &mut source,
                        "claude",
                        task_notification("notification", &["bash"]),
                    );
                } else {
                    report_kind(&mut source, "claude", hook("SessionStart"));
                    report_kind(&mut source, "claude", hook("UserPromptSubmit"));
                }
                report_kind(
                    &mut source,
                    "claude",
                    with_fields(
                        &(claude_permission_prompt()),
                        json!({
                            "prompt_id": notification.then_some("notification"),
                        }),
                    ),
                );
                let waiting = source.agent_status_for_test().agent;
                assert_eq!(waiting.state, AgentState::Waiting);
                for _ in 0..transfers {
                    permission_key(&mut source, KeyWithModifier::new(BareKey::Down), cli);
                    assert_eq!(source.agent_status_for_test().agent, waiting);
                    let (mut destination, _held, destination_writes) = setup_tracking("claude");
                    if prior_destination_enter {
                        report_kind(&mut destination, "claude", hook("SessionStart"));
                        permission_key(&mut destination, KeyWithModifier::new(BareKey::Enter), cli);
                        assert_eq!(finish_paste(&destination_writes), b"\r");
                    }
                    transfer_into(&mut source, &mut destination);
                    destination.refresh_agent_controls();
                    assert_eq!(
                        destination.agent_status_for_test().agent,
                        waiting,
                        "earlier destination Enter must not answer a transferred prompt"
                    );
                    source = destination;
                    writes = destination_writes;
                }
                permission_key(&mut source, KeyWithModifier::new(BareKey::Down), cli);
                assert_eq!(source.agent_status_for_test().agent, waiting);
                source
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .get_pane_with_id_mut(PANE)
                    .unwrap()
                    .terminal_mut()
                    .unwrap()
                    .set_suspended(true);
                permission_key(&mut source, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(source.agent_status_for_test().agent, waiting);
                source
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .get_pane_with_id_mut(PANE)
                    .unwrap()
                    .terminal_mut()
                    .unwrap()
                    .set_suspended(false);
                finish_paste(&writes);
                permission_key(&mut source, KeyWithModifier::new(BareKey::Enter), cli);
                assert_eq!(finish_paste(&writes), b"\r");
                assert_eq!(source.agent_status_for_test().agent.state, AgentState::Busy);
                let handoff = source.capture_agent_tracking(PANE).unwrap();
                assert!(handoff.permission_wait.is_none());
                assert!(handoff
                    .lifecycle
                    .unwrap()
                    .claude_notifications
                    .values()
                    .all(|notification| notification.permission_revision.is_none()));
            }
        }
    }
}

#[test]
fn warp_tracking_claude_permission_wait_clears_after_delivered_enter() {
    permission_wait_survives_transfers(false);
}

#[test]
fn warp_tracking_notification_permission_wait_clears_after_delivered_enter() {
    permission_wait_survives_transfers(true);
}

#[test]
fn warp_tracking_failed_notification_observer_keeps_native_permission_ownership() {
    for loss_after_transfer in [false, true] {
        let (mut source, _held1, _held2) = setup_tracking("claude");
        report_kind(&mut source, "claude", hook("SessionStart"));
        report_kind(&mut source, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut source,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(&mut source, "claude", sourced_stop("prompt", "LAUNCH"));
        report_kind(
            &mut source,
            "claude",
            task_notification("notice", &["bash"]),
        );
        report_kind(
            &mut source,
            "claude",
            identified_notice("notice", "bash", "tool", "run"),
        );
        report_kind(
            &mut source,
            "claude",
            with_fields(
                &(claude_permission_prompt()),
                json!({
                    "prompt_id": "notice",
                }),
            ),
        );
        if !loss_after_transfer {
            lose_notification_observation(&mut source, "notice");
        }
        for i in 0..2 {
            let (mut destination, _held, writes) = setup_tracking("claude");
            report_kind(&mut destination, "claude", hook("SessionStart"));
            permission_key(&mut destination, KeyWithModifier::new(BareKey::Enter), true);
            finish_paste(&writes);
            let outgoing = transfer_into(&mut source, &mut destination);
            let transferred = outgoing.lifecycle.unwrap();
            assert_eq!(transferred.last_message.as_deref(), Some("LAUNCH"));
            let notice = &transferred.claude_notifications["notice"];
            assert!(notice.permission_revision.is_some());
            assert_eq!(
                notice.observation_unavailable,
                !loss_after_transfer || i != 0
            );
            if loss_after_transfer && i == 0 {
                lose_notification_observation(&mut destination, "budget");
            }
            destination.refresh_agent_controls();
            let status = destination.agent_status_for_test();
            assert_eq!(status.agent.state, AgentState::Waiting);
            assert!(status.agent.wait_needs_a_person);
            permission_key(&mut destination, KeyWithModifier::new(BareKey::Down), true);
            finish_paste(&writes);
            assert_eq!(
                destination.agent_status_for_test().agent.state,
                AgentState::Waiting
            );
            if i == 1 {
                permission_key(&mut destination, KeyWithModifier::new(BareKey::Enter), true);
                assert_eq!(finish_paste(&writes), b"\r");
                assert_eq!(
                    destination.agent_status_for_test().agent.state,
                    AgentState::Idle
                );
                report_kind(&mut destination, "claude", steering_ack("later"));
                report_kind(&mut destination, "claude", sourced_stop("later", "LATER"));
                assert_eq!(idle_message(&mut destination).as_deref(), Some("LATER"));
            }
            source = destination;
        }
    }
}

#[test]
fn warp_tracking_completed_parent_background_permission_restores_idle_after_approval() {
    for cli in [false, true] {
        for caller_id in [false, true] {
            for prior_destination_enter in [false, true] {
                for transfers in [1, 2] {
                    let (mut source, mut messages, mut writes) = setup_tracking("claude");
                    complete_with_background(&mut source, &messages, &writes, true);
                    report_kind(
                        &mut source,
                        "claude",
                        claude_worker("SubagentStart", "worker"),
                    );
                    claude_background_permission_wait(&mut source, caller_id);
                    let waiting = source.agent_status_for_test().agent;
                    for _ in 0..transfers {
                        let (mut destination, destination_messages, destination_writes) =
                            setup_tracking("claude");
                        if prior_destination_enter {
                            report_kind(&mut destination, "claude", hook("SessionStart"));
                            permission_key(
                                &mut destination,
                                KeyWithModifier::new(BareKey::Enter),
                                cli,
                            );
                            assert_eq!(finish_paste(&destination_writes), b"\r");
                        }
                        let outgoing = transfer_into(&mut source, &mut destination);
                        let lifecycle = outgoing.lifecycle.unwrap();
                        assert_eq!(lifecycle.claude_confirmation, Some(true));
                        assert!(lifecycle.claude_notifications.is_empty());
                        destination.refresh_agent_controls();
                        assert_eq!(destination.agent_status_for_test().agent, waiting);
                        assert!(destination.agent_status_for_test().background);
                        permission_key(&mut destination, KeyWithModifier::new(BareKey::Down), cli);
                        assert_eq!(destination.agent_status_for_test().agent, waiting);
                        source = destination;
                        messages = destination_messages;
                        writes = destination_writes;
                    }
                    finish_paste(&writes);
                    permission_key(&mut source, KeyWithModifier::new(BareKey::Enter), cli);
                    assert_eq!(finish_paste(&writes), b"\r");
                    assert_eq!(source.agent_status_for_test().agent.state, AgentState::Busy);
                    draft_frame(&mut source, "claude", "", 0, Instant::now());
                    let waiter = ClientId::new(2);
                    source.agent_control(wait(AgentState::Idle), waiter);
                    for name in ["PreToolUse", "PostToolUse", "SubagentStop"] {
                        report_kind(
                            &mut source,
                            "claude",
                            claude_background_permission_request(name),
                        );
                        assert_eq!(source.agent_status_for_test().agent.state, AgentState::Busy);
                        assert!(replies(&messages, waiter).is_empty());
                    }
                    report_kind(
                        &mut source,
                        "claude",
                        task_notification("notification", &["worker"]),
                    );
                    report_kind(&mut source, "claude", background_idle("prompt"));
                    assert_eq!(source.agent_status_for_test().agent.state, AgentState::Busy);
                    assert!(replies(&messages, waiter).is_empty());
                    report_kind(
                        &mut source,
                        "claude",
                        claude_stop("notification", "Transferred worker finished.", false),
                    );
                    let done = replies(&messages, waiter);
                    assert_eq!(done.len(), 1);
                    assert_eq!(done[0].outcome, AgentOutcome::Ok);
                    assert_eq!(
                        done[0].message.as_deref(),
                        Some("Transferred worker finished.")
                    );
                    assert_eq!(source.agent_status_for_test().agent.state, AgentState::Idle);
                    assert!(!source.agent_status_for_test().background);
                }
            }
        }
    }
}

#[test]
fn warp_tracking_finalizes_requests_and_retains_launch_and_submission_history() {
    let (mut source, messages, writes) = setup_tracking("codex");
    report(&mut source, hook("SessionStart"));
    source
        .agents
        .register_spawn(yinz_types::agent::SpawnedAgent {
            pane_id: PANE,
            branch: Some("task-branch".into()),
            ..Default::default()
        });
    let mut request = prompt(true);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("warp-request".into());
    }
    source.agent_control_with_clear(request, CLIENT, &writes);
    finish_paste(&writes);
    report(&mut source, hook("UserPromptSubmit"));
    let mut destination = transfer(&mut source, "codex");
    assert_eq!(
        replies(&messages, CLIENT).last().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    let snapshot = destination.capture_agent_tracking(PANE).unwrap();
    assert_eq!(
        snapshot.submissions[0].result.as_ref().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
    assert_eq!(
        snapshot.launch.unwrap().branch.as_deref(),
        Some("task-branch")
    );
    let (reply, result) = std::sync::mpsc::channel();
    destination.agent_control_at(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: "warp-request".into(),
            timeout_ms: 30_000,
        },
        crate::screen::agent_control::Reply::Host(reply),
        Instant::now(),
    );
    assert_eq!(
        result.try_recv().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
}

#[test]
fn warp_tracking_restores_before_a_completion_queued_before_creation() {
    for kind in ["claude", "agy", "codex", "muse", "pi", "samplebot"] {
        let (mut source, _held1, _held2) = setup_tracking(kind);
        report_kind(&mut source, kind, hook("SessionStart"));
        report_kind(&mut source, kind, hook("UserPromptSubmit"));
        let handoff = source.capture_agent_tracking(PANE).unwrap();
        let (mut destination, _held1, _held2) = setup_tracking(kind);
        let command = destination
            .tab_containing_pane(PANE)
            .unwrap()
            .pane_run_command(PANE)
            .unwrap();
        destination
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .extract_warp_panes(&[PANE]);
        destination.agents.stage_transfer_identity(
            PANE,
            (
                Some(handoff.agent.clone()),
                Some(handoff),
                Default::default(),
            ),
        );
        let mut pending = crate::screen::thread_main::PendingEvents::default();
        let completed = hook("Stop");
        let HookOutcome::Reported(agent) = hook_outcome(kind, &completed) else {
            panic!("completion must report");
        };
        pending.waiting_for_pane.insert(
            PANE,
            vec![ScreenInstruction::AgentReport(
                AgentReport {
                    report_id: "queued-completion".into(),
                    pane_id: PANE,
                    state: AgentReportState::Set(agent),
                    event: Some(AgentEvent::from_hook(
                        kind,
                        TerminalId::new(7),
                        &completed,
                        serde_json::to_string(&completed).unwrap(),
                    )),
                    trace: false,
                    process_id: ProcessId::new(42),
                    kind: kind.into(),
                },
                Instant::now(),
            )],
        );
        destination
            .place_new_pane(
                NewPaneRequest {
                    invoked_with: Some(Run::Command(command)),
                    ..new_pane_request(
                        PANE,
                        crate::pty::ClientTabIndexOrPaneId::TabIndex(TabId::new(0)),
                    )
                },
                &mut pending,
            )
            .unwrap();
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Idle,
            "{kind}"
        );
        assert!(
            destination.agent_status_for_test().status_available,
            "{kind}"
        );
        assert!(!destination.agents.staged_transfers().any(|id| id == PANE));
        // A later adoption acknowledgement cannot reapply the old Busy snapshot.
        destination.restore_staged_transfer_state(PANE);
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Idle
        );
    }
}

#[test]
fn warp_tracking_rejects_an_incompatible_destination_before_release() {
    for whole_tab in [false, true] {
        let (mut source, _held1, _held2) = setup_tracking("claude");
        report_kind(&mut source, "claude", hook("SessionStart"));
        let (to_pty, pty) = channels::unbounded();
        source.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        let deadline = Instant::now() + Duration::from_secs(30);
        let reason = if whole_tab {
            let (tx, rx) = crossbeam::channel::bounded(1);
            source
                .warp_tab(
                    true,
                    true,
                    false,
                    true,
                    Some(TabId::new(0)),
                    CLIENT,
                    tx,
                    deadline,
                )
                .unwrap();
            rx.try_recv().unwrap().unwrap_err()
        } else {
            let (tx, rx) = yinz_bus::warp::pane_warp_reply();
            source
                .warp_pane(
                    true,
                    true,
                    false,
                    true,
                    Some(PANE),
                    "destination".into(),
                    yinz_types::data::WarpPlacement::NewTab,
                    CLIENT,
                    tx,
                    deadline,
                )
                .unwrap();
            rx.try_recv().unwrap().unwrap_err()
        };
        assert!(reason.contains("agent tracking"), "{reason}");
        assert!(pty.try_iter().next().is_none());
        assert!(reported_lifecycle(&source, "claude", "conversation"));
    }
}

#[test]
fn warp_tracking_keeps_unknown_input_unknown_without_a_lifecycle() {
    for kind in ["claude", "codex", "agy", "muse", "pi", "samplebot"] {
        for event in ["SessionStart", "UserPromptSubmit", "PreInvocation"] {
            let (mut source, _held1, _held2) = setup_tracking(kind);
            let HookOutcome::Reported(agent) = hook_outcome(kind, &hook("UserPromptSubmit")) else {
                panic!("reported agent");
            };
            crate::screen::apply_pane_agent_report(&mut source, PANE, Some(agent)).unwrap();
            source.agent_write_for_test();
            let mut destination = transfer(&mut source, kind);
            assert_eq!(
                destination
                    .capture_agent_tracking(PANE)
                    .unwrap()
                    .input_consumed,
                None
            );
            destination = transfer(&mut destination, kind);
            assert_eq!(
                destination
                    .capture_agent_tracking(PANE)
                    .unwrap()
                    .input_consumed,
                None
            );
            report_kind(&mut destination, kind, hook(event));
            let snapshot = destination.capture_agent_tracking(PANE).unwrap();
            assert!(
                snapshot
                    .lifecycle
                    .is_none_or(|l| l.input_revision.is_none()),
                "{kind}/{event}"
            );
        }
    }
}

#[test]
fn warp_tracking_does_not_resume_partial_prompt_delivery() {
    let (mut source, _held, writes) = setup_tracking("codex");
    report(&mut source, hook("SessionStart"));
    source.agent_control_with_clear(prompt(true), CLIENT, &writes);
    // The writer has not acknowledged the paste and no submit key may be resumed.
    let mut destination = transfer(&mut source, "codex");
    assert_eq!(
        destination
            .capture_agent_tracking(PANE)
            .unwrap()
            .input_consumed,
        None
    );
    report(&mut destination, hook("Stop"));
    assert!(!destination.agent_status_for_test().ready);
}

#[test]
fn warp_tracking_retains_identified_obligations_and_run_tombstones() {
    for path in ["pane", "tab", "companion"] {
        let (mut source, _held1, _held2) = setup("claude");
        report_kind(&mut source, "claude", hook("SessionStart"));
        report_kind(&mut source, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut source,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(
            &mut source,
            "claude",
            claude_stop("prompt", "LAUNCH", false),
        );
        let (mut destination, _held, outgoing) =
            adopt_with_observer(&mut source, path, false, true, None);
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Busy
        );
        let pending = outgoing.unwrap().lifecycle.unwrap();
        assert!(pending.claude.obligations.active());
        assert!(
            pending.claude.obligations.launches[0].remaining_ms
                <= yinz_types::agent::control::MAX_TIMEOUT_MS
        );
        report_kind(
            &mut destination,
            "claude",
            task_notification("notice", &["bash"]),
        );
        let accepted = identified_notice("notice", "bash", "tool", "run");
        report_kind(&mut destination, "claude", accepted.clone());
        let mut stop = claude_stop("notice", "FINAL", false);
        stop.claude_mut().set_notifications(
            accepted
                .claude()
                .and_then(|claude| claude.notification_evidence())
                .cloned(),
        );
        report_kind(&mut destination, "claude", stop);
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Idle
        );
        destination
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
            .unwrap();
        let (reply, result) = std::sync::mpsc::channel();
        destination.agent_control_with_reply(
            wait(AgentState::Idle),
            crate::screen::agent_control::Reply::Host(reply),
        );
        assert_eq!(result.try_recv().unwrap().message.as_deref(), Some("FINAL"));
        report_kind(
            &mut destination,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        assert!(!destination.agent_status_for_test().background);
    }
}

#[test]
fn warp_tracking_preserves_provider_adoption_and_rejects_retired_source_reports() {
    for path in ["pane", "tab", "companion"] {
        let (mut source, _held1, _held2) = setup("claude");
        report_kind(
            &mut source,
            "claude",
            provider_resume(notification_source()),
        );
        report_kind(&mut source, "claude", hook("UserPromptSubmit"));
        report_kind(
            &mut source,
            "claude",
            native_background_launch("bash", "tool", "Bash"),
        );
        report_kind(&mut source, "claude", sourced_stop("prompt", "LAUNCH"));
        report_kind(
            &mut source,
            "claude",
            task_notification("notice", &["bash"]),
        );
        report_kind(
            &mut source,
            "claude",
            identified_notice("notice", "bash", "tool", "run"),
        );
        let (mut destination, _held) = adopt_tracking(&mut source, path, false, true);
        report_kind(
            &mut destination,
            "claude",
            provider_resume(notification_source()),
        );
        assert!(destination.agent_status_for_test().background);
        report_kind(
            &mut destination,
            "claude",
            provider_resume(replacement_source()),
        );
        assert!(!destination.agent_status_for_test().background);
        report_kind(
            &mut destination,
            "claude",
            with_notification_source(steering_ack("new"), replacement_source()),
        );
        report_kind(
            &mut destination,
            "claude",
            with_notification_source(claude_stop("new", "NEW", false), replacement_source()),
        );
        let (mut next, _held, outgoing) =
            adopt_with_observer(&mut destination, path, false, true, None);
        let lifecycle = outgoing.unwrap().lifecycle.unwrap();
        assert_eq!(
            lifecycle.claude.obligations.source,
            Some(replacement_source())
        );
        assert_eq!(lifecycle.last_message.as_deref(), Some("NEW"));
        next.tab_containing_pane_mut(PANE)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004h".to_vec())
            .unwrap();

        for old in [
            provider_resume(notification_source()),
            native_background_launch("bash", "tool", "Bash"),
            sourced_stop("new", "OLD"),
        ] {
            report_kind(&mut next, "claude", old);
            assert!(!next.agent_status_for_test().background);
            assert_eq!(idle_message(&mut next).as_deref(), Some("NEW"));
        }
    }
}

#[test]
fn claude_permission_registry_handoff_retains_overlay_watermark_and_parent() {
    use yinz_types::agent::claude_permissions::Status;
    for path in ["pane", "tab", "companion"] {
        let mut source = permission_setup();
        report_kind(&mut source, "claude", claude_stop("prompt", "done", true));
        report_kind(
            &mut source,
            "claude",
            permission_sample(Status::Active, 500_000),
        );
        let (mut destination, _held, outgoing) =
            adopt_with_observer(&mut source, path, false, true, None);
        let parent = outgoing.unwrap().lifecycle.unwrap().claude.parent;
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Waiting
        );
        report_kind(
            &mut destination,
            "claude",
            permission_sample(Status::Inactive, 500_001),
        );
        assert_eq!(
            destination.agent_status_for_test().agent.state,
            AgentState::Busy
        );
        let (mut next, _held, outgoing) =
            adopt_with_observer(&mut destination, path, false, true, None);
        assert_eq!(outgoing.unwrap().lifecycle.unwrap().claude.parent, parent);
        report_kind(
            &mut next,
            "claude",
            permission_sample(Status::Active, 500_000),
        );
        assert_eq!(next.agent_status_for_test().agent.state, AgentState::Busy);
    }
}

// Read the generation carried by the real callback, including its destination routing.
fn enroll_restored_claude(screen: &mut Screen) -> Instant {
    let (callbacks, enrolled) = std::sync::mpsc::channel();
    screen.core.restored_observer = Some(std::sync::Arc::new(move |_, _, publish| {
        callbacks
            .send(publish)
            .expect("record registered publisher");
        Ok(())
    }));
    let (sender, receiver) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(sender));
    screen.agents.observe_restored_claude(&screen.core, PANE);
    let publish = enrolled
        .try_recv()
        .expect("orphan enrolled for observation");
    std::thread::scope(|scope| {
        let sample = scope.spawn(move || publish(None));
        let (
            ScreenInstruction::ReconcileRestoredClaude {
                pane,
                generation,
                expected,
                input_revision,
                last_hook,
                state,
                reply,
            },
            _,
        ) = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("observer query")
        else {
            panic!("unexpected observer instruction")
        };
        let keep = screen
            .reconcile_restored_claude(
                pane,
                generation,
                &expected,
                input_revision,
                last_hook,
                state,
            )
            .unwrap();
        reply.send(keep).unwrap();
        assert!(sample.join().unwrap());
        generation
    })
}

#[test]
fn restored_claude_registry_reconciles_orphan_without_completing_a_turn() {
    for (command, state) in ["claude", "bash"].into_iter().flat_map(|command| {
        [AgentState::Idle, AgentState::Busy, AgentState::Waiting].map(|state| (command, state))
    }) {
        let (mut screen, _held1, _held2) = setup(command);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        screen
            .agents
            .invalidate_agent_lifecycle(&screen.core, PANE, "test orphan");
        let run = screen
            .tab_containing_pane(PANE)
            .unwrap()
            .pane_run_command(PANE)
            .unwrap();
        // The shared fixture launches the requested agent or shell through env.
        assert_eq!(run.command, std::path::PathBuf::from("env"));
        assert_eq!(run.args.last().map(String::as_str), Some(command));
        let info = screen.get_pane_info(PANE).unwrap();
        let expected = info.process.agent.unwrap();
        let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
        let generation = enroll_restored_claude(&mut screen);
        screen
            .tab_containing_pane_mut(PANE)
            .unwrap()
            .get_pane_with_id_mut(PANE)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\x1b]7501;state=blocked:app=claude\x07".to_vec());
        assert!(screen
            .reconcile_restored_claude(
                PANE,
                generation,
                &expected,
                revision,
                info.process.last_hook_at_ms,
                None
            )
            .unwrap());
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
        assert!(screen
            .reconcile_restored_claude(
                PANE,
                generation,
                &expected,
                revision,
                info.process.last_hook_at_ms,
                Some(state)
            )
            .unwrap());
        let current = screen.get_pane_info(PANE).unwrap();
        assert_eq!(current.process.agent.unwrap().state, state);
        assert_eq!(
            current.process.program_status.current.unwrap().state(),
            yinz_types::program_status::ProgramState::Blocked
        );
        for sample in [AgentState::Busy, AgentState::Waiting, AgentState::Idle] {
            assert!(screen
                .reconcile_restored_claude(
                    PANE,
                    generation,
                    &expected,
                    revision,
                    info.process.last_hook_at_ms,
                    Some(sample)
                )
                .unwrap());
            assert!(screen
                .reconcile_restored_claude(
                    PANE,
                    generation,
                    &expected,
                    revision,
                    info.process.last_hook_at_ms,
                    None
                )
                .unwrap());
            let agent = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
            assert_eq!(agent.state, sample);
            assert_eq!(agent.wait_needs_a_person, sample == AgentState::Waiting);
        }
        assert!(!reported_lifecycle(
            &screen,
            "claude",
            expected.session_id.as_deref().unwrap()
        ));
    }
}

#[test]
fn restored_claude_registry_rejects_superseded_observations() {
    for supersede in [
        "generation",
        "input",
        "hook",
        "conversation",
        "lifecycle",
        "closed",
    ] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        screen
            .agents
            .invalidate_agent_lifecycle(&screen.core, PANE, "test orphan");
        let info = screen.get_pane_info(PANE).unwrap();
        let expected = info.process.agent.unwrap();
        let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
        let generation = enroll_restored_claude(&mut screen);
        let mut sent_revision = revision;
        let mut sent_hook = info.process.last_hook_at_ms;
        match supersede {
            "generation" => {
                assert_ne!(enroll_restored_claude(&mut screen), generation);
            },
            "input" => sent_revision = revision.wrapping_sub(1),
            "hook" => {
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .get_pane_with_id_mut(PANE)
                    .unwrap()
                    .terminal_mut()
                    .unwrap()
                    .set_last_hook_at_ms(info.process.last_hook_at_ms.unwrap() + 1);
            },
            "conversation" => {
                let mut replacement = expected.clone();
                replacement.session_id = Some("replacement".into());
                screen
                    .tab_containing_pane_mut(PANE)
                    .unwrap()
                    .set_pane_agent(PANE, Some(replacement));
            },
            "lifecycle" => {
                let hook = hook("UserPromptSubmit");
                report_kind(&mut screen, "claude", hook.clone());
                sent_hook = screen.get_pane_info(PANE).unwrap().process.last_hook_at_ms;
                assert!(reported_lifecycle(&screen, "claude", hook.session_id()));
            },
            "closed" => {
                screen.close_pane_explicitly(PANE, None);
            },
            _ => unreachable!(),
        }
        assert!(
            !screen
                .reconcile_restored_claude(
                    PANE,
                    generation,
                    &expected,
                    sent_revision,
                    sent_hook,
                    Some(AgentState::Idle)
                )
                .unwrap(),
            "{supersede}"
        );
        if let Some(agent) = screen.get_pane_info(PANE).and_then(|p| p.process.agent) {
            assert_eq!(agent.state, AgentState::Busy, "{supersede}");
        }
    }
}

#[test]
fn restored_claude_observer_retires_after_authoritative_report() {
    for report in ["changed", "identical", "cleared"] {
        let (mut screen, _held1, _held2) = setup("claude");
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        screen
            .agents
            .invalidate_agent_lifecycle(&screen.core, PANE, "test orphan");
        let mut initial = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        initial.run_id = Some("restored-run".into());
        initial.detail = Some("original activity".into());
        crate::screen::apply_pane_agent_report(&mut screen, PANE, Some(initial)).unwrap();
        let info = screen.get_pane_info(PANE).unwrap();
        let expected = info.process.agent.unwrap();
        let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
        let generation = enroll_restored_claude(&mut screen);
        let agent = match report {
            "changed" => {
                let mut agent = expected.clone();
                agent.state = AgentState::Waiting;
                agent.detail = Some("authoritative activity".into());
                agent.waiting_on = Some("answer a question".into());
                agent.wait_needs_a_person = true;
                Some(agent)
            },
            "identical" => Some(expected.clone()),
            "cleared" => None,
            _ => unreachable!(),
        };
        assert!(crate::screen::apply_pane_agent_report(&mut screen, PANE, agent.clone()).unwrap());
        assert_eq!(
            screen.get_pane_info(PANE).unwrap().process.agent,
            agent,
            "{report}"
        );

        assert!(
            !screen
                .reconcile_restored_claude(
                    PANE,
                    generation,
                    &expected,
                    revision,
                    info.process.last_hook_at_ms,
                    Some(AgentState::Idle)
                )
                .unwrap(),
            "{report}"
        );
        assert_eq!(
            screen.get_pane_info(PANE).unwrap().process.agent,
            agent,
            "{report}"
        );
    }
}

#[test]
fn restored_claude_observer_survives_report_deferred_for_absent_pane() {
    let (mut screen, _held1, _held2) = setup("claude");
    report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
    screen
        .agents
        .invalidate_agent_lifecycle(&screen.core, PANE, "test orphan");
    let info = screen.get_pane_info(PANE).unwrap();
    let revision = screen.core.tabs[&TabId::new(0)].agent_input_revision(PANE);
    let generation = enroll_restored_claude(&mut screen);
    // The sender reports while this pane is temporarily absent from the tab inventory.
    let tab = screen.core.tabs.remove(&TabId::new(0)).unwrap();
    assert!(!crate::screen::apply_pane_agent_report(&mut screen, PANE, None).unwrap());
    screen.core.tabs.insert(TabId::new(0), tab);
    assert!(screen
        .reconcile_restored_claude(
            PANE,
            generation,
            &info.process.agent.unwrap(),
            revision,
            info.process.last_hook_at_ms,
            Some(AgentState::Idle)
        )
        .unwrap());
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
fn restored_claude_observation_starts_for_pane_and_tab_adoption_without_tracking() {
    for path in ["pane", "tab"] {
        let (mut source, _held1, _held2) = setup("claude");
        report_kind(&mut source, "claude", hook("UserPromptSubmit"));
        source
            .agents
            .invalidate_agent_lifecycle(&source.core, PANE, "test orphan");
        let (registrations, calls) = std::sync::mpsc::channel();
        let observer: crate::RestoredAgentObserver =
            std::sync::Arc::new(move |terminal, session, _| {
                registrations.send((terminal, session)).unwrap();
                Ok(())
            });
        let expected_session = source
            .get_pane_info(PANE)
            .unwrap()
            .process
            .agent
            .unwrap()
            .session_id
            .unwrap();
        let (_destination, _held1, _held2) =
            adopt_with_observer(&mut source, path, false, false, Some(observer));
        assert_eq!(
            calls.try_iter().collect::<Vec<_>>(),
            [(TerminalId::new(7), expected_session)],
            "{path}"
        );
    }
}

/// When an acknowledged hook waits in the source's migration queue.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DeferredReport {
    None,
    BeforeCapture,
    BeforeRelease,
}

/// Drive the source half of a live update and return its released snapshot.
fn release_for_live_update(
    source: &mut Screen,
    deferred: DeferredReport,
    forward: bool,
) -> yinz_types::session_migration::SessionMigrationSnapshot {
    use yinz_bus::migration::{self, ScreenRequest};
    use yinz_types::internal_ids::SupervisorId;
    use yinz_types::session_migration::MigrationPhase;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let operation = uuid::Uuid::new_v4().to_string();
    let (to_pty, _pty) = channels::unbounded();
    source.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let (reply, released) = crossbeam::channel::bounded(1);
    source.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: CLIENT,
        deadline: Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: forward,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    let defer = |source: &mut Screen| {
        let report = AgentReport {
            report_id: "00000000-0000-4000-8000-000000000002".into(),
            pane_id: PANE,
            state: AgentReportState::Unchanged,
            event: None,
            trace: false,
            process_id: ProcessId::new(42),
            kind: "codex".into(),
        };
        assert!(
            source
                .defer_for_migration(ScreenInstruction::AgentReport(report, Instant::now()))
                .is_none(),
            "the source must defer hooks during an update"
        );
    };
    if deferred == DeferredReport::BeforeCapture {
        defer(source);
    }
    let address = |id: TerminalId| {
        ReleasedPane::Local(ReleasedPtyHost {
            host_id: SupervisorId::new(format!("supervisor-{id:?}")),
            host_pid: ProcessId::new(42),
            control_socket: Some(directory.path().join(format!("{id:?}.sock"))),
        })
    };
    let terminals = [TerminalId::new(1), TerminalId::new(7)];
    source.session_migration(ScreenRequest::InputDrained {
        operation: operation.clone(),
        result: Ok(terminals.iter().map(|id| (*id, address(*id))).collect()),
    });
    let captured = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(captured.phase, MigrationPhase::Releasing);
    // A deferred hook is forwarded to the replacement, so its pane's tracking still travels.
    assert_eq!(tracked_pane(&captured).is_some(), forward, "{deferred:?}");
    if deferred == DeferredReport::BeforeRelease {
        defer(source);
    }
    source.session_migration(ScreenRequest::Released {
        operation,
        results: terminals
            .iter()
            .map(|id| {
                (
                    *id,
                    Ok(yinz_bus::warp::ReleasedPaneForWarp {
                        pane: address(*id),
                        run_command: RunCommand::default(),
                    }),
                )
            })
            .collect(),
    });
    let snapshot = released
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.phase, MigrationPhase::Released);
    // A destination reads the durable copy, which must match the acknowledged one.
    assert_eq!(
        serde_json::to_value(
            &migration::load_snapshot(&path, &snapshot.operation)
                .unwrap()
                .tabs
        )
        .unwrap(),
        serde_json::to_value(&snapshot.tabs).unwrap()
    );
    snapshot
}

/// The migrated pane for `PANE`, located by its recorded source identity.
fn migrated_pane(
    snapshot: &yinz_types::session_migration::SessionMigrationSnapshot,
) -> &WarpedPane {
    snapshot
        .tabs
        .iter()
        .find_map(|tab| {
            tab.terminal_states
                .iter()
                .zip(
                    tab.payload
                        .tiled_panes
                        .iter()
                        .chain(&tab.payload.floating_panes),
                )
                .find_map(|((id, _), pane)| (*id == PANE).then_some(pane))
        })
        .expect("the agent pane is migrated")
}

fn tracked_pane(
    snapshot: &yinz_types::session_migration::SessionMigrationSnapshot,
) -> Option<&yinz_types::agent::tracking::AgentTrackingHandoff> {
    migrated_pane(snapshot).agent_tracking.as_ref()
}

fn adopt_live_update(snapshot: &yinz_types::session_migration::SessionMigrationSnapshot) -> Screen {
    let pane = migrated_pane(snapshot).clone();
    let kind = pane.agent.as_ref().unwrap().kind.clone();
    let (mut destination, _messages, writes) = setup_tracking(&kind);
    keep_draining(writes);
    destination.agents.stage_transfer_identity(
        PANE,
        (pane.agent, pane.agent_tracking, pane.launch_settings),
    );
    assert!(destination.restore_staged_transfer_state(PANE));
    destination
}

#[test]
fn live_update_carries_idle_lifecycle_so_the_agent_stays_promptable() {
    let (mut source, _held1, _held2) = setup("codex");
    report(&mut source, hook("SessionStart"));
    assert!(source.agent_status_for_test().ready);
    let expected = source.capture_agent_tracking(PANE).unwrap();
    let snapshot = release_for_live_update(&mut source, DeferredReport::None, true);
    assert_eq!(
        tracked_pane(&snapshot).unwrap().lifecycle,
        expected.lifecycle
    );
    assert!(
        snapshot.tabs.iter().all(|tab| tab
            .payload
            .tiled_panes
            .iter()
            .chain(&tab.payload.floating_panes)
            .filter(|pane| pane.agent_tracking.is_some())
            .count()
            <= 1),
        "only the agent pane carries tracking"
    );

    assert!(
        migrated_pane(&snapshot).agent_input.is_some(),
        "Codex's transferred input travels with its tracking"
    );
    let destination = adopt_live_update(&snapshot);
    assert!(reported_lifecycle(&destination, "codex", "conversation"));
    let status = destination.agent_status_for_test();
    assert!(status.prompt_supported, "{status:?}");
    assert!(status.readiness.unwrap().failures().is_empty());
    assert!(status.ready);
}

#[test]
fn plugin_background_work_survives_a_live_update() {
    let kind = "samplebot";
    let background = |name: &str, report: serde_json::Value| {
        with_fields(&hook(name), json!({ "background_work": report }))
    };
    let (mut source, _held1, _held2) = setup_tracking(kind);
    report_kind(
        &mut source,
        kind,
        background(
            "SessionStart",
            json!({"state": "running", "task_ids": ["task"]}),
        ),
    );
    let snapshot = release_for_live_update(&mut source, DeferredReport::None, true);
    let mut destination = adopt_live_update(&snapshot);
    let status = destination.agent_status_for_test();
    assert!(status.background);
    assert_eq!(status.background_tasks, ["task"]);
    report_kind(
        &mut destination,
        kind,
        background("BackgroundWork", json!({"state": "ended"})),
    );
    assert!(!destination.agent_status_for_test().background);

    // A version without the report saved no background state.
    let mut saved = serde_json::to_value(&snapshot).unwrap();
    fn forget(value: &mut serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(fields) => {
                usize::from(fields.remove("background_work").is_some())
                    + fields.values_mut().map(forget).sum::<usize>()
            },
            serde_json::Value::Array(items) => items.iter_mut().map(forget).sum(),
            _ => 0,
        }
    }
    assert_eq!(forget(&mut saved), 1);
    let older = serde_json::from_value(saved).unwrap();
    let destination = adopt_live_update(&older);
    assert!(reported_lifecycle(&destination, kind, "conversation"));
    assert!(!destination.agent_status_for_test().background);
}

#[test]
fn plugin_composer_report_survives_a_live_update() {
    use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
    let (kind, owner) = ("composer-update-test", 71_220);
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
    let (mut source, _held1, _held2) = setup_tracking(kind);
    report_kind(&mut source, kind, hook("SessionStart"));
    report_kind(
        &mut source,
        kind,
        with_fields(
            &hook("Composer"),
            json!({"composer": {"state": "not_empty", "marker": "yz0123abcd"}}),
        ),
    );
    assert!(source.agent_status_for_test().clear_draft_supported);
    let snapshot = release_for_live_update(&mut source, DeferredReport::None, true);
    let destination = adopt_live_update(&snapshot);
    assert!(destination.agent_status_for_test().clear_draft_supported);

    // A version without the report saved nothing about the composer.
    let mut saved = serde_json::to_value(&snapshot).unwrap();
    fn forget(value: &mut serde_json::Value) -> usize {
        match value {
            serde_json::Value::Object(fields) => {
                usize::from(fields.remove("composer").is_some())
                    + fields.values_mut().map(forget).sum::<usize>()
            },
            serde_json::Value::Array(items) => items.iter_mut().map(forget).sum(),
            _ => 0,
        }
    }
    assert_eq!(forget(&mut saved), 1);
    let older = serde_json::from_value(saved).unwrap();
    let destination = adopt_live_update(&older);
    assert!(reported_lifecycle(&destination, kind, "conversation"));
    assert!(!destination.agent_status_for_test().clear_draft_supported);
    unregister_owner(owner);
}

/// Take the source's agent reports as the coordinator does once the source gave up its name.
fn take_agent_reports(source: &mut Screen, operation: &str) -> Result<Vec<AgentReport>, String> {
    use yinz_bus::migration::ScreenRequest;
    let (to_screen, queued): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    source.core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let (reply, taken) = crossbeam::channel::bounded(1);
    source.session_migration(ScreenRequest::TakeAgentReports {
        operation: operation.into(),
        reply,
    });
    // The handover marker queues behind every report accepted before the seal.
    if let Ok((ScreenInstruction::SessionMigration(marker), _)) = queued.try_recv() {
        source.session_migration(marker);
    }
    taken
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
}

fn agent_reports_sealed(screen: &Screen) -> bool {
    *screen.core.bus.senders.agent_reports_sealed.lock().unwrap()
}

#[test]
fn live_update_keeps_lifecycle_and_hands_over_deferred_source_hooks() {
    for deferred in [DeferredReport::BeforeCapture, DeferredReport::BeforeRelease] {
        let (mut source, _held1, _held2) = setup("codex");
        report(&mut source, hook("SessionStart"));
        let snapshot = release_for_live_update(&mut source, deferred, true);
        let pane = migrated_pane(&snapshot);
        assert!(pane.agent_tracking.is_some(), "{deferred:?}");
        assert!(pane.agent_input.is_some(), "{deferred:?}");

        let taken = take_agent_reports(&mut source, &snapshot.operation).unwrap();
        assert_eq!(
            taken.iter().map(|r| r.pane_id).collect::<Vec<_>>(),
            vec![PANE],
            "{deferred:?}"
        );
        assert!(agent_reports_sealed(&source), "{deferred:?}");
        // The source keeps its copy, so a rollback still replays the hook.
        assert!(
            source
                .transfer
                .migration_deferred
                .iter()
                .any(|event| matches!(event, ScreenInstruction::AgentReport(..))),
            "{deferred:?}"
        );

        let destination = adopt_live_update(&snapshot);
        assert!(destination.agent_status_for_test().ready, "{deferred:?}");
    }
}

#[test]
fn live_update_without_report_forwarding_carries_no_tracking() {
    for deferred in [DeferredReport::None, DeferredReport::BeforeRelease] {
        let (mut source, _held1, _held2) = setup("codex");
        report(&mut source, hook("SessionStart"));
        let snapshot = release_for_live_update(&mut source, deferred, false);
        let pane = migrated_pane(&snapshot);
        assert!(pane.agent_tracking.is_none(), "{deferred:?}");
        assert!(pane.agent.is_some(), "identity still travels: {deferred:?}");
        assert!(
            take_agent_reports(&mut source, &snapshot.operation).is_err(),
            "an older coordinator never takes reports: {deferred:?}"
        );
        assert!(!agent_reports_sealed(&source), "{deferred:?}");

        let destination = adopt_live_update(&snapshot);
        let status = destination.agent_status_for_test();
        assert!(!status.prompt_supported, "{deferred:?}");
        assert_eq!(
            status.readiness.unwrap().failures(),
            vec!["lifecycle_missing"],
            "{deferred:?}"
        );
    }
}

#[test]
fn live_update_rollback_unseals_agent_reports() {
    use yinz_bus::migration::ScreenRequest;
    let (mut source, _held1, _held2) = setup("codex");
    report(&mut source, hook("SessionStart"));
    let snapshot = release_for_live_update(&mut source, DeferredReport::BeforeRelease, true);
    take_agent_reports(&mut source, &snapshot.operation).unwrap();
    assert!(agent_reports_sealed(&source));
    let (reply, _) = crossbeam::channel::bounded(1);
    source.session_migration(ScreenRequest::Abort {
        operation: snapshot.operation.clone(),
        reply,
    });
    assert!(
        !agent_reports_sealed(&source),
        "a source taking back its session must accept hooks again"
    );
}

#[test]
fn live_update_lifecycle_requires_the_same_kind_and_conversation() {
    for mismatch in ["conversation", "kind"] {
        let (mut source, _held1, _held2) = setup("codex");
        report(&mut source, hook("SessionStart"));
        let mut snapshot = release_for_live_update(&mut source, DeferredReport::None, true);
        let payload = &mut snapshot.tabs[0].payload;
        let pane = payload
            .tiled_panes
            .iter_mut()
            .chain(payload.floating_panes.iter_mut())
            .find(|pane| pane.agent_tracking.is_some())
            .unwrap();
        let lifecycle = pane
            .agent_tracking
            .as_mut()
            .unwrap()
            .lifecycle
            .as_mut()
            .unwrap();
        match mismatch {
            "conversation" => lifecycle.conversation = "other".into(),
            _ => lifecycle.kind = "claude".into(),
        }
        let destination = adopt_live_update(&snapshot);
        assert!(
            !reported_lifecycle(&destination, "codex", "conversation")
                && !destination.agent_status_for_test().prompt_supported,
            "{mismatch}"
        );
    }
}

#[test]
fn live_update_resolves_a_submission_still_pending_at_capture() {
    let (mut source, _held, writes) = setup_tracking("codex");
    report(&mut source, hook("SessionStart"));
    let mut request = prompt(true);
    if let AgentRequest::Prompt { submission_id, .. } = &mut request {
        *submission_id = Some("update-request".into());
    }
    source.agent_control_with_clear(request, CLIENT, &writes);
    finish_paste(&writes);
    report(&mut source, hook("UserPromptSubmit"));
    let snapshot = release_for_live_update(&mut source, DeferredReport::None, true);
    // No request carries over to resolve it, so the replacement must not wait forever.
    let submission = &tracked_pane(&snapshot).unwrap().submissions[0];
    assert_eq!(submission.id, "update-request");
    assert_eq!(
        submission.result.as_ref().unwrap().outcome,
        AgentOutcome::TargetChanged
    );

    let mut destination = adopt_live_update(&snapshot);
    let (reply, result) = std::sync::mpsc::channel();
    destination.agent_control_at(
        AgentRequest::WaitTurn {
            pane_id: PANE,
            expected_session_id: Some("conversation".into()),
            submission_id: "update-request".into(),
            timeout_ms: 30_000,
        },
        crate::screen::agent_control::Reply::Host(reply),
        Instant::now(),
    );
    assert_eq!(
        result.try_recv().unwrap().outcome,
        AgentOutcome::TargetChanged
    );
}

#[test]
fn recorded_kind_controls_warp_tracking_without_losing_terminal_state() {
    use yinz_types::agent::provider::with_snapshot;
    with_snapshot(&probe_registry("exact"), || {
        let (mut source, _messages, _writes) = setup(PROBE_COMMAND);
        report_kind(&mut source, PROBE, hook("SessionStart"));
        check_probe(&source, "exact");
        let handoff = source.capture_agent_tracking(PANE).unwrap();
        assert!(handoff.lifecycle.is_some());
        let state = source
            .tab_containing_pane(PANE)
            .unwrap()
            .get_pane_with_id(PANE)
            .unwrap()
            .terminal()
            .unwrap()
            .terminal_state()
            .unwrap();
        for mode in ["missing", "alias", "basename", "status", "exact"] {
            let (mut destination, messages, writes) = setup(PROBE_COMMAND);
            destination
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(7), b"\x1b[?2004l".to_vec())
                .unwrap();
            destination.agents.stage_terminal_state(PANE, state.clone());
            with_snapshot(&probe_registry(mode), || {
                adopt_handoff(&mut destination, &handoff);
                let status = destination.agent_status_for_test();
                assert_eq!(status.agent, handoff.agent);
                assert!(status.readiness.unwrap().bracketed_paste);
                assert_eq!(status.status_available, matches!(mode, "exact" | "status"));
                assert_eq!(status.ready, mode == "exact");
            });
            let accepted = matches!(mode, "exact" | "status");
            assert_eq!(
                reported_lifecycle(&destination, PROBE, "conversation"),
                accepted
            );
            assert_eq!(destination.agent_status_for_test().ready, accepted);
            destination.agent_control_with_clear(prompt(false), CLIENT, &writes);
            if accepted {
                finish_probe(&mut destination, &writes, "review");
                report_kind(
                    &mut destination,
                    PROBE,
                    submit_hook("Probe: review", "next"),
                );
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::Submitted
                );
            } else {
                destination.refresh_agent_controls_at(Instant::now() + Duration::from_secs(2));
                assert_eq!(
                    replies(&messages, CLIENT)[0].outcome,
                    AgentOutcome::StatusUnavailable
                );
                assert!(finish_paste(&writes).is_empty());
            }
        }
    });
}
