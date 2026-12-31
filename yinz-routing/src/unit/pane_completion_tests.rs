use super::*;
use crate::completion::ACTION_COMPLETION_TIMEOUT;
use crossbeam::channel::{unbounded, RecvTimeoutError};
use std::time::Duration;
use yinz_runtime::channels::SenderWithContext;
use yinz_types::internal_ids::{PluginId, TerminalId};

#[test]
fn start_or_reload_plugin_preserves_the_requesting_client() {
    let client = ClientId::new(2);
    let (screen_tx, screen_rx) = unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(screen_tx)),
        ..Default::default()
    }
    .or_sink();
    let screen = std::thread::spawn(move || {
        let (instruction, _) = screen_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let ScreenInstruction::StartOrReloadPluginPane(_, _, requested_client, Some(completion)) =
            instruction
        else {
            panic!("expected a start-or-reload request");
        };
        assert_eq!(requested_client, client);
        drop(completion);
    });
    let (_, result) = route_action(
        Action::StartOrReloadPlugin {
            plugin: Default::default(),
        },
        client,
        None,
        None,
        senders,
        None,
        None,
        None,
        false,
        ActionCaller::Plugin,
    )
    .unwrap();
    screen.join().unwrap();
    assert!(result.unwrap().error_message.is_none());
}

fn creation_actions() -> Vec<Action> {
    let mut actions = vec![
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
        Action::NewInPlacePane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            pane_id_to_replace: None,
            close_replaced_pane: false,
            tab_id: None,
        },
        Action::NewStackedPane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        Action::NewTiledPluginPane {
            plugin: Default::default(),
            pane_name: None,
            skip_cache: false,
            cwd: None,
            no_focus: false,
            tab_id: None,
        },
        Action::NewFloatingPluginPane {
            plugin: Default::default(),
            pane_name: None,
            skip_cache: false,
            cwd: None,
            placement: NewPanePlacement::Floating(None),
            no_focus: false,
            tab_id: None,
        },
        Action::NewInPlacePluginPane {
            pane_id_to_replace: None,
            plugin: Default::default(),
            pane_name: None,
            skip_cache: false,
            close_replaced_pane: false,
            no_focus: false,
            tab_id: None,
        },
    ];
    for (floating, in_place) in [(false, false), (true, false), (false, true)] {
        actions.push(Action::EditFile {
            payload: Default::default(),
            direction: None,
            floating,
            in_place,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        });
    }
    actions
}

fn create_pane(
    action: Action,
    pane_id: Option<PaneId>,
    senders: ThreadSenders,
) -> ActionCompletionResult {
    route_action(
        action,
        ClientId::new(1),
        None,
        pane_id,
        senders,
        None,
        None,
        None,
        false,
        ActionCaller::Plugin,
    )
    .unwrap()
    .1
    .unwrap()
}

