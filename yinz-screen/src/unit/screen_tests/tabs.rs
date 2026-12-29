use super::*;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::internal_ids::TabPosition;

#[test]
fn a_failed_tab_action_leaves_the_screen_ready_for_the_next_request() {
    fn dispatch(screen: &mut Screen, client_id: ClientId) -> Result<ClientId> {
        let mut handled = None;
        crate::screen::active_tab_and_connected_client_id!(
            screen, client_id, |_tab: &mut crate::tab::Tab, client| {
                handled = Some(client);
                Err::<(), _>(anyhow!("rejected pane action"))
            }, ?
        );
        handled.context("action never reached a tab")
    }

    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    let client = ClientId::new(1);
    assert_eq!(dispatch(&mut screen, client).unwrap(), client);
    // A disconnected caller uses the first connected client as fallback.
    assert_eq!(dispatch(&mut screen, ClientId::new(9)).unwrap(), client);
    new_tab(&mut screen, 2, TabId::new(1));
    assert_eq!(screen.core.tabs.len(), 2);
}

#[test]
fn open_new_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));

    assert_eq!(screen.core.tabs.len(), 2, "Screen now has two tabs");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab switched to new tab"
    );
}

#[test]
pub fn switch_to_prev_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab switched to previous tab"
    );
}

#[test]
pub fn switch_to_next_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    screen
        .switch_tab_next(None, true, crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab switched to next tab"
    );
}

#[test]
pub fn switch_to_tab_name() {
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 20,
        },
        true,
        true,
    );
    let client = crate::ClientId::new(1);
    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    for (name, found, expected) in [
        ("Tab #1", false, 2),
        ("Tab #2", true, 1),
        ("Tab #3", true, 2),
    ] {
        assert_eq!(
            screen.switch_active_tab_name(name.into(), client).unwrap(),
            found
        );
        assert_eq!(
            screen.get_active_tab(client).unwrap().id(),
            TabId::new(expected),
            "{name}"
        );
    }
}

#[test]
fn focusing_a_pane_after_an_earlier_tab_closes_uses_the_surviving_tab() {
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 20,
        },
        true,
        true,
    );
    let client = ClientId::new(1);
    let target = PaneId::Terminal(TerminalId::new(2));
    let other = PaneId::Terminal(TerminalId::new(4));
    for id in 1..=3 {
        new_tab(&mut screen, id, TabId::new(id as usize));
    }
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    let tab = screen.core.tabs.get_mut(&TabId::new(2)).unwrap();
    tab.new_pane(
        other,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client),
        None,
    )
    .unwrap();
    screen
        .focus_pane_with_id(other, false, false, client)
        .unwrap();
    assert_eq!(
        screen
            .get_active_tab(client)
            .unwrap()
            .get_active_pane_id(client),
        Some(other)
    );
    screen
        .focus_pane_with_id(target, false, false, client)
        .unwrap();
    let active = screen.get_active_tab(client).unwrap();
    assert_eq!(active.id(), TabId::new(2));
    assert_eq!(active.get_active_pane_id(client), Some(target));
}

#[test]
fn hidden_tabs_receive_pane_updates_while_another_tab_has_focus() {
    let size = Size { cols: 90, rows: 20 };
    let mut screen = create_new_screen(size, true, true);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(size);
    let client = ClientId::new(1);
    let id = TerminalId::new(11);
    let hidden = PaneId::Terminal(id);
    let active = PaneId::Terminal(TerminalId::new(22));
    new_tab(&mut screen, id.get(), TabId::new(3));
    new_tab(&mut screen, 22, TabId::new(7));

    assert!(screen.pane_is_selectable(hidden));
    assert!(screen.set_pane_selectable(hidden, false));
    assert!(!screen.pane_is_selectable(hidden));
    assert!(screen.pane_is_selectable(active));
    assert!(screen.set_pane_selectable(hidden, true));
    let mut pending = crate::screen::thread_main::PendingEvents::default();
    screen
        .handle_pty_bytes(id, b"background output".to_vec(), &mut pending)
        .unwrap();
    assert_eq!(screen.get_active_tab(client).unwrap().id(), TabId::new(7));
    let visible = render_frame_into(&mut screen, &receiver, client, &mut grid);
    assert!(!visible.contains("background output"), "{visible}");

    screen.close_tab(client, &mut None).unwrap();
    let restored = render_frame_into(&mut screen, &receiver, client, &mut grid);
    assert!(restored.contains("background output"), "{restored}");
}

#[test]
fn closing_the_active_tab_repaints_the_idle_tab_that_takes_its_place() {
    let size = Size { cols: 90, rows: 20 };
    let (mut screen, jobs) = screen_with_background_jobs(size);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(size);
    let client = ClientId::new(1);

    // The tab identifiers deliberately differ from their positions.
    for (id, text) in [(7, "original content"), (12, "temporary content")] {
        new_tab(&mut screen, id, TabId::new(id as usize));
        screen
            .get_active_tab_mut(client)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(id), text.as_bytes().to_vec())
            .unwrap();
        let visible = render_frame_into(&mut screen, &receiver, client, &mut grid);
        assert!(visible.contains(text), "{visible}");
    }
    // This fixture drives the renderer directly. An idle tab would never
    // repaint in a running session unless closing the other tab requested it.
    drain_background_jobs(&jobs);
    screen.close_tab(client, &mut None).unwrap();
    assert!(
        drain_background_jobs(&jobs)
            .iter()
            .any(|job| matches!(job, BackgroundJob::RenderToClients)),
        "closing the tab did not schedule a frame"
    );
    let restored = render_frame_into(&mut screen, &receiver, client, &mut grid);
    assert!(restored.contains("original content"), "{restored}");
    assert!(!restored.contains("temporary content"), "{restored}");
}

