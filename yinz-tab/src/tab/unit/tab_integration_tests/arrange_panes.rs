//! `Tab::arrange_panes`, the command plugins use to lay out a tab's tiled panes as a tree.

use super::agent_layout_admission::{plugin_ids, shipped_default_layout, STATUS_BAR, TAB_BAR};
use super::agent_new_tab_layout::load_plugins;
use super::*;
use yinz_panes::panes::PaneCollection;
use yinz_types::data::PaneTree;
use yinz_types::pane_size::{Constraint, Offset};

const SIZE: Size = Size {
    cols: 200,
    rows: 80,
};

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn pane(id: u32) -> PaneTree {
    PaneTree::Pane(terminal(id))
}

fn row(children: impl IntoIterator<Item = (u32, PaneTree)>) -> PaneTree {
    PaneTree::Row(children.into_iter().collect())
}

fn column(children: impl IntoIterator<Item = (u32, PaneTree)>) -> PaneTree {
    PaneTree::Column(children.into_iter().collect())
}

fn stack(ids: impl IntoIterator<Item = u32>) -> PaneTree {
    PaneTree::Stack(ids.into_iter().map(terminal).collect())
}

fn open(tab: &mut Tab, id: PaneId, placement: NewPanePlacement) {
    tab.new_pane(
        id,
        None,
        None,
        false,
        true,
        placement,
        Some(TEST_TAB_CLIENT),
        None,
    )
    .unwrap();
}

fn open_tiled(tab: &mut Tab, id: u32) {
    open(tab, terminal(id), NewPanePlacement::default());
}

/// A tab with the shipped layout, its swap layouts and both bars, and terminals 1 to `count`.
fn default_tab(count: u32) -> Tab {
    let layout = shipped_default_layout();
    let (base, floating) = layout.template.clone().unwrap();
    let mut tab = create_new_tab_with_swap_layouts(
        SIZE,
        ModeInfo::default(),
        (layout.swap_tiled_layouts, layout.swap_floating_layouts),
        Some((
            base,
            floating,
            vec![(TerminalId::new(1), None)],
            vec![],
            plugin_ids(),
        )),
        true,
        true,
    );
    load_plugins(&mut tab);
    // Every render settles the bar's height; one tab group needs a single row.
    tab.set_tab_group_count(1).unwrap();
    for id in 2..=count {
        open_tiled(&mut tab, id);
    }
    tab
}

/// A tab without bars or swap layouts, and terminals 1 to `count`.
fn plain_tab(count: u32) -> Tab {
    let mut tab = create_new_tab(SIZE, ModeInfo::default());
    for id in 2..=count {
        open_tiled(&mut tab, id);
    }
    tab
}

/// A tab of `layout`, its terminals numbered from 1, without swap layouts.
fn tab_from_layout(size: Size, layout: &str) -> Tab {
    let layout = yinz_config::kdl::layout::from_kdl(layout, None, None, None).unwrap();
    let (base, floating) = layout.template.unwrap();
    let terminals = base
        .extract_run_instructions()
        .iter()
        .filter(|run| !matches!(run, Some(yinz_types::input::layout::Run::Plugin(_))))
        .count();
    let mut plugins = plugin_ids();
    plugins.retain(|run, _| {
        base.extract_run_instructions()
            .contains(&Some(yinz_types::input::layout::Run::Plugin(run.clone())))
    });
    create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (vec![], vec![]),
        Some((
            base,
            floating,
            (1..=terminals as u32)
                .map(|id| (TerminalId::new(id), None))
                .collect(),
            vec![],
            plugins,
        )),
        true,
        true,
    )
}

type Rect = (usize, usize, usize, usize);

fn rect(tab: &Tab, id: PaneId) -> Rect {
    let geom = tab.get_pane_with_id(id).unwrap().position_and_size();
    (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize())
}

fn slot(tab: &Tab, id: PaneId) -> Option<usize> {
    tab.get_pane_with_id(id)
        .unwrap()
        .position_and_size()
        .logical_position
}

/// Every cell of the viewport belongs to exactly one tiled pane, and no other cell to one of
/// `ids`.
fn assert_fills_viewport(tab: &Tab, ids: &[u32]) {
    let viewport = tab.viewport.get();
    let mut covered = HashSet::new();
    for id in ids {
        let (x, y, cols, rows) = rect(tab, terminal(*id));
        for cell in (y..y + rows).flat_map(|y| (x..x + cols).map(move |x| (x, y))) {
            assert!(covered.insert(cell), "pane {id} overlaps at {cell:?}");
        }
    }
    let expected: HashSet<_> = (viewport.y..viewport.y + viewport.rows)
        .flat_map(|y| (viewport.x..viewport.x + viewport.cols).map(move |x| (x, y)))
        .collect();
    assert_eq!(covered.len(), expected.len());
    assert!(covered == expected, "a pane reaches outside the viewport");
}

fn assert_close(actual: Rect, expected: Rect) {
    let edges = |(x, y, cols, rows): Rect| [x, y, x + cols, y + rows];
    for (a, b) in edges(actual).into_iter().zip(edges(expected)) {
        assert!(a.abs_diff(b) <= 1, "{actual:?} is not {expected:?}");
    }
}

