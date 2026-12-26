//! A tab of the shipped default layout whose last tiled pane is gone while a floating pane stays.
//! The bars must keep their rows and the area between them must stay usable.

use super::agent_layout_admission::{
    default_tab, shipped_layout, tab_with_swap_layouts_of, SHELL, STATUS_BAR, TAB_BAR,
};
use super::*;
use crate::ui::loading_indication::LoadingIndication;
use yinz_types::pane_size::PaneGeom;

const CLIENT: ClientId = ClientId::new(1);
const FLOATING: PaneId = PaneId::Terminal(TerminalId::new(2));
const NEW: PaneId = PaneId::Terminal(TerminalId::new(3));

#[derive(Clone, Copy, Debug)]
enum Departure {
    Close,
    MoveToAnotherTab,
}

/// Column, row, columns and rows.
type Area = (usize, usize, usize, usize);

/// Position and size on screen. How a size is declared may differ between two layouts.
fn area(tab: &Tab, id: PaneId) -> Area {
    let geom: PaneGeom = tab
        .get_pane_with_id(id)
        .unwrap_or_else(|| panic!("{id:?} left the tab"))
        .position_and_size();
    (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize())
}

fn bars(tab: &Tab) -> [Area; 2] {
    [TAB_BAR, STATUS_BAR].map(|bar| area(tab, bar))
}

/// The default tab with one hidden floating pane, and where its bars and its shell are.
fn tab_with_hidden_floating_pane() -> (Tab, [Area; 2], Area) {
    let mut tab = default_tab();
    let (bars_before, shell) = (bars(&tab), area(&tab, SHELL));
    tab.new_pane(
        FLOATING,
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(None),
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.hide_floating_panes();
    assert_eq!(bars(&tab), bars_before);
    (tab, bars_before, shell)
}

fn remove_last_tiled_pane(tab: &mut Tab, departure: Departure) {
    match departure {
        Departure::Close => tab.close_pane(SHELL, false, Some(0)),
        Departure::MoveToAnotherTab => {
            assert!(tab.extract_pane_leaving_tab(SHELL, true).is_some());
            tab.ensure_selectable_focus(CLIENT).unwrap();
        },
    }
    assert!(!tab.has_pane_with_pid(&SHELL));
}

#[test]
fn bars_keep_their_rows_when_the_last_tiled_pane_leaves_a_floating_pane() {
    for departure in [Departure::Close, Departure::MoveToAnotherTab] {
        let (mut tab, bars_before, _) = tab_with_hidden_floating_pane();
        remove_last_tiled_pane(&mut tab, departure);
        assert_eq!(bars(&tab), bars_before, "after {departure:?}");
    }
}

#[test]
fn a_floating_pane_left_alone_can_be_embedded_between_the_bars() {
    for departure in [Departure::Close, Departure::MoveToAnotherTab] {
        let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
        remove_last_tiled_pane(&mut tab, departure);
        assert!(
            tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap(),
            "no room to embed after {departure:?}"
        );
        assert_eq!(area(&tab, FLOATING), free, "after {departure:?}");
        assert_eq!(bars(&tab), bars_before, "after {departure:?}");
        assert_eq!(
            tab.swap_layout_info(),
            (Some("BASE".to_owned()), false),
            "the layout is still in use, so later panes follow it"
        );
    }
}

/// Also a pane that is to split another one or to be stacked with it: none is there.
#[test]
fn a_new_pane_fills_the_area_that_the_last_tiled_pane_left() {
    let tiled = |direction| NewPanePlacement::Tiled {
        direction,
        borderless: None,
    };
    let stacked = |pane_id_to_stack_under| NewPanePlacement::Stacked {
        pane_id_to_stack_under,
        borderless: None,
    };
    let placements = [
        tiled(None),
        tiled(Some(Direction::Right)),
        tiled(Some(Direction::Down)),
        stacked(None),
        stacked(Some(FLOATING)),
    ];
    for departure in [Departure::Close, Departure::MoveToAnotherTab] {
        for placement in &placements {
            for (client, focus) in [(Some(CLIENT), true), (Some(CLIENT), false), (None, false)] {
                let case = format!("{placement:?} for {client:?} after {departure:?}");
                let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
                remove_last_tiled_pane(&mut tab, departure);
                tab.new_pane(
                    NEW,
                    None,
                    None,
                    false,
                    focus,
                    placement.clone(),
                    client,
                    None,
                )
                .unwrap();
                assert!(
                    tab.tiled_panes.panes_contain(&NEW),
                    "the new pane is hidden: {case}"
                );
                assert_eq!(area(&tab, NEW), free, "{case}");
                assert_eq!(bars(&tab), bars_before, "{case}");
                assert_eq!(
                    tab.get_active_pane_id(CLIENT),
                    Some(if focus { NEW } else { FLOATING }),
                    "{case}"
                );
            }
        }
    }
}

/// A split without focus names the pane to split, and only the floating pane can be named here.
#[test]
fn a_split_of_the_floating_pane_fills_the_area_that_the_last_tiled_pane_left() {
    for departure in [Departure::Close, Departure::MoveToAnotherTab] {
        for (vertical, floating_shown) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let case = format!("vertical: {vertical}, floating pane shown: {floating_shown}");
            let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
            remove_last_tiled_pane(&mut tab, departure);
            if floating_shown {
                tab.show_floating_panes();
            } else {
                tab.hide_floating_panes();
            }
            let split = if vertical {
                Tab::vertical_split_of_pane_id
            } else {
                Tab::horizontal_split_of_pane_id
            };
            split(&mut tab, NEW, None, None, FLOATING, None, Some(true)).unwrap();
            assert!(
                tab.tiled_panes.panes_contain(&NEW),
                "the new pane is hidden: {case} after {departure:?}"
            );
            assert_eq!(area(&tab, NEW), free, "{case} after {departure:?}");
            assert_eq!(bars(&tab), bars_before, "{case} after {departure:?}");
            assert!(tab.get_pane_with_id(NEW).unwrap().borderless());
            assert_eq!(tab.floating_panes.panes_are_visible(), floating_shown);
        }
    }
}

