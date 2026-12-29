#[cfg(test)]
const PLUGIN_2: yinz_types::internal_ids::PluginId = yinz_types::internal_ids::PluginId::new(2);

use super::*;
use yinz_test_support::Watched;
use yinz_types::internal_ids::TabNumber;
use yinz_types::internal_ids::TabPosition;

fn assert_no_cursor_reports(instructions: impl Iterator<Item = PluginInstruction>) {
    for instruction in instructions {
        if let PluginInstruction::Update(updates) = instruction {
            for (_, _, event) in updates {
                assert!(
                    !matches!(
                        event,
                        Event::PaneUpdate(..) | Event::TabUpdate(..) | Event::SessionUpdate(..)
                    ),
                    "cursor broadcast session state: {event:?}"
                );
            }
        }
    }
}

/// Query a pane. The reply follows every instruction sent before it, with its reports.
fn pane_info(
    to_screen: &SenderWithContext<ScreenInstruction>,
    pane_id: PaneId,
) -> Option<yinz_types::data::PaneInfo> {
    let (tx, rx) = crossbeam::channel::bounded(1);
    to_screen
        .send(ScreenInstruction::GetPaneInfo {
            pane_id,
            response_channel: tx,
        })
        .unwrap();
    rx.recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
}

/// Discard everything the initial layout reports. Its first frame publishes the derived tab names,
/// and the background jobs thread requests that frame, so a query sent after the layout can be
/// answered first. Wait for the frame, then for its handler to finish reporting.
fn discard_startup_reports(
    mock: &MockScreen,
    size: Size,
    server_log: &Watched<Vec<ServerInstruction>>,
    plugin_rx: &Receiver<(PluginInstruction, ErrorContext)>,
) {
    wait_for_render_after(server_log, size, 0, "the initial layout", |_, frame| {
        frame.contains("Pane #1")
    });
    assert!(pane_info(&mock.to_screen, PaneId::Terminal(TerminalId::new(0))).is_some());
    plugin_rx.try_iter().for_each(drop);
}

#[test]
fn queued_plugin_output_follows_the_retained_source_through_disconnects() {
    let size = Size { cols: 80, rows: 10 };
    let followed = ClientId::new(1);
    let watcher = ClientId::new(2);
    let other = ClientId::new(3);
    for transition in [
        "retain", "release", "switch", "replace", "reuse", "ordinary",
    ] {
        let mut mock = MockScreen::new(size);
        let server_rx = mock.server_receiver.take().unwrap();
        let screen_thread = mock.run(None, vec![]);
        let received = Watched::new(vec![]);
        let server_thread =
            log_actions_in_thread!(received, ServerInstruction::KillSession, server_rx);
        let send = |instruction| mock.to_screen.send(instruction).unwrap();
        if transition != "ordinary" {
            send(ScreenInstruction::AddWatcherClient(watcher, size));
        }
        send(ScreenInstruction::PluginBytes(vec![
            PluginRenderAsset::new(PLUGIN_2, followed, b"queued-before-detach".to_vec()),
        ]));
        send(ScreenInstruction::ShowPluginCursor(
            PLUGIN_2,
            followed,
            Some((2, 1)),
        ));
        send(ScreenInstruction::RemoveClient(followed));
        if !matches!(transition, "ordinary" | "retain") {
            send(ScreenInstruction::RemoveWatcherClient(watcher));
        }
        match transition {
            "release" => send(ScreenInstruction::SetFollowedClient(followed)),
            "switch" => {
                send(ScreenInstruction::SetFollowedClient(other));
                // Accept the old source again so stale queued events cannot hide behind
                // accepts_plugin_output rejecting them when the pane is created.
                send(ScreenInstruction::SetFollowedClient(followed));
            },
            "replace" => {
                send(ScreenInstruction::AddClient(other, size, None, None, None));
                send(ScreenInstruction::AddClient(
                    followed, size, None, None, None,
                ));
                send(ScreenInstruction::SetFollowedClient(followed));
            },
            "reuse" | "ordinary" => {
                send(ScreenInstruction::AddClient(
                    followed, size, None, None, None,
                ));
            },
            _ => {},
        }
        send(ScreenInstruction::AddWatcherClient(watcher, size));
        send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
            pane_id: PaneId::Plugin(PLUGIN_2),
            initial_pane_title: None,
            hold_for_command: None,
            invoked_with: None,
            new_pane_placement: NewPanePlacement::InPlace {
                pane_id_to_replace: Some(PaneId::Terminal(TerminalId::new(0))),
                close_replaced_pane: true,
                borderless: Some(false),
            },
            start_suppressed: false,
            client_or_tab_index: ClientTabIndexOrPaneId::TabIndex(TabId::new(0)),
            completion_tx: None,
            set_blocking: false,
        })));
        // Creation requeues pending events. The reply guarantees they are in the queue
        // before the rename, so its visible title marks a frame after their replay.
        assert!(pane_info(&mock.to_screen, PaneId::Plugin(PLUGIN_2)).is_some());
        send(ScreenInstruction::RenamePane {
            target: PaneTarget::PaneUnreported(PaneId::Plugin(PLUGIN_2)),
            name: b"ready-after-placement".to_vec(),
            completion: None,
        });
        let (cursor, frame) = received.wait_until(
            "watcher sees plugin after queued output replay",
            yinz_test_support::default_timeout(),
            |events| {
                let mut grid = grid_for_render_snapshot(size);
                events
                    .iter()
                    .filter_map(|event| match event {
                        ServerInstruction::Render(Some(clients)) => clients.get(&watcher),
                        _ => None,
                    })
                    .map(|bytes| take_snapshot_and_cursor_coordinates(bytes, &mut grid))
                    .find(|(_, frame)| frame.contains("ready-after-placement"))
            },
        );
        assert_eq!(
            frame.contains("queued-before-detach"),
            transition == "retain",
            "{transition}: {frame}"
        );
        assert_eq!(
            cursor,
            (transition == "retain").then_some((3, 2)),
            "{transition}: {frame}"
        );
        mock.teardown(vec![screen_thread, server_thread]);
    }
}

