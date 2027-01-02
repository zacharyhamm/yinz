use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use crate::tab::ExtractedPanePlacement;
use yinz_panes::layout_applier::LayoutPane;
use yinz_test_support::Watched;
use yinz_types::internal_ids::TabId;

#[test]
fn moving_a_plugin_in_place_replaces_and_restores_the_active_pane() {
    for (replace_floating, overlay, empty_destination) in [
        (false, None, false),
        (true, None, false),
        (false, None, true),
        (false, Some(OverlayPlacement::dismissible(None)), false),
        (true, Some(OverlayPlacement::dismissible(None)), false),
        (false, Some(OverlayPlacement::modal(None)), false),
        (true, Some(OverlayPlacement::modal(None)), false),
        (false, Some(OverlayPlacement::dismissible(None)), true),
        (false, Some(OverlayPlacement::modal(None)), true),
    ] {
        let client_id = ClientId::new(1);
        let plugin_id = PaneId::Plugin(crate::PluginId::new(7));
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 20 });
        let (plugin_sender, _plugin_receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_sender));
        new_tab(&mut screen, 1, TabId::new(0));
        new_tab(&mut screen, 2, TabId::new(1));
        let run_plugin = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            "file:/path/to/fake/plugin",
            &None,
            None,
            None,
        )
        .unwrap();
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .new_pane(
                plugin_id,
                None,
                Some(Run::Plugin(run_plugin.clone())),
                false,
                true,
                NewPanePlacement::Tiled {
                    direction: None,
                    borderless: None,
                },
                Some(client_id),
                None,
            )
            .unwrap();
        let destination = screen.get_active_tab_mut(client_id).unwrap();
        if replace_floating {
            destination
                .new_pane(
                    PaneId::Terminal(TerminalId::new(3)),
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Floating(None),
                    Some(client_id),
                    None,
                )
                .unwrap();
        }
        if empty_destination {
            destination.close_pane(PaneId::Terminal(TerminalId::new(2)), false, None);
        }
        if empty_destination && overlay.is_none() {
            assert!(screen
                .focus_plugin_pane(&run_plugin, false, true, true, client_id, &mut None)
                .is_err());
            let source = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
            assert!(source.has_non_suppressed_pane_with_pid(&plugin_id));
            let plugin = source.extract_pane(plugin_id, true).unwrap();
            let destination = screen.get_active_tab_mut(client_id).unwrap();
            assert!(!destination.has_pane_with_pid(&plugin_id));
            destination.park_pane(plugin);
            assert!(destination
                .focus_pane_with_id(plugin_id, false, true, client_id)
                .is_err());
            assert!(destination.has_pane_with_pid(&plugin_id));
            assert!(!destination.has_non_suppressed_pane_with_pid(&plugin_id));
            destination
                .focus_pane_with_id(plugin_id, true, false, client_id)
                .unwrap();
            assert_eq!(destination.get_active_pane_id(client_id), Some(plugin_id));
            continue;
        }
        if let Some(placement) = overlay {
            destination
                .new_pane(
                    PaneId::Terminal(TerminalId::new(4)),
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Overlay(placement),
                    Some(client_id),
                    None,
                )
                .unwrap();
            assert_eq!(
                destination.get_active_pane_id(client_id),
                Some(PaneId::Terminal(TerminalId::new(4)))
            );
        }
        let replaced_id = destination.get_active_pane_id(client_id).unwrap();
        let replaced_geom = destination
            .get_pane_with_id(replaced_id)
            .unwrap()
            .current_geom();
        let replaced_overlay = destination.overlay_placement_for(replaced_id);
        let underlying_panes: Vec<_> = destination
            .get_all_pane_ids()
            .into_iter()
            .filter(|id| *id != replaced_id)
            .map(|id| (id, destination.get_pane_with_id(id).unwrap().current_geom()))
            .collect();

        assert!(screen
            .focus_plugin_pane(&run_plugin, false, true, true, client_id, &mut None)
            .unwrap());
        assert!(!screen.core.tabs[&TabId::new(0)].has_pane_with_pid(&plugin_id));
        let destination = screen.get_active_tab_mut(client_id).unwrap();
        assert_eq!(destination.get_active_pane_id(client_id), Some(plugin_id));
        assert_eq!(destination.are_floating_panes_visible(), replace_floating);
        assert_eq!(
            destination
                .get_pane_with_id(plugin_id)
                .unwrap()
                .current_geom(),
            replaced_geom
        );
        assert!(destination.has_pane_with_pid(&replaced_id));
        assert!(!destination.has_non_suppressed_pane_with_pid(&replaced_id));
        assert_eq!(
            destination.overlay_placement_for(plugin_id),
            replaced_overlay
        );
        for (id, geom) in &underlying_panes {
            assert!(destination.has_non_suppressed_pane_with_pid(id));
            assert_eq!(
                destination.get_pane_with_id(*id).unwrap().current_geom(),
                *geom
            );
        }

        destination.close_pane(plugin_id, false, None);
        assert_eq!(destination.get_active_pane_id(client_id), Some(replaced_id));
        assert!(destination.has_non_suppressed_pane_with_pid(&replaced_id));
        assert!(!destination.has_pane_with_pid(&plugin_id));
        assert_eq!(
            destination.overlay_placement_for(replaced_id),
            replaced_overlay
        );
        assert_eq!(
            destination
                .get_pane_with_id(replaced_id)
                .unwrap()
                .current_geom(),
            replaced_geom
        );
        assert_eq!(destination.are_floating_panes_visible(), replace_floating);
    }
}

#[test]
fn hiding_an_already_covered_pane_keeps_its_replacement_link() {
    let client = ClientId::new(1);
    let original = PaneId::Terminal(TerminalId::new(1));
    let replacement = PaneId::Terminal(TerminalId::new(2));
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    let tab = screen.get_active_tab_mut(client).unwrap();
    tab.new_pane(
        replacement,
        None,
        None,
        false,
        true,
        NewPanePlacement::InPlace {
            pane_id_to_replace: Some(original),
            close_replaced_pane: false,
            borderless: None,
        },
        Some(client),
        None,
    )
    .unwrap();
    assert_eq!(tab.get_active_pane_id(client), Some(replacement));
    assert!(tab.has_pane_with_pid(&original));
    assert!(!tab.has_non_suppressed_pane_with_pid(&original));

    // Delayed hide requests must not turn a pane with a replacement into a
    // parked pane. Closing the replacement still owes the original its slot.
    let mut state = EventLoopState::default();
    for _ in 0..2 {
        assert!(process_instruction(
            &mut screen,
            &mut state,
            ScreenInstruction::SuppressPane(original, client),
        )
        .unwrap()
        .is_continue());
    }
    let tab = screen.get_active_tab_mut(client).unwrap();
    tab.close_pane(replacement, false, None);
    assert_eq!(tab.get_active_pane_id(client), Some(original));
    assert!(tab.has_non_suppressed_pane_with_pid(&original));
}

#[test]
pub fn screen_can_suppress_pane() {
    let size = Size { cols: 80, rows: 20 };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );
    let _ = mock_screen.to_screen.send(ScreenInstruction::SuppressPane(
        PaneId::Terminal(crate::TerminalId::new(1)),
        crate::ClientId::new(1),
    ));
    std::thread::sleep(std::time::Duration::from_millis(100));
    mock_screen.teardown(vec![server_thread, screen_thread]);

    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