/// The first worker of a floating agent has no tiled pane to split. If no swap layout places it, it
/// gets the free area as well.
#[test]
fn a_worker_of_a_floating_agent_fills_the_area_that_the_last_tiled_pane_left() {
    for auto_layout in [true, false] {
        let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
        remove_last_tiled_pane(&mut tab, Departure::Close);
        tab.auto_layout = auto_layout;
        tab.swap_layouts.set_is_tiled_damaged();
        assert_eq!(
            tab.admit_controller_worker(FLOATING, NEW, None, None),
            Ok(()),
            "automatic layout: {auto_layout}"
        );
        assert_eq!(area(&tab, NEW), free, "automatic layout: {auto_layout}");
        assert_eq!(bars(&tab), bars_before, "automatic layout: {auto_layout}");
    }
}

/// Unselectable panes can also cover the whole tab, like the panels of a dashboard or a status bar
/// that an older version let grow. The screen reports a pane that is in no tab as an error, but a
/// hidden one would run without anyone knowing.
#[test]
fn a_split_is_refused_when_bars_cover_the_tab() {
    type Split = fn(&mut Tab, PaneId, Direction, Option<ClientId>, bool) -> Result<()>;
    let by_client: Split = |tab, id, direction, client, focus| {
        let placement = NewPanePlacement::Tiled {
            direction: Some(direction),
            borderless: None,
        };
        tab.new_pane(id, None, None, false, focus, placement, client, None)
    };
    let by_pane_id: Split = |tab, id, direction, _, _| match direction {
        Direction::Right => tab.vertical_split_of_pane_id(id, None, None, FLOATING, None, None),
        _ => tab.horizontal_split_of_pane_id(id, None, None, FLOATING, None, None),
    };
    let splits = [
        ("focused", by_client, Some(CLIENT), true),
        ("without focus", by_client, Some(CLIENT), false),
        ("without a client", by_client, None, false),
        ("by pane ID", by_pane_id, None, false),
    ];
    for (name, split, client, focus) in splits {
        for direction in [Direction::Right, Direction::Down] {
            for floating_shown in [true, false] {
                let case = format!("{name}, {direction:?}, floating pane shown: {floating_shown}");
                let mut tab = restored_tab(
                    r#"pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                       pane borderless=true { plugin location="yinz:status-bar"; }"#,
                );
                for bar in [TAB_BAR, STATUS_BAR] {
                    tab.set_pane_selectable(bar, false);
                }
                let Size { cols, rows } = tab.size;
                let covered = [(0, 0, cols, 1), (0, 1, cols, rows - 1)];
                assert_eq!(bars(&tab), covered);
                if floating_shown {
                    tab.show_floating_panes();
                } else {
                    tab.hide_floating_panes();
                }
                split(&mut tab, NEW, direction, client, focus).unwrap();
                assert!(!tab.has_pane_with_pid(&NEW), "the pane is hidden: {case}");
                assert_eq!(bars(&tab), covered, "{case}");
            }
        }
    }
}

