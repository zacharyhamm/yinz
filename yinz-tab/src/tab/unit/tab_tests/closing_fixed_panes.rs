//! Closing panes in layouts that give some panes a fixed size.
use super::*;
use hegel::generators;
use yinz_types::input::layout::{Run, RunPluginOrAlias};
use yinz_types::internal_ids::PluginId;

const DISPLAY: Size = Size {
    cols: 185,
    rows: 61,
};

/// A tab with the panes of `layout`. Like a layout file without a `.swap.kdl`, it has no swap
/// layouts to repair the tab.
fn tab_from_kdl(layout: &str) -> Tab {
    let (layout, _) = yinz_config::layout::from_str(layout, "layout".into(), None, None)
        .unwrap()
        .new_tab();
    let tab = create_new_tab_with_layout(DISPLAY, layout);
    assert_panes_tile_the_whole_display(&tab, DISPLAY);
    tab
}

fn pane_at(tab: &Tab, x: usize, y: usize) -> PaneId {
    let (id, _) = tiled_pane_geoms(tab)
        .into_iter()
        .find(|(_, geom)| {
            (geom.x..geom.x + geom.cols.as_usize()).contains(&x)
                && (geom.y..geom.y + geom.rows.as_usize()).contains(&y)
        })
        .unwrap();
    id
}

fn geom_of(tab: &Tab, id: PaneId) -> PaneGeom {
    tab.get_pane_with_id(id).unwrap().position_and_size()
}

fn close_pane_at(tab: &mut Tab, x: usize, y: usize) {
    let closing = pane_at(tab, x, y);
    tab.close_pane(closing, false, None);
    assert!(!tab.has_pane_with_pid(&closing));
    assert!(tab.get_active_pane_id(TEST_TAB_CLIENT).is_some());
}

/// Checks that the panes fill the display now and after the terminal is resized.
fn assert_panes_keep_tiling(tab: &mut Tab) {
    assert_panes_tile_the_whole_display(tab, DISPLAY);
    for display in [
        Size {
            cols: 240,
            rows: 80,
        },
        Size {
            cols: 120,
            rows: 50,
        },
        DISPLAY,
    ] {
        tab.resize_whole_tab(display).unwrap();
        assert_panes_tile_the_whole_display(tab, display);
    }
}

/// Splits the pane at the given cell to the right and then down.
fn split_pane_at(tab: &mut Tab, x: usize, y: usize) {
    let pane = pane_at(tab, x, y);
    let [right, below] = [100, 101].map(|id| PaneId::Terminal(TerminalId::new(id)));
    tab.vertical_split_of_pane_id(right, None, None, pane, None, None)
        .unwrap();
    tab.horizontal_split_of_pane_id(below, None, None, pane, None, None)
        .unwrap();
    for id in [right, below] {
        assert!(tab.tiled_panes.get_pane(id).is_some());
    }
    assert_panes_tile_the_whole_display(tab, DISPLAY);
}

#[test]
fn closing_the_only_flexible_pane_grows_the_fixed_pane_beside_it() {
    for (layout, (x, y)) in [
        (
            r#"layout { pane split_direction="vertical" { pane size=30; pane; }; }"#,
            (100, 0),
        ),
        (
            r#"layout { pane split_direction="vertical" { pane; pane size=30; }; }"#,
            (0, 0),
        ),
        ("layout { pane size=8; pane; }", (0, 30)),
        ("layout { pane; pane size=8; }", (0, 0)),
    ] {
        let mut tab = tab_from_kdl(layout);
        close_pane_at(&mut tab, x, y);
        assert_panes_keep_tiling(&mut tab);
        split_pane_at(&mut tab, 0, 0);
        assert_panes_keep_tiling(&mut tab);
    }
}

#[test]
fn closing_beside_a_fixed_column_grows_every_pane_of_the_column() {
    for column in [
        "pane; pane;",
        r#"pane; pane split_direction="vertical" { pane; pane; };"#,
        "pane stacked=true { pane; pane; pane; };",
    ] {
        let mut tab = tab_from_kdl(&format!(
            r#"layout {{ pane split_direction="vertical" {{
                pane size=30 {{ {column} }};
                pane;
            }}; }}"#
        ));
        close_pane_at(&mut tab, 100, 0);
        assert_panes_keep_tiling(&mut tab);
    }
}

