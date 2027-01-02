use super::*;
use yinz_bus::screen::OverrideTabCleanup;
use yinz_types::input::layout::TabLayoutInfo;
use yinz_types::internal_ids::TabNumber;

fn layout_at(position: usize, panes: usize) -> TabLayoutInfo {
    TabLayoutInfo {
        tab_index: TabPosition::new(position),
        tab_name: Some(format!("layout-{position}")),
        tiled_layout: TiledPaneLayout {
            children: vec![TiledPaneLayout::default(); panes],
            ..Default::default()
        },
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
    }
}

/// Also hands back the plugin receiver the screen now sends to, which the test must hold for as
/// long as it drives the screen.
fn dispatch_override(
    screen: &mut Screen,
    layouts: Vec<TabLayoutInfo>,
    focused_only: bool,
) -> (
    Vec<(TabId, TabLayoutInfo)>,
    OverrideTabCleanup,
    PluginReceiver,
) {
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen
        .override_layout(
            None,
            None,
            layouts,
            true,
            true,
            focused_only,
            ClientId::new(1),
            None,
        )
        .unwrap();
    let (layouts, cleanup) = rx
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::OverrideLayout(_, _, cleanup, layouts, true, true, _, _) => {
                Some((layouts, cleanup))
            },
            _ => None,
        })
        .expect("override was dispatched to plugins");
    (layouts, cleanup, rx)
}

fn grouped_layout_at(position: usize, group: u32, focused: bool) -> TabLayoutInfo {
    let mut layout = layout_at(position, 1);
    layout.tiled_layout.tab_group = Some(yinz_types::tab_bar::TabGroupInfo {
        id: group,
        name: format!("Group {group}"),
    });
    layout.tiled_layout.group_focused = focused;
    layout
}

fn override_results(
    screen: &Screen,
    layouts: Vec<(TabId, TabLayoutInfo)>,
) -> Vec<crate::screen::TabOverrideResult> {
    layouts
        .into_iter()
        .enumerate()
        .map(|(index, (id, layout))| crate::screen::TabOverrideResult {
            tab_index: id,
            tab_name: layout.tab_name,
            tiled_layout: layout.tiled_layout,
            floating_layouts: layout.floating_layouts,
            swap_tiled_layouts: layout.swap_tiled_layouts,
            swap_floating_layouts: layout.swap_floating_layouts,
            new_terminal_pids: if screen.core.tabs[&id].is_pending() {
                vec![(TerminalId::new(100 + index as u32), None)]
            } else {
                vec![]
            },
            new_floating_pane_pids: vec![],
            plugin_ids: HashMap::new(),
        })
        .collect()
}

