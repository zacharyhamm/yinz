//! How much a pane keeps of output with few or no line breaks.
use super::*;
use crate::panes::grid::LinesAbove;
use yinz_types::internal_ids::PluginId;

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
    let mut grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, b"");
    grid.lines_above = LinesAbove::new(LIMIT);
    feed_bytes(&mut grid, output.as_bytes());
    grid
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

/// `grep --color` ends its lines like this. The erase fills the row to the edge of the pane.
#[test]
fn erased_line_ends_do_not_shorten_the_scrollback_of_a_wide_pane() {
    let lines = "x\x1b[K\r\n".repeat(LIMIT + 60);
    for width in [WIDTH, 640, 1000] {
        let mut grid = grid_with("");
        grid.change_size(HEIGHT, width);
        feed_bytes(&mut grid, lines.as_bytes());
        assert_eq!(grid.lines_above.len(), LIMIT, "{width} columns");
        // The rows keep their cells in a narrower pane.
        grid.change_size(HEIGHT, WIDTH);
        feed_bytes(&mut grid, b"y\r\n");
        assert_eq!(grid.lines_above.len(), LIMIT, "{width} columns, narrower");
        feed_bytes(&mut grid, b"\x1b[?1049h\x1b[?1049lz\r\n");
        assert_eq!(grid.lines_above.len(), LIMIT, "after a full-screen program");
        assert_rows_above_are_counted(&mut grid);
    }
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
    assert_eq!(grid.dump_screen(true), expected);
    let styled = grid.dump_screen_with_ansi(true).replace("\u{1b}[m", "");
    assert_eq!(styled, expected);
    assert_eq!(
        grid.serialize(Some(0)).unwrap().matches("\n\r").count(),
        3,
        "each line is printed after a line break, and the long one has no other"
    );
    for (contents, tail) in [
        (
            grid.pane_contents(true, None),
            grid.pane_contents(true, Some(1)),
        ),
        (
            grid.pane_contents_with_ansi(true, None),
            grid.pane_contents_with_ansi(true, Some(1)),
        ),
    ] {
        assert_eq!(contents.lines_above_viewport.len(), 2);
        assert_eq!(
            tail.lines_above_viewport,
            contents.lines_above_viewport[1..]
        );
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

/// The cells in front of the first split of an endless line: 409 rows of `WIDTH` cells.
const SPLIT: usize = MAX_LINE / WIDTH * WIDTH;

/// A line that is kept in parts, with `text` starting `before` cells in front of the first split.
fn line_with(text: &str, before: usize) -> String {
    let mut line = "w ".repeat(MAX_LINE);
    line.replace_range(SPLIT - before..SPLIT - before + text.len(), text);
    line
}

/// Scrolls until the row after the first split is the viewport row `row`.
fn show_split_at(grid: &mut Grid, row: usize) {
    grid.move_viewport_up(grid.scrollback_buffer_lines + row - SPLIT / WIDTH);
    let split = grid.viewport.iter().position(|row| row.continues_line);
    assert_eq!(split, Some(row), "the split is on screen");
}

#[test]
fn an_editor_opens_the_scrollback_at_the_row_of_the_cursor() {
    let numbered = |name: &str, count: usize| -> String {
        (0..count)
            .map(|line| format!("{name} {line}\r\n"))
            .collect()
    };
    let wrapped = "x".repeat(WIDTH * 2 + 3);
    let output = format!(
        "{}{}\r\n{}{wrapped}\r\n{}",
        numbered("before", 20),
        endless(2 * MAX_LINE),
        numbered("after", 30),
        numbered("end", 30),
    );
    let mut grid = grid_with(&output);
    let line_at_cursor = |grid: &Grid| {
        let dump = grid.dump_screen(true);
        let line = dump.lines().nth(grid.cursor_line_in_dump() - 1);
        line.unwrap_or_default().to_owned()
    };
    assert_eq!(line_at_cursor(&grid), "", "at the bottom");
    for (up, expected) in [
        (10, "end 20"),
        (21, wrapped.as_str()),
        (1, &wrapped),
        (1, &wrapped),
        (1, "after 29"),
        (29, "after 0"),
    ] {
        grid.move_viewport_up(up);
        assert_eq!(line_at_cursor(&grid), expected);
    }
    // The dump begins within a line whose start is gone.
    grid.move_viewport_up(1);
    grid.clear_lines_above();
    assert!(!grid.viewport[0].starts_line());
    grid.cursor.y = 0;
    assert_eq!(grid.cursor_line_in_dump(), 1);
}

#[test]
fn a_url_across_a_split_is_one_link() {
    let url = format!("https://example.com/{}", "abcdefghij".repeat(30));
    let mut grid = grid_with(&line_with(&format!(" {url} "), 101));
    // 100 characters of the URL are in front of the split and 220 behind it.
    let is_linked = |grid: &mut Grid, rows: &[(i32, std::ops::Range<u16>)], context: &str| {
        grid.read_changes(0, 0);
        for row in 0..HEIGHT as i32 {
            let linked = rows.iter().find(|(linked, _)| *linked == row);
            for column in 0..WIDTH as u16 {
                let expected = linked.filter(|(_, columns)| columns.contains(&column));
                assert_eq!(
                    grid.link_at(&Position::new(row, column)).as_deref(),
                    expected.map(|_| url.as_str()),
                    "{context}, {row}:{column}"
                );
            }
        }
    };
    show_split_at(&mut grid, 2);
    let rows = [(0, 60..80), (1, 0..80), (2, 0..80), (3, 0..80), (4, 0..60)];
    is_linked(&mut grid, &rows, "all of it is on screen");
    grid.move_viewport_down(1);
    let rows = [(0, 0..80), (1, 0..80), (2, 0..80), (3, 0..60)];
    is_linked(&mut grid, &rows, "it begins above the viewport");
    grid.move_viewport_down(2);
    let rows = [(0, 0..80), (1, 0..60)];
    is_linked(&mut grid, &rows, "the split is above the viewport");
    grid.move_viewport_up(7);
    let rows = [(4, 60..80), (5, 0..80)];
    is_linked(&mut grid, &rows, "the split is below the viewport");
}

#[test]
fn a_click_selects_the_word_and_the_line_across_a_split() {
    let word = "word".repeat(10);
    let mut grid = grid_with(&line_with(&format!(" {word} "), 21));
    show_split_at(&mut grid, 2);
    let viewport_text: String = grid
        .viewport
        .iter()
        .flat_map(|row| row.columns.iter().map(|cell| cell.character))
        .collect();
    for position in [Position::new(1, 70), Position::new(2, 5)] {
        let (start, end) = grid.word_around_position(&position).unwrap();
        assert_eq!(
            grid.text_in_range(start, end),
            Some(word.clone()),
            "{position:?}"
        );
        let (start, end) = grid.canonical_line_around_position(&position).unwrap();
        assert_eq!(
            grid.text_in_range(start, end),
            Some(viewport_text.clone()),
            "{position:?}"
        );
    }
}

#[test]
fn a_plugin_highlight_matches_across_a_split() {
    let mut grid = grid_with(&line_with("NEEDLE", 3));
    // At the bottom, where the program can still change the text.
    grid.force_change_size(500, WIDTH);
    let split = grid.viewport.iter().position(|row| row.continues_line);
    let split = split.expect("the split is on screen");
    let highlight = create_highlight("NEEDLE", false, true, false, false, HighlightLayer::Hint);
    grid.set_plugin_regex_highlights(PluginId::new(1), vec![highlight], &Style::default());
    let before = Position::new(split as i32 - 1, 78);
    let after = Position::new(split as i32, 1);
    for position in [before, after] {
        assert!(
            grid.plugin_highlight_at(&position).is_some(),
            "{position:?}"
        );
    }
    grid.read_changes(0, 0);

    // Erasing one side of the split repaints the other one.
    feed_bytes(&mut grid, format!("\x1b[{split};78H\x1b[K").as_bytes());
    assert!(grid.plugin_highlight_at(&after).is_none());
    let (chunks, _, _) = grid.read_changes(0, 0);
    assert!(chunks.iter().any(|chunk| chunk.y == split));
}

#[test]
fn a_changed_row_before_a_split_is_sent_again_with_the_rest_of_its_line() {
    let mut grid = grid_with(&line_with("", 0));
    grid.force_change_size(500, WIDTH);
    feed_bytes(&mut grid, b"\x1b[500;1H\r\nother\r\nlines");
    let split = grid.viewport.iter().position(|row| row.continues_line);
    let split = split.expect("the split is on screen");
    grid.read_changes(0, 0);

    // The row before the split changes, and everything moves up by one.
    feed_bytes(&mut grid, format!("\x1b[{split};78Hx").as_bytes());
    feed_bytes(&mut grid, b"\x1b[500;1H\n");
    let (chunks, _, _) = grid.read_changes(0, 0);
    assert!(grid.viewport[split - 1].continues_line);
    let is_resent = |row: usize| {
        let chunk = chunks.iter().find(|chunk| chunk.y == row).unwrap();
        !chunk.row_shift.expect("a shifted render").moved
    };
    assert!(is_resent(split - 2), "the row that changed");
    assert!(is_resent(split - 1), "the row after the split");
    let other = viewport_position_of(&grid, "other").line.get() as usize;
    assert!(!is_resent(other), "another line");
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

/// `lines` as a server without the limit on cells hands them over, restored.
fn restored_from_older_server(lines: &[String], alternate_screen: bool) -> Grid {
    let mut original = grid_with(&format!("{}$ ", "\r\n".repeat(HEIGHT - 1)));
    let rows = lines.iter().map(|line| {
        let row = Row::from_columns(line.chars().map(TerminalCharacter::new).collect());
        row.canonical()
    });
    original.lines_above = original.lines_above.with_rows(rows.collect());
    original.scrollback_buffer_lines = original.recalculate_scrollback_buffer_count();
    if alternate_screen {
        feed_bytes(&mut original, b"\x1b[?1049h");
    }
    let mut snapshot = original.migration_state().unwrap();
    let fields = snapshot.as_object_mut().unwrap();
    assert!(fields.remove("scrollback_cells_per_line").is_some());
    let mut restored = grid_with("");
    restored.restore_migration_state(snapshot).unwrap();
    if alternate_screen {
        feed_bytes(&mut restored, b"\x1b[?1049l");
    }
    restored
}

#[test]
fn scrolling_after_an_update_from_an_older_server_drops_nothing() {
    let numbered = |line: usize| format!("{line:01000}");
    let lines: Vec<String> = (0..LIMIT).map(numbered).collect();
    for alternate_screen in [false, true] {
        let mut grid = restored_from_older_server(&lines, alternate_screen);
        assert_bounded(&grid, "restored");
        assert_rows_above_are_counted(&mut grid);
        let kept = MAX_CELLS / 1000;
        assert_eq!(grid.lines_above.len(), kept);
        let text = all_text(&grid);
        assert!(text.starts_with(&lines[LIMIT - kept]), "the newest lines");
        let rows = grid.scrollback_buffer_lines;
        grid.move_viewport_up(3);
        assert_eq!(all_text(&grid), text);
        assert_eq!(grid.scrollback_position_and_length(), (3, rows));
        assert_rows_above_are_counted(&mut grid);
        grid.move_viewport_up(usize::MAX);
        assert_eq!(all_text(&grid), text);
        grid.move_viewport_down(usize::MAX);
        assert_eq!(all_text(&grid), text);
        assert_eq!(grid.scrollback_buffer_lines, rows);
    }
}

#[test]
fn a_line_that_is_too_long_already_is_split_by_an_update() {
    let long = endless(2 * MAX_CELLS);
    let mut grid = restored_from_older_server(std::slice::from_ref(&long), false);
    assert_bounded(&grid, "restored");
    assert_rows_above_are_counted(&mut grid);
    let text = all_text(&grid);
    let kept = text.strip_suffix("$ ").unwrap();
    assert!(long.ends_with(kept), "the end of the line is kept");
    assert!(kept.len() > MAX_CELLS - MAX_LINE, "{}", kept.len());
    assert_eq!(grid.dump_screen(true).lines().count(), 1 + HEIGHT);
    grid.move_viewport_up(3);
    grid.move_viewport_down(3);
    assert_eq!(all_text(&grid), text);
    feed_bytes(&mut grid, "next\r\n".repeat(HEIGHT).as_bytes());
    assert_bounded(&grid, "after more output");
    assert_rows_above_are_counted(&mut grid);
}

#[test]
fn an_update_keeps_the_lines_of_a_pane_that_was_wider_before() {
    let mut original = grid_with("");
    original.change_size(HEIGHT, 1000);
    feed_bytes(&mut original, "x\x1b[K\r\n".repeat(LIMIT + 60).as_bytes());
    original.change_size(HEIGHT, WIDTH);
    assert_eq!(original.lines_above.len(), LIMIT);
    let mut restored = grid_with("");
    restored
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    feed_bytes(&mut restored, b"y\r\n");
    assert_eq!(restored.lines_above.len(), LIMIT);
}

#[test]
fn images_stay_with_the_text_around_an_endless_line() {
    let (mut grid, _store) = new_kitty_grid(HEIGHT, WIDTH);
    grid.lines_above = LinesAbove::new(LIMIT);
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

#[test]
fn independent_scrollback_limits_survive_reset_alternate_screen_and_restore() {
    let mut grids = [3, 19].map(|limit| {
        let mut grid = grid_with("");
        grid.lines_above = LinesAbove::new(limit);
        (limit, grid)
    });
    for operation in [b"".as_slice(), b"\x1bc", b"\x1b[?1049hother\x1b[?1049l"] {
        for (limit, grid) in &mut grids {
            feed_bytes(grid, operation);
            feed_bytes(grid, &b"row\r\n".repeat(32));
            assert_eq!(grid.lines_above.len(), *limit);
            assert_rows_above_are_counted(grid);
        }
    }
    // A live update restores as much of the source as the destination accepts.
    let snapshot = grids[1].1.migration_state().unwrap();
    grids[0].1.restore_migration_state(snapshot).unwrap();
    for (limit, mut grid) in grids {
        feed_bytes(&mut grid, b"one more\r\n");
        assert_eq!(grid.lines_above.len(), limit);
        assert_rows_above_are_counted(&mut grid);
    }
}
