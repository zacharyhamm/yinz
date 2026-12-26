//! Opening a pane in a layout whose largest pane has a fixed width or height. A fixed dimension
//! cannot be divided, so the pane goes where there is room that can be.

use super::*;

const CLIENT: ClientId = TEST_TAB_CLIENT;
const NEW: PaneId = PaneId::Terminal(TerminalId::new(100));

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

/// A tab with the panes of `layout`, numbered from 0 in its order, and the focus on `focused`.
fn tab_with(layout: &str, display: Size, focused: u32) -> Tab {
    let (layout, _) = yinz_config::layout::from_str(layout, "layout".into(), None, None)
        .unwrap()
        .new_tab();
    let mut tab = create_new_tab_with_layout(display, layout);
    let focused = terminal(focused);
    tab.focus_pane_with_id(focused, false, false, CLIENT)
        .unwrap();
    tab
}

/// Alt n opens a pane for a client, which starts from its active pane, and a request with
/// `--no-focus` opens one for none.
fn open(tab: &mut Tab, client: Option<ClientId>) {
    tab.new_pane(
        NEW,
        None,
        None,
        false,
        client.is_some(),
        NewPanePlacement::default(),
        client,
        None,
    )
    .unwrap();
}

const WIDE_FIXED_PANE: &str =
    r#"layout { pane split_direction="vertical" { pane size=110; pane; }; }"#;

#[test]
fn a_new_pane_opens_beside_a_large_pane_of_fixed_width() {
    let display = Size {
        cols: 200,
        rows: 24,
    };
    for focused in [0, 1] {
        for client in [Some(CLIENT), None] {
            let mut tab = tab_with(WIDE_FIXED_PANE, display, focused);
            let context = format!("focus on pane {focused}, opened by {client:?}");
            open(&mut tab, client);
            assert!(
                tab.tiled_panes.panes_contain(&NEW),
                "{context}: the new pane is hidden, but there is room for it"
            );
            assert_panes_tile_the_whole_display(&tab, display);
            let fixed = tab
                .get_pane_with_id(terminal(0))
                .unwrap()
                .position_and_size();
            assert_eq!(fixed.cols.as_usize(), 110, "{context}");
        }
    }
}

#[test]
fn a_new_pane_opens_beside_a_large_pane_of_fixed_height() {
    let display = Size { cols: 70, rows: 60 };
    for focused in [0, 1] {
        for client in [Some(CLIENT), None] {
            let mut tab = tab_with("layout { pane size=35; pane; }", display, focused);
            let context = format!("focus on pane {focused}, opened by {client:?}");
            open(&mut tab, client);
            assert!(
                tab.tiled_panes.panes_contain(&NEW),
                "{context}: the new pane is hidden, but there is room for it"
            );
            assert_panes_tile_the_whole_display(&tab, display);
            let fixed = tab
                .get_pane_with_id(terminal(0))
                .unwrap()
                .position_and_size();
            assert_eq!(fixed.rows.as_usize(), 35, "{context}");
        }
    }
}

/// What a caller asks before it takes a pane from elsewhere has to match what happens then.
#[test]
fn a_tab_reports_room_only_if_a_pane_fits() {
    let display = Size {
        cols: 200,
        rows: 24,
    };
    let mut tab = tab_with(WIDE_FIXED_PANE, display, 0);
    let mut next = 100;
    while tab.tiled_panes.has_room_for_new_pane(None) {
        let id = terminal(next);
        let pane = tab.build_pane(id, None, None, None).unwrap();
        tab.add_tiled_pane(pane, id, false, NewPaneFocus::Shown)
            .unwrap();
        assert!(
            tab.tiled_panes.panes_contain(&id),
            "the tab has room for {id}, but hides it"
        );
        next += 1;
        assert!(next < 200, "the tab never ran out of room");
    }
    assert_panes_tile_the_whole_display(&tab, display);
}

/// What decides where a pane opens, besides the layout and the focus.
#[derive(Clone, Copy, Debug)]
struct Setup {
    display: Size,
    cell: Option<SizeInPixels>,
    stacked_resize: bool,
}

/// A character cell twice as high as it is wide. Without a known cell size, the ratio is 4.
const CELL: Option<SizeInPixels> = Some(SizeInPixels {
    height: 16,
    width: 8,
});