#[test]
pub fn close_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    screen
        .close_tab(crate::ClientId::new(1), &mut None)
        .expect("TEST");

    assert_eq!(screen.core.tabs.len(), 1, "Only one tab left");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab switched to previous tab"
    );
}

#[test]
pub fn closing_a_tab_closes_the_pane_behind_its_scrollback_editor_and_moves_parked_panes() {
    // The original under a scrollback editor used to be moved to another tab as a
    // suppressed pane whose stand-in had just closed with the tab: unreachable,
    // unclosable, its process alive for the rest of the session. Parked panes (no
    // stand-in) still move.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = crate::ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    let original = PaneId::Terminal(crate::TerminalId::new(2));
    let parked = PaneId::Terminal(crate::TerminalId::new(3));
    let editor = PaneId::Terminal(crate::TerminalId::new(4));
    {
        let tab = screen.get_active_tab_mut(client_id).unwrap();
        tab.new_pane(
            parked,
            None,
            None,
            false,
            false,
            yinz_types::data::NewPanePlacement::default(),
            Some(client_id),
            None,
        )
        .unwrap();
        tab.suppress_pane(parked, None);
        assert_eq!(
            tab.get_active_pane_id(client_id),
            Some(original),
            "precondition"
        );
        tab.replace_active_pane_with_editor_pane(editor, client_id)
            .unwrap();
        assert_eq!(
            tab.stands_in_for_a_pane(editor),
            Some(original),
            "precondition"
        );
    }
    close_tab_and_check_teardown(&mut screen, client_id, original, editor, parked);
}

#[test]
pub fn closing_a_tab_closes_the_pane_behind_an_in_place_replacement() {
    // The same fate as the pane behind a scrollback editor, for the same reason: the
    // stand-in that would have brought it back closed with the tab. Only the editor case
    // used to be handled; a pane replaced in place (`edit --in-place`, a plugin opened in
    // place) was moved to another tab behind a stand-in that no longer existed.
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = crate::ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    let original = PaneId::Terminal(crate::TerminalId::new(2));
    let parked = PaneId::Terminal(crate::TerminalId::new(3));
    let stand_in = PaneId::Terminal(crate::TerminalId::new(4));
    {
        let tab = screen.get_active_tab_mut(client_id).unwrap();
        tab.new_pane(
            parked,
            None,
            None,
            false,
            false,
            yinz_types::data::NewPanePlacement::default(),
            Some(client_id),
            None,
        )
        .unwrap();
        tab.suppress_pane(parked, None);
        assert_eq!(
            tab.get_active_pane_id(client_id),
            Some(original),
            "precondition"
        );
        tab.suppress_pane_and_replace_with_pid(
            original,
            stand_in,
            yinz_bus::pty::ReplacedPane::Suppress,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            tab.stands_in_for_a_pane(stand_in),
            Some(original),
            "precondition"
        );
    }
    close_tab_and_check_teardown(&mut screen, client_id, original, stand_in, parked);
}

fn close_tab_and_check_teardown(
    screen: &mut Screen,
    client_id: ClientId,
    original: PaneId,
    stand_in: PaneId,
    parked: PaneId,
) {
    let (to_plugin, plugin_receiver) = channels::unbounded();
    screen
        .core
        .bus
        .senders
        .replace_to_plugin(SenderWithContext::new(to_plugin));
    let (to_pty, pty_receiver) = channels::unbounded();
    screen
        .core
        .bus
        .senders
        .replace_to_pty(SenderWithContext::new(to_pty));

    screen.close_tab(client_id, &mut None).unwrap();

    assert_eq!(screen.core.tabs.len(), 1);
    let remaining = screen.core.tabs.values().next().unwrap();
    let remaining_ids = remaining.get_all_pane_ids();
    assert!(remaining_ids.contains(&parked), "{remaining_ids:?}");
    assert!(!remaining_ids.contains(&original), "{remaining_ids:?}");
    assert!(!remaining_ids.contains(&stand_in), "{remaining_ids:?}");
    assert!(remaining.stands_in_for_a_pane(stand_in).is_none());
    let mut closed: Vec<PaneId> = pty_receiver
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PtyInstruction::CloseTab(ids) => ids,
            _ => vec![],
        })
        .collect();
    closed.sort_unstable();
    assert_eq!(closed, [original, stand_in]);

    let mut announced: Vec<_> = plugin_receiver
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(events) => events,
            _ => vec![],
        })
        .filter_map(|(_, _, event)| match event {
            Event::PaneClosed(id) => Some(id),
            _ => None,
        })
        .collect();
    announced.sort_unstable();
    assert_eq!(announced, closed);
}

#[test]
pub fn close_the_middle_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    new_tab(&mut screen, 3, TabId::new(3));
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    screen
        .close_tab(crate::ClientId::new(1), &mut None)
        .expect("TEST");

    assert_eq!(screen.core.tabs.len(), 2, "Two tabs left");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab switched to previous tab"
    );
}

#[test]
fn move_focus_left_at_left_screen_edge_changes_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    new_tab(&mut screen, 3, TabId::new(3));
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab switched to previous"
    );
}

#[test]
fn basic_move_of_active_tab_to_left() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1)
    );

    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab moved to left"
    );
}

#[test]
fn move_of_active_tab_to_left_when_there_is_only_one_tab() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0)
    );

    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab moved to left"
    );
}

#[test]
fn move_of_active_tab_to_left_multiple_times() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2)
    );

    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab moved to left twice"
    );
}

#[test]
fn wrapping_move_of_active_tab_to_left() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0)
    );

    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab moved to left until wrapped around"
    );
}

#[test]
fn basic_move_of_active_tab_to_right() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0)
    );

    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab moved to right"
    );
}

#[test]
fn move_of_active_tab_to_right_when_there_is_only_one_tab() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0)
    );

    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab moved to left"
    );
}

