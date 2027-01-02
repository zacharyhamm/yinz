use super::*;
use yinz_runtime::channels::SenderWithContext;
use yinz_types::data::InputMode;

#[test]
fn actions_without_completion_owners_do_not_wait_for_timeout() {
    for action in [
        Action::Confirm,
        Action::Deny,
        Action::SkipConfirm {
            action: Box::new(Action::NoOp),
        },
        Action::SkipConfirm {
            action: Box::new(Action::Quit),
        },
        Action::ToggleMouseMode,
        Action::NoOp,
    ] {
        let (plugin_tx, plugin_rx) = yinz_runtime::channels::unbounded();
        let (server_tx, server_rx) = yinz_runtime::channels::unbounded();
        let started = std::time::Instant::now();
        let (should_break, result) = route_action(
            action.clone(),
            ClientId::new(1),
            None,
            None,
            ThreadSenders {
                to_plugin: Some(SenderWithContext::new(plugin_tx)),
                to_server: Some(SenderWithContext::new(server_tx)),
                ..Default::default()
            },
            None,
            None,
            None,
            true,
            ActionCaller::Interactive,
        )
        .unwrap();
        // Timing is the regression: these local no-op/dispatch paths used to wait a full second.
        assert!(
            started.elapsed() < crate::completion::ACTION_COMPLETION_TIMEOUT / 2,
            "{action:?}"
        );
        assert!(
            !result.unwrap().confirmed,
            "dispatch must not claim downstream completion"
        );
        let quit = matches!(&action, Action::SkipConfirm { action } if **action == Action::Quit);
        assert_eq!(should_break, quit);
        assert_eq!(server_rx.len(), usize::from(quit));
        if quit {
            assert!(matches!(
                server_rx.try_recv().unwrap().0,
                ServerInstruction::ClientExit(_, None)
            ));
        }
        assert!(plugin_rx.is_empty());
    }
}

// Consume the notification while route_action waits for the plugin thread.
fn receive_keybind_placement(
    rx: yinz_runtime::channels::Receiver<(
        PluginInstruction,
        yinz_types::diagnostics::ErrorContext,
    )>,
    expected_focus: Option<PaneId>,
) -> (bool, Option<PaneId>) {
    loop {
        let (instruction, _) = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        if let PluginInstruction::KeybindPipe {
            key_origin,
            should_open_in_place,
            pane_id_to_replace,
            notification_end,
            ..
        } = instruction
        {
            assert_eq!(
                key_origin, None,
                "explicit actions must never acquire key authority"
            );
            assert_eq!(
                notification_end.unwrap().plugin_build_target,
                expected_focus
            );
            return (should_open_in_place, pane_id_to_replace);
        }
    }
}

#[test]
fn keybind_pipe_forwards_in_place_intent_and_explicit_targets() {
    use yinz_types::internal_ids::TerminalId;

    let explicit = PaneId::Terminal(TerminalId::new(7));
    for (in_place, pane_id, expected) in [
        (true, None, None),
        (true, Some(explicit), Some(explicit)),
        (false, Some(explicit), None),
        (false, None, None),
    ] {
        let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
        let (plugin_tx, plugin_rx) = yinz_runtime::channels::unbounded();
        let senders = ThreadSenders {
            to_screen: Some(SenderWithContext::new(screen_tx)),
            to_plugin: Some(SenderWithContext::new(plugin_tx)),
            ..Default::default()
        };
        let plugin = std::thread::spawn(move || receive_keybind_placement(plugin_rx, None));
        let result = route_action(
            Action::KeybindPipe {
                name: Some("message".into()),
                payload: None,
                args: None,
                plugin: pane_id.map(|_| "yinz:configuration".to_owned()),
                plugin_id: None,
                configuration: None,
                launch_new: false,
                skip_cache: false,
                floating: None,
                in_place: Some(in_place),
                cwd: None,
                pane_title: None,
            },
            ClientId::new(1),
            None,
            pane_id,
            senders,
            None,
            None,
            None,
            true,
            ActionCaller::Interactive,
        );
        result.unwrap();
        assert!(screen_rx.try_recv().is_err());
        assert_eq!(plugin.join().unwrap(), (in_place, expected));
    }
}

