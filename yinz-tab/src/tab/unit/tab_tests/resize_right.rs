use super::*;

#[test]
pub fn resize_right_with_pane_to_the_left() {
    // ┌─────┬─────┐                   ┌───────┬───┐
    // │     │█████│                   │       │███│
    // │     │█████│ ==resize=right==> │       │███│
    // │     │█████│                   │       │███│
    // └─────┴─────┘                   └───────┴───┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (67, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (67, 0),
        (54, 20),
    );
}

#[test]
pub fn resize_right_with_pane_to_the_right() {
    // ┌─────┬─────┐                   ┌───────┬───┐
    // │█████│     │                   │███████│   │
    // │█████│     │ ==resize=right==> │███████│   │
    // │█████│     │                   │███████│   │
    // └─────┴─────┘                   └───────┴───┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (67, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (67, 0),
        (54, 20),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_left_and_right() {
    // ┌─────┬─────┬─────┐                   ┌─────┬───────┬───┐
    // │     │█████│     │                   │     │███████│   │
    // │     │█████│     │ ==resize=right==> │     │███████│   │
    // │     │█████│     │                   │     │███████│   │
    // └─────┴─────┴─────┘                   └─────┴───────┴───┘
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
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 20));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (61, 0),
        (36, 20),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (97, 0),
        (24, 20),
    );
}

#[test]
pub fn resize_right_with_multiple_panes_to_the_left() {
    // ┌─────┬─────┐                   ┌───────┬───┐
    // │     │█████│                   │       │███│
    // ├─────┤█████│ ==resize=right==> ├───────┤███│
    // │     │█████│                   │       │███│
    // └─────┴─────┘                   └───────┴───┘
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
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (67, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (67, 0),
        (54, 20),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (67, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_left_aligned_top_with_current_pane() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // │     │     │                   │     │     │
    // ├─────┼─────┤ ==resize=right==> ├─────┴─┬───┤
    // │     │█████│                   │       │███│
    // └─────┴─────┘                   └───────┴───┘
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
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (61, 0),
        (60, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (67, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (67, 10),
        (54, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_right_aligned_top_with_current_pane() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // │     │     │                   │     │     │
    // ├─────┼─────┤ ==resize=right==> ├─────┴─┬───┤
    // │█████│     │                   │███████│   │
    // └─────┴─────┘                   └───────┴───┘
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
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (61, 0),
        (60, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (67, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (67, 10),
        (54, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_left_aligned_bottom_with_current_pane() {
    // ┌─────┬─────┐                   ┌───────┬───┐
    // │     │█████│                   │       │███│
    // ├─────┼─────┤ ==resize=right==> ├─────┬─┴───┤
    // │     │     │                   │     │     │
    // └─────┴─────┘                   └─────┴─────┘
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
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (67, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (67, 0),
        (54, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (61, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 10),
        (60, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_right_aligned_bottom_with_current_pane() {
    // ┌─────┬─────┐                   ┌───────┬───┐
    // │█████│     │                   │███████│   │
    // ├─────┼─────┤ ==resize=right==> ├─────┬─┴───┤
    // │     │     │                   │     │     │
    // └─────┴─────┘                   └─────┴─────┘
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
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(4)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (67, 10));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (67, 0),
        (54, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 10),
        (61, 10),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 10),
        (60, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_left_aligned_top_and_bottom_with_current_pane() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // │     │     │                   │     │     │
    // ├─────┼─────┤                   ├─────┴─┬───┤
    // │     │█████│ ==resize=right==> │       │███│
    // ├─────┼─────┤                   ├─────┬─┴───┤
    // │     │     │                   │     │     │
    // └─────┴─────┘                   └─────┴─────┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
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
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 10));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(2)), (0, 10), (67, 5));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(3)), (0, 15), (61, 5));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 15),
        (60, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (67, 10),
        (54, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (61, 0),
        (60, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_right_aligned_top_and_bottom_with_current_pane() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // │     │     │                   │     │     │
    // ├─────┼─────┤                   ├─────┴─┬───┤
    // │█████│     │ ==resize=right==> │███████│   │
    // ├─────┼─────┤                   ├─────┬─┴───┤
    // │     │     │                   │     │     │
    // └─────┴─────┘                   └─────┴─────┘
    // █ == focused pane
    let size = Size {
        cols: 121,
        rows: 20,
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
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 10));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(2)), (0, 10), (67, 5));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(3)), (0, 15), (61, 5));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 15),
        (60, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (67, 10),
        (54, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (61, 0),
        (60, 10),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_left_aligned_top_and_bottom_with_panes_above_and_below() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // ├─────┼─────┤                   ├─────┴─┬───┤
    // │     ├─────┤                   │       ├───┤
    // │     │█████│ ==resize=right==> │       │███│
    // │     ├─────┤                   │       ├───┤
    // ├─────┼─────┤                   ├─────┬─┴───┤
    // └─────┴─────┘                   └─────┴─────┘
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
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 31));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 31),
        (67, 21),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 52),
        (61, 18),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 52),
        (60, 18),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (60, 31),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (67, 31),
        (54, 11),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(7)),
        (67, 42),
        (54, 5),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(8)),
        (67, 47),
        (54, 5),
    );
}