#[test]
fn closing_the_flexible_pane_of_a_fixed_height_row_fills_the_row() {
    let mut tab = tab_from_kdl(
        r#"layout {
            pane size=10 split_direction="vertical" { pane size=30; pane; };
            pane;
        }"#,
    );
    let remaining = pane_at(&tab, 0, 0);
    close_pane_at(&mut tab, 100, 0);
    assert_panes_keep_tiling(&mut tab);
    assert_eq!(geom_of(&tab, remaining).rows.as_usize(), 10);
}

#[test]
fn closing_the_flexible_pane_of_a_fixed_width_column_fills_the_column() {
    let mut tab = tab_from_kdl(
        r#"layout { pane split_direction="vertical" {
            pane size=30 { pane size=10; pane; };
            pane;
        }; }"#,
    );
    let remaining = pane_at(&tab, 0, 0);
    close_pane_at(&mut tab, 0, 30);
    assert_panes_keep_tiling(&mut tab);
    assert_eq!(geom_of(&tab, remaining).cols.as_usize(), 30);
}

#[test]
fn closing_a_fixed_pane_gives_its_cells_to_the_other_half_of_a_fixed_column() {
    // The pane below keeps the column 30 cells wide, so the pane outside of it cannot grow.
    for closing in [0, 20] {
        let mut tab = tab_from_kdl(
            r#"layout { pane split_direction="vertical" {
                pane size=30 { pane split_direction="vertical" { pane; pane; }; pane; };
                pane;
            }; }"#,
        );
        close_pane_at(&mut tab, closing, 0);
        assert_panes_keep_tiling(&mut tab);
        for y in [0, 60] {
            let pane = pane_at(&tab, 0, y);
            assert_eq!(geom_of(&tab, pane).cols.as_usize(), 30);
        }
    }
}

#[test]
fn closing_a_flexible_pane_gives_its_share_to_a_flexible_neighbor() {
    // The pane to the left would grow first, but it is fixed.
    let mut tab = tab_from_kdl(
        r#"layout { pane split_direction="vertical" { pane size=30; pane; pane; }; }"#,
    );
    let fixed = pane_at(&tab, 0, 0);
    let flexible = pane_at(&tab, 180, 0);
    close_pane_at(&mut tab, 40, 0);
    assert_panes_keep_tiling(&mut tab);
    assert_eq!(geom_of(&tab, fixed).cols.as_usize(), 30);
    assert_eq!(
        geom_of(&tab, flexible).cols.as_percent(),
        Some(100.0),
        "later splits must share out all of the flexible space"
    );
    split_pane_at(&mut tab, 100, 0);
    let right = PaneId::Terminal(TerminalId::new(100));
    assert_panes_keep_tiling(&mut tab);
    assert_eq!(geom_of(&tab, fixed).cols.as_usize(), 30);
    let halves = [flexible, right].map(|id| geom_of(&tab, id).cols.as_usize());
    assert!(halves[0].abs_diff(halves[1]) <= 1, "{halves:?}");
}

#[test]
fn closing_the_only_flexible_pane_keeps_the_bars_one_row_high() {
    for column in ["pane;", "pane; pane;"] {
        let mut tab = tab_from_kdl(&format!(
            r#"layout {{
                pane size=1;
                pane split_direction="vertical" {{ pane size=30 {{ {column} }}; pane; }};
                pane size=1;
            }}"#
        ));
        let bars = [0, DISPLAY.rows - 1].map(|y| pane_at(&tab, 0, y));
        for bar in bars {
            let bar = tab.tiled_panes.get_pane_mut(bar).unwrap();
            bar.set_selectable(false);
        }
        close_pane_at(&mut tab, 100, 30);
        assert_panes_keep_tiling(&mut tab);
        let rows = bars.map(|bar| (geom_of(&tab, bar).y, geom_of(&tab, bar).rows.as_usize()));
        assert_eq!(rows, [(0, 1), (DISPLAY.rows - 1, 1)]);
    }
}

