//! Positions outside the viewport when the scrollback holds wrapped lines.
//!
//! A selection counts display rows, but the scrollback keeps every logical line as one `Row`
//! however many display rows it takes, and the first row below a scrolled viewport can hold
//! several display rows as well.
use super::*;
use hegel::generators::{self, Generator};
use unicode_width::UnicodeWidthChar;

const WIDE: char = '界';

/// A 158-column line, which takes two rows of an 80-column pane.
fn two_row_line() -> String {
    format!("{}END", "w".repeat(155))
}

/// `$ cmd`, forty lines of output with one that wraps, and the prompt after them.
fn command_with_a_wrapped_line() -> (String, Vec<String>) {
    let output: Vec<String> = (0..40)
        .map(|index| match index {
            5 => two_row_line(),
            _ => format!("L{index}"),
        })
        .collect();
    let content = format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\n{}\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
        output.join("\r\n")
    );
    (content, output)
}

/// The columns the flash paints on each viewport row.
fn flashed_columns(grid: &Grid) -> Vec<Option<std::ops::Range<usize>>> {
    let shown = grid.command_output_flash.unwrap();
    (0..grid.height)
        .map(|row| shown.columns_in_row(row, grid.width))
        .collect()
}

#[test]
fn copied_command_output_keeps_wrapped_lines_whole() {
    let (content, output) = command_with_a_wrapped_line();
    let grid = create_grid_with_size_and_raw(24, 80, content.as_bytes());

    let (copied, _, _) = grid.last_completed_command_output().unwrap();
    assert_eq!(copied, output.join("\n"));
}

#[test]
fn copied_command_output_keeps_a_blank_first_line_after_a_full_command_line() {
    // The command fills its row, so the output marker sits past the last column.
    let content = b"\x1b]133;B\x0712345678\x1b]133;C\x07\r\n\r\nfoo\x1b]133;D\x07";
    let grid = create_grid_with_size_and_raw(5, 8, content);
    let (copied, _, _) = grid.last_completed_command_output().unwrap();
    assert_eq!(copied, "\nfoo");
}

#[test]
fn command_output_of_only_wrapped_lines_is_copied_whole() {
    let output: Vec<String> = (0..8)
        .map(|index| format!("{index}:{}", "abcdefghij".repeat(5)))
        .collect();
    let content = format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\n{}\x1b]133;D\x07",
        output.join("\r\n")
    );
    let mut grid = create_grid_with_size_and_raw(5, 20, content.as_bytes());
    for scrolled in [0, 7, 14] {
        let copied = grid.last_completed_command_output().unwrap().0;
        assert_eq!(copied, output.join("\n"), "scrolled {scrolled} rows up");
        grid.move_viewport_up(7);
    }
    // One row down leaves the rest of a wrapped line merged below the viewport.
    grid.move_viewport_down(1);
    let copied = grid.last_completed_command_output().unwrap().0;
    assert_eq!(copied, output.join("\n"), "scrolled back down");
}

#[test]
fn the_flash_covers_the_rows_of_the_copied_output() {
    let (content, _) = command_with_a_wrapped_line();
    let mut grid = create_grid_with_size_and_raw(24, 80, content.as_bytes());
    let (copied, start, end) = grid.last_completed_command_output().unwrap();
    assert_eq!(
        grid.text_in_range(start, end).unwrap().trim_start(),
        copied,
        "the positions name the text"
    );
    grid.set_command_output_flash(start, end);

    // `$ cmd` and 41 rows of output are above the prompt, on the last of the 24 rows.
    let to_the_command = 42 - 23;
    grid.move_viewport_up(to_the_command);
    assert_eq!(viewport_texts(&grid)[..2], ["$ cmd", "L0"]);
    let shown = flashed_columns(&grid);
    assert_eq!(shown[0], Some(5..80), "from the end of the command");
    assert!(shown[1..].iter().all(|row| *row == Some(0..80)));
}

#[test]
fn a_command_selected_across_a_wrapped_line_is_copied_whole() {
    let (content, output) = command_with_a_wrapped_line();
    let mut grid = create_grid_with_size_and_raw(24, 80, content.as_bytes());
    assert!(grid.select_command_in_rows(0..24));
    assert_eq!(
        grid.get_selected_text().unwrap(),
        format!("cmd\n{}", output.join("\n"))
    );
}

