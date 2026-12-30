//! Tests for placing a `TiledPaneLayout` in a space.
use super::*;
use yinz_core::pane_size::{Constraint, Size, MIN_TERMINAL_HEIGHT};

#[test]
fn running_panes_claim_exact_slots_before_falling_back_to_an_open_directory() {
    let editor = Some(Run::EditFile("notes".into(), None, None));
    let directory = Some(Run::Cwd("workspace".into()));
    let mut layout = TiledPaneLayout {
        children: [None, directory, editor.clone()]
            .into_iter()
            .map(|run| TiledPaneLayout {
                run,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    // This command has no exact match. The shell arriving after it
    // needs the first slot, so the command takes the directory slot.
    layout.ignore_run_instruction(Some(Run::Command(RunCommand::default())));
    layout.ignore_run_instruction(None);
    let mut slots: Vec<_> = layout.children.iter().enumerate().collect();
    let claimed = layout.take_running_pane_slots(&mut slots, |(_, pane)| &pane.run);
    assert_eq!(
        claimed
            .into_iter()
            .map(|slot| slot.map(|(index, _)| index))
            .collect::<Vec<_>>(),
        [Some(1), Some(0)]
    );
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].0, 2);
    assert_eq!(layout.extract_run_instructions(), [editor]);

    layout.ignore_run_instruction(None);
    assert_eq!(
        layout.extract_run_instructions(),
        [Some(Run::EditFile("notes".into(), None, None))]
    );
}

#[test]
fn truncating_a_nested_layout_keeps_the_first_leaf_in_the_outer_slot() {
    let mut leaf = TiledPaneLayout {
        name: Some("editor".into()),
        borderless: Some(true),
        focus: Some(true),
        split_size: Some(SplitSize::Fixed(5)),
        ..Default::default()
    };
    let mut layout = leaf.clone();
    for percent in [25, 50, 75] {
        layout = TiledPaneLayout {
            children: vec![layout, TiledPaneLayout::default()],
            split_size: Some(SplitSize::Percent(percent)),
            ..Default::default()
        };
    }
    assert_eq!(layout.truncate(1), 1);
    leaf.split_size = Some(SplitSize::Percent(75));
    assert_eq!(layout, leaf);
}

fn stack_of(members: usize, expanded: Option<usize>) -> TiledPaneLayout {
    let mut children = vec![TiledPaneLayout::default(); members];
    if let Some(expanded) = expanded {
        children[expanded].is_expanded_in_stack = true;
    }
    TiledPaneLayout {
        children_split_direction: SplitDirection::Horizontal,
        children_are_stacked: true,
        children,
        ..Default::default()
    }
}

fn space(rows: usize) -> PaneGeom {
    PaneGeom::from(&Size { rows, cols: 80 })
}

#[test]
fn stack_fits_exactly_when_its_expanded_pane_gets_the_minimum_height() {
    for members in 1..=6 {
        for expanded in [None, Some(0), Some(members / 2)] {
            let layout = stack_of(members, expanded);
            // One title row for each collapsed member, and the minimum for the expanded one.
            let rows = members - 1 + MIN_TERMINAL_HEIGHT;
            let positions = layout
                .position_panes_in_space(&space(rows), None, false, false)
                .unwrap_or_else(|error| {
                    panic!("{members} members, expanded {expanded:?}, {rows} rows: {error}")
                });

            assert_eq!(positions.len(), members);
            let expanded_index = expanded.unwrap_or(members - 1);
            let mut next_row = 0;
            for (index, (_, geom)) in positions.iter().enumerate() {
                let expected_rows = if index == expanded_index {
                    MIN_TERMINAL_HEIGHT
                } else {
                    1
                };
                assert!(geom.is_stacked(), "member {index} of {members}");
                assert_eq!(geom.y, next_row, "member {index} of {members}");
                assert_eq!(
                    geom.rows.as_usize(),
                    expected_rows,
                    "member {index} of {members}, expanded {expanded:?}"
                );
                next_row += geom.rows.as_usize();
            }
            assert_eq!(next_row, rows);

            assert_eq!(
                layout
                    .position_panes_in_space(&space(rows - 1), None, false, false)
                    .err(),
                Some(LayoutError::InsufficientStackSpace),
                "{members} members, expanded {expanded:?}, {} rows",
                rows - 1
            );
        }
    }
}

#[test]
fn flexible_panes_enforce_both_minimum_dimensions_after_splitting() {
    for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
        let area = |extent| {
            PaneGeom::from(&match direction {
                SplitDirection::Horizontal => Size {
                    rows: extent,
                    cols: MIN_TERMINAL_WIDTH,
                },
                SplitDirection::Vertical => Size {
                    rows: MIN_TERMINAL_HEIGHT,
                    cols: extent,
                },
            })
        };
        let minimum = match direction {
            SplitDirection::Horizontal => MIN_TERMINAL_HEIGHT,
            SplitDirection::Vertical => MIN_TERMINAL_WIDTH,
        };
        let mut layout = TiledPaneLayout {
            children_split_direction: direction,
            children: vec![TiledPaneLayout::default(); 2],
            ..Default::default()
        };
        assert!(layout
            .position_panes_in_space(&area(2 * minimum), None, false, false)
            .is_ok());
        assert_eq!(
            layout
                .position_panes_in_space(&area(2 * minimum - 1), None, false, false)
                .unwrap_err(),
            LayoutError::InsufficientSplitSpace,
        );

        // A small percentage takes the minimum, so it needs no more room than another size.
        layout.children[0].split_size = Some(SplitSize::Percent(10));
        assert!(layout
            .position_panes_in_space(&area(2 * minimum), None, false, false)
            .is_ok());
        assert_eq!(
            layout
                .position_panes_in_space(&area(2 * minimum - 1), None, false, false)
                .unwrap_err(),
            LayoutError::InsufficientSplitSpace,
        );

        // An explicitly fixed bar can be smaller than the flexible minimum.
        layout.children[0].split_size = Some(SplitSize::Fixed(1));
        assert!(layout
            .position_panes_in_space(&area(minimum + 1), None, false, false)
            .is_ok());
        layout.children[0].split_size = Some(SplitSize::Fixed(0));
        assert_eq!(
            layout
                .position_panes_in_space(&area(minimum + 1), None, false, false)
                .unwrap_err(),
            LayoutError::UndersizedPane,
        );

        layout.children[0] = TiledPaneLayout {
            children_split_direction: direction,
            children: vec![TiledPaneLayout::default(); 2],
            ..Default::default()
        };
        assert_eq!(
            layout
                .position_panes_in_space(&area(3 * minimum - 1), None, false, false)
                .unwrap_err(),
            LayoutError::InsufficientSplitSpace,
        );
        assert!(layout
            .position_panes_in_space(&area(3 * minimum), None, false, false)
            .is_ok());
    }
    for size in [Size { rows: 4, cols: 80 }, Size { rows: 24, cols: 4 }] {
        assert_eq!(
            TiledPaneLayout::default()
                .position_panes_in_space(&PaneGeom::from(&size), None, false, false)
                .unwrap_err(),
            LayoutError::UndersizedPane,
        );
    }
    assert_eq!(
        stack_of(2, None)
            .position_panes_in_space(
                &PaneGeom::from(&Size { rows: 6, cols: 4 }),
                None,
                false,
                false
            )
            .unwrap_err(),
        LayoutError::UndersizedPane,
    );
}

