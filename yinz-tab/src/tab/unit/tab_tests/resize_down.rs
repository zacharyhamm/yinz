use super::*;

#[test]
pub fn resize_down_with_pane_above() {
    // ┌───────────┐                  ┌───────────┐
    // │           │                  │           │
    // │           │                  │           │
    // ├───────────┤ ==resize=down==> │           │
    // │███████████│                  ├───────────┤
    // │███████████│                  │███████████│
    // │███████████│                  │███████████│
    // └───────────┘                  └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, new_pane_id, (0, 11), (121, 9));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(1)),
        (0, 0),
        (121, 11),
    );
}

#[test]
pub fn resize_down_with_pane_below() {
    // ┌───────────┐                  ┌───────────┐
    // │███████████│                  │███████████│
    // │███████████│                  │███████████│
    // ├───────────┤ ==resize=down==> │███████████│
    // │           │                  ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, new_pane_id, (0, 11), (121, 9));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(1)),
        (0, 0),
        (121, 11),
    );
}

#[test]
pub fn resize_down_with_panes_above_and_below() {
    // ┌───────────┐                  ┌───────────┐
    // │           │                  │           │
    // │           │                  │           │
    // ├───────────┤                  ├───────────┤
    // │███████████│ ==resize=down==> │███████████│
    // │███████████│                  │███████████│
    // │███████████│                  │███████████│
    // ├───────────┤                  │███████████│
    // │           │                  ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let first_pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    let new_pane_id_2 = PaneId::Terminal(crate::TerminalId::new(3));
    split_horizontally(&mut tab, new_pane_id_1);
    split_horizontally(&mut tab, new_pane_id_2);
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, new_pane_id_1, (0, 15), (121, 9));
    assert_tiled_bounds(&tab, new_pane_id_2, (0, 24), (121, 6));
    assert_tiled_bounds(&tab, first_pane_id, (0, 0), (121, 15));
}

#[test]
pub fn resize_down_with_multiple_panes_above() {
    //
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // ├─────┴─────┤  ==resize=down==>  │     │     │
    // │███████████│                    ├─────┴─────┤
    // │███████████│                    │███████████│
    // └───────────┘                    └───────────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let first_pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    let new_pane_id_2 = PaneId::Terminal(crate::TerminalId::new(3));
    split_horizontally(&mut tab, new_pane_id_1);
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, new_pane_id_2);
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, new_pane_id_1, (0, 16), (121, 14));
    assert_tiled_bounds(&tab, new_pane_id_2, (61, 0), (60, 16));
    assert_tiled_bounds(&tab, first_pane_id, (0, 0), (61, 16));
}

#[test]
pub fn resize_down_with_panes_above_aligned_left_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // │     │     │                    │     │     │
    // ├─────┼─────┤  ==resize=down==>  ├─────┤     │
    // │     │█████│                    │     ├─────┤
    // │     │█████│                    │     │█████│
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let pane_above_and_left = PaneId::Terminal(crate::TerminalId::new(1));
    let pane_to_the_left = PaneId::Terminal(crate::TerminalId::new(2));
    let focused_pane = PaneId::Terminal(crate::TerminalId::new(3));
    let pane_above = PaneId::Terminal(crate::TerminalId::new(4));
    split_horizontally(&mut tab, pane_to_the_left);
    split_vertically(&mut tab, focused_pane);
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.vertical_split(pane_above, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, focused_pane, (61, 16), (60, 14));
    assert_tiled_bounds(&tab, pane_above_and_left, (0, 0), (61, 15));
    assert_tiled_bounds(&tab, pane_above, (61, 0), (60, 16));
    assert_tiled_bounds(&tab, pane_to_the_left, (0, 15), (61, 15));
}