#[test]
fn a_command_selected_in_a_pane_that_grew_at_the_top_is_copied_whole() {
    let output: Vec<String> = (0..20).map(|index| format!("o{index}")).collect();
    let content = format!(
        "\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\n{}\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
        output.join("\r\n")
    );
    let copied = |grow: fn(&mut Grid)| {
        let mut grid = create_grid_with_size_and_raw(6, 20, content.as_bytes());
        grid.move_viewport_up(usize::MAX);
        grow(&mut grid);
        assert!(grid.select_command_in_rows(0..6));
        let (_, start, end) = grid.last_completed_command_output().unwrap();
        assert_eq!(
            grid.text_in_range(start, end).unwrap().trim_start(),
            output.join("\n"),
            "the positions of the output"
        );
        grid.get_selected_text().unwrap()
    };
    let expected = format!("cmd\n{}", output.join("\n"));
    assert_eq!(copied(|grid| grid.change_size(10, 20)), expected);
    // An older server left the rows that the pane grew by out of the viewport.
    assert_eq!(copied(|grid| grid.height = 10), expected);
}

#[test]
fn a_triple_click_selects_a_wrapped_line_of_wide_characters_to_its_end() {
    let line = "一二三四五六七八";
    let content = format!("above\r\n{line}\r\nbelow");
    let mut grid = create_grid_with_size_and_raw(5, 8, content.as_bytes());
    for row in [1, 2] {
        let (start, end) = grid
            .canonical_line_around_position(&Position::new(row, 0))
            .unwrap();
        assert_eq!((start, end), (Position::new(1, 0), Position::new(2, 8)));
        assert_eq!(grid.text_in_range(start, end).as_deref(), Some(line));
        for _ in 0..3 {
            grid.start_selection(&Position::new(row, 0));
            grid.end_selection(&Position::new(row, 0));
        }
        assert_eq!(grid.get_selected_text().as_deref(), Some(line), "{row}");
        grid.reset_selection();
    }

    // A drag after the third click adds whole rows.
    for _ in 0..3 {
        grid.start_selection(&Position::new(0, 0));
    }
    grid.update_selection(&Position::new(1, 3));
    assert_eq!(grid.get_selected_text().unwrap(), "above\n一二三四");
}

#[test]
fn a_drag_across_wrapped_scrollback_starts_on_the_row_it_was_started_on() {
    let (content, output) = command_with_a_wrapped_line();
    let mut grid = create_grid_with_size_and_raw(24, 80, content.as_bytes());
    grid.move_viewport_up(17);
    let start = viewport_position_of(&grid, "L1");
    grid.start_selection(&start);
    grid.move_viewport_down(17);
    let end = viewport_position_of(&grid, "L39");
    grid.end_selection(&Position::new(end.line.get() as i32, 3));
    assert_eq!(grid.get_selected_text().unwrap(), output[1..].join("\n"));
}

#[test]
fn a_selection_keeps_its_text_when_a_wrapped_line_follows_it_into_the_scrollback() {
    let mut grid = create_grid_with_size_and_raw(5, 10, b"one\r\ntwo\r\nthree");
    grid.start_selection(&Position::new(1, 0));
    grid.end_selection(&Position::new(1, 3));
    feed_bytes(
        &mut grid,
        format!("\r\n{}\r\n4\r\n5\r\n6\r\n7\r\n8", "x".repeat(25)).as_bytes(),
    );
    assert!(
        grid.selection.end.line.get() < 0,
        "fixture: it scrolled off"
    );
    assert_eq!(grid.get_selected_text().as_deref(), Some("two"));
}