/// Leaves along `direction` with their extents, checking that they tile `parent` exactly.
fn assert_tiles(geoms: &[PaneGeom], direction: SplitDirection, start: usize, extent: usize) {
    let mut position = start;
    for geom in geoms {
        let (at, size) = match direction {
            SplitDirection::Horizontal => (geom.y, geom.rows.as_usize()),
            SplitDirection::Vertical => (geom.x, geom.cols.as_usize()),
        };
        assert_eq!(at, position, "{geoms:#?}");
        position += size;
    }
    assert_eq!(position, start + extent, "{geoms:#?}");
}

#[test]
fn fixed_height_stack_gives_its_expanded_member_the_remaining_rows() {
    for expanded in [None, Some(0)] {
        let mut stack = stack_of(3, expanded);
        stack.split_size = Some(SplitSize::Fixed(10));
        let layout = TiledPaneLayout {
            children_split_direction: SplitDirection::Horizontal,
            children: vec![stack, TiledPaneLayout::default()],
            ..Default::default()
        };
        for ignore_percent_split_sizes in [false, true] {
            let positions = layout
                .position_panes_in_space(&space(30), None, ignore_percent_split_sizes, false)
                .unwrap();
            let geoms: Vec<PaneGeom> = positions.iter().map(|(_, geom)| *geom).collect();
            assert_eq!(geoms.len(), 4, "{geoms:#?}");
            let (stacked, rest): (Vec<_>, Vec<_>) =
                geoms.iter().partition(|geom| geom.is_stacked());
            assert_tiles(&stacked, SplitDirection::Horizontal, 0, 10);
            assert_eq!(rest.len(), 1);
            assert_eq!((rest[0].y, rest[0].rows.as_usize()), (10, 20));

            let expanded_index = expanded.unwrap_or(2);
            for (index, geom) in stacked.iter().enumerate() {
                if index == expanded_index {
                    // The expanded member shows 8 rows under the whole stack's fixed height.
                    assert_eq!(geom.rows.constraint, Constraint::Fixed(10), "{geom:#?}");
                    assert_eq!(geom.rows.as_usize(), 8);
                    assert!(geom.is_expanded_in_stack(), "{geom:#?}");
                } else {
                    assert_eq!(geom.rows, Dimension::fixed(1));
                    assert!(geom.is_collapsed_in_stack(), "{geom:#?}");
                }
            }
        }
    }
}

