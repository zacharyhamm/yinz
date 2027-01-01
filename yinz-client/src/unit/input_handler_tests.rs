use super::*;
use crate::os_input_output::ServerConnection;
use crate::test_support::FakeClientOsApi;
use yinz_runtime::channels;
use yinz_types::internal_ids::SessionName;
use yinz_types::mouse::MouseEventType;

#[test]
fn detaching_keeps_a_distinct_exit_reason_from_quitting() {
    for (action, expected) in [
        (Action::Quit, ExitReason::Normal),
        (Action::Detach, ExitReason::NormalDetached),
    ] {
        let os = FakeClientOsApi::default();
        let (client_tx, client_rx) = channels::unbounded();
        let (_input_tx, input_rx) = channels::unbounded();
        let nested = NestedReannounce::spawn(Box::new(os.clone()), "exit-test".into());
        nested.stop();
        let mut handler = InputHandler::new(
            Box::new(os),
            CommandIsExecuting::new(),
            Options::default(),
            SenderWithContext::new(client_tx),
            input_rx,
            input_control_channel().1,
            nested,
        );
        assert!(handler.dispatch_action(action, None));
        let (ClientInstruction::Exit(actual), _) = client_rx.try_recv().unwrap() else {
            panic!("expected the client loop to exit");
        };
        assert_eq!(actual, expected);
    }
    assert_ne!(
        ExitReason::Normal.message(None),
        ExitReason::NormalDetached.message(None)
    );
}

