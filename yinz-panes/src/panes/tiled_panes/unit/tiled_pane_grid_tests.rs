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

const DIRECTIONS: [Direction; 4] = [
    Direction::Up,
    Direction::Down,
    Direction::Left,
    Direction::Right,
];
const AREA: Viewport = Viewport {
    x: 0,
    y: 0,
    cols: 100,
    rows: 60,
};

type Panes = HashMap<PaneId, Box<MockPane<GridState>>>;

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(crate::TerminalId::new(id))
}

/// A rectangle of `AREA` that holds a pane or, with several `ids`, a stack of them.
#[derive(Clone, Copy)]
struct Region<'a> {
    ids: &'a [u32],
    open: usize,
    x: usize,
    y: usize,
    cols: usize,
    rows: usize,
    fixed_cols: bool,
    fixed_rows: bool,
}

fn region(ids: &[u32], (x, y): (usize, usize), (cols, rows): (usize, usize)) -> Region<'_> {
    Region {
        ids,
        open: 0,
        x,
        y,
        cols,
        rows,
        fixed_cols: false,
        fixed_rows: false,
    }
}

impl Region<'_> {
    /// Turn an arrangement for `Down` and `Right` into the one for the opposite direction.
    fn facing(mut self, direction: Direction) -> Self {
        match direction {
            Direction::Up => self.y = AREA.rows - self.y - self.rows,
            Direction::Left => self.x = AREA.cols - self.x - self.cols,
            Direction::Down | Direction::Right => {},
        }
        self
    }
    fn geom(&self) -> PaneGeom {
        let dimension = |size: usize, space: usize, is_fixed| {
            if is_fixed {
                Dimension::fixed(size)
            } else {
                dim_pct(size as f64 * 100.0 / space as f64, size)
            }
        };
        PaneGeom {
            x: self.x,
            y: self.y,
            cols: dimension(self.cols, AREA.cols, self.fixed_cols),
            rows: dimension(self.rows, AREA.rows, self.fixed_rows),
            ..Default::default()
        }
    }
}

fn panes_in(regions: &[Region]) -> Panes {
    let mut panes = Panes::new();
    for (stack_id, region) in regions.iter().enumerate() {
        let geoms: Vec<PaneGeom> = if region.ids.len() > 1 {
            super::super::stack_member_geoms(region.geom(), stack_id, region.ids.len(), region.open)
                .collect()
        } else {
            vec![region.geom()]
        };
        for (id, geom) in region.ids.iter().zip(geoms) {
            let mut pane = spec(*id, geom.x, geom.y, geom.cols, geom.rows);
            pane.stacked = geom.stacked;
            panes.insert(pane.id, Box::new(MockPane::from_spec(pane)));
        }
    }
    panes
}

fn geoms_of(panes: &Panes) -> HashMap<PaneId, PaneGeom> {
    panes
        .iter()
        .map(|(id, pane)| (*id, pane.position_and_size()))
        .collect()
}

fn grid_of(panes: &mut Panes) -> TiledPaneGrid<'_, MockPane<GridState>> {
    TiledPaneGrid::new(panes, &HashSet::new(), AREA, AREA)
}

#[test]
fn direct_neighbors_must_fit_and_reach_both_ends_of_the_side() {
    for direction in DIRECTIONS {
        // Two neighbors meet at 30. Vary the far edge of the second one.
        for end in [45, 50, 55] {
            let regions = if direction.is_horizontal() {
                [
                    region(&[1], (0, 10), (50, 40)),
                    region(&[2], (50, 10), (50, 20)),
                    region(&[3], (50, 30), (50, end - 30)),
                ]
            } else {
                [
                    region(&[1], (10, 0), (40, 30)),
                    region(&[2], (10, 30), (20, 30)),
                    region(&[3], (30, 30), (end - 30, 30)),
                ]
            };
            let mut panes = panes_in(&regions.map(|region| region.facing(direction)));
            let grid = grid_of(&mut panes);
            let mut neighbors = grid.direct_neighboring_pane_ids(&terminal(1), direction);
            neighbors.sort_unstable();
            if end == 50 {
                assert_eq!(neighbors, [terminal(2), terminal(3)], "{direction:?}");
            } else {
                assert!(neighbors.is_empty(), "{direction:?}, end {end}");
            }
        }
    }
}