#[test]
fn closing_the_only_flexible_pane_keeps_a_bar_that_is_still_loading() {
    let bar = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:tab-bar",
        &None,
        None,
        None,
    )
    .unwrap();
    let row = |size, run: Option<&RunPluginOrAlias>| TiledPaneLayout {
        split_size: size,
        borderless: run.map(|_| true),
        run: run.cloned().map(Run::Plugin),
        ..Default::default()
    };
    let layout = TiledPaneLayout {
        children: vec![
            row(Some(SplitSize::Fixed(1)), Some(&bar)),
            row(None, None),
            row(Some(SplitSize::Fixed(8)), None),
        ],
        ..Default::default()
    };
    let mut tab = TestTab::new(
        DISPLAY,
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        test_tab_senders(),
    )
    .build();
    tab.apply_layout(
        layout,
        vec![],
        [0, 1].map(|id| (TerminalId::new(id), None)).to_vec(),
        vec![],
        HashMap::from([(bar, vec![PluginId::new(0)])]),
        TEST_TAB_CLIENT,
        None,
    )
    .unwrap();
    let bar = PaneId::Plugin(PluginId::new(0));
    // Only a loaded plugin says that it cannot be selected.
    assert!(tab.get_pane_with_id(bar).unwrap().selectable());
    close_pane_at(&mut tab, 0, 30);
    assert_panes_keep_tiling(&mut tab);
    assert_eq!(geom_of(&tab, bar).rows.as_usize(), 1);
}

/// Splits nested up to `depth` levels, with panes and stacks in them. Each split has a flexible
/// child, as a layout needs to fill any display, and may have fixed ones on either side of it.
#[hegel::composite]
fn split_with_a_flexible_child(tc: &hegel::TestCase, columns: bool, depth: u32) -> TiledPaneLayout {
    let children = tc.draw(generators::integers::<usize>().min_value(2).max_value(3));
    let flexible = tc.draw(generators::integers::<usize>().max_value(children - 1));
    let children = (0..children)
        .map(|index| {
            let mut child = if depth > 1 && tc.draw(generators::booleans()) {
                tc.draw(split_with_a_flexible_child(!columns, depth - 1))
            } else {
                let stacked = tc.draw(generators::integers::<usize>().max_value(3));
                TiledPaneLayout {
                    children_are_stacked: stacked > 1,
                    children: vec![
                        TiledPaneLayout::default();
                        if stacked > 1 { stacked } else { 0 }
                    ],
                    ..Default::default()
                }
            };
            if index != flexible && tc.draw(generators::booleans()) {
                let size = tc.draw(generators::integers::<usize>().min_value(1).max_value(3));
                child.split_size = Some(SplitSize::Fixed(size * if columns { 18 } else { 6 }));
            }
            child
        })
        .collect();
    TiledPaneLayout {
        children_split_direction: if columns {
            SplitDirection::Vertical
        } else {
            SplitDirection::Horizontal
        },
        children,
        ..Default::default()
    }
}

#[hegel::test]
fn panes_tile_the_display_after_every_close(tc: hegel::TestCase) {
    let columns = tc.draw(generators::booleans());
    // Below this depth, the resizer cannot place every pane of some layouts even without a close:
    // it does not relate the fixed panes in one row to the panes of the next.
    let layout = tc.draw(split_with_a_flexible_child(columns, 2));
    let display = Size {
        cols: 400,
        rows: 150,
    };
    // A nested split can ask for more room than its fixed parent has.
    tc.assume(
        layout
            .position_panes_in_space(
                &PaneGeom {
                    cols: full(display.cols),
                    rows: full(display.rows),
                    ..Default::default()
                },
                None,
                false,
                false,
            )
            .is_ok(),
    );
    let mut tab = create_new_tab_with_layout(display, layout);
    assert_panes_tile_the_whole_display(&tab, display);
    loop {
        let panes: Vec<PaneId> = tiled_pane_geoms(&tab)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        if panes.len() == 1 {
            break;
        }
        let closing = tc.draw(generators::sampled_from(panes));
        tab.close_pane(closing, false, None);
        assert_panes_tile_the_whole_display(&tab, display);
        assert!(tab.get_active_pane_id(TEST_TAB_CLIENT).is_some());
    }
}

fn full(cells: usize) -> yinz_types::pane_size::Dimension {
    let mut dimension = yinz_types::pane_size::Dimension::percent(100.0);
    dimension.set_inner(cells);
    dimension
}