#[test]
fn move_of_active_tab_to_right_multiple_times() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_focus_left_or_previous_tab(crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0)
    );

    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab moved to right twice"
    );
}

#[test]
fn wrapping_move_of_active_tab_to_right() {
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2)
    );

    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab moved to right until wrapped around"
    );
}

#[test]
fn tab_id_remains_stable_after_switch() {
    // Test that tab IDs remain stable when switching tabs, only positions change
    let mut screen = create_fixed_size_screen();

    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));

    // Verify initial state: IDs should be 0, 1, 2
    let initial_tab_ids: Vec<TabId> = screen.core.tabs.keys().copied().collect();
    assert_eq!(
        initial_tab_ids,
        [0, 1, 2].map(TabId::new),
        "Initial tab IDs should be 0, 1, 2"
    );

    // Verify initial positions match IDs
    assert_eq!(
        screen.core.tabs.get(&TabId::new(0)).unwrap().id(),
        TabId::new(0)
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(0)).unwrap().position(),
        TabPosition::new(0)
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(1)).unwrap().id(),
        TabId::new(1)
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(1)).unwrap().position(),
        TabPosition::new(1)
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(2)).unwrap().id(),
        TabId::new(2)
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(2)).unwrap().position(),
        TabPosition::new(2)
    );

    // Move active tab (position 2, ID 2) to right, which wraps to position 0 and rotates the
    // others right by one (IDs stay stable, only positions change)
    screen
        .move_active_tab_to_right(crate::ClientId::new(1))
        .expect("TEST");

    // Verify BTreeMap keys (IDs) remain unchanged
    let after_switch_tab_ids: Vec<TabId> = screen.core.tabs.keys().copied().collect();
    assert_eq!(
        after_switch_tab_ids,
        [0, 1, 2].map(TabId::new),
        "Tab IDs in BTreeMap should remain 0, 1, 2 after switch"
    );

    // Verify IDs remain stable but positions rotate
    // Tab 0: was at position 0, rotated to position 1
    assert_eq!(
        screen.core.tabs.get(&TabId::new(0)).unwrap().id(),
        TabId::new(0),
        "Tab with ID 0 should still have ID 0"
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(0)).unwrap().position(),
        TabPosition::new(1),
        "Tab with ID 0 should now be at position 1"
    );

    // Tab 1: was at position 1, rotated to position 2
    assert_eq!(
        screen.core.tabs.get(&TabId::new(1)).unwrap().id(),
        TabId::new(1),
        "Tab with ID 1 should still have ID 1"
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(1)).unwrap().position(),
        TabPosition::new(2),
        "Tab with ID 1 should now be at position 2"
    );

    // Tab 2: was at position 2, rotated over the edge to position 0
    assert_eq!(
        screen.core.tabs.get(&TabId::new(2)).unwrap().id(),
        TabId::new(2),
        "Tab with ID 2 should still have ID 2"
    );
    assert_eq!(
        screen.core.tabs.get(&TabId::new(2)).unwrap().position(),
        TabPosition::new(0),
        "Tab with ID 2 should now be at position 0"
    );

    // Verify that lookup by position works correctly after the rotation
    let tab_at_pos_0 = screen
        .core
        .tabs
        .values()
        .find(|t| t.position() == TabPosition::new(0))
        .unwrap();
    assert_eq!(
        tab_at_pos_0.id(),
        TabId::new(2),
        "Tab at position 0 should have ID 2"
    );

    let tab_at_pos_1 = screen
        .core
        .tabs
        .values()
        .find(|t| t.position() == TabPosition::new(1))
        .unwrap();
    assert_eq!(
        tab_at_pos_1.id(),
        TabId::new(0),
        "Tab at position 1 should have ID 0"
    );

    let tab_at_pos_2 = screen
        .core
        .tabs
        .values()
        .find(|t| t.position() == TabPosition::new(2))
        .unwrap();
    assert_eq!(
        tab_at_pos_2.id(),
        TabId::new(1),
        "Tab at position 2 should have ID 1"
    );
}

#[test]
fn move_focus_right_at_right_screen_edge_changes_tab() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    new_tab(&mut screen, 3, TabId::new(3));
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    screen
        .move_focus_right_or_next_tab(crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab switched to next"
    );
}

#[test]
pub fn toggle_to_previous_tab_simple() {
    let position_and_size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(position_and_size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    new_tab(&mut screen, 2, TabId::new(2));
    screen
        .go_to_tab(TabNumber::new(1), crate::ClientId::new(1))
        .expect("TEST");
    screen
        .go_to_tab(TabNumber::new(2), crate::ClientId::new(1))
        .expect("TEST");

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab toggler to previous tab"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab toggler to previous tab"
    );
}

#[test]
pub fn toggle_to_previous_tab_create_tabs_only() {
    let position_and_size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(position_and_size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));

    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1].map(TabId::new),
        "Tab history is invalid"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab toggler to previous tab"
    );
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 2].map(TabId::new),
        "Tab history is invalid"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab toggler to previous tab"
    );
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1].map(TabId::new),
        "Tab history is invalid"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab toggler to previous tab"
    );
}

#[test]
pub fn toggle_to_previous_tab_delete() {
    let position_and_size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(position_and_size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    new_tab(&mut screen, 4, TabId::new(3));

    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1, 2].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(3),
        "Active tab toggler to previous tab"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1, 3].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab toggler to previous tab"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1, 2].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(3),
        "Active tab toggler to previous tab"
    );

    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 1, 3].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab toggler to previous tab"
    );
    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 3, 2].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab toggler to previous tab"
    );

    screen
        .close_tab(crate::ClientId::new(1), &mut None)
        .expect("TEST");
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 3].map(TabId::new),
        "Tab history is invalid"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1),
        "Active tab toggler to previous tab"
    );

    screen.toggle_tab(crate::ClientId::new(1)).expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(2),
        "Active tab toggler to previous tab"
    );
    assert_eq!(
        screen.core.tab_history.get(&ClientId::new(1)).unwrap(),
        &[0, 2].map(TabId::new),
        "Tab history is invalid"
    );
}