/// Everything a refusal must leave alone.
fn state(tab: &Tab) -> String {
    let mut lists: Vec<_> = tab.stack_lists.iter().collect();
    lists.sort_unstable_by_key(|(id, _)| **id);
    // The offsets show the rows reserved for the headers of a stack list.
    let mut suppressed: Vec<_> = tab
        .suppressed_panes
        .iter()
        .map(|(id, hidden)| {
            let pane = &hidden.pane;
            (*id, pane.position_and_size(), pane.get_content_offset())
        })
        .collect();
    suppressed.sort_unstable_by_key(|(id, ..)| *id);
    let mut workers: Vec<_> = tab
        .worker_stacks
        .iter()
        .map(|(id, stack)| (*id, &stack.incarnation, &stack.members))
        .collect();
    workers.sort_unstable_by_key(|(id, ..)| *id);
    let geoms: Vec<_> = tab
        .tiled_panes
        .get_panes()
        .map(|(id, pane)| {
            (
                *id,
                pane.position_and_size(),
                pane.current_geom(),
                pane.get_content_offset(),
            )
        })
        .collect();
    format!(
        "{geoms:#?} {lists:?} {suppressed:?} {workers:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        tab.viewport.get(),
        tab.get_active_pane_id(TEST_TAB_CLIENT),
        tab.tiled_panes.fullscreen_is_active(),
        tab.floating_panes.fullscreen_is_active(),
        tab.swap_layout_info(),
        tab.agent_tab.reserved_layout_slot,
        tab.agent_tab.cleanup_allowed,
    )
}

#[track_caller]
fn assert_refused(tab: &mut Tab, tree: PaneTree, reasons: &[&str]) {
    let before = state(tab);
    let error = format!("{:#}", tab.arrange_panes(&tree).unwrap_err());
    for reason in reasons {
        assert!(error.contains(reason), "{error:?} does not say {reason:?}");
    }
    assert_eq!(state(tab), before, "{error}");
}

fn nested() -> PaneTree {
    row([
        (2, column([(1, pane(3)), (3, pane(1))])),
        (1, pane(4)),
        (1, column([(1, pane(2)), (1, pane(5))])),
    ])
}

#[test]
fn a_nested_tree_fills_the_viewport_and_leaves_the_bars_in_place() {
    let mut tab = default_tab(5);
    let bars = [rect(&tab, TAB_BAR), rect(&tab, STATUS_BAR)];
    assert_eq!(bars, [(0, 0, 200, 1), (0, 79, 200, 1)]);

    tab.arrange_panes(&nested()).unwrap();

    assert_fills_viewport(&tab, &[1, 2, 3, 4, 5]);
    for (id, expected) in [
        (3, (0, 1, 100, 20)),
        (1, (0, 21, 100, 58)),
        (4, (100, 1, 50, 78)),
        (2, (150, 1, 50, 39)),
        (5, (150, 40, 50, 39)),
    ] {
        assert_close(rect(&tab, terminal(id)), expected);
    }
    assert_eq!([rect(&tab, TAB_BAR), rect(&tab, STATUS_BAR)], bars);
    let share = tab.get_pane_with_id(terminal(1)).unwrap();
    let share = share.position_and_size();
    assert_eq!(share.cols.constraint, Constraint::Percent(50.0));
    assert_eq!(share.rows.constraint, Constraint::Percent(75.0));
    assert!(tab.swap_layout_info().1, "the swap layout is damaged");
}

/// Its panes 1 and 3 overlapped by a row while the solver rounded band by band.
#[test]
fn a_tree_whose_bands_round_apart_still_fills_the_viewport() {
    let mut tab = tab_from_layout(
        Size {
            cols: 116,
            rows: 44,
        },
        "layout { pane; pane; pane; pane; pane; pane; }",
    );
    tab.arrange_panes(&column([
        (1, row([(3, pane(1)), (1, pane(2))])),
        (3, pane(3)),
        (
            2,
            row([(3, column([(3, pane(4)), (3, pane(5))])), (1, pane(6))]),
        ),
    ]))
    .unwrap();
    assert_fills_viewport(&tab, &[1, 2, 3, 4, 5, 6]);
}

#[test]
fn a_single_pane_and_single_child_containers_are_valid() {
    let mut tab = default_tab(1);
    tab.arrange_panes(&row([(7, column([(3, pane(1))]))]))
        .unwrap();
    assert_eq!(rect(&tab, terminal(1)), (0, 1, 200, 78));
    tab.arrange_panes(&pane(1)).unwrap();
    assert_eq!(rect(&tab, terminal(1)), (0, 1, 200, 78));
}