/// A side bar can also grow over the free area. Taking the bars off the display then leaves one row.
#[test]
fn floating_panes_open_over_bars_that_cover_the_tab() {
    let size = Size {
        cols: 120,
        rows: 30,
    };
    let content = PaneId::Terminal(TerminalId::new(1));
    let mut tab = tab_with_bars_around(content, "pane size=1\npane { pane; pane size=1; }", size);
    tab.set_pane_selectable(content, false);
    for size in [
        size,
        Size {
            cols: 100,
            rows: 40,
        },
    ] {
        tab.resize_whole_tab(size).unwrap();
        let Size { cols, rows } = size;
        for pane in [FLOATING, NEW] {
            tab.new_pane(
                pane,
                None,
                None,
                false,
                true,
                NewPanePlacement::Floating(None),
                Some(CLIENT),
                None,
            )
            .unwrap();
            assert!(tab.floating_panes.panes_contain(&pane), "on {size:?}");
        }
        let (_, _, floating_cols, floating_rows) = area(&tab, FLOATING);
        assert_eq!((floating_cols, floating_rows), (cols / 2, rows / 2));
        for pane in [FLOATING, NEW] {
            tab.close_pane(pane, false, None);
        }
    }
}

/// Resizing the terminal and cycling the swap layouts lay the tab out again.
#[test]
fn bars_follow_a_resize_while_only_a_floating_pane_is_left() {
    for departure in [Departure::Close, Departure::MoveToAnotherTab] {
        let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
        let size = tab.size;
        remove_last_tiled_pane(&mut tab, departure);
        for (cols, rows) in [(200, 40), (240, 60), (size.cols, size.rows)] {
            tab.resize_whole_tab(Size { cols, rows }).unwrap();
            let [tab_bar, status_bar] = bars_before;
            assert_eq!(
                bars(&tab),
                [
                    (0, 0, cols, tab_bar.3),
                    (0, rows - status_bar.3, cols, status_bar.3)
                ],
                "after {departure:?} and a resize to {cols}x{rows}"
            );
        }
        assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
        assert_eq!(area(&tab, FLOATING), free);
    }
}

#[test]
fn bars_keep_their_rows_when_layouts_are_cycled_without_a_tiled_pane() {
    let (mut tab, bars_before, free) = tab_with_hidden_floating_pane();
    remove_last_tiled_pane(&mut tab, Departure::Close);
    tab.hide_floating_panes();
    tab.next_swap_layout().unwrap();
    assert_eq!(bars(&tab), bars_before);
    tab.previous_swap_layout().unwrap();
    assert_eq!(bars(&tab), bars_before);
    assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
    assert_eq!(area(&tab, FLOATING), free);
}

/// The tab bar gets a second row for the tab groups, which appear and disappear at any time.
#[test]
fn the_tab_bar_follows_the_tab_groups_while_only_a_floating_pane_is_left() {
    let (mut tab, [tab_bar, status_bar], free) = tab_with_hidden_floating_pane();
    remove_last_tiled_pane(&mut tab, Departure::Close);
    for (groups, rows) in [(2, 2), (1, 1), (2, 2)] {
        tab.set_tab_group_count(groups).unwrap();
        assert_eq!(
            bars(&tab),
            [(tab_bar.0, tab_bar.1, tab_bar.2, rows), status_bar],
            "with {groups} groups"
        );
    }
    assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
    assert_eq!(
        area(&tab, FLOATING),
        (free.0, free.1 + 1, free.2, free.3 - 1)
    );
}

/// A tab of `size` with the panes of `layout`, all of them bars except the one with the ID `content`.
fn tab_with_bars_around(content: PaneId, layout: &str, size: Size) -> Tab {
    let layout = format!("layout {{\n{layout}\n}}");
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), &layout);
    let bars: Vec<PaneId> = tab.get_tiled_panes().map(|(id, _)| *id).collect();
    assert!(bars.contains(&content));
    for bar in bars.into_iter().filter(|id| *id != content) {
        tab.set_pane_selectable(bar, false);
    }
    tab
}

fn areas_of_bars(tab: &Tab, content: PaneId) -> Vec<(PaneId, Area)> {
    tab.get_tiled_panes()
        .filter(|(id, _)| **id != content)
        .map(|(id, _)| (*id, area(tab, *id)))
        .collect()
}

