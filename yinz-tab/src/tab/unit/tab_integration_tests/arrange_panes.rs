//! `Tab::arrange_panes`, the command plugins use to lay out a tab's tiled panes as a tree.

use super::agent_new_tab_layout::{
    load_plugins, plugin_ids, shipped_default_layout, STATUS_BAR, TAB_BAR,
};
use super::*;
use yinz_types::data::PaneTree;
use yinz_types::pane_size::Constraint;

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
    let geoms: Vec<_> = tab
        .tiled_panes
        .get_panes()
        .map(|(id, pane)| (*id, pane.position_and_size(), pane.current_geom()))
        .collect();
    format!(
        "{geoms:#?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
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
fn stacks_and_stack_lists_are_refused() {
    for stack_list in [false, true] {
        let (layout, ids) = two_adjacent_stacks_layout();
        let named: Vec<_> = ids.iter().map(|(id, _)| id.get()).collect();
        let mut tab = create_new_tab_with_stacked_pane_list(
            SIZE,
            ModeInfo::default(),
            stack_list,
            Some((layout, ids)),
        );
        tab.sync_stacked_pane_list_mode();
        assert_eq!(tab.has_stack_lists(), stack_list);
        let tree = row(named.into_iter().map(|id| (1, pane(id))));
        assert_refused(&mut tab, tree, &["stacked"]);
    }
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