#[test]
fn override_layout_restores_groups_on_existing_and_reserved_tabs() {
    for existing_tabs in [1, 4] {
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
        for index in 0..existing_tabs {
            new_tab(&mut screen, index as u32 + 1, TabId::new(index));
        }
        let (layouts, cleanup, _plugins) = dispatch_override(
            &mut screen,
            vec![
                grouped_layout_at(0, 7, true),
                grouped_layout_at(1, 8, true),
                grouped_layout_at(2, 7, false),
                grouped_layout_at(3, 8, false),
            ],
            false,
        );
        assert!(!screen.core.tab_groups.contains_key(&7));
        let results = override_results(&screen, layouts);
        screen
            .complete_override_layout(
                results,
                vec![],
                cleanup,
                true,
                true,
                ClientId::new(1),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        assert!(!screen.has_pending_tabs());
        assert_eq!(screen.core.tab_groups.len(), 2);
        for (tab, group) in [(0, 7), (1, 8), (2, 7), (3, 8)] {
            assert_eq!(screen.core.tab_group_ids[&TabId::new(tab)], group);
        }
        assert_eq!(screen.core.tab_groups[&7].name, "Group 7");
        assert_eq!(screen.core.tab_groups[&8].name, "Group 8");
        assert_eq!(screen.core.tab_groups[&7].preferred, Some(TabId::new(0)));
        assert_eq!(screen.core.tab_groups[&8].preferred, Some(TabId::new(1)));
        assert_eq!(screen.core.next_tab_group_id, 9);
        // Restored preferences must win over visits made before the override.
        let other_group = if screen.group_for_client(Some(ClientId::new(1))) == 7 {
            8
        } else {
            7
        };
        screen
            .tab_group_action(
                Action::SwitchTabGroup { id: other_group },
                ClientId::new(1),
                None,
                &mut Default::default(),
            )
            .unwrap();
        assert_eq!(
            screen.core.active_tab_ids[&ClientId::new(1)],
            TabId::new((other_group - 7) as usize)
        );

        let mut expected = screen.core.tab_group_ids.clone();
        let (layouts, cleanup, _plugins) = dispatch_override(
            &mut screen,
            (0..5).map(|position| layout_at(position, 1)).collect(),
            false,
        );
        expected.insert(TabId::new(4), other_group);
        let results = override_results(&screen, layouts);
        screen
            .complete_override_layout(
                results,
                vec![],
                cleanup,
                true,
                true,
                ClientId::new(1),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        assert_eq!(
            screen.core.tab_group_ids, expected,
            "omitted metadata preserves assignments"
        );
    }
}

#[test]
fn focused_override_applies_explicit_groups_and_preserves_omitted_groups() {
    for explicit in [false, true] {
        let mut screen = screen_with_diverged_tab_ids();
        let focused = screen.core.active_tab_ids[&ClientId::new(1)];
        screen.restore_tab_group(focused, &grouped_layout_at(0, 7, true).tiled_layout);
        let before = screen.core.tab_group_ids.clone();
        let layout = if explicit {
            grouped_layout_at(0, 8, true)
        } else {
            layout_at(0, 1)
        };
        let (layouts, cleanup, _plugins) = dispatch_override(&mut screen, vec![layout], true);
        let results = override_results(&screen, layouts);
        screen
            .complete_override_layout(
                results,
                vec![],
                cleanup,
                true,
                true,
                ClientId::new(1),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        for (tab, group) in before {
            assert_eq!(
                screen.core.tab_group_ids[&tab],
                if tab == focused && explicit { 8 } else { group }
            );
        }
        let group = if explicit { 8 } else { 7 };
        assert_eq!(
            screen.core.tab_groups[&group].name,
            format!("Group {group}")
        );
        assert_eq!(screen.core.tab_groups[&group].preferred, Some(focused));
    }
}

#[test]
fn failed_override_does_not_apply_group_metadata() {
    for spawn_failed in [false, true] {
        let mut screen = screen_with_diverged_tab_ids();
        let before = screen.core.tab_group_ids.clone();
        let original_name = screen.core.tab_groups[&0].name.clone();
        let original_preferred = screen.core.tab_groups[&0].preferred;
        let (layouts, cleanup, _plugins) = dispatch_override(
            &mut screen,
            vec![grouped_layout_at(0, 0, true), grouped_layout_at(1, 8, true)],
            false,
        );
        let mut results = override_results(&screen, layouts);
        let failed_tabs = if spawn_failed {
            vec![results.pop().unwrap().tab_index]
        } else {
            results[1].tiled_layout = TiledPaneLayout {
                tab_group: results[1].tiled_layout.tab_group.clone(),
                group_focused: true,
                ..unfit_layout()
            };
            vec![]
        };
        assert!(screen
            .complete_override_layout(
                results,
                failed_tabs,
                cleanup,
                true,
                true,
                ClientId::new(1),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .is_err());
        assert_eq!(screen.core.tab_group_ids, before);
        assert_eq!(screen.core.tab_groups.len(), 1);
        assert_eq!(screen.core.tab_groups[&0].name, original_name);
        assert_eq!(screen.core.tab_groups[&0].preferred, original_preferred);
        assert_eq!(screen.core.next_tab_group_id, 1);
    }
}

#[test]
fn override_layout_uses_reordered_positions_and_closes_only_surplus_tabs() {
    let mut screen = screen_with_diverged_tab_ids();
    new_tab(&mut screen, 5, TabId::new(4));
    screen
        .move_tab_by_id(TabId::new(3), Direction::Left)
        .unwrap();
    let retained_tiled = PaneId::Terminal(TerminalId::new(40));
    let retained_floating = PaneId::Terminal(TerminalId::new(41));
    add_pane_to_tab(&mut screen, TabId::new(3), retained_tiled, false);
    add_pane_to_tab(&mut screen, TabId::new(3), retained_floating, true);

    let mut first_layout = layout_at(0, 1);
    first_layout
        .floating_layouts
        .push(FloatingPaneLayout::default());
    let (layouts, cleanup, _plugins) =
        dispatch_override(&mut screen, vec![first_layout, layout_at(1, 2)], false);

    assert_eq!(
        layouts.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![TabId::new(3), TabId::new(2)]
    );
    assert_eq!(
        screen.core.tabs.keys().copied().collect::<Vec<_>>(),
        vec![TabId::new(2), TabId::new(3), TabId::new(4)]
    );
    assert_ne!(screen.core.tabs[&TabId::new(3)].name(), "layout-0");
    assert_ne!(screen.core.tabs[&TabId::new(2)].name(), "layout-1");
    assert!(layouts[0].1.floating_layouts[0].already_running);

    let results = layouts
        .into_iter()
        .map(|(id, layout)| {
            assert_eq!(layout.tiled_layout.run_instructions_to_ignore, vec![None]);
            crate::screen::TabOverrideResult {
                tab_index: id,
                tab_name: layout.tab_name,
                tiled_layout: layout.tiled_layout,
                floating_layouts: layout.floating_layouts,
                swap_tiled_layouts: layout.swap_tiled_layouts,
                swap_floating_layouts: layout.swap_floating_layouts,
                new_terminal_pids: if id == TabId::new(2) {
                    vec![(TerminalId::new(42), None)]
                } else {
                    vec![]
                },
                new_floating_pane_pids: vec![],
                plugin_ids: HashMap::new(),
            }
        })
        .collect();
    screen
        .complete_override_layout(
            results,
            vec![],
            cleanup,
            true,
            true,
            ClientId::new(1),
            &mut super::super::thread_main::PendingEvents::default(),
        )
        .unwrap();
    assert_eq!(
        screen.core.tabs.keys().copied().collect::<Vec<_>>(),
        vec![TabId::new(2), TabId::new(3)]
    );
    assert_eq!(screen.core.tabs[&TabId::new(3)].name(), "layout-0");
    assert_eq!(screen.core.tabs[&TabId::new(2)].name(), "layout-1");
    let first_tab = &screen.core.tabs[&TabId::new(3)];
    assert!(first_tab.has_pane_with_pid(&PaneId::Terminal(TerminalId::new(4))));
    assert!(
        first_tab.has_pane_with_pid(&retained_tiled),
        "retain keeps the extra pane"
    );
    assert!(first_tab.pane_id_is_floating(&retained_floating));
    let second_tab = &screen.core.tabs[&TabId::new(2)];
    assert!(second_tab.has_pane_with_pid(&PaneId::Terminal(TerminalId::new(3))));
    assert!(second_tab.has_pane_with_pid(&PaneId::Terminal(TerminalId::new(42))));
}

#[test]
fn override_layout_reserves_distinct_ids_for_multiple_new_tabs() {
    let mut screen = screen_with_diverged_tab_ids();
    let (layouts, cleanup, _plugins) = dispatch_override(
        &mut screen,
        (0..4).map(|p| layout_at(p, 1)).collect(),
        false,
    );
    assert_eq!(
        layouts.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![TabId::new(2), TabId::new(3), TabId::new(4), TabId::new(5)]
    );
    assert!(cleanup.surplus.is_empty());
    for (position, (id, layout)) in layouts.iter().enumerate() {
        assert_eq!(layout.tab_index, TabPosition::new(position));
        let tab = &screen.core.tabs[id];
        assert_eq!(tab.position(), TabPosition::new(position));
        if position >= 2 {
            assert_eq!(tab.name(), format!("layout-{position}"));
        } else {
            assert_ne!(tab.name(), format!("layout-{position}"));
        }
        assert_eq!(tab.is_pending(), position >= 2);
    }
    // A normal NewTab arriving before completion must not reuse an override's ID.
    let next_id = screen.get_new_tab_id();
    assert_eq!(next_id, TabId::new(6));
    new_tab(&mut screen, 10, next_id);
    assert_eq!(screen.core.tabs.len(), 5);
}

#[test]
fn override_layout_focused_only_targets_active_id_and_keeps_other_tabs() {
    let mut screen = screen_with_diverged_tab_ids();
    assert_eq!(
        screen.get_active_tab(ClientId::new(1)).unwrap().id(),
        TabId::new(3)
    );
    let other_name = screen.core.tabs[&TabId::new(2)].name().to_owned();
    let (layouts, cleanup, _plugins) =
        dispatch_override(&mut screen, vec![layout_at(0, 1), layout_at(1, 2)], true);
    assert_eq!(layouts.len(), 1);
    assert_eq!(layouts[0].0, TabId::new(3));
    assert_eq!(layouts[0].1.tab_index, TabPosition::new(0));
    assert_eq!(screen.core.tabs.len(), 2);
    assert!(cleanup.surplus.is_empty());
    assert_ne!(screen.core.tabs[&TabId::new(3)].name(), "layout-0");
    assert_eq!(screen.core.tabs[&TabId::new(2)].name(), other_name);
    assert!(
        screen.core.tabs[&TabId::new(2)].has_pane_with_pid(&PaneId::Terminal(TerminalId::new(3)))
    );
    assert_eq!(
        layouts[0].1.tiled_layout.run_instructions_to_ignore,
        vec![None]
    );
}

#[test]
fn override_completion_applies_a_queued_tab_switch() {
    queued_switch_during_override(false, vec![]);
}

#[test]
fn override_completion_preserves_a_queued_switch_while_another_tab_is_pending() {
    queued_switch_during_override(true, vec![]);
}

#[test]
fn override_completion_removes_failed_reservations_and_preserves_established_tabs() {
    queued_switch_during_override(false, vec![TabId::new(0), TabId::new(2), TabId::new(99)]);
}

#[test]
fn failed_override_keeps_navigation_queued_until_an_unrelated_tab_settles() {
    queued_switch_during_override(true, vec![TabId::new(0), TabId::new(2)]);
}

#[test]
fn all_failed_override_completion_releases_queued_navigation() {
    queued_switch_during_override(false, vec![TabId::new(0), TabId::new(1), TabId::new(2)]);
}

fn queued_switch_during_override(another_tab_pending: bool, failed_tabs: Vec<TabId>) {
    let mut mock_screen = MockScreen::new(Size { cols: 80, rows: 24 });
    let screen_thread = mock_screen.run(None, vec![]);
    let client_id = mock_screen.main_client_id;
    // Two established tabs let an all-failed override preserve a navigation target.
    mock_screen
        .to_screen
        .send(ScreenInstruction::NewTab(Box::new(NewTabRequest {
            cwd: None,
            default_shell: None,
            layout: Some(TiledPaneLayout::default()),
            floating_panes_layout: vec![],
            tab_name: None,
            swap_layouts: (Some(vec![]), Some(vec![])),
            initial_panes: None,
            block_on_first_terminal: false,
            should_change_focus_to_new_tab: false,
            client_id,
            completion_tx: None,
        })))
        .unwrap();
    mock_screen
        .to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: vec![(TerminalId::new(1), None)],
                new_floating_pane_pids: vec![],
                adopted_terminals: vec![],
                new_plugin_ids: HashMap::new(),
                tab_id: TabId::new(1),
                should_change_focus_to_new_tab: false,
                client_id,
                completion_tx: None,
                blocking_terminal: None,
            },
        )))
        .unwrap();
    mock_screen
        .to_screen
        .send(ScreenInstruction::OverrideLayout(Box::new(
            OverrideLayoutRequest {
                cwd: None,
                default_shell: None,
                tab_layouts: vec![layout_at(0, 1), layout_at(1, 1), layout_at(2, 1)],
                retain_existing_terminal_panes: true,
                retain_existing_plugin_panes: true,
                apply_only_to_focused_tab: false,
                client_id,
                completion_tx: None,
            },
        )))
        .unwrap();
    // Stand in for the plugin/PTY threads, using the layouts the screen dispatched.
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let (layouts, cleanup) = loop {
        let (instruction, _) = mock_screen
            .plugin_receiver
            .as_ref()
            .unwrap()
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("the screen dispatched the override");
        if let PluginInstruction::OverrideLayout(_, _, cleanup, layouts, _, _, _, _) = instruction {
            break (layouts, cleanup);
        }
    };
    if another_tab_pending {
        mock_screen
            .to_screen
            .send(ScreenInstruction::NewTab(Box::new(NewTabRequest {
                cwd: None,
                default_shell: None,
                layout: Some(TiledPaneLayout::default()),
                floating_panes_layout: vec![],
                tab_name: None,
                swap_layouts: (Some(vec![]), Some(vec![])),
                initial_panes: None,
                block_on_first_terminal: false,
                should_change_focus_to_new_tab: false,
                client_id,
                completion_tx: None,
            })))
            .unwrap();
    }
    // Switch, completion and queries share a FIFO; no render timing is involved.
    mock_screen
        .to_screen
        .send(ScreenInstruction::GoToTab {
            tab: TabTarget::Number(TabNumber::new(2)),
            client: Some(client_id),
            completion: None,
        })
        .unwrap();
    let focused_tab = || {
        let (tx, rx) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetCurrentTabInfo {
                client_id,
                response_channel: tx,
            })
            .unwrap();
        rx.recv_timeout(yinz_test_support::default_timeout())
            .expect("the screen processed the query")
            .expect("a focused tab")
            .tab_id
    };
    let before_completion = focused_tab();
    let results = layouts
        .into_iter()
        .filter(|(tab_index, _)| !failed_tabs.contains(tab_index))
        .map(|(tab_index, layout)| crate::screen::TabOverrideResult {
            tab_index,
            tab_name: layout.tab_name,
            tiled_layout: layout.tiled_layout,
            floating_layouts: layout.floating_layouts,
            swap_tiled_layouts: layout.swap_tiled_layouts,
            swap_floating_layouts: layout.swap_floating_layouts,
            new_terminal_pids: if tab_index != TabId::new(2) {
                vec![] // Established tabs retain their existing terminals.
            } else {
                vec![(TerminalId::new(2), None)]
            },
            new_floating_pane_pids: vec![],
            plugin_ids: HashMap::new(),
        })
        .collect();
    mock_screen
        .to_screen
        .send(ScreenInstruction::OverrideLayoutComplete(Box::new(
            OverrideLayoutCompleteRequest {
                tab_results: results,
                failed_tabs: failed_tabs.clone(),
                tab_cleanup: cleanup,
                retain_existing_terminal_panes: true,
                retain_existing_plugin_panes: true,
                client_id,
                completion_tx: None,
            },
        )))
        .unwrap();
    let after_override = focused_tab();
    if another_tab_pending {
        mock_screen
            .to_screen
            .send(ScreenInstruction::ApplyLayout(Box::new(
                ApplyLayoutRequest {
                    layout: TiledPaneLayout::default(),
                    floating_panes_layout: vec![],
                    new_pane_pids: vec![(TerminalId::new(3), None)],
                    new_floating_pane_pids: vec![],
                    adopted_terminals: vec![],
                    new_plugin_ids: HashMap::new(),
                    tab_id: TabId::new(3),
                    should_change_focus_to_new_tab: false,
                    client_id,
                    completion_tx: None,
                    blocking_terminal: None,
                },
            )))
            .unwrap();
    }
    let after_all_layouts = focused_tab();
    let tab_info = |tab_id| {
        let (tx, rx) = crossbeam::channel::bounded(1);
        mock_screen
            .to_screen
            .send(ScreenInstruction::GetTabInfo {
                tab_id,
                response_channel: tx,
            })
            .unwrap();
        rx.recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
    };
    let established_tabs = [tab_info(TabId::new(0)), tab_info(TabId::new(1))];
    let reservation = tab_info(TabId::new(2));
    let unrelated_tab = tab_info(TabId::new(3));
    mock_screen.teardown(vec![screen_thread]);
    assert!(established_tabs.iter().all(Option::is_some));
    assert_eq!(reservation.is_none(), !failed_tabs.is_empty());
    assert_eq!(unrelated_tab.is_some(), another_tab_pending);
    assert_eq!(before_completion, TabId::new(0));
    assert_eq!(
        after_override,
        TabId::new(if another_tab_pending { 0 } else { 1 })
    );
    assert_eq!(after_all_layouts, TabId::new(1));
}