#[test]
fn fixed_size_pane_splits_its_space_among_flexible_children() {
    for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
        let minimum = match direction {
            SplitDirection::Horizontal => MIN_TERMINAL_HEIGHT,
            SplitDirection::Vertical => MIN_TERMINAL_WIDTH,
        };
        let fixed = 4 * minimum + 1;
        let parent = |children: Vec<TiledPaneLayout>| TiledPaneLayout {
            children_split_direction: direction,
            split_size: Some(SplitSize::Fixed(fixed)),
            children,
            ..Default::default()
        };
        let area = PaneGeom::from(&Size {
            rows: 10 * MIN_TERMINAL_HEIGHT,
            cols: 10 * MIN_TERMINAL_WIDTH,
        });
        let leaves = |children: Vec<TiledPaneLayout>, ignore_percent_split_sizes: bool| {
            let layout = TiledPaneLayout {
                children_split_direction: direction,
                children: vec![parent(children), TiledPaneLayout::default()],
                ..Default::default()
            };
            let positions = layout
                .position_panes_in_space(&area, None, ignore_percent_split_sizes, false)
                .unwrap();
            let start = |geom: &PaneGeom| match direction {
                SplitDirection::Horizontal => geom.y,
                SplitDirection::Vertical => geom.x,
            };
            let mut geoms: Vec<PaneGeom> = positions.iter().map(|(_, geom)| *geom).collect();
            geoms.sort_by_key(start);
            let (sibling, children) = geoms.split_last().unwrap();
            assert_eq!(start(sibling), fixed, "{geoms:#?}");
            assert_tiles(children, direction, 0, fixed);
            children
                .iter()
                .map(|geom| match direction {
                    SplitDirection::Horizontal => geom.rows,
                    SplitDirection::Vertical => geom.cols,
                })
                .collect::<Vec<_>>()
        };

        // Two flexible children: equal fixed shares, the remainder to the last.
        let two = vec![TiledPaneLayout::default(); 2];
        for ignore_percent_split_sizes in [false, true] {
            assert_eq!(
                leaves(two.clone(), ignore_percent_split_sizes),
                vec![
                    Dimension::fixed(2 * minimum),
                    Dimension::fixed(2 * minimum + 1)
                ],
            );
        }

        // Fixed siblings come off the top first.
        let mut with_bar = vec![TiledPaneLayout::default(); 3];
        with_bar[1].split_size = Some(SplitSize::Fixed(1));
        assert_eq!(
            leaves(with_bar, false),
            vec![
                Dimension::fixed(2 * minimum),
                Dimension::fixed(1),
                Dimension::fixed(2 * minimum)
            ],
        );

        // A percentage is a share of the fixed space, in cells, and the flexible child takes the
        // rest; with percentages ignored, both become flexible.
        let mut with_percent = vec![TiledPaneLayout::default(); 2];
        with_percent[0].split_size = Some(SplitSize::Percent(30));
        assert_eq!(
            leaves(with_percent.clone(), false),
            vec![
                Dimension::fixed(fixed * 30 / 100),
                Dimension::fixed(fixed - fixed * 30 / 100)
            ],
        );
        assert_eq!(
            leaves(with_percent, true),
            vec![
                Dimension::fixed(2 * minimum),
                Dimension::fixed(2 * minimum + 1)
            ],
        );

        // Too many flexible children for the fixed space is an error, not a panic.
        let layout = TiledPaneLayout {
            children_split_direction: direction,
            children: vec![
                parent(vec![TiledPaneLayout::default(); 5]),
                TiledPaneLayout::default(),
            ],
            ..Default::default()
        };
        assert_eq!(
            layout
                .position_panes_in_space(&area, None, false, false)
                .unwrap_err(),
            LayoutError::InsufficientSplitSpace,
        );
    }
}

/// One part of a split along the axis under test.
#[derive(Clone)]
struct Part(Option<SplitSize>, Vec<Part>);

fn share(percent: usize, parts: impl Into<Vec<Part>>) -> Part {
    Part(Some(SplitSize::Percent(percent)), parts.into())
}

fn cells(cells: usize, parts: impl Into<Vec<Part>>) -> Part {
    Part(Some(SplitSize::Fixed(cells)), parts.into())
}

fn rest(parts: impl Into<Vec<Part>>) -> Part {
    Part(None, parts.into())
}

