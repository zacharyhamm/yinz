use super::super::pane_resizer_test_mock::{dim_pct, spec, GridState, MockPane, PaneSpec};
use super::*;
use crate::pane::PaneGeometry;

fn oriented(mut pane: PaneSpec, direction: Direction) -> PaneSpec {
    if matches!(direction, Direction::Left | Direction::Right) {
        std::mem::swap(&mut pane.x, &mut pane.y);
        std::mem::swap(&mut pane.cols, &mut pane.rows);
    }
    pane
}

#[test]
fn hole_filling_characterization() {
    for direction in [
        Direction::Up,
        Direction::Down,
        Direction::Left,
        Direction::Right,
    ] {
        // Canonical coordinates describe up/down; transpose for left/right.
        let specs = [
            spec(1, 10, 0, dim_pct(20.0, 10), dim_pct(20.0, 10)),
            spec(2, 30, 0, dim_pct(20.0, 10), dim_pct(20.0, 10)),
            spec(3, 0, 0, dim_pct(20.0, 10), dim_pct(100.0, 50)),
            spec(4, 20, 0, dim_pct(20.0, 10), dim_pct(100.0, 50)),
            spec(5, 40, 0, dim_pct(20.0, 10), dim_pct(100.0, 50)),
        ];
        // Missing IDs fail during collection; fixed expansion dimensions fail before writes
        // for that hole, but preserve earlier writes. Fixed hole dimensions remain fixed.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            InteriorAndTrailing,
            EmptyHoles,
            MissingExpansion,
            MissingHole,
            FixedExpansion,
            FixedHole,
            EmptyExpansion,
        }
        use Case::*;
        for case in [
            InteriorAndTrailing,
            EmptyHoles,
            MissingExpansion,
            MissingHole,
            FixedExpansion,
            FixedHole,
            EmptyExpansion,
        ] {
            let mut input = specs;
            if case == FixedExpansion {
                input[1].rows = Dimension::fixed(10);
            }
            if case == FixedHole {
                input[2].rows = Dimension::fixed(50);
            }
            let mut panes: HashMap<_, Box<MockPane<GridState>>> = input
                .iter()
                .map(|s| (s.id, Box::new(MockPane::from_spec(oriented(*s, direction)))))
                .collect();
            let mut grid = TiledPaneGrid::new(
                panes.iter_mut(),
                &HashSet::new(),
                Viewport::default(),
                Viewport::default(),
            );
            let expand = if case == MissingExpansion {
                vec![PaneId::Terminal(crate::TerminalId::new(99))]
            } else if case == EmptyExpansion {
                vec![]
            } else {
                vec![
                    PaneId::Terminal(crate::TerminalId::new(2)),
                    PaneId::Terminal(crate::TerminalId::new(1)),
                ]
            };
            let holes = if case == EmptyHoles {
                vec![]
            } else if case == MissingHole {
                vec![
                    PaneId::Terminal(crate::TerminalId::new(3)),
                    PaneId::Terminal(crate::TerminalId::new(99)),
                ]
            } else {
                vec![
                    PaneId::Terminal(crate::TerminalId::new(5)),
                    PaneId::Terminal(crate::TerminalId::new(4)),
                    PaneId::Terminal(crate::TerminalId::new(3)),
                ]
            };
            assert_eq!(
                grid.fill_geom_holes(&expand, &holes, direction).is_err(),
                matches!(
                    case,
                    MissingExpansion | MissingHole | FixedExpansion | EmptyExpansion
                )
            );
            drop(grid);
            let mut expected = input;
            if matches!(case, InteriorAndTrailing | FixedExpansion | FixedHole) {
                expected[0].x = 0;
                expected[0].cols = dim_pct(20.0, 20);
                if case != FixedHole {
                    expected[2].rows = dim_pct(80.0, 40);
                }
                if matches!(direction, Direction::Down | Direction::Right) {
                    expected[2].y = 10;
                }
                if case != FixedExpansion {
                    // The trailing write uses the original pane 2 snapshot, overwriting its
                    // interior-hole x adjustment rather than accumulating expansion.
                    expected[1].cols = dim_pct(20.0, 20);
                    for i in [3, 4] {
                        expected[i].rows = dim_pct(80.0, 40);
                        if matches!(direction, Direction::Down | Direction::Right) {
                            expected[i].y = 10;
                        }
                    }
                }
            }
            for pane in expected {
                assert_eq!(
                    panes[&pane.id].position_and_size(),
                    oriented(pane, direction).geom(),
                    "{direction:?}, case {case:?}, {:?}",
                    pane.id
                );
            }
        }
    }
}