#[test]
fn opening_a_pane_blocks_input_before_sending_the_action() {
    use yinz_types::data::NewPanePlacement;
    for action in [
        Action::NewPane {
            direction: None,
            pane_name: None,
            start_suppressed: false,
        },
        Action::NewTiledPane {
            direction: None,
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            borderless: None,
            tab_id: None,
        },
        Action::NewFloatingPane {
            command: None,
            pane_name: None,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
    ] {
        let os = FakeClientOsApi::default();
        let sent = os.sent_to_server.clone();
        let mut command = CommandIsExecuting::new();
        let executing = command.clone();
        let request = action.clone();
        let input = std::thread::spawn(move || {
            let (client_tx, _client_rx) = channels::unbounded();
            let (_input_tx, input_rx) = channels::unbounded();
            let nested = NestedReannounce::spawn(Box::new(os.clone()), "pane-test".into());
            nested.stop();
            let mut handler = InputHandler::new(
                Box::new(os),
                executing,
                Options::default(),
                SenderWithContext::new(client_tx),
                input_rx,
                input_control_channel().1,
                nested,
            );
            assert!(!handler.dispatch_action(request, None));
        });
        // The server can respond as soon as it receives the action. A later
        // block could lose that reply or send the next key to the old pane.
        sent.wait_until(
            "the pane action",
            std::time::Duration::from_secs(5),
            |messages| {
                messages.iter().find_map(|message| match message {
                    ClientToServerMsg::Action {
                        action: received, ..
                    } if *received == action => Some(()),
                    _ => None,
                })
            },
        );
        let blocked = command.input_is_blocked();
        command.unblock_input_thread();
        input.join().unwrap();
        assert!(blocked, "{action:?}");
    }
}

#[test]
fn configured_mouse_mode_preserves_manual_toggles_until_configuration_changes() {
    for configured in [None, Some(true), Some(false)] {
        let (client_tx, _client_rx) = channels::unbounded();
        let (_input_tx, input_rx) = channels::unbounded();
        let reannounce = NestedReannounce::spawn(
            Box::new(FakeClientOsApi::default()),
            SessionName::from("mouse-mode-test"),
        );
        reannounce.stop();
        let mut handler = InputHandler::new(
            Box::new(FakeClientOsApi::default()),
            CommandIsExecuting::new(),
            Options {
                mouse_mode: configured,
                ..Default::default()
            },
            SenderWithContext::new(client_tx),
            input_rx,
            input_control_channel().1,
            reannounce,
        );
        let enabled = configured.unwrap_or(true);
        handler.mouse_mode_active = enabled;
        if enabled {
            handler.held_buttons.push(MouseButtons::LEFT);
        }
        handler.dispatch_action(Action::ToggleMouseMode, None);
        assert_eq!(handler.mouse_mode_active, !enabled);
        assert!(handler.held_buttons.is_empty());
        for _ in 0..2 {
            handler.set_configured_mouse_mode(enabled);
            assert_eq!(handler.mouse_mode_active, !enabled);
        }
        handler.set_configured_mouse_mode(!enabled);
        assert_eq!(handler.options.mouse_mode, Some(!enabled));
        handler.dispatch_action(Action::ToggleMouseMode, None);
        handler.set_configured_mouse_mode(!enabled);
        assert_eq!(handler.mouse_mode_active, enabled);
        handler.set_configured_mouse_mode(enabled);
        if enabled {
            handler.held_buttons.push(MouseButtons::RIGHT);
        }
        handler.set_configured_mouse_mode(!enabled);
        assert_eq!(handler.mouse_mode_active, !enabled);
        assert!(handler.held_buttons.is_empty());
    }
}

#[test]
fn text_area_reports_carry_the_grid_observed_by_the_reporting_client() {
    use yinz_ipc::ipc::PixelDimensions;
    use yinz_types::pane_size::{Size, SizeInPixels};
    let os_api = FakeClientOsApi::default();
    let (client_tx, _client_rx) = channels::unbounded();
    let (_input_tx, input_rx) = channels::unbounded();
    let reannounce = NestedReannounce::spawn(
        Box::new(os_api.clone()),
        SessionName::from("pixel-report-test"),
    );
    reannounce.stop();
    let mut handler = InputHandler::new(
        Box::new(os_api.clone()),
        CommandIsExecuting::new(),
        Options::default(),
        SenderWithContext::new(client_tx),
        input_rx,
        input_control_channel().1,
        reannounce,
    );
    let area = SizeInPixels {
        width: 800,
        height: 480,
    };
    handler.handle_stdin_ansi_instruction(AnsiStdinInstruction::PixelDimensions(PixelDimensions {
        text_area_size: Some(area),
        ..Default::default()
    }));
    assert_eq!(
        os_api.sent_messages(),
        vec![ClientToServerMsg::TerminalPixelDimensions {
            pixel_dimensions: PixelDimensions {
                text_area_size: Some(area),
                text_area_grid_size: Some(Size { cols: 80, rows: 24 }),
                character_cell_size: None,
            }
        }]
    );
}

#[test]
fn offline_and_stale_keyboard_paste_and_mouse_input_are_discarded_after_replacement() {
    let os = FakeClientOsApi::new();
    let command = CommandIsExecuting::new();
    let recovery = crate::remote_recovery::Recovery::new(
        "host".into(),
        command.clone(),
        &Default::default(),
        &Default::default(),
    );
    os.set_remote_recovery(Some(recovery.control.clone()))
        .unwrap();
    let (client_tx, _client_rx) = channels::unbounded();
    let (input_tx, input_rx) = channels::unbounded();
    let input_tx = SenderWithContext::new(input_tx);
    let key = KeyWithModifier::new(yinz_types::keys::BareKey::Char('x'));
    for stamp in [(0, true), (0, false)] {
        for instruction in [
            InputInstruction::KeyWithModifierEvent(key.clone(), b"x".to_vec(), false),
            InputInstruction::KeyEvent(InputEvent::Paste("OFFLINE".into()), Vec::new()),
            InputInstruction::KeyEvent(
                InputEvent::Mouse(TermwizMouseEvent {
                    x: 10,
                    y: 10,
                    event_type: MouseEventType::Press,
                    mouse_buttons: MouseButtons::LEFT,
                    modifiers: Modifiers::NONE,
                }),
                Vec::new(),
            ),
        ] {
            input_tx
                .send(InputInstruction::FromGeneration(
                    stamp,
                    Box::new(instruction),
                ))
                .unwrap();
        }
    }
    input_tx
        .send(InputInstruction::FromGeneration(
            (1, true),
            Box::new(InputInstruction::KeyEvent(
                InputEvent::Paste("CURRENT".into()),
                Vec::new(),
            )),
        ))
        .unwrap();
    input_tx.send(InputInstruction::Exit).unwrap();
    recovery.control.lost(0, "EOF".into());
    recovery.control.replacing();
    recovery.control.repainted();
    let nested = NestedReannounce::spawn(Box::new(os.clone()), "input-recovery".into());
    nested.stop();
    InputHandler::new(
        Box::new(os.clone()),
        command,
        Options::default(),
        SenderWithContext::new(client_tx),
        input_rx,
        input_control_channel().1,
        nested,
    )
    .handle_input();
    assert_eq!(
        os.sent_messages(),
        vec![ClientToServerMsg::Paste("CURRENT".into())]
    );
}

#[test]
fn offline_focus_changes_survive_recovery_and_queued_generation_changes() {
    use crate::remote_recovery::Phase;

    for phase in [Phase::Reconnecting, Phase::Repainting, Phase::Connected] {
        for (focused, final_focus) in [
            (false, InputInstruction::HostTerminalFocusChanged(false)),
            (
                false,
                InputInstruction::KeyEvent(InputEvent::FocusLost, Vec::new()),
            ),
            (true, InputInstruction::HostTerminalFocusChanged(true)),
            (
                true,
                InputInstruction::KeyEvent(InputEvent::FocusGained, Vec::new()),
            ),
        ] {
            let os = FakeClientOsApi::new();
            let command = CommandIsExecuting::new();
            let recovery = crate::remote_recovery::Recovery::new(
                "host".into(),
                command.clone(),
                &Default::default(),
                &Default::default(),
            );
            os.set_remote_recovery(Some(recovery.control.clone()))
                .unwrap();
            os.send_to_server(ClientToServerMsg::HostTerminalFocusChanged { focused: true });
            recovery.control.lost(0, "EOF".into());
            if phase != Phase::Reconnecting {
                recovery.control.replacing();
            }
            if phase == Phase::Connected {
                recovery.control.repainted();
            }
            let (client_tx, _client_rx) = channels::unbounded();
            let (input_tx, input_rx) = channels::unbounded();
            let input_tx = SenderWithContext::new(input_tx);
            // Both focus representations describe this terminal even when queued
            // before a generation change or read during the outage.
            for (stamp, instruction) in [
                ((0, true), InputInstruction::HostTerminalFocusChanged(false)),
                (
                    (0, false),
                    InputInstruction::KeyEvent(InputEvent::FocusGained, Vec::new()),
                ),
                (
                    (0, false),
                    InputInstruction::KeyEvent(InputEvent::FocusLost, Vec::new()),
                ),
                ((0, false), final_focus),
                (
                    (0, false),
                    InputInstruction::KeyEvent(InputEvent::Paste("OFFLINE".into()), Vec::new()),
                ),
            ] {
                input_tx
                    .send(InputInstruction::FromGeneration(
                        stamp,
                        Box::new(instruction),
                    ))
                    .unwrap();
            }
            input_tx.send(InputInstruction::Exit).unwrap();
            let nested = NestedReannounce::spawn(Box::new(os.clone()), "focus-recovery".into());
            nested.stop();
            InputHandler::new(
                Box::new(os.clone()),
                command,
                Options::default(),
                SenderWithContext::new(client_tx),
                input_rx,
                input_control_channel().1,
                nested,
            )
            .handle_input();
            let before_replay = os.sent_messages();
            assert!(!before_replay
                .iter()
                .any(|msg| matches!(msg, ClientToServerMsg::Paste(_))));
            if phase == Phase::Reconnecting {
                assert_eq!(before_replay.len(), 1, "offline focus must only be cached");
                recovery.control.replacing();
            }
            recovery.control.replay(&os);
            let replayed: Vec<_> = os.sent_messages()[before_replay.len()..]
                .iter()
                .filter_map(|msg| match msg {
                    ClientToServerMsg::HostTerminalFocusChanged { focused } => Some(*focused),
                    _ => None,
                })
                .collect();
            assert_eq!(replayed, vec![focused], "{phase:?}");
        }
    }
}

#[test]
fn fresh_keyboard_paste_and_ctrl_c_after_recovery_reach_the_healthy_server() {
    let os = FakeClientOsApi::new();
    let command = CommandIsExecuting::new();
    let recovery = crate::remote_recovery::Recovery::new(
        "host".into(),
        command.clone(),
        &Default::default(),
        &Default::default(),
    );
    os.set_remote_recovery(Some(recovery.control.clone()))
        .unwrap();
    recovery.control.lost(0, "outage".into());
    recovery.control.replacing();
    recovery.control.repainted();
    let (client_tx, _client_rx) = channels::unbounded();
    let (input_tx, input_rx) = channels::unbounded();
    let input_tx = SenderWithContext::new(input_tx);
    let key = KeyWithModifier::new(yinz_types::keys::BareKey::Char('x'));
    let ctrl_c = KeyWithModifier::new(yinz_types::keys::BareKey::Char('c')).with_ctrl_modifier();
    for instruction in [
        InputInstruction::KeyWithModifierEvent(key.clone(), b"x".to_vec(), false),
        InputInstruction::KeyEvent(InputEvent::Paste("fresh".into()), Vec::new()),
        InputInstruction::KeyWithModifierEvent(ctrl_c.clone(), vec![3], false),
    ] {
        input_tx
            .send(InputInstruction::FromGeneration(
                (1, true),
                Box::new(instruction),
            ))
            .unwrap();
    }
    input_tx.send(InputInstruction::Exit).unwrap();
    let nested = NestedReannounce::spawn(Box::new(os.clone()), "fresh-input".into());
    nested.stop();
    InputHandler::new(
        Box::new(os.clone()),
        command,
        Options::default(),
        SenderWithContext::new(client_tx),
        input_rx,
        input_control_channel().1,
        nested,
    )
    .handle_input();
    assert!(!recovery.interrupted());
    assert_eq!(
        os.sent_messages(),
        vec![
            ClientToServerMsg::Key {
                key,
                raw_bytes: b"x".to_vec(),
                is_kitty_keyboard_protocol: false
            },
            ClientToServerMsg::Paste("fresh".into()),
            ClientToServerMsg::Key {
                key: ctrl_c,
                raw_bytes: vec![3],
                is_kitty_keyboard_protocol: false
            },
        ]
    );
}

#[test]
fn ctrl_c_during_recovery_cancels_locally_and_is_not_sent_to_the_server() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let os = FakeClientOsApi::new();
    let command = CommandIsExecuting::new();
    let recovery = crate::remote_recovery::Recovery::new(
        "host".into(),
        command.clone(),
        &Default::default(),
        &Default::default(),
    );
    os.set_remote_recovery(Some(recovery.control.clone()))
        .unwrap();
    recovery.control.lost(0, "EOF".into());
    let (client_tx, _client_rx) = channels::unbounded();
    let (input_tx, input_rx) = channels::unbounded();
    let input_tx = SenderWithContext::new(input_tx);
    input_tx
        .send(InputInstruction::FromGeneration(
            (0, false),
            Box::new(InputInstruction::KeyWithModifierEvent(
                KeyWithModifier::new(yinz_types::keys::BareKey::Char('c')).with_ctrl_modifier(),
                b"\x1b[99;5u".to_vec(),
                true,
            )),
        ))
        .unwrap();
    input_tx.send(InputInstruction::Exit).unwrap();
    let nested = NestedReannounce::spawn(Box::new(os.clone()), "input-cancel".into());
    nested.stop();
    InputHandler::new(
        Box::new(os.clone()),
        command,
        Options::default(),
        SenderWithContext::new(client_tx),
        input_rx,
        input_control_channel().1,
        nested,
    )
    .handle_input();
    assert!(recovery.interrupted());
    assert!(os.sent_messages().is_empty());
}