#[test]
fn closing_prefers_selectable_neighbors_in_left_right_up_down_order() {
    let mut panes = panes_in(&[
        region(&[1], (30, 20), (40, 20)),
        region(&[2], (0, 20), (30, 20)),
        region(&[3], (70, 20), (30, 20)),
        region(&[4], (30, 0), (40, 20)),
        region(&[5], (30, 40), (40, 20)),
    ]);
    let mut expected = vec![
        (vec![terminal(2)], SplitDirection::Horizontal),
        (vec![terminal(3)], SplitDirection::Horizontal),
        (vec![terminal(4)], SplitDirection::Vertical),
        (vec![terminal(5)], SplitDirection::Vertical),
    ];
    for id in 2..=5 {
        assert_eq!(
            grid_of(&mut panes).find_panes_to_grow(terminal(1)).unwrap(),
            expected
        );
        panes.get_mut(&terminal(id)).unwrap().set_selectable(false);
        expected.remove(0);
    }
    assert!(grid_of(&mut panes)
        .find_panes_to_grow(terminal(1))
        .unwrap()
        .is_empty());
}

/// Every cell of the area belongs to exactly one pane.
fn assert_tiled(panes: &Panes, area: Size, what: &str) {
    let mut owners: HashMap<(usize, usize), PaneId> = HashMap::new();
    for (id, geom) in geoms_of(panes) {
        for y in geom.y..geom.y + geom.rows.as_usize() {
            for x in geom.x..geom.x + geom.cols.as_usize() {
                assert!(x < area.cols && y < area.rows, "{what}: {id:?} at {geom:?}");
                let other = owners.insert((x, y), id);
                assert!(other.is_none(), "{what}: {id:?} is over {other:?}");
            }
        }
    }
    assert_eq!(owners.len(), area.cols * area.rows, "{what}: blank cells");
}

/// The rectangle of the pane or of its whole stack, and the panes in it from top to bottom.
fn rectangle(panes: &mut Panes, id: u32) -> ((usize, usize), (usize, usize), Vec<u32>) {
    let grid = grid_of(panes);
    let geom = grid.get_pane_geom(&terminal(id)).unwrap();
    let units = StackedPanes::new(grid.panes.clone())
        .units_of(&[terminal(id)])
        .unwrap();
    let ids = units[0]
        .pane_ids
        .iter()
        .map(|id| match id {
            PaneId::Terminal(id) => id.get(),
            PaneId::Plugin(_) => unreachable!("only terminals here"),
        })
        .collect();
    (
        (geom.x, geom.y),
        (geom.cols.as_usize(), geom.rows.as_usize()),
        ids,
    )
}

/// Stack the pane, and check that the answer names exactly the panes that moved.
fn stack(panes: &mut Panes, id: u32, direction: Direction) -> bool {
    let before = geoms_of(panes);
    let changed = grid_of(panes).stack_pane(&terminal(id), direction);
    let after = geoms_of(panes);
    let moved: HashSet<PaneId> = after
        .iter()
        .filter(|(id, geom)| before[id] != **geom)
        .map(|(id, _)| *id)
        .collect();
    let stacked = changed.is_some();
    assert_eq!(
        changed
            .unwrap_or_default()
            .into_iter()
            .collect::<HashSet<_>>(),
        moved,
        "{direction:?}"
    );
    stacked
}