#[test]
fn cli_pipe_eof_requires_a_previous_message_on_the_same_connection() {
    let (to_plugin, plugins) = yinz_runtime::channels::unbounded();
    let (to_server, server) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_plugin: Some(SenderWithContext::new(to_plugin)),
        to_server: Some(SenderWithContext::new(to_server)),
        ..Default::default()
    }
    .or_sink();
    for focus_plugin in [false, true] {
        let mut seen = HashSet::new();
        for (pipe_id, payload, expected_eof) in [
            ("empty", None, false),
            ("stream", Some("input".to_owned()), false),
            ("stream", Some(String::new()), false),
            ("stream", None, true),
            ("empty", None, true),
        ] {
            route_action(
                Action::CliPipe {
                    focus_plugin,
                    pipe_id: pipe_id.into(),
                    name: Some("test".into()),
                    payload,
                    plugin: None,
                    args: None,
                    configuration: None,
                    floating: None,
                    in_place: None,
                    launch_new: false,
                    skip_cache: false,
                    cwd: None,
                    pane_title: None,
                },
                ClientId::new(1),
                Some(ClientId::new(2)),
                None,
                senders.clone(),
                None,
                Some(&mut seen),
                None,
                true,
                ActionCaller::Cli,
            )
            .unwrap();
            let (
                PluginInstruction::CliPipe {
                    is_eof,
                    focus_plugin: forwarded_focus,
                    cli_client_id,
                    target_client_id,
                    ..
                },
                _,
            ) = plugins.try_recv().unwrap()
            else {
                panic!("expected a CLI pipe instruction");
            };
            assert_eq!(is_eof, expected_eof);
            assert_eq!(forwarded_focus, focus_plugin);
            assert_eq!(
                (target_client_id, cli_client_id),
                (ClientId::new(1), ClientId::new(2))
            );
        }
        assert_eq!(server.try_iter().count(), 2, "associate each pipe once");
    }
}

/// The bug this guards: bound keys become their own screen instructions and never reach
/// `WriteCharacter`, so without a dismissal here a tab switch leaves a stale menu on screen,
/// still offering to act on the pane it was opened over.
#[test]
fn only_keys_bound_to_something_other_than_writing_dismiss_a_context_menu() {
    let write = Action::Write {
        key_with_modifier: None,
        bytes: vec![b'a'],
        is_kitty_keyboard_protocol: false,
    };
    assert!(!actions_dismiss_context_menu(std::slice::from_ref(&write)));
    assert!(!actions_dismiss_context_menu(&[Action::WriteChars {
        chars: "a".to_owned()
    }]));
    assert!(actions_dismiss_context_menu(&[Action::GoToNextTab]));
    assert!(
        actions_dismiss_context_menu(&[write, Action::GoToNextTab]),
        "one non-writing action in the sequence is enough"
    );
}

/// The bug this guards: `bind "Enter" { Copy; SwitchToMode "Normal"; }` set the status bar's
/// "Text copied to..." message with the first action and cleared it with the second's
/// `InputReceived`, so a keyboard selection copied silently while a mouse one did not.
#[test]
fn a_key_whose_batch_copies_leaves_the_clipboard_message_alone() {
    assert!(actions_leave_clipboard_message(&[Action::Copy]));
    assert!(
        actions_leave_clipboard_message(&[
            Action::Copy,
            Action::SwitchToMode {
                input_mode: InputMode::Normal
            },
        ]),
        "the trailing mode switch is part of the keystroke that copied"
    );
    assert!(actions_leave_clipboard_message(&[
        Action::CopyLastCommandOutput,
        Action::SwitchToMode {
            input_mode: InputMode::Locked
        },
    ]));
    assert!(!actions_leave_clipboard_message(&[
        Action::SwitchToMode {
            input_mode: InputMode::Normal
        },
        Action::GoToNextTab,
    ]));
}

/// The other half of the same bug: the batch decision only helps if `route_action` honours
/// it, and the `InputReceived` it would otherwise send is what clears the message.
#[test]
fn a_suppressed_action_tells_the_plugins_nothing_about_the_input() {
    let route = |leaves_clipboard_message| {
        let (tx, rx) = yinz_runtime::channels::unbounded();
        let senders = ThreadSenders {
            to_plugin: Some(SenderWithContext::new(tx)),
            ..Default::default()
        }
        .or_sink();
        let _ = route_action(
            Action::SwitchToMode {
                input_mode: InputMode::Normal,
            },
            ClientId::new(1),
            None,
            None,
            senders,
            None,
            None,
            None,
            leaves_clipboard_message,
            ActionCaller::Interactive,
        );
        let mut events = Vec::new();
        while let Ok((instruction, _ctx)) = rx.try_recv() {
            if let PluginInstruction::Update(updates) = instruction {
                events.extend(updates.into_iter().map(|(_, _, event)| event));
            }
        }
        events
    };
    assert!(
        route(false)
            .iter()
            .any(|event| matches!(event, Event::InputReceived)),
        "an ordinary action still reports the input"
    );
    assert!(
        !route(true)
            .iter()
            .any(|event| matches!(event, Event::InputReceived)),
        "an action belonging to a keystroke that copied stays silent"
    );
}