fn unfit_layout() -> TiledPaneLayout {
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
}

#[test]
fn rejected_layout_preserves_panes_moved_into_a_pending_tab() {
    for placement in ["multiple", "single", "adopted"] {
        let mut screen = screen_with_diverged_tab_ids();
        let client = ClientId::new(1);
        let active = screen.get_active_tab(client).unwrap().id();
        let terminal = TerminalId::new(50);
        let pane_id = PaneId::Terminal(terminal);
        let pending_tab = if placement == "adopted" {
            let (_held1, _held2, target) = adopted_pane_new_pane(
                &mut screen,
                yinz_types::data::WarpPlacement::NewTab,
                client,
                RunCommand::default(),
            );
            let ClientTabIndexOrPaneId::TabIndex(tab_id) = target else {
                panic!("adopted pane must target its new tab");
            };
            add_pane_to_tab(&mut screen, tab_id, pane_id, false);
            tab_id
        } else {
            add_pane_to_tab(&mut screen, active, pane_id, false);
            if placement == "multiple" {
                screen
                    .break_multiple_panes_to_new_tab(vec![pane_id], None, true, None, client)
                    .unwrap()
            } else {
                screen
                    .get_active_tab_mut(client)
                    .unwrap()
                    .focus_pane_with_id(pane_id, false, false, client)
                    .unwrap();
                let tab_id = screen.get_new_tab_id();
                screen
                    .break_pane(None, screen.core.default_layout.clone(), client, None)
                    .unwrap();
                tab_id
            }
        };
        let tab = screen.core.tabs.get_mut(&pending_tab).unwrap();
        assert!(tab.is_pending(), "{placement}");
        tab.handle_pty_bytes(terminal, b"output while pending".to_vec())
            .unwrap();
        let (pty_tx, pty_rx) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let spawned = TerminalId::new(100);
        screen
            .land_layout(
                unfit_layout(),
                vec![],
                vec![(spawned, None)],
                vec![],
                vec![],
                HashMap::new(),
                pending_tab,
                true,
                client,
                None,
                None,
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        screen.settle_tabs().unwrap();
        let tab = screen.core.tabs.get(&pending_tab).expect(placement);
        assert!(!tab.is_pending(), "{placement}");
        assert!(tab
            .get_pane_with_id(pane_id)
            .unwrap()
            .dump_screen(false, None)
            .contains("output while pending"));
        assert_eq!(screen.get_active_tab(client).unwrap().id(), active);
        let closed: Vec<_> = pty_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(id, _) => Some(id),
                PtyInstruction::CloseTab(ids) => {
                    assert!(!ids.contains(&pane_id), "{placement}");
                    None
                },
                _ => None,
            })
            .collect();
        assert_eq!(closed, vec![PaneId::Terminal(spawned)], "{placement}");
    }
}

#[test]
fn failed_override_preserves_all_existing_tabs_and_closes_only_spawned_panes() {
    let mut screen = screen_with_diverged_tab_ids();
    new_tab(&mut screen, 5, TabId::new(4));
    let before: Vec<_> = screen
        .core
        .tabs
        .iter()
        .map(|(id, tab)| (*id, tab.name().to_owned(), tab.get_all_pane_ids()))
        .collect();
    let (layouts, cleanup, _plugins) =
        dispatch_override(&mut screen, vec![layout_at(0, 1), layout_at(1, 2)], false);
    let (pty_tx, pty_rx) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let results = layouts
        .into_iter()
        .enumerate()
        .map(|(index, (id, layout))| crate::screen::TabOverrideResult {
            tab_index: id,
            tab_name: layout.tab_name,
            tiled_layout: if index == 1 {
                unfit_layout()
            } else {
                layout.tiled_layout
            },
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            new_terminal_pids: vec![(TerminalId::new(100 + index as u32), None)],
            new_floating_pane_pids: vec![],
            plugin_ids: HashMap::new(),
        })
        .collect();
    assert!(screen
        .complete_override_layout(
            results,
            vec![],
            cleanup,
            false,
            false,
            ClientId::new(1),
            &mut super::super::thread_main::PendingEvents::default(),
        )
        .is_err());
    let after: Vec<_> = screen
        .core
        .tabs
        .iter()
        .map(|(id, tab)| (*id, tab.name().to_owned(), tab.get_all_pane_ids()))
        .collect();
    assert_eq!(before, after);
    let closed: HashSet<_> = pty_rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyInstruction::ClosePane(id, _) => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        HashSet::from([
            PaneId::Terminal(TerminalId::new(100)),
            PaneId::Terminal(TerminalId::new(101)),
        ])
    );
}

#[test]
fn failed_override_preserves_a_populated_pending_tab() {
    let mut screen = screen_with_diverged_tab_ids();
    let pane_id = PaneId::Terminal(TerminalId::new(50));
    add_pane_to_tab(&mut screen, TabId::new(2), pane_id, false);
    let tab_id = screen
        .break_multiple_panes_to_new_tab(vec![pane_id], None, false, None, ClientId::new(1))
        .unwrap();
    assert!(screen.core.tabs[&tab_id].is_pending());
    assert!(screen
        .complete_override_layout(
            vec![],
            vec![tab_id],
            screen
                .override_tab_cleanup([tab_id], vec![tab_id], vec![])
                .unwrap(),
            false,
            false,
            ClientId::new(1),
            &mut super::super::thread_main::PendingEvents::default(),
        )
        .is_err());
    screen.settle_tabs().unwrap();
    assert!(screen.core.tabs[&tab_id].has_pane_with_pid(&pane_id));
    assert!(!screen.core.tabs[&tab_id].is_pending());
}