#[test]
fn plugin_cursor_show_move_and_hide_render_without_session_reports() {
    let size = Size { cols: 80, rows: 10 };
    let mut mock = MockScreen::new(size);
    let client_id = mock.main_client_id;
    let plugin_rx = mock.plugin_receiver.take().unwrap();
    let server_rx = mock.server_receiver.take().unwrap();
    let received = Watched::new(vec![]);
    let server_thread = log_actions_in_thread!(received, ServerInstruction::KillSession, server_rx);
    let screen_thread = mock.run(None, vec![]);
    let to_screen = mock.to_screen.clone();
    let barrier = || pane_info(&to_screen, PaneId::Plugin(PLUGIN_2));
    discard_startup_reports(&mock, size, &received, &plugin_rx);

    // A cursor sent during load stays buffered until the screen places the plugin.
    mock.to_screen
        .send(ScreenInstruction::ShowPluginCursor(
            PLUGIN_2,
            client_id,
            Some((2, 1)),
        ))
        .unwrap();
    assert!(barrier().is_none());
    assert_no_cursor_reports(plugin_rx.try_iter().map(|(instruction, _)| instruction));
    mock.new_tab_with_plugins(vec![PLUGIN_2]);
    mock.to_screen
        .send(ScreenInstruction::PluginBytes(vec![PluginRenderAsset {
            plugin_id: PLUGIN_2,
            client_id,
            bytes: b"workflow".to_vec(),
            bar_layout: None,
            ribbon_arrows: None,
            client_size: None,
        }]))
        .unwrap();

    wait_for_render_after(
        &received,
        size,
        0,
        "buffered plugin cursor after placement",
        |cursor, frame| cursor == Some((3, 2)) && frame.contains("workflow"),
    );

    assert!(barrier().is_some());
    plugin_rx.try_iter().for_each(drop);
    for position in [None, Some((4, 2)), Some((7, 3)), None] {
        let checkpoint = received.lock().len();
        mock.to_screen
            .send(ScreenInstruction::ShowPluginCursor(
                PLUGIN_2, client_id, position,
            ))
            .unwrap();
        wait_for_render_after(
            &received,
            size,
            checkpoint,
            "plugin cursor output",
            |cursor, frame| {
                cursor == position.map(|(x, y)| (x + 1, y + 1)) && frame.contains("workflow")
            },
        );
        barrier();
        assert_no_cursor_reports(plugin_rx.try_iter().map(|(instruction, _)| instruction));
    }
    mock.teardown(vec![screen_thread, server_thread]);
}