#[test]
fn screensaver_forwards_mouse_and_consumes_only_wake_keyboard_or_paste() {
    use yinz_key_codec::vendored::termwiz::input::{KeyCode, KeyEvent};
    use yinz_types::keys::BareKey;

    let key = KeyWithModifier::new(BareKey::Char('x'));
    for (instruction, forwarded) in [
        (
            InputInstruction::KeyEvent(
                InputEvent::Key(KeyEvent {
                    key: KeyCode::Char('x'),
                    modifiers: Modifiers::NONE,
                }),
                b"x".to_vec(),
            ),
            ClientToServerMsg::Key {
                key: key.clone(),
                raw_bytes: b"x".to_vec(),
                is_kitty_keyboard_protocol: false,
            },
        ),
        (
            InputInstruction::KeyWithModifierEvent(key.clone(), b"x".to_vec(), false),
            ClientToServerMsg::Key {
                key: key.clone(),
                raw_bytes: b"x".to_vec(),
                is_kitty_keyboard_protocol: false,
            },
        ),
        (
            InputInstruction::KeyWithModifierEvent(key.clone(), b"\x1b[120u".to_vec(), true),
            ClientToServerMsg::Key {
                key,
                raw_bytes: b"\x1b[120u".to_vec(),
                is_kitty_keyboard_protocol: true,
            },
        ),
        (
            InputInstruction::KeyEvent(InputEvent::Paste("text".into()), vec![]),
            ClientToServerMsg::Paste("text".into()),
        ),
    ] {
        let os = FakeClientOsApi::new();
        let mut saver =
            crate::screensaver::Screensaver::new(&Default::default(), &Default::default()).unwrap();
        saver
            .tick(
                &os,
                None,
                std::time::Instant::now() + std::time::Duration::from_secs(61),
                true,
            )
            .unwrap();
        assert!(saver.active());
        let (client_tx, client_rx) = channels::unbounded();
        let (input_tx, input_rx) = channels::unbounded();
        let input_tx = SenderWithContext::new(input_tx);
        let mut expected = Vec::new();
        let position = Position::new(4, 4);
        for (mouse_buttons, event) in [
            (
                MouseButtons::NONE,
                MouseEvent::new_buttonless_motion(position),
            ),
            (
                MouseButtons::LEFT,
                MouseEvent::new_left_press_event(position),
            ),
            (
                MouseButtons::VERT_WHEEL,
                MouseEvent {
                    event_type: MouseEventType::Press,
                    wheel_down: true,
                    position,
                    ..MouseEvent::new()
                },
            ),
        ] {
            input_tx
                .send(InputInstruction::KeyEvent(
                    InputEvent::Mouse(TermwizMouseEvent {
                        x: 5,
                        y: 5,
                        event_type: event.event_type,
                        mouse_buttons,
                        modifiers: Modifiers::NONE,
                    }),
                    vec![],
                ))
                .unwrap();
            expected.push(ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                terminal_id: None,
                client_id: None,
                is_cli_client: false,
            });
        }
        input_tx.send(instruction.clone()).unwrap();
        input_tx.send(instruction).unwrap();
        input_tx.send(InputInstruction::Exit).unwrap();
        let reannounce =
            NestedReannounce::spawn(Box::new(os.clone()), SessionName::from("screensaver-input"));
        reannounce.stop();
        let mut handler = InputHandler::new(
            Box::new(os.clone()),
            CommandIsExecuting::new(),
            Default::default(),
            SenderWithContext::new(client_tx),
            input_rx,
            input_control_channel().1,
            reannounce,
        );
        handler.activity = Some(saver.activity.clone());
        handler.handle_input();
        expected.push(forwarded);
        assert_eq!(os.sent_messages(), expected);
        assert_eq!(
            client_rx
                .try_iter()
                .filter(|(instruction, _)| matches!(instruction, ClientInstruction::UserActivity))
                .count(),
            1
        );
    }
}