#[test]
fn stacking_beside_a_stack_moves_the_whole_stack() {
    for direction in DIRECTIONS {
        for members in [&[2, 3][..], &[2, 3, 4][..]] {
            for open in 0..members.len() {
                for stack_is_shallow in [false, true] {
                    // The root on one side; next to it a pane or stack that is deep, and one that
                    // is shallow with another pane behind it.
                    let (deep, shallow) = if stack_is_shallow {
                        (&[10][..], members)
                    } else {
                        (members, &[10][..])
                    };
                    let mut regions = if direction.is_horizontal() {
                        [
                            region(&[1], (0, 0), (50, 60)),
                            region(deep, (50, 0), (50, 20)),
                            region(shallow, (50, 20), (20, 40)),
                            region(&[11], (70, 20), (30, 40)),
                        ]
                    } else {
                        [
                            region(&[1], (0, 0), (100, 20)),
                            region(deep, (0, 20), (40, 40)),
                            region(shallow, (40, 20), (60, 15)),
                            region(&[11], (40, 35), (60, 25)),
                        ]
                    };
                    for region in &mut regions {
                        *region = region.facing(direction);
                        if region.ids.len() > 1 {
                            region.open = open;
                        }
                    }
                    let what = format!(
                        "{direction:?}, {members:?}, open {open}, shallow {stack_is_shallow}"
                    );
                    let mut panes = panes_in(&regions);
                    let area = Size {
                        cols: AREA.cols,
                        rows: AREA.rows,
                    };
                    assert_tiled(&panes, area, &what);

                    assert!(stack(&mut panes, 1, direction), "{what}");

                    assert_tiled(&panes, area, &what);
                    let expected = if direction.is_horizontal() {
                        [
                            region(&[], (0, 0), (70, 60)),
                            region(deep, (70, 0), (30, 20)),
                        ]
                    } else {
                        [
                            region(&[], (0, 0), (100, 35)),
                            region(deep, (0, 35), (40, 25)),
                        ]
                    }
                    .map(|region| region.facing(direction));
                    let (origin, size, stacked) = rectangle(&mut panes, 1);
                    assert_eq!(origin, (expected[0].x, expected[0].y), "{what}");
                    assert_eq!(size, (expected[0].cols, expected[0].rows), "{what}");
                    let mut stacked_with_root = shallow.to_vec();
                    if matches!(direction, Direction::Up | Direction::Left) {
                        stacked_with_root.push(1);
                    } else {
                        stacked_with_root.insert(0, 1);
                    }
                    assert_eq!(stacked, stacked_with_root, "{what}");
                    assert_eq!(
                        rectangle(&mut panes, deep[0]),
                        (
                            (expected[1].x, expected[1].y),
                            (expected[1].cols, expected[1].rows),
                            deep.to_vec()
                        ),
                        "{what}"
                    );

                    // The percentages have moved along, so another screen size is filled as well.
                    let mut grid = grid_of(&mut panes);
                    grid.layout(SplitDirection::Horizontal, 130).unwrap();
                    grid.layout(SplitDirection::Vertical, 44).unwrap();
                    drop(grid);
                    let larger = Size {
                        cols: 130,
                        rows: 44,
                    };
                    assert_tiled(&panes, larger, &format!("{what}, resized"));
                }
            }
        }
    }
}

#[test]
fn stacking_shrinks_every_deeper_neighbor() {
    for direction in DIRECTIONS {
        // Along the root: a deep one, a shallow one with another pane behind it, and again.
        let regions = if direction.is_horizontal() {
            [
                region(&[1], (0, 0), (50, 60)),
                region(&[2], (50, 0), (50, 15)),
                region(&[3], (50, 15), (20, 15)),
                region(&[4], (70, 15), (30, 15)),
                region(&[5], (50, 30), (50, 15)),
                region(&[6], (50, 45), (20, 15)),
                region(&[7], (70, 45), (30, 15)),
            ]
        } else {
            [
                region(&[1], (0, 0), (100, 30)),
                region(&[2], (0, 30), (25, 30)),
                region(&[3], (25, 30), (25, 12)),
                region(&[4], (25, 42), (25, 18)),
                region(&[5], (50, 30), (25, 30)),
                region(&[6], (75, 30), (25, 12)),
                region(&[7], (75, 42), (25, 18)),
            ]
        }
        .map(|region| region.facing(direction));
        let mut panes = panes_in(&regions);
        let area = Size {
            cols: AREA.cols,
            rows: AREA.rows,
        };
        assert_tiled(&panes, area, "before");
        assert!(stack(&mut panes, 1, direction), "{direction:?}");
        assert_tiled(&panes, area, &format!("{direction:?}"));
        let (_, _, mut stacked) = rectangle(&mut panes, 1);
        stacked.sort_unstable();
        assert_eq!(stacked, [1, 3, 6], "{direction:?}");
    }
}