#[test]
fn trees_that_name_the_wrong_panes_are_refused() {
    let mut tab = default_tab(3);
    open(&mut tab, terminal(8), NewPanePlacement::Floating(None));
    tab.hide_floating_panes();
    let bar = |id| PaneTree::Pane(id);

    assert_refused(&mut tab, row([]), &["empty Row"]);
    assert_refused(&mut tab, row([(1, column([]))]), &["empty Column"]);
    assert_refused(&mut tab, row([(0, pane(1)), (1, pane(2))]), &["weight 0"]);
    assert_refused(
        &mut tab,
        row([(1, pane(1)), (1, pane(2)), (1, pane(1))]),
        &["terminal_1 twice"],
    );
    assert_refused(
        &mut tab,
        row([(1, pane(1)), (1, pane(8)), (1, pane(9)), (1, bar(TAB_BAR))]),
        &[
            "missing: terminal_2, terminal_3",
            "unexpected, not tiled: terminal_8, terminal_9",
            "UI bars, which keep their place: plugin_1",
        ],
    );

    // A borderless plugin pane is a bar even though the user can select it.
    tab.set_pane_selectable(STATUS_BAR, true);
    assert_refused(
        &mut tab,
        row([
            (1, pane(1)),
            (1, pane(2)),
            (1, pane(3)),
            (1, bar(STATUS_BAR)),
        ]),
        &["UI bars, which keep their place: plugin_2"],
    );
    tab.arrange_panes(&row([(1, pane(1)), (1, pane(2)), (1, pane(3))]))
        .unwrap();
}

#[test]
fn tabs_that_cannot_be_divided_are_refused() {
    let tree = || row([(1, pane(1)), (1, pane(2))]);

    let mut tab = default_tab(2);
    tab.is_pending = true;
    assert_refused(&mut tab, tree(), &["pending"]);
    tab.is_pending = false;

    tab.toggle_pane_fullscreen(terminal(1));
    assert_refused(&mut tab, tree(), &["fullscreen"]);
    tab.toggle_pane_fullscreen(terminal(1));

    open(&mut tab, terminal(8), NewPanePlacement::Floating(None));
    tab.toggle_pane_fullscreen(terminal(8));
    assert!(tab.floating_panes.fullscreen_is_active());
    assert_refused(&mut tab, tree(), &["fullscreen"]);
    tab.toggle_pane_fullscreen(terminal(8));

    tab.agent_tab.reserved_layout_slot = true;
    tab.agent_tab.cleanup_allowed = true;
    assert_refused(&mut tab, row([(100, pane(1)), (1, pane(2))]), &["minimum"]);
    tab.arrange_panes(&tree()).unwrap();
    assert!(!tab.has_reserved_layout_slot());
    assert!(!tab.agent_tab.cleanup_allowed);
}

#[test]
fn panes_below_the_minimum_size_are_refused() {
    let mut tab = default_tab(3);
    // 78 rows: 5 of them are 1 part in 15.6.
    assert_refused(
        &mut tab,
        column([(1, pane(1)), (1, pane(2)), (16, pane(3))]),
        &["pane terminal_1 would be 200 columns by 4 rows", "5 by 5"],
    );
    assert_refused(
        &mut tab,
        row([(1, pane(1)), (1, pane(2)), (48, pane(3))]),
        &["4 columns by 78 rows"],
    );
    tab.arrange_panes(&column([(1, pane(1)), (1, pane(2)), (13, pane(3))]))
        .unwrap();
    assert_fills_viewport(&tab, &[1, 2, 3]);
}

/// The panes then have no plain rectangle worth 100 percent to divide.
#[test]
fn bars_inside_the_panes_area_or_sized_in_percent_are_refused() {
    let tree = || row([(1, pane(1)), (1, pane(2))]);
    for (bar_size, split, refused) in [
        ("10%", "horizontal", true),
        ("10%", "vertical", true),
        ("2", "horizontal", false),
        ("20", "vertical", false),
    ] {
        let size = if bar_size.ends_with('%') {
            format!("{bar_size:?}")
        } else {
            bar_size.into()
        };
        let mut tab = tab_from_layout(
            SIZE,
            &format!(
                r#"layout {{ pane split_direction="{split}" {{
                    pane size={size} borderless=true {{ plugin location="yinz:status-bar"; }}
                    pane {{ pane; pane; }}
                }}; }}"#
            ),
        );
        assert_ne!(tab.viewport.get(), tab.display_area.get().into());
        if refused {
            assert_refused(&mut tab, tree(), &["UI bar plugin_2 takes a percentage"]);
        } else {
            let bar = rect(&tab, STATUS_BAR);
            tab.arrange_panes(&tree()).unwrap();
            assert_fills_viewport(&tab, &[1, 2]);
            assert_eq!(rect(&tab, STATUS_BAR), bar);
        }
    }

    let mut tab = tab_from_layout(
        SIZE,
        r#"layout {
            pane
            pane size=2 borderless=true { plugin location="yinz:status-bar"; }
            pane
        }"#,
    );
    assert_refused(&mut tab, tree(), &["plugin_2 lies inside"]);
}

#[test]
fn a_terminal_resize_keeps_the_proportions() {
    let mut tab = default_tab(5);
    tab.arrange_panes(&nested()).unwrap();
    for (cols, rows) in [(121, 42), (100, 122), (200, 80)] {
        tab.resize_whole_tab(Size { cols, rows }).unwrap();
        assert_fills_viewport(&tab, &[1, 2, 3, 4, 5]);
        let content = rows - 2;
        assert_close(
            rect(&tab, terminal(1)),
            (0, 1 + content / 4, cols / 2, content - content / 4),
        );
        assert_close(
            rect(&tab, terminal(4)),
            (cols / 2, 1, cols * 3 / 4 - cols / 2, content),
        );
    }
}