/// As `tab_with`, for a given setup. `None` if the layout does not fit.
fn tab_with_setup(layout: &str, setup: Setup, focused: u32) -> Option<Tab> {
    let (layout, _) = yinz_config::layout::from_str(layout, "layout".into(), None, None)
        .unwrap()
        .new_tab();
    let mut test_tab = TestTab::new(
        setup.display,
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        test_tab_senders(),
    );
    test_tab.shared.character_cell_size = Rc::new(RefCell::new(setup.cell));
    test_tab.shared.stacked_resize = Rc::new(Cell::new(setup.stacked_resize));
    test_tab.shared.stacked_pane_list = Rc::new(Cell::new(false));
    let mut tab = test_tab.build();
    let ids = (0..layout.extract_run_instructions().len())
        .map(|id| (TerminalId::new(id as u32), None))
        .collect();
    tab.apply_layout(layout, vec![], ids, vec![], HashMap::new(), CLIENT, None)
        .ok()?;
    tab.focus_pane_with_id(terminal(focused), false, false, CLIENT)
        .ok()?;
    Some(tab)
}

const FOUR_FIXED_PANES: &str = r#"layout {
    pane size=12 split_direction="vertical" { pane size=40; pane size=40; }
    pane size=12 split_direction="vertical" { pane size=40; pane size=40; }
}"#;
const TWO_FIXED_COLUMNS: &str =
    r#"layout { pane split_direction="vertical" { pane size=50; pane size=50; }; }"#;
const TWO_FLEXIBLE_COLUMNS: &str = r#"layout { pane split_direction="vertical" { pane; pane; }; }"#;
const FIXED_PANE_IN_A_CORNER: &str = r#"layout {
    pane size=12 split_direction="vertical" { pane size=40; pane; }
    pane
}"#;

/// Columns, rows, and whether the pane is in a stack.
fn shape(tab: &Tab, id: PaneId) -> (usize, usize, bool) {
    let geom = tab.get_pane_with_id(id).unwrap().position_and_size();
    (
        geom.cols.as_usize(),
        geom.rows.as_usize(),
        geom.is_stacked(),
    )
}

#[test]
fn a_new_pane_divides_another_pane_if_the_active_one_is_fixed_in_both_directions() {
    let display = Size {
        cols: 120,
        rows: 40,
    };
    for cell in [None, CELL] {
        for client in [Some(CLIENT), None] {
            let setup = Setup {
                display,
                cell,
                stacked_resize: true,
            };
            let mut tab = tab_with_setup(FIXED_PANE_IN_A_CORNER, setup, 0).unwrap();
            assert!(tab.tiled_panes.has_room_for_new_pane(client));
            open(&mut tab, client);
            assert!(tab.tiled_panes.panes_contain(&NEW), "{client:?} {cell:?}");
            assert_eq!(shape(&tab, terminal(0)), (40, 12, false), "{client:?}");
            assert!(!shape(&tab, NEW).2, "{client:?} {cell:?}");
            assert_panes_tile_the_whole_display(&tab, display);
        }
    }
}

#[test]
fn a_new_pane_is_stacked_on_the_active_one_if_no_pane_can_be_divided() {
    for (layout, cols, rows, expected) in [
        (FOUR_FIXED_PANES, 80, 24, (40, 11, true)),
        (TWO_FIXED_COLUMNS, 100, 10, (50, 9, true)),
    ] {
        for cell in [None, CELL] {
            let setup = Setup {
                display: Size { cols, rows },
                cell,
                stacked_resize: true,
            };
            let mut tab = tab_with_setup(layout, setup, 0).unwrap();
            assert!(tab.tiled_panes.has_room_for_new_pane(Some(CLIENT)));
            // Without a client there is no active pane to stack on.
            assert!(!tab.tiled_panes.has_room_for_new_pane(None));
            open(&mut tab, Some(CLIENT));
            assert!(tab.tiled_panes.panes_contain(&NEW), "{cols}x{rows}");
            assert_eq!(shape(&tab, NEW), expected);
            assert_eq!(shape(&tab, terminal(0)), (expected.0, 1, true));

            // The same for a floating pane that goes into the grid.
            let mut tab = tab_with_setup(layout, setup, 0).unwrap();
            let pane = tab.build_pane(NEW, None, None, None).unwrap();
            tab.add_floating_pane(pane, NEW, None, true, Some(CLIENT))
                .unwrap();
            assert!(tab.floating_panes.panes_contain(&NEW));
            assert!(tab.embed_floating_pane(NEW, Some(CLIENT)).unwrap());
            assert_eq!(shape(&tab, NEW), expected);
        }
    }
}