#[test]
fn early_plugin_output_survives_layout_and_replayed_cursor_renders_without_session_reports() {
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);
    let (plugin_tx, plugin_rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "file:/path/to/fake/plugin",
        &None,
        None,
        None,
    )
    .unwrap();
    screen
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(client_id))
        .unwrap();
    // Startup sizes the client before loading plugins, but attaches it only after layout.
    assert!(screen.core.client_sizes.contains_key(&client_id));
    assert!(!screen.core.connected_clients.borrow().contains(&client_id));
    let pending_frames = screen
        .handle_plugin_render_assets(vec![PluginRenderAsset::new(
            PLUGIN_2,
            client_id,
            b"workflow".to_vec(),
        )])
        .unwrap();
    assert_eq!(pending_frames.len(), 1);
    assert!(!screen.show_plugin_cursor(PLUGIN_2, client_id, Some((1, 1))));
    screen
        .apply_layout(
            TiledPaneLayout {
                children: vec![TiledPaneLayout {
                    run: Some(Run::Plugin(run.clone())),
                    ..Default::default()
                }],
                ..Default::default()
            },
            vec![],
            vec![],
            vec![],
            HashMap::from([(run, vec![PLUGIN_2])]),
            TabId::new(0),
            true,
            client_id,
            None,
        )
        .unwrap();
    super::super::replay_pending_plugin_events(
        &mut screen,
        vec![
            ScreenInstruction::PluginBytes(pending_frames),
            ScreenInstruction::ShowPluginCursor(PLUGIN_2, client_id, Some((1, 1))),
        ],
    )
    .unwrap();
    let server_rx = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(size);
    // Settle the initial frame and its derived tab title before measuring cursor-only work.
    let (cursor, frame) =
        render_frame_and_cursor_into(&mut screen, &server_rx, client_id, &mut grid);
    assert!(frame.contains("workflow"), "{frame}");
    assert_eq!(cursor, Some((1, 1)));
    plugin_rx.try_iter().for_each(drop);
    let (jobs_tx, jobs_rx) = channels::unbounded();
    screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(jobs_tx));
    for position in [Some((2, 1)), Some((5, 3)), None] {
        super::super::replay_pending_plugin_events(
            &mut screen,
            vec![ScreenInstruction::ShowPluginCursor(
                PLUGIN_2, client_id, position,
            )],
        )
        .unwrap();
        assert!(jobs_rx
            .try_iter()
            .any(|(job, _)| job == BackgroundJob::RenderToClients));
        let (cursor, frame) =
            render_frame_and_cursor_into(&mut screen, &server_rx, client_id, &mut grid);
        assert_no_cursor_reports(plugin_rx.try_iter().map(|(instruction, _)| instruction));
        assert!(frame.contains("workflow"), "{frame}");
        assert_eq!(cursor, position);
    }
}

#[test]
fn a_pane_exit_updates_the_subscribed_tab_count_without_another_action() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_types::internal_ids::TabId;

    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    let tab = TabId::new(0);
    let client = ClientId::new(1);
    let plugin = crate::PluginId::new(77);
    let terminal = PaneId::Terminal(TerminalId::new(2));
    let (sender, commands) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(sender));
    new_tab(&mut screen, 1, tab);
    add_pane_to_tab(&mut screen, tab, terminal, false);
    let floating = PaneId::Terminal(TerminalId::new(3));
    add_pane_to_tab(&mut screen, tab, floating, true);
    screen
        .core
        .tabs
        .get_mut(&tab)
        .unwrap()
        .show_floating_panes();
    let subscription = ScreenInstruction::UpdateBackgroundPluginSubscriptions(
        plugin,
        client,
        HashSet::from([EventType::TabUpdate]),
    );
    let mut state = EventLoopState::default();
    let hide = ScreenInstruction::HideFloatingPanes {
        client_id: client,
        tab_id: Some(tab),
        completion: None,
    };
    let show = ScreenInstruction::ShowFloatingPanes {
        client_id: client,
        tab_id: Some(tab),
        completion: None,
    };
    let mut dispatch = |screen: &mut Screen, msg| {
        assert!(process_instruction(screen, &mut state, msg)
            .unwrap()
            .is_continue());
    };
    let check = |screen: &Screen, tiled_count, floating_count, visible| {
        let updates = capture.drain_plugin_updates();
        let active = updates
            .iter()
            .rev()
            .find_map(|(target, owner, event)| match event {
                Event::TabUpdate(tabs) if *target == Some(plugin) && *owner == Some(client) => tabs
                    .iter()
                    .find(|entry| entry.active && entry.tab_id == tab),
                _ => None,
            })
            .expect("the plugin received an update for this tab");
        assert_eq!(active.selectable_tiled_panes_count, tiled_count);
        assert_eq!(active.selectable_floating_panes_count, floating_count);
        assert_eq!(
            screen.core.tabs[&tab].are_floating_panes_visible(),
            visible,
            "screen"
        );
        assert_eq!(active.are_floating_panes_visible, visible, "plugin");
    };

    dispatch(&mut screen, subscription);
    check(&screen, 2, 1, true);
    dispatch(&mut screen, hide);
    check(&screen, 2, 1, false);
    dispatch(&mut screen, show);
    check(&screen, 2, 1, true);

    // Ctrl-C on an exited command queues a close back to the screen. The
    // subscriber must see the layer go away when that instruction runs.
    dispatch(
        &mut screen,
        ScreenInstruction::HoldPane(floating, Some(0), Default::default()),
    );
    dispatch(
        &mut screen,
        ScreenInstruction::WriteCharacter(None, vec![3], false, client, None),
    );
    let close = commands
        .try_iter()
        .map(|(msg, _)| msg)
        .find(|msg| matches!(msg, ScreenInstruction::CloseFocus { .. }))
        .expect("the held command requested a close");
    capture.drain_plugin_updates();
    dispatch(&mut screen, close);
    check(&screen, 2, 0, false);

    dispatch(
        &mut screen,
        ScreenInstruction::ClosePane(terminal, None, None, Some(0)),
    );
    check(&screen, 1, 0, false);
}

