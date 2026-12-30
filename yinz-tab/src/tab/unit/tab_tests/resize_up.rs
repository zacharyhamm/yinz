use super::*;

#[test]
fn a_flexible_plugin_and_a_terminal_share_the_available_rows_after_a_resize() {
    let client = ClientId::new(1);
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let terminal = PaneId::Terminal(TerminalId::new(1));
    let plugin = PaneId::Plugin(crate::PluginId::new(2));
    let geometry = |tab: &Tab, id| tab.get_pane_with_id(id).unwrap().position_and_size();
    for stacked in [false, true] {
        let mut tab = create_new_tab(size, stacked);
        let mut pane = tab.build_pane(plugin, None, None, None).unwrap();
        assert!(tab
            .tiled_panes
            .split_pane(terminal, SplitDirection::Horizontal, |geom| {
                pane.set_geom(geom);
                pane
            }));
        tab.tiled_panes.focus_pane(plugin, client);
        let previous = geometry(&tab, plugin);
        tab_resize_up(&mut tab, client);
        let above = geometry(&tab, terminal);
        let below = geometry(&tab, plugin);
        assert!(below.rows.as_usize() > previous.rows.as_usize());
        assert_eq!(above.y, 0);
        assert_eq!(above.rows.as_usize(), below.y);
        assert_eq!(below.y + below.rows.as_usize(), size.rows);
    }
}

#[test]
pub fn resize_up_with_pane_above() {
    // ┌───────────┐                ┌───────────┐
    // │           │                │           │
    // │           │                ├───────────┤
    // ├───────────┤ ==resize=up==> │███████████│
    // │███████████│                │███████████│
    // │███████████│                │███████████│
    // └───────────┘                └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (121, 9));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 9),
        (121, 11),
    );
}

#[test]
pub fn resize_up_with_pane_below() {
    // ┌───────────┐                ┌───────────┐
    // │███████████│                │███████████│
    // │███████████│                ├───────────┤
    // ├───────────┤ ==resize=up==> │           │
    // │           │                │           │
    // │           │                │           │
    // └───────────┘                └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (121, 9));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 9),
        (121, 11),
    );
}

#[test]
pub fn resize_up_with_panes_above_and_below() {
    // ┌───────────┐                ┌───────────┐
    // │           │                │           │
    // │           │                ├───────────┤
    // ├───────────┤                │███████████│
    // │███████████│ ==resize=up==> │███████████│
    // │███████████│                │███████████│
    // ├───────────┤                ├───────────┤
    // │           │                │           │
    // │           │                │           │
    // └───────────┘                └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(1)),
        (0, 0),
        (121, 13),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 13),
        (121, 9),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 22),
        (121, 8),
    );
}

#[test]
pub fn resize_up_with_multiple_panes_above() {
    //
    // ┌─────┬─────┐                 ┌─────┬─────┐
    // │     │     │                 ├─────┴─────┤
    // ├─────┴─────┤  ==resize=up==> │███████████│
    // │███████████│                 │███████████│
    // └───────────┘                 └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 14));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 14),
        (121, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 0),
        (60, 14),
    );
}

#[test]
pub fn resize_up_with_panes_above_aligned_left_with_current_pane() {
    // ┌─────┬─────┐                  ┌─────┬─────┐
    // │     │     │                  │     ├─────┤
    // ├─────┼─────┤  ==resize=up==>  ├─────┤█████│
    // │     │█████│                  │     │█████│
    // └─────┴─────┘                  └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 0),
        (60, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 14),
        (60, 16),
    );
}

#[test]
pub fn resize_up_with_panes_below_aligned_left_with_current_pane() {
    // ┌─────┬─────┐                  ┌─────┬─────┐
    // │     │█████│                  │     │█████│
    // │     │█████│                  │     ├─────┤
    // ├─────┼─────┤  ==resize=up==>  ├─────┤     │
    // │     │     │                  │     │     │
    // │     │     │                  │     │     │
    // └─────┴─────┘                  └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 0),
        (60, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 14),
        (60, 16),
    );
}