#[test]
fn switch_to_tab_with_fullscreen() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(1));
    {
        let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
        active_tab
            .new_pane(
                PaneId::Terminal(crate::TerminalId::new(2)),
                None,
                None,
                false,
                true,
                NewPanePlacement::default(),
                Some(crate::ClientId::new(1)),
                None,
            )
            .unwrap();
        active_tab.toggle_active_pane_fullscreen(crate::ClientId::new(1));
    }
    new_tab(&mut screen, 2, TabId::new(2));

    screen
        .switch_tab_prev(None, true, crate::ClientId::new(1))
        .expect("TEST");

    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(0),
        "Active tab switched to previous"
    );
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .get_active_pane_id(crate::ClientId::new(1))
            .unwrap(),
        PaneId::Terminal(crate::TerminalId::new(2)),
        "Active pane is still the fullscreen pane"
    );
}

#[test]
fn update_screen_pixel_dimensions() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    let initial_pixel_dimensions = screen.core.pixel_dimensions;
    screen.update_pixel_dimensions(
        crate::ClientId::new(1),
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(SizeInPixels {
                height: 10,
                width: 5,
            }),
            text_area_size: None,
        },
    );
    let pixel_dimensions_after_first_update = screen.core.pixel_dimensions;
    screen.update_pixel_dimensions(
        crate::ClientId::new(1),
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: Some(SizeInPixels {
                height: 100,
                width: 50,
            }),
        },
    );
    let pixel_dimensions_after_second_update = screen.core.pixel_dimensions;
    screen.update_pixel_dimensions(
        crate::ClientId::new(1),
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: None,
        },
    );
    let pixel_dimensions_after_third_update = screen.core.pixel_dimensions;
    assert_eq!(
        initial_pixel_dimensions,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: None
        },
        "Initial pixel dimensions empty"
    );
    assert_eq!(
        pixel_dimensions_after_first_update,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(SizeInPixels {
                height: 10,
                width: 5
            }),
            text_area_size: None
        },
        "character_cell_size updated properly",
    );
    assert_eq!(
        pixel_dimensions_after_second_update,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(SizeInPixels {
                height: 10,
                width: 5
            }),
            text_area_size: Some(SizeInPixels {
                height: 100,
                width: 50,
            }),
        },
        "text_area_size updated properly without overriding character_cell_size",
    );
    assert_eq!(
        pixel_dimensions_after_third_update,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(SizeInPixels {
                height: 10,
                width: 5
            }),
            text_area_size: Some(SizeInPixels {
                height: 100,
                width: 50,
            }),
        },
        "empty update does not delete existing data",
    );
}

#[test]
fn character_cell_size_is_derived_from_the_reporting_client_size() {
    let size = Size { cols: 80, rows: 20 };
    let mut screen = create_new_screen(size, true, true);
    let client_id = ClientId::new(2);
    screen
        .set_client_size(
            client_id,
            Size {
                cols: 100,
                rows: 50,
            },
        )
        .unwrap();

    screen.update_pixel_dimensions(
        client_id,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: Some(SizeInPixels {
                height: 1050,
                width: 900,
            }),
        },
    );

    assert_eq!(
        *screen.core.character_cell_size.borrow(),
        Some(SizeInPixels {
            height: 21,
            width: 9
        }),
        "The reported text area is divided by the grid size of the client that reported it"
    );
}

#[test]
fn invalid_pixel_reports_never_publish_zero_sized_cells() {
    let client = ClientId::new(1);
    let size = Size { cols: 80, rows: 20 };
    let valid_cell = SizeInPixels {
        height: 20,
        width: 10,
    };
    for direct in [true, false] {
        for invalid in [
            SizeInPixels {
                height: 0,
                width: 1000,
            },
            SizeInPixels {
                height: 400,
                width: 0,
            },
            SizeInPixels {
                height: 0,
                width: 0,
            },
            SizeInPixels {
                height: 1,
                width: 1,
            },
        ] {
            if direct && invalid.height == 1 && invalid.width == 1 {
                continue; // A directly reported one-pixel cell is valid.
            }
            let report = |dimensions| PixelDimensions {
                text_area_grid_size: None,
                character_cell_size: direct.then_some(dimensions),
                text_area_size: (!direct).then_some(dimensions),
            };
            let mut screen = create_new_screen(size, true, true);
            screen.set_client_size(client, size).unwrap();
            assert!(!screen.update_pixel_dimensions(client, report(invalid)));
            assert_eq!(*screen.core.character_cell_size.borrow(), None);

            let valid_report = if direct {
                valid_cell
            } else {
                SizeInPixels {
                    height: 400,
                    width: 800,
                }
            };
            assert!(screen.update_pixel_dimensions(client, report(valid_report)));
            assert_eq!(*screen.core.character_cell_size.borrow(), Some(valid_cell));
            assert!(!screen.update_pixel_dimensions(client, report(invalid)));
            assert_eq!(*screen.core.character_cell_size.borrow(), Some(valid_cell));
        }
    }
}

#[test]
fn character_cell_size_is_not_derived_for_a_client_of_unknown_size() {
    let size = Size { cols: 80, rows: 20 };
    let mut screen = create_new_screen(size, true, true);

    screen.update_pixel_dimensions(
        crate::ClientId::new(2),
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: Some(SizeInPixels {
                height: 1050,
                width: 900,
            }),
        },
    );

    assert_eq!(
        *screen.core.character_cell_size.borrow(),
        None,
        "Without the reporting client's grid size the pixel report cannot be interpreted"
    );
}