#[test]
fn a_late_mode_subscription_sends_the_current_mode_only_to_the_new_subscriber() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_types::internal_ids::TabId;

    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    let client = ClientId::new(1);
    screen.change_mode(InputMode::Locked, None, client).unwrap();
    capture.drain_plugin_updates();

    let mut state = EventLoopState::default();
    let first = crate::PluginId::new(71);
    let second = crate::PluginId::new(72);
    for (plugin, subscribe, send) in [
        (first, true, true),
        (second, true, true),
        (first, true, false),
        (second, false, false),
        (second, true, true),
    ] {
        let events = if subscribe {
            HashSet::from([EventType::ModeUpdate])
        } else {
            HashSet::new()
        };
        let update = ScreenInstruction::UpdateBackgroundPluginSubscriptions(plugin, client, events);
        assert!(process_instruction(&mut screen, &mut state, update)
            .unwrap()
            .is_continue());
        let received: Vec<_> = capture
            .drain_plugin_updates()
            .into_iter()
            .filter_map(|(target, owner, event)| match event {
                Event::ModeUpdate(info) => Some((target, owner, info.mode, info.top_cutout)),
                _ => None,
            })
            .collect();
        let expected = send.then_some((Some(plugin), Some(client), InputMode::Locked, None));
        assert_eq!(received, expected.as_slice());
    }
}

#[test]
fn a_background_plugin_subscribing_after_layout_receives_current_panes_and_tabs() {
    let size = Size { cols: 80, rows: 10 };
    let mut mock = MockScreen::new(size);
    let plugin = crate::PluginId::new(99);
    let client = mock.main_client_id;
    let receiver = mock.plugin_receiver.take().unwrap();
    let server_rx = mock.server_receiver.take().unwrap();
    let server_log = Watched::new(vec![]);
    let server_thread =
        log_actions_in_thread!(server_log, ServerInstruction::KillSession, server_rx);
    let screen_thread = mock.run(None, vec![]);
    // The subscription must arrive in a quiet session, where no startup report can answer it.
    discard_startup_reports(&mock, size, &server_log, &receiver);
    let received = Watched::new(vec![]);
    let plugin_thread = log_actions_in_thread!(received, PluginInstruction::Exit, receiver);
    mock.to_screen
        .send(ScreenInstruction::UpdateBackgroundPluginSubscriptions(
            plugin,
            client,
            HashSet::from([EventType::PaneUpdate, EventType::TabUpdate]),
        ))
        .unwrap();
    received.wait_until(
        "late background subscriber receives current panes and tabs",
        yinz_test_support::default_timeout(),
        |instructions| {
            let mut panes = false;
            let mut tabs = false;
            for instruction in instructions {
                if let PluginInstruction::Update(updates) = instruction {
                    for (target, owner, event) in updates {
                        if *target != Some(plugin) || *owner != Some(client) {
                            continue;
                        }
                        match event {
                            Event::PaneUpdate(manifest) => {
                                panes |=
                                    manifest.panes.values().flatten().any(|pane| {
                                        pane.id == PaneId::Terminal(TerminalId::new(0))
                                    });
                            },
                            Event::TabUpdate(current) => tabs |= !current.is_empty(),
                            _ => {},
                        }
                    }
                }
            }
            (panes && tabs).then_some(())
        },
    );
    mock.teardown(vec![screen_thread, plugin_thread, server_thread]);
}