#[test]
fn prompt_jumps_count_the_rows_of_wrapped_lines() {
    // The wide characters leave the last column of every row but the last one empty.
    let wrapped: String = std::iter::repeat_n(WIDE, 40).collect();
    let content: String = (0..6)
        .map(|index| {
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07cmd{index}\x1b]133;C\x07\r\n{wrapped}\x1b]133;D\x07\r\n"
            )
        })
        .collect();
    let mut grid = create_grid_with_size_and_raw(6, 9, content.as_bytes());
    let top = |grid: &Grid| viewport_texts(grid)[0].clone();
    for index in (0..6).rev() {
        assert_eq!(grid.scroll_to_previous_prompt(), Some(0));
        assert_eq!(top(&grid), format!("$ cmd{index}"), "jumping up");
    }
    // Leave the rest of a wrapped line merged below the viewport.
    grid.move_viewport_down(1);
    grid.move_viewport_up(1);
    for index in 1..6 {
        let row = grid.scroll_to_next_prompt().unwrap();
        assert_eq!(
            viewport_texts(&grid)[row],
            format!("$ cmd{index}"),
            "jumping down"
        );
    }
}

/// One display row: the logical line it belongs to and its characters.
type DisplayRow = (usize, Vec<char>);

fn display_rows(lines: &[String], columns: usize) -> Vec<DisplayRow> {
    let mut rows = vec![];
    for (line, text) in lines.iter().enumerate() {
        let mut row = vec![];
        let mut width = 0;
        for character in text.chars() {
            let character_width = character.width().unwrap();
            if width + character_width > columns {
                rows.push((line, std::mem::take(&mut row)));
                width = 0;
            }
            row.push(character);
            width += character_width;
        }
        rows.push((line, row));
    }
    rows
}

/// The text between two display positions, each row from its first selected column.
fn text_between(
    rows: &[DisplayRow],
    start: (usize, usize),
    end: (usize, usize),
    columns: usize,
) -> Option<String> {
    let mut text: Vec<String> = vec![];
    let mut last_line = None;
    for (index, (line, characters)) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        let from = if index == start.0 { start.1 } else { 0 };
        let to = if index == end.0 { end.1 } else { columns };
        if from == to {
            continue;
        }
        if last_line != Some(*line) {
            text.push(String::new());
            last_line = Some(*line);
        }
        let mut column = 0;
        for character in characters {
            if (from..to).contains(&column) {
                text.last_mut().unwrap().push(*character);
            }
            column += character.width().unwrap();
        }
    }
    (!text.is_empty()).then(|| text.join("\n"))
}

#[hegel::test]
fn text_in_a_range_is_what_its_display_rows_show(tc: hegel::TestCase) {
    let columns = tc.draw(generators::integers::<usize>().min_value(2).max_value(9));
    let height = tc.draw(generators::integers::<usize>().min_value(1).max_value(5));
    let lines: Vec<String> = tc.draw(
        generators::vecs(
            generators::vecs(generators::sampled_from(vec!['a', 'b', 'c', WIDE]))
                .max_size(30)
                .map(|characters| characters.into_iter().collect::<String>()),
        )
        .min_size(1)
        .max_size(8),
    );
    let mut grid = create_grid_with_size_and_raw(height, columns, lines.join("\r\n").as_bytes());
    let rows = display_rows(&lines, columns);
    let last_top = rows.len().saturating_sub(height);

    // Scrolling up and part of the way down leaves both kinds of row below the viewport.
    let up = tc.draw(generators::integers::<usize>().max_value(last_top));
    let down = tc.draw(generators::integers::<usize>().max_value(up));
    grid.move_viewport_up(up);
    grid.move_viewport_down(down);
    let top = last_top - up + down;
    let shown = &rows[top..(top + height).min(rows.len())];
    assert_eq!(
        viewport_texts(&grid),
        shown
            .iter()
            .map(|(_, characters)| characters.iter().collect::<String>())
            .collect::<Vec<_>>(),
        "the fixture is scrolled where the test expects it"
    );

    let position = || {
        (
            tc.draw(generators::integers::<usize>().max_value(rows.len() - 1)),
            tc.draw(generators::integers::<usize>().max_value(columns)),
        )
    };
    let (mut start, mut end) = (position(), position());
    if start > end {
        std::mem::swap(&mut start, &mut end);
    }
    let in_grid = |(row, column): (usize, usize)| {
        Position::new(row as i32 - top as i32, u16::try_from(column).unwrap())
    };
    assert_eq!(
        grid.text_in_range(in_grid(start), in_grid(end)),
        text_between(&rows, start, end, columns),
        "{start:?}..{end:?} of {rows:?}"
    );
}