// Each test waits for the initial layout, then for each of the three tab views before
// advancing. This keeps the four snapshot renders from coalescing.
fn check_breakout_tabs(
    screen: &MockScreen,
    events: &Watched<Vec<ServerInstruction>>,
    size: Size,
    moved: &str,
    stayed: &str,
) {
    let new_tab = |frame: &str| frame.contains(moved) && !frame.contains(stayed);
    wait_for_settled_render(events, size, "broken panes in the new tab", new_tab);
    let checkpoint = events.lock().len();
    screen
        .to_screen
        .send(ScreenInstruction::MoveFocusLeftOrPreviousTab(
            screen.main_client_id,
            None,
        ))
        .unwrap();
    wait_for_render_after(
        events,
        size,
        checkpoint,
        "original tab after breaking",
        |_, frame| frame.contains(stayed) && !frame.contains(moved),
    );
    let checkpoint = events.lock().len();
    screen
        .to_screen
        .send(ScreenInstruction::MoveFocusRightOrNextTab(
            screen.main_client_id,
            None,
        ))
        .unwrap();
    wait_for_render_after(
        events,
        size,
        checkpoint,
        "return to the new tab",
        |_, frame| new_tab(frame),
    );
}

#[test]
pub fn screen_can_break_pane_to_a_new_tab() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("pane_to_break_free".to_owned()),
        ..Default::default()
    };
    let pane_to_stay = TiledPaneLayout {
        name: Some("pane_to_stay".to_owned()),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free, pane_to_stay],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    wait_for_settled_render(
        &received_server_instructions,
        size,
        "all panes before breaking",
        |frame| frame.contains("pane_to_break_free") && frame.contains("pane_to_stay"),
    );
    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));
    // we send ApplyLayout, because in prod this is eventually received after the message traverses
    // through the plugin and pty threads (to open extra stuff we need in the layout, eg. the
    // default plugins)
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: Default::default(),
                new_floating_pane_pids: vec![], // floating panes ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    check_breakout_tabs(
        &mock_screen,
        &received_server_instructions,
        size,
        "pane_to_break_free",
        "pane_to_stay",
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);

    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

#[test]
fn screen_can_break_last_selectable_pane_to_a_new_tab() {
    for break_count in [1, 2] {
        let size = Size { cols: 80, rows: 20 };
        let client_id = ClientId::new(1);
        let mut mock_screen = MockScreen::new(size);
        let screen_thread = mock_screen.run(Some(TiledPaneLayout::default()), vec![]);
        let received_server_instructions = Watched::new(vec![]);
        let server_receiver = mock_screen.server_receiver.take().unwrap();
        let server_thread = log_actions_in_thread!(
            received_server_instructions,
            ServerInstruction::KillSession,
            server_receiver
        );
        let received_plugin_instructions = Watched::new(vec![]);
        let plugin_receiver = mock_screen.plugin_receiver.take().unwrap();
        let plugin_thread = log_actions_in_thread!(
            received_plugin_instructions,
            PluginInstruction::Exit,
            plugin_receiver
        );

        for _ in 0..break_count {
            mock_screen
                .to_screen
                .send(ScreenInstruction::BreakPane(None, client_id, None))
                .unwrap();
        }
        let layout = received_plugin_instructions.wait_until(
            "the broken pane's destination layout",
            yinz_test_support::default_timeout(),
            |instructions| {
                instructions
                    .iter()
                    .find_map(|instruction| match instruction {
                        PluginInstruction::NewTab(_, _, Some(layout), _, tab_id, ..)
                            if *tab_id == TabId::new(1) =>
                        {
                            Some(layout.clone())
                        },
                        _ => None,
                    })
            },
        );
        // This FIFO query must succeed after every breakout, before the layout is ready.
        let (tx, rx) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetTabInfo {
                tab_id: TabId::new(1),
                response_channel: tx,
            })
            .unwrap();
        assert!(rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .is_some());
        mock_screen
            .to_screen
            .send(ScreenInstruction::ApplyLayout(Box::new(
                ApplyLayoutRequest {
                    layout,
                    floating_panes_layout: vec![],
                    new_pane_pids: vec![], // The existing pane supplies the layout's terminal.
                    new_floating_pane_pids: vec![],
                    adopted_terminals: vec![],
                    new_plugin_ids: HashMap::new(),
                    tab_id: TabId::new(1),
                    should_change_focus_to_new_tab: true,
                    client_id,
                    completion_tx: None,
                    blocking_terminal: None,
                },
            )))
            .unwrap();
        // Queries follow ApplyLayout and settlement on the same FIFO.
        let (tx, rx) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetFocusedPaneInfo {
                client_id,
                response_channel: tx,
            })
            .unwrap();
        assert_eq!(
            rx.recv_timeout(yinz_test_support::default_timeout())
                .unwrap(),
            yinz_types::data::GetFocusedPaneInfoResponse::Ok {
                tab_id: TabId::new(1),
                pane_id: PaneId::Terminal(TerminalId::new(0)),
            }
        );
        let (tx, rx) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetTabInfo {
                tab_id: TabId::new(0),
                response_channel: tx,
            })
            .unwrap();
        assert!(rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .is_none());

        mock_screen.teardown(vec![server_thread, plugin_thread, screen_thread]);
        assert_eq!(
            received_plugin_instructions
                .lock()
                .iter()
                .filter_map(|instruction| match instruction {
                    PluginInstruction::NewTab(_, _, _, _, tab_id, ..)
                        if *tab_id != TabId::new(0) =>
                    {
                        Some(*tab_id)
                    },
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![TabId::new(1)],
            "only one breakout destination is requested"
        );
        assert!(!received_server_instructions
            .lock()
            .iter()
            .any(|instruction| { matches!(instruction, ServerInstruction::Render(None)) }));
        assert!(!mock_screen
            .pty_receiver
            .as_ref()
            .unwrap()
            .try_iter()
            .any(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(_, _) => true,
                PtyInstruction::CloseTab(ids) => !ids.is_empty(),
                _ => false,
            }));
    }
}