#[test]
fn a_pane_opened_after_an_arrangement_splits_one_pane() {
    let mut tab = default_tab(4);
    let tree = row([
        (3, pane(4)),
        (1, column([(1, pane(3)), (1, pane(2))])),
        (1, pane(1)),
    ]);
    tab.arrange_panes(&tree).unwrap();
    let before: Vec<_> = (1..=4).map(|id| rect(&tab, terminal(id))).collect();
    let layout_before = tab.swap_layout_info();

    open_tiled(&mut tab, 5);

    assert_fills_viewport(&tab, &[1, 2, 3, 4, 5]);
    let changed = (1..=4)
        .filter(|id| rect(&tab, terminal(*id)) != before[*id as usize - 1])
        .count();
    assert_eq!(changed, 1, "only the pane that was split may change");
    assert_eq!(tab.swap_layout_info(), layout_before);
}

/// The content panes in slot order, checked to hold the slots an applied layout gives them.
fn panes_by_slot(tab: &Tab, count: u32) -> Vec<u32> {
    let mut slots: Vec<_> = (1..=count)
        .map(|id| (slot(tab, terminal(id)).unwrap(), id))
        .collect();
    slots.sort_unstable();
    let numbers: Vec<_> = slots.iter().map(|(slot, _)| *slot).collect();
    let expected: Vec<_> = (0..)
        .filter(|n| ![0, 2].contains(n))
        .take(count as usize)
        .collect();
    assert_eq!(numbers, expected);
    assert_eq!(
        [slot(tab, TAB_BAR), slot(tab, STATUS_BAR)],
        [Some(0), Some(2)]
    );
    slots.into_iter().map(|(_, id)| id).collect()
}

/// The default bars hold slots 0 and 2 of every layout, between the content slots.
#[test]
fn the_next_swap_layout_takes_the_panes_in_tree_order() {
    for opened_later in [false, true] {
        let mut tab = default_tab(4);
        // Not the order of the ids, and not that of the slots the panes held.
        let held = panes_by_slot(&tab, 4);
        let order = [4, 3, 2, 1];
        assert_ne!(held, order);
        tab.arrange_panes(&column([
            (1, row([(1, pane(4)), (2, pane(3))])),
            (1, pane(2)),
            (1, pane(1)),
        ]))
        .unwrap();
        assert_eq!(panes_by_slot(&tab, 4), order);

        let mut order = order.to_vec();
        if opened_later {
            open_tiled(&mut tab, 5);
            order.push(5);
        }
        let count = order.len() as u32;
        tab.next_swap_layout().unwrap();
        assert_eq!(tab.swap_layout_info(), (Some("vertical".into()), false));
        assert_eq!(panes_by_slot(&tab, count), order);
        if !opened_later {
            // The first pane of the tree on the left, the others down the right half.
            assert_eq!(rect(&tab, terminal(4)), (0, 1, 100, 78));
            for (id, y) in [(3, 1), (2, 27), (1, 53)] {
                assert_eq!(rect(&tab, terminal(id)), (100, y, 100, 26));
            }
        }
        for _ in 0..5 {
            tab.next_swap_layout().unwrap();
            assert_eq!(
                panes_by_slot(&tab, count),
                order,
                "in {:?}",
                tab.swap_layout_info()
            );
        }
    }
}

#[test]
fn without_bars_the_slots_count_from_zero() {
    let mut tab = plain_tab(3);
    tab.arrange_panes(&row([(1, pane(3)), (1, pane(1)), (1, pane(2))]))
        .unwrap();
    let slots = [3, 1, 2].map(|id| slot(&tab, terminal(id)));
    assert_eq!(slots, [Some(0), Some(1), Some(2)]);
}

/// Stacked resize undoes its last step by restoring the geometry it recorded before it.
#[test]
fn a_resize_after_an_arrangement_does_not_restore_older_geometry() {
    let mut tab = plain_tab(2);
    tab.arrange_panes(&row([(1, pane(1)), (1, pane(2))]))
        .unwrap();
    let resize = |tab: &mut Tab, direction| {
        tab.resize(TEST_TAB_CLIENT, ResizeStrategy::new(direction, None))
            .unwrap()
    };
    tab.focus_pane_with_id(terminal(1), false, false, TEST_TAB_CLIENT)
        .unwrap();
    let old = rect(&tab, terminal(1));
    resize(&mut tab, Resize::Increase);
    assert_ne!(rect(&tab, terminal(1)), old);

    tab.arrange_panes(&column([(1, pane(1)), (1, pane(2))]))
        .unwrap();
    resize(&mut tab, Resize::Decrease);

    let (_, _, cols, _) = rect(&tab, terminal(1));
    assert_eq!(cols, 200, "the panes went back to standing side by side");
}

/// Like `default_tab`, with or without stack lists.
fn tab_in_mode(count: u32, list_mode: bool) -> Tab {
    let mut tab = default_tab(count);
    tab.stacked_pane_list.set(list_mode);
    tab.sync_stacked_pane_list_mode();
    tab
}

fn focus(tab: &mut Tab, id: u32) {
    tab.focus_pane_with_id(terminal(id), false, false, TEST_TAB_CLIENT)
        .unwrap();
}