/// Keep the implicit intent for ordinary launches. Only built panes use
/// the separate snapshot of the client's focus.
#[test]
fn a_keybind_pipe_opened_in_place_carries_the_intent_without_a_pane_id() {
    use yinz_types::data::GetFocusedPaneInfoResponse;
    use yinz_types::internal_ids::{TabId, TerminalId};

    let focused = PaneId::Terminal(TerminalId::new(7));
    let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
    let (tx, rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(screen_tx)),
        to_plugin: Some(SenderWithContext::new(tx)),
        ..Default::default()
    }
    .or_sink();
    let responder = std::thread::spawn(move || {
        let (
            ScreenInstruction::GetFocusedPaneInfo {
                client_id,
                response_channel,
            },
            _,
        ) = screen_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap()
        else {
            panic!("expected a focus query");
        };
        assert_eq!(client_id, ClientId::new(1));
        response_channel
            .send(GetFocusedPaneInfoResponse::Ok {
                tab_id: TabId::new(0),
                pane_id: focused,
            })
            .unwrap();
        receive_keybind_placement(rx, Some(focused))
    });
    route_action(
        Action::KeybindPipe {
            name: Some("go".to_owned()),
            payload: None,
            args: None,
            plugin: Some("yinz:configuration".to_owned()),
            plugin_id: None,
            configuration: None,
            launch_new: false,
            skip_cache: false,
            floating: Some(false),
            in_place: Some(true),
            cwd: None,
            pane_title: None,
        },
        ClientId::new(1),
        None,
        None,
        senders,
        None,
        None,
        None,
        false,
        ActionCaller::Interactive,
    )
    .unwrap();
    let placement = responder.join().unwrap();
    assert_eq!(placement, (true, None));
}

#[test]
fn a_new_pane_inherits_the_current_layer_unless_a_split_direction_is_given() {
    let (tx, rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_pty: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    for direction in [None, Some(Direction::Down), Some(Direction::Right)] {
        let (completion, _result) = oneshot::channel();
        panes::new_pane(
            direction,
            None,
            false,
            &senders,
            &None,
            ClientId::new(1),
            completion,
        )
        .unwrap();
        let (PtyInstruction::SpawnTerminal(_, _, placement, ..), _) = rx.try_recv().unwrap() else {
            panic!("expected terminal spawn");
        };
        let expected = match direction {
            None => NewPanePlacement::NoPreference { borderless: None },
            Some(_) => NewPanePlacement::Tiled {
                direction,
                borderless: None,
            },
        };
        assert_eq!(placement, expected);
    }
}

#[test]
fn a_blocking_pane_with_an_explicit_target_is_routed_to_that_pane() {
    use yinz_bus::pty::ClientTabIndexOrPaneId;
    use yinz_types::internal_ids::TerminalId;

    let client = ClientId::new(1);
    let caller = PaneId::Terminal(TerminalId::new(1));
    let target = PaneId::Terminal(TerminalId::new(3));
    for (placement, expected) in [
        // The CLI's `--pane-id` conflicts with `--near-current-pane`: the target alone must
        // route, or the pane is placed in the client's tab, where the target may not be.
        (
            NewPanePlacement::InPlace {
                pane_id_to_replace: Some(target),
                close_replaced_pane: false,
                borderless: None,
            },
            ClientTabIndexOrPaneId::PaneId(target),
        ),
        (
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(target),
                borderless: None,
            },
            ClientTabIndexOrPaneId::PaneId(target),
        ),
        // Without one, the originating pane is still used only when asked for.
        (
            NewPanePlacement::InPlace {
                pane_id_to_replace: None,
                close_replaced_pane: false,
                borderless: None,
            },
            ClientTabIndexOrPaneId::ClientId(client),
        ),
    ] {
        let (pty_tx, pty_rx) = yinz_runtime::channels::unbounded();
        let senders = ThreadSenders {
            to_pty: Some(SenderWithContext::new(pty_tx)),
            ..Default::default()
        };
        let (completion_tx, _completion_rx) = oneshot::channel();
        panes::new_blocking_pane(
            placement,
            None,
            None,
            None,
            false, // near_current_pane
            false, // no_focus
            None,
            &senders,
            &None,
            client,
            Some(caller),
            completion_tx,
        )
        .unwrap();
        let (instruction, _) = pty_rx.try_recv().unwrap();
        let PtyInstruction::SpawnTerminal(_, _, _, _, routing, _, blocking) = instruction else {
            panic!("unexpected pty instruction");
        };
        assert!(blocking);
        assert_eq!(routing, expected);
    }
}

