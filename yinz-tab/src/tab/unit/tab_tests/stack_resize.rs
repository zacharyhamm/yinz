use super::*;
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;

type Change = fn(&mut Tab);

/// Three panes in one stack: the stack cannot be laid out in fewer than three rows.
fn tab_with_a_three_pane_stack(size: Size) -> Tab {
    let stack = TiledPaneLayout {
        children_are_stacked: true,
        children: vec![
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children: vec![stack],
        ..Default::default()
    };
    create_new_tab_with_layout(size, initial_layout)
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
