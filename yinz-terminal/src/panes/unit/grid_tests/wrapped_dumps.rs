//! `dump-screen`, the scrollback editor and `agent read` write a wrapped line as the one line the
//! program printed. A space in the last column belongs to that line; padding after it does not.
use super::*;

const HEIGHT: usize = 4;
const WIDTH: usize = 10;

/// Wraps after "w1234 678 " and after "bcd fghij ": both rows end with a space.
const LINE: &str = "w1234 678 bcd fghij klm";

fn without_styles(text: &str) -> String {
    regex::Regex::new(r"\x1b\[[0-9;:]*m")
        .unwrap()
        .replace_all(text, "")
        .into_owned()
}

/// Both kinds of dump, the styled one without its styles.
fn dumps(grid: &Grid, full: bool) -> [String; 2] {
    [
        grid.dump_screen(full),
        without_styles(&grid.dump_screen_with_ansi(full)),
    ]
}

#[test]
fn a_dump_keeps_the_space_that_a_line_wraps_at() {
    let grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, LINE.as_bytes());
    assert!(!grid.viewport[1].is_canonical, "fixture: the line wraps");
    for full in [false, true] {
        assert_eq!(dumps(&grid, full), [LINE, LINE], "full: {full}");
    }
}

#[test]
fn a_dump_reads_the_same_wherever_the_viewport_is() {
    let content = format!("first\r\n{LINE}\r\nsecond\r\n{LINE}\r\nlast");
    let expected = content.replace("\r\n", "\n");
    let mut grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, content.as_bytes());
    for scrolled in 0..=5 {
        assert_eq!(
            dumps(&grid, true),
            [expected.as_str(), expected.as_str()],
            "scrolled {scrolled} rows up"
        );
        grid.move_viewport_up(1);
    }
}

#[test]
fn a_dump_keeps_the_space_where_an_endless_line_was_split() {
    /// The scrollback keeps an endless line in parts of at most this many cells.
    const MAX_LINE: usize = 32 * 1024;
    let split = MAX_LINE / WIDTH * WIDTH;
    let mut line = "x".repeat(MAX_LINE + 5 * WIDTH);
    line.replace_range(split - 1..split, " ");
    let grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, line.as_bytes());
    assert_eq!(grid.lines_above.len(), 2, "fixture: the line is split");
    for dump in dumps(&grid, true) {
        assert_eq!(dump.len(), line.len());
        assert_eq!(dump.find(' '), Some(split - 1));
    }
    // `yinz subscribe` and plugins get the scrollback line by line.
    let above = grid
        .pane_contents_with_ansi(true, None)
        .lines_above_viewport;
    assert_eq!(above.len(), 1);
    let above = without_styles(&above[0]);
    assert_eq!(above.len(), grid.scrollback_buffer_lines * WIDTH);
    assert_eq!(above.find(' '), Some(split - 1));
}

/// Erasing to the end of a row fills it with blanks that nobody printed.
#[test]
fn a_dump_leaves_out_the_padding_after_a_line() {
    let content = format!("ab\x1b[K\r\n{LINE}\x1b[K\r\nend\x1b[K");
    let grid = create_grid_with_size_and_raw(HEIGHT + 1, WIDTH, content.as_bytes());
    let expected = format!("ab\n{LINE}\nend");
    assert_eq!(dumps(&grid, true), [expected.as_str(), expected.as_str()]);
}

/// A wide character that does not fit leaves the last column empty. That is no space either.
#[test]
fn a_dump_adds_no_space_where_a_wide_character_wrapped() {
    let line = "123456789界 end";
    let grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, line.as_bytes());
    assert!(!grid.viewport[1].is_canonical, "fixture: the line wraps");
    assert_eq!(dumps(&grid, true), [line, line]);
}

/// A blank with a background is drawn, so a styled dump has it also at the end of a line.
#[test]
fn a_styled_dump_keeps_the_styles_of_the_spaces_at_a_wrap() {
    let content = "123456789\x1b[44m \x1b[0mab \x1b[44m  \x1b[0m\x1b[K";
    let grid = create_grid_with_size_and_raw(HEIGHT, WIDTH, content.as_bytes());
    assert_eq!(dumps(&grid, true), ["123456789 ab", "123456789 ab   "]);

    let dump = grid.dump_screen_with_ansi(true);
    let printed = create_grid_with_size_and_raw(1, 2 * WIDTH, dump.as_bytes());
    let blue: Vec<usize> = printed.viewport[0]
        .columns
        .iter()
        .enumerate()
        .filter(|(_, cell)| {
            cell.styles
                .background
                .is_some_and(|color| color != AnsiCode::Reset)
        })
        .map(|(column, _)| column)
        .collect();
    assert_eq!(blue, [9, 13, 14]);
}