#[test]
fn layout_spawn_failure_preserves_moved_panes_and_releases_navigation() {
    for populated in [false, true] {
        let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
        let client = mock.main_client_id;
        let screen_thread = mock.run(None, vec![]);
        let pane_id = PaneId::Terminal(TerminalId::new(50));
        if populated {
            mock.to_screen
                .send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                    pane_id,
                    initial_pane_title: None,
                    hold_for_command: None,
                    invoked_with: None,
                    new_pane_placement: NewPanePlacement::default(),
                    start_suppressed: false,
                    client_or_tab_index: ClientTabIndexOrPaneId::TabIndex(TabId::new(0)),
                    completion_tx: None,
                    set_blocking: false,
                })))
                .unwrap();
        }
        mock.to_screen
            .send(ScreenInstruction::BreakPanesToNewTab {
                pane_ids: if populated { vec![pane_id] } else { vec![] },
                default_shell: None,
                should_change_focus_to_new_tab: false,
                new_tab_name: None,
                client_id: client,
                completion_tx: None,
            })
            .unwrap();
        let pending_tab = TabId::new(1);
        if populated {
            mock.to_screen
                .send(ScreenInstruction::PtyBytes(
                    TerminalId::new(50),
                    b"output while pending".to_vec(),
                ))
                .unwrap();
        }
        mock.to_screen
            .send(ScreenInstruction::GoToTab {
                tab: TabTarget::Number(TabNumber::new(2)),
                client: Some(client),
                completion: None,
            })
            .unwrap();
        let focused_tab = || {
            let (tx, rx) = channels::bounded(1);
            mock.to_screen
                .send(ScreenInstruction::GetCurrentTabInfo {
                    client_id: client,
                    response_channel: tx,
                })
                .unwrap();
            rx.recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
                .unwrap()
                .tab_id
        };
        // FIFO queries observe the queued switch before and after failure recovery.
        assert_eq!(focused_tab(), TabId::new(0));
        mock.to_screen
            .send(ScreenInstruction::LayoutSpawnFailed(pending_tab, None))
            .unwrap();
        assert_eq!(
            focused_tab(),
            if populated {
                pending_tab
            } else {
                TabId::new(0)
            }
        );
        let tab_info = || {
            let (tx, rx) = channels::bounded(1);
            mock.to_screen
                .send(ScreenInstruction::GetTabInfo {
                    tab_id: pending_tab,
                    response_channel: tx,
                })
                .unwrap();
            rx.recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
        };
        assert_eq!(tab_info().is_some(), populated);
        assert!(!mock
            .pty_receiver
            .as_ref()
            .unwrap()
            .try_iter()
            .any(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(id, _) => id == pane_id,
                PtyInstruction::CloseTab(ids) => ids.contains(&pane_id),
                _ => false,
            }));
        if populated {
            let (tx, rx) = channels::bounded(1);
            mock.to_screen
                .send(ScreenInstruction::GetPaneScrollback {
                    pane_id,
                    client_id: client,
                    get_full_scrollback: false,
                    response_channel: tx,
                })
                .unwrap();
            let yinz_types::data::PaneScrollbackResponse::Ok(contents) = rx
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
            else {
                panic!("retained pane must remain readable");
            };
            assert!(contents
                .viewport
                .join("\n")
                .contains("output while pending"));
            mock.to_screen
                .send(ScreenInstruction::CloseTab {
                    tab: TabTarget::Id(pending_tab),
                    completion: None,
                })
                .unwrap();
            assert!(tab_info().is_none(), "explicit close still removes the tab");
        }
        mock.teardown(vec![screen_thread]);
    }
}

#[test]
fn failed_new_layout_reports_error_preserves_focus_and_keeps_adopted_terminals() {
    for (adopted, held, tab_receipt) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
        (true, false, true),
        (true, true, true),
    ] {
        let mut screen = screen_with_diverged_tab_ids();
        let client_id = ClientId::new(1);
        let active = screen.get_active_tab(client_id).unwrap().id();
        let pending_tab = screen.get_new_tab_id();
        screen
            .new_tab(pending_tab, (vec![], vec![]), None, None)
            .unwrap();
        let (pty_tx, pty_rx) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let (background_tx, background_rx) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(background_tx));
        let (receipt_tx, receipt_rx) = channels::bounded(1);
        if tab_receipt {
            screen
                .warp
                .pending_tab_adoptions
                .insert(pending_tab, receipt_tx);
        } else {
            screen.warp.queue_group_placement(
                pending_tab,
                yinz_types::data::WarpPlacement::NewTab,
                None,
                client_id,
                Some(receipt_tx),
                None,
            );
        }
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        let (blocking_tx, blocking_rx) = tokio::sync::oneshot::channel();
        let transferred = TerminalId::new(100);
        let spawned = TerminalId::new(101);
        let transferred_floating = TerminalId::new(102);
        let command = RunCommand {
            command: PathBuf::from("codex"),
            args: vec!["--resume".into()],
            cwd: Some(PathBuf::from("/work")),
            hold_on_close: true,
            hold_on_start: held,
            use_terminal_title: true,
            ..Default::default()
        };
        let identity: yinz_types::agent::AgentInfo = serde_json::from_value(serde_json::json!({"kind":"codex","state":"Idle","session_id":"adopted-session","run_id":"adopted-run"})).unwrap();
        if adopted {
            screen.agents.stage_transfer_identity(
                PaneId::Terminal(transferred),
                (Some(identity.clone()), None, Default::default()),
            );
        }
        screen
            .land_layout(
                unfit_layout(),
                vec![FloatingPaneLayout::default()],
                vec![
                    (transferred, held.then(|| command.clone())),
                    (spawned, None),
                ],
                vec![(transferred_floating, held.then(|| command.clone()))],
                if adopted {
                    vec![
                        (transferred, command.clone(), None),
                        (transferred_floating, command.clone(), None),
                    ]
                } else {
                    vec![]
                },
                HashMap::new(),
                pending_tab,
                true,
                client_id,
                Some(crate::route::NotificationEnd::new(completion_tx)),
                Some((spawned, crate::route::NotificationEnd::new(blocking_tx))),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        for result in [
            completion_rx.blocking_recv().unwrap(),
            blocking_rx.blocking_recv().unwrap(),
        ] {
            assert_eq!(result.exit_status, Some(1));
            assert!(result.error_message.is_some());
        }
        let active_pane = screen.get_active_pane_id(&client_id).unwrap();
        assert!(background_rx.try_iter().any(|(job, _)| matches!(job,
            BackgroundJob::DisplayPaneError(Some(_), ids, message)
                if ids == vec![active_pane] && message.contains("Failed to apply layout"))));
        assert_eq!(receipt_rx.try_recv().unwrap().is_ok(), adopted);
        assert_eq!(screen.get_active_tab(client_id).unwrap().id(), active);
        assert_eq!(screen.core.tabs.contains_key(&pending_tab), adopted);
        if adopted {
            let tab = &screen.core.tabs[&pending_tab];
            assert!(!tab.is_pending());
            for id in [transferred, transferred_floating] {
                let pane_id = PaneId::Terminal(id);
                let pane = tab.get_pane_with_id(pane_id).unwrap();
                assert_eq!(pane.invoked_with(), &Some(Run::Command(command.clone())));
                assert_eq!(pane.terminal().unwrap().is_held(), held);
                let info = tab
                    .pane_infos()
                    .into_iter()
                    .find(|p| p.id == pane_id)
                    .unwrap();
                if id == transferred {
                    assert_eq!(info.process.agent.as_ref(), Some(&identity));
                }
                assert_eq!(info.focus.is_suppressed, id == transferred_floating);
            }
        }
        let closed: HashSet<_> = pty_rx
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(id, _) => Some(id),
                _ => None,
            })
            .collect();
        assert!(closed.contains(&PaneId::Terminal(spawned)));
        assert_eq!(closed.contains(&PaneId::Terminal(transferred)), !adopted);
        assert_eq!(
            closed.contains(&PaneId::Terminal(transferred_floating)),
            !adopted
        );
    }
}