#[test]
fn attach_after_first_tab_closed() {
    // ensure https://github.com/zellij-org/zellij/issues/1645 is fixed
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    {
        let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
        active_tab
            .new_pane(
                PaneId::Terminal(crate::TerminalId::new(2)),
                None,
                None,
                false,
                true,
                NewPanePlacement::default(),
                Some(crate::ClientId::new(1)),
                None,
            )
            .unwrap();
        active_tab.toggle_active_pane_fullscreen(crate::ClientId::new(1));
    }
    new_tab(&mut screen, 2, TabId::new(1));

    screen.close_tab_by_id(TabId::new(0)).expect("TEST");
    screen.remove_client(crate::ClientId::new(1)).expect("TEST");
    screen.add_client(crate::ClientId::new(1)).expect("TEST");
}

#[test]
fn layout_metadata_lists_tabs_in_position_order() {
    // Tabs are keyed by creation id, but a user who reorders them expects a
    // dumped or resurrected layout to come back in the order they arranged.
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .expect("TEST")
        .set_name("first".to_string());
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .expect("TEST")
        .set_name("second".to_string());
    new_tab(&mut screen, 3, TabId::new(2));
    screen
        .core
        .tabs
        .get_mut(&TabId::new(2))
        .expect("TEST")
        .set_name("third".to_string());

    // the active tab is the third one; moving it left makes the positions
    // first, third, second while the ids stay 0, 1, 2
    screen
        .move_active_tab_to_left(crate::ClientId::new(1))
        .expect("TEST");
    assert_eq!(
        screen
            .get_active_tab(crate::ClientId::new(1))
            .unwrap()
            .position(),
        TabPosition::new(1)
    );

    let layout_metadata = screen.get_layout_metadata(None, None).to_layout_metadata();
    let tab_names: Vec<Option<String>> = layout_metadata
        .tabs
        .iter()
        .map(|tab| tab.name.clone())
        .collect();
    assert_eq!(
        tab_names,
        vec![
            Some("first".to_string()),
            Some("third".to_string()),
            Some("second".to_string()),
        ],
        "the dumped layout should follow tab positions, not creation order"
    );
}

#[test]
fn deferred_numbered_switch_and_new_tab_follow_request_order() {
    use super::paneless_plugins::{Harness, CLIENT};
    use crate::screen::thread_main::{process_instruction, EventLoopState};

    let open = |focus| {
        ScreenInstruction::NewTab(Box::new(NewTabRequest {
            cwd: None,
            default_shell: None,
            layout: Some(TiledPaneLayout::default()),
            floating_panes_layout: vec![],
            tab_name: None,
            swap_layouts: (None, None),
            initial_panes: None,
            block_on_first_terminal: false,
            should_change_focus_to_new_tab: focus,
            client_id: CLIENT,
            completion_tx: None,
        }))
    };
    let land = |index: usize, focus| {
        ScreenInstruction::ApplyLayout(Box::new(ApplyLayoutRequest {
            layout: TiledPaneLayout::default(),
            floating_panes_layout: vec![],
            new_pane_pids: vec![(TerminalId::new(index as u32 + 1), None)],
            new_floating_pane_pids: vec![],
            adopted_terminals: vec![],
            new_plugin_ids: HashMap::new(),
            tab_id: TabId::new(index),
            should_change_focus_to_new_tab: focus,
            client_id: CLIENT,
            completion_tx: None,
            blocking_terminal: None,
        }))
    };
    let switch = || ScreenInstruction::GoToTab {
        tab: TabTarget::Number(TabNumber::new(1)),
        client: Some(CLIENT),
        completion: None,
    };
    let failed = ScreenInstruction::LayoutSpawnFailed(TabId::new(3), None);
    let focus_second = ScreenInstruction::FocusPaneWithId(
        PaneId::Terminal(TerminalId::new(2)),
        false,
        false,
        CLIENT,
        None,
    );
    let background = || land(2, false);
    let foreground = || land(3, true);
    for (case, requests, layouts, expected) in [
        (
            "foreground",
            vec![switch(), open(true)],
            [background(), foreground()],
            3,
        ),
        (
            "lands early",
            vec![switch(), open(true)],
            [foreground(), background()],
            3,
        ),
        (
            "switch last",
            vec![open(true), switch()],
            [background(), foreground()],
            0,
        ),
        (
            "focus last",
            vec![switch(), open(true), focus_second],
            [background(), foreground()],
            1,
        ),
        (
            "background",
            vec![switch(), open(false)],
            [background(), land(3, false)],
            0,
        ),
        (
            "failed",
            vec![switch(), open(true)],
            [background(), failed],
            0,
        ),
    ] {
        let mut harness = Harness::new();
        let screen = &mut harness.screen;
        new_tab(screen, 2, TabId::new(1));
        let mut state = EventLoopState::default();
        for instruction in [open(false)].into_iter().chain(requests) {
            assert!(process_instruction(screen, &mut state, instruction)
                .unwrap()
                .is_continue());
        }
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1), "{case}");
        for instruction in layouts {
            assert!(process_instruction(screen, &mut state, instruction)
                .unwrap()
                .is_continue());
        }
        assert_eq!(
            screen.core.active_tab_ids[&CLIENT],
            TabId::new(expected),
            "{case}"
        );
        assert_eq!(
            screen.get_active_pane_id(&CLIENT),
            Some(PaneId::Terminal(TerminalId::new(expected as u32 + 1))),
            "{case}"
        );
    }
}