#[test]
fn breaking_last_selectable_pane_preserves_work_while_its_layout_loads() {
    for (another_tab, hidden_work) in [(false, false), (true, false), (false, true), (true, true)] {
        let client_id = ClientId::new(1);
        let source = TabId::new(1);
        let moved = PaneId::Terminal(TerminalId::new(1));
        let hidden = PaneId::Terminal(TerminalId::new(2));
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 20 });
        let server_receiver = screen_wired_to_server(&mut screen);
        let (pty_tx, pty_rx) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let (screen_tx, screen_rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(screen_tx));
        let (plugin_tx, plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        if another_tab {
            new_tab(&mut screen, 3, TabId::new(0));
        }
        new_tab(&mut screen, 1, source);
        screen.set_quit_notice(crate::PluginId::new(7), None, true);
        if hidden_work {
            add_pane_to_tab(&mut screen, source, hidden, false);
            screen
                .core
                .tabs
                .get_mut(&source)
                .unwrap()
                .suppress_pane(hidden, None);
        }
        let respawn = (RunCommand::default(), true);
        screen
            .core
            .tabs
            .get_mut(&source)
            .unwrap()
            .restore_pending_respawn(moved, respawn.clone());
        let destination = screen.get_new_tab_id();

        screen
            .break_pane(None, screen.core.default_layout.clone(), client_id, None)
            .unwrap();
        assert!(screen.core.tabs[&destination].is_pending());
        assert!(screen.core.tabs[&destination].has_pane_with_pid(&moved));
        assert!(!screen.core.tabs[&source].has_pane_with_pid(&moved));
        screen.settle_tabs().unwrap();
        assert!(screen.core.tabs[&destination].is_pending());
        if !another_tab {
            assert!(
                screen.core.tabs.contains_key(&source),
                "wait for a usable destination"
            );
            assert_eq!(screen.core.active_tab_ids[&client_id], source);
            assert_eq!(screen.active_pane_id(client_id), None);
            let tab_count = screen.core.tabs.len();
            for direction in [Direction::Right, Direction::Left] {
                screen.break_pane_to_new_tab(direction, client_id).unwrap();
                assert_eq!(screen.core.active_tab_ids[&client_id], source);
                assert_eq!(screen.active_pane_id(client_id), None);
                assert_eq!(screen.core.tabs.len(), tab_count);
                assert!(screen.core.tabs[&destination].is_pending());
                assert!(screen.core.tabs[&destination].has_pane_with_pid(&moved));
            }
        }
        assert!(!screen.core.replacement_pending);
        assert!(screen.core.replacement_tab.is_none());
        let requests: Vec<_> = plugin_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::NewTab(_, _, Some(layout), _, tab_id, ..) => {
                    Some((tab_id, layout))
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            requests.len(),
            1,
            "only the requested breakout tab is spawned"
        );
        let (tab_id, layout) = requests.into_iter().next().unwrap();
        assert_eq!(tab_id, destination);
        assert_eq!(layout.run_instructions_to_ignore.len(), 1);
        screen
            .apply_layout(
                layout,
                vec![],
                vec![],
                vec![],
                HashMap::new(),
                destination,
                true,
                client_id,
                None,
            )
            .unwrap();
        screen.settle_tabs().unwrap();

        assert_eq!(screen.core.active_tab_ids[&client_id], destination);
        assert_eq!(screen.active_pane_id(client_id), Some(moved));
        assert_eq!(screen.core.tabs.contains_key(&source), hidden_work);
        assert_eq!(screen.core.tabs.contains_key(&TabId::new(0)), another_tab);
        assert_eq!(
            screen.core.tabs.len(),
            1 + usize::from(another_tab) + usize::from(hidden_work)
        );
        assert_eq!(
            screen
                .core
                .tabs
                .get_mut(&destination)
                .unwrap()
                .take_pending_respawn(moved),
            Some(respawn)
        );
        if hidden_work {
            assert!(screen.core.tabs[&source].has_pane_with_pid(&hidden));
        }
        assert!(!server_receiver
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, ServerInstruction::Render(None))));
        assert!(!screen_rx
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, ScreenInstruction::LaunchPlugin(..))));
        for (instruction, _) in pty_rx.try_iter() {
            match instruction {
                PtyInstruction::ClosePane(id, _) => assert!(id != moved && id != hidden),
                PtyInstruction::CloseTab(ids) => {
                    assert!(!ids.contains(&moved) && !ids.contains(&hidden))
                },
                _ => {},
            }
        }
    }
}

#[test]
pub fn screen_can_break_floating_pane_to_a_new_tab() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("tiled_pane".to_owned()),
        ..Default::default()
    };
    let floating_pane = FloatingPaneLayout {
        name: Some("floating_pane_to_eject".to_owned()),
        ..Default::default()
    };
    let mut floating_panes_layout = vec![floating_pane];
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), floating_panes_layout.clone());
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    let initial = wait_for_settled_render(
        &received_server_instructions,
        size,
        "both panes before breaking",
        |frame| frame.contains("floating_pane_to_eject") && frame.contains("tiled_pane"),
    );
    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));
    // we send ApplyLayout, because in prod this is eventually received after the message traverses
    // through the plugin and pty threads (to open extra stuff we need in the layout, eg. the
    // default plugins)
    floating_panes_layout.get_mut(0).unwrap().already_running = true;
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout,
                new_pane_pids: vec![],          // tiled pane ids
                new_floating_pane_pids: vec![], // floating pane ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    let moved = wait_for_settled_render(
        &received_server_instructions,
        size,
        "floating pane alone in the new tab",
        |frame| frame.contains("floating_pane_to_eject") && !frame.contains("tiled_pane"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // move back to make sure the other pane is in the previous tab
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusLeftOrPreviousTab(
            crate::ClientId::new(1),
            None,
        ));
    let stayed = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "tiled pane alone in the original tab",
        |_, frame| frame.contains("tiled_pane") && !frame.contains("floating_pane_to_eject"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // Return to the new tab and verify the floating pane is still there.
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusRightOrNextTab(
            crate::ClientId::new(1),
            None,
        ));
    let returned = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "floating pane on return to the new tab",
        |_, frame| frame == moved,
    );

    mock_screen.teardown(vec![server_thread, screen_thread]);

    assert_snapshot!(initial);
    assert_snapshot!(moved);
    assert_snapshot!(stayed);
    assert_snapshot!(returned);
}

#[test]
fn a_pending_tab_can_use_panes_detached_from_a_stack_before_layout_arrives() {
    let size = Size {
        cols: 100,
        rows: 24,
    };
    let (mut screen, _capture) = create_new_screen_with_theme_capture(size);
    let client = ClientId::new(1);
    let source = TabId::new(0);
    let pane = |n| PaneId::Terminal(TerminalId::new(n));
    new_tab(&mut screen, 1, source);
    let tab = screen.core.tabs.get_mut(&source).unwrap();
    let moved = [pane(2), pane(3)];
    for id in moved {
        tab.new_pane(
            id,
            None,
            None,
            false,
            true,
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(pane(1)),
                borderless: None,
            },
            Some(client),
            None,
        )
        .unwrap();
    }
    // There can be a long wait for the plugin and PTY threads to finish the new layout.
    // Its temporary grid must already own both panes and be able to size their content.
    let destination = screen
        .break_multiple_panes_to_new_tab(moved.to_vec(), None, true, None, client)
        .unwrap();
    assert!(screen.core.tabs[&source].has_pane_with_pid(&pane(1)));
    let tab = &screen.core.tabs[&destination];
    assert!(tab.is_pending());
    for id in moved {
        assert!(!screen.core.tabs[&source].has_pane_with_pid(&id));
        assert!(tab.has_non_suppressed_pane_with_pid(&id));
        let geom = tab.get_pane_with_id(id).unwrap().current_geom();
        assert!(!geom.is_stacked(), "{geom:?}");
        assert!(
            geom.rows.as_usize() > 1 && geom.cols.as_usize() > 1,
            "{geom:?}"
        );
    }
}