/// Listing panes asks the pty thread about every terminal pane in one request, so a busy pty
/// thread costs one deadline for the whole list rather than one per pane.
#[test]
fn list_panes_asks_the_pty_thread_once_for_every_terminal_pane() {
    use yinz_types::data::{PaneInfo, PaneListEntry};
    use yinz_types::internal_ids::{PluginId, TabId, TabPosition, TerminalId};

    let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
    let (pty_tx, pty_rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(screen_tx)),
        to_pty: Some(SenderWithContext::new(pty_tx)),
        ..Default::default()
    };
    let terminals: Vec<PaneId> = [1, 2, 3]
        .map(|id| PaneId::Terminal(TerminalId::new(id)))
        .to_vec();
    let entries: Vec<PaneListEntry> = terminals
        .iter()
        .copied()
        .chain([PaneId::Plugin(PluginId::new(9))])
        .map(|id| PaneListEntry {
            pane_info: PaneInfo {
                id,
                ..Default::default()
            },
            tab_id: TabId::new(0),
            tab_position: TabPosition::new(0),
            tab_name: "tab".to_owned(),
            tab_incarnation: None,
            pane_command: None,
            pane_cwd: None,
        })
        .collect();

    let listing = std::thread::spawn(move || {
        queries::list_panes(
            false,
            false,
            false,
            false,
            false,
            true,  // output_json
            false, // omit_commands
            &senders,
            None,
            None,
            ClientId::new(1),
        )
    });
    let (
        ScreenInstruction::ListPanes {
            response_channel, ..
        },
        _,
    ) = screen_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap()
    else {
        panic!("expected a ListPanes request");
    };
    response_channel.send(entries).unwrap();
    let (
        PtyInstruction::GetPanesMetadata {
            pane_ids,
            response_channel,
        },
        _,
    ) = pty_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap()
    else {
        panic!("expected one batched metadata request");
    };
    assert_eq!(pane_ids, terminals);
    response_channel.send(Default::default()).unwrap();
    listing.join().unwrap().unwrap();
    assert!(
        pty_rx.try_recv().is_err(),
        "no per-pane requests should follow the batch"
    );
}

/// Records what reaches clients.
#[derive(Clone, Default)]
struct RecordingClient(std::sync::Arc<std::sync::Mutex<Vec<yinz_ipc::ipc::ServerToClientMsg>>>);

impl ClientTransport for RecordingClient {
    fn send_to_client(&self, _: ClientId, msg: yinz_ipc::ipc::ServerToClientMsg) -> Result<()> {
        self.0.lock().unwrap().push(msg);
        Ok(())
    }
    fn new_client(
        &mut self,
        _: ClientId,
        _: interprocess::local_socket::Stream,
    ) -> Result<yinz_ipc::ipc::IpcReceiverWithContext<yinz_ipc::ipc::ClientToServerMsg>> {
        panic!("routing tests connect no clients")
    }
    fn remove_client(&mut self, _: ClientId) -> Result<()> {
        Ok(())
    }
}

