use super::*;
use yinz_types::pane_size::{Dimension, PaneGeom};

fn pane(name: &str, x: usize, y: usize, rows: usize, stack_id: usize) -> PaneLayoutManifest {
    PaneLayoutManifest {
        title: Some(name.to_owned()),
        geom: PaneGeom {
            x,
            y,
            rows: Dimension::fixed(rows),
            cols: Dimension::fixed(10),
            stacked: Some(stack_id),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn stack_serialization_is_stable_under_reordered_input() {
    let mut panes = vec![
        pane("lower-expanded", 0, 22, 5, 1),
        pane("right-collapsed", 20, 10, 1, 2),
        pane("left-expanded", 10, 11, 5, 9),
        pane("lower-collapsed", 0, 21, 1, 1),
        pane("right-expanded", 20, 11, 5, 2),
        pane("left-collapsed", 10, 10, 1, 9),
    ];
    let split_size = Some(SplitSize::Fixed(30));
    let expected = stack_layout_from_manifest(&panes, split_size).unwrap();
    assert_eq!(expected.split_size, split_size);
    assert_eq!(
        expected
            .children
            .iter()
            .map(|stack| {
                assert!(stack.children_are_stacked);
                stack
                    .children
                    .iter()
                    .map(|p| (p.name.as_deref().unwrap(), p.is_expanded_in_stack))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>(),
        vec![
            vec![("left-collapsed", false), ("left-expanded", true)],
            vec![("right-collapsed", false), ("right-expanded", true)],
            vec![("lower-collapsed", false), ("lower-expanded", true)],
        ],
    );
    let serialized = serialize_tiled_pane(&expected, false, &mut BTreeMap::new()).to_string();
    for _ in 0..panes.len() {
        panes.rotate_left(1);
        for input in [panes.clone(), panes.iter().rev().cloned().collect()] {
            let layout = stack_layout_from_manifest(&input, split_size).unwrap();
            assert_eq!(layout, expected);
            assert_eq!(
                serialize_tiled_pane(&layout, false, &mut BTreeMap::new()).to_string(),
                serialized
            );
        }
    }
}

#[test]
fn stack_ids_break_ties_at_the_same_position() {
    let panes = vec![pane("later", 10, 20, 5, 9), pane("earlier", 10, 20, 5, 2)];
    let layout = stack_layout_from_manifest(&panes, None).unwrap();
    assert_eq!(
        layout.children[0].children[0].name.as_deref(),
        Some("earlier")
    );
    assert_eq!(
        layout.children[1].children[0].name.as_deref(),
        Some("later")
    );
}

#[test]
fn nonzero_origin_stacks_split_only_at_their_boundaries() {
    let mut panes = vec![
        pane("top-collapsed", 10, 20, 1, 8),
        pane("top-expanded", 10, 21, 8, 8),
        pane("top-tail", 10, 29, 1, 8),
        pane("bottom-collapsed", 10, 30, 1, 3),
        pane("bottom-expanded", 10, 31, 8, 3),
        pane("bottom-tail", 10, 39, 1, 3),
    ];
    for _ in 0..panes.len() {
        panes.rotate_left(1);
        assert_eq!(
            get_row_splits(&panes, &(10, 20), &(20, 40)),
            vec![20, 30, 40]
        );
        let layout = get_tiled_panes_layout_from_panegeoms(&panes, None).unwrap();
        assert_eq!(layout.children.len(), 2);
        for (stack, prefix) in layout.children.iter().zip(["top", "bottom"]) {
            assert_eq!(stack.split_size, Some(SplitSize::Fixed(10)));
            assert!(stack.children_are_stacked);
            assert_eq!(stack.children.len(), 3);
            assert_eq!(
                stack.children[1].name.as_deref(),
                Some(format!("{prefix}-expanded").as_str())
            );
            assert!(stack.children[1].is_expanded_in_stack);
        }
    }
}

/// A stack of `members` panes in `height` rows from `y`, member `open` showing its content under
/// the stack's constraint.
fn stack(
    (x, y): (usize, usize),
    height: usize,
    constraint: Dimension,
    (stack_id, members): (usize, usize),
    open: usize,
) -> Vec<PaneLayoutManifest> {
    let mut y = y;
    (0..members)
        .map(|index| {
            let mut member = pane(&format!("{stack_id}-{index}"), x, y, 1, stack_id);
            if index == open {
                member.geom.rows = constraint;
                member.geom.rows.set_inner(height - (members - 1));
            }
            y += member.geom.rows.as_usize();
            member
        })
        .collect()
}

fn plain(
    name: &str,
    x: usize,
    y: usize,
    cols: usize,
    (percent, rows): (f64, usize),
) -> PaneLayoutManifest {
    let mut pane = pane(name, x, y, rows, 0);
    pane.geom.stacked = None;
    pane.geom.cols = Dimension::fixed(cols);
    pane.geom.rows = Dimension::percent(percent);
    pane.geom.rows.set_inner(rows);
    pane
}

/// The split sizes of a tab of `band` above one pane, checked to be the same for the band in the
/// order given, with the open members first as stack list mode has them, and with the stacks
/// interleaved, each in every rotation and its reverse.
#[track_caller]
fn assert_band_size(band: &[PaneLayoutManifest], expected: SplitSize) {
    let below = plain("below", 0, 10, 20, (75.0, 30));
    let given: Vec<_> = band.iter().cloned().chain([below]).collect();
    let mut open_first = given.clone();
    open_first.sort_by_key(|pane| pane.geom.rows.as_usize() == 1);
    let mut interleaved = given.clone();
    interleaved.sort_by_key(|pane| pane.geom.y);
    for mut panes in [given, open_first, interleaved] {
        for _ in 0..panes.len() {
            panes.rotate_left(1);
            for input in [panes.clone(), panes.iter().rev().cloned().collect()] {
                let layout = get_tiled_panes_layout_from_panegeoms(&input, None).unwrap();
                assert_eq!(layout.children.len(), 2);
                assert_eq!(layout.children[0].split_size, Some(expected));
            }
        }
    }
}

#[test]
fn side_by_side_stacks_keep_their_share_whichever_members_are_open() {
    let quarter = Dimension::percent(25.0);
    for (left_open, right_open) in [(0, 5), (5, 0)] {
        let mut band = stack((0, 0), 10, quarter, (1, 6), left_open);
        band.extend(stack((10, 0), 10, quarter, (2, 6), right_open));
        assert_band_size(&band, SplitSize::Percent(25));
    }
}

#[test]
fn a_pane_above_a_stack_beside_a_taller_stack_keeps_its_share() {
    for (left_open, right_open) in [(0, 5), (1, 0)] {
        let mut band = vec![plain("above", 0, 0, 10, (10.0, 4))];
        band.extend(stack(
            (0, 4),
            6,
            Dimension::percent(15.0),
            (1, 2),
            left_open,
        ));
        band.extend(stack(
            (10, 0),
            10,
            Dimension::percent(25.0),
            (2, 6),
            right_open,
        ));
        assert_band_size(&band, SplitSize::Percent(25));
    }
}

#[test]
fn side_by_side_stacks_of_a_fixed_height_keep_it() {
    let ten = Dimension::fixed(10);
    for (left_open, right_open) in [(0, 5), (5, 0), (2, 2)] {
        let mut band = stack((0, 0), 10, ten, (1, 6), left_open);
        band.extend(stack((10, 0), 10, ten, (2, 6), right_open));
        assert_band_size(&band, SplitSize::Fixed(10));
    }
}