#[test]
pub fn screen_can_break_multiple_stacked_panes_to_a_new_tab() {
    let size = Size { cols: 80, rows: 20 };
    let stacked_parent = TiledPaneLayout {
        children_are_stacked: true,
        children: vec![
            TiledPaneLayout {
                name: Some("pane_to_stay".to_owned()),
                ..Default::default()
            },
            TiledPaneLayout {
                name: Some("pane_to_break_1".to_owned()),
                ..Default::default()
            },
            TiledPaneLayout {
                name: Some("pane_to_break_2".to_owned()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children: vec![stacked_parent],
        ..Default::default()
    };

    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);

    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    wait_for_settled_render(
        &received_server_instructions,
        size,
        "all panes before breaking",
        |frame| {
            frame.contains("pane_to_break_1")
                && frame.contains("pane_to_stay")
                && frame.contains("pane_to_break_2")
        },
    );
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::BreakPanesToNewTab {
            pane_ids: vec![
                PaneId::Terminal(crate::TerminalId::new(1)),
                PaneId::Terminal(crate::TerminalId::new(2)),
            ],
            default_shell: None,
            should_change_focus_to_new_tab: true,
            new_tab_name: None,
            client_id: crate::ClientId::new(1),
            completion_tx: None,
        });
    // we send ApplyLayout, because in prod this is eventually received after the message traverses
    // through the plugin and pty threads (to open extra stuff we need in the layout, eg. the
    // default plugins)
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: Default::default(),
                new_floating_pane_pids: vec![],
                adopted_terminals: vec![],
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    check_breakout_tabs(
        &mock_screen,
        &received_server_instructions,
        size,
        "pane_to_break_1",
        "pane_to_stay",
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);

    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in &snapshots {
        eprintln!("{}", snapshot);
    }
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

#[test]
pub fn screen_can_break_plugin_pane_to_a_new_tab() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("plugin_pane_to_break_free".to_owned()),
        run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
            _allow_exec_host_cmd: false,
            location: RunPluginLocation::File(PathBuf::from("/path/to/fake/plugin")),
            configuration: Default::default(),
            ..Default::default()
        }))),
        ..Default::default()
    };
    let pane_to_stay = TiledPaneLayout {
        name: Some("pane_to_stay".to_owned()),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free, pane_to_stay],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    let initial = wait_for_settled_render(
        &received_server_instructions,
        size,
        "both panes before breaking",
        |frame| frame.contains("plugin_pane_to_break_free") && frame.contains("pane_to_stay"),
    );
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::FocusPaneWithId(
            PaneId::Plugin(crate::PluginId::new(1)),
            false,
            false,
            crate::ClientId::new(1),
            None,
        ));
    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));
    // we send ApplyLayout, because in prod this is eventually received after the message traverses
    // through the plugin and pty threads (to open extra stuff we need in the layout, eg. the
    // default plugins)
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: Default::default(),
                new_floating_pane_pids: vec![], // floating panes ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    let _ = mock_screen.to_screen.send(ScreenInstruction::GoToTab {
        tab: TabTarget::Number(yinz_types::internal_ids::TabNumber::new(2)),
        client: Some(crate::ClientId::new(1)),
        completion: None,
    });
    let moved = wait_for_settled_render(
        &received_server_instructions,
        size,
        "plugin alone in its new tab",
        |frame| frame.contains("plugin_pane_to_break_free") && !frame.contains("pane_to_stay"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // move back to make sure the other pane is in the previous tab
    let _ = mock_screen.to_screen.send(ScreenInstruction::GoToTab {
        tab: TabTarget::Number(yinz_types::internal_ids::TabNumber::new(1)),
        client: Some(crate::ClientId::new(1)),
        completion: None,
    });
    let stayed = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "original pane in its old tab",
        |_, frame| frame.contains("pane_to_stay") && !frame.contains("plugin_pane_to_break_free"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // move forward to make sure the broken pane is in the previous tab
    let _ = mock_screen.to_screen.send(ScreenInstruction::GoToTab {
        tab: TabTarget::Number(yinz_types::internal_ids::TabNumber::new(2)),
        client: Some(crate::ClientId::new(1)),
        completion: None,
    });

    let returned = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "return to the plugin tab",
        |_, frame| frame.contains("plugin_pane_to_break_free") && !frame.contains("pane_to_stay"),
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);

    assert_snapshot!("screen_can_break_plugin_pane_to_a_new_tab", initial);
    assert_snapshot!("screen_can_break_plugin_pane_to_a_new_tab-3", moved);
    assert_snapshot!("screen_can_break_plugin_pane_to_a_new_tab-2", stayed);
    assert_eq!(returned, moved);
}

#[test]
pub fn screen_can_break_floating_plugin_pane_to_a_new_tab() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("tiled_pane".to_owned()),
        ..Default::default()
    };
    let floating_pane = FloatingPaneLayout {
        name: Some("floating_plugin_pane_to_eject".to_owned()),
        run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
            _allow_exec_host_cmd: false,
            location: RunPluginLocation::File(PathBuf::from("/path/to/fake/plugin")),
            configuration: Default::default(),
            ..Default::default()
        }))),
        ..Default::default()
    };
    let mut floating_panes_layout = vec![floating_pane];
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), floating_panes_layout.clone());
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    let initial = wait_for_settled_render(
        &received_server_instructions,
        size,
        "both panes before breaking",
        |frame| frame.contains("floating_plugin_pane_to_eject") && frame.contains("tiled_pane"),
    );
    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));
    // we send ApplyLayout, because in prod this is eventually received after the message traverses
    // through the plugin and pty threads (to open extra stuff we need in the layout, eg. the
    // default plugins)
    floating_panes_layout.get_mut(0).unwrap().already_running = true;
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout,
                new_pane_pids: vec![],          // tiled pane ids
                new_floating_pane_pids: vec![], // floating pane ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    let moved = wait_for_settled_render(
        &received_server_instructions,
        size,
        "plugin alone in its new tab",
        |frame| frame.contains("floating_plugin_pane_to_eject") && !frame.contains("tiled_pane"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // move back to make sure the other pane is in the previous tab
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusLeftOrPreviousTab(
            crate::ClientId::new(1),
            None,
        ));
    let stayed = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "original pane in its old tab",
        |_, frame| frame.contains("tiled_pane") && !frame.contains("floating_plugin_pane_to_eject"),
    );
    let checkpoint = received_server_instructions.lock().len();
    // move forward to make sure the broken pane is in the previous tab
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusRightOrNextTab(
            crate::ClientId::new(1),
            None,
        ));

    let returned = wait_for_render_after(
        &received_server_instructions,
        size,
        checkpoint,
        "return to the plugin tab",
        |_, frame| frame.contains("floating_plugin_pane_to_eject") && !frame.contains("tiled_pane"),
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);

    assert_snapshot!(
        "screen_can_break_floating_plugin_pane_to_a_new_tab",
        initial
    );
    assert_snapshot!(
        "screen_can_break_floating_plugin_pane_to_a_new_tab-3",
        moved
    );
    assert_snapshot!(
        "screen_can_break_floating_plugin_pane_to_a_new_tab-5",
        stayed
    );
    assert_eq!(returned, moved);
}

#[test]
pub fn screen_can_move_pane_to_a_new_tab_right() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("pane_to_break_free".to_owned()),
        ..Default::default()
    };
    let pane_to_stay = TiledPaneLayout {
        name: Some("pane_to_stay".to_owned()),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free, pane_to_stay],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));

    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: Default::default(),
                new_pane_pids: vec![],          // tiled pane ids
                new_floating_pane_pids: vec![], // floating pane ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusLeftOrPreviousTab(
            crate::ClientId::new(1),
            None,
        ));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::BreakPaneRight(
            crate::ClientId::new(1),
            None,
        ));
    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![server_thread, screen_thread]);

    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