/// A caller with a short deadline gets every pane without the pty thread's command lookup, even
/// with the flags that normally ask for it.
#[test]
fn list_panes_without_command_lookup_answers_without_the_pty() {
    use yinz_types::data::{PaneInfo, PaneListEntry};
    use yinz_types::internal_ids::{TabId, TabPosition, TerminalId};

    let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
    let (pty_tx, pty_rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(screen_tx)),
        to_pty: Some(SenderWithContext::new(pty_tx)),
        ..Default::default()
    };
    let entries: Vec<PaneListEntry> = [1, 2, 3]
        .map(|id| PaneListEntry {
            pane_info: PaneInfo {
                id: PaneId::Terminal(TerminalId::new(id)),
                ..Default::default()
            },
            tab_id: TabId::new(0),
            tab_position: TabPosition::new(0),
            tab_name: "tab".to_owned(),
            tab_incarnation: Some("lifetime".to_owned()),
            pane_command: None,
            pane_cwd: None,
        })
        .to_vec();
    let client = RecordingClient::default();
    let listing = {
        let client = client.clone();
        std::thread::spawn(move || {
            queries::list_panes(
                false,
                true, // show_command
                false,
                false,
                true, // show_all
                true, // output_json
                true, // omit_commands
                &senders,
                Some(ClientId::new(2)),
                Some(&client),
                ClientId::new(1),
            )
        })
    };
    let (
        ScreenInstruction::ListPanes {
            show_all: true,
            response_channel,
        },
        _,
    ) = screen_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap()
    else {
        panic!("expected a ListPanes request for every pane");
    };
    response_channel.send(entries.clone()).unwrap();
    listing.join().unwrap().unwrap();
    assert!(
        pty_rx.try_recv().is_err(),
        "the pty thread must not be asked"
    );
    let sent = client.0.lock().unwrap();
    let [yinz_ipc::ipc::ServerToClientMsg::Log { lines }] = sent.as_slice() else {
        panic!("expected one listing, got {sent:?}");
    };
    let listed: Vec<PaneListEntry> = serde_json::from_str(&lines.join("\n")).unwrap();
    assert_eq!(listed, entries);
}

#[test]
fn legacy_scheme_layout_alias_refused_before_dispatch() {
    use yinz_types::input::{
        actions::Action,
        layout::{
            PluginAlias, Run, RunPlugin, RunPluginLocation, RunPluginOrAlias, TiledPaneLayout,
        },
    };
    let location = RunPluginLocation::File("old.scm".into());
    let plugin = RunPluginOrAlias::Alias(PluginAlias {
        name: "hello".into(),
        configuration: None,
        initial_cwd: None,
        run_plugin: Some(RunPlugin {
            location,
            ..Default::default()
        }),
    });
    let action = Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: Some(TiledPaneLayout {
            run: Some(Run::Plugin(plugin)),
            ..Default::default()
        }),
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition: None,
    };
    let (_, result) = route_action(
        action,
        ClientId::new(1),
        None,
        None,
        ThreadSenders::default(),
        None,
        None,
        None,
        false,
        ActionCaller::Interactive,
    )
    .unwrap();
    let result = result.unwrap();
    assert!(result.confirmed);
    assert!(result.error_message.unwrap().contains("plugin.kdl"));
}

/// The CLI reads until `Exit` when it runs a blocking pane: the pane's ID and an unblock do not end
/// its wait, because older servers send unblocks that are not meant for it. A pane that is closed,
/// or whose command a signal ends, has no exit status, and the CLI still has to be told to stop.
#[test]
fn a_blocking_pane_without_an_exit_status_still_ends_its_clients_wait() {
    use yinz_ipc::ipc::{ExitReason, ServerToClientMsg};
    use yinz_types::data::{NewPanePlacement, UnblockCondition};
    use yinz_types::internal_ids::TerminalId;

    let pane = PaneId::Terminal(TerminalId::new(42));
    for unblock_condition in [
        None,
        Some(UnblockCondition::OnExitSuccess),
        Some(UnblockCondition::OnExitFailure),
        Some(UnblockCondition::OnAnyExit),
    ] {
        let (pty_tx, pty_rx) = yinz_runtime::channels::unbounded();
        let client = RecordingClient::default();
        let transport = client.clone();
        let route = std::thread::spawn(move || {
            route_action(
                Action::NewBlockingPane {
                    placement: NewPanePlacement::default(),
                    pane_name: None,
                    command: None,
                    unblock_condition,
                    near_current_pane: false,
                    no_focus: false,
                    tab_id: None,
                },
                ClientId::new(1),
                Some(ClientId::new(2)),
                None,
                ThreadSenders {
                    to_pty: Some(SenderWithContext::new(pty_tx)),
                    ..Default::default()
                }
                .or_sink(),
                None,
                None,
                Some(Box::new(transport)),
                false,
                ActionCaller::Cli,
            )
            .unwrap()
        });
        let (PtyInstruction::SpawnTerminal(_, _, _, _, _, Some(mut completion), _), _) = pty_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap()
        else {
            panic!("expected a terminal to be spawned");
        };
        // What a terminal pane sets when it is created, and all it has when it goes away without
        // an exit status.
        completion.set_affected_pane_id(pane);
        drop(completion);
        route.join().unwrap();

        let sent = client.0.lock().unwrap();
        assert!(
            matches!(
                sent.as_slice(),
                [ServerToClientMsg::Log { lines }, ServerToClientMsg::Exit { exit_reason: ExitReason::Error(_) }]
                    if lines == &[pane.to_string()]
            ),
            "{unblock_condition:?}: the client reads until an Exit after the pane ID, got {sent:?}"
        );
    }
}