#[test]
pub fn resize_down_with_panes_below_aligned_left_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │█████│                    │     │█████│
    // │     │█████│                    │     │█████│
    // ├─────┼─────┤  ==resize=down==>  ├─────┤█████│
    // │     │     │                    │     ├─────┤
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let pane_to_the_left = PaneId::Terminal(crate::TerminalId::new(1));
    let pane_below_and_left = PaneId::Terminal(crate::TerminalId::new(2));
    let pane_below = PaneId::Terminal(crate::TerminalId::new(3));
    let focused_pane = PaneId::Terminal(crate::TerminalId::new(4));
    split_horizontally(&mut tab, pane_below_and_left);
    tab.vertical_split(pane_below, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, focused_pane);
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, focused_pane, (61, 0), (60, 16));
    assert_tiled_bounds(&tab, pane_to_the_left, (0, 0), (61, 15));
    assert_tiled_bounds(&tab, pane_below, (61, 16), (60, 14));
    assert_tiled_bounds(&tab, pane_below_and_left, (0, 15), (61, 15));
}

#[test]
pub fn resize_down_with_panes_above_aligned_right_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // │     │     │                    │     │     │
    // ├─────┼─────┤  ==resize=down==>  │     ├─────┤
    // │█████│     │                    ├─────┤     │
    // │█████│     │                    │█████│     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let pane_above = PaneId::Terminal(crate::TerminalId::new(1));
    let focused_pane = PaneId::Terminal(crate::TerminalId::new(2));
    let pane_to_the_right = PaneId::Terminal(crate::TerminalId::new(3));
    let pane_above_and_right = PaneId::Terminal(crate::TerminalId::new(4));
    split_horizontally(&mut tab, focused_pane);
    split_vertically(&mut tab, pane_to_the_right);
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, pane_above_and_right);
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, focused_pane, (0, 16), (61, 14));
    assert_tiled_bounds(&tab, pane_above, (0, 0), (61, 16));
    assert_tiled_bounds(&tab, pane_to_the_right, (61, 15), (60, 15));
    assert_tiled_bounds(&tab, pane_above_and_right, (61, 0), (60, 15));
}

#[test]
pub fn resize_down_with_panes_below_aligned_right_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │█████│     │                    │█████│     │
    // │█████│     │                    │█████│     │
    // ├─────┼─────┤  ==resize=down==>  │█████├─────┤
    // │     │     │                    ├─────┤     │
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let focused_pane = PaneId::Terminal(crate::TerminalId::new(1));
    let pane_below = PaneId::Terminal(crate::TerminalId::new(2));
    let pane_below_and_right = PaneId::Terminal(crate::TerminalId::new(3));
    let pane_to_the_right = PaneId::Terminal(crate::TerminalId::new(4));
    tab.horizontal_split(pane_below, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    split_vertically(&mut tab, pane_below_and_right);
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, pane_to_the_right);
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, focused_pane, (0, 0), (61, 16));
    assert_tiled_bounds(&tab, pane_below, (0, 16), (61, 14));
    assert_tiled_bounds(&tab, pane_below_and_right, (61, 15), (60, 15));
    assert_tiled_bounds(&tab, pane_to_the_right, (61, 0), (60, 15));
}

#[test]
pub fn resize_down_with_panes_above_aligned_left_and_right_with_current_pane() {
    // ┌───┬───┬───┐                    ┌───┬───┬───┐
    // │   │   │   │                    │   │   │   │
    // │   │   │   │                    │   │   │   │
    // ├───┼───┼───┤  ==resize=down==>  ├───┤   ├───┤
    // │   │███│   │                    │   ├───┤   │
    // │   │███│   │                    │   │███│   │
    // └───┴───┴───┘                    └───┴───┴───┘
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
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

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
        (61, 16),
        (30, 14),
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
        (30, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 0),
        (30, 15),
    );
}

#[test]
pub fn resize_down_with_panes_below_aligned_left_and_right_with_current_pane() {
    // ┌───┬───┬───┐                    ┌───┬───┬───┐
    // │   │███│   │                    │   │███│   │
    // │   │███│   │                    │   │███│   │
    // ├───┼───┼───┤  ==resize=down==>  ├───┤███├───┤
    // │   │   │   │                    │   ├───┤   │
    // │   │   │   │                    │   │   │   │
    // └───┴───┴───┘                    └───┴───┴───┘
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
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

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
        (61, 16),
        (30, 14),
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
        (30, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (91, 0),
        (30, 15),
    );
}

