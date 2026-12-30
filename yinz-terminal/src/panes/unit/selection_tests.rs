use super::*;

#[test]
fn selection_start() {
    let mut selection = Selection::default();
    selection.start(Position::new(10, 10));

    assert!(selection.active);
    assert_eq!(selection.start, Position::new(10, 10));
    assert_eq!(selection.end, Position::new(10, 10));
}

#[test]
fn selection_to() {
    let mut selection = Selection::default();
    selection.start(Position::new(10, 10));
    let is_active = selection.active;
    selection.to(Position::new(20, 30));

    assert_eq!(selection.active, is_active);
    assert_eq!(selection.end, Position::new(20, 30));
}

#[test]
fn selection_end() {
    let mut selection = Selection::default();
    selection.start(Position::new(10, 10));
    selection.end(Position::new(20, 30));

    assert!(!selection.active);
    assert_eq!(selection.end, Position::new(20, 30));
}

#[test]
fn swap_ends_round_trips_and_keeps_the_selected_region() {
    let mut selection = Selection::default();
    selection.start(Position::new(10, 5));
    selection.to(Position::new(10, 9));
    let contained: Vec<usize> = (0..12).filter(|col| selection.contains(10, *col)).collect();

    selection.swap_ends();
    assert_eq!(selection.start, Position::new(10, 9));
    assert_eq!(selection.end, Position::new(10, 5));
    assert!(selection.active, "the selection is still being moved");
    assert_eq!(
        (0..12)
            .filter(|col| selection.contains(10, *col))
            .collect::<Vec<usize>>(),
        contained,
        "swapping the ends does not change which cells are selected"
    );

    selection.swap_ends();
    assert_eq!(selection.start, Position::new(10, 5));
    assert_eq!(selection.end, Position::new(10, 9));
}

fn active_selection() -> Selection {
    Selection {
        start: Position::new(10, 10),
        end: Position::new(20, 20),
        active: true,
        ..Selection::default()
    }
}

#[test]
fn add_word_to_position_extend_line_above() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(10, 10), Position::new(10, 15)));
    let word_start = Position::new(9, 5);
    let word_end = Position::new(9, 6);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, word_start);
    assert_eq!(selection.end, original.end);
}

#[test]
fn add_word_to_position_extend_line_below() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(20, 15), Position::new(20, 20)));
    let word_start = Position::new(21, 5);
    let word_end = Position::new(21, 6);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, original.start);
    assert_eq!(selection.end, word_end);
}

#[test]
fn add_word_to_position_reduce_from_above() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(10, 10), Position::new(10, 20)));
    let word_start = Position::new(11, 5);
    let word_end = Position::new(11, 6);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, word_start);
    assert_eq!(selection.end, original.end);
}

#[test]
fn add_word_to_position_reduce_from_below() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(20, 10), Position::new(20, 20)));
    let word_start = Position::new(19, 5);
    let word_end = Position::new(19, 6);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, original.start);
    assert_eq!(selection.end, word_end);
}

#[test]
fn add_word_to_position_extend_right() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(20, 10), Position::new(20, 20)));
    let word_start = Position::new(20, 21);
    let word_end = Position::new(20, 23);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, original.start);
    assert_eq!(selection.end, word_end);
}

#[test]
fn add_word_to_position_extend_left() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(10, 10), Position::new(10, 20)));
    let word_start = Position::new(10, 5);
    let word_end = Position::new(10, 9);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, word_start);
    assert_eq!(selection.end, original.end);
}

#[test]
fn add_word_to_position_reduce_from_left() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(10, 10), Position::new(10, 20)));
    let word_start = Position::new(10, 20);
    let word_end = Position::new(10, 30);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, word_start);
    assert_eq!(selection.end, original.end);
}

#[test]
fn add_word_to_position_reduce_from_right() {
    let mut selection = active_selection();
    let original = selection;
    selection.last_added_word_position = Some((Position::new(20, 10), Position::new(20, 20)));
    let word_start = Position::new(20, 5);
    let word_end = Position::new(20, 10);
    selection.add_word_to_position(word_start, word_end);
    assert_eq!(selection.start, original.start);
    assert_eq!(selection.end, word_end);
}

#[test]
fn add_line_to_position_extends_and_reduces_both_edges() {
    let original = active_selection();
    for (last, line, start, end) in [
        (10, 9, Position::new(9, 0), original.end),
        (10, 11, Position::new(11, 0), original.end),
        (20, 21, original.start, Position::new(21, 21)),
        (20, 19, original.start, Position::new(19, 21)),
        (20, 20, original.start, original.end),
    ] {
        let mut selection = original;
        selection.last_added_line_index = Some(last);
        selection.add_line_to_position(line, 21);
        assert_eq!(
            (selection.start, selection.end),
            (start, end),
            "{last} to {line}"
        );
        assert_eq!(selection.last_added_line_index, Some(line));
    }
}