#[test]
fn rejected_directional_stacking_does_not_change_any_geometry() {
    for direction in [
        Direction::Up,
        Direction::Down,
        Direction::Left,
        Direction::Right,
    ] {
        for nonselectable in [2, 3] {
            // Unequal neighbors require hole filling, which must not run before validation.
            let mut specs = [
                spec(1, 0, 0, dim_pct(100.0, 100), dim_pct(20.0, 20)),
                spec(2, 0, 20, dim_pct(50.0, 50), dim_pct(30.0, 30)),
                spec(3, 50, 20, dim_pct(50.0, 50), dim_pct(50.0, 50)),
            ];
            if matches!(direction, Direction::Up | Direction::Left) {
                for pane in &mut specs {
                    pane.y = 70 - pane.y - pane.rows.as_usize();
                }
            }
            let mut panes: HashMap<_, Box<MockPane<GridState>>> = specs
                .iter()
                .map(|s| {
                    let mut pane = MockPane::from_spec(oriented(*s, direction));
                    pane.set_selectable(
                        s.id != PaneId::Terminal(crate::TerminalId::new(nonselectable)),
                    );
                    (s.id, Box::new(pane))
                })
                .collect();
            let mut grid = TiledPaneGrid::new(
                &mut panes,
                &HashSet::new(),
                Viewport::default(),
                Viewport::default(),
            );
            let root = specs[0].id;
            let result = match direction {
                Direction::Up => grid.stack_pane_up(&root),
                Direction::Down => grid.stack_pane_down(&root),
                Direction::Left => grid.stack_pane_left(&root),
                Direction::Right => grid.stack_pane_right(&root),
            };
            assert!(result.is_none());
            drop(grid);
            for pane in specs {
                assert_eq!(
                    panes[&pane.id].position_and_size(),
                    oriented(pane, direction).geom(),
                    "{direction:?}, nonselectable {nonselectable}"
                );
            }
        }
    }
}

#[test]
fn stack_without_flexible_member_uses_complete_height_for_borders() {
    let mut first = spec(1, 0, 3, dim_pct(100.0, 80), Dimension::fixed(1));
    first.stacked = Some(9);
    let mut last = spec(2, 0, 4, dim_pct(100.0, 80), Dimension::fixed(2));
    last.stacked = Some(9);
    let mut panes: HashMap<_, Box<MockPane<GridState>>> = [first, last]
        .into_iter()
        .map(|s| (s.id, Box::new(MockPane::from_spec(s))))
        .collect();
    let grid = TiledPaneGrid::new(
        &mut panes,
        &HashSet::new(),
        Viewport::default(),
        Viewport::default(),
    );
    let geom = grid.get_pane_geom(&last.id).unwrap();
    assert_eq!(geom.y, 3);
    assert!(geom.rows.is_fixed());
    assert_eq!(geom.rows.as_usize(), 3);
    assert_eq!(
        grid.horizontal_borders(&[first.id, last.id]),
        HashSet::from([3, 6])
    );
    assert!(grid.pane_is_between_horizontal_borders(&last.id, 3, 6));
    assert!(!grid.pane_is_between_horizontal_borders(&last.id, 4, 6));
}