/// Lay `parts` out in `space` cells along `direction`. Return the leaves' sizes in order.
///
/// With `crossed`, a split across `direction` stands between a split and the split inside it,
/// as in every saved layout.
fn sizes_in(
    space: usize,
    parts: &[Part],
    direction: SplitDirection,
    crossed: bool,
) -> Result<Vec<Dimension>, LayoutError> {
    fn split(parts: &[Part], direction: SplitDirection, crossed: bool) -> TiledPaneLayout {
        let children = parts
            .iter()
            .map(|Part(size, inner)| {
                let mut child = split(inner, direction, crossed);
                if crossed && !inner.is_empty() {
                    child = TiledPaneLayout {
                        children_split_direction: !direction,
                        children: vec![child],
                        ..Default::default()
                    };
                }
                child.split_size = *size;
                child
            })
            .collect();
        TiledPaneLayout {
            children_split_direction: direction,
            children,
            ..Default::default()
        }
    }
    let area = PaneGeom::from(&Size {
        rows: space,
        cols: space,
    });
    let start = |geom: &PaneGeom| match direction {
        SplitDirection::Horizontal => geom.y,
        SplitDirection::Vertical => geom.x,
    };
    let mut geoms: Vec<PaneGeom> = split(parts, direction, crossed)
        .position_panes_in_space(&area, None, false, false)?
        .into_iter()
        .map(|(_, geom)| geom)
        .collect();
    geoms.sort_by_key(start);
    assert_tiles(&geoms, direction, 0, space);
    Ok(geoms
        .iter()
        .map(|geom| match direction {
            SplitDirection::Horizontal => geom.rows,
            SplitDirection::Vertical => geom.cols,
        })
        .collect())
}

/// Assert the leaves' cells in both directions, and that the shares the resizer lays the tab out
/// by agree with them: each is its cells' part of what the fixed cells leave.
#[track_caller]
fn assert_sizes_in_200_cells(name: &str, parts: &[Part], expected: &[usize]) {
    for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
        for crossed in [false, true] {
            let sizes = sizes_in(200, parts, direction, crossed)
                .unwrap_or_else(|error| panic!("{name}, {direction:?}: {error}"));
            assert_eq!(
                sizes.iter().map(Dimension::as_usize).collect::<Vec<_>>(),
                expected,
                "{name}, {direction:?}, crossed: {crossed}"
            );
            let fixed: usize = sizes
                .iter()
                .filter(|size| size.is_fixed())
                .map(Dimension::as_usize)
                .sum();
            for size in sizes.iter().filter(|size| size.is_percent()) {
                let share = 100.0 * size.as_usize() as f64 / (200 - fixed) as f64;
                assert!(
                    (size.as_percent().unwrap() - share).abs() < 0.01,
                    "{name}, {direction:?}, crossed: {crossed}: {sizes:?}"
                );
            }
        }
    }
}

#[test]
fn a_nested_percentage_is_a_share_of_the_split_that_holds_it() {
    let halves = || [share(50, []), share(50, [])];
    assert_sizes_in_200_cells(
        "two levels",
        &[share(50, []), share(50, halves())],
        &[100, 50, 50],
    );
    assert_sizes_in_200_cells(
        "three levels",
        &[
            share(50, []),
            share(50, [share(50, []), share(50, halves())]),
        ],
        &[100, 50, 25, 25],
    );
    assert_sizes_in_200_cells(
        "a split without a size",
        &[share(60, []), rest([share(25, []), share(75, [])])],
        &[120, 20, 60],
    );
}

#[test]
fn nested_panes_without_a_size_share_what_the_percentages_of_their_split_leave() {
    assert_sizes_in_200_cells(
        "one pane without a size",
        &[share(50, []), share(50, [share(25, []), rest([])])],
        &[100, 25, 75],
    );
    assert_sizes_in_200_cells(
        "two panes without a size",
        &[
            share(50, []),
            share(50, [rest([]), share(50, []), rest([])]),
        ],
        &[100, 25, 50, 25],
    );
}

#[test]
fn a_percentage_in_a_fixed_size_split_is_a_share_of_its_cells() {
    let halves = || [share(50, []), share(50, [])];
    assert_sizes_in_200_cells(
        "percentages only",
        &[rest([]), cells(40, halves())],
        &[160, 20, 20],
    );
    assert_sizes_in_200_cells(
        "beside a pane without a size",
        &[rest([]), cells(40, [share(25, []), rest([])])],
        &[160, 10, 30],
    );
    assert_sizes_in_200_cells(
        "beside a fixed pane",
        &[
            rest([]),
            cells(50, [cells(10, []), share(50, []), rest([])]),
        ],
        &[150, 10, 20, 20],
    );
    assert_sizes_in_200_cells(
        "three levels",
        &[rest([]), cells(80, [share(50, []), share(50, halves())])],
        &[120, 40, 20, 20],
    );
}