/// The longer side of a flexible pane is the one to divide, even if only the other is long enough.
#[test]
fn flexible_panes_are_divided_in_the_same_direction_as_ever() {
    let display = Size {
        cols: 116,
        rows: 24,
    };
    for (cell, expected) in [(CELL, (58, 23, true)), (None, (58, 12, false))] {
        let setup = Setup {
            display,
            cell,
            stacked_resize: true,
        };
        let mut tab = tab_with_setup(TWO_FLEXIBLE_COLUMNS, setup, 0).unwrap();
        open(&mut tab, Some(CLIENT));
        assert_eq!(shape(&tab, NEW), expected, "{cell:?}");
    }
}

/// A pane of fixed height that is too narrow to divide is stacked on, as a flexible one of its
/// size is.
#[test]
fn a_stack_made_from_a_pane_of_fixed_height_keeps_that_height() {
    for (cols, rows, height) in [(116, 24, 12), (100, 40, 15)] {
        let layout = format!(
            r#"layout {{ pane split_direction="vertical" {{ pane {{ pane size={height}; pane; }}; pane; }}; }}"#
        );
        let mut tab = tab_with(&layout, Size { cols, rows }, 0);
        open(&mut tab, Some(CLIENT));
        let [fixed, new] =
            [terminal(0), NEW].map(|id| tab.get_pane_with_id(id).unwrap().position_and_size());
        assert!(fixed.stacked.is_some() && fixed.stacked == new.stacked);
        assert_eq!(fixed.rows.as_usize() + new.rows.as_usize(), height);
    }
}

/// Three panes too short to divide, in a column of fixed width, beside a stack of two.
const STACK_BESIDE_SHORT_PANES: &str = r#"layout {
    pane split_direction="vertical" {
        pane size=30 { pane; pane; pane; }
        pane stacked=true { pane; pane; }
    }
}"#;
const ONLY_A_STACK: &str = "layout { pane stacked=true { pane; pane; }; }";

/// The open pane of the stack that `member` is in, and all of its panes, for a classic stack and
/// for a stack list.
fn stack_of(tab: &mut Tab, member: PaneId) -> (PaneId, Vec<PaneId>) {
    if let Some(list) = tab
        .stack_list_id_of_member(&member)
        .map(|id| &tab.stack_lists[&id])
    {
        return (list.visible, list.members.clone());
    }
    let members = tab.tiled_panes.pane_ids_in_stack_of_pane_id(&member);
    let mut open = members.iter().copied().filter(|id| {
        let pane = tab.tiled_panes.get_pane(*id).unwrap();
        pane.position_and_size().is_expanded_in_stack()
    });
    let result = open.next().expect("no pane of the stack is open");
    assert_eq!(open.next(), None);
    (result, members)
}

/// The panes of a tab's only stack, which is still a classic one.
fn stacked_panes(tab: &Tab) -> Vec<PaneId> {
    tab.tiled_panes
        .get_panes()
        .filter(|(_, pane)| pane.position_and_size().is_stacked())
        .map(|(id, _)| *id)
        .collect()
}

/// `yinz action new-pane --no-focus`, while the user types in the stack that the pane has to join.
#[test]
fn a_pane_that_opens_for_no_client_leaves_the_focus_in_the_stack_it_joins() {
    let (wide, small) = (
        Size {
            cols: 120,
            rows: 26,
        },
        Size { cols: 80, rows: 24 },
    );
    for lists in [false, true] {
        for (layout, display) in [
            (STACK_BESIDE_SHORT_PANES, wide),
            (FOUR_FIXED_PANES, small),
            (ONLY_A_STACK, small),
        ] {
            for member in [0, 1] {
                let mut tab = tab_with(layout, display, 0);
                if layout == FOUR_FIXED_PANES {
                    // Alt n on a pane that cannot be divided makes the stack.
                    let id = terminal(200);
                    let pane = tab.build_pane(id, None, None, None).unwrap();
                    tab.add_tiled_pane(pane, id, false, NewPaneFocus::Client(CLIENT))
                        .unwrap();
                }
                let stack = stacked_panes(&tab);
                assert_eq!(stack.len(), 2, "{layout}");
                let typing_in = stack[member];
                let context = format!("{layout}, lists={lists}, typing in {typing_in}");
                tab.stacked_pane_list.set(lists);
                tab.sync_stacked_pane_list_mode();
                tab.focus_pane_with_id(typing_in, false, false, CLIENT)
                    .unwrap();

                open(&mut tab, None);
                // As every render does.
                tab.sync_stacked_pane_list_mode();
                assert_eq!(tab.get_active_pane_id(CLIENT), Some(typing_in), "{context}");
                let (open_pane, members) = stack_of(&mut tab, typing_in);
                assert_eq!(open_pane, typing_in, "{context}");
                assert!(members.contains(&NEW), "{context}: {members:?}");
                assert_eq!(tab.pane_is_hidden_stack_list_member(&NEW), lists);
                tab.assert_invariants();

                // The user can go to it.
                tab.focus_pane_with_id(NEW, false, false, CLIENT).unwrap();
                assert_eq!(tab.get_active_pane_id(CLIENT), Some(NEW), "{context}");
                assert_eq!(stack_of(&mut tab, NEW).0, NEW, "{context}");
                tab.assert_invariants();
            }
        }
    }
}