#[test]
fn horizontal_resize_rejects_only_worsening_undersized_spans() {
    for (current, proposed, allowed) in [(4, 4, true), (3, 4, true), (5, 4, false), (4, 3, false)] {
        // Exercise rounding changes outside the boundary being resized.
        let percent = proposed as f64 / 4.0;
        let specs = [
            spec(1, 0, 0, dim_pct(percent, current), dim_pct(50.0, 20)),
            spec(
                2,
                current,
                0,
                dim_pct(100.0 - percent, 400 - current),
                dim_pct(50.0, 20),
            ),
            spec(3, 0, 20, dim_pct(50.0, 200), dim_pct(50.0, 20)),
            spec(4, 200, 20, dim_pct(50.0, 200), dim_pct(50.0, 20)),
        ];
        let mut panes: HashMap<_, Box<MockPane<GridState>>> = specs
            .iter()
            .map(|s| (s.id, Box::new(MockPane::from_spec(*s))))
            .collect();
        let viewport = Viewport {
            x: 0,
            y: 0,
            cols: 400,
            rows: 40,
        };
        let mut grid = TiledPaneGrid::new(&mut panes, &HashSet::new(), viewport, viewport);
        let changed = grid
            .change_pane_size(
                &specs[2].id,
                &ResizeStrategy::new(Resize::Increase, Some(Direction::Right)),
                (5.0, 5.0),
            )
            .unwrap();
        assert_eq!(changed, allowed, "width {current} -> {proposed}");
        if allowed {
            assert_eq!(
                grid.get_pane_geom(&specs[0].id).unwrap().cols.as_usize(),
                proposed
            );
            assert_eq!(
                grid.get_pane_geom(&specs[2].id).unwrap().cols.as_usize(),
                220
            );
        } else {
            for spec in specs {
                assert_eq!(grid.get_pane_geom(&spec.id).unwrap(), spec.geom());
            }
        }
    }
}

#[test]
fn horizontal_resize_reports_rounding_without_changing_geometry() {
    let specs = [
        spec(1, 0, 0, dim_pct(53.0, 6), dim_pct(100.0, 20)),
        spec(2, 6, 0, dim_pct(47.0, 6), dim_pct(100.0, 20)),
    ];
    let mut panes: HashMap<_, Box<MockPane<GridState>>> = specs
        .iter()
        .map(|s| (s.id, Box::new(MockPane::from_spec(*s))))
        .collect();
    let viewport = Viewport {
        x: 0,
        y: 0,
        cols: 12,
        rows: 20,
    };
    let mut grid = TiledPaneGrid::new(&mut panes, &HashSet::new(), viewport, viewport);
    let error = grid
        .change_pane_size(
            &specs[0].id,
            &ResizeStrategy::new(Resize::Decrease, Some(Direction::Right)),
            (5.0, 5.0),
        )
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<YinzError>(),
        Some(YinzError::PaneSizeUnchanged)
    ));
    for spec in specs {
        assert_eq!(grid.get_pane_geom(&spec.id).unwrap(), spec.geom());
    }
}

#[test]
fn undirected_resize_reports_rounding_without_changing_geometry() {
    for rows in [dim_pct(100.0, 20), Dimension::fixed(20)] {
        let specs = [
            spec(1, 0, 0, dim_pct(53.0, 6), rows),
            spec(2, 6, 0, dim_pct(47.0, 6), rows),
        ];
        let mut panes: HashMap<_, Box<MockPane<GridState>>> = specs
            .iter()
            .map(|s| (s.id, Box::new(MockPane::from_spec(*s))))
            .collect();
        let viewport = Viewport {
            x: 0,
            y: 0,
            cols: 12,
            rows: 20,
        };
        let mut grid = TiledPaneGrid::new(&mut panes, &HashSet::new(), viewport, viewport);
        let error = grid
            .change_pane_size(
                &specs[0].id,
                &ResizeStrategy::new(Resize::Decrease, None),
                (5.0, 5.0),
            )
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<YinzError>(),
            Some(YinzError::PaneSizeUnchanged)
        ));
        for spec in specs {
            assert_eq!(grid.get_pane_geom(&spec.id).unwrap(), spec.geom());
        }
    }
}

#[test]
fn missing_geometry_is_ignored_by_resize_and_border_checks() {
    let mut panes: HashMap<_, Box<MockPane<GridState>>> = HashMap::new();
    let mut grid = TiledPaneGrid::new(
        &mut panes,
        &HashSet::new(),
        Viewport::default(),
        Viewport::default(),
    );
    let missing = PaneId::Terminal(crate::TerminalId::new(99));
    assert!(grid.can_reduce_pane_width(&missing, 5.0).is_err());
    grid.reduce_pane_height(&missing, 5.0);
    grid.increase_pane_height(&missing, 5.0);
    assert!(!grid.is_inside_viewport(&missing));
    assert!(grid.vertical_borders(&[missing]).is_empty());
    assert!(!grid.pane_is_between_horizontal_borders(&missing, 0, 20));
    assert!(!grid.pane_is_between_vertical_borders(&missing, 0, 80));
    assert!(grid.horizontal_borders(&[missing]).is_empty());
    assert!(grid.find_panes_to_grow(missing).unwrap().is_empty());
    assert!(!grid.fill_space_over_pane(missing));
}