#[test]
fn a_fixed_height_stack_keeps_its_height() {
    for direction in [Direction::Left, Direction::Right] {
        let fixed_stack = Region {
            fixed_rows: true,
            ..region(&[2, 3], (50, 0), (50, 10))
        };
        let mut regions = [
            region(&[1], (0, 0), (50, 60)),
            fixed_stack,
            region(&[4], (50, 10), (20, 50)),
            region(&[5], (70, 10), (30, 50)),
        ]
        .map(|region| region.facing(direction));
        let mut panes = panes_in(&regions);
        assert!(stack(&mut panes, 1, direction));
        let x = if direction == Direction::Right { 70 } else { 0 };
        assert_eq!(rectangle(&mut panes, 2), ((x, 0), (30, 10), vec![2, 3]));
        assert!(grid_of(&mut panes)
            .get_pane_geom(&terminal(2))
            .unwrap()
            .rows
            .is_fixed());

        // Where the root could only take it in, its rows would no longer be fixed.
        regions[1].cols = 20;
        regions[1].x = if direction == Direction::Right {
            50
        } else {
            30
        };
        let with_a_shallow_stack = [
            regions[0],
            regions[1],
            region(&[6], (70, 0), (30, 10)).facing(direction),
            region(&[4], (50, 10), (50, 50)).facing(direction),
        ];
        let mut panes = panes_in(&with_a_shallow_stack);
        let before = geoms_of(&panes);
        assert!(!stack(&mut panes, 1, direction));
        assert_eq!(geoms_of(&panes), before, "{direction:?}");
    }
}

#[test]
fn stacking_that_does_not_fit_changes_nothing() {
    let fixed = |region: Region<'static>| Region {
        fixed_cols: true,
        ..region
    };
    let cases: [(&str, Direction, Vec<Region>); 6] = [
        (
            "the strip leaves a stack fewer rows than it has members",
            Direction::Down,
            vec![
                region(&[1], (0, 0), (100, 20)),
                region(&[2, 3, 4], (0, 20), (50, 40)),
                region(&[5], (50, 20), (50, 38)),
                region(&[6], (50, 58), (50, 2)),
            ],
        ),
        (
            "more members than rows",
            Direction::Right,
            vec![
                region(&[1], (0, 0), (50, 5)),
                region(&[2, 3, 4], (50, 0), (50, 3)),
                region(&[5, 6], (50, 3), (50, 2)),
                region(&[7], (0, 5), (100, 55)),
            ],
        ),
        (
            "a neighbor of a fixed width",
            Direction::Right,
            vec![
                region(&[1], (0, 0), (50, 60)),
                fixed(region(&[2], (50, 0), (50, 60))),
            ],
        ),
        (
            "a deeper neighbor of a fixed width",
            Direction::Right,
            vec![
                region(&[1], (0, 0), (50, 60)),
                fixed(region(&[2, 3], (50, 0), (50, 20))),
                region(&[4], (50, 20), (20, 40)),
                region(&[5], (70, 20), (30, 40)),
            ],
        ),
        (
            "a neighbor in the middle of the side is missing",
            Direction::Right,
            vec![
                region(&[1], (0, 0), (50, 60)),
                region(&[2], (50, 0), (50, 20)),
                region(&[3], (50, 40), (50, 20)),
            ],
        ),
        (
            "no neighbor",
            Direction::Up,
            vec![region(&[1], (0, 0), (100, 60))],
        ),
    ];
    for (what, direction, regions) in cases {
        let mut panes = panes_in(&regions);
        let before = geoms_of(&panes);
        assert!(!stack(&mut panes, 1, direction), "{what}");
        assert_eq!(geoms_of(&panes), before, "{what}");
    }
}