/// The members of the stack holding pane `id`, top to bottom, its open member and its rectangle.
/// Checks that the stack has the form the current mode gives it.
#[track_caller]
fn stack_of(tab: &Tab, id: u32) -> (Vec<u32>, u32, Rect) {
    let number = |id: PaneId| match id {
        PaneId::Terminal(id) => id.get(),
        PaneId::Plugin(_) => panic!("{id} is in a stack"),
    };
    if let Some(list) = tab.stack_list_id_of_member(&terminal(id)) {
        assert!(tab.stacked_pane_list_is_active());
        let list = &tab.stack_lists[&list];
        let whole = rect(tab, list.visible);
        let visible = tab.get_pane_with_id(list.visible).unwrap();
        assert_eq!(visible.position_and_size().stacked, None);
        for member in &list.members {
            let pane = tab.get_pane_with_id(*member).unwrap();
            let shown = *member == list.visible;
            assert_eq!(tab.tiled_panes.panes_contain(member), shown);
            assert_eq!(tab.suppressed_panes.contains_key(member), !shown);
            assert_eq!(rect(tab, *member), whole);
            assert_eq!(pane.get_content_offset(), visible.get_content_offset());
        }
        let members = list.members.iter().copied().map(number).collect();
        return (members, number(list.visible), whole);
    }
    assert!(!tab.stacked_pane_list_is_active());
    let stack_id = tab
        .get_pane_with_id(terminal(id))
        .unwrap()
        .position_and_size()
        .stacked;
    assert!(stack_id.is_some(), "pane {id} is not stacked");
    let mut members: Vec<_> = tab
        .tiled_panes
        .get_panes()
        .map(|(id, pane)| (*id, pane.position_and_size()))
        .filter(|(_, geom)| geom.stacked == stack_id)
        .collect();
    members.sort_by_key(|(_, geom)| geom.y);
    let first = members[0].1;
    let mut y = first.y;
    for (_, geom) in &members {
        assert_eq!((geom.x, geom.y), (first.x, y));
        assert_eq!(geom.cols.as_usize(), first.cols.as_usize());
        assert!(geom.is_expanded_in_stack() || geom.rows.as_usize() == 1);
        y += geom.rows.as_usize();
    }
    let open: Vec<_> = members
        .iter()
        .filter(|(_, geom)| geom.is_expanded_in_stack())
        .map(|(id, _)| number(*id))
        .collect();
    assert_eq!(open.len(), 1);
    (
        members.into_iter().map(|(id, _)| number(id)).collect(),
        open[0],
        (first.x, first.y, first.cols.as_usize(), y - first.y),
    )
}

#[track_caller]
fn assert_stack(tab: &Tab, members: &[u32], open: u32) {
    let (actual, actual_open, _) = stack_of(tab, members[0]);
    assert_eq!((actual.as_slice(), actual_open), (members, open));
}

/// Panes 1 to `count` all exist, and those in the grid fill it.
#[track_caller]
fn assert_all_placed(tab: &Tab, count: u32) {
    let in_grid: Vec<_> = (1..=count)
        .filter(|id| {
            let id = terminal(*id);
            let shown = tab.tiled_panes.panes_contain(&id);
            assert!(shown || tab.pane_is_hidden_stack_list_member(&id));
            shown
        })
        .collect();
    assert_fills_viewport(tab, &in_grid);
    tab.assert_invariants();
}

#[test]
fn stacks_are_created_reordered_changed_and_split_up() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(5, list_mode);
        focus(&mut tab, 5);

        tab.arrange_panes(&row([(2, stack([1, 2, 3])), (1, pane(4)), (1, pane(5))]))
            .unwrap();
        assert_all_placed(&tab, 5);
        assert_stack(&tab, &[1, 2, 3], 1);
        assert_eq!(stack_of(&tab, 1).2, (0, 1, 100, 78));
        assert_eq!(rect(&tab, terminal(4)), (100, 1, 50, 78));

        tab.arrange_panes(&row([(1, pane(5)), (1, pane(4)), (2, stack([3, 1, 2]))]))
            .unwrap();
        assert_all_placed(&tab, 5);
        assert_stack(&tab, &[3, 1, 2], 1);
        assert_eq!(stack_of(&tab, 1).2, (100, 1, 100, 78));

        tab.arrange_panes(&column([
            (1, row([(1, stack([3, 1])), (1, stack([4, 2]))])),
            (1, pane(5)),
        ]))
        .unwrap();
        assert_all_placed(&tab, 5);
        assert_stack(&tab, &[3, 1], 1);
        assert_stack(&tab, &[4, 2], 4);
        assert_eq!(stack_of(&tab, 4).2, (100, 1, 100, 39));

        tab.arrange_panes(&nested()).unwrap();
        assert_fills_viewport(&tab, &[1, 2, 3, 4, 5]);
        assert!(!tab.has_stack_lists());
        assert!(tab.suppressed_panes.is_empty());
        for id in 1..=5 {
            let pane = tab.get_pane_with_id(terminal(id)).unwrap();
            assert!(!pane.position_and_size().is_stacked());
            assert_eq!(pane.get_content_offset(), Offset::frame(1));
        }
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(terminal(5)));
        tab.assert_invariants();
    }
}

