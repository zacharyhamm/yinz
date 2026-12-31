use super::super::pane_resizer_test_mock::{
    dim_fixed, dim_pct, spec, spec_stacked, MockPane, PaneSpec,
};
use crate::{pane::PaneGeometry, panes::tiled_panes::StackedPanes, panes::PaneId};
use insta::assert_snapshot;
use std::{cell::RefCell, rc::Rc};
use yinz_types::geometry::SplitDirection;
use yinz_types::pane_size::{Dimension, PaneGeom};

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(crate::TerminalId::new(id))
}

fn with_inner(mut dimension: Dimension, cells: usize) -> Dimension {
    dimension.set_inner(cells);
    dimension
}

fn stacks(panes: &mut [MockPane]) -> StackedPanes<'_, MockPane> {
    let panes = panes.iter_mut().map(|pane| (pane.pid(), pane)).collect();
    StackedPanes::new(Rc::new(RefCell::new(panes)))
}

fn snapshot_after(
    specs: &[PaneSpec],
    change: impl FnOnce(&mut StackedPanes<'_, MockPane>),
) -> String {
    let mut panes: Vec<_> = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            MockPane::from_spec(PaneSpec {
                logical_position: Some(index + 1),
                ..*spec
            })
        })
        .collect();
    change(&mut stacks(&mut panes));
    let mut geoms: Vec<_> = panes.iter().map(PaneGeometry::current_geom).collect();
    geoms.sort_by_key(|geom| geom.logical_position);
    format!("{geoms:#?}")
}

fn after_combining(
    specs: &[PaneSpec],
    root: u32,
    neighbors: &[u32],
    direction: SplitDirection,
) -> String {
    let neighbors: Vec<_> = neighbors.iter().copied().map(terminal).collect();
    snapshot_after(specs, |stack| {
        stack
            .combine_to_stack(&terminal(root), &neighbors, direction)
            .unwrap();
    })
}

fn after_breaking_out(specs: &[PaneSpec], focused: u32) -> String {
    snapshot_after(specs, |stack| {
        stack.break_pane_out_of_stack(&terminal(focused)).unwrap();
    })
}