/// The ways to put a pane in a tab without naming a client, none of which asks to leave the focus
/// alone.
#[derive(Clone, Copy, Debug)]
enum Request {
    /// `new-pane --tab-id`.
    InTab,
    /// `new-pane --near-current-pane`.
    NearPane,
    /// A floating pane is embedded by its ID, with the focus on it or not.
    Embed { focused: bool },
    /// `pane-move-to-tab`.
    Move,
}

const REQUESTS: [Request; 5] = [
    Request::InTab,
    Request::NearPane,
    Request::Embed { focused: true },
    Request::Embed { focused: false },
    Request::Move,
];

impl Request {
    fn open(self, tab: &mut Tab) {
        match self {
            Request::InTab => tab
                .new_pane(
                    NEW,
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::default(),
                    None,
                    None,
                )
                .unwrap(),
            Request::NearPane => {
                let (should_focus, leaves_focus_alone) = (false, false);
                tab.new_pane_with_focus(
                    NEW,
                    None,
                    None,
                    false,
                    should_focus,
                    leaves_focus_alone,
                    NewPanePlacement::default(),
                    None,
                    None,
                )
                .unwrap();
            },
            Request::Embed { focused } => {
                let pane = tab.build_pane(NEW, None, None, None).unwrap();
                tab.show_floating_panes();
                tab.add_floating_pane(pane, NEW, None, focused, None)
                    .unwrap();
                if !focused {
                    tab.hide_floating_panes();
                }
                if focused {
                    assert_eq!(tab.get_active_pane_id(CLIENT), Some(NEW));
                }
                tab.toggle_pane_embed_or_floating_for_pane_id(NEW, None)
                    .unwrap();
                tab.hide_floating_panes();
            },
            Request::Move => {
                let pane = tab.build_pane(NEW, None, None, None).unwrap();
                assert!(matches!(
                    tab.accept_extracted_pane(pane, ExtractedPanePlacement::Tiled),
                    AcceptedPane::Accepted
                ));
            },
        }
    }
}

/// Without `--no-focus`, a pane that has to join the stack in use is the open one, and takes what
/// the user types.
#[test]
fn a_pane_that_is_to_be_seen_opens_the_stack_it_joins() {
    let wide = Size {
        cols: 120,
        rows: 26,
    };
    for request in REQUESTS {
        for lists in [false, true] {
            for (layout, display) in [
                (STACK_BESIDE_SHORT_PANES, wide),
                (ONLY_A_STACK, Size { cols: 80, rows: 24 }),
            ] {
                for member in [0, 1] {
                    let mut tab = tab_with(layout, display, 0);
                    let stack = stacked_panes(&tab);
                    assert_eq!(stack.len(), 2, "{layout}");
                    let typing_in = stack[member];
                    let context =
                        format!("{request:?} in {layout}, lists={lists}, typing in {typing_in}");
                    tab.stacked_pane_list.set(lists);
                    tab.sync_stacked_pane_list_mode();
                    tab.focus_pane_with_id(typing_in, false, false, CLIENT)
                        .unwrap();

                    request.open(&mut tab);
                    tab.sync_stacked_pane_list_mode();
                    assert_eq!(tab.get_active_pane_id(CLIENT), Some(NEW), "{context}");
                    let (open_pane, stack) = stack_of(&mut tab, NEW);
                    assert_eq!(open_pane, NEW, "{context}");
                    assert!(stack.contains(&typing_in), "{context}: {stack:?}");
                    tab.assert_invariants();
                }
            }
        }
    }
}