#[test]
fn the_first_and_repeated_samples_only_record_the_anchor() {
    let mut selection = active_selection();
    let word = (Position::new(8, 0), Position::new(8, 4));
    for _ in 0..2 {
        selection.add_word_to_position(word.0, word.1);
        selection.add_line_to_position(8, 12);
        assert_eq!(
            selection,
            Selection {
                last_added_word_position: Some(word),
                last_added_line_index: Some(8),
                ..active_selection()
            }
        );
    }
}

#[test]
fn finalize_sets_active_to_false() {
    let mut selection = Selection::default();
    selection.start(Position::new(10, 10));
    assert!(selection.active);

    selection.finalize();
    assert!(!selection.active);
}

#[test]
fn finalize_preserves_positions() {
    let start = Position::new(5, 10);
    let end = Position::new(15, 20);
    let mut selection = Selection {
        start,
        end,
        active: true,
        last_added_word_position: Some((start, end)),
        last_added_line_index: None,
    };

    selection.finalize();

    assert_eq!(selection.start, start);
    assert_eq!(selection.end, end);
    assert!(!selection.active);
}

#[test]
fn double_click_then_scroll_moves_both_positions() {
    let word_start = Position::new(10, 5);
    let word_end = Position::new(10, 15);
    let mut selection = Selection::default();

    selection.set_start_and_end_positions(word_start, word_end);
    assert!(selection.active);

    selection.finalize();
    assert!(!selection.active);

    selection.move_down(3);

    assert_eq!(selection.start, Position::new(13, 5));
    assert_eq!(selection.end, Position::new(13, 15));
}

#[test]
fn triple_click_then_scroll_moves_both_positions() {
    let line_start = Position::new(10, 0);
    let line_end = Position::new(10, 80);
    let mut selection = Selection::default();

    selection.set_start_and_end_positions(line_start, line_end);
    selection.finalize();

    selection.move_up(5);

    assert_eq!(selection.start, Position::new(5, 0));
    assert_eq!(selection.end, Position::new(5, 80));
}

#[test]
fn set_start_and_end_without_finalize_only_moves_start() {
    let word_start = Position::new(10, 5);
    let word_end = Position::new(10, 15);
    let mut selection = Selection::default();

    selection.set_start_and_end_positions(word_start, word_end);
    assert!(selection.active);

    selection.move_down(3);

    assert_eq!(selection.start, Position::new(13, 5));
    assert_eq!(selection.end, word_end);
}

mod props {
    use super::*;
    use hegel::generators::{self};

    #[hegel::composite]
    fn positions(tc: &hegel::TestCase) -> Position {
        // Lines are `isize` internally but `Position::new` takes i32/u16, and
        // move_up/move_down shift lines without saturating — stay well inside
        // the range so the *test* can't be what overflows.
        let line = tc.draw(
            generators::integers::<i32>()
                .min_value(-100_000)
                .max_value(100_000),
        );
        let column = tc.draw(generators::integers::<u16>());
        Position::new(line, column)
    }

    #[hegel::composite]
    fn selections(tc: &hegel::TestCase) -> Selection {
        let start = tc.draw(positions());
        let end = tc.draw(positions());
        let active = tc.draw(generators::booleans());
        Selection {
            start,
            end,
            active,
            last_added_word_position: None,
            last_added_line_index: None,
        }
    }

    /// Independent oracle for `contains`: a selection covers a contiguous run
    /// of cells in reading order, from `start` inclusive to `end` exclusive.
    /// The six hand-picked `TestCase` rows this replaced were points on it.
    fn oracle_contains(selection: &Selection, row: usize, col: usize) -> bool {
        let sorted = selection.sorted();
        let cell = (row as isize, col);
        let start = (sorted.start.line.get(), sorted.start.column.get());
        let end = (sorted.end.line.get(), sorted.end.column.get());
        cell >= start && cell < end
    }

    #[hegel::test]
    fn contains_agrees_with_a_reading_order_range(tc: hegel::TestCase) {
        let selection = tc.draw(selections());
        // Query near the selection's own lines, otherwise almost every probe
        // lands outside and the test proves nothing.
        let sorted = selection.sorted();
        let low = sorted.start.line.get().max(0);
        let high = sorted.end.line.get().max(0);
        let row = tc.draw(
            generators::integers::<isize>()
                .min_value((low - 2).max(0))
                .max_value(high + 2),
        ) as usize;
        let col = tc.draw(generators::integers::<usize>().max_value(u16::MAX as usize));
        assert_eq!(
            selection.contains(row, col),
            oracle_contains(&selection, row, col),
            "contains({}, {}) disagreed with the oracle for {:?}",
            row,
            col,
            selection
        );
    }