#[test]
fn a_stack_of_one_is_a_plain_pane() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(3, list_mode);
        let mut plain = tab_in_mode(3, list_mode);
        tab.arrange_panes(&row([(1, stack([3])), (2, stack([1, 2]))]))
            .unwrap();
        plain
            .arrange_panes(&row([(1, pane(3)), (2, stack([1, 2]))]))
            .unwrap();
        assert_eq!(state(&tab), state(&plain));
        let geom = tab.get_pane_with_id(terminal(3)).unwrap();
        assert!(!geom.position_and_size().is_stacked());
    }
}

#[test]
fn the_open_member_is_the_focused_one_or_the_first_that_was_open() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(5, list_mode);

        // All of them show their content; the focused one wins over the first.
        focus(&mut tab, 2);
        let tree = row([(1, stack([1, 2, 3])), (1, pane(4)), (1, pane(5))]);
        tab.arrange_panes(&tree).unwrap();
        assert_stack(&tab, &[1, 2, 3], 2);
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(terminal(2)));

        // Unfocused, it stays open, also beside a pane that is listed before it but was closed.
        focus(&mut tab, 5);
        tab.arrange_panes(&tree).unwrap();
        assert_stack(&tab, &[1, 2, 3], 2);

        // The first listed pane that shows its content, whatever it was part of.
        tab.arrange_panes(&row([(1, stack([3, 4, 2, 1])), (1, pane(5))]))
            .unwrap();
        assert_stack(&tab, &[3, 4, 2, 1], 4);

        // Neither 1 nor 3 showed its content.
        tab.arrange_panes(&row([
            (1, stack([1, 3])),
            (1, pane(4)),
            (1, pane(2)),
            (1, pane(5)),
        ]))
        .unwrap();
        assert_stack(&tab, &[1, 3], 1);
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(terminal(5)));
        assert_all_placed(&tab, 5);
    }
}

#[test]
fn clients_on_different_members_of_a_new_stack_share_one() {
    let second = ClientId::new(2);
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(4, list_mode);
        tab.tiled_panes.set_session_is_mirrored(false);
        tab.add_client(second, None).unwrap();
        focus(&mut tab, 1);
        tab.focus_pane_with_id(terminal(3), false, false, second)
            .unwrap();
        assert_ne!(
            tab.get_active_pane_id(TEST_TAB_CLIENT),
            tab.get_active_pane_id(second)
        );

        tab.arrange_panes(&row([(1, stack([4, 3, 2, 1]))])).unwrap();

        let (members, open, _) = stack_of(&tab, 1);
        assert_eq!(members, [4, 3, 2, 1]);
        assert!([1, 3].contains(&open), "{open}");
        for client in [TEST_TAB_CLIENT, second] {
            assert_eq!(tab.get_active_pane_id(client), Some(terminal(open)));
        }
        assert_all_placed(&tab, 4);
    }
}

/// A client leaves the tab for another, or detaches, while the tab is arranged. It must not come
/// back to a pane it was not on.
#[test]
fn a_client_that_is_away_returns_to_the_pane_it_left() {
    for (list_mode, detach) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut tab = tab_in_mode(4, list_mode);
        focus(&mut tab, 3);
        tab.drain_single_client(TEST_TAB_CLIENT);
        let mut returning = TEST_TAB_CLIENT;
        if detach {
            tab.remove_client_pane_state(TEST_TAB_CLIENT);
            returning = ClientId::new(2);
        }

        // The second time, the stack exists.
        let tree = row([(1, pane(1)), (1, stack([2, 3])), (1, pane(4))]);
        for _ in 0..2 {
            tab.arrange_panes(&tree).unwrap();
            assert_stack(&tab, &[2, 3], 3);
        }

        tab.add_client(returning, None).unwrap();
        assert_eq!(tab.get_active_pane_id(returning), Some(terminal(3)));
        assert_stack(&tab, &[2, 3], 3);
        assert_all_placed(&tab, 4);
    }
}

#[test]
fn a_client_that_is_away_shares_the_member_opened_for_one_in_the_tab() {
    let away = ClientId::new(2);
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(4, list_mode);
        tab.tiled_panes.set_session_is_mirrored(false);
        tab.add_client(away, None).unwrap();
        focus(&mut tab, 2);
        tab.focus_pane_with_id(terminal(3), false, false, away)
            .unwrap();
        tab.drain_single_client(away);

        tab.arrange_panes(&row([(1, pane(1)), (1, stack([3, 2])), (1, pane(4))]))
            .unwrap();
        assert_stack(&tab, &[3, 2], 2);
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(terminal(2)));

        // A classic stack opens the pane the client left, as it does on any return.
        tab.add_client(away, None).unwrap();
        let shared = if list_mode { 2 } else { 3 };
        assert_stack(&tab, &[3, 2], shared);
        for client in [TEST_TAB_CLIENT, away] {
            assert_eq!(tab.get_active_pane_id(client), Some(terminal(shared)));
        }
        assert_all_placed(&tab, 4);
    }
}

