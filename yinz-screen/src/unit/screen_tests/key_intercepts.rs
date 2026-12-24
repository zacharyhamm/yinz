//! A plugin's key intercept: keys typed by a client go to the plugin instead of the pane.

use super::*;
use crate::screen::PluginId;
use yinz_test_support::Watched;

use yinz_types::keys::{BareKey, KeyWithModifier};

fn typed(key: char, client_id: ClientId) -> ScreenInstruction {
    ScreenInstruction::WriteCharacter(
        Some(KeyWithModifier::new(BareKey::Char(key))),
        key.to_string().into_bytes(),
        false,
        client_id,
        None,
    )
}

fn intercepted_keys(instructions: &[PluginInstruction]) -> Vec<(PluginId, char)> {
    instructions
        .iter()
        .filter_map(|i| match i {
            PluginInstruction::Update(updates) => Some(updates),
            _ => None,
        })
        .flatten()
        .filter_map(|(plugin_id, _, event)| match (plugin_id, event) {
            (Some(plugin_id), Event::InterceptedKeyPress(key)) => match key.bare_key {
                BareKey::Char(c) => Some((*plugin_id, c)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// A clear is plugin-scoped: the unload path sends one for every plugin it unloads, and a
/// client has at most one intercepting plugin, so a clear naming another plugin must leave
/// this one's intercept in place. Only the intercepting plugin's own clear ends it.
#[test]
fn clearing_another_plugins_intercept_leaves_this_ones_in_place() {
    let size = Size { cols: 80, rows: 20 };
    let mut mock_screen = MockScreen::new(size);
    let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
    let client_id = mock_screen.main_client_id;
    let screen_thread = mock_screen.run(None, vec![]);
    let received = Watched::new(vec![]);
    let plugin_thread = log_actions_in_thread!(received, PluginInstruction::Exit, plugin_receiver);
    let (intercepting, other) = (2, 1);

    for step in [
        ScreenInstruction::InterceptKeyPresses(crate::PluginId::new(intercepting), client_id),
        ScreenInstruction::ClearKeyPressesIntercepts(crate::PluginId::new(other), Some(client_id)),
        typed('x', client_id),
        ScreenInstruction::ClearKeyPressesIntercepts(
            crate::PluginId::new(intercepting),
            Some(client_id),
        ),
        typed('y', client_id),
    ] {
        let _ = mock_screen.to_screen.send(step);
    }
    received.wait_until(
        "the key typed while the intercept stood",
        yinz_test_support::default_timeout(),
        |instructions| {
            intercepted_keys(instructions)
                .contains(&(crate::PluginId::new(intercepting), 'x'))
                .then_some(())
        },
    );
    mock_screen.teardown(vec![plugin_thread, screen_thread]);

    assert_eq!(
        intercepted_keys(&received.lock()),
        vec![(yinz_types::internal_ids::PluginId::new(intercepting), 'x')],
        "the other plugin's clear left the intercept standing; the plugin's own ended it"
    );
}

#[test]
fn manifest_reload_returns_shared_clients_to_terminal_until_fresh_intercept() {
    let size = Size { cols: 80, rows: 24 };
    let mut mock = MockScreen::new(size);
    let first = mock.main_client_id;
    let second = ClientId::new(2);
    assert_ne!(first, second);
    let plugin = PluginId::new(8);
    let other = PluginId::new(9);
    let plugins = mock.plugin_receiver.take().unwrap();
    let writer = mock.pty_writer_receiver.take().unwrap();
    let thread = mock.run(None, vec![]);
    for instruction in [
        ScreenInstruction::AddClient(second, size, None, None, None),
        ScreenInstruction::InterceptKeyPresses(plugin, first),
        ScreenInstruction::InterceptKeyPresses(plugin, second),
        typed('a', first),
        typed('b', second),
        ScreenInstruction::ClearKeyPressesIntercepts(plugin, None),
        typed('c', first),
        typed('d', second),
        ScreenInstruction::InterceptKeyPresses(plugin, second),
        ScreenInstruction::ClearKeyPressesIntercepts(other, None),
        typed('e', second),
    ] {
        mock.to_screen.send(instruction).unwrap();
    }
    mock.teardown(vec![thread]);
    let writes: Vec<_> = writer
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::Write(bytes, _, _) => Some(bytes),
            _ => None,
        })
        .collect();
    assert_eq!(writes, [b"c".to_vec(), b"d".to_vec()]);
    let events: Vec<_> = plugins.try_iter().map(|(event, _)| event).collect();
    assert_eq!(
        intercepted_keys(&events),
        [(plugin, 'a'), (plugin, 'b'), (plugin, 'e')]
    );
}

/// A key layer replaces the write that interception normally sees, so the overlay check offers
/// the key to the intercepting plugin.
#[test]
fn a_key_a_layer_resolved_goes_to_the_intercepting_plugin_first() {
    use crate::route::NotificationEnd;

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    let other_client = ClientId::new(2);
    let plugin = PluginId::new(8);
    let plugins = mock.plugin_receiver.take().unwrap();
    let thread = mock.run(None, vec![]);
    let send = |instruction| mock.to_screen.send(instruction).unwrap();
    // Whether the screen took the key, so that the layer's actions do not run.
    let taken = |key: char, from_layer: bool, client_id| {
        let key = KeyWithModifier::new(BareKey::Char(key));
        let (sender, completed) = tokio::sync::oneshot::channel();
        send(ScreenInstruction::ContextMenuHandleKeyIfOpen {
            key: Some(key.clone()),
            intercept_as: from_layer.then_some(key),
            toggle_command_palette: false,
            open_agents: false,
            open_sessions: false,
            client_id,
            completion: Some(NotificationEnd::new(sender)),
        });
        completed.blocking_recv().unwrap().stdout_message.as_deref() == Some("true")
    };

    assert!(!taken('a', true, client));
    send(ScreenInstruction::InterceptKeyPresses(plugin, client));
    assert!(taken('b', true, client));
    assert!(!taken('c', false, client), "a user's keybinding");
    assert!(!taken('d', true, other_client));
    send(ScreenInstruction::ClearKeyPressesIntercepts(plugin, None));
    assert!(!taken('e', true, client));

    mock.teardown(vec![thread]);
    let events: Vec<_> = plugins.try_iter().map(|(event, _)| event).collect();
    assert_eq!(intercepted_keys(&events), [(plugin, 'b')]);
}

/// Dialogs and pickers keep their keys while a plugin has a key layer. They open in overlay or
/// floating plugin panes, or in place of a pane they hide.
#[test]
fn the_overlay_check_reports_a_focused_dialog() {
    use crate::route::NotificationEnd;
    use yinz_bus::{pty::ReplacedPane, screen::FOCUSED_DIALOG_WANTS_KEY};

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    let interceptor = PluginId::new(8);
    let thread = mock.run(None, vec![]);
    mock.new_tab_with_plugins(vec![PluginId::new(100)]);
    let send = |instruction| mock.to_screen.send(instruction).unwrap();
    let answer = || {
        let key = KeyWithModifier::new(BareKey::Esc);
        let (sender, completed) = tokio::sync::oneshot::channel();
        send(ScreenInstruction::ContextMenuHandleKeyIfOpen {
            key: Some(key.clone()),
            intercept_as: Some(key),
            toggle_command_palette: false,
            open_agents: false,
            open_sessions: false,
            client_id: client,
            completion: Some(NotificationEnd::new(sender)),
        });
        completed.blocking_recv().unwrap().stdout_message.unwrap()
    };
    let open = |pane_id, new_pane_placement| {
        send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
            pane_id,
            initial_pane_title: None,
            hold_for_command: None,
            invoked_with: None,
            new_pane_placement,
            start_suppressed: false,
            client_or_tab_index: ClientTabIndexOrPaneId::ClientId(client),
            completion_tx: None,
            set_blocking: false,
        })));
    };

    assert_eq!(answer(), "false", "a tiled plugin pane");
    open(
        PaneId::Terminal(crate::TerminalId::new(50)),
        NewPanePlacement::Floating(None),
    );
    assert_eq!(answer(), "false", "a floating terminal");

    // Like the quit confirmation, the file finder and the configuration pane.
    for (pane, placement) in [
        (
            PaneId::Plugin(PluginId::new(101)),
            NewPanePlacement::Overlay(OverlayPlacement::modal(None)),
        ),
        (
            PaneId::Terminal(crate::TerminalId::new(51)),
            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
        ),
        (
            PaneId::Plugin(PluginId::new(102)),
            NewPanePlacement::Floating(None),
        ),
    ] {
        open(pane, placement);
        assert_eq!(answer(), FOCUSED_DIALOG_WANTS_KEY, "{pane:?}");
        send(ScreenInstruction::InterceptKeyPresses(interceptor, client));
        assert_eq!(answer(), "true", "an intercepting plugin comes first");
        send(ScreenInstruction::ClearKeyPressesIntercepts(
            interceptor,
            None,
        ));
        send(ScreenInstruction::ClosePane(pane, None, None, None));
        assert_eq!(answer(), "false", "{pane:?} closed");
    }

    let agent = PaneId::Terminal(crate::TerminalId::new(60));
    open(
        agent,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
        },
    );
    assert_eq!(answer(), "false", "a tiled terminal");
    let replace = |pane, replaced| {
        send(ScreenInstruction::ReplacePane(Box::new(
            ReplacePaneRequest {
                new_pane_id: pane,
                hold_for_command: None,
                pane_title: None,
                invoked_with: None,
                replaced,
                client_id_tab_index_or_pane_id: ClientTabIndexOrPaneId::PaneId(agent),
                completion_tx: None,
            },
        )));
    };
    // Like the `agent_exit` prompt, which hides the exited agent's tiled pane.
    let prompt = PaneId::Plugin(PluginId::new(103));
    replace(prompt, ReplacedPane::Suppress);
    assert_eq!(answer(), FOCUSED_DIALOG_WANTS_KEY, "a tiled prompt");
    send(ScreenInstruction::ClosePane(prompt, None, None, None));
    assert_eq!(answer(), "false", "the agent's pane is back");

    let editor = PaneId::Terminal(crate::TerminalId::new(61));
    replace(editor, ReplacedPane::Suppress);
    assert_eq!(answer(), "false", "a terminal over a tiled pane");
    send(ScreenInstruction::ClosePane(editor, None, None, None));

    replace(PaneId::Plugin(PluginId::new(104)), ReplacedPane::Close);
    assert_eq!(answer(), "false", "a tiled plugin pane that hides nothing");
    mock.teardown(vec![thread]);
}