/// A terminal of a new tab can be waited for as well, but a CLI up to 0.1.3 reads that answer only
/// up to the ID. A layout of several tabs is one action for each on a single connection: whatever
/// follows the ID is read as the answer for the next tab, and an `Exit` ends the command there. A
/// command without an exit status must not add one, for the sake of those clients. Later ones stop
/// at the unblock that follows.
#[test]
fn a_blocking_new_tab_is_sent_an_exit_only_for_an_exit_status() {
    use yinz_ipc::ipc::{ExitReason, ServerToClientMsg};
    use yinz_types::data::UnblockCondition;
    use yinz_types::internal_ids::TerminalId;

    let pane = PaneId::Terminal(TerminalId::new(42));
    for exit_status in [Some(3), None] {
        let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
        let client = RecordingClient::default();
        let transport = client.clone();
        let route = std::thread::spawn(move || {
            route_action(
                Action::NewTab {
                    layout_source: None,
                    unresolved_layout_dir: None,
                    tiled_layout: None,
                    floating_layouts: vec![],
                    swap_tiled_layouts: None,
                    swap_floating_layouts: None,
                    tab_name: None,
                    should_change_focus_to_new_tab: true,
                    cwd: None,
                    initial_panes: None,
                    first_pane_unblock_condition: Some(UnblockCondition::OnAnyExit),
                },
                ClientId::new(1),
                Some(ClientId::new(2)),
                None,
                ThreadSenders {
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    ..Default::default()
                }
                .or_sink(),
                None,
                None,
                Some(Box::new(transport)),
                false,
                ActionCaller::Cli,
            )
            .unwrap()
        });
        let (ScreenInstruction::NewTab(request), _) = screen_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap()
        else {
            panic!("expected a new tab");
        };
        let mut completion = request.completion_tx.unwrap();
        completion.set_affected_pane_id(pane);
        if let Some(exit_status) = exit_status {
            completion.set_exit_status(exit_status);
        }
        drop(completion);
        route.join().unwrap();

        let mut expected = vec![ServerToClientMsg::Log {
            lines: vec![pane.to_string()],
        }];
        expected.extend(exit_status.map(|exit_status| ServerToClientMsg::Exit {
            exit_reason: ExitReason::CustomExitStatus(exit_status),
        }));
        assert_eq!(*client.0.lock().unwrap(), expected);
    }
}

/// An action that is not confirmed in time has no answer yet. The CLI treats the router's unblock
/// as success, so it must be told that the outcome is unknown, or kept waiting for the answer.
#[test]
fn a_cli_action_that_is_not_confirmed_in_time_is_not_reported_as_done() {
    use yinz_bus::route::NotificationEnd;
    use yinz_ipc::ipc::ServerToClientMsg;

    let mut routes = vec![];
    for action in [
        Action::DumpLayout,
        Action::ListClients,
        new_tab(None),
        Action::ToggleTab,
    ] {
        let name = action.to_string();
        let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
        let (done_tx, done_rx) = yinz_runtime::channels::unbounded();
        let client = RecordingClient::default();
        let transport = client.clone();
        let route = std::thread::spawn(move || {
            route_action(
                action,
                ClientId::new(1),
                Some(ClientId::new(2)),
                None,
                ThreadSenders {
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    ..Default::default()
                }
                .or_sink(),
                None,
                None,
                Some(Box::new(transport)),
                false,
                ActionCaller::Cli,
            )
            .unwrap();
            done_tx.send(()).unwrap();
        });
        let completion: NotificationEnd = match screen_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap()
            .0
        {
            ScreenInstruction::DumpLayout(_, _, completion) => completion,
            ScreenInstruction::ListClientsMetadata(_, _, completion) => completion,
            ScreenInstruction::NewTab(request) => request.completion_tx,
            ScreenInstruction::ToggleTab(_, completion) => completion,
            _ => panic!("{name}: unexpected screen instruction"),
        }
        .expect("the request carries a completion");
        routes.push((name, completion, client, done_rx, route));
    }
    // Hold every completion past the ordinary deadline.
    assert!(
        nothing_arrives_for(
            completion::ACTION_COMPLETION_TIMEOUT + std::time::Duration::from_millis(500)
        ),
        "nothing sends on this channel"
    );
    let mut reported_as_done = vec![];
    for (name, completion, client, done_rx, route) in routes {
        let gave_up = done_rx.try_recv().is_ok();
        let told = client
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|sent| matches!(sent, ServerToClientMsg::LogError { .. }));
        if gave_up && !told {
            reported_as_done.push(name);
        }
        drop(completion);
        route.join().unwrap();
    }
    assert!(
        reported_as_done.is_empty(),
        "answered without a result and without an error: {reported_as_done:?}"
    );
}