#[test]
fn deferred_pane_focus_survives_automatic_tab_focus() {
    use super::paneless_plugins::{answer, completion, Harness, CLIENT};

    let original = TabId::new(0);
    let target = PaneId::Terminal(TerminalId::new(1));
    for count in [1, 2] {
        let mut harness = Harness::new();
        let screen = &mut harness.screen;
        let pending = &mut harness.pending;
        for index in 1..=count {
            screen
                .new_tab(TabId::new(index), (vec![], vec![]), None, Some(CLIENT))
                .unwrap();
        }
        let (done, mut reply) = completion();
        screen
            .focus_pane_by_request(target, false, false, CLIENT, Some(done), pending)
            .unwrap();
        for index in 1..=count {
            assert!(matches!(
                reply.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            screen
                .land_layout(
                    TiledPaneLayout::default(),
                    vec![],
                    vec![(TerminalId::new(index as u32 + 1), None)],
                    vec![],
                    vec![],
                    HashMap::new(),
                    TabId::new(index),
                    index == 1,
                    CLIENT,
                    None,
                    None,
                    pending,
                )
                .unwrap();
            if index < count {
                assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
            }
        }
        assert_eq!(answer(reply).error_message, None);
        assert_eq!(
            screen.core.active_tab_ids[&CLIENT], original,
            "{count} layouts"
        );
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(target));
    }
}

#[test]
fn a_tab_number_queued_while_a_tab_loads_keeps_its_position() {
    let mut mock_screen = MockScreen::new(Size { cols: 80, rows: 24 });
    let screen_thread = mock_screen.run(None, vec![]);
    let client_id = mock_screen.main_client_id;
    // These instructions share a FIFO: the switch arrives before the new tab's layout.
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
        .send(ScreenInstruction::GoToTab {
            tab: TabTarget::Number(TabNumber::new(1)),
            client: Some(client_id),
            completion: None,
        })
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
    let (response_tx, response_rx) = crossbeam::channel::bounded(1);
    mock_screen
        .to_screen
        .send(ScreenInstruction::GetCurrentTabInfo {
            client_id,
            response_channel: response_tx,
        })
        .unwrap();
    let focused = response_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the screen processed the layout and query")
        .expect("a focused tab");
    mock_screen.teardown(vec![screen_thread]);
    assert_eq!(focused.tab_id, TabId::new(0));
    assert_eq!(focused.position, TabPosition::new(0));
}

/// A client `reconcile_client_tabs` re-homes must land in a tab that has been told it is on
/// screen and sized for it - the destination can be a tab nobody was looking at, whose plugins
/// are still holding the `visible(false)` they were given when its last client left, and nothing
/// short of a tab switch would correct that afterwards.
///
/// It must also keep the mode it was in: it was stranded mid-session, not re-attached.
#[test]
fn a_reconciled_client_lands_in_a_tab_that_knows_it_is_visible() {
    let mut screen = create_fixed_size_screen();
    let client_2 = crate::ClientId::new(2);
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    new_tab(&mut screen, 3, TabId::new(2));
    screen.add_client(client_2).expect("TEST");
    screen
        .change_mode(InputMode::Locked, None, client_2)
        .expect("TEST");
    // The tab client 2 last saw. Nobody is on it, so it is off screen.
    screen
        .core
        .tab_history
        .insert(client_2, vec![TabId::new(0)]);
    let closing = *screen.core.active_tab_ids.get(&client_2).expect("TEST");
    // Stranded: the tab no longer counts client 2 among its connected clients, while
    // `active_tab_ids` still names it - so `drain_connected_clients` will not hand it over and
    // only `reconcile_client_tabs` can see it.
    screen
        .core
        .tabs
        .get_mut(&closing)
        .expect("TEST")
        .remove_client(client_2);
    assert!(
        !screen
            .core
            .tabs
            .get(&TabId::new(0))
            .expect("TEST")
            .is_visible(),
        "precondition: nobody is looking at tab 0",
    );

    screen.close_tab_by_id(closing).expect("TEST");

    assert_eq!(
        screen.core.active_tab_ids.get(&client_2),
        Some(&TabId::new(0)),
        "client 2 was re-homed onto the tab it last saw",
    );
    assert!(
        screen
            .core
            .tabs
            .get(&TabId::new(0))
            .expect("TEST")
            .is_visible(),
        "the tab it landed in was told it is on screen",
    );
    assert_eq!(
        screen.get_client_input_mode(client_2),
        Some(InputMode::Locked),
        "re-homing is not a re-attach: the client keeps the mode it was in",
    );
}

/// Asks `screen` for the rename and returns the error its requester is answered with.
fn rename_session(
    screen: &mut Screen,
    name: &yinz_types::internal_ids::SessionName,
    client: ClientId,
) -> Option<String> {
    let (completion, answered) = super::paneless_plugins::completion();
    screen
        .rename_session(name.clone(), client, Some(completion))
        .unwrap();
    let result = super::paneless_plugins::answer(answered);
    assert_eq!(result.exit_status, result.error_message.as_ref().map(|_| 1));
    result.error_message
}

#[test]
fn rename_session_rejects_unlisted_socket_cache_and_lookup_errors_without_mutation() {
    use std::os::unix::net::UnixListener;
    use yinz_types::internal_ids::SessionName;
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    let client = ClientId::new(1);
    let old: SessionName = format!("rename-old-{}", uuid::Uuid::new_v4()).into();
    screen.core.session_name = old.clone();
    std::fs::create_dir_all(test_context().paths.socket_dir()).unwrap();
    let old_socket = test_context().paths.socket_dir().to_path_buf().join(&old);
    let ownership = std::sync::Arc::new(
        yinz_ipc::session_ownership::SessionOwnership::acquire(&old_socket)
            .unwrap()
            .unwrap(),
    );
    let _old = ownership.bind().unwrap();
    screen.core.bus.senders.session_ownership = Some(std::sync::Arc::downgrade(&ownership));
    let cache = test_context().paths.session_info_folder(&old);
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("sentinel"), "old").unwrap();
    let target: SessionName = format!("rename-target-{}", uuid::Uuid::new_v4()).into();
    let target_socket = test_context()
        .paths
        .socket_dir()
        .to_path_buf()
        .join(&target);
    let target_cache = test_context().paths.session_info_folder(&target);
    let destination_claim = yinz_ipc::session_ownership::SessionOwnership::acquire(&target_socket)
        .unwrap()
        .unwrap();
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(!target_socket.exists());
    drop(destination_claim);
    let _target = UnixListener::bind(&target_socket).unwrap();
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(target_socket.exists());
    std::fs::remove_file(&target_socket).unwrap();
    std::fs::create_dir_all(&target_cache).unwrap();
    std::fs::write(target_cache.join("sentinel"), "target").unwrap();
    drop(UnixListener::bind(&target_socket).unwrap());
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(yinz_ipc::consts::ipc_connect(&old_socket).is_ok());
    assert_eq!(
        std::fs::read_to_string(target_cache.join("sentinel")).unwrap(),
        "target"
    );
    std::fs::remove_dir_all(&target_cache).unwrap();
    // A self-referential link produces ELOOP instead of an absent path.
    std::os::unix::fs::symlink(&target_socket, &target_socket).unwrap();
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    std::fs::remove_file(&target_socket).unwrap();
    std::os::unix::fs::symlink(&target_cache, &target_cache).unwrap();
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(rename_session(&mut screen, &old, client).is_none());
    assert_eq!(
        std::fs::read_to_string(cache.join("sentinel")).unwrap(),
        "old"
    );
    assert!(old_socket.exists());
    std::fs::remove_file(&target_cache).unwrap();
    std::fs::remove_file(&old_socket).unwrap();
    let epoch = yinz_bus::native_update::ReceiptEpoch::new();
    screen.transfer.native_epoch = Some(epoch.clone());
    let budget = provisional_test_budget();
    screen.transfer.native_capture = Some(budget.clone());
    let pane = PaneId::Terminal(TerminalId::new(1));
    let terminal = screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .get_terminal_mut(pane)
        .unwrap();
    terminal.set_provisional_text_budget(Some(budget));
    terminal.handle_pty_bytes(b"before\x1b[?2026h\x1b[Hunfinished".to_vec());
    let mut remaining = yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT;
    assert!(terminal
        .provisional_text(0..12, 3, &mut remaining)
        .is_some());
    // Fail after moving the checkpoint: the missing source socket forces rollback.
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(!epoch.live());
    assert!(screen.transfer.native_epoch.is_none());
    assert!(screen.transfer.native_capture.is_none());
    let tab = &screen.core.tabs[&TabId::new(0)];
    let mut remaining = yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT;
    assert!(tab.get_pane_with_id(pane).unwrap().is_mid_frame());
    assert!(tab
        .get_terminal(pane)
        .unwrap()
        .provisional_text(0..12, 3, &mut remaining)
        .is_none());
    assert_eq!(
        std::fs::read_to_string(cache.join("sentinel")).unwrap(),
        "old"
    );
    assert!(!target_cache.exists());
    assert!(
        yinz_ipc::session_ownership::SessionOwnership::acquire(&old_socket)
            .unwrap()
            .is_none()
    );
    assert!(
        yinz_ipc::session_ownership::SessionOwnership::acquire(&target_socket)
            .unwrap()
            .is_some()
    );
    std::fs::remove_dir_all(cache).unwrap();
}

