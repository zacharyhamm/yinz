//! How much a pane keeps of output with few or no line breaks.
use super::*;
use crate::panes::scrollback;

/// The longest row in the scrollback, and all of them together for a limit of `LIMIT` lines.
const MAX_LINE: usize = 32 * 1024;
const LIMIT: usize = 200;
const MAX_CELLS: usize = LIMIT * 512;
const HEIGHT: usize = 6;
const WIDTH: usize = 80;

/// Digits that tell where in the output they are.
fn endless(length: usize) -> String {
    let mut text = String::with_capacity(length + 8);
    let mut number = 0;
    while text.len() < length {
        text.push_str(&format!("{number:07} "));
        number += 1;
    }
    text.truncate(length);
    text
}

fn grid_with(output: &str) -> Grid {
    scrollback::configure(LIMIT);
    create_grid_with_size_and_raw(HEIGHT, WIDTH, output.as_bytes())
}

fn cells_above(grid: &Grid) -> usize {
    grid.lines_above.iter().map(|row| row.columns.len()).sum()
}

fn assert_bounded(grid: &Grid, context: &str) {
    let cells = cells_above(grid);
    assert!(cells <= MAX_CELLS, "{context}: {cells} cells");
    assert!(grid.lines_above.len() <= LIMIT, "{context}");
    let longest = grid.lines_above.iter().map(|row| row.columns.len()).max();
    assert!(longest <= Some(MAX_LINE), "{context}: {longest:?} in a row");
}

fn assert_rows_above_are_counted(grid: &mut Grid) {
    let counted = grid.scrollback_buffer_lines;
    assert_eq!(counted, grid.recalculate_scrollback_buffer_count());
}

/// All the text a pane holds, without the breaks between lines.
fn all_text(grid: &Grid) -> String {
    let rows = || {
        grid.lines_above
            .iter()
            .chain(&grid.viewport)
            .chain(&grid.lines_below)
    };
    rows()
        .flat_map(|row| row.columns.iter().map(|cell| cell.character))
        .collect()
}

#[test]
fn endless_output_does_not_grow_the_scrollback_without_limit() {
    let output = endless(5 * MAX_CELLS + 7);
    let mut grid = grid_with("");
    for part in output.as_bytes().chunks(10_000) {
        feed_bytes(&mut grid, part);
        assert_bounded(&grid, "while printing");
    }
    let kept = all_text(&grid);
    assert!(output.ends_with(&kept), "the end of the output is kept");
    // Only whole rows are dropped, so nearly all of the allowance is used.
    assert!(kept.len() > MAX_CELLS - MAX_LINE, "{}", kept.len());
    assert!(viewport_texts(&grid)[HEIGHT - 1].ends_with(output[output.len() - 7..].trim_end()));
}

#[test]
fn many_long_lines_share_the_limit() {
    let line = endless(4000);
    let mut grid = grid_with("");
    for _ in 0..LIMIT {
        feed_bytes(&mut grid, line.as_bytes());
        feed_bytes(&mut grid, b"\r\n");
        assert_bounded(&grid, "while printing");
    }
    assert_eq!(grid.lines_above.len(), MAX_CELLS / 4000);
    assert_rows_above_are_counted(&mut grid);
}

#[test]
fn ordinary_lines_are_limited_by_their_number_only() {
    let line = endless(500);
    let mut grid = grid_with("");
    for _ in 0..LIMIT + HEIGHT * 3 {
        feed_bytes(&mut grid, line.as_bytes());
        feed_bytes(&mut grid, b"\r\n");
    }
    assert_eq!(grid.lines_above.len(), LIMIT);
}

#[test]
fn scrolling_and_reflowing_an_endless_line_keeps_what_is_there() {
    let output = endless(3 * MAX_LINE);
    let mut grid = grid_with(&output);
    let shown = viewport_texts(&grid);
    assert_eq!(all_text(&grid), output);
    let rows = grid.scrollback_buffer_lines;
    assert_eq!(rows, output.len().div_ceil(WIDTH) - HEIGHT);

    for step in [1, 7, 500, rows] {
        grid.move_viewport_up(step);
        assert_eq!(all_text(&grid), output, "up by {step}");
    }
    assert!(grid.lines_above.is_empty());
    assert_eq!(viewport_texts(&grid)[0], output[..WIDTH].trim_end());
    grid.move_viewport_down(rows);
    assert_eq!(all_text(&grid), output);
    assert_eq!(viewport_texts(&grid), shown);
    assert_eq!(grid.scrollback_buffer_lines, rows);
    assert_bounded(&grid, "after scrolling");

    for (height, width) in [(HEIGHT, 33), (1, 200), (50, 81), (1, 7), (HEIGHT, WIDTH)] {
        grid.force_change_size(height, width);
        assert_eq!(all_text(&grid), output, "{height}x{width}");
        assert_bounded(&grid, "after a resize");
        assert_rows_above_are_counted(&mut grid);
    }
}