    #[hegel::test]
    fn sorted_orders_the_endpoints_and_is_idempotent(tc: hegel::TestCase) {
        let selection = tc.draw(selections());
        let once = selection.sorted();
        assert!(
            once.start <= once.end,
            "{:?} sorted to {:?} which is still inverted",
            selection,
            once
        );
        assert_eq!(once, once.sorted(), "sorted() is not idempotent");
    }

    #[hegel::test]
    fn line_indices_covers_exactly_the_rows_contains_row_accepts(tc: hegel::TestCase) {
        let selection = tc.draw(selections());
        let indices = selection.line_indices();
        // `contains_row` takes a usize, so only non-negative rows are
        // reachable; a wholly-negative selection leaves nothing to probe.
        let lo = (*indices.start() - 2).max(0);
        let hi = (indices.end() + 2).max(lo);
        let row = tc.draw(generators::integers::<isize>().min_value(lo).max_value(hi));
        assert_eq!(
            selection.contains_row(row as usize),
            indices.contains(&row),
            "contains_row({}) disagreed with line_indices() {:?} for {:?}",
            row,
            selection.line_indices(),
            selection
        );
    }

    #[hegel::test]
    fn a_contained_cell_is_always_on_a_contained_row(tc: hegel::TestCase) {
        let selection = tc.draw(selections());
        let sorted = selection.sorted();
        let row = tc.draw(
            generators::integers::<isize>()
                .min_value(sorted.start.line.get().max(0))
                .max_value(sorted.end.line.get().max(0)),
        ) as usize;
        let col = tc.draw(generators::integers::<usize>().max_value(u16::MAX as usize));
        if selection.contains(row, col) {
            assert!(
                selection.contains_row(row),
                "{:?} contains cell ({}, {}) but not row {}",
                selection,
                row,
                col,
                row
            );
        }
    }

    /// Replaces move_up_inactive / move_up_active / move_down_inactive /
    /// move_down_active: scrolling up then back down restores the selection,
    /// and an active selection anchors its end either way.
    #[hegel::test]
    fn scrolling_up_then_down_by_the_same_amount_restores_the_selection(tc: hegel::TestCase) {
        let original = tc.draw(selections());
        let lines = tc.draw(generators::integers::<usize>().max_value(100_000));
        let mut selection = original;
        selection.move_up(lines);
        selection.move_down(lines);
        assert_eq!(
            (selection.start, selection.end),
            (original.start, original.end),
            "move_up({0}) then move_down({0}) did not restore {1:?}",
            lines,
            original
        );
    }

    #[hegel::test]
    fn an_active_selection_anchors_its_end_while_scrolling(tc: hegel::TestCase) {
        let original = tc.draw(selections());
        let lines = tc.draw(generators::integers::<usize>().max_value(100_000));
        let mut selection = original;
        selection.move_up(lines);
        if original.active {
            assert_eq!(
                selection.end, original.end,
                "active selection {:?} moved its end",
                original
            );
        } else {
            assert_eq!(
                selection.end.line.get(),
                original.end.line.get() - lines as isize,
                "inactive selection {:?} did not move its end",
                original
            );
        }
    }

    #[hegel::test]
    fn offset_shifts_every_contained_cell_by_the_same_amount(tc: hegel::TestCase) {
        let selection = tc.draw(selections());
        let offset_x = tc.draw(generators::integers::<usize>().max_value(1_000));
        let offset_y = tc.draw(generators::integers::<usize>().max_value(1_000));
        let shifted = selection.offset(offset_x, offset_y);

        let sorted = selection.sorted();
        let row = tc.draw(
            generators::integers::<isize>()
                .min_value(sorted.start.line.get().max(0))
                .max_value(sorted.end.line.get().max(0)),
        ) as usize;
        let col = tc.draw(generators::integers::<usize>().max_value(u16::MAX as usize));
        assert_eq!(
            selection.contains(row, col),
            shifted.contains(row + offset_y, col + offset_x),
            "cell ({}, {}) changed membership when {:?} was offset by ({}, {})",
            row,
            col,
            selection,
            offset_x,
            offset_y
        );
    }

    #[hegel::test]
    fn an_empty_selection_contains_nothing(tc: hegel::TestCase) {
        let mut selection = tc.draw(selections());
        let position = tc.draw(positions());
        selection.start = position;
        selection.end = position;
        assert!(selection.is_empty());
        let row = tc.draw(generators::integers::<usize>().max_value(200_000));
        let col = tc.draw(generators::integers::<usize>().max_value(u16::MAX as usize));
        assert!(
            !selection.contains(row, col),
            "empty selection at {:?} claimed to contain ({}, {})",
            position,
            row,
            col
        );
    }
}