#[test]
fn failed_hidden_warp_companion_keeps_source_focus_and_adopted_terminals() {
    use yinz_types::data::{WarpHiddenPane, WarpRelationships};

    let mut screen = screen_with_diverged_tab_ids();
    let client_id = ClientId::new(1);
    let source_tab = screen.get_active_tab(client_id).unwrap().id();
    let source_pane = screen.get_active_pane_id(&client_id);
    let source_panes = screen.core.tabs[&source_tab].get_all_pane_ids();
    let (pty_tx, pty_rx) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let (writer_tx, writer_rx) = channels::unbounded();
    drop(writer_rx);
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer_tx));
    let pending_tab = screen.get_new_tab_id();
    screen
        .new_tab(pending_tab, (vec![], vec![]), None, None)
        .unwrap();
    screen.warp.pending_warp_relationships.insert(
        pending_tab,
        WarpRelationships {
            hidden: vec![WarpHiddenPane {
                pane: 1,
                restored_by: Some(0),
                is_scrollback_editor: false,
            }],
            stacks: vec![],
        },
    );
    let visible = TerminalId::new(100);
    let hidden = TerminalId::new(101);
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![FloatingPaneLayout::default()],
            vec![(visible, None)],
            vec![(hidden, None)],
            vec![
                (visible, RunCommand::default(), None),
                (hidden, RunCommand::default(), None),
            ],
            HashMap::new(),
            pending_tab,
            true,
            client_id,
            Some(crate::route::NotificationEnd::new(completion_tx)),
            None,
            &mut super::super::thread_main::PendingEvents::default(),
        )
        .unwrap();

    let completion = completion_rx.blocking_recv().unwrap();
    assert_eq!(completion.exit_status, Some(1));
    let error = completion.error_message.unwrap();
    assert!(error.contains("failed to park new pane"), "{error}");
    assert!(
        error.contains("failed to send message to pty writer"),
        "{error}"
    );
    assert_eq!(screen.get_active_tab(client_id).unwrap().id(), source_tab);
    assert_eq!(screen.get_active_pane_id(&client_id), source_pane);
    assert!(screen.core.tabs[&source_tab].has_connected_client(&client_id));
    assert_eq!(
        screen.core.tabs[&source_tab].get_all_pane_ids(),
        source_panes
    );
    for id in [visible, hidden] {
        assert!(screen.core.tabs[&pending_tab].has_pane_with_pid(&PaneId::Terminal(id)));
    }
    assert!(!screen.core.tabs[&pending_tab].is_pending());
    assert!(!pty_rx
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PtyInstruction::ClosePane(_, _))));
}

#[test]
fn reporting_failure_after_layout_commit_keeps_the_new_panes() {
    let mut screen = screen_with_diverged_tab_ids();
    let tab_id = screen.get_new_tab_id();
    screen
        .new_tab(tab_id, (vec![], vec![]), None, None)
        .unwrap();
    let (server_tx, server_rx) = channels::unbounded();
    drop(server_rx);
    screen.core.bus.senders.to_server = Some(SenderWithContext::new(server_tx));
    let (pty_tx, pty_rx) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
    let terminal_id = TerminalId::new(100);
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(terminal_id, None)],
            vec![],
            vec![],
            HashMap::new(),
            tab_id,
            false,
            ClientId::new(1),
            None,
            None,
            &mut super::super::thread_main::PendingEvents::default(),
        )
        .unwrap();
    assert!(screen.core.tabs[&tab_id].has_pane_with_pid(&PaneId::Terminal(terminal_id)));
    assert!(!screen.core.tabs[&tab_id].is_pending());
    assert!(!pty_rx.try_iter().any(|(instruction, _)| matches!(
        instruction, PtyInstruction::ClosePane(PaneId::Terminal(id), _) if id == terminal_id
    )));
}

#[test]
fn override_metadata_uses_live_survivors_and_releases_surplus_tab_capacity() {
    use yinz_types::data::{pane_metadata_bytes, MAX_SESSION_METADATA_BYTES};
    for retain_terminals in [false, true] {
        for retain_plugins in [false, true] {
            for extra in [0, 1] {
                let mut screen = create_fixed_size_screen();
                let (plugins, _loads) = channels::unbounded();
                screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugins));
                let tab_id = TabId::new(0);
                let surplus = TabId::new(1);
                let unaffected = TabId::new(2);
                let terminal = PaneId::Terminal(TerminalId::new(1));
                let plugin = PaneId::Plugin(crate::PluginId::new(2));
                new_tab(&mut screen, 1, tab_id);
                add_pane_to_tab(&mut screen, tab_id, plugin, true);
                new_tab(&mut screen, 3, surplus);
                new_tab(&mut screen, 4, unaffected);
                for (id, value) in [
                    (terminal, "old"),
                    (plugin, "plugin"),
                    (PaneId::Terminal(TerminalId::new(3)), "surplus"),
                ] {
                    screen
                        .update_pane_metadata(id, "x".into(), Some(value.into()))
                        .unwrap();
                }
                let hidden_id = PaneId::Terminal(TerminalId::new(5));
                let hidden = FloatingPaneLayout {
                    metadata: [("x".into(), "hidden".into())].into(),
                    ..Default::default()
                };
                let hidden_bytes = pane_metadata_bytes(&hidden.metadata).unwrap();
                screen
                    .core
                    .tabs
                    .get_mut(&tab_id)
                    .unwrap()
                    .create_warp_companion(hidden_id, hidden, None)
                    .unwrap();
                let (_, overlay) = super::overlays::open_overlay_plugin(
                    &mut screen,
                    crate::PluginId::new(6),
                    surplus,
                    Default::default(),
                );
                let tab = screen.core.tabs.get_mut(&surplus).unwrap();
                let descriptors =
                    ["overlay", "dormant"].map(|label| yinz_types::pane_tabs::PaneTabDescriptor {
                        metadata: [("x".into(), label.into())].into(),
                        label: label.into(),
                        location: "yinz:configuration".into(),
                        configuration: Default::default(),
                        initial_cwd: None,
                    });
                let overlay_bytes: usize = descriptors
                    .iter()
                    .map(|d| pane_metadata_bytes(&d.metadata).unwrap())
                    .sum();
                tab.mount_pane_tabs(
                    overlay,
                    yinz_types::pane_tabs::PaneTabsLayout {
                        active: 0,
                        tabs: descriptors.into(),
                    },
                    0,
                    ClientId::new(1),
                )
                .unwrap();
                let parked = PaneId::Terminal(TerminalId::new(7));
                let parked_layout = FloatingPaneLayout {
                    metadata: [("x".into(), "parked".into())].into(),
                    ..Default::default()
                };
                let parked_bytes = pane_metadata_bytes(&parked_layout.metadata).unwrap();
                tab.create_warp_companion(parked, parked_layout, None)
                    .unwrap();
                let mut layout = layout_at(0, 1);
                let replacement = &mut layout.tiled_layout.children[0];
                replacement.run = Some(Run::Cwd("/replacement".into()));
                replacement.metadata.insert(
                    "x".into(),
                    "a replacement larger than all three original maps combined".into(),
                );
                let mut bytes = overlay_bytes
                    + parked_bytes
                    + hidden_bytes
                    + pane_metadata_bytes(&replacement.metadata).unwrap();
                for (id, retain) in [(terminal, retain_terminals), (plugin, retain_plugins)] {
                    if retain {
                        bytes += pane_metadata_bytes(&screen.get_pane_info(id).unwrap().metadata)
                            .unwrap();
                    }
                }
                screen
                    .core
                    .tabs
                    .get_mut(&unaffected)
                    .unwrap()
                    .reserve_pending_metadata(MAX_SESSION_METADATA_BYTES - bytes + extra);
                let mut results = override_results(&screen, vec![(tab_id, layout)]);
                let allocated = TerminalId::new(10);
                results[0].new_terminal_pids.push((allocated, None));
                let (tx, rx) = channels::unbounded();
                screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
                let result = screen.complete_override_layout(
                    results,
                    vec![],
                    screen
                        .override_tab_cleanup([tab_id], vec![], vec![surplus])
                        .unwrap(),
                    retain_terminals,
                    retain_plugins,
                    ClientId::new(1),
                    &mut Default::default(),
                );
                if extra == 0 {
                    result.unwrap();
                    assert!(!screen.core.tabs.contains_key(&surplus));
                    assert_eq!(screen.get_pane_info(terminal).is_some(), retain_terminals);
                    assert_eq!(screen.get_pane_info(plugin).is_some(), retain_plugins);
                    assert_eq!(
                        screen
                            .get_pane_info(PaneId::Terminal(allocated))
                            .unwrap()
                            .metadata["x"],
                        "a replacement larger than all three original maps combined"
                    );
                    assert_eq!(
                        screen.get_pane_info(overlay).unwrap().metadata["x"],
                        "overlay"
                    );
                    assert_eq!(
                        screen.get_pane_info(parked).unwrap().metadata["x"],
                        "parked"
                    );
                    screen
                        .check_resulting_metadata_capacity(0, screen.core.tabs.values())
                        .unwrap();
                    assert!(screen.check_metadata_capacity(1).is_err());
                } else {
                    assert!(result.unwrap_err().to_string().contains("4 MiB"));
                    assert_eq!(screen.core.tabs.len(), 3);
                    assert_eq!(screen.get_pane_info(terminal).unwrap().metadata["x"], "old");
                    assert_eq!(
                        screen.get_pane_info(plugin).unwrap().metadata["x"],
                        "plugin"
                    );
                    assert!(screen.get_pane_info(PaneId::Terminal(allocated)).is_none());
                    assert!(rx.try_iter().any(|(op, _)| matches!(op, PtyInstruction::ClosePane(PaneId::Terminal(id), _) if id == allocated)));
                }
            }
        }
    }
}