/// An action that waits for its completion, which the test holds.
struct HeldRoute {
    completion: NotificationEnd,
    client: RecordingClient,
    result: yinz_runtime::channels::Receiver<ActionCompletionResult>,
    thread: std::thread::JoinHandle<()>,
}

/// Routes `action` for `caller` on its own thread, up to the request that it sends the screen.
fn route_and_hold(action: Action, caller: ActionCaller) -> HeldRoute {
    use yinz_types::internal_ids::PluginId;

    let name = action.to_string();
    let (screen_tx, screen_rx) = yinz_runtime::channels::unbounded();
    let (result_tx, result) = yinz_runtime::channels::unbounded();
    let client = RecordingClient::default();
    let transport = client.clone();
    let thread = std::thread::spawn(move || {
        let is_plugin = caller == ActionCaller::Plugin;
        let (_, routed) = route_action(
            action,
            ClientId::new(1),
            // The router passes the ID for an interactive client's request as well.
            (!is_plugin && caller != ActionCaller::Macro).then_some(ClientId::new(2)),
            is_plugin.then_some(PaneId::Plugin(PluginId::new(7))),
            ThreadSenders {
                to_screen: Some(SenderWithContext::new(screen_tx)),
                ..Default::default()
            }
            .or_sink(),
            None,
            None,
            Some(Box::new(transport)),
            false,
            caller,
        )
        .unwrap();
        result_tx.send(routed.unwrap()).unwrap();
    });
    let completion = match screen_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap()
        .0
    {
        ScreenInstruction::NewTab(request) => request.completion_tx,
        ScreenInstruction::OverrideLayout(request) => request.completion_tx,
        ScreenInstruction::Notify(_, _, _, completion)
        | ScreenInstruction::PluginNotify { completion, .. }
        | ScreenInstruction::GoToTabName(_, _, _, _, completion)
        | ScreenInstruction::StartOrReloadPluginPane(_, _, _, completion)
        | ScreenInstruction::RenameSession(_, _, completion)
        | ScreenInstruction::TabGroup(_, _, completion) => completion,
        ScreenInstruction::LaunchPlugin(request) => request.completion_tx,
        ScreenInstruction::LaunchOrFocusPlugin(request) => request.completion_tx,
        _ => panic!("{name}: unexpected screen instruction"),
    }
    .expect("the request carries a completion");
    HeldRoute {
        completion,
        client,
        result,
        thread,
    }
}

fn new_tab(first_pane_unblock_condition: Option<yinz_types::data::UnblockCondition>) -> Action {
    Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition,
    }
}

/// A notification waits for its policy, and the other actions for a plugin or the panes of a
/// layout. The CLI waits for them as it does for a new tab. A key binding holds its client's input
/// meanwhile, and a plugin has a deadline of its own, so both give up after a second. They read
/// that from the result and are told of no error.
#[test]
fn only_the_cli_waits_longer_for_a_slow_action() {
    let slow = || {
        [
            new_tab(None),
            Action::Notify("done".into()),
            Action::OverrideLayout {
                tabs: vec![],
                retain_existing_terminal_panes: false,
                retain_existing_plugin_panes: false,
                apply_only_to_active_tab: false,
                unresolved_layout: None,
                layout_source: None,
            },
            Action::StartOrReloadPlugin {
                plugin: Default::default(),
            },
            Action::GoToTabName {
                name: "work".into(),
                create: true,
            },
        ]
    };
    let mut routes = vec![];
    for caller in [
        ActionCaller::Cli,
        ActionCaller::Interactive,
        ActionCaller::Plugin,
    ] {
        for action in slow() {
            let what = format!("{caller:?} {action}");
            routes.push((what, caller, route_and_hold(action, caller)));
        }
    }
    assert!(nothing_arrives_for(
        completion::ACTION_COMPLETION_TIMEOUT + std::time::Duration::from_millis(500)
    ));
    for (what, caller, held) in routes {
        let waits = caller == ActionCaller::Cli;
        if waits {
            assert!(held.result.try_recv().is_err(), "{what} gave up early");
            drop(held.completion);
        }
        // The completion of the others is still held here.
        let result = held
            .result
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(result.confirmed, waits, "{what}");
        assert_eq!(result.error_message, None, "{what}");
        assert_eq!(*held.client.0.lock().unwrap(), [], "{what}");
        held.thread.join().unwrap();
    }
}