#[test]
pub fn screen_can_move_pane_to_a_new_tab_left() {
    let size = Size { cols: 80, rows: 20 };
    let pane_to_break_free = TiledPaneLayout {
        name: Some("pane_to_break_free".to_owned()),
        ..Default::default()
    };
    let pane_to_stay = TiledPaneLayout {
        name: Some("pane_to_stay".to_owned()),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![pane_to_break_free, pane_to_stay],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPane(
        Default::default(),
        crate::ClientId::new(1),
        None,
    ));
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: Default::default(),
                new_pane_pids: vec![],          // tiled pane ids
                new_floating_pane_pids: vec![], // floating pane ids
                adopted_terminals: vec![],      // adopted agents
                new_plugin_ids: Default::default(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: true,
                client_id: crate::ClientId::new(1),
                completion_tx: None,
                blocking_terminal: None,
            },
        )));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::MoveFocusLeftOrPreviousTab(
            crate::ClientId::new(1),
            None,
        ));
    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = mock_screen.to_screen.send(ScreenInstruction::BreakPaneLeft(
        crate::ClientId::new(1),
        None,
    ));
    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![server_thread, screen_thread]);

    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

#[test]
pub fn send_cli_stack_panes_action() {
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(10); // fake client id should not appear in the screen's state
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(size);
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(Some(initial_layout), vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );
    let stack_panes_action = CliAction::StackPanes {
        pane_ids: vec!["1".to_owned(), "2".to_owned(), "3".to_owned()],
    };
    send_cli_action_to_server(&session_metadata, stack_panes_action, client_id);
    let snapshot = wait_for_settled_render(
        &received_server_instructions,
        size,
        "stacked panes to render",
        |frame| {
            frame
                .lines()
                .nth(1)
                .is_some_and(|line| line.contains("Pane #3"))
                && frame
                    .lines()
                    .nth(2)
                    .is_some_and(|line| line.contains("Pane #4"))
        },
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);
    assert_snapshot!(snapshot.to_string());
}

#[test]
pub fn send_cli_change_floating_pane_coordinates_action() {
    let size = Size { cols: 80, rows: 10 };
    let client_id = ClientId::new(10); // fake client id should not appear in the screen's state
    let initial_tiled_layout = TiledPaneLayout::default();
    let initial_floating_panes = vec![FloatingPaneLayout::default()];
    let mut mock_screen = MockScreen::new(size);
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(Some(initial_tiled_layout), initial_floating_panes);

    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );
    wait_for_settled_render(
        &received_server_instructions,
        size,
        "the floating pane at its initial place",
        |frame| {
            frame
                .lines()
                .nth(3)
                .is_some_and(|line| line.contains("Pane #2"))
        },
    );
    let change_floating_pane_coordinates_action = CliAction::ChangeFloatingPaneCoordinates {
        pane_id: "0".to_owned(),
        x: Some("0".to_owned()),
        y: Some("0".to_owned()),
        width: Some("10".to_owned()),
        height: Some("10".to_owned()),
        pinned: None,
        borderless: Some(false),
    };
    send_cli_action_to_server(
        &session_metadata,
        change_floating_pane_coordinates_action,
        client_id,
    );
    wait_for_settled_render(
        &received_server_instructions,
        size,
        "the floating pane at its new place",
        |frame| {
            frame
                .lines()
                .next()
                .is_some_and(|line| line.contains("┌ [...]2 ┐"))
        },
    );
    mock_screen.teardown(vec![server_thread, screen_thread]);
    let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
        received_server_instructions.lock().iter(),
        size,
    );
    // The count is fixed: applying the layout and moving the pane are one instruction each, the
    // action is sent only once the layout is on screen, and a pass that finds nothing changed
    // sends no frame.
    let snapshot_count = snapshots.len();
    for (_cursor_coordinates, snapshot) in snapshots {
        assert_snapshot!(snapshot.to_string());
    }
    assert_snapshot!(format!("{}", snapshot_count));
}

/// The user's action floats a tiled pane, and says so when it cannot; the plugin command, which
/// sends the same instruction without the permission, never floats one.
#[test]
fn only_the_routed_coordinates_action_floats_a_tiled_pane_and_refusals_are_reported() {
    let layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
        ..Default::default()
    };
    let mut mock_screen = MockScreen::new(Size {
        cols: 121,
        rows: 40,
    });
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(Some(layout), vec![]);
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    let coordinates = || {
        FloatingPaneCoordinates::new(
            Some("5".to_owned()),
            Some("4".to_owned()),
            Some("40".to_owned()),
            Some("10".to_owned()),
            None,
            None,
        )
        .unwrap()
    };
    let is_floating = |id| {
        let (response_channel, response) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetPaneInfo {
                pane_id: terminal(id),
                response_channel,
            })
            .unwrap();
        response
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .expect("the pane must still exist")
            .focus
            .is_floating
    };
    let route = |id| {
        route_action(
            Action::ChangeFloatingPaneCoordinates {
                pane_id: terminal(id),
                coordinates: coordinates(),
            },
            ClientId::new(1),
            None,
            None,
            session_metadata.senders.clone(),
            None,
            None,
            None,
            false,
            ActionCaller::Interactive,
        )
        .unwrap()
        .1
        .expect("the action must be answered")
    };

    let answers = super::paneless_plugins::Answers::new();
    mock_screen
        .to_screen
        .send(ScreenInstruction::ChangeFloatingPanesCoordinates(
            vec![(terminal(1), coordinates())],
            false,
            answers.completion("without permission"),
        ))
        .unwrap();
    let refused = &answers.wait_for(1)[0].1;
    assert_eq!(refused.exit_status, Some(1), "{refused:?}");
    assert!(!is_floating(1));

    let floated = route(1);
    assert_eq!(floated.exit_status, None, "{floated:?}");
    assert_eq!(floated.error_message, None, "{floated:?}");
    assert!(is_floating(1));

    let last = route(0);
    assert_eq!(last.exit_status, Some(1), "{last:?}");
    assert_eq!(
        last.error_message.as_deref(),
        Some("cannot float the last tiled pane")
    );
    assert!(!is_floating(0));

    let missing = route(99);
    assert_eq!(missing.exit_status, Some(1), "{missing:?}");
    assert!(missing.error_message.unwrap().contains("not found"));
    mock_screen.teardown(vec![screen_thread]);
}

#[test]
pub fn go_to_tab_by_id_verifies_screen_state() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);

    // Create multiple tabs with known IDs
    new_tab(&mut screen, 1, TabId::new(0)); // ID 0
    new_tab(&mut screen, 2, TabId::new(1)); // ID 1
    new_tab(&mut screen, 3, TabId::new(2)); // ID 2

    // Active tab should be the last one created (ID 2)
    assert_eq!(
        screen.get_active_tab(client_id).unwrap().id(),
        TabId::new(2)
    );

    // Switch to tab with ID 0
    if let Some(tab_position) = screen.get_tab_position_by_id(TabId::new(0)) {
        screen
            .switch_active_tab(tab_position, None, true, client_id)
            .expect("TEST");
    }

    // Verify active tab is now ID 0
    assert_eq!(
        screen.get_active_tab(client_id).unwrap().id(),
        TabId::new(0),
        "Active tab should be tab with ID 0"
    );

    // Switch to tab with ID 1
    if let Some(tab_position) = screen.get_tab_position_by_id(TabId::new(1)) {
        screen
            .switch_active_tab(tab_position, None, true, client_id)
            .expect("TEST");
    }

    // Verify active tab is now ID 1
    assert_eq!(
        screen.get_active_tab(client_id).unwrap().id(),
        TabId::new(1),
        "Active tab should be tab with ID 1"
    );
}