#[test]
fn queued_control_comes_before_queued_input_and_a_closed_control_channel_is_left_behind() {
    let (control_tx, control_rx) = channels::unbounded();
    let (input_tx, input_rx) = channels::unbounded();
    input_tx.send("input 1").unwrap();
    control_tx.send("control 1").unwrap();
    control_tx.send("control 2").unwrap();
    input_tx.send("input 2").unwrap();
    let mut control = Some(control_rx);
    let mut received = Vec::new();
    for _ in 0..3 {
        received.push(recv_prioritized(&mut control, &input_rx).unwrap());
    }
    assert_eq!(received, ["control 1", "control 2", "input 1"]);
    drop(control_tx);
    assert_eq!(recv_prioritized(&mut control, &input_rx), Ok("input 2"));
    assert!(control.is_none());
    // Wakes for input that arrives while it waits, rather than only for control.
    let late_input = std::thread::spawn(move || input_tx.send("input 3").unwrap());
    let (_control_tx, control_rx) = channels::unbounded::<&str>();
    let mut control = Some(control_rx);
    assert_eq!(recv_prioritized(&mut control, &input_rx), Ok("input 3"));
    late_input.join().unwrap();
}

/// The client loop and the input thread each wait for room in the other's queue. With both
/// queues full and the input thread making no progress, the client loop must still get through
/// mouse-mode changes and a stale forward's completion, and the input thread must deliver them
/// once it drains.
#[test]
fn client_loop_never_waits_on_a_stalled_input_thread_and_its_messages_still_arrive() {
    use crate::client_loop::ClientLoop;
    use crate::render_budget::RenderBudget;
    use crate::stdin_ansi_parser::{ForwardKind, StdinAnsiParser};
    use crate::terminal_escapes::ClientTeardown;
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};
    use yinz_ipc::nested_session::{encode_payload, NestedSessionMessage};
    use yinz_runtime::channels::Shutdown;

    // More than any bound the input side used to have, so none could absorb them all.
    const MOUSE_CHANGES: usize = 60;
    const INPUT_CAPACITY: usize = 50;
    let os = FakeClientOsApi::default();
    let client_shutdown = Shutdown::default();
    let (client_tx, client_rx) = channels::bounded(MOUSE_CHANGES + 2);
    let client_tx = client_shutdown.sender(client_tx);
    for change in 0..MOUSE_CHANGES {
        client_tx
            .send(ClientInstruction::SetMouseMode(change % 2 == 1))
            .unwrap();
    }
    client_tx
        .send(ClientInstruction::ForwardQueryToHost {
            token: 2,
            query_bytes: b"\x1b]11;?\x1b\\".to_vec(),
            resolve_async: false,
        })
        .unwrap();
    client_tx
        .send(ClientInstruction::Exit(ExitReason::Normal))
        .unwrap();
    assert!(client_rx.is_full());

    // Each ping makes the input thread wait for room in the client loop's queue.
    let (input_tx, input_rx) = channels::bounded(INPUT_CAPACITY);
    let input_tx = SenderWithContext::new(input_tx);
    for _ in 0..INPUT_CAPACITY {
        input_tx
            .send(InputInstruction::NestedSessionFrameFromHost(
                encode_payload(&NestedSessionMessage::Ping),
            ))
            .unwrap();
    }
    assert!(input_rx.is_full());

    // The server gave up on token 1 and dispatched token 2 while its slot was still open.
    let parser = Arc::new(Mutex::new(StdinAnsiParser::new()));
    parser.lock().unwrap().open(ForwardKind::Barrier, 1);
    let (control_tx, control_rx) = input_control_channel();
    let (finished, completion) = mpsc::channel();
    let client_loop = std::thread::spawn({
        let os = os.clone();
        let parser = parser.clone();
        move || {
            let nested = NestedReannounce::spawn(
                Box::new(FakeClientOsApi::default()),
                SessionName::from("stalled-input"),
            );
            nested.stop();
            let budget = Arc::new(RenderBudget::new(100));
            let outcome = ClientLoop {
                signal_quit_supported: Default::default(),
                window_visibility: Default::default(),
                recovery: &mut None,
                send_client_instructions: None,
                sessions: &mut crate::session_switch::Sessions::new(
                    crate::test_support::test_paths(),
                    None,
                    "test".into(),
                    &Default::default(),
                    &mut Default::default(),
                ),
                remote_host: None,
                os_input: &os,
                command_is_executing: &mut CommandIsExecuting::new(),
                stdin_ansi_parser: &parser,
                send_input_control: &control_tx,
                nested_reannounce: &nested,
                teardown: ClientTeardown::new(24, false),
                synchronised_output: None,
                render_budget: &budget,
                startup_started: Instant::now(),
                splash: None,
                screensaver: None,
            }
            .run(&client_rx);
            finished.send((outcome.exit_status, client_rx)).unwrap();
        }
    });
    let (exit_status, client_rx) = completion
        .recv_timeout(Duration::from_secs(30))
        .expect("the client loop must not wait for the stalled input thread");
    client_loop.join().unwrap();
    assert_eq!(exit_status, 0);

    let reannounce = NestedReannounce::spawn(
        Box::new(FakeClientOsApi::default()),
        SessionName::from("stalled-input-drain"),
    );
    reannounce.stop();
    let input_thread = std::thread::spawn({
        let os = os.clone();
        move || {
            input_loop(
                Box::new(os),
                Options::default(),
                CommandIsExecuting::new(),
                client_tx,
                input_rx,
                control_rx,
                reannounce,
                None,
            )
        }
    });
    let mut expected_modes = vec![true];
    expected_modes.extend((0..MOUSE_CHANGES).map(|change| change % 2 == 1));
    os.mouse_modes.wait_until_described(
        "every configured mouse-mode change to reach the terminal",
        Duration::from_secs(30),
        |modes| (modes == &expected_modes).then_some(()),
        |modes| format!("{modes:?}"),
    );
    // Token 1 was closed out by the client loop; token 2's slot by its deadline on the
    // forward-timeout runtime. Both travel the control channel.
    let forwarded = |messages: &Vec<ClientToServerMsg>| -> Vec<u32> {
        messages
            .iter()
            .filter_map(|message| match message {
                ClientToServerMsg::ForwardedReplyFromHost { token, .. } => Some(*token),
                _ => None,
            })
            .collect()
    };
    os.sent_to_server.wait_until_described(
        "both forwards' completions to reach the server, in dispatch order",
        Duration::from_secs(30),
        |messages| (forwarded(messages) == [1, 2]).then_some(()),
        |messages| format!("{:?}", forwarded(messages)),
    );
    for _ in 0..INPUT_CAPACITY {
        let (instruction, _) = client_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("every ping is answered once the input thread drains");
        assert!(matches!(
            instruction,
            ClientInstruction::EmitNestedSessionFrame(_)
        ));
    }
    input_tx.send(InputInstruction::Exit).unwrap();
    input_thread.join().unwrap();
}