#[test]
fn percentages_fill_a_fixed_size_split_whatever_they_add_up_to() {
    let thirds = || [share(33, []), share(33, []), share(33, [])];
    assert_sizes_in_200_cells(
        "truncated thirds",
        &[rest([]), cells(41, thirds())],
        &[159, 13, 13, 15],
    );
    assert_sizes_in_200_cells(
        "less than the split",
        &[rest([]), cells(40, [share(10, []), share(30, [])])],
        &[160, 10, 30],
    );
    // A percentage never asks for less than the minimum, and the larger panes make room for it.
    assert_sizes_in_200_cells(
        "raised to the minimum",
        &[rest([]), cells(20, [share(20, []), share(80, [])])],
        &[180, 5, 15],
    );
    assert_sizes_in_200_cells(
        "raised to the minimum after a larger one",
        &[
            rest([]),
            cells(21, [rest([]), share(60, []), share(10, [])]),
        ],
        &[179, 5, 11, 5],
    );
}

/// The shares of a tab stay as they were given, for the tab to be resized by.
#[test]
fn the_last_percentage_takes_what_is_left_of_a_split_as_large_as_the_tab() {
    let quarters = || [share(25, []), share(25, [])];
    for (name, parts) in [
        ("at the top level", quarters().to_vec()),
        ("in a nested split", vec![rest(quarters())]),
    ] {
        for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
            let sizes = sizes_in(200, &parts, direction, false).unwrap();
            let cells: Vec<_> = sizes.iter().map(Dimension::as_usize).collect();
            let shares: Vec<_> = sizes.iter().map(Dimension::as_percent).collect();
            assert_eq!(cells, [50, 150], "{name}, {direction:?}");
            assert_eq!(shares, [Some(25.0); 2], "{name}, {direction:?}");
        }
    }
}

/// A layout fits exactly when its panes do at the minimum, whatever sizes it gives them. The
/// pane resizer then has shares to lay out by that keep the minimum as well.
#[test]
fn a_part_with_too_small_a_share_gets_the_room_its_panes_need() {
    let halves = || [share(50, []), share(50, [])];
    let rests = |parts| vec![rest([]); parts];
    for (name, space, parts, expected, needed) in [
        (
            // Halves of halves, saved as whole percentages: 12% of 38 cells are 4.56.
            "saved shares near the minimum",
            38,
            vec![share(50, []), share(25, []), share(12, []), share(12, [])],
            vec![19, 9, 5, 5],
            20,
        ),
        (
            "far below the minimum, before a larger pane",
            40,
            vec![share(1, []), share(99, [])],
            vec![5, 35],
            10,
        ),
        (
            "far below the minimum, after a larger pane",
            40,
            vec![share(85, []), share(5, []), share(5, []), share(5, [])],
            vec![25, 5, 5, 5],
            20,
        ),
        (
            "nothing left for a pane without a size",
            40,
            vec![share(100, []), rest([])],
            vec![35, 5],
            10,
        ),
        (
            // 12% of 80 cells are 9.6, and the two panes need 10.
            "a split of two panes",
            80,
            vec![
                share(50, []),
                share(25, []),
                share(12, halves()),
                share(12, []),
            ],
            vec![40, 20, 5, 5, 10],
            25,
        ),
        (
            "splits without a size",
            20,
            vec![rest([]), rest(rests(3))],
            vec![5, 5, 5, 5],
            20,
        ),
        (
            "a split of two panes in a fixed-size one",
            40,
            vec![rest([]), cells(20, [share(80, []), share(20, halves())])],
            vec![20, 10, 5, 5],
            25,
        ),
    ] {
        for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
            for crossed in [false, true] {
                let context = format!("{name}, {direction:?}, crossed: {crossed}");
                let sizes = sizes_in(space, &parts, direction, crossed)
                    .unwrap_or_else(|error| panic!("{context}: {error}"));
                assert_eq!(
                    sizes.iter().map(Dimension::as_usize).collect::<Vec<_>>(),
                    expected,
                    "{context}"
                );
                let fixed: usize = sizes
                    .iter()
                    .filter(|size| size.is_fixed())
                    .map(Dimension::as_usize)
                    .sum();
                for share in sizes.iter().filter_map(Dimension::as_percent) {
                    let cells = share / 100.0 * (space - fixed) as f64;
                    assert!(cells.round() >= 5.0, "{context}: {sizes:?}");
                }
                assert!(
                    sizes_in(needed, &parts, direction, crossed).is_ok(),
                    "{context}"
                );
                assert_eq!(
                    sizes_in(needed - 1, &parts, direction, crossed),
                    Err(LayoutError::InsufficientSplitSpace),
                    "{context}"
                );
            }
        }
    }
}

/// Layouts that every meaning of a percentage agrees on.
#[test]
fn percentages_that_already_fill_their_split_keep_their_sizes() {
    assert_sizes_in_200_cells(
        "at the top level",
        &[share(25, []), share(75, [])],
        &[50, 150],
    );
    assert_sizes_in_200_cells(
        "beside a fixed pane",
        &[cells(20, []), share(50, []), rest([])],
        &[20, 90, 90],
    );
    assert_sizes_in_200_cells(
        "in a split as large as the tab",
        &[rest([share(25, []), rest([])])],
        &[50, 150],
    );
    assert_sizes_in_200_cells(
        "without any percentage",
        &[rest([]), rest([rest([]), rest([])])],
        &[100, 50, 50],
    );
    // A layout can also give whole-tab percentages that add up to the split's own one.
    assert_sizes_in_200_cells(
        "whole-tab percentages",
        &[share(50, []), share(50, [share(25, []), share(25, [])])],
        &[100, 50, 50],
    );
}