#[test]
pub fn background_plugin_receives_broadcasts_regardless_of_active_tab() {
    // Tab 0: plugin pane 2 (from new_tab_with_plugins, queued before run)
    // Tab 1: plugin pane 3 (from new_tab_with_plugins, queued before run)
    // Tab 2: terminal panes only (from run, starts screen thread)
    // After run, client is on tab 2. Switch to tab 0 (plugin 2).
    // Background plugin 99 should also receive updates.
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(10);

    let mut mock_screen = MockScreen::new(size);
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(2)]);
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(3)]);
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);

    // Register background plugin 99 with the main_client_id (1), not the CLI client_id (10)
    let main_client_id = mock_screen.main_client_id;
    let mut bg_subs = HashSet::new();
    bg_subs.insert(EventType::TabUpdate);
    bg_subs.insert(EventType::ModeUpdate);
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::UpdateBackgroundPluginSubscriptions(
            crate::PluginId::new(99),
            main_client_id,
            bg_subs,
        ));
    let received_plugin_instructions = Watched::new(vec![]);
    let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
    let plugin_thread = log_actions_in_thread!(
        received_plugin_instructions,
        PluginInstruction::Exit,
        plugin_receiver
    );

    // A TabUpdate addressed to this subscriber proves the screen has
    // applied the subscription and all earlier startup instructions.
    let received_tab = |instruction: &PluginInstruction, position| {
        matches!(instruction, PluginInstruction::Update(events) if events.iter().any(|(pid, cid, event)| {
            *pid == Some(crate::PluginId::new(99)) && *cid == Some(main_client_id)
                && matches!(event, Event::TabUpdate(tabs) if tabs.iter().any(|tab| tab.active && tab.position == TabPosition::new(position)))
        }))
    };
    received_plugin_instructions.wait_until(
        "subscription reports the terminal tab",
        yinz_test_support::default_timeout(),
        |log| {
            log.iter()
                .any(|instruction| received_tab(instruction, 2))
                .then_some(())
        },
    );
    let instructions_before_switch = received_plugin_instructions.lock().len();

    // Switch to tab 0 (1-based index 1 = position 0 = tab with plugin 2)
    let goto_tab = CliAction::GoToTab {
        index: TabNumber::new(1),
    };
    send_cli_action_to_server(&session_metadata, goto_tab, client_id);
    received_plugin_instructions.wait_until(
        "the background plugin sees the switch",
        yinz_test_support::default_timeout(),
        |log| {
            log[instructions_before_switch..]
                .iter()
                .any(|instruction| received_tab(instruction, 0))
                .then_some(())
        },
    );

    // Teardown joins the screen before it closes the plugin log, including
    // any ModeUpdate sent after the TabUpdate.
    mock_screen.teardown(vec![plugin_thread, screen_thread]);

    let instructions = received_plugin_instructions.lock();
    // Only examine instructions sent after the switch
    let instructions_after_switch = &instructions[instructions_before_switch..];
    let mut plugin_ids_that_received_tab_update: Vec<u32> = vec![];
    let mut plugin_ids_that_received_mode_update: Vec<u32> = vec![];
    for instruction in instructions_after_switch.iter() {
        if let PluginInstruction::Update(updates) = instruction {
            for (pid, _cid, event) in updates {
                match event {
                    Event::TabUpdate(..) => {
                        if let Some(id) = pid {
                            plugin_ids_that_received_tab_update.push(id.get());
                        }
                    },
                    Event::ModeUpdate(..) => {
                        if let Some(id) = pid {
                            plugin_ids_that_received_mode_update.push(id.get());
                        }
                    },
                    _ => {},
                }
            }
        }
    }

    // Plugin 2 (active tab) and plugin 99 (background) should receive updates
    assert!(
        plugin_ids_that_received_tab_update.contains(&2),
        "Active tab plugin 2 should receive TabUpdate, got: {:?}",
        plugin_ids_that_received_tab_update
    );
    assert!(
        plugin_ids_that_received_tab_update.contains(&99),
        "Background plugin 99 should receive TabUpdate, got: {:?}",
        plugin_ids_that_received_tab_update
    );
    // Plugin 3 (inactive tab) should NOT receive updates
    assert!(
        !plugin_ids_that_received_tab_update.contains(&3),
        "Inactive tab plugin 3 should NOT receive TabUpdate, got: {:?}",
        plugin_ids_that_received_tab_update
    );

    // ModeUpdate is sent via update_input_modes() to tab plugins only (not background plugins).
    // Background plugins receive ModeUpdate only via explicit broadcast_mode_update calls.
    // So during tab switch, only the active tab's plugins get ModeUpdate.
    assert!(
        plugin_ids_that_received_mode_update.contains(&2),
        "Active tab plugin 2 should receive ModeUpdate, got: {:?}",
        plugin_ids_that_received_mode_update
    );
    assert!(
        !plugin_ids_that_received_mode_update.contains(&3),
        "Inactive tab plugin 3 should NOT receive ModeUpdate, got: {:?}",
        plugin_ids_that_received_mode_update
    );
}