/// The user is in another tab, and finds the new pane when they come back.
#[test]
fn a_pane_that_is_to_be_seen_is_open_when_a_client_comes_back_to_the_tab() {
    for request in REQUESTS {
        if matches!(request, Request::Embed { focused: true }) {
            continue;
        }
        for lists in [false, true] {
            let mut tab = tab_with(ONLY_A_STACK, Size { cols: 80, rows: 24 }, 0);
            tab.stacked_pane_list.set(lists);
            tab.sync_stacked_pane_list_mode();
            let away = tab.drain_connected_clients(None);
            request.open(&mut tab);
            tab.sync_stacked_pane_list_mode();
            assert_eq!(stack_of(&mut tab, NEW).0, NEW, "{request:?}, lists={lists}");
            for (client, mode_info) in away {
                tab.add_client(client, Some(mode_info)).unwrap();
            }
            tab.sync_stacked_pane_list_mode();
            assert_eq!(stack_of(&mut tab, NEW).0, NEW, "{request:?}, lists={lists}");
            assert_eq!(
                tab.get_active_pane_id(CLIENT),
                Some(NEW),
                "{request:?}, lists={lists}"
            );
            tab.assert_invariants();
        }
    }
}

/// In a tab with room, the same requests leave the focus where it is and show the pane beside it.
#[test]
fn a_pane_that_is_to_be_seen_leaves_the_focus_if_a_pane_can_be_divided() {
    for request in REQUESTS {
        let mut tab = tab_with("layout { pane; }", Size { cols: 80, rows: 24 }, 0);
        request.open(&mut tab);
        assert_eq!(
            tab.get_active_pane_id(CLIENT),
            Some(terminal(0)),
            "{request:?}"
        );
        assert!(!shape(&tab, NEW).2, "{request:?}");
        assert!(!shape(&tab, terminal(0)).2, "{request:?}");
        tab.assert_invariants();
    }
}

/// The user went to another tab, which remembers the pane they will come back to.
#[test]
fn a_pane_that_opens_for_no_client_leaves_the_focus_of_a_client_in_another_tab() {
    for lists in [false, true] {
        let mut tab = tab_with(ONLY_A_STACK, Size { cols: 80, rows: 24 }, 0);
        tab.stacked_pane_list.set(lists);
        tab.sync_stacked_pane_list_mode();
        let away = tab.drain_connected_clients(None);
        open(&mut tab, None);
        tab.sync_stacked_pane_list_mode();
        assert_eq!(stack_of(&mut tab, terminal(0)).0, terminal(0));
        for (client, mode_info) in away {
            tab.add_client(client, Some(mode_info)).unwrap();
        }
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(terminal(0)));
        assert_eq!(stack_of(&mut tab, NEW).0, terminal(0), "lists={lists}");
        tab.assert_invariants();
    }
}

#[test]
fn a_pane_that_opens_for_no_client_is_on_top_of_a_stack_that_nobody_types_in() {
    let display = Size {
        cols: 120,
        rows: 26,
    };
    for lists in [false, true] {
        let mut tab = tab_with(STACK_BESIDE_SHORT_PANES, display, 0);
        tab.stacked_pane_list.set(lists);
        tab.sync_stacked_pane_list_mode();
        open(&mut tab, None);
        tab.sync_stacked_pane_list_mode();
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(terminal(0)));
        assert_eq!(stack_of(&mut tab, NEW).0, NEW, "lists={lists}");
        tab.assert_invariants();
    }
}

/// A plugin that shows a hidden pane asks to see it, so the stack that takes it opens on it.
#[test]
fn a_hidden_pane_that_is_shown_opens_the_stack_it_joins() {
    for lists in [false, true] {
        let mut tab = tab_with(ONLY_A_STACK, Size { cols: 80, rows: 24 }, 0);
        tab.stacked_pane_list.set(lists);
        tab.sync_stacked_pane_list_mode();
        let pane = tab.build_pane(NEW, None, None, None).unwrap();
        tab.park_new_pane(pane).unwrap();
        tab.unsuppress_or_expand_pane(NEW, false);
        tab.sync_stacked_pane_list_mode();
        assert_eq!(stack_of(&mut tab, terminal(0)).0, NEW, "lists={lists}");
        assert!(tab.has_non_suppressed_pane_with_pid(&NEW));
        tab.assert_invariants();
    }
}