mod pixel_mouse {
    use super::*;
    use crate::os_input_output::{DISABLE_PIXEL_MOUSE, ENABLE_PIXEL_MOUSE};
    use crate::stdin_ansi_parser::StdinAnsiParser;
    use yinz_key_codec::vendored::termwiz::input::InputParser;

    const SUPPORTED: &str = "\x1b[?1016;2$y";
    const ON: &str = "\x1b[?1016;1$y";
    const CELL: &str = "\x1b[6;18;9t";

    /// A client whose host terminal sends these bytes. The fake terminal has 80x24 cells.
    struct Client {
        os: FakeClientOsApi,
        handler: InputHandler,
        parser: StdinAnsiParser,
        keys: InputParser,
        input: SenderWithContext<InputInstruction>,
        seen: usize,
    }

    impl Client {
        fn new() -> Self {
            let os = FakeClientOsApi::new().capturing_stdout();
            let (client_tx, _client_rx) = channels::unbounded();
            let (input, input_rx) = channels::unbounded();
            let nested = NestedReannounce::spawn(Box::new(os.clone()), "pixel-mouse".into());
            nested.stop();
            let handler = InputHandler::new(
                Box::new(os.clone()),
                CommandIsExecuting::new(),
                Options::default(),
                SenderWithContext::new(client_tx),
                input_rx,
                input_control_channel().1,
                nested,
            );
            Self {
                os,
                handler,
                parser: StdinAnsiParser::new(),
                keys: InputParser::new(),
                input: SenderWithContext::new(input),
                seen: 0,
            }
        }