#[test]
fn only_client_keyboard_completion_waits_for_plugin_input() {
    use crate::route::NotificationEnd;
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsCommand, PaneTabsLayout};

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let receiver = mock.plugin_receiver.take().unwrap();
    let client = mock.main_client_id;
    let plugin = PluginId::new(100);
    let screen_thread = mock.run(None, vec![]);
    mock.new_tab_with_plugins(vec![plugin]);
    let pane_tabs = |command| {
        let (response, result) = crossbeam::channel::bounded(1);
        mock.to_screen
            .send(ScreenInstruction::PaneTabs {
                command,
                client_id: client,
                response,
            })
            .unwrap();
        result
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .unwrap()
            .unwrap()
    };
    let info = pane_tabs(PaneTabsCommand::Mount {
        pane_id: PaneId::Plugin(plugin),
        layout: PaneTabsLayout {
            active: 0,
            tabs: vec![PaneTabDescriptor {
                metadata: Default::default(),
                label: "Plugin".into(),
                location: "yinz:strider".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            }],
        },
        existing: 0,
    });
    receiver.try_iter().for_each(drop);
    let key = KeyWithModifier::new(BareKey::Char('x'));
    for (parsed_key, bytes) in [
        (Some(key.clone()), b"x".to_vec()),
        (None, b"x".to_vec()),
        (Some(key.clone()), vec![]),
    ] {
        let (sender, mut completed) = tokio::sync::oneshot::channel();
        mock.to_screen
            .send(ScreenInstruction::WriteCharacter(
                parsed_key,
                bytes,
                false,
                client,
                Some(NotificationEnd::new_client_input(sender)),
            ))
            .unwrap();
        let mut keys = vec![];
        let barrier = loop {
            match receiver
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
                .0
            {
                PluginInstruction::Update(events) => {
                    for (target, target_client, event) in events {
                        if let Event::Key(key) = event {
                            assert_eq!((target, target_client), (Some(plugin), Some(client)));
                            keys.push(key);
                        }
                    }
                },
                PluginInstruction::InputBarrier(target, completion) => {
                    assert_eq!(target, plugin);
                    break completion;
                },
                _ => {},
            }
        };
        assert_eq!(keys, vec![key.clone()], "key must precede its barrier");
        assert!(matches!(
            completed.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        drop(barrier);
        assert!(completed.try_recv().is_ok());
    }

    for target_pane in [false, true] {
        for (parsed_key, bytes) in [
            (Some(key.clone()), b"x".to_vec()),
            (None, b"x".to_vec()),
            (Some(key.clone()), vec![]), // forwarded key
        ] {
            let (sender, mut completed) = tokio::sync::oneshot::channel();
            let completion = Some(NotificationEnd::new(sender));
            let instruction = if target_pane {
                if parsed_key.is_some() {
                    ScreenInstruction::WriteKeyToPaneId(
                        parsed_key,
                        bytes,
                        false,
                        PaneId::Plugin(plugin),
                        completion,
                    )
                } else {
                    ScreenInstruction::WriteToPaneId(bytes, PaneId::Plugin(plugin), completion)
                }
            } else {
                ScreenInstruction::WriteCharacter(parsed_key, bytes, false, client, completion)
            };
            mock.to_screen.send(instruction).unwrap();
            // Fence the write without processing plugin instructions: a synchronous plugin
            // caller must complete while its own executor is still busy with that call.
            pane_tabs(PaneTabsCommand::Focus {
                id: info.id,
                bar: false,
            });
            assert!(completed.try_recv().is_ok());
            let mut keys = vec![];
            for (instruction, _) in receiver.try_iter() {
                match instruction {
                    PluginInstruction::InputBarrier(..) => {
                        panic!("plugin writes must not queue an input barrier");
                    },
                    PluginInstruction::Update(events) => {
                        for (target, target_client, event) in events {
                            if let Event::Key(key) = event {
                                assert_eq!(target, Some(plugin));
                                assert_eq!(target_client, (!target_pane).then_some(client));
                                keys.push(key);
                            }
                        }
                    },
                    _ => {},
                }
            }
            assert_eq!(keys, vec![key.clone()]);
        }
    }

    pane_tabs(PaneTabsCommand::Focus {
        id: info.id,
        bar: true,
    });
    receiver.try_iter().for_each(drop);
    let (sender, mut completed) = tokio::sync::oneshot::channel();
    mock.to_screen
        .send(ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(BareKey::Right)),
            b"\x1b[C".to_vec(),
            false,
            client,
            Some(NotificationEnd::new_client_input(sender)),
        ))
        .unwrap();
    // The reply fences the preceding keyboard instruction on the screen thread.
    pane_tabs(PaneTabsCommand::Focus {
        id: info.id,
        bar: false,
    });
    assert!(completed.try_recv().is_ok());
    assert!(receiver
        .try_iter()
        .all(|(instruction, _)| match instruction {
            PluginInstruction::InputBarrier(..) => false,
            PluginInstruction::Update(events) => events
                .iter()
                .all(|(_, _, event)| !matches!(event, Event::Key(_))),
            _ => true,
        }));
    mock.teardown(vec![screen_thread]);
}