#[test]
fn rename_session_reclaims_stale_destination_despite_cached_live_entry() {
    use yinz_ipc::session_ownership::SessionOwnership;
    use yinz_types::internal_ids::SessionName;
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    let client = ClientId::new(1);
    let old: SessionName = format!("rename-old-{}", uuid::Uuid::new_v4()).into();
    let target: SessionName = format!("rename-stale-{}", uuid::Uuid::new_v4()).into();
    screen.core.session_name = old.clone();
    std::fs::create_dir_all(test_context().paths.socket_dir()).unwrap();
    let old_socket = test_context().paths.socket_dir().to_path_buf().join(&old);
    let target_socket = test_context()
        .paths
        .socket_dir()
        .to_path_buf()
        .join(&target);
    let ownership = std::sync::Arc::new(SessionOwnership::acquire(&old_socket).unwrap().unwrap());
    let _listener = ownership.bind().unwrap();
    let cache = test_context().paths.session_info_folder(&old);
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("sentinel"), "preserved").unwrap();
    drop(std::os::unix::net::UnixListener::bind(&target_socket).unwrap());
    // Without a claim, even a stale socket must be left alone.
    assert!(rename_session(&mut screen, &target, client).is_some());
    assert_eq!(screen.core.session_name, old);
    assert!(target_socket.exists());
    screen.core.bus.senders.session_ownership = Some(std::sync::Arc::downgrade(&ownership));
    screen.core.peer_sessions_cache.insert(
        target.clone(),
        yinz_types::data::SessionInfo::new(target.clone()),
    );
    assert!(rename_session(&mut screen, &target, client).is_none());
    assert_eq!(screen.core.session_name, target);
    assert!(!old_socket.exists());
    assert!(yinz_ipc::consts::ipc_connect(&target_socket).is_ok());
    assert_eq!(
        std::fs::read_to_string(
            test_context()
                .paths
                .session_info_folder(&target)
                .join("sentinel")
        )
        .unwrap(),
        "preserved"
    );
    assert!(SessionOwnership::acquire(&target_socket).unwrap().is_none());
    std::fs::remove_dir_all(test_context().paths.session_info_folder(&target)).unwrap();
}