        /// A client whose host reports pixels in cells of 9x18.
        fn in_pixels() -> Self {
            let mut client = Self::new();
            client.host(&[CELL, SUPPORTED, ON].concat());
            client
        }

        fn run(&mut self, instructions: Vec<InputInstruction>) {
            for instruction in instructions {
                self.input.send(instruction).unwrap();
            }
            self.input.send(InputInstruction::Exit).unwrap();
            self.handler.should_exit = false;
            self.handler.handle_input();
        }

        /// The mouse messages that these bytes of the host cause.
        fn host(&mut self, bytes: &str) -> Vec<ClientToServerMsg> {
            let output = self.parser.feed(bytes.as_bytes());
            let mut instructions = vec![InputInstruction::AnsiStdinInstructions(output.replies)];
            instructions.extend(
                self.keys
                    .parse_as_vec(&output.residue, true)
                    .into_iter()
                    .map(|event| InputInstruction::KeyEvent(event, Vec::new())),
            );
            self.run(instructions);
            self.sent()
        }

        fn sent(&mut self) -> Vec<ClientToServerMsg> {
            let sent = self.os.sent_messages();
            let new = sent[std::mem::replace(&mut self.seen, sent.len())..].to_vec();
            new.into_iter()
                .filter(|message| {
                    !matches!(message, ClientToServerMsg::TerminalPixelDimensions { .. })
                })
                .collect()
        }