#[test]
pub fn resize_right_with_panes_to_the_right_aligned_top_and_bottom_with_panes_above_and_below() {
    // ┌─────┬─────┐                   ┌─────┬─────┐
    // ├─────┼─────┤                   ├─────┴─┬───┤
    // ├─────┤     │                   ├───────┤   │
    // │█████│     │ ==resize=right==> │███████│   │
    // ├─────┤     │                   ├───────┤   │
    // ├─────┼─────┤                   ├─────┬─┴───┤
    // └─────┴─────┘                   └─────┴─────┘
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
    tab_resize_up(&mut tab, TEST_TAB_CLIENT);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(6)));
    tab.move_focus_left(TEST_TAB_CLIENT).unwrap();
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(7)));
    split_horizontally(&mut tab, PaneId::Terminal(TerminalId::new(8)));
    tab.move_focus_up(TEST_TAB_CLIENT).unwrap();
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(1)), (0, 0), (61, 31));
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(2)),
        (0, 31),
        (67, 11),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(3)),
        (0, 52),
        (61, 18),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(4)),
        (61, 52),
        (60, 18),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(5)),
        (61, 0),
        (60, 31),
    );
    assert_tiled_bounds(
        &tab,
        PaneId::Terminal(TerminalId::new(6)),
        (67, 31),
        (54, 21),
    );
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(7)), (0, 42), (67, 5));
    assert_tiled_bounds(&tab, PaneId::Terminal(TerminalId::new(8)), (0, 47), (67, 5));
}

#[test]
pub fn cannot_resize_right_when_pane_to_the_left_is_at_minimum_width() {
    // ┌─┬─┐                   ┌─┬─┐
    // │ │█│                   │ │█│
    // │ │█│ ==resize=right==> │ │█│
    // │ │█│                   │ │█│
    // └─┴─┘                   └─┴─┘
    // █ == focused pane
    let size = Size { cols: 10, rows: 20 };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    split_vertically(&mut tab, PaneId::Terminal(TerminalId::new(2)));
    tab_resize_right(&mut tab, TEST_TAB_CLIENT);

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

#[test]
pub fn cannot_resize_right_when_pane_has_fixed_columns() {
    // ┌──┬──┐                   ┌──┬──┐
    // │██│  │                   │██│  │
    // │██│  │ ==resize=right==> │██│  │
    // │██│  │                   │██│  │
    // └──┴──┘                   └──┴──┘
    // █ == focused pane

    let size = Size {
        cols: 121,
        rows: 20,
    };

    let fixed_child = TiledPaneLayout {
        split_size: Some(SplitSize::Fixed(60)),
        ..Default::default()
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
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
            .cols
            .as_usize(),
        60,
        "pane 1 height stayed the same"
    );
    assert_eq!(
        tab.tiled_panes
            .get_pane(PaneId::Terminal(crate::TerminalId::new(1)))
            .unwrap()
            .position_and_size()
            .cols
            .as_usize(),
        61,
        "pane 2 height stayed the same"
    );
}