#[cfg(unix)]
mod file_locations {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    fn serialized(path: &Path) -> String {
        RunPlugin {
            location: RunPluginLocation::File(path.to_owned()),
            ..Default::default()
        }
        .location_for_serialization()
    }

    #[test]
    fn file_locations_match_url_from_file_path() {
        let paths = [
            "/",
            "/a b/c#d?e%f.scm",
            "/tmp/ü/ñ.scm",
            "/tmp/日本 copy #?%23/main.scm",
            "/a//b/./c/../d/",
            "/a/./b",
            "/a/..",
            "/trailing/",
            "/a\\b`{}\"<>\t\r\n\u{7f}.scm",
            "/x/~y:z;@&=+$,!'()*[]|^.scm",
            "/percent%20.scm",
            "/hash#.scm",
            "/query?.scm",
        ];
        for path in paths {
            let path = Path::new(path);
            let expected = url::Url::from_file_path(path).unwrap().to_string();
            assert_eq!(serialized(path), expected, "{path:?}");
        }
        let raw = Path::new(OsStr::from_bytes(b"/tmp/bad\xff\xfe name.scm"));
        assert_eq!(
            serialized(raw),
            url::Url::from_file_path(raw).unwrap().to_string()
        );
    }

    #[test]
    fn manifest_pane_url_uses_selected_native_bytes_only_for_metadata() {
        let path = Path::new(OsStr::from_bytes(b"/tmp/\xff #?%/plugin.kdl"));
        let plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::File(path.to_owned()),
            declared_path: Some("/declared/tools".into()),
            ..Default::default()
        });
        let url = url::Url::parse(&plugin.pane_url()).unwrap();
        assert_eq!(url.to_file_path().unwrap(), path);
        assert_eq!(plugin.location_string(), format!("file:{}", path.display()));
        assert_eq!(
            plugin.location_for_serialization(),
            "file:///declared/tools"
        );

        let steel = RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::File("/tmp/a #?%/main.scm".into()),
            ..Default::default()
        });
        assert_eq!(steel.pane_url(), "file:/tmp/a #?%/main.scm");
    }

    #[test]
    fn relative_and_missing_file_locations_keep_their_fallbacks() {
        let relative = Path::new("rel/x #?.scm");
        assert!(url::Url::from_file_path(relative).is_err());
        assert_eq!(serialized(relative), "file:rel/x #?.scm");

        let missing = RunPlugin {
            location: RunPluginLocation::File("/yinz-missing-452/keys.scm".into()),
            relative_path: Some("keys.scm".into()),
            ..Default::default()
        };
        assert_eq!(missing.location_for_serialization(), "file:keys.scm");

        let existing = RunPlugin {
            location: RunPluginLocation::File("/".into()),
            relative_path: Some("root".into()),
            ..Default::default()
        };
        assert_eq!(existing.location_for_serialization(), "file:///");

        let declared = RunPlugin {
            location: RunPluginLocation::File("/canonical/a.scm".into()),
            declared_path: Some("/declared/a b.scm".into()),
            ..Default::default()
        };
        assert_eq!(
            declared.location_for_serialization(),
            url::Url::from_file_path("/declared/a b.scm")
                .unwrap()
                .to_string()
        );
    }
}

/// A client of an older version sends the position its parser recorded, which could lie past
/// the end of the panes.
#[test]
fn a_children_position_past_the_end_inserts_after_the_last_pane() {
    let named = |name: &str| TiledPaneLayout {
        name: Some(name.to_owned()),
        ..Default::default()
    };
    let slot = TiledPaneLayout {
        children: vec![named("a")],
        external_children_index: Some(usize::MAX),
        ..Default::default()
    };
    let names = |layout: &TiledPaneLayout| -> Vec<_> {
        layout
            .children
            .iter()
            .map(|child| child.name.clone().unwrap())
            .collect()
    };

    let mut with_nodes = slot.clone();
    assert!(with_nodes.insert_children_nodes(&mut vec![named("b"), named("c")]));
    assert_eq!(names(&with_nodes), ["a", "b", "c"]);

    let mut with_layout = slot;
    assert!(with_layout.insert_children_layout(&mut named("b")));
    assert_eq!(names(&with_layout), ["a", "b"]);
}