#[test]
fn pane_creation_waits_for_placement_past_the_action_timeout() {
    let pane_id = PaneId::Terminal(TerminalId::new(42));
    let mut routes = vec![];
    for action in creation_actions() {
        let name = action.to_string();
        let (pty_tx, pty_rx) = unbounded();
        let (screen_tx, screen_rx) = unbounded();
        let (result_tx, result_rx) = unbounded();
        let route = std::thread::spawn(move || {
            let result = create_pane(
                action,
                Some(pane_id),
                ThreadSenders {
                    to_pty: Some(SenderWithContext::new(pty_tx)),
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    ..Default::default()
                }
                .or_sink(),
            );
            result_tx.send(result).unwrap();
        });
        let completion = crossbeam::select! {
            recv(pty_rx) -> instruction => match instruction.unwrap().0 {
                PtyInstruction::SpawnTerminal(_, _, _, _, _, Some(completion), blocking) => {
                    assert!(!blocking, "ordinary creation must not wait for command exit");
                    completion
                },
                PtyInstruction::SpawnInPlaceTerminal(_, _, _, _, Some(completion)) => completion,
                _ => panic!("unexpected pty instruction"),
            },
            recv(screen_rx) -> instruction => match instruction.unwrap().0 {
                ScreenInstruction::NewTiledPluginPane(request) => request.completion_tx,
                ScreenInstruction::NewFloatingPluginPane(request) => request.completion_tx,
                ScreenInstruction::NewInPlacePluginPane(request) => request.completion_tx,
                _ => panic!("unexpected screen instruction"),
            }
            .expect("the plugin pane request carries a completion"),
            default(Duration::from_secs(10)) => panic!("{name} was not dispatched"),
        };
        routes.push((name, completion, result_rx, route));
    }
    // Keep every completion alive beyond the old deadline, without a sleep.
    assert!(matches!(
        routes[0]
            .2
            .recv_timeout(ACTION_COMPLETION_TIMEOUT + Duration::from_millis(500)),
        Err(RecvTimeoutError::Timeout)
    ));
    for (index, (name, mut completion, result_rx, route)) in routes.into_iter().enumerate() {
        assert!(
            result_rx.try_recv().is_err(),
            "{name} returned before placement"
        );
        if index % 2 == 0 {
            completion.set_affected_pane_id(pane_id);
        } else {
            completion.set_error_message("placement failed".into());
        }
        drop(completion);
        let result = result_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        if index % 2 == 0 {
            assert_eq!(result.affected_pane_id, Some(pane_id), "{name}");
            assert_eq!(result.error_message, None, "{name}");
        } else {
            assert_eq!(
                result.error_message.as_deref(),
                Some("placement failed"),
                "{name}"
            );
        }
        route.join().unwrap();
    }
}