#[test]
fn startup_rejects_inherited_metadata_before_opening_any_tabs() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::screen::{InitialTab, InitialTabOrigin};
    let mut screen = create_fixed_size_screen();
    let client = ClientId::new(1);
    let floating = FloatingPaneLayout {
        metadata: [("x".into(), "a".repeat(48 * 1024).into())].into(),
        ..Default::default()
    };
    screen.core.default_layout.template = Some((Default::default(), vec![floating; 48]));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_server = Some(SenderWithContext::new(tx));
    let pending = screen.core.bus.senders.initial_tabs_pending.clone();
    pending.store(true, std::sync::atomic::Ordering::Release);
    let layout_pending = screen.core.bus.senders.initial_layout_pending.clone();
    layout_pending.store(true, std::sync::atomic::Ordering::Release);
    let tab = InitialTab {
        name: None,
        tiled: Some(Default::default()),
        floating: vec![],
        completion: None,
    };
    assert!(process_instruction(
        &mut screen,
        &mut EventLoopState::default(),
        ScreenInstruction::OpenInitialTabs {
            origin: InitialTabOrigin::Startup,
            cwd: None,
            default_shell: None,
            tabs: vec![tab.clone(), tab],
            swap_tiled: vec![],
            swap_floating: vec![],
            focused: TabPosition::new(0),
            client_id: client,
        },
    )
    .unwrap()
    .is_continue());
    assert!(screen.core.tabs.is_empty());
    assert!(rx.try_iter().any(|(op, _)| matches!(op, ServerInstruction::OpeningLayoutFailed { client_id, cause } if client_id == client && cause.contains("4 MiB"))));
    // A background session outlives this if its creator has left, and must accept plugin requests.
    assert!(!pending.load(std::sync::atomic::Ordering::Acquire));
    // Nor may what its next client types wait for tabs that are not coming.
    assert!(!layout_pending.load(std::sync::atomic::Ordering::Acquire));
}

/// Another client's tab can open before the initial ones and keep the session running.
#[test]
fn a_rejected_startup_layout_does_not_hold_plugin_requests_in_a_session_that_goes_on() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use std::sync::atomic::Ordering;
    use yinz_bus::screen::{InitialTab, InitialTabOrigin};
    for origin in [InitialTabOrigin::PluginImport, InitialTabOrigin::Startup] {
        let mut screen = create_fixed_size_screen();
        new_tab(&mut screen, 1, TabId::new(0));
        let floating = FloatingPaneLayout {
            metadata: [("x".into(), "a".repeat(48 * 1024).into())].into(),
            ..Default::default()
        };
        screen.core.default_layout.template = Some((Default::default(), vec![floating; 48]));
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_server = Some(SenderWithContext::new(tx));
        let pending = screen.core.bus.senders.initial_tabs_pending.clone();
        pending.store(true, Ordering::Release);
        let tab = InitialTab {
            name: None,
            tiled: Some(Default::default()),
            floating: vec![],
            completion: None,
        };
        assert!(process_instruction(
            &mut screen,
            &mut EventLoopState::default(),
            ScreenInstruction::OpenInitialTabs {
                origin,
                cwd: None,
                default_shell: None,
                tabs: vec![tab.clone(), tab],
                swap_tiled: vec![],
                swap_floating: vec![],
                focused: TabPosition::new(0),
                client_id: ClientId::new(1),
            },
        )
        .unwrap()
        .is_continue());
        assert_eq!(screen.core.tabs.len(), 1);
        let sent: Vec<_> = rx.try_iter().map(|(instruction, _)| instruction).collect();
        assert!(sent.iter().any(|op| matches!(op, ServerInstruction::LogError(lines, ..) if lines.iter().any(|line| line.contains("4 MiB")))));
        assert!(!sent
            .iter()
            .any(|op| matches!(op, ServerInstruction::OpeningLayoutFailed { .. })));
        // Only startup's own tabs settle the wait.
        assert_eq!(
            pending.load(Ordering::Acquire),
            origin == InitialTabOrigin::PluginImport
        );
    }
}

#[test]
fn initial_tabs_stay_pending_until_the_plugin_queue_holds_all_of_them() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use std::sync::atomic::Ordering;
    use yinz_bus::screen::{InitialTab, InitialTabOrigin};
    for origin in [InitialTabOrigin::PluginImport, InitialTabOrigin::Startup] {
        let mut screen = create_fixed_size_screen();
        let pending = screen.core.bus.senders.initial_tabs_pending.clone();
        pending.store(true, Ordering::Release);
        // Without capacity, the screen cannot get past a tab before this thread takes it.
        let (tx, rx) = channels::bounded(0);
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let still_pending = pending.clone();
        let plugins = std::thread::spawn(move || {
            let mut tabs = 0;
            loop {
                let before = still_pending.load(Ordering::Acquire);
                let Ok((instruction, _)) = rx.recv() else {
                    return tabs;
                };
                if matches!(instruction, PluginInstruction::NewTab(..)) {
                    tabs += 1;
                    assert!(before, "tab {tabs} was still to be queued");
                }
            }
        });
        let tab = InitialTab {
            name: None,
            tiled: Some(Default::default()),
            floating: vec![],
            completion: None,
        };
        assert!(process_instruction(
            &mut screen,
            &mut EventLoopState::default(),
            ScreenInstruction::OpenInitialTabs {
                origin,
                cwd: None,
                default_shell: None,
                tabs: vec![tab.clone(), tab],
                swap_tiled: vec![],
                swap_floating: vec![],
                focused: TabPosition::new(0),
                client_id: ClientId::new(1),
            },
        )
        .unwrap()
        .is_continue());
        assert_eq!(
            pending.load(Ordering::Acquire),
            origin == InitialTabOrigin::PluginImport
        );
        drop(screen);
        assert_eq!(plugins.join().unwrap(), 2);
    }
}

/// The router holds what a client types during startup until the initial tabs are laid out. It must
/// not hold it for a tab that is not coming, whatever became of that tab.
#[test]
fn typing_is_held_while_an_initial_tab_is_loading_and_no_longer() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use std::sync::atomic::Ordering;
    use yinz_bus::screen::{ApplyLayoutRequest, InitialTab, InitialTabOrigin};
    let client_id = ClientId::new(1);
    let lands = |tab: u32| {
        ScreenInstruction::ApplyLayout(Box::new(ApplyLayoutRequest {
            layout: TiledPaneLayout::default(),
            floating_panes_layout: vec![],
            new_pane_pids: vec![(TerminalId::new(tab), None)],
            new_floating_pane_pids: vec![],
            adopted_terminals: vec![],
            new_plugin_ids: HashMap::new(),
            tab_id: TabId::new(tab as usize),
            should_change_focus_to_new_tab: tab == 0,
            client_id,
            completion_tx: None,
            blocking_terminal: None,
        }))
    };
    let fails = |tab| ScreenInstruction::LayoutSpawnFailed(TabId::new(tab), None);
    for (case, outcomes) in [
        ("both land", [lands(0), lands(1)]),
        ("the first fails", [fails(0), lands(1)]),
        ("the second fails", [lands(0), fails(1)]),
        ("both fail", [fails(0), fails(1)]),
    ] {
        let mut screen = create_fixed_size_screen();
        let mut state = EventLoopState::default();
        let senders = screen.core.bus.senders.clone();
        senders.initial_tabs_pending.store(true, Ordering::Release);
        senders
            .initial_layout_pending
            .store(true, Ordering::Release);
        let held = || senders.initial_layout_pending.load(Ordering::Acquire);
        let mut process = |instruction| {
            assert!(process_instruction(&mut screen, &mut state, instruction)
                .unwrap()
                .is_continue());
        };
        // Startup has sent this ahead of the tabs. None exist yet, but they are coming.
        process(ScreenInstruction::SetClientConnection {
            client_id,
            over_ssh: None,
            over_quic: None,
        });
        assert!(held(), "{case}: before the tabs open");
        let tab = InitialTab {
            name: None,
            tiled: Some(TiledPaneLayout::default()),
            floating: vec![],
            completion: None,
        };
        process(ScreenInstruction::OpenInitialTabs {
            origin: InitialTabOrigin::Startup,
            cwd: None,
            default_shell: None,
            tabs: vec![tab.clone(), tab],
            swap_tiled: vec![],
            swap_floating: vec![],
            focused: TabPosition::new(0),
            client_id,
        });
        assert!(held(), "{case}: both tabs are loading");
        let [first, second] = outcomes;
        process(first);
        assert!(held(), "{case}: one tab is loading");
        process(second);
        assert!(!held(), "{case}: no tab is loading");
    }
}