#[test]
fn running_list_reports_only_the_plugin_that_receives_each_clients_keys() {
    let size = Size { cols: 80, rows: 24 };
    let mut mock = MockScreen::new(size);
    let first = mock.main_client_id;
    let second = ClientId::new(2);
    let detached = ClientId::new(3);
    let [old, new, other] = [7, 8, 9].map(PluginId::new);
    let thread = mock.run(None, vec![]);
    let listed = |steps: Vec<ScreenInstruction>| {
        for step in steps {
            mock.to_screen.send(step).unwrap();
        }
        let (reply, interceptors) = std::sync::mpsc::channel();
        mock.to_screen
            .send(ScreenInstruction::ListKeyInterceptors { reply })
            .unwrap();
        interceptors
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
    };
    assert_eq!(listed(vec![]), BTreeMap::new());
    // The first plugin's clear arrives after the second one took over.
    assert_eq!(
        listed(vec![
            ScreenInstruction::InterceptKeyPresses(old, first),
            ScreenInstruction::InterceptKeyPresses(new, first),
            ScreenInstruction::ClearKeyPressesIntercepts(old, Some(first)),
        ]),
        BTreeMap::from([(first, new)])
    );
    // Nothing attached the third client, as with a one-shot CLI client that started a plugin.
    assert_eq!(
        listed(vec![
            ScreenInstruction::AddClient(second, size, None, None, None),
            ScreenInstruction::InterceptKeyPresses(other, second),
            ScreenInstruction::InterceptKeyPresses(other, detached),
        ]),
        BTreeMap::from([(first, new), (second, other)])
    );
    assert_eq!(
        listed(vec![ScreenInstruction::PluginUnloaded(new)]),
        BTreeMap::from([(second, other)])
    );
    mock.teardown(vec![thread]);
}