/// `position_panes_in_space` puts the bars of a tab without content around the area of the marked
/// `children` node. In any other layout, a node that nothing replaced takes no space.
#[test]
fn only_a_marked_layout_of_sized_bars_leaves_the_area_of_its_children_node_free() {
    fn plugin(split_size: Option<SplitSize>) -> TiledPaneLayout {
        TiledPaneLayout {
            split_size,
            run: Some(Run::Plugin(RunPluginOrAlias::default())),
            ..Default::default()
        }
    }
    fn rows(layout: &TiledPaneLayout, max_panes: Option<usize>) -> Vec<(usize, usize)> {
        layout
            .position_panes_in_space(&space(30), max_panes, false, false)
            .unwrap()
            .iter()
            .map(|(_, geom)| (geom.y, geom.rows.as_usize()))
            .collect()
    }
    let around_slot = |panes: [TiledPaneLayout; 2]| TiledPaneLayout {
        name: Some(FREE_AREA_NAME.to_owned()),
        children: panes.to_vec(),
        external_children_index: Some(1),
        ..Default::default()
    };
    let one_row = Some(SplitSize::Fixed(1));

    let bars = around_slot([plugin(one_row), plugin(one_row)]);
    assert!(bars.has_only_bars());
    assert_eq!(rows(&bars, None), [(0, 1), (29, 1)]);
    assert_eq!(bars.place_of_free_area(), Some(1));
    // A relayout for a given number of panes has no pane left for the node.
    assert_eq!(rows(&bars, Some(2)), [(0, 1), (1, 1)]);
    // Room for the bars is enough.
    let geoms = bars
        .position_panes_in_space(&space(2), None, false, false)
        .unwrap();
    assert_eq!(geoms.len(), 2);

    let terminal = TiledPaneLayout {
        split_size: one_row,
        ..Default::default()
    };
    let with_terminal = around_slot([terminal, plugin(one_row)]);
    assert!(!with_terminal.has_only_bars());
    assert_eq!(with_terminal.place_of_free_area(), None);
    assert_eq!(rows(&with_terminal, None), [(0, 1), (1, 1)]);

    let with_flexible_plugin = around_slot([plugin(None), plugin(one_row)]);
    assert!(!with_flexible_plugin.has_only_bars());
    assert_eq!(rows(&with_flexible_plugin, None), [(0, 29), (29, 1)]);

    // A template of a user, whose panes may be content.
    for name in [None, Some("sidebar".to_owned())] {
        let unmarked = TiledPaneLayout {
            name,
            ..bars.clone()
        };
        assert!(!unmarked.has_only_bars());
        assert_eq!(unmarked.place_of_free_area(), None);
        assert_eq!(rows(&unmarked, None), [(0, 1), (1, 1)]);
    }

    let filled = TiledPaneLayout {
        external_children_index: None,
        ..bars
    };
    assert!(!filled.has_only_bars());
    assert_eq!(rows(&filled, None), [(0, 1), (1, 1)]);
}

fn branch(children: Vec<TiledPaneLayout>) -> TiledPaneLayout {
    TiledPaneLayout {
        children,
        ..Default::default()
    }
}

fn named(name: &str) -> TiledPaneLayout {
    TiledPaneLayout {
        name: Some(name.into()),
        ..Default::default()
    }
}

#[test]
fn tab_layouts_preserve_order_and_swaps_and_fall_back_to_the_template() {
    let mut layout = Layout {
        template: Some((named("template"), vec![FloatingPaneLayout::default()])),
        swap_tiled_layouts: vec![(Default::default(), Some("tiled".into()))],
        swap_floating_layouts: vec![(Default::default(), Some("floating".into()))],
        ..Default::default()
    };
    let template = layout.clone().into_tab_layouts();
    assert_eq!(template.len(), 1);
    assert_eq!(template[0].tab_name, None);
    assert_eq!(template[0].tiled_layout, named("template"));
    assert_eq!(template[0].floating_layouts.len(), 1);

    layout.tabs = vec![
        (Some("one".into()), named("first"), vec![]),
        (None, named("second"), vec![]),
    ];
    let tabs = layout.clone().into_tab_layouts();
    assert_eq!(tabs.len(), layout.tabs.len());
    for (index, tab) in tabs.iter().enumerate() {
        assert_eq!(tab.tab_index, TabPosition::new(index));
        assert_eq!(tab.tab_name, layout.tabs[index].0);
        assert_eq!(tab.tiled_layout, layout.tabs[index].1);
        assert!(tab.floating_layouts.is_empty());
        assert_eq!(
            tab.swap_tiled_layouts.as_ref(),
            Some(&layout.swap_tiled_layouts)
        );
        assert_eq!(
            tab.swap_floating_layouts.as_ref(),
            Some(&layout.swap_floating_layouts)
        );
    }
}