#[test]
pub fn send_cli_go_to_tab_by_id_action() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10);
    let mut mock_screen = MockScreen::new(size);
    let session_metadata = mock_screen.clone_session_metadata();

    // Create tabs
    mock_screen.new_tab(TiledPaneLayout::default());
    mock_screen.new_tab(TiledPaneLayout::default());

    let screen_thread = mock_screen.run(None, vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    std::thread::sleep(std::time::Duration::from_millis(100));

    // Send CLI action
    let cli_action = CliAction::GoToTabById { id: 1 };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);

    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![server_thread, screen_thread]);

    // Verify that CLI action caused screen updates (Render instructions sent)
    let render_count = received_server_instructions
        .lock()
        .iter()
        .filter(|instr| matches!(instr, ServerInstruction::Render(_)))
        .count();

    assert!(
        render_count > 0,
        "GoToTabById CLI action should trigger screen renders"
    );
}

#[test]
pub fn rename_tab_by_id_verifies_screen_state() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    // Create tabs with known IDs
    new_tab(&mut screen, 1, TabId::new(0)); // ID 0
    new_tab(&mut screen, 2, TabId::new(1)); // ID 1

    // Verify initial tab names
    assert_eq!(
        screen.get_tab_by_id(TabId::new(0)).unwrap().name(),
        "Tab #1"
    );
    assert_eq!(
        screen.get_tab_by_id(TabId::new(1)).unwrap().name(),
        "Tab #2"
    );

    // Rename tab with ID 1
    if let Some(tab) = screen.get_tab_by_id_mut(TabId::new(1)) {
        tab.set_name("CustomTabName".to_string());
    }

    // Verify the tab name changed
    assert_eq!(
        screen.get_tab_by_id(TabId::new(1)).unwrap().name(),
        "CustomTabName",
        "Tab with ID 1 should be renamed"
    );

    // Verify other tab name unchanged
    assert_eq!(
        screen.get_tab_by_id(TabId::new(0)).unwrap().name(),
        "Tab #1",
        "Tab with ID 0 should keep original name"
    );
}

#[test]
pub fn send_cli_rename_tab_by_id_action() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10);
    let mut mock_screen = MockScreen::new(size);
    let session_metadata = mock_screen.clone_session_metadata();

    mock_screen.new_tab(TiledPaneLayout::default());

    let screen_thread = mock_screen.run(None, vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    std::thread::sleep(std::time::Duration::from_millis(100));

    // Send CLI action
    let cli_action = CliAction::RenameTabById {
        id: 1,
        name: "TestName".to_string(),
    };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);

    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![server_thread, screen_thread]);

    // Verify that CLI action was processed (no panics means routing worked)
    // The action should complete successfully
    // no panic above means: RenameTabById CLI action completed without errors
}

#[test]
pub fn close_tab_by_id_verifies_screen_state() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    // Create multiple tabs with known IDs
    new_tab(&mut screen, 1, TabId::new(0)); // ID 0
    new_tab(&mut screen, 2, TabId::new(1)); // ID 1
    new_tab(&mut screen, 3, TabId::new(2)); // ID 2

    assert_eq!(screen.core.tabs.len(), 3, "Should have 3 tabs initially");

    // Verify all tabs exist
    assert!(
        screen.get_tab_by_id(TabId::new(0)).is_some(),
        "Tab with ID 0 should exist"
    );
    assert!(
        screen.get_tab_by_id(TabId::new(1)).is_some(),
        "Tab with ID 1 should exist"
    );
    assert!(
        screen.get_tab_by_id(TabId::new(2)).is_some(),
        "Tab with ID 2 should exist"
    );

    // Close tab with ID 1
    screen.close_tab_by_id(TabId::new(1)).expect("TEST");

    assert_eq!(
        screen.core.tabs.len(),
        2,
        "Should have 2 tabs after closing one"
    );

    // Verify tab with ID 1 no longer exists
    assert!(
        screen.get_tab_by_id(TabId::new(1)).is_none(),
        "Tab with ID 1 should not exist"
    );

    // Verify other tabs still exist
    assert!(
        screen.get_tab_by_id(TabId::new(0)).is_some(),
        "Tab with ID 0 should still exist"
    );
    assert!(
        screen.get_tab_by_id(TabId::new(2)).is_some(),
        "Tab with ID 2 should still exist"
    );
}

#[test]
pub fn send_cli_close_tab_by_id_action() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10);
    let mut mock_screen = MockScreen::new(size);
    let session_metadata = mock_screen.clone_session_metadata();

    mock_screen.new_tab(TiledPaneLayout::default());
    mock_screen.new_tab(TiledPaneLayout::default());

    let screen_thread = mock_screen.run(None, vec![]);
    let received_server_instructions = Watched::new(vec![]);
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    std::thread::sleep(std::time::Duration::from_millis(100));

    // Send CLI action
    let cli_action = CliAction::CloseTabById { id: 1 };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);

    std::thread::sleep(std::time::Duration::from_millis(100));

    mock_screen.teardown(vec![server_thread, screen_thread]);

    // Verify that CLI action was processed (no panics means routing worked)
    // The action should complete successfully
    // no panic above means: CloseTabById CLI action completed without errors
}

fn wait_for_in_place_request(received: &Watched<Vec<PtyInstruction>>) -> Option<PtyInstruction> {
    received.wait_until(
        "in-place terminal or plugin request",
        yinz_test_support::default_timeout(),
        |instructions| {
            instructions
                .iter()
                .find(|instruction| {
                    matches!(
                        instruction,
                        PtyInstruction::SpawnInPlaceTerminal(..)
                            | PtyInstruction::FillPluginCwd(..)
                    )
                })
                .map(PtyInstruction::snapshot_copy)
        },
    )
}

#[test]
pub fn send_cli_new_pane_in_place_with_close_replaced_pane() {
    // Verify that `--close-replaced-pane` propagates from CLI through to the
    // PtyInstruction::SpawnInPlaceTerminal instruction as `true`.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10); // fake client id should not appear in the screen's state
    let mut mock_screen = MockScreen::new(size);
    let pty_receiver = mock_screen.pty_receiver.take().unwrap();
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);
    let received_pty_instructions = Watched::new(vec![]);
    let pty_thread = log_actions_in_thread!(
        received_pty_instructions,
        PtyInstruction::Exit,
        pty_receiver
    );
    let cli_action = CliAction::NewPane {
        remote_host: None,

        direction: None,
        command: vec!["bash".into()],
        plugin: None,
        cwd: None,
        floating: false,
        in_place: true,
        close_replaced_pane: true,
        pane_id: None,
        name: None,
        close_on_exit: false,
        start_suspended: false,
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        x: None,
        y: None,
        width: None,
        height: None,
        pinned: None,
        overlay: None,
        modal: None,
        stacked: false,
        blocking: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        unblock_condition: None,
        near_current_pane: false,
        no_focus: false,
        borderless: None,
        tab_id: None,
    };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);
    let spawn_in_place_instruction = wait_for_in_place_request(&received_pty_instructions);
    mock_screen.teardown(vec![pty_thread, screen_thread]);

    assert_snapshot!(format!("{:#?}", spawn_in_place_instruction));
}