#[test]
fn text_taken_from_an_endless_line_has_no_line_breaks() {
    let line = endless(2 * MAX_LINE + 100);
    let mut grid = grid_with(&format!("first\r\n{line}\r\nlast"));
    assert!(grid.lines_above.len() > 2, "the line is kept in parts");
    let expected = format!("first\n{line}\nlast");
    // Spaces at the end of a row are not part of a dump.
    let without_spaces = |text: &str| text.replace(' ', "");
    assert_eq!(
        without_spaces(&grid.dump_screen(true)),
        without_spaces(&expected)
    );
    let styled = grid.dump_screen_with_ansi(true).replace("\u{1b}[m", "");
    assert_eq!(without_spaces(&styled), without_spaces(&expected));
    assert_eq!(
        grid.serialize(Some(0)).unwrap().matches("\n\r").count(),
        3,
        "each line is printed after a line break, and the long one has no other"
    );
    for contents in [
        grid.pane_contents(true, None),
        grid.pane_contents_with_ansi(true, None),
    ] {
        assert_eq!(contents.lines_above_viewport.len(), 2);
    }

    let rows = i32::try_from(grid.scrollback_buffer_lines).unwrap();
    grid.start_selection(&Position::new(-rows, 0));
    grid.end_selection(&Position::new(HEIGHT as i32 - 1, WIDTH as u16));
    assert_eq!(grid.get_selected_text().as_deref(), Some(expected.as_str()));

    // The rows that show where the line was split are no different.
    grid.move_viewport_up(grid.scrollback_buffer_lines - (MAX_LINE / WIDTH - 2));
    let row = (0..HEIGHT)
        .find(|row| grid.viewport[*row].continues_line)
        .expect("the split is on screen");
    let row = i32::try_from(row).unwrap();
    grid.start_selection(&Position::new(row - 1, 0));
    grid.end_selection(&Position::new(row, WIDTH as u16));
    let copied = grid.get_selected_text().unwrap();
    assert!(
        line.contains(&copied) && copied.len() >= WIDTH * 2 - 2,
        "{copied:?}"
    );
}

#[test]
fn a_search_finds_a_match_where_an_endless_line_was_split() {
    let mut line = endless(2 * MAX_LINE);
    // 409 rows of 80 cells fit in one row of the scrollback.
    let split = MAX_LINE / WIDTH * WIDTH;
    line.replace_range(split - 3..split + 3, "needle");
    let mut grid = grid_with(&line);
    grid.set_search_string("needle");
    grid.search_up();
    assert_eq!(grid.search_results.selections.len(), 1);
}

#[test]
fn erasing_the_text_before_a_split_ends_the_line_there() {
    let line = endless(2 * MAX_LINE);
    let mut grid = grid_with(&line);
    // Room for the rows that hold the split.
    grid.force_change_size(500, WIDTH);
    let row = grid
        .viewport
        .iter()
        .position(|row| row.continues_line)
        .expect("the split is on screen");
    feed_bytes(&mut grid, format!("\x1b[{row};1H\x1b[K").as_bytes());
    assert!(grid.viewport[row].starts_line());
    let dump = grid.dump_screen(true);
    assert_eq!(dump.lines().count(), 2, "one line before, one after");
}

#[test]
fn a_snapshot_keeps_an_endless_line_in_one_piece() {
    let line = endless(2 * MAX_LINE);
    let original = grid_with(&line);
    let mut replacement = grid_with("");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
    assert_eq!(replacement.dump_screen(true).lines().count(), 1);
    let output = endless(MAX_CELLS);
    feed_bytes(&mut replacement, output.as_bytes());
    assert_bounded(&replacement, "after more output");
}