#[test]
fn pane_creation_rejects_empty_and_cancelled_completion() {
    for action in creation_actions() {
        let name = action.to_string();
        // Dropped instructions produce empty completion; an in-place plugin without an
        // originating pane cancels its channel without constructing a NotificationEnd.
        let result = create_pane(
            action,
            None,
            ThreadSenders {
                ..Default::default()
            }
            .or_sink(),
        );
        assert!(
            result
                .error_message
                .as_deref()
                .is_some_and(|error| error.contains("without a pane ID")),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn palette_completion_requires_an_acknowledgement() {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    drop(sender);
    assert!(!wait_for_action_completion(receiver, "test", false).confirmed);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    drop(NotificationEnd::new(sender));
    assert!(wait_for_action_completion(receiver, "test", false).confirmed);
}

#[test]
fn cli_plugin_launches_wait_for_the_plugin_past_the_action_timeout() {
    let plugin_pane = PaneId::Plugin(PluginId::new(7));
    let launches = || {
        [
            Action::LaunchOrFocusPlugin {
                plugin: Default::default(),
                should_float: false,
                move_to_focused_tab: false,
                should_open_in_place: false,
                close_replaced_pane: false,
                skip_cache: false,
                tab_id: None,
            },
            Action::LaunchPlugin {
                plugin: Default::default(),
                should_float: false,
                should_open_in_place: false,
                close_replaced_pane: false,
                skip_cache: false,
                cwd: None,
                no_focus: false,
                tab_id: None,
            },
        ]
    };
    let mut routes = vec![];
    for cli_client in [Some(ClientId::new(2)), None] {
        for action in launches() {
            let name = action.to_string();
            let (screen_tx, screen_rx) = unbounded();
            let (result_tx, result_rx) = unbounded();
            let route = std::thread::spawn(move || {
                let result = route_action(
                    action,
                    ClientId::new(1),
                    cli_client,
                    None,
                    ThreadSenders {
                        to_screen: Some(SenderWithContext::new(screen_tx)),
                        ..Default::default()
                    }
                    .or_sink(),
                    None,
                    None,
                    None,
                    false,
                    if cli_client.is_some() {
                        ActionCaller::Cli
                    } else {
                        ActionCaller::Interactive
                    },
                )
                .unwrap()
                .1
                .unwrap();
                result_tx.send(result).unwrap();
            });
            let completion = match screen_rx.recv_timeout(Duration::from_secs(10)).unwrap().0 {
                ScreenInstruction::LaunchOrFocusPlugin(request) => request.completion_tx,
                ScreenInstruction::LaunchPlugin(request) => request.completion_tx,
                _ => panic!("unexpected screen instruction"),
            }
            .expect("the launch carries a completion");
            routes.push((name, cli_client, completion, result_rx, route));
        }
    }
    // Hold every completion beyond the deadline that used to report success without an ID.
    assert!(matches!(
        routes[0]
            .3
            .recv_timeout(ACTION_COMPLETION_TIMEOUT + Duration::from_millis(500)),
        Err(RecvTimeoutError::Timeout)
    ));
    for (name, cli_client, mut completion, result_rx, route) in routes {
        if cli_client.is_some() {
            assert!(result_rx.try_recv().is_err(), "{name} returned early");
            completion.set_affected_pane_id(plugin_pane);
            drop(completion);
            let result = result_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(result.confirmed, "{name}");
            assert_eq!(result.affected_pane_id, Some(plugin_pane), "{name}");
        } else {
            // A key binding gives up at the ordinary deadline, with its launch still pending.
            let result = result_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(!result.confirmed, "{name}");
            drop(completion);
        }
        route.join().unwrap();
    }
}

#[test]
fn in_place_plugin_uses_the_explicit_pane_even_with_a_different_caller() {
    let caller = PaneId::Terminal(TerminalId::new(1));
    let target = PaneId::Plugin(PluginId::new(2));
    for (requested, origin, expected) in [
        (Some(target), Some(caller), target),
        (Some(target), None, target),
        (None, Some(caller), caller),
    ] {
        let (screen_tx, screen_rx) = unbounded();
        let route = std::thread::spawn(move || {
            create_pane(
                Action::NewInPlacePluginPane {
                    pane_id_to_replace: requested,
                    plugin: Default::default(),
                    pane_name: None,
                    skip_cache: false,
                    close_replaced_pane: true,
                    no_focus: false,
                    tab_id: None,
                },
                origin,
                ThreadSenders {
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    ..Default::default()
                }
                .or_sink(),
            )
        });
        let (instruction, _) = screen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let ScreenInstruction::NewInPlacePluginPane(mut request) = instruction else {
            panic!("expected replacement request")
        };
        assert_eq!(request.pane_id_to_replace, expected);
        assert!(request.close_replaced_pane);
        request
            .completion_tx
            .take()
            .unwrap()
            .set_affected_pane_id(target);
        assert_eq!(route.join().unwrap().affected_pane_id, Some(target));
    }
}

#[test]
fn explicit_default_shell_directory_keeps_the_server_program_and_arguments() {
    use yinz_types::input::command::{RunCommand, RunCommandAction, TerminalAction};
    let shell = RunCommand {
        command: "/custom/shell".into(),
        args: vec!["-l".into()],
        cwd: Some("/server".into()),
        ..Default::default()
    };
    let action = Action::NewTiledPane {
        command: Some(RunCommandAction {
            use_default_shell: true,
            cwd: Some("/requested".into()),
            ..Default::default()
        }),
        direction: None,
        pane_name: None,
        near_current_pane: false,
        no_focus: false,
        borderless: None,
        tab_id: None,
    };
    let (pty_tx, pty_rx) = unbounded();
    let senders = ThreadSenders {
        to_pty: Some(SenderWithContext::new(pty_tx)),
        ..Default::default()
    }
    .or_sink();
    let expected = shell.clone().with_cwd("/requested".into());
    let route = std::thread::spawn(move || {
        route_action(
            action,
            ClientId::new(1),
            None,
            None,
            senders,
            Some(TerminalAction::RunCommand(shell)),
            None,
            None,
            false,
            ActionCaller::Cli,
        )
        .unwrap()
    });
    let (instruction, _) = pty_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let PtyInstruction::SpawnTerminal(
        Some(TerminalAction::RunCommand(command)),
        _,
        _,
        _,
        _,
        Some(mut done),
        _,
    ) = instruction
    else {
        panic!("expected a terminal");
    };
    assert_eq!(command, expected);
    done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(23)));
    drop(done);
    assert!(route.join().unwrap().1.unwrap().error_message.is_none());
}