#[test]
pub fn send_cli_edit_in_place_with_close_replaced_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10); // fake client id should not appear in the screen's state
    let mut mock_screen = MockScreen::new(size);
    let pty_receiver = mock_screen.pty_receiver.take().unwrap();
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);
    let received_pty_instructions = Watched::new(vec![]);
    let pty_thread = log_actions_in_thread!(
        received_pty_instructions,
        PtyInstruction::Exit,
        pty_receiver
    );
    let cli_action = CliAction::Edit {
        file: PathBuf::from("/some/file.txt"),
        direction: None,
        line_number: None,
        floating: false,
        in_place: true,
        close_replaced_pane: true,
        cwd: None,
        x: None,
        y: None,
        width: None,
        height: None,
        pinned: None,
        overlay: None,
        modal: None,
        near_current_pane: false,
        no_focus: false,
        borderless: None,
        tab_id: None,
    };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);
    let spawn_in_place_instruction = wait_for_in_place_request(&received_pty_instructions);
    mock_screen.teardown(vec![pty_thread, screen_thread]);

    assert_snapshot!(format!("{:#?}", spawn_in_place_instruction));
}

#[test]
pub fn send_cli_launch_or_focus_plugin_in_place_with_close_replaced_pane() {
    // Verify that `--close-replaced-pane` propagates from the `launch-or-focus-plugin --in-place`
    // CLI action through to the PtyInstruction::FillPluginCwd instruction as `true`.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(10); // fake client id should not appear in the screen's state
    let mut mock_screen = MockScreen::new(size);
    let pty_receiver = mock_screen.pty_receiver.take().unwrap();
    let session_metadata = mock_screen.clone_session_metadata();
    let screen_thread = mock_screen.run(None, vec![]);
    let received_pty_instructions = Watched::new(vec![]);
    let pty_thread = log_actions_in_thread!(
        received_pty_instructions,
        PtyInstruction::Exit,
        pty_receiver
    );
    let cli_action = CliAction::LaunchOrFocusPlugin {
        floating: false,
        in_place: true,
        close_replaced_pane: true,
        move_to_focused_tab: false,
        url: "file:/path/to/fake/plugin".to_owned(),
        configuration: Default::default(),
        configuration_json: None,
        skip_plugin_cache: false,
        tab_id: None,
    };
    send_cli_action_to_server(&session_metadata, cli_action, client_id);
    let fill_plugin_cwd_instruction = wait_for_in_place_request(&received_pty_instructions);
    mock_screen.teardown(vec![pty_thread, screen_thread]);

    assert_snapshot!(format!("{:#?}", fill_plugin_cwd_instruction));
}

/// What a test moving panes between tabs watches: the pty thread, to see what gets closed, the
/// background jobs, to see what the user is told, and the plugin thread, kept open so sends to it
/// succeed.
struct MoveChannels {
    pty: Receiver<(PtyInstruction, ErrorContext)>,
    background_jobs: Receiver<(BackgroundJob, ErrorContext)>,
    _plugin: Receiver<(PluginInstruction, ErrorContext)>,
}

/// Two tabs, client 1 on the first.
fn screen_for_moving_a_pane_right() -> (Screen, MoveChannels) {
    let (mut screen, background_jobs) = screen_with_background_jobs(Size {
        cols: 121,
        rows: 20,
    });
    let (pty_tx, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    // before the tabs are made: each keeps its own copy of the senders
    let (plugin_tx, plugin) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .switch_active_tab(TabPosition::new(0), None, true, ClientId::new(1))
        .expect("TEST");
    let watched = MoveChannels {
        pty,
        background_jobs,
        _plugin: plugin,
    };
    (screen, watched)
}

/// Fill `tab_id` until it has no room for a pane arriving as `placement`.
pub(super) fn fill_tab(screen: &mut Screen, tab_id: TabId, placement: ExtractedPanePlacement) {
    let floating = !matches!(placement, ExtractedPanePlacement::Tiled);
    for next in 100..200 {
        if !screen
            .core
            .tabs
            .get_mut(&tab_id)
            .expect("TEST")
            .has_room_for_extracted_pane(
                &placement,
                &LayoutPane::new_pane(PaneId::Terminal(TerminalId::new(next)), None),
                false,
            )
        {
            return;
        }
        add_pane_to_tab(
            screen,
            tab_id,
            PaneId::Terminal(TerminalId::new(next)),
            floating,
        );
    }
    panic!("tab {tab_id} never ran out of room");
}

fn all_pane_ids(screen: &Screen) -> std::collections::BTreeSet<PaneId> {
    screen
        .core
        .tabs
        .values()
        .flat_map(|tab| tab.get_all_pane_ids())
        .collect()
}

/// A destination with no room for the moved pane used to swallow it: `add_tiled_pane` and
/// `add_floating_pane` drop the box they are handed when there is no room, so the pane vanished
/// from both tabs with no `PaneClosed`, no `PtyInstruction::ClosePane`, and its process left
/// running. The pane must stay exactly where it was instead.
#[test]
fn moving_a_pane_into_a_full_tab_leaves_it_in_its_own_tab() {
    for floating in [false, true] {
        let client_id = ClientId::new(1);
        let (source, destination) = (TabId::new(0), TabId::new(1));
        let (mut screen, watched) = screen_for_moving_a_pane_right();
        let moved = if floating {
            open_floating_pane(&mut screen, source, 5, "", false);
            PaneId::Terminal(TerminalId::new(5))
        } else {
            PaneId::Terminal(TerminalId::new(1))
        };
        assert_eq!(screen.active_pane_id(client_id), Some(moved));
        fill_tab(
            &mut screen,
            destination,
            if floating {
                ExtractedPanePlacement::FloatingDefault { min_height: 0 }
            } else {
                ExtractedPanePlacement::Tiled
            },
        );
        let before = all_pane_ids(&screen);
        let geom_before = screen.core.tabs[&source]
            .get_pane_with_id(moved)
            .expect("TEST")
            .current_geom();

        let refusal = screen
            .break_pane_to_new_tab(Direction::Right, client_id)
            .expect("a refused move is not an error");
        assert_eq!(refusal, Some("that tab has no room for the pane"));

        assert_eq!(
            all_pane_ids(&screen),
            before,
            "floating: {floating}: no pane may disappear from every tab"
        );
        assert!(screen.core.tabs[&source].has_non_suppressed_pane_with_pid(&moved));
        assert!(!screen.core.tabs[&destination].has_pane_with_pid(&moved));
        assert_eq!(
            screen.core.tabs[&source].pane_id_is_floating(&moved),
            floating
        );
        assert_eq!(
            screen.core.tabs[&source]
                .get_pane_with_id(moved)
                .expect("TEST")
                .current_geom(),
            geom_before,
            "floating: {floating}: the refused pane keeps its slot"
        );
        assert_eq!(screen.core.active_tab_ids[&client_id], source);
        assert_eq!(screen.active_pane_id(client_id), Some(moved));
        assert!(drain_background_jobs(&watched.background_jobs).iter().any(
            |job| matches!(job, BackgroundJob::DisplayPaneError(None, ids, _) if ids == &vec![moved])
        ));
        for (instruction, _) in watched.pty.try_iter() {
            match instruction {
                PtyInstruction::ClosePane(id, _) => assert_ne!(id, moved),
                PtyInstruction::CloseTab(ids) => assert!(!ids.contains(&moved)),
                _ => {},
            }
        }
    }
}

#[test]
fn moving_a_pane_into_a_tab_with_room_still_moves_it() {
    for floating in [false, true] {
        let client_id = ClientId::new(1);
        let (source, destination) = (TabId::new(0), TabId::new(1));
        let (mut screen, watched) = screen_for_moving_a_pane_right();
        let moved = if floating {
            open_floating_pane(&mut screen, source, 5, "", false);
            PaneId::Terminal(TerminalId::new(5))
        } else {
            PaneId::Terminal(TerminalId::new(1))
        };
        let before = all_pane_ids(&screen);

        let refusal = screen
            .break_pane_to_new_tab(Direction::Right, client_id)
            .expect("TEST");
        assert_eq!(refusal, None);

        assert_eq!(all_pane_ids(&screen), before);
        assert!(!screen.core.tabs[&source].has_pane_with_pid(&moved));
        assert!(screen.core.tabs[&destination].has_non_suppressed_pane_with_pid(&moved));
        assert_eq!(
            screen.core.tabs[&destination].pane_id_is_floating(&moved),
            floating
        );
        assert_eq!(
            screen.core.tabs[&destination].are_floating_panes_visible(),
            floating
        );
        assert_eq!(screen.core.active_tab_ids[&client_id], destination);
        assert_eq!(screen.active_pane_id(client_id), Some(moved));
        assert!(!watched.pty.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PtyInstruction::ClosePane(id, _) if id == moved
        )));
    }
}