/// What a server without this limit hands over.
#[test]
fn a_line_that_is_too_long_already_is_dropped_by_more_output() {
    let mut grid = grid_with("$ ");
    let long = Row::from_columns(
        endless(2 * MAX_CELLS)
            .chars()
            .map(TerminalCharacter::new)
            .collect(),
    );
    grid.lines_above = VecDeque::from([long.canonical()]).into();
    grid.scrollback_buffer_lines = grid.recalculate_scrollback_buffer_count();
    grid.move_viewport_up(3);
    grid.move_viewport_down(3);
    feed_bytes(&mut grid, "next\r\n".repeat(HEIGHT).as_bytes());
    assert_bounded(&grid, "after more output");
    assert_rows_above_are_counted(&mut grid);
}

#[test]
fn images_stay_with_the_text_around_an_endless_line() {
    scrollback::configure(LIMIT);
    let (mut grid, _store) = new_kitty_grid(HEIGHT, WIDTH);
    let mut parser = vte::Parser::new();
    let mut interceptor = KittyApcInterceptor::new();
    let mut feed = |grid: &mut Grid, bytes: &[u8]| {
        feed_kitty_bytes(grid, &mut parser, &mut interceptor, bytes);
    };
    // Just short of a split, so that the resizes below move the split into the scrollback.
    let line = endless(MAX_LINE / WIDTH * WIDTH + WIDTH);
    feed(&mut grid, line.as_bytes());
    feed(&mut grid, b"\r\nMARKER\r");
    feed(
        &mut grid,
        &kitty_apc("a=T,f=24,s=20,v=20,i=1,C=1", &rgb_raster(20, 20)),
    );
    let check = |grid: &mut Grid, context: &str| {
        assert_eq!(
            Some(kitty_image_absolute_cell_row(grid)),
            kitty_marker_absolute_cell_row(grid),
            "{context}"
        );
    };
    check(&mut grid, "printed");
    for (height, width) in [
        (2, WIDTH),
        (1, WIDTH),
        (HEIGHT, WIDTH),
        (1, 40),
        (HEIGHT, WIDTH),
    ] {
        grid.force_change_size(height, width);
        check(&mut grid, &format!("{height}x{width}"));
    }
    let split = |row: &Row| row.continues_line;
    assert!(
        grid.lines_above.iter().chain(&grid.viewport).any(split),
        "the resizes split the line"
    );
    // Dropping the line moves the image up with its text.
    feed(&mut grid, "\r\nnext".repeat(HEIGHT).as_bytes());
    check(&mut grid, "scrolled off");
    feed(&mut grid, "\r\n".repeat(LIMIT - 20).as_bytes());
    check(&mut grid, "after the line was dropped");
}

#[hegel::test(test_cases = 40)]
fn no_mix_of_output_and_scrolling_exceeds_the_limit_or_breaks_the_text(tc: hegel::TestCase) {
    use hegel::generators as gs;
    let size = |max| gs::integers::<usize>().min_value(1).max_value(max);
    let mut grid = grid_with("");
    let numbers = endless(4 * MAX_CELLS);
    let mut output = String::new();
    for _ in 0..tc.draw(size(8)) {
        let length = tc.draw(gs::sampled_from(vec![1, 79, 80, 700, 20_000, 40_000]));
        let ends = tc.draw(gs::booleans());
        let text = &numbers[output.len()..output.len() + length];
        feed_bytes(&mut grid, text.as_bytes());
        output.push_str(text);
        if ends {
            feed_bytes(&mut grid, b"\r\n");
        }
        let context = format!("{} cells printed", output.len());
        assert_rows_above_are_counted(&mut grid);
        let rows = grid.scrollback_buffer_lines + HEIGHT;
        let (up, down) = (tc.draw(size(rows)), tc.draw(size(rows)));
        grid.move_viewport_up(up);
        grid.move_viewport_down(down);
        if tc.draw(gs::booleans()) {
            grid.move_viewport_down(rows);
            grid.force_change_size(tc.draw(size(9)), tc.draw(size(300)));
        }
        assert!(output.ends_with(&all_text(&grid)), "{context}");
        assert_bounded(&grid, &context);
        grid.move_viewport_down(usize::MAX);
        assert!(grid.lines_below.is_empty(), "{context}");
        assert!(output.ends_with(&all_text(&grid)), "{context}");
        assert_bounded(&grid, &context);
    }
}