/// Bars on any side stay where they would be around a content pane, also after the display was too
/// small for one, and whether or not the layout is still applied by itself.
#[test]
fn side_bars_keep_their_places_without_a_tiled_pane() {
    const DISPLAY: Size = Size {
        cols: 120,
        rows: 40,
    };
    // The panes are numbered from 0, those of the outer splits first.
    let layouts = [
        (
            1,
            r#"pane split_direction="vertical" { pane size=20; pane; pane size=30; }"#,
        ),
        (
            3,
            r#"pane size=2
               pane split_direction="vertical" { pane size=20; pane; }
               pane size=1"#,
        ),
        (
            2,
            r#"pane split_direction="vertical" { pane size="20%"; pane; pane size=10; }
               pane size=2"#,
        ),
        (
            2,
            r#"pane split_direction="vertical" {
                   pane size=25
                   pane { pane size=1; pane; }
               }"#,
        ),
        (
            2,
            r#"pane split_direction="vertical" {
                   pane { pane size=1; pane; }
                   pane size=25
               }"#,
        ),
        (2, "pane size=1\npane size=2\npane"),
        (0, "pane\npane size=1"),
    ];
    let new_sizes = [
        (120, 40),
        (200, 60),
        (90, 30),
        (5, 2),
        (110, 45),
        (5, 45),
        (110, 2),
        (121, 41),
        (120, 40),
    ];
    for (content, layout) in layouts {
        let content = PaneId::Terminal(TerminalId::new(content));
        for (damaged, new_sizes) in [
            (false, &[][..]),
            (true, &[]),
            (false, &new_sizes),
            (true, &new_sizes),
        ] {
            let mut full = tab_with_bars_around(content, layout, DISPLAY);
            let mut empty = tab_with_bars_around(content, layout, DISPLAY);
            let floating = PaneId::Terminal(TerminalId::new(100));
            empty
                .new_pane(
                    floating,
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Floating(None),
                    Some(CLIENT),
                    None,
                )
                .unwrap();
            if damaged {
                full.swap_layouts.set_is_tiled_damaged();
                empty.swap_layouts.set_is_tiled_damaged();
            }
            empty.close_pane(content, false, None);
            for &(cols, rows) in new_sizes {
                full.resize_whole_tab(Size { cols, rows }).unwrap();
                empty.resize_whole_tab(Size { cols, rows }).unwrap();
                assert_eq!(
                    areas_of_bars(&empty, content),
                    areas_of_bars(&full, content),
                    "{layout}, damaged: {damaged}, on {cols}x{rows}"
                );
            }
            assert!(
                empty.embed_floating_pane(floating, Some(CLIENT)).unwrap(),
                "{layout}, damaged: {damaged}, after {} resizes",
                new_sizes.len()
            );
            assert_eq!(
                area(&empty, floating),
                area(&full, content),
                "{layout}, damaged: {damaged}, after {} resizes",
                new_sizes.len()
            );
            // The pane also shares the display with the bars as the first one did.
            for &(cols, rows) in new_sizes {
                full.resize_whole_tab(Size { cols, rows }).unwrap();
                empty.resize_whole_tab(Size { cols, rows }).unwrap();
                assert_eq!(
                    (area(&empty, floating), areas_of_bars(&empty, floating)),
                    (area(&full, content), areas_of_bars(&full, content)),
                    "{layout}, damaged: {damaged}, with the new pane on {cols}x{rows}"
                );
            }
        }
    }
}

/// A tab with one floating pane and the tab and status bars of `layout`, as it is restored from a
/// saved session. The plugins of the bars have not loaded yet. The session was saved with their
/// locations, while the swap layouts still have their aliases.
fn restored_tab(layout: &str) -> Tab {
    let layout = format!("layout {{\ntab {{\n{layout}\nfloating_panes {{ pane; }}\n}}\n}}");
    let layout = yinz_config::kdl::layout::from_kdl(&layout, None, None, None).unwrap();
    let (_, tiled, floating) = layout.tabs[0].clone();
    let PaneId::Terminal(id) = FLOATING else {
        unreachable!()
    };
    let swap_layouts = shipped_layout(|kdl| kdl);
    let tab = tab_with_swap_layouts_of(&swap_layouts, tiled, floating, &[], &[id]);
    assert!(tab.floating_panes.panes_contain(&FLOATING));
    tab
}