#[test]
fn combine_vertically_aligned_panes_to_stack() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(50.0, 50)),
        spec(2, 0, 50, cols, dim_pct(50.0, 50)),
    ];
    assert_snapshot!(after_combining(&panes, 1, &[2], SplitDirection::Vertical));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_when_lower_pane_is_stacked() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, dim_fixed(1), 0),
        spec_stacked(4, 0, 67, cols, dim_pct(33.3, 33), 0),
    ];
    assert_snapshot!(after_combining(&panes, 2, &[4], SplitDirection::Vertical));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_when_lower_pane_is_stacked_and_flexible_pane_is_on_top_of_stack(
) {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, dim_pct(33.3, 33), 0),
        spec_stacked(4, 0, 99, cols, dim_fixed(1), 0),
    ];
    assert_snapshot!(after_combining(&panes, 2, &[3], SplitDirection::Vertical));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_when_lower_pane_is_stacked_and_flexible_pane_is_mid_stack(
) {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, dim_fixed(1), 0),
        spec_stacked(4, 0, 67, cols, dim_pct(33.3, 32), 0),
        spec_stacked(5, 0, 99, cols, dim_fixed(1), 0),
    ];
    assert_snapshot!(after_combining(&panes, 2, &[4], SplitDirection::Vertical));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_when_both_are_stacked() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec_stacked(1, 0, 0, cols, dim_pct(50.0, 49), 0),
        spec_stacked(2, 0, 49, cols, dim_fixed(1), 0),
        spec_stacked(3, 0, 50, cols, dim_fixed(1), 1),
        spec_stacked(4, 0, 51, cols, dim_pct(50.0, 48), 1),
        spec_stacked(5, 0, 99, cols, dim_fixed(1), 1),
    ];
    assert_snapshot!(after_combining(&panes, 2, &[4], SplitDirection::Vertical));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_with_multiple_non_stacked_neighbors() {
    let panes = [
        spec(1, 0, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec(2, 50, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec_stacked(3, 0, 50, dim_pct(100.0, 100), dim_fixed(1), 1),
        spec_stacked(4, 0, 51, dim_pct(100.0, 100), dim_pct(50.0, 48), 1),
        spec_stacked(5, 0, 99, dim_pct(100.0, 100), dim_fixed(1), 1),
    ];
    assert_snapshot!(after_combining(
        &panes,
        4,
        &[1, 2],
        SplitDirection::Vertical
    ));
}

#[test]
fn combine_vertically_aligned_panes_to_stack_with_multiple_stacked_neighbors() {
    let panes = [
        spec(1, 0, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec_stacked(2, 50, 0, dim_pct(50.0, 50), dim_pct(50.0, 49), 2),
        spec_stacked(3, 50, 49, dim_pct(50.0, 50), dim_fixed(1), 2),
        spec_stacked(4, 0, 50, dim_pct(100.0, 100), dim_fixed(1), 1),
        spec_stacked(5, 0, 51, dim_pct(100.0, 100), dim_pct(50.0, 48), 1),
        spec_stacked(6, 0, 99, dim_pct(100.0, 100), dim_fixed(1), 1),
    ];
    assert_snapshot!(after_combining(
        &panes,
        5,
        &[1, 2],
        SplitDirection::Vertical
    ));
}

#[test]
fn combine_horizontally_aligned_panes_to_stack() {
    let panes = [
        spec(1, 0, 0, dim_pct(50.0, 50), dim_pct(100.0, 100)),
        spec(2, 50, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec(3, 50, 50, dim_pct(50.0, 50), dim_pct(50.0, 50)),
    ];
    assert_snapshot!(after_combining(
        &panes,
        1,
        &[2, 3],
        SplitDirection::Horizontal
    ));
}

#[test]
fn combine_horizontally_aligned_panes_to_stack_when_left_pane_is_stacked() {
    let panes = [
        spec_stacked(1, 0, 0, dim_pct(50.0, 50), dim_pct(100.0, 98), 0),
        spec_stacked(2, 0, 98, dim_pct(50.0, 50), dim_fixed(1), 0),
        spec_stacked(3, 0, 99, dim_pct(50.0, 50), dim_fixed(1), 0),
        spec(4, 50, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec(5, 50, 50, dim_pct(50.0, 50), dim_pct(50.0, 50)),
    ];
    assert_snapshot!(after_combining(
        &panes,
        1,
        &[4, 5],
        SplitDirection::Horizontal
    ));
}

#[test]
fn combine_horizontally_aligned_panes_to_stack_when_right_pane_is_stacked() {
    let panes = [
        spec_stacked(1, 50, 0, dim_pct(50.0, 50), dim_pct(100.0, 98), 0),
        spec_stacked(2, 50, 98, dim_pct(50.0, 50), dim_fixed(1), 0),
        spec_stacked(3, 50, 99, dim_pct(50.0, 50), dim_fixed(1), 0),
        spec(4, 0, 0, dim_pct(50.0, 50), dim_pct(50.0, 50)),
        spec(5, 0, 50, dim_pct(50.0, 50), dim_pct(50.0, 50)),
    ];
    assert_snapshot!(after_combining(
        &panes,
        1,
        &[4, 5],
        SplitDirection::Horizontal
    ));
}

#[test]
fn break_pane_out_of_stack_top() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, dim_pct(33.3, 1), 0),
        spec_stacked(4, 0, 67, cols, with_inner(Dimension::fixed(1), 32), 0),
        spec_stacked(5, 0, 99, cols, dim_fixed(1), 0),
    ];
    // here the bottom pane should be broken out because the focused pane is the top one and should
    // remain in the stack
    assert_snapshot!(after_breaking_out(&panes, 3));
}

#[test]
fn break_pane_out_of_stack_middle() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, dim_fixed(1), 0),
        spec_stacked(4, 0, 67, cols, dim_pct(33.3, 32), 0),
        spec_stacked(5, 0, 99, cols, dim_fixed(1), 0),
    ];
    // here the bottom pane should be broken out (default behavior)
    assert_snapshot!(after_breaking_out(&panes, 4));
}

#[test]
fn break_pane_out_of_stack_bottom() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec_stacked(3, 0, 66, cols, with_inner(Dimension::fixed(1), 32), 0),
        spec_stacked(4, 0, 98, cols, dim_fixed(1), 0),
        spec_stacked(5, 0, 99, cols, dim_pct(33.3, 1), 0),
    ];
    // here the top pane should be broken out, because the focused pane is the bottom one and it
    // should remain in the stack
    assert_snapshot!(after_breaking_out(&panes, 5));
}