#[test]
pub fn resize_up_with_panes_above_aligned_right_with_current_pane() {
    // ┌─────┬─────┐                  ┌─────┬─────┐
    // │     │     │                  │     │     │
    // │     │     │                  ├─────┤     │
    // ├─────┼─────┤  ==resize=up==>  │█████├─────┤
    // │█████│     │                  │█████│     │
    // │█████│     │                  │█████│     │
    // └─────┴─────┘                  └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 14));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 14),
        (61, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 0),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 15),
        (60, 15),
    );
}

#[test]
pub fn resize_up_with_panes_below_aligned_right_with_current_pane() {
    // ┌─────┬─────┐                  ┌─────┬─────┐
    // │█████│     │                  │█████│     │
    // │█████│     │                  ├─────┤     │
    // ├─────┼─────┤  ==resize=up==>  │     ├─────┤
    // │     │     │                  │     │     │
    // │     │     │                  │     │     │
    // └─────┴─────┘                  └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 14));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 14),
        (61, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 0),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 15),
        (60, 15),
    );
}

#[test]
pub fn resize_up_with_panes_above_aligned_left_and_right_with_current_pane() {
    // ┌───┬───┬───┐                  ┌───┬───┬───┐
    // │   │   │   │                  │   │   │   │
    // │   │   │   │                  │   ├───┤   │
    // ├───┼───┼───┤  ==resize=up==>  ├───┤███├───┤
    // │   │███│   │                  │   │███│   │
    // │   │███│   │                  │   │███│   │
    // └───┴───┴───┘                  └───┴───┴───┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 14),
        (30, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (91, 15),
        (30, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (30, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 0),
        (30, 15),
    );
}

#[test]
pub fn resize_up_with_panes_below_aligned_left_and_right_with_current_pane() {
    // ┌───┬───┬───┐                  ┌───┬───┬───┐
    // │   │███│   │                  │   │███│   │
    // │   │███│   │                  │   ├───┤   │
    // ├───┼───┼───┤  ==resize=up==>  ├───┤   ├───┤
    // │   │   │   │                  │   │   │   │
    // │   │   │   │                  │   │   │   │
    // └───┴───┴───┘                  └───┴───┴───┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 14),
        (30, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (91, 15),
        (30, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (30, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 0),
        (30, 15),
    );
}

#[test]
pub fn resize_up_with_panes_above_aligned_left_and_right_with_panes_to_the_left_and_right() {
    // ┌─┬───────┬─┐                  ┌─┬───────┬─┐
    // │ │       │ │                  │ │       │ │
    // │ │       │ │                  │ ├─┬───┬─┤ │
    // ├─┼─┬───┬─┼─┤  ==resize=up==>  ├─┤ │███│ ├─┤
    // │ │ │███│ │ │                  │ │ │███│ │ │
    // │ │ │███│ │ │                  │ │ │███│ │ │
    // └─┴─┴───┴─┴─┘                  └─┴─┴───┴─┴─┘
    // █ == focused pane
    let size = Size {
        cols: 122,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (60, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (60, 0),
        (31, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (91, 0),
        (31, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (60, 14),
        (15, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 15),
        (31, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(7)),
        (75, 14),
        (8, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(8)),
        (83, 14),
        (8, 16),
    );
}

#[test]
pub fn resize_up_with_panes_below_aligned_left_and_right_with_to_the_left_and_right() {
    // ┌─┬─┬───┬─┬─┐                  ┌─┬─┬───┬─┬─┐
    // │ │ │███│ │ │                  │ │ │███│ │ │
    // │ │ │███│ │ │                  │ ├─┴───┴─┤ │
    // ├─┼─┴───┴─┼─┤  ==resize=up==>  ├─┤       ├─┤
    // │ │       │ │                  │ │       │ │
    // │ │       │ │                  │ │       │ │
    // └─┴───────┴─┘                  └─┴───────┴─┘
    // █ == focused pane
    let size = Size {
        cols: 122,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (60, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (60, 0),
        (15, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (91, 0),
        (31, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (60, 14),
        (31, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 15),
        (31, 15),
    );
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(7)), (75, 0), (8, 14));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(8)), (83, 0), (8, 14));
}

#[test]
pub fn cannot_resize_up_when_pane_above_is_at_minimum_height() {
    // ┌───────────┐                ┌───────────┐
    // │           │                │           │
    // ├───────────┤ ==resize=up==> ├───────────┤
    // │███████████│                │███████████│
    // └───────────┘                └───────────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 10,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        5,
        "pane 1 height stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(2)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        5,
        "pane 2 height stayed the same"
    );
}

#[test]
pub fn nondirectional_resize_increase_with_1_pane() {
    let size = Size {
        cols: 121,
        rows: 10,
    };
    let stacked_resize = false; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.get_active_pane(TEST_TAB_CLIENT)
            .unwrap()
            .position_and_size()
            .y,
        0,
        "There is only 1 pane so both coordinates should be 0"
    );

    assert_eq!(
        tab.get_active_pane(TEST_TAB_CLIENT)
            .unwrap()
            .position_and_size()
            .x,
        0,
        "There is only 1 pane so both coordinates should be 0"
    );
}

#[test]
pub fn nondirectional_resize_increase_with_1_pane_with_stacked_resizes() {
    let size = Size {
        cols: 121,
        rows: 10,
    };
    let stacked_resize = true; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.get_active_pane(TEST_TAB_CLIENT)
            .unwrap()
            .position_and_size()
            .y,
        0,
        "There is only 1 pane so both coordinates should be 0"
    );

    assert_eq!(
        tab.get_active_pane(TEST_TAB_CLIENT)
            .unwrap()
            .position_and_size()
            .x,
        0,
        "There is only 1 pane so both coordinates should be 0"
    );
}

#[test]
pub fn nondirectional_resize_increase_with_1_pane_to_left() {
    let size = Size {
        cols: 121,
        rows: 10,
    };
    let stacked_resize = false; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    split_vertically(&mut tab, new_pane_id_1);
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    // should behave like `resize_left_with_pane_to_the_left`
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(2)))
            .unwrap()
            .position_and_size()
            .x,
        54,
        "pane 2 x position"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(2)))
            .unwrap()
            .position_and_size()
            .y,
        0,
        "pane 2 y position"
    );
}