#[test]
fn plugin_import_reserves_all_inherited_floating_panes_before_opening_tabs() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::screen::InitialTab;
    use yinz_types::data::{pane_metadata_bytes, MAX_SESSION_METADATA_BYTES};

    for copies in [1, 2] {
        let mut screen = create_fixed_size_screen();
        let client = ClientId::new(1);
        let initial = TabId::new(0);
        new_tab(&mut screen, 1, initial);
        let floating = FloatingPaneLayout {
            metadata: [("issue".into(), "test".into())].into(),
            ..Default::default()
        };
        let bytes = pane_metadata_bytes(&floating.metadata).unwrap();
        screen.core.default_layout.template =
            Some((TiledPaneLayout::default(), vec![floating.clone()]));
        screen
            .core
            .tabs
            .get_mut(&initial)
            .unwrap()
            .reserve_pending_metadata(MAX_SESSION_METADATA_BYTES - copies * bytes);
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let mut replies = vec![];
        let tabs = ["first", "second"]
            .map(|name| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                replies.push(rx);
                InitialTab {
                    name: Some(name.into()),
                    tiled: Some(TiledPaneLayout::default()),
                    floating: vec![],
                    completion: Some(crate::route::NotificationEnd::new(tx)),
                }
            })
            .into();
        let mut state = EventLoopState::default();
        assert!(process_instruction(
            &mut screen,
            &mut state,
            ScreenInstruction::OpenInitialTabs {
                origin: yinz_bus::screen::InitialTabOrigin::PluginImport,
                cwd: None,
                default_shell: None,
                tabs,
                swap_tiled: vec![],
                swap_floating: vec![],
                focused: TabPosition::new(1),
                client_id: client,
            }
        )
        .unwrap()
        .is_continue());
        let requests = rx
            .try_iter()
            .filter_map(|(event, _)| match event {
                PluginInstruction::NewTab(_, _, tiled, floating, id, _, _, focus, _, reply) => {
                    Some((tiled, floating, id, focus, reply))
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        if copies == 1 {
            assert!(requests.is_empty());
            assert_eq!(screen.core.tabs.len(), 1);
            for reply in replies {
                let reply = reply.blocking_recv().unwrap();
                assert!(reply.error_message.unwrap().contains("4 MiB"));
                assert!(reply.affected_tab_id.is_none());
            }
        } else {
            assert_eq!(requests.len(), 2);
            for (index, (tiled, inherited, id, focus, reply)) in requests.into_iter().enumerate() {
                assert_eq!(screen.core.tabs[&id].pending_metadata_bytes(), bytes);
                assert_eq!(focus, index == 1);
                let terminal = TerminalId::new(10 + index as u32 * 2);
                screen
                    .land_layout(
                        tiled.unwrap(),
                        inherited.unwrap_or_else(|| vec![floating.clone()]),
                        vec![(terminal, None)],
                        vec![(TerminalId::new(terminal.get() + 1), None)],
                        vec![],
                        HashMap::new(),
                        id,
                        focus,
                        client,
                        reply,
                        None,
                        &mut Default::default(),
                    )
                    .unwrap();
            }
            for (index, reply) in replies.into_iter().enumerate() {
                let reply = reply.blocking_recv().unwrap();
                assert_eq!(reply.error_message, None);
                assert_eq!(reply.affected_tab_id, Some(TabId::new(index + 1)));
            }
            assert_eq!(screen.get_active_tab(client).unwrap().name(), "second");
            assert!(screen.check_metadata_capacity(1).is_err());
        }
    }
}

#[test]
fn rejected_override_preserves_another_opening_tabs_reservation() {
    let mut screen = create_fixed_size_screen();
    let original = TabId::new(0);
    new_tab(&mut screen, 1, original);
    let incoming = TiledPaneLayout {
        metadata: [("x".into(), 1.into())].into(),
        ..Default::default()
    };
    let pending = screen.get_new_tab_id();
    screen
        .open_new_tab(
            None,
            None,
            Some(incoming.clone()),
            vec![],
            None,
            None,
            None,
            None,
            false,
            false,
            ClientId::new(1),
            None,
            &mut Default::default(),
        )
        .unwrap();
    let reserved_bytes = screen.core.tabs[&pending].pending_metadata_bytes();
    assert_eq!(reserved_bytes, 7);
    screen
        .core
        .tabs
        .get_mut(&original)
        .unwrap()
        .reserve_pending_metadata(yinz_types::data::MAX_SESSION_METADATA_BYTES - reserved_bytes);

    let mut extra = layout_at(2, 1);
    extra.tiled_layout = incoming;
    let (layouts, cleanup, _plugins) = dispatch_override(
        &mut screen,
        vec![layout_at(0, 1), layout_at(1, 1), extra],
        false,
    );
    let new_id = layouts[2].0;
    assert_eq!(cleanup.reserved, [new_id]);
    let results = override_results(&screen, layouts);
    let error = screen
        .complete_override_layout(
            results,
            vec![],
            cleanup,
            true,
            true,
            ClientId::new(1),
            &mut Default::default(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("4 MiB"));
    assert!(!screen.core.tabs.contains_key(&new_id));
    assert!(screen.core.tabs[&pending].is_pending());
    assert_eq!(
        screen.core.tabs[&pending].pending_metadata_bytes(),
        reserved_bytes
    );
}

#[test]
fn deferred_focus_precedes_tab_moves_when_the_last_layout_settles() {
    use super::paneless_plugins::{completion, Harness, CLIENT};
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::screen::OverrideLayoutCompleteRequest;

    let first = TabId::new(0);
    let second = TabId::new(1);
    let third = TabId::new(2);
    for (target, focus_pane) in [
        (TabTarget::Focused(CLIENT), false),
        (TabTarget::Focused(CLIENT), true),
        (TabTarget::Id(first), false),
    ] {
        for outcome in ["cancel", "fail", "complete"] {
            let mut harness = Harness::new();
            let screen = &mut harness.screen;
            let mut state = EventLoopState::default();
            new_tab(screen, 2, second);
            new_tab(screen, 3, third);
            let (layouts, cleanup, _plugins) =
                dispatch_override(screen, (0..4).map(|i| layout_at(i, 1)).collect(), false);
            let loading = layouts[3].0;
            let (done, mut answer) = completion();
            let focus = if focus_pane {
                ScreenInstruction::FocusPaneWithId(
                    PaneId::Terminal(TerminalId::new(2)),
                    false,
                    false,
                    CLIENT,
                    None,
                )
            } else {
                ScreenInstruction::GoToTab {
                    tab: TabTarget::Number(TabNumber::new(2)),
                    client: Some(CLIENT),
                    completion: None,
                }
            };
            let earlier = if focus_pane {
                ScreenInstruction::GoToTab {
                    tab: TabTarget::Number(TabNumber::new(1)),
                    client: Some(CLIENT),
                    completion: None,
                }
            } else {
                ScreenInstruction::FocusPaneWithId(
                    PaneId::Terminal(TerminalId::new(1)),
                    false,
                    false,
                    CLIENT,
                    None,
                )
            };
            for instruction in [
                earlier,
                focus,
                ScreenInstruction::MoveTab {
                    tab: target,
                    direction: Direction::Right,
                    completion: Some(done),
                },
            ] {
                assert!(process_instruction(screen, &mut state, instruction)
                    .unwrap()
                    .is_continue());
            }
            assert_eq!(screen.core.active_tab_ids[&CLIENT], third);
            assert!(matches!(
                answer.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            let settle = match outcome {
                "cancel" => ScreenInstruction::CloseTab {
                    tab: TabTarget::Id(loading),
                    completion: None,
                },
                "fail" => ScreenInstruction::LayoutSpawnFailed(loading, None),
                _ => ScreenInstruction::OverrideLayoutComplete(Box::new(
                    OverrideLayoutCompleteRequest {
                        tab_results: override_results(screen, layouts),
                        failed_tabs: vec![],
                        tab_cleanup: cleanup,
                        retain_existing_terminal_panes: true,
                        retain_existing_plugin_panes: true,
                        client_id: CLIENT,
                        completion_tx: None,
                    },
                )),
            };
            assert!(process_instruction(screen, &mut state, settle)
                .unwrap()
                .is_continue());
            assert_eq!(answer.try_recv().unwrap().error_message, None);
            assert_eq!(screen.core.active_tab_ids[&CLIENT], second);
            let expected = if matches!(target, TabTarget::Focused(_)) {
                [first, third, second]
            } else {
                [second, first, third]
            };
            for (position, id) in expected.into_iter().enumerate() {
                assert_eq!(
                    screen.get_tab_id_at_position(TabPosition::new(position)),
                    Some(id),
                    "{outcome} {target:?}"
                );
            }
        }
    }
}

#[test]
fn deferred_move_uses_restored_group_membership_of_reserved_tabs() {
    use super::paneless_plugins::{answer, completion, Harness, CLIENT};
    let mut harness = Harness::new();
    let screen = &mut harness.screen;
    let (layouts, cleanup, _plugins) = dispatch_override(
        screen,
        vec![
            grouped_layout_at(0, 7, true),
            grouped_layout_at(1, 8, true),
            grouped_layout_at(2, 7, false),
        ],
        false,
    );
    let (first, middle, last) = (layouts[0].0, layouts[1].0, layouts[2].0);
    let (done, mut reply) = completion();
    screen
        .handle_move_tab(
            TabTarget::Id(first),
            Direction::Right,
            Some(done),
            &mut harness.pending,
        )
        .unwrap();
    assert!(matches!(
        reply.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    screen
        .complete_override_layout(
            override_results(screen, layouts),
            vec![],
            cleanup,
            true,
            true,
            CLIENT,
            &mut harness.pending,
        )
        .unwrap();
    assert_eq!(answer(reply).error_message, None);
    assert_eq!(screen.group_tabs(7), [last, first]);
    assert_eq!(
        screen.get_tab_id_at_position(TabPosition::new(1)),
        Some(middle)
    );
}

#[test]
fn empty_override_or_duplicate_target_cannot_schedule_tab_closures() {
    for (focused_only, layouts) in [
        (false, vec![]),
        (true, vec![]),
        (false, vec![layout_at(0, 1), layout_at(0, 1)]),
    ] {
        let mut screen = create_fixed_size_screen();
        new_tab(&mut screen, 1, TabId::new(0));
        let (tx, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let (tx, result) = tokio::sync::oneshot::channel();
        screen
            .override_layout(
                None,
                None,
                layouts,
                false,
                false,
                focused_only,
                ClientId::new(1),
                Some(crate::route::NotificationEnd::new(tx)),
            )
            .unwrap();
        assert!(!requests
            .try_iter()
            .any(|(op, _)| matches!(op, PluginInstruction::OverrideLayout(..))));
        assert_eq!(result.blocking_recv().unwrap().exit_status, Some(1));
        assert_eq!(screen.core.tabs.len(), 1);
    }
}

#[test]
fn override_does_not_replace_or_close_a_tab_that_reused_an_id() {
    for target_reused in [true, false] {
        let mut screen = create_fixed_size_screen();
        let first = TabId::new(0);
        let last = TabId::new(1);
        new_tab(&mut screen, 1, first);
        new_tab(&mut screen, 2, last);
        let (layouts, cleanup, _plugins) =
            dispatch_override(&mut screen, vec![layout_at(0, 1)], target_reused);
        let results = override_results(&screen, layouts);
        screen.close_tab_by_id(last).unwrap();
        assert_eq!(screen.get_new_tab_id(), last);
        new_tab(&mut screen, 3, last);
        let replacement = PaneId::Terminal(TerminalId::new(3));
        let result = screen.complete_override_layout(
            results,
            vec![],
            cleanup,
            true,
            true,
            ClientId::new(1),
            &mut Default::default(),
        );
        assert!(screen
            .core
            .tabs
            .get(&last)
            .is_some_and(|tab| tab.has_pane_with_pid(&replacement) && tab.name() != "layout-0"));
        if target_reused {
            assert!(result.unwrap_err().to_string().contains("closed"));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn late_new_tab_layout_cannot_take_over_a_replacement_tab() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};

    for blocking in [false, true] {
        let mut screen = create_fixed_size_screen();
        let client = ClientId::new(1);
        new_tab(&mut screen, 1, TabId::new(0));
        let (tx, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let (tx, result) = tokio::sync::oneshot::channel();
        screen
            .open_new_tab(
                None,
                None,
                None,
                vec![],
                None,
                None,
                None,
                None,
                blocking,
                true,
                client,
                Some(crate::route::NotificationEnd::new(tx)),
                &mut Default::default(),
            )
            .unwrap();
        let (id, completion) = requests
            .try_iter()
            .find_map(|(op, _)| match op {
                PluginInstruction::NewTab(_, _, _, _, id, _, _, _, _, end) => Some((id, end)),
                _ => None,
            })
            .unwrap();
        screen.close_tab_by_id(id).unwrap();
        assert_eq!(screen.get_new_tab_id(), id);
        screen
            .new_tab(id, (vec![], vec![]), None, Some(client))
            .unwrap();
        let (tx, closed) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
        let lifetime = completion.as_ref().unwrap().layout_lifetime().cloned();
        assert!(process_instruction(
            &mut screen,
            &mut EventLoopState::default(),
            ScreenInstruction::LayoutSpawnFailed(id, lifetime)
        )
        .unwrap()
        .is_continue());
        assert!(screen.core.tabs[&id].is_pending());
        let (direct, waiting) = if blocking {
            (None, completion.map(|tx| (TerminalId::new(2), tx)))
        } else {
            (completion, None)
        };
        screen
            .land_layout(
                TiledPaneLayout::default(),
                vec![],
                vec![(TerminalId::new(2), None)],
                vec![],
                vec![],
                HashMap::new(),
                id,
                true,
                client,
                direct,
                waiting,
                &mut Default::default(),
            )
            .unwrap();
        assert!(screen.core.tabs[&id].is_pending());
        assert_eq!(result.blocking_recv().unwrap().exit_status, Some(1));
        assert!(closed.try_iter().any(|(op, _)| matches!(op,
            PtyInstruction::ClosePane(PaneId::Terminal(pid), _) if pid == TerminalId::new(2)
        )));
    }
}

#[test]
fn failed_override_does_not_roll_back_an_unrelated_pending_tab() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    let (layouts, cleanup, _plugins) =
        dispatch_override(&mut screen, vec![layout_at(0, 1), layout_at(1, 1)], false);
    let reserved = layouts[1].0;
    screen.close_tab_by_id(reserved).unwrap();
    assert_eq!(screen.get_new_tab_id(), reserved);
    screen
        .new_tab(reserved, (vec![], vec![]), None, None)
        .unwrap();
    screen
        .complete_override_layout(
            vec![],
            vec![reserved],
            cleanup,
            true,
            true,
            ClientId::new(1),
            &mut Default::default(),
        )
        .unwrap_err();
    assert!(screen.core.tabs[&reserved].is_pending());
}

#[test]
fn incomplete_or_duplicate_override_results_preserve_all_live_tabs() {
    for results in [vec![], vec![0], vec![0, 0], vec![0, 2]] {
        let mut screen = create_fixed_size_screen();
        for id in 0..3 {
            new_tab(&mut screen, id as u32 + 1, TabId::new(id));
        }
        let (layouts, cleanup, _plugins) =
            dispatch_override(&mut screen, vec![layout_at(0, 1), layout_at(1, 1)], false);
        let expected: Vec<_> = screen
            .core
            .tabs
            .values()
            .map(|t| (t.id(), t.name().to_owned(), t.get_all_pane_ids()))
            .collect();
        let replies = results
            .into_iter()
            .map(|i| {
                if i == 2 {
                    // This is the surplus tab. It was never a replacement target.
                    (TabId::new(2), layout_at(2, 1))
                } else {
                    layouts[i].clone()
                }
            })
            .collect();
        let replies = override_results(&screen, replies);
        screen
            .complete_override_layout(
                replies,
                vec![],
                cleanup,
                true,
                true,
                ClientId::new(1),
                &mut Default::default(),
            )
            .unwrap_err();
        let after: Vec<_> = screen
            .core
            .tabs
            .values()
            .map(|t| (t.id(), t.name().to_owned(), t.get_all_pane_ids()))
            .collect();
        assert_eq!(after, expected);
    }
}