/// Whether a pane that no stack holds could be divided above the smallest size of a terminal,
/// read from the geometry alone.
fn a_pane_can_be_divided(tab: &Tab) -> bool {
    use yinz_types::pane_size::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
    tab.tiled_panes.get_panes().any(|(_, pane)| {
        let geom = pane.position_and_size();
        let (cols, rows) = (geom.cols.as_usize(), geom.rows.as_usize());
        !geom.is_stacked()
            && cols >= MIN_TERMINAL_WIDTH
            && rows >= MIN_TERMINAL_HEIGHT
            && ((geom.cols.is_percent() && cols > 2 * MIN_TERMINAL_WIDTH)
                || (geom.rows.is_percent() && rows > 2 * MIN_TERMINAL_HEIGHT))
    })
}

/// `has_room_for_new_pane` against the insertion itself, for tabs of all kinds. The two share a
/// decision, so what the check refuses is also tested without it.
#[test]
fn the_check_for_room_agrees_with_the_insertion() {
    let layouts = [
        WIDE_FIXED_PANE,
        "layout { pane size=35; pane; }",
        FOUR_FIXED_PANES,
        TWO_FIXED_COLUMNS,
        TWO_FLEXIBLE_COLUMNS,
        FIXED_PANE_IN_A_CORNER,
        r#"layout { pane split_direction="vertical" { pane size=40; pane size=60 stacked=true { pane; pane; pane; }; }; }"#,
    ];
    let sizes = [(20, 6), (58, 13), (100, 10), (100, 24), (200, 24)];
    let modes = [
        (None, true, true),
        (CELL, true, true),
        (CELL, true, false),
        (None, false, true),
    ];
    let mut answers = std::collections::BTreeSet::new();
    for (layout, (cols, rows)) in layouts
        .iter()
        .flat_map(|layout| sizes.map(|size| (layout, size)))
    {
        for ((cell, stacked_resize, lists), members) in modes
            .iter()
            .flat_map(|mode| [0, 1, 4, 19].map(|members| (*mode, members)))
        {
            for (focused, client) in [(0, Some(CLIENT)), (1, Some(CLIENT)), (0, None)] {
                let setup = Setup {
                    display: Size { cols, rows },
                    cell,
                    stacked_resize,
                };
                let what = format!(
                    "{layout} {setup:?}, lists={lists}, {members} members, focus on {focused}, \
                     for {client:?}"
                );
                let Some(mut tab) = tab_with_setup(layout, setup, focused) else {
                    continue;
                };
                for id in (200..200 + members).map(terminal) {
                    let pane = tab.build_pane(id, None, None, None).unwrap();
                    // A stack that is full takes no more.
                    drop(
                        tab.tiled_panes
                            .add_pane_to_stack_of_pane_id(id, pane, terminal(0)),
                    );
                }
                tab.stacked_pane_list.set(lists);
                tab.sync_stacked_pane_list_mode();
                let folded = tab.has_stack_lists();
                let room = tab.tiled_panes.has_room_for_new_pane(client);
                assert!(
                    room || !tab.tiled_panes.has_room_for_new_pane(None),
                    "{what}: no room for a client, but for none"
                );
                // As every insertion does first.
                tab.dissolve_stack_lists_for_classic_mutation();
                if !room {
                    assert!(!a_pane_can_be_divided(&tab), "{what}");
                    if stacked_resize && let Some(client) = client {
                        let id = terminal(300);
                        let pane = tab.build_pane(id, None, None, None).unwrap();
                        assert!(
                            tab.tiled_panes
                                .add_pane_to_stack_of_active_pane(id, pane, client)
                                .is_some(),
                            "{what}: the active pane could be stacked on"
                        );
                    }
                }
                let pane = tab.build_pane(NEW, None, None, None).unwrap();
                let placed = tab
                    .tiled_panes
                    .insert_pane(NEW, pane, client.into())
                    .is_none();
                assert_eq!(room, placed, "{what}");
                assert_eq!(tab.tiled_panes.panes_contain(&NEW), placed, "{what}");
                answers.insert((client.is_some(), folded, room));
            }
        }
    }
    assert_eq!(answers.len(), 8, "a kind of tab is missing: {answers:?}");
}