#[test]
fn stacking_does_not_leave_the_cell_that_rounding_added() {
    // Two halves of 41 columns: one has 20 of them and the other 21.
    let mut panes = panes_in(&[
        region(&[1], (0, 0), (50, 60)),
        region(&[2], (50, 0), (21, 30)),
        region(&[3], (50, 30), (20, 30)),
    ]);
    for id in [2, 3] {
        let pane = panes.get_mut(&terminal(id)).unwrap();
        let mut geom = pane.position_and_size();
        geom.cols.set_percent(25.0);
        pane.set_geom(geom);
    }
    let before = geoms_of(&panes);
    assert!(!stack(&mut panes, 1, Direction::Right));
    assert_eq!(geoms_of(&panes), before);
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
            let result = grid.stack_pane(&root, direction);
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
    assert!(grid.pane_is_between_borders(&last.id, SplitDirection::Horizontal, 3..6));
    assert!(!grid.pane_is_between_borders(&last.id, SplitDirection::Horizontal, 4..6));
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
    for along in [SplitDirection::Horizontal, SplitDirection::Vertical] {
        assert!(grid.can_reduce_pane(&missing, along, 5.0).is_err());
    }
    for resize in [Resize::Increase, Resize::Decrease] {
        let strategy = ResizeStrategy::new(resize, Some(Direction::Down));
        assert!(grid
            .resize_vertical(&strategy, 5.0, &[missing], &[])
            .is_err());
    }
    assert!(!grid.is_inside_viewport(&missing));
    assert!(grid.vertical_borders(&[missing]).is_empty());
    assert!(!grid.pane_is_between_borders(&missing, SplitDirection::Horizontal, 0..20));
    assert!(!grid.pane_is_between_borders(&missing, SplitDirection::Vertical, 0..80));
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
fn equal_area_splits_choose_the_same_pane_in_either_iteration_order() {
    // The grid normally receives panes in hash order. Exercise both orders
    // directly so the test never relies on a particular random seed.
    let left = region(&[8], (0, 0), (50, 60)).geom();
    let right = region(&[3], (50, 0), (50, 60)).geom();
    let panes = [(terminal(8), left, 5, 5), (terminal(3), right, 5, 5)];
    for ordered in [panes, [panes[1], panes[0]]] {
        let (id, _) = room_in_geometries(ordered.into_iter(), None).unwrap();
        assert_eq!(id, terminal(8));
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

#[test]
fn split_partitions_the_original_even_without_a_solver_pass() {
    for cells in 0..=251 {
        let rect = PaneGeom {
            x: 17,
            y: 9,
            cols: dim_pct(30.0, cells),
            rows: dim_pct(45.0, cells),
            ..Default::default()
        };
        for direction in [SplitDirection::Horizontal, SplitDirection::Vertical] {
            let Some((a, b)) = split(direction, &rect) else {
                assert!(cells < 2);
                continue;
            };
            assert_eq!((a.x, a.y), (rect.x, rect.y));
            let (first, second) = match direction {
                SplitDirection::Vertical => {
                    assert_eq!((a.rows, b.rows), (rect.rows, rect.rows));
                    assert_eq!((b.x, b.y), (a.x + a.cols.as_usize(), a.y));
                    (a.cols, b.cols)
                },
                SplitDirection::Horizontal => {
                    assert_eq!((a.cols, b.cols), (rect.cols, rect.cols));
                    assert_eq!((b.x, b.y), (a.x, a.y + a.rows.as_usize()));
                    (a.rows, b.rows)
                },
            };
            assert!(first.as_usize() > 0 && second.as_usize() > 0);
            assert_eq!(first.as_usize() + second.as_usize(), cells);
            assert_eq!(first.as_percent(), second.as_percent());
        }
    }
}