#[test]
fn restored_bars_are_in_place_before_their_plugins_load() {
    let full = default_tab();
    let ([tab_bar, status_bar], free) = (bars(&full), area(&full, SHELL));
    for loaded in [false, true] {
        let mut tab = restored_tab(
            r#"pane name="yinz:free-area" {
                pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
                children
                pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            }"#,
        );
        assert_eq!(bars(&tab), [tab_bar, status_bar]);
        if loaded {
            tab.set_pane_selectable(TAB_BAR, false);
            tab.set_pane_selectable(STATUS_BAR, false);
        }
        let Size { cols, rows } = tab.size;
        for (cols, rows) in [(120, 30), (cols, rows)] {
            tab.resize_whole_tab(Size { cols, rows }).unwrap();
            assert_eq!(
                bars(&tab),
                [(0, 0, cols, 1), (0, rows - 1, cols, 1)],
                "loaded: {loaded}, on {cols}x{rows}"
            );
        }
        tab.set_tab_group_count(2).unwrap();
        assert_eq!(bars(&tab), [(0, 0, cols, 2), status_bar]);
        tab.set_tab_group_count(1).unwrap();
        assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
        assert_eq!(area(&tab, FLOATING), free, "loaded: {loaded}");
        assert_eq!(bars(&tab), [tab_bar, status_bar], "loaded: {loaded}");
    }
}

/// Earlier versions save a tab with only bars without a free area. Its bars come back next to each
/// other, or the status bar covers the tab if it had grown over the free area. The swap layouts, which
/// know the places of the bars, name them by alias.
#[test]
fn the_first_tiled_pane_puts_bars_of_an_older_session_back_in_place() {
    let full = default_tab();
    let (in_place, free) = (bars(&full), area(&full, SHELL));
    let side_by_side = r#"pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
        pane size=1 borderless=true { plugin location="yinz:status-bar"; }"#;
    let status_bar_covers_the_tab = r#"pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
        pane borderless=true { plugin location="yinz:status-bar"; }"#;
    for (saved, how) in [
        (side_by_side, "embed"),
        (side_by_side, "new pane"),
        (side_by_side, "split"),
        (side_by_side, "stack"),
        (status_bar_covers_the_tab, "embed"),
        (status_bar_covers_the_tab, "new pane"),
        (status_bar_covers_the_tab, "stack"),
    ] {
        let mut tab = restored_tab(saved);
        for bar in [TAB_BAR, STATUS_BAR] {
            tab.set_pane_selectable(bar, false);
        }
        assert_ne!(bars(&tab), in_place);
        let content = if how == "embed" {
            assert!(
                tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap(),
                "no room to embed in {saved}"
            );
            FLOATING
        } else {
            let placement = match how {
                "stack" => NewPanePlacement::Stacked {
                    pane_id_to_stack_under: None,
                    borderless: None,
                },
                _ => NewPanePlacement::Tiled {
                    direction: (how == "split").then_some(Direction::Right),
                    borderless: None,
                },
            };
            tab.new_pane(NEW, None, None, false, true, placement, Some(CLIENT), None)
                .unwrap();
            NEW
        };
        assert_eq!(area(&tab, content), free, "{how} in {saved}");
        assert_eq!(bars(&tab), in_place, "{how} in {saved}");
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(content), "{how}");
    }
}

/// Only a bar in a place for content moves. The bar that has its own place already stays there, also
/// if the swap layout names the places of the bars in another order.
#[test]
fn a_bar_in_its_place_stays_there_when_another_one_changes_sides() {
    let column = r#"pane size=20 borderless=true { plugin location="tab-bar"; }"#;
    let row = r#"pane size=1 borderless=true { plugin location="status-bar"; }"#;
    let located = |bar: &str| bar.replace("location=\"", "location=\"yinz:");
    let layout = yinz_config::kdl::layout::from_kdl(
        &format!(
            r#"layout {{ tab {{ pane split_direction="vertical" {{ {}; pane; }}; {}; }}; }}"#,
            located(column),
            located(row)
        ),
        Some("sides.kdl".into()),
        Some((
            "sides.swap.kdl",
            &format!(
                r#"swap_tiled_layout name="right" {{
                    tab {{ pane split_direction="vertical" {{ pane; {column}; }}; {row}; }}
                }}"#
            ),
        )),
        None,
    )
    .unwrap();
    let PaneId::Terminal(shell) = SHELL else {
        unreachable!()
    };
    let tiled = layout.tabs[0].1.clone();
    let mut tab = tab_with_swap_layouts_of(&layout, tiled, vec![], &[shell], &[]);
    for bar in [TAB_BAR, STATUS_BAR] {
        tab.set_pane_selectable(bar, false);
    }
    assert_eq!(bars(&tab), [(0, 0, 20, 49), (0, 49, 240, 1)]);
    while tab.swap_layout_info().0.as_deref() != Some("right") {
        tab.next_swap_layout().unwrap();
    }
    assert_eq!(bars(&tab), [(220, 0, 20, 49), (0, 49, 240, 1)]);
    assert_eq!(area(&tab, SHELL), (0, 0, 220, 49));
}