#[test]
pub fn tab_switch_only_updates_active_tab_plugins() {
    // Tab 0: plugin pane 2 (from new_tab_with_plugins)
    // Tab 1: plugin pane 3 (from new_tab_with_plugins)
    // Tab 2: terminal panes only (from run)
    // After run, client is on tab 2. Switch to tab 0 (plugin 2).
    // Only plugin 2 should receive updates; plugin 3 should not.
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(10);

    let mut mock_screen = MockScreen::new(size);
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(2)]);
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(3)]);
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);

    let received_plugin_instructions = Watched::new(vec![]);
    let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
    let plugin_thread = log_actions_in_thread!(
        received_plugin_instructions,
        PluginInstruction::Exit,
        plugin_receiver
    );

    // Drain initial setup instructions before the GoToTab action
    std::thread::sleep(std::time::Duration::from_millis(100));
    let instructions_before_switch = received_plugin_instructions.lock().len();

    // Switch to tab 0 (1-based index 1 = position 0 = tab with plugin 2)
    let goto_tab = CliAction::GoToTab {
        index: TabNumber::new(1),
    };
    send_cli_action_to_server(&session_metadata, goto_tab, client_id);
    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![plugin_thread, screen_thread]);

    let instructions = received_plugin_instructions.lock();
    let instructions_after_switch = &instructions[instructions_before_switch..];
    let mut plugin_ids_that_received_updates: Vec<u32> = vec![];
    for instruction in instructions_after_switch.iter() {
        if let PluginInstruction::Update(updates) = instruction {
            for (pid, _cid, event) in updates {
                match event {
                    Event::TabUpdate(..) | Event::ModeUpdate(..) => {
                        if let Some(id) = pid {
                            plugin_ids_that_received_updates.push(id.get());
                        }
                    },
                    _ => {},
                }
            }
        }
    }

    // Only plugin 2 (active tab after switch) should receive TabUpdate/ModeUpdate
    assert!(
        plugin_ids_that_received_updates.contains(&2),
        "Active tab plugin 2 should receive updates, got: {:?}",
        plugin_ids_that_received_updates
    );
    assert!(
        !plugin_ids_that_received_updates.contains(&3),
        "Inactive tab plugin 3 should NOT receive updates, got: {:?}",
        plugin_ids_that_received_updates
    );
}

#[test]
pub fn inactive_tab_plugins_get_fresh_state_on_activation() {
    // Tab 0: plugin pane 2 (from new_tab_with_plugins)
    // Tab 1: terminal panes only (from run, client starts here)
    // Switch to tab 0 → plugin 2 becomes active and receives TabUpdate with both tabs.
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(10);

    let mut mock_screen = MockScreen::new(size);
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(2)]);
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);

    let received_plugin_instructions = Watched::new(vec![]);
    let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
    let plugin_thread = log_actions_in_thread!(
        received_plugin_instructions,
        PluginInstruction::Exit,
        plugin_receiver
    );

    // Drain initial setup instructions before the GoToTab action
    std::thread::sleep(std::time::Duration::from_millis(100));
    let instructions_before_switch = received_plugin_instructions.lock().len();

    // Switch to tab 0 (1-based index 1 = position 0 = tab with plugin 2)
    let goto_tab = CliAction::GoToTab {
        index: TabNumber::new(1),
    };
    send_cli_action_to_server(&session_metadata, goto_tab, client_id);
    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![plugin_thread, screen_thread]);

    let instructions = received_plugin_instructions.lock();
    let instructions_after_switch = &instructions[instructions_before_switch..];
    let tab_update_for_plugin_2 = instructions_after_switch.iter().find_map(|instruction| {
        if let PluginInstruction::Update(updates) = instruction {
            for (pid, _cid, event) in updates {
                if let (Some(PLUGIN_2), Event::TabUpdate(tab_infos)) = (pid, event) {
                    return Some(tab_infos.clone());
                }
            }
        }
        None
    });

    assert!(
        tab_update_for_plugin_2.is_some(),
        "Plugin 2 should receive a TabUpdate after becoming active"
    );
    let tab_infos = tab_update_for_plugin_2.unwrap();
    assert!(
        tab_infos.len() >= 2,
        "TabUpdate should contain info for both tabs, got {} tabs",
        tab_infos.len()
    );
    let active_tab = tab_infos.iter().find(|t| t.active);
    assert!(
        active_tab.is_some(),
        "TabUpdate should have an active tab marked"
    );
    // Tab at position 0 should be active after switching to GoToTab index 1 (1-based)
    let active_tab = active_tab.unwrap();
    assert_eq!(
        active_tab.position,
        TabPosition::new(0),
        "The first tab (position 0) should be active, got position {}",
        active_tab.position
    );
}