#[test]
fn break_next_to_last_pane_out_of_stack() {
    let cols = Dimension::percent(100.0);
    let panes = [
        spec(1, 0, 0, cols, dim_pct(33.3, 33)),
        spec(2, 0, 33, cols, dim_pct(33.3, 33)),
        spec(3, 0, 66, cols, dim_pct(22.1, 22)),
        spec_stacked(4, 0, 88, cols, dim_pct(11.2, 11), 0),
        spec_stacked(5, 0, 99, cols, dim_fixed(1), 0),
    ];
    assert_snapshot!(after_breaking_out(&panes, 4));
}

#[test]
fn focus_transfers_preserve_logical_positions() {
    let cols = Dimension::percent(100.0);
    let mut top = spec_stacked(1, 0, 0, cols, dim_pct(100.0, 9), 0);
    let mut bottom = spec_stacked(2, 0, 9, cols, dim_fixed(1), 0);
    top.logical_position = Some(7);
    bottom.logical_position = Some(3);
    let (above, below) = (top.id, bottom.id);
    let mut owned = [top, bottom].map(MockPane::from_spec);
    let mut stack = stacks(&mut owned);
    stack.move_down(&above, &below).unwrap();
    assert_eq!(
        stack.panes.borrow()[&above]
            .position_and_size()
            .logical_position,
        Some(7)
    );
    assert_eq!(
        stack.panes.borrow()[&below]
            .position_and_size()
            .logical_position,
        Some(3)
    );
    assert!(!stack.panes.borrow()[&below]
        .position_and_size()
        .rows
        .is_fixed());
    stack.move_up(&below, &above).unwrap();
    assert_eq!(
        stack.panes.borrow()[&above]
            .position_and_size()
            .logical_position,
        Some(7)
    );
    assert_eq!(
        stack.panes.borrow()[&below]
            .position_and_size()
            .logical_position,
        Some(3)
    );
    assert!(!stack.panes.borrow()[&above]
        .position_and_size()
        .rows
        .is_fixed());
}