/// `focus_plugin_pane` with `move_to_focused_tab` moves the plugin's pane out of its own tab, and
/// had the same hole as `break_pane_to_new_tab`: a full destination dropped the pane, leaving the
/// plugin instance running with no pane. The plugin is focused where it is instead.
#[test]
fn moving_a_plugin_into_a_full_tab_focuses_it_in_its_own_tab() {
    for should_float in [false, true] {
        let client_id = ClientId::new(1);
        let (destination, source) = (TabId::new(0), TabId::new(1));
        let plugin_id = PaneId::Plugin(crate::PluginId::new(7));
        let (mut screen, watched) = screen_for_moving_a_pane_right();
        let run_plugin = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            "file:/path/to/fake/plugin",
            &None,
            None,
            None,
        )
        .expect("TEST");
        screen
            .core
            .tabs
            .get_mut(&source)
            .expect("TEST")
            .new_pane(
                plugin_id,
                None,
                Some(Run::Plugin(run_plugin.clone())),
                false,
                true,
                NewPanePlacement::Tiled {
                    direction: None,
                    borderless: None,
                },
                Some(client_id),
                None,
            )
            .expect("TEST");
        fill_tab(
            &mut screen,
            destination,
            if should_float {
                ExtractedPanePlacement::FloatingDefault { min_height: 0 }
            } else {
                ExtractedPanePlacement::Tiled
            },
        );
        assert_eq!(screen.core.active_tab_ids[&client_id], destination);
        let before = all_pane_ids(&screen);

        assert!(screen
            .focus_plugin_pane(&run_plugin, should_float, true, false, client_id, &mut None)
            .expect("a refused move is not an error"));

        assert_eq!(
            all_pane_ids(&screen),
            before,
            "should_float: {should_float}: no pane may disappear from every tab"
        );
        assert!(screen.core.tabs[&source].has_non_suppressed_pane_with_pid(&plugin_id));
        assert!(!screen.core.tabs[&destination].has_pane_with_pid(&plugin_id));
        assert_eq!(screen.core.active_tab_ids[&client_id], source);
        assert_eq!(screen.active_pane_id(client_id), Some(plugin_id));
        assert!(!watched.pty.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PtyInstruction::ClosePane(id, _) if id == plugin_id
        )));
    }
}

#[test]
fn moving_a_pane_checks_for_an_independent_slot_beside_owned_workers() {
    let client = ClientId::new(1);
    let (source, destination) = (TabId::new(0), TabId::new(1));
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    for independent_slot in [false, true] {
        let (mut screen, jobs) = screen_with_background_jobs(Size { cols: 15, rows: 8 });
        let (plugin_tx, _plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        new_tab(&mut screen, 1, source);
        add_pane_to_tab(&mut screen, source, terminal(5), false);
        let layout = yinz_config::kdl::layout::from_kdl(
            r#"
            layout {
                pane
                swap_tiled_layout name="pair" {
                    tab exact_panes=2 split_direction="vertical" { pane; pane; }
                }
                swap_tiled_layout name="three" {
                    tab exact_panes=3 split_direction="vertical" { pane; pane; pane; }
                }
            }
        "#,
            None,
            None,
            None,
        )
        .unwrap();
        let mut swaps = layout.swap_tiled_layouts;
        if !independent_slot {
            swaps.pop();
        }
        screen
            .new_tab(destination, (swaps, vec![]), None, Some(client))
            .unwrap();
        screen
            .apply_layout(
                TiledPaneLayout::default(),
                vec![],
                vec![(TerminalId::new(2), None)],
                vec![],
                HashMap::new(),
                destination,
                true,
                client,
                None,
            )
            .unwrap();
        let dest = screen.core.tabs.get_mut(&destination).unwrap();
        dest.update_auto_layout(true);
        for worker in [terminal(3), terminal(4)] {
            dest.admit_controller_worker(terminal(2), worker, None, None)
                .unwrap();
        }
        assert_eq!(dest.swap_layout_info(), (Some("pair".into()), false));
        screen
            .switch_active_tab(TabPosition::new(0), None, true, client)
            .unwrap();
        let moved = terminal(1);
        screen
            .get_active_tab_mut(client)
            .unwrap()
            .focus_pane_with_id(moved, false, false, client)
            .unwrap();
        let geom = screen.core.tabs[&source]
            .get_pane_with_id(moved)
            .unwrap()
            .current_geom();
        screen
            .break_pane_to_new_tab(Direction::Right, client)
            .unwrap();

        if independent_slot {
            assert_eq!(screen.core.active_tab_ids[&client], destination);
            assert!(screen.core.tabs[&destination].has_non_suppressed_pane_with_pid(&moved));
            assert_eq!(
                screen.core.tabs[&destination].swap_layout_info(),
                (Some("three".into()), false)
            );
        } else {
            assert!(drain_background_jobs(&jobs).iter().any(|job| matches!(job, BackgroundJob::DisplayPaneError(None, ids, message) if ids == &[moved] && message.contains("No room"))));
            let outcome = screen
                .break_multiple_panes_to_tab_with_id(vec![moved], destination, true, client)
                .unwrap();
            assert_eq!(outcome.returned_to_source, vec![moved]);
            assert_eq!(screen.core.active_tab_ids[&client], source);
            assert_eq!(
                screen.core.tabs[&source]
                    .get_pane_with_id(moved)
                    .unwrap()
                    .current_geom(),
                geom
            );
            assert!(!screen.core.tabs[&destination].has_pane_with_pid(&moved));
            assert_eq!(
                screen.core.tabs[&destination].swap_layout_info(),
                (Some("pair".into()), false)
            );
        }
        assert_eq!(screen.active_pane_id(client), Some(moved));
        assert_eq!(
            screen.core.tabs[&destination].owned_workers(terminal(2)),
            &[terminal(3), terminal(4)]
        );
    }
}
