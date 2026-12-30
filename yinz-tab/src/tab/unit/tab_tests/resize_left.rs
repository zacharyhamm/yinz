use super::*;

#[test]
pub fn resize_left_with_pane_to_the_left() {
    // ┌─────┬─────┐                    ┌───┬───────┐
    // │     │█████│                    │   │███████│
    // │     │█████│  ==resize=left==>  │   │███████│
    // │     │█████│                    │   │███████│
    // └─────┴─────┘                    └───┴───────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (54, 0),
        (67, 20),
    );
}

#[test]
pub fn resize_left_with_pane_to_the_right() {
    // ┌─────┬─────┐                    ┌───┬───────┐
    // │█████│     │                    │███│       │
    // │█████│     │  ==resize=left==>  │███│       │
    // │█████│     │                    │███│       │
    // └─────┴─────┘                    └───┴───────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (54, 0),
        (67, 20),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_left_and_right() {
    // ┌─────┬─────┬─────┐                    ┌─────┬───┬───────┐
    // │     │█████│     │                    │     │███│       │
    // │     │█████│     │  ==resize=left==>  │     │███│       │
    // │     │█████│     │                    │     │███│       │
    // └─────┴─────┴─────┘                    └─────┴───┴───────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (54, 0),
        (36, 20),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (90, 0),
        (31, 20),
    );
}

#[test]
pub fn resize_left_with_multiple_panes_to_the_left() {
    // ┌─────┬─────┐                    ┌───┬───────┐
    // │     │█████│                    │   │███████│
    // ├─────┤█████│  ==resize=left==>  ├───┤███████│
    // │     │█████│                    │   │███████│
    // └─────┴─────┘                    └───┴───────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_right(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (54, 0),
        (67, 20),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (54, 10),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_left_aligned_top_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // ├─────┼─────┤  ==resize=left==>  ├───┬─┴─────┤
    // │     │█████│                    │   │███████│
    // └─────┴─────┘                    └───┴───────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (54, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (54, 15),
        (67, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 0),
        (60, 15),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_right_aligned_top_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // ├─────┼─────┤  ==resize=left==>  ├───┬─┴─────┤
    // │█████│     │                    │███│       │
    // └─────┴─────┘                    └───┴───────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (54, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (54, 15),
        (67, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 0),
        (60, 15),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_left_aligned_bottom_with_current_pane() {
    // ┌─────┬─────┐                    ┌───┬───────┐
    // │     │█████│                    │   │███████│
    // ├─────┼─────┤  ==resize=left==>  ├───┴─┬─────┤
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 15),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (54, 0),
        (67, 15),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_right_aligned_bottom_with_current_pane() {
    // ┌─────┬─────┐                    ┌───┬───────┐
    // │█████│     │                    │███│       │
    // ├─────┼─────┤  ==resize=left==>  ├───┴─┬─────┤
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (54, 15));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 15),
        (61, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (61, 15),
        (60, 15),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (54, 0),
        (67, 15),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_left_aligned_top_and_bottom_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // ├─────┼─────┤                    ├───┬─┴─────┤
    // │     │█████│  ==resize=left==>  │   │███████│
    // ├─────┼─────┤                    ├───┴─┬─────┤
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 14));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(2)), (0, 14), (54, 8));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(3)), (0, 22), (61, 8));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 22),
        (60, 8),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (54, 14),
        (67, 8),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (61, 0),
        (60, 14),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_right_aligned_top_and_bottom_with_current_pane() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // │     │     │                    │     │     │
    // ├─────┼─────┤                    ├───┬─┴─────┤
    // │█████│     │  ==resize=left==>  │███│       │
    // ├─────┼─────┤                    ├───┴─┬─────┤
    // │     │     │                    │     │     │
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 30,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 14));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(2)), (0, 14), (54, 8));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(3)), (0, 22), (61, 8));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 22),
        (60, 8),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (54, 14),
        (67, 8),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (61, 0),
        (60, 14),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_left_aligned_top_and_bottom_with_panes_above_and_below() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // ├─────┼─────┤                    ├───┬─┴─────┤
    // │     ├─────┤                    │   ├───────┤
    // │     │█████│  ==resize=left==>  │   │███████│
    // │     ├─────┤                    │   ├───────┤
    // ├─────┼─────┤                    ├───┴─┬─────┤
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 70,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 35));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 35),
        (54, 21),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 56),
        (61, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 56),
        (60, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (60, 35),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (54, 35),
        (67, 11),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(7)),
        (54, 46),
        (67, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(8)),
        (54, 51),
        (67, 5),
    );
}

#[test]
pub fn resize_left_with_panes_to_the_right_aligned_top_and_bottom_with_panes_above_and_below() {
    // ┌─────┬─────┐                    ┌─────┬─────┐
    // ├─────┼─────┤                    ├───┬─┴─────┤
    // ├─────┤     │                    ├───┤       │
    // │█████│     │  ==resize=left==>  │███│       │
    // ├─────┤     │                    ├───┤       │
    // ├─────┼─────┤                    ├───┴─┬─────┤
    // └─────┴─────┘                    └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 70,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(3)));
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(5)));
    tab.move_focus_down(TEST_TAB_CLIENT).unwrap();
    tab_resize_down(&mut tab, TEST_TAB_CLIENT);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 35));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 35),
        (54, 11),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 56),
        (61, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 56),
        (60, 14),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (60, 35),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (54, 35),
        (67, 21),
    );
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(7)), (0, 46), (54, 5));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(8)), (0, 51), (54, 5));
}

#[test]
pub fn cannot_resize_left_when_pane_to_the_left_is_at_minimum_width() {
    // ┌─┬─┐                    ┌─┬─┐
    // │ │█│                    │ │█│
    // │ │█│  ==resize=left==>  │ │█│
    // │ │█│                    │ │█│
    // └─┴─┘                    └─┴─┘
    // █ == focused pane

    let size = Size { cols: 10, rows: 20 };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_left(&mut tab, TEST_TAB_CLIENT);

    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .cols
            .as_usize(),
        5,
        "pane 1 columns stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(2)))
            .unwrap()
            .position_and_size()
            .cols
            .as_usize(),
        5,
        "pane 2 columns stayed the same"
    );
}