#[test]
fn two_clients_that_are_away_return_to_one_member() {
    let second = ClientId::new(2);
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(4, list_mode);
        tab.tiled_panes.set_session_is_mirrored(false);
        tab.add_client(second, None).unwrap();
        focus(&mut tab, 2);
        tab.focus_pane_with_id(terminal(3), false, false, second)
            .unwrap();
        tab.drain_single_client(TEST_TAB_CLIENT);
        tab.drain_single_client(second);

        // The last to leave goes first.
        tab.arrange_panes(&row([(1, pane(1)), (1, stack([4, 2, 3]))]))
            .unwrap();
        assert_stack(&tab, &[4, 2, 3], 3);

        for client in [TEST_TAB_CLIENT, second] {
            tab.add_client(client, None).unwrap();
        }
        let (_, open, _) = stack_of(&tab, 2);
        assert!([2, 3].contains(&open), "{open}");
        for client in [TEST_TAB_CLIENT, second] {
            assert_eq!(tab.get_active_pane_id(client), Some(terminal(open)));
        }
        assert_all_placed(&tab, 4);
    }
}

#[test]
fn a_stack_needs_a_row_for_each_title_beside_the_minimum_height() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(5, list_mode);
        let tree = |rows| column([(rows, stack([1, 2, 3, 4])), (78 - rows, pane(5))]);
        assert_refused(
            &mut tab,
            tree(7),
            &["the stack of 4 panes from terminal_1 would be 200 columns by 7 rows; the minimum is 5 by 8"],
        );
        tab.arrange_panes(&tree(8)).unwrap();
        assert_all_placed(&tab, 5);
        assert_stack(&tab, &[1, 2, 3, 4], 1);
        assert_eq!(stack_of(&tab, 1).2, (0, 1, 200, 8));
        // Also from a tab that has the stack.
        assert_refused(&mut tab, tree(7), &["by 7 rows"]);
    }
}

#[test]
fn a_refused_stack_changes_nothing() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(5, list_mode);
        focus(&mut tab, 5);
        tab.arrange_panes(&row([(1, stack([1, 2, 3])), (1, pane(4)), (1, pane(5))]))
            .unwrap();
        for (tree, reason) in [
            (
                row([(1, stack([1, 3])), (1, pane(4)), (1, pane(5))]),
                "missing: terminal_2",
            ),
            (
                row([(1, pane(1)), (1, pane(4)), (1, pane(5))]),
                "missing: terminal_2, terminal_3",
            ),
            (
                row([(1, stack([1, 2, 3, 4, 5])), (1, stack([]))]),
                "the tree has an empty Stack",
            ),
            (stack([1, 2, 3, 4, 5, 2]), "names pane terminal_2 twice"),
            (
                row([(1, stack([1, 2, 3])), (1, stack([4, 3, 5]))]),
                "names pane terminal_3 twice",
            ),
            (
                stack([1, 2, 3, 4, 5, 9]),
                "unexpected, not tiled: terminal_9",
            ),
        ] {
            assert_refused(&mut tab, tree, &[reason]);
        }
        assert_stack(&tab, &[1, 2, 3], 1);
    }
}

#[test]
fn a_bar_in_a_stack_is_refused() {
    for list_mode in [false, true] {
        for bar in [1, 2] {
            let mut tab = tab_in_mode(4, list_mode);
            focus(&mut tab, 4);
            tab.arrange_panes(&row([(1, stack([1, 2, 3])), (1, pane(4))]))
                .unwrap();
            assert_stack(&tab, &[1, 2, 3], 1);
            tab.get_pane_with_id_mut(terminal(bar))
                .unwrap()
                .set_selectable(false);
            let rest: Vec<_> = (1..=4).filter(|id| *id != bar).collect();
            for tree in [stack(rest), stack(1..=4)] {
                let reason = format!("UI pane terminal_{bar} is in a stack");
                assert_refused(&mut tab, tree, &[&reason]);
            }
        }
    }
}

#[test]
fn a_terminal_resize_keeps_a_stack_together() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(5, list_mode);
        focus(&mut tab, 5);
        tab.arrange_panes(&column([
            (1, row([(1, stack([3, 1, 2])), (3, pane(4))])),
            (1, pane(5)),
        ]))
        .unwrap();
        for (cols, rows) in [(121, 42), (100, 122), (200, 80)] {
            tab.resize_whole_tab(Size { cols, rows }).unwrap();
            assert_all_placed(&tab, 5);
            assert_stack(&tab, &[3, 1, 2], 3);
            assert_close(stack_of(&tab, 1).2, (0, 1, cols / 4, (rows - 2) / 2));
        }
    }
}

#[test]
fn the_next_swap_layout_takes_stack_members_in_tree_order() {
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(4, list_mode);
        let order = [4, 2, 1, 3];
        tab.arrange_panes(&row([(1, pane(4)), (1, stack([2, 1])), (1, pane(3))]))
            .unwrap();
        assert_eq!(panes_by_slot(&tab, 4), order);
        for _ in 0..3 {
            tab.next_swap_layout().unwrap();
            let layout = tab.swap_layout_info();
            assert_eq!(panes_by_slot(&tab, 4), order, "in {layout:?}");
        }
    }
}