#[test]
fn nested_layout_limits_keep_the_first_slots_and_their_attributes() {
    let layout = branch(vec![
        branch(vec![branch(vec![named("a"), named("d")]), named("c")]),
        branch(vec![named("b"), named("e")]),
    ]);
    let expected = ["a", "b", "c", "d", "e"];
    for limit in (1..=expected.len()).rev() {
        let panes = layout
            .position_panes_in_space(&space(80), Some(limit), false, false)
            .unwrap();
        let names: Vec<_> = panes
            .iter()
            .map(|(p, _)| p.name.as_deref().unwrap_or("missing"))
            .collect();
        assert_eq!(names, expected[..limit], "limit {limit}");
    }
}

fn assert_collection_key<T: Eq + Ord + Hash + std::fmt::Debug>(
    key: &T,
    equivalent: &T,
    distinct: &[T],
) {
    use std::hash::{BuildHasher, RandomState};
    let hasher = RandomState::new();
    assert_eq!(key, equivalent);
    assert_eq!(key.cmp(equivalent), std::cmp::Ordering::Equal);
    assert_eq!(hasher.hash_one(key), hasher.hash_one(equivalent));
    for other in distinct {
        assert_ne!(key, other);
        assert_ne!(key.cmp(other), std::cmp::Ordering::Equal);
    }
}

#[test]
fn layout_aliases_reach_nested_tiles_and_floats_in_every_swap_variant() {
    let alias = || {
        Run::Plugin(RunPluginOrAlias::Alias(PluginAlias::new(
            "picker", &None, None,
        )))
    };
    let tile = TiledPaneLayout {
        children: vec![TiledPaneLayout {
            run: Some(alias()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut float = FloatingPaneLayout::new();
    float.run = Some(alias());
    let variants = [
        LayoutConstraint::NoConstraint,
        LayoutConstraint::ExactPanes(2),
    ];
    let mut layout = Layout {
        swap_tiled_layouts: vec![(variants.clone().map(|c| (c, tile.clone())).into(), None)],
        swap_floating_layouts: vec![(variants.map(|c| (c, vec![float.clone()])).into(), None)],
        ..Default::default()
    };

    let plugin = RunPlugin {
        location: RunPluginLocation::File("/plugins/current".into()),
        ..Default::default()
    };
    layout.populate_plugin_aliases_in_layout(&PluginAliases::from_data(
        [("picker".into(), plugin.clone())].into(),
    ));
    for (constraint, tile) in &layout.swap_tiled_layouts[0].0 {
        let float = &layout.swap_floating_layouts[0].0[constraint][0];
        for slot in [&tile.children[0].run, &float.run] {
            assert_eq!(
                slot.as_ref().and_then(Run::get_run_plugin).as_ref(),
                Some(&plugin)
            );
        }
    }
}

#[test]
fn resolving_an_alias_preserves_its_collection_key() {
    let alias = PluginAlias::new("picker", &None, None);
    let resolved = PluginAlias {
        run_plugin: Some(RunPlugin::default()),
        initial_cwd: Some("project".into()),
        ..alias.clone()
    };
    assert_collection_key(
        &alias,
        &resolved,
        &[
            PluginAlias::new("menu", &None, None),
            PluginAlias::new(
                "picker",
                &Some(BTreeMap::from([("mode".into(), "files".into())])),
                None,
            ),
        ],
    );
}

#[test]
fn reload_keys_distinguish_locations_and_configuration_but_ignore_launch_details() {
    let plugin = RunPlugin {
        location: RunPluginLocation::File("/plugins/current".into()),
        ..RunPlugin::default()
    };
    let reloaded = RunPlugin {
        initial_cwd: Some("project".into()),
        _allow_exec_host_cmd: true,
        relative_path: Some("entry".into()),
        declared_path: Some("/plugins/entry".into()),
        ..plugin.clone()
    };
    assert_collection_key(
        &plugin,
        &reloaded,
        &[
            RunPlugin::default(),
            plugin
                .clone()
                .with_configuration(BTreeMap::from([("mode".into(), "files".into())])),
        ],
    );
}

#[test]
fn launch_matching_ignores_only_the_fields_the_caller_supplies() {
    let empty = PluginUserConfiguration::default();
    let mut from_pane = empty.clone();
    for key in [
        "caller_cwd",
        "caller_terminal_pane_id",
        "caller_terminal_pane_ref",
    ] {
        from_pane.insert(key, "source");
        assert!(empty.same_settings(&from_pane));
        assert!(!from_pane.has_settings());
        assert!(from_pane.without_caller_context().is_empty());
        assert_ne!(empty, from_pane);
    }
    from_pane.insert("caller_label", "project");
    assert!(!empty.same_settings(&from_pane));
    assert!(from_pane.has_settings());
    assert_eq!(
        from_pane.without_caller_context(),
        BTreeMap::from([("caller_label".into(), "project".into())])
    );
    let mut same = empty;
    same.insert("caller_label", "project");
    assert!(from_pane.same_settings(&same));
    same.insert("caller_label", "other");
    assert!(!from_pane.same_settings(&same));
}