#[test]
fn closing_with_unavailable_neighbor_geometry_removes_only_the_grid_reference() {
    let closing = spec(1, 0, 0, dim_pct(50.0, 40), dim_pct(100.0, 20));
    let mut neighbor = spec(2, 40, 0, dim_pct(50.0, 40), dim_pct(100.0, 20));
    // The override refers to a stack that has no members in the base layout.
    neighbor.geom_override = Some(PaneGeom {
        stacked: Some(9),
        ..neighbor.geom()
    });
    let mut panes: HashMap<_, Box<MockPane<GridState>>> = [closing, neighbor]
        .into_iter()
        .map(|s| (s.id, Box::new(MockPane::from_spec(s))))
        .collect();
    let viewport = Viewport {
        x: 0,
        y: 0,
        cols: 80,
        rows: 20,
    };
    let mut grid = TiledPaneGrid::new(&mut panes, &HashSet::new(), viewport, viewport);
    assert!(grid.find_panes_to_grow(closing.id).is_err());
    assert!(grid.fill_space_over_pane(closing.id));
    assert!(!grid.panes.borrow().contains_key(&closing.id));
    assert!(grid.panes.borrow().contains_key(&neighbor.id));
    drop(grid);
    assert_eq!(panes.len(), 2, "the caller still owns both panes");
    assert_eq!(panes[&neighbor.id].position_and_size(), neighbor.geom());

    panes.remove(&neighbor.id);
    let mut grid = TiledPaneGrid::new(&mut panes, &HashSet::new(), viewport, viewport);
    assert!(grid.find_panes_to_grow(closing.id).unwrap().is_empty());
    assert!(!grid.fill_space_over_pane(closing.id));
    assert!(grid.panes.borrow().contains_key(&closing.id));
}

/// What `split_direction` answers for two flexible dimensions: the longer side, or the columns.
/// Written out because the size of a cell must keep deciding where panes open in such layouts.
fn direction_for_a_flexible_pane(
    cols: usize,
    rows: usize,
    ratio: usize,
    min_cols: usize,
    min_rows: usize,
) -> Option<SplitDirection> {
    if rows * ratio > cols && rows > min_rows {
        Some(SplitDirection::Horizontal)
    } else if cols > min_cols {
        Some(SplitDirection::Vertical)
    } else {
        None
    }
}

#[test]
fn a_pane_is_divided_along_a_flexible_dimension_only() {
    use SplitDirection::{Horizontal, Vertical};
    let sides = [1, 9, 10, 11, 20, 21, 30, 40, 60, 61, 116, 240];
    for (cols, rows) in sides
        .into_iter()
        .flat_map(|cols| sides.map(|rows| (cols, rows)))
    {
        for (ratio, (min_cols, min_rows)) in [1, 2, 4]
            .into_iter()
            .flat_map(|ratio| [(10, 10), (60, 20)].map(|min| (ratio, min)))
        {
            let direction = |cols_are_fixed, rows_are_fixed| {
                let dimension = |size, is_fixed| {
                    if is_fixed {
                        Dimension::fixed(size)
                    } else {
                        dim_pct(50.0, size)
                    }
                };
                let geom = PaneGeom {
                    cols: dimension(cols, cols_are_fixed),
                    rows: dimension(rows, rows_are_fixed),
                    ..Default::default()
                };
                let direction = split_direction(&geom, ratio, min_cols, min_rows);
                assert!(direction.is_none_or(|direction| split(direction, &geom).is_some()));
                direction
            };
            let what = format!("{cols}x{rows}, ratio {ratio}, above {min_cols}x{min_rows}");
            assert_eq!(
                direction(false, false),
                direction_for_a_flexible_pane(cols, rows, ratio, min_cols, min_rows),
                "{what}"
            );
            assert_eq!(
                direction(true, false),
                (rows > min_rows).then_some(Horizontal),
                "{what}, fixed columns"
            );
            // Flexible columns that are too short are no reason to divide the rows instead, and
            // the same goes the other way around.
            assert_eq!(
                direction(false, true),
                (cols > min_cols).then_some(Vertical),
                "{what}, fixed rows"
            );
            assert_eq!(direction(true, true), None, "{what}, fixed");
        }
    }
}