#[test]
pub fn closing_tab_updates_input_modes_of_destination_tab_plugins() {
    // Tab 0: plugin pane 2 (from new_tab_with_plugins)
    // Tab 1: two terminal panes (from run, client starts here)
    // Closing tab 1 sends the client back to tab 0, whose plugin last heard about the
    // client's mode when it left. It has to be told again on arrival.
    let size = Size { cols: 80, rows: 10 };

    let mut mock_screen = MockScreen::new(size);
    let client_id = mock_screen.main_client_id;
    mock_screen.new_tab_with_plugins(vec![crate::PluginId::new(2)]);
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
        ..Default::default()
    };
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);

    let received_plugin_instructions = Watched::new(vec![]);
    let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
    let plugin_thread = log_actions_in_thread!(
        received_plugin_instructions,
        PluginInstruction::Exit,
        plugin_receiver
    );

    let close_tab = CliAction::CloseTab { tab_id: None };
    send_cli_action_to_server(&session_metadata, close_tab, client_id);

    // The screen thread drains its instructions in order and this log is fed by it alone, so
    // the close begins at the first `PaneClosed` (nothing else closes a pane here) and is
    // over once plugin 2 has been told the tab list shrank to the one surviving tab.
    let close_started_at = |instructions: &[PluginInstruction]| -> Option<usize> {
        instructions.iter().position(|instruction| {
            matches!(
                instruction,
                PluginInstruction::Update(updates)
                    if updates.iter().any(|(_, _, event)| matches!(event, Event::PaneClosed(..)))
            )
        })
    };
    let mode_updates_after = |instructions: &[PluginInstruction]| -> Vec<(yinz_types::internal_ids::PluginId, ClientId)> {
        let Some(from) = close_started_at(instructions) else {
            return vec![];
        };
        instructions[from..]
            .iter()
            .flat_map(|instruction| match instruction {
                PluginInstruction::Update(updates) => updates.as_slice(),
                _ => &[],
            })
            .filter_map(|(pid, cid, event)| match (pid, cid, event) {
                (Some(pid), Some(cid), Event::ModeUpdate(..)) => Some((*pid, *cid)),
                _ => None,
            })
            .collect()
    };
    let mode_updates_received = received_plugin_instructions.wait_until_described(
        "plugin 2 to be told only one tab is left after the close",
        yinz_test_support::default_timeout(),
        |instructions| {
            let from = close_started_at(instructions)?;
            let close_finished = instructions[from..].iter().any(|instruction| {
                matches!(
                    instruction,
                    PluginInstruction::Update(updates)
                        if updates.iter().any(|(pid, _, event)| matches!(
                            (pid, event),
                            (Some(PLUGIN_2), Event::TabUpdate(tabs)) if tabs.len() == 1
                        ))
                )
            });
            close_finished.then(|| mode_updates_after(instructions))
        },
        |instructions| {
            format!(
                "{} plugin instruction(s), close started at {:?}, mode updates since: {:?}",
                instructions.len(),
                close_started_at(instructions),
                mode_updates_after(instructions)
            )
        },
    );

    mock_screen.teardown(vec![plugin_thread, screen_thread]);

    assert!(
        mode_updates_received.contains(&(crate::PluginId::new(2), client_id)),
        "Plugin 2 in the tab focus returned to should receive a ModeUpdate for client {}, got: {:?}",
        client_id,
        mode_updates_received
    );
}