/// A tab with this many tiled panes, numbered from 0, and a swap layout that puts all of them in one
/// stack. It has places for two.
fn tab_before_a_stack_of_two_places(panes: usize, lists: bool) -> Tab {
    let swap_layout = r#"layout {
        pane stacked=true { pane; pane; }
        swap_tiled_layout name="stack" { tab { pane stacked=true { pane; pane; }; }; }
    }"#;
    let parsed = yinz_config::layout::from_str(swap_layout, "layout".into(), None, None).unwrap();
    let layout = format!("layout {{ {} }}", "pane; ".repeat(panes));
    let mut tab = tab_with(&layout, Size { cols: 80, rows: 30 }, 0);
    tab.swap_layouts = crate::tab::swap_layouts::SwapLayouts::new(
        (
            parsed.swap_tiled_layouts.clone(),
            parsed.swap_floating_layouts.clone(),
        ),
        tab.display_area.clone(),
    );
    tab.auto_layout = true;
    tab.stacked_pane_list.set(lists);
    tab
}

/// The new pane is the one without a place, although the grid had room beside the active pane
/// before.
#[test]
fn a_swap_layout_without_a_place_for_the_new_pane_opens_its_stack_on_it_only_if_it_is_to_be_seen() {
    for (leaves_focus_alone, expected) in [(false, NEW), (true, terminal(0))] {
        for lists in [false, true] {
            let mut tab = tab_before_a_stack_of_two_places(2, lists);
            tab.new_pane_with_focus(
                NEW,
                None,
                None,
                false,
                false,
                leaves_focus_alone,
                NewPanePlacement::default(),
                None,
                None,
            )
            .unwrap();
            tab.sync_stacked_pane_list_mode();
            let context = format!("leaves_focus_alone={leaves_focus_alone}, lists={lists}");
            let (open_pane, members) = stack_of(&mut tab, NEW);
            assert_eq!(members.len(), 3, "{context}");
            assert_eq!(open_pane, expected, "{context}");
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(expected), "{context}");
            tab.assert_invariants();
        }
    }
}

/// Two users are in panes of their own when one of them opens or embeds a pane. The swap layout
/// brings all panes into one stack, which can be open on one pane only: the new one.
#[test]
fn a_pane_that_one_of_two_users_opens_is_open_in_the_stack_that_a_swap_layout_puts_it_in() {
    const OTHER_CLIENT: ClientId = ClientId::new(2);
    let clients = [CLIENT, OTHER_CLIENT];
    // The clients of a tab are in no particular order, so one round could pass by chance.
    for round in 0..8 {
        for (opener, other) in [(CLIENT, OTHER_CLIENT), (OTHER_CLIENT, CLIENT)] {
            for (panes, opener_in, other_in) in [(2, 0, 1), (2, 1, 0), (3, 0, 2), (3, 2, 1)] {
                for (embeds, lists) in [(false, false), (false, true), (true, false), (true, true)]
                {
                    let context = format!(
                        "round {round}, {panes} panes, client {opener} in {opener_in} opens, \
                         client {other} in {other_in}, embeds={embeds}, lists={lists}"
                    );
                    let mut tab = tab_before_a_stack_of_two_places(panes, lists);
                    tab.update_session_is_mirrored(false);
                    tab.add_client(OTHER_CLIENT, None).unwrap();
                    for (client, pane) in [(opener, opener_in), (other, other_in)] {
                        tab.focus_pane_with_id(terminal(pane), false, false, client)
                            .unwrap();
                    }
                    assert_eq!(tab.get_active_pane_id(opener), Some(terminal(opener_in)));
                    assert_eq!(tab.get_active_pane_id(other), Some(terminal(other_in)));

                    if embeds {
                        let pane = tab.build_pane(NEW, None, None, None).unwrap();
                        tab.show_floating_panes();
                        tab.add_floating_pane(pane, NEW, None, true, Some(opener))
                            .unwrap();
                        tab.toggle_pane_embed_or_floating(opener).unwrap();
                        tab.hide_floating_panes();
                    } else {
                        open(&mut tab, Some(opener));
                    }
                    tab.sync_stacked_pane_list_mode();

                    let (open_pane, members) = stack_of(&mut tab, NEW);
                    assert_eq!(members.len(), panes + 1, "{context}");
                    assert_eq!(open_pane, NEW, "{context}");
                    assert_eq!(
                        clients.map(|client| tab.get_active_pane_id(client)),
                        [Some(NEW); 2],
                        "{context}"
                    );
                    tab.assert_invariants();
                }
            }
        }
    }
}