/// With fewer panes than it was saved for, a layout can give the place of a split to a pane.
#[test]
fn the_mark_of_the_free_area_is_no_pane_title() {
    let mut tab = restored_tab(
        r#"pane name="yinz:free-area" {
               pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
               children
           }
           pane size=1 borderless=true { plugin location="yinz:status-bar"; }"#,
    );
    for bar in [TAB_BAR, STATUS_BAR] {
        tab.set_pane_selectable(bar, false);
    }
    let title = |tab: &Tab| tab.get_pane_with_id(FLOATING).unwrap().current_title();
    let title_before = title(&tab);
    assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
    tab.close_pane(TAB_BAR, false, None);
    let mut layouts = HashSet::new();
    while layouts.insert(tab.swap_layout_info().0) {
        assert_eq!(title(&tab), title_before, "{layouts:?}");
        tab.next_swap_layout().unwrap();
    }
    assert!(layouts.contains(&Some("BASE".to_owned())), "{layouts:?}");
}

/// The saved tab keeps the area between its panes free only for as long as the plugins load. What
/// they are then is up to them.
#[test]
fn a_restored_pane_is_content_once_its_plugin_has_loaded_and_can_be_selected() {
    let PaneId::Plugin(plugin) = STATUS_BAR else {
        unreachable!()
    };
    for case in ["draws", "fails", "asks for focus"] {
        let mut tab = restored_tab(
            r#"pane name="yinz:free-area" {
                pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                children
                pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            }"#,
        );
        for pane in [TAB_BAR, STATUS_BAR] {
            assert!(tab.get_pane_with_id(pane).unwrap().selectable(), "{case}");
        }
        assert!(tab.tiled_panes.has_only_bars(), "{case}");
        tab.set_pane_selectable(TAB_BAR, false);
        assert!(tab.tiled_panes.has_only_bars(), "{case}");

        match case {
            "draws" => tab
                .handle_plugin_bytes(plugin, CLIENT, b"frame".to_vec())
                .unwrap(),
            "fails" => {
                let mut failure = LoadingIndication::new("plugin".to_owned());
                failure.indicate_loading_error("cannot load".to_owned());
                tab.update_plugin_loading_stage(plugin, failure);
            },
            _ => tab.set_pane_selectable(STATUS_BAR, true),
        }
        assert!(!tab.tiled_panes.has_only_bars(), "{case}");
        assert!(tab.get_pane_with_id(STATUS_BAR).unwrap().selectable());
        // It gets the area that no other pane takes, as in any other tab.
        tab.hide_floating_panes();
        tab.next_swap_layout().unwrap();
        let Size { cols, rows } = tab.size;
        assert_eq!(bars(&tab), [(0, 0, cols, 1), (0, 1, cols, rows - 1)]);
    }
}

/// Neither bar has its full width as a border, and one has a share of the width.
#[test]
fn restored_side_bars_leave_the_area_between_them_free() {
    let mut tab = restored_tab(
        r#"pane name="yinz:free-area" split_direction="vertical" {
            pane size="20%" { plugin location="yinz:tab-bar"; }
            children
            pane size=40 { plugin location="yinz:status-bar"; }
        }"#,
    );
    assert_eq!(bars(&tab), [(0, 0, 40, 50), (200, 0, 40, 50)]);
    tab.resize_whole_tab(Size {
        cols: 140,
        rows: 30,
    })
    .unwrap();
    assert_eq!(bars(&tab), [(0, 0, 20, 30), (100, 0, 40, 30)]);
    // The shipped layouts, which would apply next, have no side bars.
    tab.swap_layouts.set_is_tiled_damaged();
    assert!(tab.embed_floating_pane(FLOATING, Some(CLIENT)).unwrap());
    assert_eq!(area(&tab, FLOATING), (20, 0, 80, 30));
}