#[test]
fn restored_pane_metadata_is_published_before_pane_tabs_mount() {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    for floating in [false, true] {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, true, true);
        let (tx, updates) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let client = ClientId::new(1);
        new_tab(&mut screen, 1, TabId::new(0));
        screen
            .core
            .background_plugin_subscriptions
            .insert((PLUGIN_2, client), HashSet::from([EventType::PaneUpdate]));
        let tab = TabId::new(1);
        screen.new_tab(tab, (vec![], vec![]), None, None).unwrap();
        let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            "yinz:strider",
            &None,
            None,
            None,
        )
        .unwrap();
        let tabs = Some(PaneTabsLayout {
            active: 1,
            tabs: [1, 2]
                .map(|value| PaneTabDescriptor {
                    metadata: [("issue".into(), value.into())].into(),
                    label: format!("slot {value}"),
                    location: "yinz:strider".into(),
                    configuration: Default::default(),
                    initial_cwd: None,
                })
                .to_vec(),
        });
        let metadata = [("issue".into(), 0.into()), ("layout".into(), true.into())].into();
        let (tiled, floats, terminals) = if floating {
            (
                TiledPaneLayout::default(),
                vec![FloatingPaneLayout {
                    run: Some(Run::Plugin(run.clone())),
                    metadata,
                    pane_tabs: tabs,
                    ..Default::default()
                }],
                vec![(TerminalId::new(4), None)],
            )
        } else {
            (
                TiledPaneLayout {
                    run: Some(Run::Plugin(run.clone())),
                    metadata,
                    pane_tabs: tabs,
                    ..Default::default()
                },
                vec![],
                vec![],
            )
        };
        let pane = PaneId::Plugin(PLUGIN_2);
        screen
            .apply_layout(
                tiled,
                floats,
                terminals,
                vec![],
                [(run, vec![PLUGIN_2])].into(),
                tab,
                false,
                client,
                None,
            )
            .unwrap();
        let published = updates
            .try_iter()
            .find_map(|(instruction, _)| {
                let PluginInstruction::Update(events) = instruction else {
                    return None;
                };
                events.into_iter().find_map(|(_, _, event)| {
                    let Event::PaneUpdate(manifest) = event else {
                        return None;
                    };
                    manifest
                        .panes
                        .into_values()
                        .flatten()
                        .find(|info| info.id == pane)
                })
            })
            .expect("first snapshot of the restored pane");
        assert!(published.pane_tabs.is_none());
        assert_eq!(published.metadata["issue"], 2);
        assert_eq!(published.metadata["layout"], true);
        screen
            .update_pane_metadata(pane, "issue".into(), Some(3.into()))
            .unwrap();
        screen.go_to_tab(TabNumber::new(2), client).unwrap();
        screen.render_to_clients().unwrap();
        let info = screen.get_pane_info(pane).unwrap();
        assert_eq!(info.metadata["issue"], 3);
        let strip = info.pane_tabs.unwrap();
        assert_eq!(strip.tabs[0].descriptor.metadata["issue"], 1);
        assert!(strip.tabs[1].descriptor.metadata.is_empty());
    }
}

#[test]
fn tab_bar_ribbon_keeps_its_measured_edges_through_pending_output() {
    let mut screen = create_fixed_size_screen();
    let client = ClientId::new(1);
    let id = TabId::new(0);
    new_tab(&mut screen, 1, id);
    let mut asset = PluginRenderAsset::new(
        PLUGIN_2,
        client,
        b"|\x1bPyribbon;x66,65,83,69\x1b\\|".to_vec(),
    );
    asset.ribbon_arrows = Some(true);
    let pending = screen.handle_plugin_render_assets(vec![asset]).unwrap();
    assert_eq!(pending.len(), 1);
    let plugin = PaneId::Plugin(PLUGIN_2);
    add_pane_to_tab(&mut screen, id, plugin, false);
    screen
        .core
        .tabs
        .get_mut(&id)
        .unwrap()
        .update_arrow_fonts(false);
    super::super::replay_pending_plugin_events(
        &mut screen,
        vec![ScreenInstruction::PluginBytes(pending)],
    )
    .unwrap();
    let pane = screen.core.tabs[&id].get_pane_with_id(plugin).unwrap();
    let frame = pane
        .pane_contents(Some(client), false, None)
        .viewport
        .concat();
    assert!(frame.contains("| BASE |"), "{frame:?}");
}