#[test]
fn reconnect_preserves_focus_in_an_inactive_tab() {
    let first = crate::ClientId::new(1);
    let returning = crate::ClientId::new(3);
    let pane = PaneId::Terminal(crate::TerminalId::new(2));
    for mirrored in [false, true] {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, true, true);
        screen.core.session_is_mirrored = mirrored;
        new_tab(&mut screen, 1, TabId::new(0));
        add_pane_to_tab(&mut screen, TabId::new(0), pane, false);
        if mirrored {
            screen.add_client(crate::ClientId::new(2)).unwrap();
        }
        let clients = if mirrored {
            vec![first, crate::ClientId::new(2)]
        } else {
            vec![first]
        };
        for client in &clients {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .focus_pane_with_id(pane, false, false, *client)
                .unwrap();
        }
        new_tab(&mut screen, 3, TabId::new(1));
        assert!(screen.core.tabs[&TabId::new(0)].has_no_connected_clients());
        for client in clients {
            screen.remove_client(client).unwrap();
        }
        screen.add_client(returning).unwrap();
        screen.go_to_tab(TabNumber::new(1), returning).unwrap();
        assert_eq!(screen.get_active_pane_id(&returning), Some(pane));
    }
}

#[test]
fn an_editor_with_no_active_pane_to_replace_is_not_placed() {
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 20,
        },
        true,
        true,
    );
    new_tab(&mut screen, 1, TabId::new(1));
    let editor = PaneId::Terminal(crate::TerminalId::new(4));
    let tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    // No pane in this tab is focused for client 2.
    tab.replace_active_pane_with_editor_pane(editor, crate::ClientId::new(2))
        .expect_err("there is no pane to replace, so the caller must forget the editor");
    assert!(!tab.get_all_pane_ids().contains(&editor));
}

/// Selectors of another session keep a tab's incarnation, because its ID can go to a later tab.
#[test]
fn tab_info_incarnation_changes_when_a_tab_id_is_reused() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client = crate::ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);
    let seen = |screen: &Screen, id| {
        let tabs = screen.collect_tab_list(client).unwrap();
        let tab = tabs.into_iter().find(|tab| tab.tab_id == id).unwrap();
        let listed = serde_json::to_value(screen.collect_pane_list(true).unwrap()).unwrap();
        let pane = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|pane| pane["tab_id"] == serde_json::to_value(id).unwrap())
            .unwrap();
        let incarnation = tab.incarnation.expect("a live tab has an incarnation");
        assert_eq!(pane["tab_incarnation"], incarnation.as_str());
        incarnation
    };
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    let kept = seen(&screen, TabId::new(0));
    let closed = seen(&screen, TabId::new(1));
    assert_ne!(kept, closed);
    let reported = screen.generate_and_report_tab_state().unwrap();
    assert_eq!(
        reported[1].incarnation.as_ref(),
        Some(&closed),
        "session metadata carries the same value"
    );
    // A constant value, so it never counts as a tab update by itself.
    assert_eq!(screen.generate_and_report_tab_state().unwrap(), reported);

    screen.close_tab(client, &mut None).unwrap();
    let reused = screen.get_new_tab_id();
    assert_eq!(reused, TabId::new(1));
    new_tab(&mut screen, 3, reused);
    assert_ne!(seen(&screen, reused), closed);
    assert_eq!(seen(&screen, TabId::new(0)), kept);
}

#[test]
fn moving_past_a_fullscreen_edge_enters_the_nearest_pane_of_the_adjacent_tab() {
    let mut screen = create_new_screen(
        Size {
            cols: 120,
            rows: 24,
        },
        true,
        true,
    );
    let client = ClientId::new(1);
    let terminal = |n| PaneId::Terminal(TerminalId::new(n));
    for (tab, left) in [(1, 1), (2, 3)] {
        new_tab(&mut screen, left, TabId::new(tab));
        let active = screen.get_active_tab_mut(client).unwrap();
        active
            .new_pane(
                terminal(left + 1),
                None,
                None,
                false,
                true,
                NewPanePlacement::default(),
                Some(client),
                None,
            )
            .unwrap();
        assert!(active.move_focus_left(client).unwrap());
        assert_eq!(active.get_active_pane_id(client), Some(terminal(left)));
    }
    let active = screen.get_active_tab_mut(client).unwrap();
    active.toggle_active_pane_fullscreen(client);
    assert_eq!(active.fullscreen_pane_id(), Some(terminal(3)));

    screen.move_focus_left_or_previous_tab(client).unwrap();
    assert_eq!(screen.get_active_pane_id(&client), Some(terminal(2)));
    screen.move_focus_right_or_next_tab(client).unwrap();
    assert_eq!(screen.get_active_pane_id(&client), Some(terminal(3)));
    assert_eq!(
        screen.get_active_tab(client).unwrap().fullscreen_pane_id(),
        Some(terminal(3))
    );
}

#[test]
fn status_segment_targets_follow_the_active_tab_without_state_subscribers() {
    use yinz_types::data::StatusTarget::{Pane, Session, Tab};
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let client = ClientId::new(1);
    let targets = screen.core.bus.senders.session.status_targets.clone();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    let expected = |tab, terminal| -> std::collections::BTreeSet<yinz_types::data::StatusTarget> {
        [
            Session,
            Tab(TabId::new(tab)),
            Pane(PaneId::Terminal(TerminalId::new(terminal))),
        ]
        .into()
    };
    let original = targets.read()[&client].clone();
    assert_eq!(original.targets, expected(1, 2));
    screen.switch_tab_prev(None, true, client).unwrap();
    assert_eq!(targets.read()[&client].targets, expected(0, 1));
    screen.switch_tab_next(None, true, client).unwrap();
    assert_eq!(targets.read()[&client], original);
    screen.close_tab(client, &mut None).unwrap();
    let reused = screen.get_new_tab_id();
    assert_eq!(reused, TabId::new(1));
    new_tab(&mut screen, 3, reused);
    let replacement = targets.read()[&client].clone();
    assert_eq!(replacement.targets, expected(1, 3));
    assert_ne!(replacement.tab_incarnation, original.tab_incarnation);
}