#[test]
pub fn nondirectional_resize_increase_with_2_panes_to_left() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_right(TEST_TAB_CLIENT).unwrap();
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    // should behave like `resize_left_with_multiple_panes_to_the_left`
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (54, 0),
        (67, 20),
    );
}

#[test]
pub fn nondirectional_resize_increase_with_1_pane_to_right_1_pane_above() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(3)), (0, 9), (67, 11));
}

#[test]
pub fn nondirectional_resize_increase_with_1_pane_to_right_1_pane_to_left() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false; // note - this is not the default
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (61, 0),
        (36, 20),
    );
}

#[test]
pub fn nondirectional_resize_increase_with_pane_above_aligned_right_with_current_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, false);
    let right = PaneId::Terminal(TerminalId::new(2));
    let bottom_right = PaneId::Terminal(TerminalId::new(3));
    split_vertically(&mut tab, right);
    split_horizontally(&mut tab, bottom_right);
    assert_tiled_bounds(&tab, bottom_right, (61, 10), (60, 10));

    tab_resize_increase(&mut tab, TEST_TAB_CLIENT);
    assert_tiled_bounds(&tab, bottom_right, (54, 9), (67, 11));
    assert_panes_tile_the_whole_display(&tab, size);
}

#[test]
pub fn custom_cursor_height_width_ratio() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let character_cell_size = Rc::new(RefCell::new(None));
    let tab = create_new_tab_with_cell_size(size, character_cell_size.clone());
    let initial_cursor_height_width_ratio = tab.tiled_panes.cursor_height_width_ratio();
    *character_cell_size.borrow_mut() = Some(SizeInPixels {
        height: 10,
        width: 4,
    });
    let cursor_height_width_ratio_after_update = tab.tiled_panes.cursor_height_width_ratio();
    assert_eq!(
        initial_cursor_height_width_ratio, None,
        "initially no ratio "
    );
    assert_eq!(
        cursor_height_width_ratio_after_update,
        Some(3),
        "ratio updated successfully"
    ); // 10 / 4 == 2.5, rounded: 3
}