        fn stdout(&self) -> String {
            String::from_utf8(self.os.stdout_bytes()).unwrap()
        }
    }

    fn motion(line: i32, column: u16) -> MouseEvent {
        MouseEvent::new_buttonless_motion(Position::new(line, column))
    }

    fn at(event: MouseEvent, place: (u16, u16)) -> ClientToServerMsg {
        ClientToServerMsg::Mouse {
            event,
            offset: PointerOffset::new(place, (9, 18)).unwrap(),
        }
    }

    fn in_cells(event: MouseEvent) -> ClientToServerMsg {
        ClientToServerMsg::Action {
            action: Action::MouseEvent { event },
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        }
    }

    #[test]
    fn mouse_positions_in_pixels_stay_inside_the_grid() {
        let mut client = Client::in_pixels();
        for (x, y, expected) in [
            (1, 1, at(motion(0, 0), (0, 0))),
            // Some hosts count from 0.
            (0, 0, at(motion(0, 0), (0, 0))),
            (9, 18, at(motion(0, 0), (8, 17))),
            (10, 19, at(motion(1, 1), (0, 0))),
            (720, 432, at(motion(23, 79), (8, 17))),
            // The host's padding belongs to no cell.
            (721, 432, in_cells(motion(23, 79))),
            (720, 433, in_cells(motion(23, 79))),
            (70_000, 70_000, in_cells(motion(23, 79))),
        ] {
            // A release lets the next motion through.
            client.host("\x1b[<0;1;1m");
            assert_eq!(
                client.host(&format!("\x1b[<35;{x};{y}M")),
                [expected],
                "{x};{y}"
            );
        }
        let press = MouseEvent::new_left_press_event(Position::new(23, 79));
        assert_eq!(
            client.host("\x1b[<0;720;432M"),
            [at(press, (8, 17))],
            "a click keeps its offset"
        );
    }

    #[test]
    fn a_mouse_outside_the_window_sends_only_what_a_drag_needs() {
        let mut client = Client::in_pixels();
        for report in ["\x1b[<35;-1;40M", "\x1b[<0;40;-1M", "\x1b[<64;-5;-5M"] {
            assert_eq!(client.host(report), [], "{report:?}");
        }
        client.host("\x1b[<0;1;1M");
        let held = MouseEvent::new_left_motion_event(Position::new(2, 0));
        assert_eq!(client.host("\x1b[<32;-1;40M"), [in_cells(held)]);
        assert_eq!(client.host("\x1b[<32;-2;40M"), [], "as from a cell host");
        for wanted in [WantedMotion::PastGrid, WantedMotion::Pixels] {
            client.run(vec![InputInstruction::SetPixelMotion(wanted)]);
            for _ in 0..2 {
                // The server scrolls a selection once for each of these.
                assert_eq!(client.host("\x1b[<32;-1;40M"), [in_cells(held)]);
            }
        }
        // A selection in the edge row wants nothing of motion inside a cell.
        client.run(vec![InputInstruction::SetPixelMotion(
            WantedMotion::PastGrid,
        )]);
        assert_eq!(client.host("\x1b[<32;1;40M\x1b[<32;2;40M"), []);
        client.run(vec![InputInstruction::SetPixelMotion(
            WantedMotion::PerCell,
        )]);
        // Leaving the grid from its last cell is no new motion either.
        let corner = MouseEvent::new_left_motion_event(Position::new(23, 79));
        assert_eq!(client.host("\x1b[<32;720;432M"), [at(corner, (8, 17))]);
        assert_eq!(client.host("\x1b[<32;720;433M\x1b[<32;720;492M"), []);
        let release = MouseEvent::new_left_release_event(Position::new(2, 0));
        assert_eq!(client.host("\x1b[<0;-1;40m"), [in_cells(release)]);
    }

    #[test]
    fn mouse_motion_inside_a_cell_is_sent_only_while_the_server_wants_it() {
        let mut client = Client::in_pixels();
        assert_eq!(client.host("\x1b[<35;1;1M").len(), 1);
        assert_eq!(client.host("\x1b[<35;2;1M\x1b[<35;9;18M"), []);
        // A click that slips by a pixel is no drag.
        assert_eq!(client.host("\x1b[<0;2;2M\x1b[<32;3;2M").len(), 1);
        assert_eq!(
            client.host("\x1b[<0;3;2m\x1b[<35;4;2M\x1b[<35;5;2M").len(),
            2,
            "the first motion after a release restores the hover"
        );

        client.run(vec![InputInstruction::SetPixelMotion(WantedMotion::Pixels)]);
        let pixel = |event, place| {
            ClientToServerMsg::PixelMotion(PixelMotion::Cell {
                event,
                offset: PointerOffset::new(place, (9, 18)).unwrap(),
            })
        };
        assert_eq!(
            client.host("\x1b[<35;6;2M\x1b[<35;10;2M"),
            [pixel(motion(0, 0), (5, 1)), at(motion(0, 1), (0, 1))]
        );
        let first = Position::new(0, 1);
        let held = MouseEvent::new_left_motion_event(first);
        assert_eq!(
            client.host("\x1b[<0;10;2M\x1b[<32;11;2M\x1b[<32;12;2M"),
            [
                at(MouseEvent::new_left_press_event(first), (0, 1)),
                // A click that slips by a pixel is no drag to a program that gets cell reports.
                pixel(held, (1, 1)),
                pixel(held, (2, 1))
            ]
        );
        client.run(vec![InputInstruction::SetPixelMotion(
            WantedMotion::PerCell,
        )]);
        assert_eq!(client.host("\x1b[<32;13;2M"), []);
    }