#[test]
pub fn resize_down_with_panes_above_aligned_left_and_right_with_panes_to_the_left_and_right() {
    // ┌─┬───────┬─┐                    ┌─┬───────┬─┐
    // │ │       │ │                    │ │       │ │
    // │ │       │ │                    │ │       │ │
    // ├─┼─┬───┬─┼─┤  ==resize=down==>  ├─┤       ├─┤
    // │ │ │███│ │ │                    │ ├─┬───┬─┤ │
    // │ │ │███│ │ │                    │ │ │███│ │ │
    // └─┴─┴───┴─┴─┘                    └─┴─┴───┴─┴─┘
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
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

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
        (31, 16),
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
        (60, 16),
        (15, 14),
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
        (75, 16),
        (8, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(8)),
        (83, 16),
        (8, 14),
    );
}

#[test]
pub fn resize_down_with_panes_below_aligned_left_and_right_with_to_the_left_and_right() {
    // ┌─┬─┬───┬─┬─┐                    ┌─┬─┬───┬─┬─┐
    // │ │ │███│ │ │                    │ │ │███│ │ │
    // │ │ │███│ │ │                    │ │ │███│ │ │
    // ├─┼─┴───┴─┼─┤  ==resize=down==>  ├─┤ │███│ ├─┤
    // │ │       │ │                    │ ├─┴───┴─┤ │
    // │ │       │ │                    │ │       │ │
    // └─┴───────┴─┘                    └─┴───────┴─┘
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
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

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
        (15, 16),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (91, 0),
        (31, 15),
    );
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(5)), (75, 0), (8, 16));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(6)), (83, 0), (8, 16));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(7)),
        (60, 16),
        (31, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(8)),
        (91, 15),
        (31, 15),
    );
}

#[test]
pub fn cannot_resize_down_when_pane_below_is_at_minimum_height() {
    // ┌───────────┐                  ┌───────────┐
    // │███████████│                  │███████████│
    // ├───────────┤ ==resize=down==> ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 10,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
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
pub fn cannot_resize_down_when_pane_has_fixed_rows() {
    // ┌───────────┐                  ┌───────────┐
    // │███████████│                  │███████████│
    // ├───────────┤ ==resize=down==> ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };

    let fixed_child = TiledPaneLayout {
        split_size: Some(SplitSize::Fixed(10)),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Horizontal,
        children: vec![fixed_child, TiledPaneLayout::default()],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(size, initial_layout);
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(0)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 1 height stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 2 height stayed the same"
    );
}

#[test]
pub fn cannot_resize_down_when_pane_below_has_fixed_rows() {
    // ┌───────────┐                  ┌───────────┐
    // │███████████│                  │███████████│
    // ├───────────┤ ==resize=down==> ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };

    let fixed_child = TiledPaneLayout {
        split_size: Some(SplitSize::Fixed(10)),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Horizontal,
        children: vec![TiledPaneLayout::default(), fixed_child],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(size, initial_layout);
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(0)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 1 height stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 2 height stayed the same"
    );
}

#[test]
pub fn cannot_resize_up_when_pane_below_has_fixed_rows() {
    // ┌───────────┐                  ┌───────────┐
    // │███████████│                  │███████████│
    // ├───────────┤ ==resize=down==> ├───────────┤
    // │           │                  │           │
    // └───────────┘                  └───────────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };

    let fixed_child = TiledPaneLayout {
        split_size: Some(SplitSize::Fixed(10)),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Horizontal,
        children: vec![TiledPaneLayout::default(), fixed_child],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(size, initial_layout);
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(0)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 1 height stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .rows
            .as_usize(),
        10,
        "pane 2 height stayed the same"
    );
}