/// An open palette gets keys before their bindings run, so the check itself opens the list.
#[test]
fn a_session_list_key_replaces_an_open_palette() {
    use crate::route::NotificationEnd;
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Command, Message};

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    let plugins = mock.plugin_receiver.take().unwrap();
    let thread = mock.run(None, vec![]);
    let send = |instruction| mock.to_screen.send(instruction).unwrap();
    let handled = || {
        let (sender, completed) = tokio::sync::oneshot::channel();
        send(ScreenInstruction::ContextMenuHandleKeyIfOpen {
            key: Some(KeyWithModifier::new(BareKey::Char('s'))),
            intercept_as: None,
            toggle_command_palette: false,
            open_agents: false,
            open_sessions: true,
            client_id: client,
            completion: Some(NotificationEnd::new(sender)),
        });
        completed.blocking_recv().unwrap().stdout_message.as_deref() == Some("true")
    };
    send(ScreenInstruction::CommandPalette(Instruction::Command {
        owner: Owner {
            plugin_id: PluginId::new(50),
            generation: 1,
            client_id: None,
        },
        client,
        unavailable: Arc::new(AtomicBool::new(false)),
        command: Command::Register {
            id: "sessions".into(),
            title: "Sessions".into(),
            registration: "1".into(),
            static_actions: true,
        },
    }));
    assert!(!handled(), "without a palette the binding runs");
    send(ScreenInstruction::ToggleCommandPalette(client, None));
    assert!(handled());

    mock.teardown(vec![thread]);
    let views: Vec<_> = plugins
        .try_iter()
        .filter_map(|(event, _)| match event {
            PluginInstruction::PluginPalette(delivery) => match delivery.message {
                Message::Discover { scope, .. } => Some(scope.view),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(
        matches!(views.as_slice(), [0, list] if *list != 0),
        "the root, then the session list: {views:?}"
    );
}

#[test]
fn opening_the_session_list_reports_whether_it_opened() {
    use crate::route::NotificationEnd;

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    let thread = mock.run(None, vec![]);
    let open = |client_id| {
        let (sender, completed) = tokio::sync::oneshot::channel();
        mock.to_screen
            .send(ScreenInstruction::OpenSessions(
                client_id,
                Some(NotificationEnd::new(sender)),
            ))
            .unwrap();
        let result = completed.blocking_recv().unwrap();
        (result.exit_status, result.error_message)
    };
    assert_eq!(open(client), (None, None));
    let refused = |cause: &str| {
        let message = format!("Cannot open the session list: {cause}");
        (Some(1), Some(message))
    };
    assert_eq!(
        open(ClientId::new(99)),
        refused("the client has no active pane.")
    );
    mock.to_screen
        .send(ScreenInstruction::RemoveClient(client))
        .unwrap();
    assert_eq!(
        open(client),
        refused("no client is attached to this session.")
    );
    mock.teardown(vec![thread]);
}