    #[test]
    fn a_new_attachment_forgets_that_the_mouse_was_wanted_in_pixels() {
        let mut client = Client::in_pixels();
        let recovery = crate::remote_recovery::Recovery::new(
            "host".into(),
            CommandIsExecuting::new(),
            &Default::default(),
            &Default::default(),
        );
        client
            .os
            .set_remote_recovery(Some(recovery.control.clone()))
            .unwrap();
        let wants = |client: &mut Client| {
            let stamp = recovery.control.stamp();
            client.run(vec![InputInstruction::FromGeneration(
                stamp,
                Box::new(InputInstruction::SetPixelMotion(WantedMotion::Pixels)),
            )]);
        };
        wants(&mut client);
        assert_eq!(
            client.handler.pixel_mouse.motion_wanted,
            WantedMotion::Pixels
        );
        recovery.control.lost(0, "EOF".into());
        recovery.control.replacing();
        recovery.control.repainted();
        client.host("x");
        assert_eq!(
            client.handler.pixel_mouse.motion_wanted,
            WantedMotion::PerCell
        );
        wants(&mut client);
        client.host("x");
        assert_eq!(
            client.handler.pixel_mouse.motion_wanted,
            WantedMotion::Pixels
        );
    }

    #[test]
    fn pixel_mouse_reports_need_host_support_and_a_cell_size() {
        for replies in [
            vec![CELL],
            vec![SUPPORTED],
            vec![CELL, "\x1b[?1016;0$y"],
            vec!["\x1b[?1016;4$y", CELL],
            vec!["\x1b[6;0;0t", SUPPORTED],
        ] {
            let mut client = Client::new();
            for reply in &replies {
                client.host(reply);
            }
            assert!(!client.stdout().contains(ENABLE_PIXEL_MOUSE), "{replies:?}");
            let press = MouseEvent::new_left_press_event(Position::new(4, 3));
            assert_eq!(client.host("\x1b[<0;4;5M"), [in_cells(press)]);
        }
        for replies in [[CELL, SUPPORTED], [SUPPORTED, CELL]] {
            let mut client = Client::new();
            for reply in replies {
                client.host(reply);
            }
            assert!(client.stdout().ends_with(ENABLE_PIXEL_MOUSE), "{replies:?}");
            client.host(&[ON, CELL].concat());
            assert_eq!(client.stdout().matches(ENABLE_PIXEL_MOUSE).count(), 1);
        }
        // Left on by an earlier program, it would make every cell report wrong.
        let mut client = Client::new();
        client.host(ON);
        client.host(ON);
        assert_eq!(client.stdout(), DISABLE_PIXEL_MOUSE);
    }

    #[test]
    fn enabling_the_mouse_again_asks_for_pixel_mouse_reports_again() {
        let mut client = Client::new();
        client.handler.options.mouse_mode = Some(false);
        client.host(&[CELL, SUPPORTED].concat());
        client
            .handler
            .dispatch_action(Action::ToggleMouseMode, None);
        assert!(client.stdout().ends_with(ENABLE_PIXEL_MOUSE));
        client.run(vec![InputInstruction::SetMouseMode(true)]);
        let asked = client.stdout().matches(ENABLE_PIXEL_MOUSE).count();
        assert_eq!(asked, 2, "{:?}", client.stdout());
        assert!(client.stdout().ends_with(ENABLE_PIXEL_MOUSE));
    }

    #[test]
    fn a_mouse_toggle_leaves_pixel_reports_off_until_the_mouse_is_back() {
        let mut client = Client::in_pixels();
        let toggle = |client: &mut Client| {
            client
                .handler
                .dispatch_action(Action::ToggleMouseMode, None);
        };
        toggle(&mut client);
        assert!(client.stdout().ends_with(DISABLE_PIXEL_MOUSE));
        assert!(!client.handler.mouse_mode_active);
        // Its own answer and a new cell size do not turn it on again.
        client.handler.options.mouse_mode = Some(false);
        client.host(&[SUPPORTED, CELL].concat());
        assert!(client.stdout().ends_with(DISABLE_PIXEL_MOUSE));
        toggle(&mut client);
        assert!(client.stdout().ends_with(ENABLE_PIXEL_MOUSE));
        client.handler.options.mouse_mode = Some(true);
        client.handler.set_configured_mouse_mode(false);
        assert!(client.stdout().ends_with(DISABLE_PIXEL_MOUSE));
    }
}