/// The next step of a macro needs what these start. Only the macro waits, so a step that is slow
/// has not failed.
#[test]
fn a_macro_waits_for_a_slow_step() {
    let routes: Vec<_> = [
        Action::LaunchPlugin {
            plugin: Default::default(),
            should_float: true,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            cwd: None,
            no_focus: false,
            tab_id: None,
        },
        Action::LaunchOrFocusPlugin {
            plugin: Default::default(),
            should_float: true,
            move_to_focused_tab: true,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            tab_id: None,
        },
        Action::RenameSession {
            name: "work".into(),
        },
        Action::NewTabGroup,
        new_tab(None),
    ]
    .into_iter()
    .map(|action| {
        let what = action.to_string();
        (what, route_and_hold(action, ActionCaller::Macro))
    })
    .collect();
    assert!(nothing_arrives_for(
        completion::ACTION_COMPLETION_TIMEOUT + std::time::Duration::from_millis(500)
    ));
    for (what, held) in routes {
        assert!(held.result.try_recv().is_err(), "{what} gave up early");
        drop(held.completion);
        let result = held
            .result
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(result.confirmed, "{what}");
        assert_eq!(result.error_message, None, "{what}");
        held.thread.join().unwrap();
    }
}

/// The pane of a blocking tab sets its ID when it is created. A completion that ends without one
/// means that the command never had a pane, and the unblock alone does not end the client's wait.
#[test]
fn a_blocking_new_tab_that_never_had_a_pane_is_an_error() {
    use yinz_ipc::ipc::ServerToClientMsg;
    use yinz_types::data::UnblockCondition;

    let held = route_and_hold(
        new_tab(Some(UnblockCondition::OnAnyExit)),
        ActionCaller::Cli,
    );
    drop(held.completion);
    held.thread.join().unwrap();
    let sent = held.client.0.lock().unwrap();
    assert!(
        matches!(
            sent.as_slice(),
            [ServerToClientMsg::LogError { lines }] if lines[0].contains("without a pane ID")
        ),
        "{sent:?}"
    );
}

/// Waits out `period` on a channel that nobody writes to.
fn nothing_arrives_for(period: std::time::Duration) -> bool {
    let (_open, silent) = yinz_runtime::channels::unbounded::<()>();
    silent.recv_timeout(period).is_err()
}

/// The pane that a command runs in is where its new pane goes, for both flags. Only `--no-focus`
/// also says that every client stays where it is.
#[test]
fn only_no_focus_asks_for_the_focus_to_be_left_alone() {
    use crate::panes::new_pane_routing;
    use yinz_bus::pty::ClientTabIndexOrPaneId as Target;
    use yinz_types::internal_ids::{TabId, TerminalId};

    let client = ClientId::new(1);
    let tab = TabId::new(3);
    let caller = PaneId::Terminal(TerminalId::new(7));
    for (no_focus, near_current_pane, tab_id, pane_id, expected) in [
        (false, false, None, Some(caller), Target::ClientId(client)),
        (false, true, None, Some(caller), Target::PaneId(caller)),
        (
            true,
            false,
            None,
            Some(caller),
            Target::PaneIdNoFocus(caller),
        ),
        (
            true,
            true,
            None,
            Some(caller),
            Target::PaneIdNoFocus(caller),
        ),
        (false, true, None, None, Target::ClientId(client)),
        (true, false, None, None, Target::ClientIdNoFocus(client)),
        (false, false, Some(tab), Some(caller), Target::TabIndex(tab)),
        (
            true,
            false,
            Some(tab),
            Some(caller),
            Target::TabIndexNoFocus(tab),
        ),
    ] {
        assert_eq!(
            new_pane_routing(no_focus, near_current_pane, tab_id, pane_id, client),
            expected
        );
    }
}
