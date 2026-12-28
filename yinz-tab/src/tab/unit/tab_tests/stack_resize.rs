use super::*;
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;

type Change = fn(&mut Tab);

/// Three panes in one stack: the stack cannot be laid out in fewer than three rows.
fn three_pane_stack() -> TiledPaneLayout {
    TiledPaneLayout {
        children_are_stacked: true,
        children: vec![
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    }
}

fn tab_with_a_three_pane_stack(size: Size) -> Tab {
    let initial_layout = TiledPaneLayout {
        children: vec![three_pane_stack()],
        ..Default::default()
    };
    create_new_tab_with_layout(size, initial_layout)
}

#[test]
fn a_stack_short_on_rows_cannot_take_space_from_the_status_bar() {
    let size = |rows| Size { cols: 80, rows };
    let layout = TiledPaneLayout {
        children: vec![
            three_pane_stack(),
            TiledPaneLayout {
                split_size: Some(SplitSize::Fixed(2)),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(size(20), layout);
    let before = tiled_pane_geoms(&tab);
    assert_eq!(before.len(), 4);
    let &(bar, status) = before.iter().find(|(_, geom)| !geom.is_stacked()).unwrap();
    assert_eq!((status.y, status.rows.as_usize()), (18, 2));
    tab.set_pane_selectable(bar, false);
    // The two titles and the expanded pane need three rows above the bar.
    tab.tiled_panes.resize(size(4)).unwrap();
    assert_eq!(tiled_pane_geoms(&tab), before);

    // The next feasible resize has to move the bar with the stack.
    tab.tiled_panes.resize(size(8)).unwrap();
    let status = tab.get_pane_with_id(bar).unwrap().current_geom();
    assert_eq!((status.y, status.rows.as_usize()), (6, 2));
    for (id, pane) in tiled_pane_geoms(&tab) {
        if id != bar {
            assert!(pane.is_stacked());
            assert!(pane.y + pane.rows.as_usize() <= status.y);
        }
    }
}

#[test]
fn a_resize_a_stack_cannot_fit_leaves_the_panes_where_they_were() {
    let size = Size { cols: 80, rows: 20 };
    let mut tab = tab_with_a_three_pane_stack(size);
    let before = tiled_pane_geoms(&tab);
    assert_eq!(
        before.len(),
        3,
        "the layout should have produced three panes"
    );
    assert!(
        before.iter().all(|(_, geom)| geom.is_stacked()),
        "every pane should be a member of the stack"
    );

    tab.tiled_panes.resize(Size { cols: 80, rows: 2 }).unwrap();

    assert_eq!(
        tiled_pane_geoms(&tab),
        before,
        "a refused layout must not move or resize any pane"
    );
    let viewport = tab.viewport.get();
    let display_area = tab.display_area.get();
    assert_eq!(
        display_area.rows, 2,
        "the display area describes the screen"
    );
    assert_eq!(
        viewport.rows, display_area.rows,
        "the viewport keeps tracking the display area even when the panes could not follow"
    );
}

#[test]
fn a_resize_after_a_refused_one_lays_the_stack_out_in_the_new_size() {
    let size = Size { cols: 80, rows: 20 };
    let mut tab = tab_with_a_three_pane_stack(size);

    tab.tiled_panes.resize(Size { cols: 80, rows: 2 }).unwrap();
    tab.tiled_panes.resize(Size { cols: 80, rows: 10 }).unwrap();

    let after = tiled_pane_geoms(&tab);
    let stack_rows: usize = after.iter().map(|(_, geom)| geom.rows.as_usize()).sum();
    assert_eq!(stack_rows, 10, "the stack fills the ten rows it was given");
    let viewport = tab.viewport.get();
    assert_eq!(
        viewport.rows, 10,
        "the viewport must not carry the refused resize's delta into the next one"
    );
    assert_eq!(tab.display_area.get().rows, 10);
}

#[test]
fn increasing_a_stack_never_combines_more_members_than_rows() {
    let display = Size { cols: 80, rows: 24 };
    let stack = TiledPaneLayout {
        children_are_stacked: true,
        children: vec![TiledPaneLayout::default(); 13],
        ..Default::default()
    };
    let layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![stack.clone(), stack],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(display, layout);
    let focused = tab.get_active_pane_id(CLIENT).unwrap();
    // The first increase has room to grow. The second tries to stack
    // the two columns, which would leave no row for the active pane.
    for _ in 0..2 {
        resize_undirected(&mut tab, Resize::Increase);
        if tab.is_fullscreen_active() {
            tab.unset_fullscreen();
        }
        let panes = tiled_pane_geoms(&tab);
        assert_eq!(panes.len(), 26);
        assert!(panes.iter().all(|(_, g)| g.rows.as_usize() > 0));
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(focused));
        assert_panes_tile_the_whole_display(&tab, display);
    }
}

#[test]
fn a_split_must_leave_room_for_the_stack_titles_and_the_expanded_pane() {
    use crate::pty::PtyInstruction;
    use yinz_types::pane_size::MIN_TERMINAL_HEIGHT;

    // Two title rows stay with the existing stack. An odd extra row goes
    // to the new pane, so the shorter half must already fit both titles.
    let minimum = 2 * (MIN_TERMINAL_HEIGHT + 2);
    for rows in [minimum - 1, minimum, minimum + 1] {
        for by_id in [false, true] {
            let size = Size { cols: 80, rows };
            let mut tab = tab_with_a_three_pane_stack(size);
            let (tx, pty) = unbounded();
            tab.senders.to_pty = Some(SenderWithContext::new(tx));
            let before = state(&tab);
            let active = tab.get_active_pane_id(CLIENT).unwrap();
            let new = terminal(4);
            if by_id {
                tab.horizontal_split_of_pane_id(new, None, None, active, None, None)
                    .unwrap();
            } else {
                tab.horizontal_split(new, None, None, CLIENT, None, None)
                    .unwrap();
            }
            let closed = pty.try_iter().filter(|(instruction, _)| {
                matches!(instruction, PtyInstruction::ClosePane(pane, _) if *pane == new)
            }).count();
            assert_eq!(closed, usize::from(rows < minimum), "{rows}, {by_id}");
            if rows < minimum {
                assert_eq!(state(&tab), before);
                assert_eq!(tab.get_active_pane_id(CLIENT), Some(active));
            } else {
                assert!(tab.has_pane_with_pid(&new));
                assert!(tiled_pane_geoms(&tab).iter().all(|(_, geom)| {
                    geom.is_collapsed_in_stack() || geom.rows.as_usize() >= MIN_TERMINAL_HEIGHT
                }));
            }
            assert_panes_tile_the_whole_display(&tab, size);
        }
    }
}

const CLIENT: ClientId = TEST_TAB_CLIENT;
const DISPLAY: Size = Size {
    cols: 120,
    rows: 40,
};

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn open(tab: &mut Tab, id: u32, placement: NewPanePlacement) {
    tab.new_pane(
        terminal(id),
        None,
        None,
        false,
        true,
        placement,
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.sync_stacked_pane_list_mode();
}

fn split(direction: Direction) -> NewPanePlacement {
    NewPanePlacement::Tiled {
        direction: Some(direction),
        borderless: None,
    }
}

fn stacked() -> NewPanePlacement {
    NewPanePlacement::Stacked {
        pane_id_to_stack_under: None,
        borderless: None,
    }
}

fn focus(tab: &mut Tab, id: u32) {
    tab.focus_pane_with_id(terminal(id), false, false, CLIENT)
        .unwrap();
    tab.sync_stacked_pane_list_mode();
}

fn resize_undirected(tab: &mut Tab, resize: Resize) {
    tab.resize(CLIENT, ResizeStrategy::new(resize, None))
        .unwrap();
    tab.sync_stacked_pane_list_mode();
}

fn ctrl_scroll(tab: &mut Tab, resize: Resize) {
    let position = Position::new(1, 1);
    let event = match resize {
        Resize::Increase => MouseEvent::new_ctrl_scroll_up_event(position),
        Resize::Decrease => MouseEvent::new_ctrl_scroll_down_event(position),
    };
    tab.handle_mouse_event(&event, CLIENT).unwrap();
    tab.sync_stacked_pane_list_mode();
}

/// Pane 1 on the left. On the right a stack of 2 and 3 above 4 and 5, which are side by side.
fn tab_with_a_stack_beside_a_pane(stack_lists: bool) -> Tab {
    let mut tab = create_new_tab(DISPLAY, true);
    tab.stacked_pane_list.set(stack_lists);
    open(&mut tab, 2, split(Direction::Right));
    open(&mut tab, 3, stacked());
    open(&mut tab, 4, split(Direction::Down));
    open(&mut tab, 5, split(Direction::Right));
    tab
}

/// The geometry of every tiled pane, the members of each stack list, and the fullscreen state.
type State = (Vec<(PaneId, PaneGeom)>, Vec<Vec<PaneId>>, bool);

fn state(tab: &Tab) -> State {
    let mut lists: Vec<_> = tab
        .stack_lists
        .values()
        .map(|list| list.members.clone())
        .collect();
    lists.sort();
    (
        tiled_pane_geoms(tab),
        lists,
        tab.tiled_panes.fullscreen_is_active(),
    )
}

/// Also checks the stack-list members that are not in the grid while the lists are formed.
fn assert_every_pane_is_tiled(tab: &mut Tab, panes: usize) {
    assert_panes_tile_the_whole_display(tab, DISPLAY);
    tab.dissolve_stack_lists_for_classic_mutation();
    assert_eq!(tiled_pane_geoms(tab).len(), panes);
    assert_panes_tile_the_whole_display(tab, DISPLAY);
    tab.sync_stacked_pane_list_mode();
}

#[test]
fn inserting_under_a_focused_pane_keeps_the_classic_stack_and_list_choices() {
    for list in [false, true] {
        let mut tab = create_new_tab(DISPLAY, true);
        tab.stacked_pane_list.set(list);
        let anchor = tab.get_active_pane_id(CLIENT).unwrap();
        let new = terminal(2);
        tab.new_pane(
            new,
            None,
            None,
            false,
            false,
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(anchor),
                borderless: None,
            },
            Some(CLIENT),
            None,
        )
        .unwrap();
        // Classic stacks show the arriving pane with the previous title.
        // A list would suppress the focused pane if the arrival expanded.
        assert_eq!(
            tab.tiled_panes.rendered_pane_ids(),
            [if list { anchor } else { new }]
        );
        assert!(tab.has_pane_with_pid(&anchor));
        assert!(tab.has_pane_with_pid(&new));
        assert_panes_tile_the_whole_display(&tab, DISPLAY);
    }
}

#[test]
fn increasing_a_pane_beside_a_stack_moves_the_whole_stack() {
    for stack_lists in [false, true] {
        for step in [resize_undirected, ctrl_scroll] {
            let mut tab = tab_with_a_stack_beside_a_pane(stack_lists);
            focus(&mut tab, 1);
            let start = state(&tab);

            step(&mut tab, Resize::Increase);
            assert_ne!(state(&tab), start);
            assert_every_pane_is_tiled(&mut tab, 5);

            step(&mut tab, Resize::Decrease);
            assert_eq!(state(&tab), start, "stack lists: {stack_lists}");
        }
    }
}

#[test]
fn a_stacked_resize_survives_a_terminal_resize() {
    let mut tab = tab_with_a_stack_beside_a_pane(false);
    focus(&mut tab, 1);
    resize_undirected(&mut tab, Resize::Increase);
    let larger = Size {
        cols: 130,
        rows: 44,
    };
    tab.resize_whole_tab(larger).unwrap();
    assert_panes_tile_the_whole_display(&tab, larger);
    resize_undirected(&mut tab, Resize::Decrease);
    assert_panes_tile_the_whole_display(&tab, larger);
}

#[test]
fn as_many_decreases_as_increases_return_to_the_start() {
    for stack_lists in [false, true] {
        for focused in 1..=5 {
            for step in [resize_undirected, ctrl_scroll] {
                let mut tab = tab_with_a_stack_beside_a_pane(stack_lists);
                focus(&mut tab, focused);
                let mut states = vec![state(&tab)];
                for _ in 0..12 {
                    step(&mut tab, Resize::Increase);
                    let now = state(&tab);
                    if states.last() == Some(&now) {
                        break;
                    }
                    if !now.2 {
                        assert_every_pane_is_tiled(&mut tab, 5);
                    }
                    states.push(now);
                }
                assert!(states.len() > 2, "pane {focused} grew more than once");
                states.pop();
                for expected in states.into_iter().rev() {
                    step(&mut tab, Resize::Decrease);
                    assert_eq!(
                        state(&tab),
                        expected,
                        "pane {focused}, stack lists: {stack_lists}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_decrease_does_not_restore_the_geometry_of_other_panes() {
    // What happens between the increase and the decrease, and how many panes that leaves.
    let changes: [(&str, Change, usize); 4] = [
        (
            "a pane is closed and another one opened",
            |tab| {
                tab.close_pane(terminal(2), false, None);
                tab.sync_stacked_pane_list_mode();
                open(tab, 4, NewPanePlacement::default());
            },
            3,
        ),
        (
            "a pane is replaced in its place",
            |tab| {
                open(
                    tab,
                    4,
                    NewPanePlacement::InPlace {
                        pane_id_to_replace: Some(terminal(3)),
                        close_replaced_pane: true,
                        borderless: None,
                    },
                )
            },
            3,
        ),
        (
            "a pane is closed",
            |tab| {
                tab.close_pane(terminal(2), false, None);
            },
            2,
        ),
        (
            "a pane is opened",
            |tab| open(tab, 4, NewPanePlacement::default()),
            4,
        ),
    ];
    for stack_lists in [false, true] {
        for (what, change, panes) in &changes {
            for step in [resize_undirected, ctrl_scroll] {
                let mut tab = create_new_tab(DISPLAY, true);
                tab.stacked_pane_list.set(stack_lists);
                open(&mut tab, 2, split(Direction::Right));
                open(&mut tab, 3, split(Direction::Down));
                focus(&mut tab, 1);
                step(&mut tab, Resize::Increase);

                change(&mut tab);
                focus(&mut tab, 1);
                for resize in [Resize::Decrease, Resize::Increase, Resize::Decrease] {
                    step(&mut tab, resize);
                    if !tab.tiled_panes.fullscreen_is_active() {
                        println!("{what}, stack lists: {stack_lists}, {resize:?}");
                        assert_every_pane_is_tiled(&mut tab, *panes);
                    }
                }
            }
        }
    }
}

#[test]
fn a_decrease_does_not_undo_a_later_arrangement() {
    let changes: [(&str, Change); 2] = [
        ("a directed resize", |tab| {
            tab_resize_right(tab, CLIENT);
        }),
        ("a swap", |tab| {
            tab.move_active_pane(CLIENT);
        }),
    ];
    for (what, change) in changes {
        let mut tab = create_new_tab(DISPLAY, true);
        open(&mut tab, 2, split(Direction::Right));
        open(&mut tab, 3, split(Direction::Down));
        open(&mut tab, 4, split(Direction::Right));
        focus(&mut tab, 1);
        let start = state(&tab);
        resize_undirected(&mut tab, Resize::Increase);
        let increased = state(&tab);
        change(&mut tab);
        assert_ne!(state(&tab), increased, "{what}");
        focus(&mut tab, 1);
        resize_undirected(&mut tab, Resize::Decrease);
        assert_ne!(state(&tab), start, "{what}");
        assert_panes_tile_the_whole_display(&tab, DISPLAY);
    }
}

#[test]
fn a_decrease_keeps_the_member_that_was_opened_since() {
    for stack_lists in [false, true] {
        let mut tab = tab_with_a_stack_beside_a_pane(stack_lists);
        focus(&mut tab, 1);
        resize_undirected(&mut tab, Resize::Increase);
        focus(&mut tab, 2);
        focus(&mut tab, 1);
        resize_undirected(&mut tab, Resize::Decrease);
        assert_every_pane_is_tiled(&mut tab, 5);
        tab.dissolve_stack_lists_for_classic_mutation();
        let geoms: HashMap<_, _> = tiled_pane_geoms(&tab).into_iter().collect();
        assert!(geoms[&terminal(2)].is_expanded_in_stack());
        assert!(geoms[&terminal(3)].is_collapsed_in_stack());
    }
}

/// Interleave resizes with changes to the display and which stack members are visible.
/// Keep pane identities independently of the grid. A layout can tile perfectly after
/// silently dropping a pane.
#[hegel::test(test_cases = 160, seed = Some(1319))]
fn mixed_pane_operations_keep_focus_ownership_and_tile_the_terminal(tc: hegel::TestCase) {
    use crate::pty::PtyInstruction;
    use hegel::generators;
    #[derive(Clone, Copy, Debug)]
    enum Step {
        Split(Direction),
        Stack,
        Resize(Resize, Option<Direction>),
        FocusNext,
        Close,
        Swap,
        Terminal(Size),
    }

    let steps = tc.draw(
        generators::vecs(generators::sampled_from(vec![
            Step::Split(Direction::Down),
            Step::Split(Direction::Right),
            Step::Stack,
            Step::Resize(Resize::Increase, None),
            Step::Resize(Resize::Decrease, None),
            Step::Resize(Resize::Increase, Some(Direction::Left)),
            Step::Resize(Resize::Decrease, Some(Direction::Down)),
            Step::FocusNext,
            Step::Close,
            Step::Swap,
            Step::Terminal(Size {
                cols: 151,
                rows: 53,
            }),
            Step::Terminal(DISPLAY),
        ]))
        .min_size(1)
        .max_size(24),
    );
    for lists in [false, true] {
        let mut tab = tab_with_a_stack_beside_a_pane(lists);
        let (tx, pty) = unbounded();
        tab.senders.to_pty = Some(SenderWithContext::new(tx));
        let mut live = (1..=5).map(terminal).collect::<Vec<_>>();
        let mut display = DISPLAY;
        focus(&mut tab, 1);
        for (index, &step) in steps.iter().enumerate() {
            let active = tab.get_active_pane_id(CLIENT).unwrap();
            let id = index as u32 + 6;
            match step {
                Step::Split(_) | Step::Stack if live.len() < 9 => {
                    let placement = match step {
                        Step::Split(direction) => split(direction),
                        _ => stacked(),
                    };
                    open(&mut tab, id, placement);
                    // A split can run out of room. The pty must then be explicitly closed.
                    let refused = pty.try_iter().any(|(instruction, _)| {
                        matches!(instruction, PtyInstruction::ClosePane(pane, _) if pane == terminal(id))
                    });
                    if refused {
                        assert!(!tab.has_pane_with_pid(&terminal(id)));
                    } else {
                        live.push(terminal(id));
                    }
                },
                Step::Resize(resize, direction) => {
                    tab.resize(CLIENT, ResizeStrategy::new(resize, direction))
                        .unwrap();
                },
                Step::FocusNext => tab.focus_next_pane(CLIENT),
                Step::Close if tiled_pane_geoms(&tab).len() > 1 => {
                    tab.close_pane(active, false, None);
                    live.retain(|pane| *pane != active);
                    assert!(!tab.has_pane_with_pid(&active));
                },
                Step::Swap => tab.move_active_pane(CLIENT),
                Step::Terminal(size) => {
                    tab.resize_whole_tab(size).unwrap();
                    display = size;
                },
                _ => continue,
            }
            tab.sync_stacked_pane_list_mode();
            tab.assert_invariants();
            let active = tab.get_active_pane_id(CLIENT).unwrap();
            assert!(live.contains(&active));
            assert!(tab.tiled_panes.visible_pane_ids().contains(&active));
            for pane in &live {
                assert!(tab.has_pane_with_pid(pane), "lost {pane:?} at {step:?}");
            }
            if !tab.is_fullscreen_active() {
                assert_panes_tile_the_whole_display(&tab, display);
            }
        }
    }
}

fn shrunk_next_to_a_stack() -> Tab {
    let mut tab = tab_with_a_stack_beside_a_pane(true);
    focus(&mut tab, 1);
    tab.close_pane(terminal(1), false, None);
    tab.sync_stacked_pane_list_mode();
    open(&mut tab, 6, split(Direction::Down));
    focus(&mut tab, 4);
    resize_undirected(&mut tab, Resize::Decrease);
    tab
}

#[test]
fn splitting_after_shrinking_next_to_a_stack_leaves_no_overlap() {
    let mut tab = shrunk_next_to_a_stack();
    open(&mut tab, 7, split(Direction::Down));
    assert!(tab.has_pane_with_pid(&terminal(7)));
    assert_panes_tile_the_whole_display(&tab, DISPLAY);
}

#[test]
fn terminal_reflow_after_shrinking_next_to_a_stack_leaves_no_gap() {
    let mut tab = shrunk_next_to_a_stack();
    let larger = Size {
        cols: 151,
        rows: 53,
    };
    tab.resize_whole_tab(larger).unwrap();
    assert_panes_tile_the_whole_display(&tab, larger);
}