#[test]
fn a_worker_stack_keeps_its_region_only_while_it_is_whole() {
    let worker = |tab: &mut Tab, id| {
        tab.admit_controller_worker(terminal(1), terminal(id), None, None)
            .unwrap()
    };
    for list_mode in [false, true] {
        let mut tab = tab_in_mode(1, list_mode);
        for id in [2, 3, 4] {
            worker(&mut tab, id);
        }
        let region = tab.worker_region_id(terminal(1)).unwrap().to_owned();

        for order in [[2, 3, 4], [4, 2, 3]] {
            tab.arrange_panes(&row([(1, stack(order)), (2, pane(1))]))
                .unwrap();
            assert_eq!(tab.worker_region_id(terminal(1)), Some(region.as_str()));
            assert_eq!(stack_of(&tab, 2).0, order);
        }
        worker(&mut tab, 5);
        assert_eq!(tab.worker_region_id(terminal(1)), Some(region.as_str()));
        let mut members = stack_of(&tab, 5).0;
        members.sort_unstable();
        assert_eq!(members, [2, 3, 4, 5]);
        assert_all_placed(&tab, 5);

        tab.arrange_panes(&row([(1, stack([2, 3])), (1, stack([4, 5])), (1, pane(1))]))
            .unwrap();
        assert_eq!(tab.worker_region_id(terminal(1)), None);
        worker(&mut tab, 6);
        let new_region = tab.worker_region_id(terminal(1)).unwrap();
        assert_ne!(new_region, region);
        assert_eq!(tab.owned_workers(terminal(1)), [terminal(6)]);
        assert_all_placed(&tab, 6);
    }
}

#[test]
fn crossing_an_edge_prefers_the_most_recent_pane_touching_that_edge() {
    // Pane 1 spans an entire row or column. The other two split the rest.
    // Its far edge ties with pane 3 even though their origins are different.
    let split = || [(1, pane(2)), (1, pane(3))];
    for (direction, layout, other) in [
        (
            Direction::Left,
            column([(1, pane(1)), (1, row(split()))]),
            3,
        ),
        (Direction::Up, row([(1, pane(1)), (1, column(split()))]), 3),
        (
            Direction::Right,
            column([(1, pane(1)), (1, row(split()))]),
            2,
        ),
        (
            Direction::Down,
            row([(1, pane(1)), (1, column(split()))]),
            2,
        ),
    ] {
        let mut tab = default_tab(3);
        tab.arrange_panes(&layout).unwrap();
        let now = std::time::Instant::now();
        for recent in [1, other] {
            for id in 1..=3 {
                let extra = u64::from(id == recent);
                tab.get_pane_with_id_mut(terminal(id))
                    .unwrap()
                    .set_active_at(now + std::time::Duration::from_secs(extra));
            }
            tab.focus_pane_on_edge(direction, TEST_TAB_CLIENT);
            assert_eq!(
                tab.get_active_pane_id(TEST_TAB_CLIENT),
                Some(terminal(recent)),
                "{direction:?}"
            );
        }
    }
}

#[test]
fn opening_a_stack_member_only_moves_clients_using_that_stack() {
    let second = ClientId::new(2);
    let third = ClientId::new(3);
    let mut tab = tab_in_mode(3, false);
    tab.tiled_panes.set_session_is_mirrored(false);
    tab.arrange_panes(&row([(1, stack([1, 2])), (1, pane(3))]))
        .unwrap();
    for client in [second, third] {
        tab.add_client(client, None).unwrap();
    }
    for (client, id) in [(TEST_TAB_CLIENT, 1), (second, 1), (third, 3)] {
        tab.focus_pane_with_id(terminal(id), false, false, client)
            .unwrap();
    }
    assert_eq!(tab.get_active_pane_id(third), Some(terminal(3)));
    focus(&mut tab, 2);
    assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(terminal(2)));
    assert_eq!(tab.get_active_pane_id(second), Some(terminal(2)));
    assert_eq!(tab.get_active_pane_id(third), Some(terminal(3)));
}

#[test]
fn fullscreen_mouse_targets_end_at_the_last_visible_cell() {
    let mut tab = default_tab(2);
    let last_col = u16::try_from(SIZE.cols - 1).unwrap();
    let last_row = i32::try_from(SIZE.rows - 1).unwrap();
    for covers_bars in [false, true] {
        focus(&mut tab, 1);
        if covers_bars {
            tab.toggle_active_pane_no_ui_fullscreen(TEST_TAB_CLIENT);
        } else {
            tab.toggle_active_pane_fullscreen(TEST_TAB_CLIENT);
        }
        assert_eq!(tab.fullscreen_pane_id(), Some(terminal(1)));
        for (row, col, inside) in [
            (1, 0, true),
            (last_row - 1, last_col, true),
            (0, 0, covers_bars),
            (last_row, last_col, covers_bars),
            (-1, 0, false),
            (last_row + 1, 0, false),
            (1, last_col + 1, false),
        ] {
            let point = yinz_types::position::Position::new(row, col);
            let hit = tab.get_pane_id_at(&point, false).unwrap();
            assert_eq!(
                hit == Some(terminal(1)),
                inside,
                "{point:?}, covers_bars={covers_bars}"
            );
        }
        tab.unset_fullscreen();
    }
}