#[test]
fn closing_expanded_pane_preserves_replacement_logical_position() {
    for count in [2, 3] {
        for expanded_at_top in [true, false] {
            let expanded_index = if expanded_at_top { 0 } else { count - 1 };
            let mut owned: Vec<MockPane> = (0..count)
                .map(|index| {
                    let expanded = index == expanded_index;
                    let mut rows = if expanded {
                        Dimension::percent(100.0)
                    } else {
                        Dimension::fixed(1)
                    };
                    rows.set_inner(if expanded { 8 } else { 1 });
                    MockPane::new(
                        PaneId::Terminal(crate::TerminalId::new(index as u32)),
                        PaneGeom {
                            y: if expanded_at_top && index > 0 {
                                index + 7
                            } else {
                                index
                            },
                            rows,
                            cols: Dimension::percent(100.0),
                            logical_position: Some(index + 10),
                            stacked: Some(0),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            let id = |index| PaneId::Terminal(crate::TerminalId::new(index as u32));
            let mut stack = stacks(&mut owned);
            assert!(stack
                .fill_space_over_pane_in_stack(&id(expanded_index))
                .unwrap());
            let replacement = if expanded_at_top { 1 } else { count - 2 };
            let panes = stack.panes.borrow();
            for index in 0..count {
                assert_eq!(
                    panes[&id(index)].position_and_size().logical_position,
                    Some(index + 10)
                );
            }
            let geom = panes[&id(replacement)].position_and_size();
            assert_eq!(geom.rows.as_usize(), 9);
            assert_eq!(geom.stacked, if count == 2 { None } else { Some(0) });
        }
    }
}

#[test]
fn adding_to_a_stack_moves_the_expanded_area_to_the_bottom_and_keeps_the_minimum_height() {
    use crate::pane::MIN_TERMINAL_HEIGHT;
    let open = terminal(1);
    let title = terminal(2);
    for targeted in [false, true] {
        for height in [MIN_TERMINAL_HEIGHT, MIN_TERMINAL_HEIGHT + 1] {
            let cols = Dimension::percent(100.0);
            let mut panes = [
                spec_stacked(1, 3, 4, cols, dim_pct(50.0, height), 0),
                spec_stacked(2, 3, 4 + height, cols, dim_fixed(1), 0),
            ]
            .map(MockPane::from_spec);
            let mut stack = stacks(&mut panes);
            let before = stack.positions_in_stack(&open).unwrap();
            let result = if targeted {
                stack.make_room_for_new_pane_in_stack(&title)
            } else {
                stack.make_room_for_new_pane()
            };
            let after = stack.positions_in_stack(&open).unwrap();
            if height == MIN_TERMINAL_HEIGHT {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "Not enough room for another pane!"
                );
                assert_eq!(after, before);
            } else {
                let new = result.unwrap();
                assert_eq!(
                    (new.x, new.y, new.rows.as_usize()),
                    (3, 6, MIN_TERMINAL_HEIGHT)
                );
                assert_eq!(new.rows.as_percent(), Some(50.0));
                assert_eq!(new.stacked, Some(0));
                assert_eq!((after[0].1.y, after[1].1.y), (4, 5));
                assert!(after.iter().all(|(_, geom)| geom.is_collapsed_in_stack()));
            }
        }
    }
}

#[test]
fn only_untargeted_insertion_can_use_another_stack() {
    use crate::pane::MIN_TERMINAL_HEIGHT;
    let cols = dim_pct(50.0, 40);
    let rows = MIN_TERMINAL_HEIGHT;
    let mut panes = [
        spec_stacked(1, 0, 0, cols, dim_fixed(1), 0),
        spec_stacked(2, 0, 1, cols, dim_pct(100.0, rows), 0),
        spec_stacked(3, 40, 0, cols, dim_fixed(1), 1),
        spec_stacked(4, 40, 1, cols, dim_pct(100.0, rows + 1), 1),
    ]
    .map(MockPane::from_spec);
    let mut stack = stacks(&mut panes);
    let full = terminal(1);
    let available = terminal(3);
    let before = stack.positions_in_stack(&full).unwrap();
    assert_eq!(stack.room_left_in_stack_of_pane_id(&full), Some(0));
    assert_eq!(stack.room_left_in_stack_of_pane_id(&available), Some(1));
    assert!(stack.make_room_for_new_pane_in_stack(&full).is_err());
    let new = stack.make_room_for_new_pane().unwrap();
    assert_eq!((new.stacked, new.x, new.y), (Some(1), 40, 2));
    assert_eq!(stack.positions_in_stack(&full).unwrap(), before);
}

#[test]
fn stack_bounds_preserve_full_height_and_constraint() {
    for fixed in [true, false] {
        let cols = Dimension::percent(100.0);
        let above = spec_stacked(1, 3, 4, cols, dim_fixed(1), 0);
        let expanded_rows = if fixed {
            dim_fixed(6)
        } else {
            dim_pct(50.0, 6)
        };
        let below = spec_stacked(2, 3, 5, cols, expanded_rows, 0);
        let mut panes = [above, below].map(MockPane::from_spec);
        let stack = stacks(&mut panes);
        let mut expected_rows = if fixed {
            Dimension::fixed(7)
        } else {
            Dimension::percent(50.0)
        };
        expected_rows.set_inner(7);
        for id in [above.id, below.id] {
            let bounds = stack.position_and_size_of_stack(&id).unwrap();
            assert_eq!((bounds.x, bounds.y), (3, 4));
            assert_eq!(bounds.rows, expected_rows);
            assert!(!bounds.is_stacked());
        }
    }
}

#[test]
fn resizing_a_stack_requires_one_row_per_member_before_moving_any() {
    let cols = Dimension::percent(100.0);
    let title = terminal(1);
    let mut panes = [
        spec_stacked(1, 3, 4, cols, dim_fixed(1), 0),
        spec_stacked(2, 3, 5, cols, dim_pct(50.0, 6), 0),
    ]
    .map(|mut spec| {
        spec.logical_position = Some(spec.y);
        MockPane::from_spec(spec)
    });
    let mut stack = stacks(&mut panes);
    let before = stack.positions_in_stack(&title).unwrap();
    let mut region = stack.position_and_size_of_stack(&title).unwrap();
    region.y = 0;
    region.rows.set_inner(1);
    assert!(stack.resize_panes_in_stack(&title, region).is_err());
    assert_eq!(stack.positions_in_stack(&title).unwrap(), before);
    region.rows.set_inner(2);
    stack.resize_panes_in_stack(&title, region).unwrap();
    assert_eq!(stack.position_and_size_of_stack(&title).unwrap(), region);

    // A new region supplies the expanded member's constraint, not the members' identities.
    region.rows = dim_fixed(8);
    region.stacked = Some(99);
    region.logical_position = Some(10);
    region.is_pinned = true;
    stack.resize_panes_in_stack(&title, region).unwrap();
    let members = stack.positions_in_stack(&title).unwrap();
    let (_, title) = members[0];
    let (_, open) = members[1];
    assert_eq!(title.rows, dim_fixed(1));
    assert_eq!(open.rows, with_inner(dim_fixed(8), 7));
    assert_eq!((title.stacked, open.stacked), (Some(0), Some(0)));
    assert_eq!(
        (title.logical_position, open.logical_position),
        (Some(4), Some(5))
    );
    assert!(!title.is_pinned);
    assert!(open.is_pinned);
}

#[test]
fn break_pane_out_of_a_stack_too_small_to_split_leaves_it_whole() {
    // Three members in two rows of a fixed-height stack leave no row to break out.
    let cols = Dimension::percent(100.0);
    let mut panes = [
        spec_stacked(1, 0, 0, cols, dim_fixed(1), 0),
        spec_stacked(2, 0, 1, cols, dim_fixed(1), 0),
        spec_stacked(3, 0, 2, cols, with_inner(dim_fixed(2), 0), 0),
    ]
    .map(|mut spec| {
        spec.logical_position = Some(spec.y + 1);
        MockPane::from_spec(spec)
    });
    let mut stack = stacks(&mut panes);
    let before = stack.positions_in_stack(&terminal(1)).unwrap();
    assert!(stack.break_pane_out_of_stack(&terminal(1)).is_none());
    assert_eq!(stack.positions_in_stack(&terminal(1)).unwrap(), before);
}

#[test]
fn stack_positions_distinguish_titles_from_outer_borders() {
    let cols = dim_pct(50.0, 40);
    let mut panes = [
        spec_stacked(1, 0, 0, cols, dim_fixed(1), 0),
        spec_stacked(2, 0, 1, cols, dim_pct(100.0, 8), 0),
        spec_stacked(3, 0, 9, cols, dim_fixed(1), 0),
        // A second stack with only titles has no outside borders.
        spec_stacked(4, 40, 0, cols, dim_fixed(1), 1),
        spec_stacked(5, 40, 1, cols, dim_fixed(1), 1),
        spec(6, 40, 2, cols, dim_pct(80.0, 8)),
    ]
    .map(MockPane::from_spec);
    let positions = stacks(&mut panes).stack_positions().unwrap();
    assert_eq!(
        positions.above,
        [terminal(1), terminal(4), terminal(5)].into()
    );
    assert_eq!(positions.below, [terminal(3)].into());
    assert_eq!(positions.top, [terminal(1)].into());
    assert_eq!(positions.bottom, [terminal(3)].into());
}

#[test]
fn visible_pane_ids_keep_collapsed_stack_titles_and_drop_hidden_panes() {
    use super::super::tiled_pane_ids_on_screen;
    use std::collections::{BTreeMap, HashSet};
    let cols = Dimension::percent(100.0);
    let panes: BTreeMap<PaneId, Box<MockPane>> = [
        spec_stacked(4, 0, 0, cols, dim_fixed(1), 0),
        spec_stacked(2, 0, 1, cols, dim_pct(50.0, 8), 0),
        spec_stacked(3, 0, 9, cols, dim_fixed(1), 0),
        spec(1, 0, 10, cols, dim_pct(50.0, 10)),
    ]
    .into_iter()
    .map(|spec| (spec.id, Box::new(MockPane::from_spec(spec))))
    .collect();

    let nothing_hidden = HashSet::new();
    assert_eq!(
        tiled_pane_ids_on_screen(&panes, &nothing_hidden, true),
        vec![terminal(1), terminal(2), terminal(3), terminal(4)],
        "collapsed titles occupy cells, in id order"
    );
    assert_eq!(
        tiled_pane_ids_on_screen(&panes, &nothing_hidden, false),
        vec![terminal(1), terminal(2)],
        "collapsed members render no content"
    );

    // Fullscreen hides every pane but the fullscreen one, collapsed titles included.
    let hidden: HashSet<PaneId> = [terminal(1), terminal(3), terminal(4)].into();
    assert_eq!(
        tiled_pane_ids_on_screen(&panes, &hidden, true),
        vec![terminal(2)]
    );
    assert_eq!(
        tiled_pane_ids_on_screen(&panes, &hidden, false),
        vec![terminal(2)]
    );
}
