//! Resizing a pane whose screen has unused rows below the text, as every clear leaves it.
//!
//! Most of these resize with `force_change_size`, as a pane does.
use super::*;

/// What `clear` and Ctrl-L print. The first keeps the scrollback.
const CLEARS: [&str; 3] = ["\x1b[H\x1b[2J", "\x1b[H\x1b[2J\x1b[3J", "\x1b[H\x1b[J"];
const HISTORY_LINES: usize = 30;

/// Lines that leave the text of the screen wrapped or not at 40 columns.
fn session(clear: &str, output: &str) -> String {
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    format!("{history}{clear}$ ls\r\n{output}\r\n$ ")
}

/// The rows of the viewport down to the cursor, and what is below them.
fn screen(grid: &Grid) -> (Vec<String>, Vec<String>) {
    let mut rows = viewport_texts(grid);
    let below = rows.split_off((grid.cursor.y + 1).min(rows.len()));
    (rows, below)
}

fn assert_nothing_below_the_prompt(grid: &Grid, context: &str) {
    let below = screen(grid).1;
    assert!(below.iter().all(String::is_empty), "{context}: {below:?}");
}

#[test]
fn a_shorter_pane_loses_the_unused_rows_below_the_prompt_first() {
    for clear in CLEARS {
        let content = session(clear, "file1 file2");
        let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
        let history = scrollback_texts(&grid);
        for rows in [9, 5, 3] {
            grid.force_change_size(rows, 40);
            let context = format!("{clear:?} at {rows} rows");
            assert_eq!(
                screen(&grid).0,
                ["$ ls", "file1 file2", "$"],
                "{context}: the text stays on screen"
            );
            assert_eq!((grid.cursor.y, grid.cursor.x), (2, 2), "{context}");
            assert_eq!(viewport_texts(&grid).len(), rows, "{context}");
            assert_nothing_below_the_prompt(&grid, &context);
            assert_eq!(scrollback_texts(&grid), history, "{context}: scrollback");
        }
    }
}

#[test]
fn only_the_text_that_does_not_fit_scrolls_off_a_shorter_pane() {
    let content = format!(
        "\x1b[H\x1b[2J\x1b[3J{}$ ",
        (0..6).map(|n| format!("line{n}\r\n")).collect::<String>()
    );
    let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
    grid.force_change_size(4, 40);
    assert_eq!(scrollback_texts(&grid), ["line0", "line1", "line2"]);
    assert_eq!(viewport_texts(&grid), ["line3", "line4", "line5", "$"]);
    assert_eq!((grid.cursor.y, grid.cursor.x), (3, 2));
}

#[test]
fn collapsing_and_expanding_a_cleared_pane_restores_its_screen() {
    // The second output wraps where a forced resize makes the pane one column wider in between.
    for output in ["file1 file2".to_owned(), "x".repeat(41), "x".repeat(200)] {
        for clear in CLEARS {
            let content = session(clear, &output);
            let mut grid = create_grid_with_size_and_raw(20, 40, content.as_bytes());
            let shown = screen(&grid).0;
            let cursor = (grid.cursor.y, grid.cursor.x);
            for (rows, columns) in [(1, 40), (9, 40), (2, 40), (1, 23), (20, 40), (7, 90)] {
                let context = format!("{clear:?}, {} columns, by {rows}x{columns}", output.len());
                grid.force_change_size(rows, columns);
                assert_nothing_below_the_prompt(&grid, &context);
                grid.force_change_size(20, 40);
                assert_eq!(screen(&grid).0, shown, "{context}");
                assert_nothing_below_the_prompt(&grid, &context);
                assert_eq!((grid.cursor.y, grid.cursor.x), cursor, "{context}");
            }
        }
    }
}

/// bash and zsh redraw their prompt in the cursor's row after every resize.
#[test]
fn a_shell_that_redraws_its_prompt_shows_one_prompt_after_a_resize() {
    for clear in CLEARS {
        let content = session(clear, "one\r\ntwo");
        let mut grid = create_grid_with_size_and_raw(20, 80, content.as_bytes());
        for rows in [9, 20, 1, 20, 2, 30, 20] {
            grid.force_change_size(rows, 80);
            feed_bytes(&mut grid, b"\r\x1b[K\r$ ");
        }
        assert_eq!(screen(&grid).0, ["$ ls", "one", "two", "$"], "{clear:?}");
        assert_nothing_below_the_prompt(&grid, "after the resizes");
    }
}

/// What a shell sends after every resize to print its prompt again, and how many rows the prompt
/// has. These are the bytes of zsh 5.9 and bash 5.2.
const REDRAWS: [(&str, &str, usize); 4] = [
    ("zeus% ", "\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[Jzeus% ", 1),
    (
        "dir\r\n$ ",
        "\r\r\x1b[A\x1b[0m\x1b[27m\x1b[24m\x1b[Jdir\r\n$ ",
        2,
    ),
    ("$ ", "\r\x1b[K\r$ ", 1),
    ("dir\r\n$ ", "\r\x1b[K\r$ ", 2),
];

/// What zsh prints before every prompt, in a pane 40 columns wide.
fn before_prompt() -> String {
    let blank = " ".repeat(39);
    format!("\x1b[1m\x1b[7m%\x1b[27m\x1b[1m\x1b[0m{blank}\r \r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J")
}

#[test]
fn a_pane_that_collapses_to_its_prompt_gets_its_output_back() {
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    for (prompt, redraw, prompt_rows) in REDRAWS {
        let content = format!("{history}{}{prompt}", before_prompt());
        let mut grid = create_grid_with_size_and_raw(12, 40, content.as_bytes());
        let shown = viewport_texts(&grid);
        let cursor = (grid.cursor.y, grid.cursor.x);
        for (rows, columns) in [(prompt_rows, 40), (prompt_rows + 1, 40), (prompt_rows, 30)] {
            for round in 0..3 {
                let context = format!("{redraw:?} by {rows}x{columns}, round {round}");
                for size in [(rows, columns), (12, 40)] {
                    grid.force_change_size(size.0, size.1);
                    feed_bytes(&mut grid, redraw.as_bytes());
                }
                assert_eq!(viewport_texts(&grid), shown, "{context}");
                assert_eq!((grid.cursor.y, grid.cursor.x), cursor, "{context}");
            }
        }
    }
}

#[test]
fn a_cleared_pane_does_not_show_its_history_after_a_collapse() {
    for clear in CLEARS {
        for (prompt, redraw, prompt_rows) in REDRAWS {
            let start = before_prompt();
            let content = session(&format!("$ clear\r\r\n{clear}{start}"), "one\r\ntwo");
            let content = content.trim_end_matches("$ ").to_owned() + &start + prompt;
            let mut grid = create_grid_with_size_and_raw(20, 40, content.as_bytes());
            let shown = screen(&grid).0;
            assert_eq!(shown.len(), 3 + prompt_rows);
            for rows in [9, 20, prompt_rows, 20, prompt_rows + 1, 30, 20] {
                grid.force_change_size(rows, 40);
                feed_bytes(&mut grid, redraw.as_bytes());
            }
            assert_eq!(screen(&grid).0, shown, "{clear:?} and {redraw:?}");
            assert_nothing_below_the_prompt(&grid, "after the resizes");
        }
        // In a pane that is as high as its prompt already.
        let mut grid = create_grid_with_size_and_raw(1, 40, session(clear, "one").as_bytes());
        for (prompt, redraw, _) in [REDRAWS[0], REDRAWS[2]] {
            feed_bytes(&mut grid, format!("clear\r\r\n{clear}{prompt}").as_bytes());
            grid.force_change_size(20, 40);
            feed_bytes(&mut grid, redraw.as_bytes());
            assert_eq!(
                screen(&grid).0,
                [prompt.trim_end()],
                "{clear:?} and {redraw:?}"
            );
            assert_nothing_below_the_prompt(&grid, "expanded");
            grid.force_change_size(1, 40);
        }
    }
}

#[test]
fn a_collapsed_pane_gets_its_output_back_after_a_menu_below_the_prompt_was_erased() {
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    let mut grid = create_grid_with_size_and_raw(12, 40, format!("{history}$ ").as_bytes());
    grid.force_change_size(3, 40);
    // zsh lists completions and erases them again.
    feed_bytes(
        &mut grid,
        b"ls aa\r\r\n\x1b[Jaa1  aa2\x1b[A\x1b[0m\x1b[27m\x1b[24m\r\x1b[2Cls aa\x1b[K",
    );
    feed_bytes(
        &mut grid,
        b"\r\r\n\x1b[J\x1b[A\x1b[7C\x08\x08\x08\x08\x08     \x08\x08\x08\x08\x08",
    );
    assert_eq!(viewport_texts(&grid), ["old29", "$", ""]);
    grid.force_change_size(12, 40);
    assert_eq!(viewport_texts(&grid)[8..], ["old28", "old29", "$", ""]);
    assert_eq!((grid.cursor.y, grid.cursor.x), (10, 2));
}

#[test]
fn a_program_that_redraws_from_the_top_left_does_not_hide_the_output_above() {
    // Programs that draw below the text address the row where that begins. In a collapsed pane it
    // is the top row.
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    let mut grid = create_grid_with_size_and_raw(12, 40, history.as_bytes());
    grid.force_change_size(1, 40);
    feed_bytes(&mut grid, b"\x1b[1;1H\x1b[J> ask");
    grid.force_change_size(12, 40);
    assert_eq!(viewport_texts(&grid)[10..], ["old29", "> ask"]);
}

#[test]
fn output_that_scrolled_a_collapsed_pane_comes_back_when_it_expands() {
    let content = session(CLEARS[0], "file1 file2");
    let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
    grid.force_change_size(2, 40);
    feed_bytes(&mut grid, b"seq\r\n1\r\n2\r\n$ ");
    grid.force_change_size(10, 40);
    assert_eq!(
        screen(&grid).0,
        ["$ ls", "file1 file2", "$ seq", "1", "2", "$"]
    );
    assert_nothing_below_the_prompt(&grid, "expanded");
    assert_eq!(viewport_texts(&grid).len(), 10);
    // The lines of the scrollback are still there to scroll to.
    grid.scroll_up_one_line();
    assert_ne!(viewport_texts(&grid)[0], "$ ls");
}

#[test]
fn a_taller_pane_pulls_back_the_scrollback_unless_the_screen_was_cleared() {
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    let mut grid = create_grid_with_size_and_raw(5, 40, format!("{history}$ ").as_bytes());
    grid.force_change_size(8, 40);
    assert_eq!(
        viewport_texts(&grid),
        ["old23", "old24", "old25", "old26", "old27", "old28", "old29", "$"]
    );
    assert_eq!((grid.cursor.y, grid.cursor.x), (7, 2));

    // A cleared screen that is full grows below its last row.
    let mut grid = create_grid_with_size_and_raw(3, 40, session(CLEARS[0], "a").as_bytes());
    grid.force_change_size(5, 40);
    assert_eq!(viewport_texts(&grid), ["$ ls", "a", "$", "", ""]);
    assert_eq!((grid.cursor.y, grid.cursor.x), (2, 2));
}

#[test]
fn resizing_to_the_same_size_does_not_move_the_screen() {
    // Rows below the prompt that a list of completions used, in a pane full of history.
    let history: String = (0..HISTORY_LINES).map(|n| format!("old{n}\r\n")).collect();
    let content = format!(
        "{history}{}\r\n$ \r\na\r\nb\x1b[2A\r$ \x1b[J",
        "x".repeat(41)
    );
    let mut grid = create_grid_with_size_and_raw(8, 40, content.as_bytes());
    let before = (viewport_texts(&grid), scrollback_texts(&grid));
    let cursor = (grid.cursor.y, grid.cursor.x);
    for round in 0..5 {
        grid.force_change_size(8, 40);
        feed_bytes(&mut grid, b"\x1b[?1049hfull screen\x1b[?1049l");
        let after = (viewport_texts(&grid), scrollback_texts(&grid));
        assert_eq!(after, before, "round {round}");
        assert_eq!((grid.cursor.y, grid.cursor.x), cursor, "round {round}");
    }
}

#[test]
fn resizing_to_the_same_size_does_not_move_the_rest_of_a_wrapped_line() {
    // The top row is the end of a line of 50 characters, and a menu below the prompt was erased.
    let line = "0123456789".repeat(5);
    let menu = "\r\n1\r\n2\r\n3\r\n4\r\n5\x1b[4A\r\x1b[J\x1b[A\x1b[4C";
    let content = format!("{line}\r\nx\r\n$ ls{menu}");
    let mut grid = create_grid_with_size_and_raw(8, 20, content.as_bytes());
    let before = (viewport_texts(&grid), scrollback_texts(&grid));
    assert_eq!(before.0[..3], ["0123456789", "x", "$ ls"]);
    let cursor = (grid.cursor.y, grid.cursor.x);
    for round in 0..3 {
        grid.force_change_size(8, 20);
        feed_bytes(&mut grid, b"\x1b[?1049hvi\x1b[?1049l");
        let after = (viewport_texts(&grid), scrollback_texts(&grid));
        assert_eq!(after, before, "round {round}");
        assert_eq!((grid.cursor.y, grid.cursor.x), cursor, "round {round}");
    }
}

#[test]
fn a_shorter_pane_keeps_rows_that_show_something() {
    for (what, below) in [
        ("a background", "\x1b[8;1H\x1b[44m\x1b[K\x1b[0m"),
        ("underlined blanks", "\x1b[8;1H\x1b[4m   \x1b[0m"),
        ("text", "\x1b[8;1Hstatus"),
        ("a command marker", "\x1b[8;1H\x1b]133;D\x07"),
    ] {
        let content = format!("\x1b[H\x1b[2J\x1b[3Ja\r\nb\r\nc\r\nd{below}\x1b[4;2H");
        let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
        // Two unused rows below it can go. The third row has to come from the top.
        grid.change_size(7, 40);
        assert_eq!(scrollback_texts(&grid), ["a"], "{what}");
        assert_eq!(viewport_texts(&grid)[..3], ["b", "c", "d"], "{what}");
        assert_eq!((grid.cursor.y, grid.cursor.x), (2, 1), "{what}");
    }
}

#[test]
fn a_shorter_pane_keeps_the_rows_under_an_image() {
    let (mut grid, _store) = new_kitty_grid(10, 40);
    let mut parser = vte::Parser::new();
    let mut interceptor = KittyApcInterceptor::new();
    let mut feed = |grid: &mut Grid, bytes: &[u8]| {
        feed_kitty_bytes(grid, &mut parser, &mut interceptor, bytes);
    };
    feed(&mut grid, b"\x1b[H\x1b[2J\x1b[3Ja\r\nb\r\nc");
    // Three rows high without moving the cursor: it covers rows 2 to 4, two of them blank.
    feed(
        &mut grid,
        &kitty_apc("a=T,f=24,s=20,v=60,i=1,C=1", &rgb_raster(20, 60)),
    );
    let image_row = kitty_image_absolute_cell_row(&mut grid);
    grid.force_change_size(5, 40);
    assert_eq!(scrollback_texts(&grid), Vec::<String>::new());
    assert_eq!(kitty_image_absolute_cell_row(&mut grid), image_row);

    grid.force_change_size(4, 40);
    assert_eq!(scrollback_texts(&grid), ["a"]);
    assert_eq!(viewport_texts(&grid), ["b", "c", "", ""]);
    assert_eq!(kitty_image_absolute_cell_row(&mut grid), image_row);
}

#[test]
fn a_saved_cursor_on_a_removed_row_moves_to_the_last_row() {
    // Something saved the cursor at the bottom of the screen before it was cleared.
    let content = "\x1b[10;5H\x1b7\x1b[H\x1b[2J\x1b[3J$ ls\r\nfile\r\n$ ";
    let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
    grid.force_change_size(5, 40);
    assert_eq!(screen(&grid).0, ["$ ls", "file", "$"]);
    let saved = grid.saved_cursor_position.as_ref().unwrap();
    assert_eq!((saved.y, saved.x), (4, 4));
    feed_bytes(&mut grid, b"\x1b8!");
    assert_eq!(viewport_texts(&grid), ["$ ls", "file", "$", "", "    !"]);
}

#[test]
fn resizing_a_pane_that_is_scrolled_back_drops_no_rows() {
    // The viewport ends with blank output here, not with the end of the screen.
    let blank: String = "\r\n".repeat(8);
    let lines: String = (0..4).map(|n| format!("line{n}\r\n")).collect();
    let content = format!("{lines}{blank}{lines}$ ");
    let mut grid = create_grid_with_size_and_raw(8, 40, content.as_bytes());
    feed_bytes(&mut grid, b"\x1b[1;1H");
    grid.move_viewport_up(8);
    let rows = |grid: &Grid| grid.dump_screen(true).lines().count();
    let before = rows(&grid);
    grid.change_size(4, 40);
    assert_eq!(rows(&grid), before);
}

#[test]
fn a_cleared_pane_that_is_resized_while_scrolled_back_keeps_its_screen() {
    for clear in CLEARS.into_iter().filter(|clear| !clear.contains("3J")) {
        for (_, redraw, _) in REDRAWS.into_iter().filter(|(_, _, rows)| *rows == 1) {
            let prompt = redraw.rsplit(['J', '\r']).next().unwrap_or_default();
            let content = session(clear, "one\r\ntwo");
            let content = content.trim_end_matches("$ ").to_owned() + prompt;
            let mut grid = create_grid_with_size_and_raw(24, 40, content.as_bytes());
            let shown = screen(&grid).0;
            // The text does not fit in three rows.
            for (rows, keeps_top) in [(12, true), (24, true), (3, false), (24, false)] {
                let context = format!("{clear:?} and {redraw:?} at {rows} rows");
                grid.move_viewport_up(5);
                let top = viewport_texts(&grid)[0].clone();
                grid.force_change_size(rows, 40);
                assert_eq!(viewport_texts(&grid).len(), rows, "{context}");
                assert!(grid.is_scrolled(), "{context}");
                if keeps_top {
                    assert_eq!(viewport_texts(&grid)[0], top, "{context}: scrolled back");
                }
                grid.reset_viewport();
                assert!(!grid.is_scrolled(), "{context}");
                feed_bytes(&mut grid, redraw.as_bytes());
                let kept = shown.len().min(rows);
                assert_eq!(screen(&grid).0, shown[shown.len() - kept..], "{context}");
                assert_nothing_below_the_prompt(&grid, &context);
            }
        }
    }
}

#[test]
fn a_respawned_command_keeps_its_own_screen_when_the_pane_collapses() {
    let content = session("", "file");
    let mut grid = create_grid_with_size_and_raw(10, 40, content.as_bytes());
    grid.reset_terminal_state_preserving_scrollback();
    feed_bytes(&mut grid, b"one\r\ntwo\r\n$ ");
    for rows in [4, 1, 10] {
        grid.force_change_size(rows, 40);
    }
    assert_eq!(screen(&grid).0, ["one", "two", "$"]);
    assert_nothing_below_the_prompt(&grid, "expanded");
}

#[test]
fn typing_after_a_resize_follows_unfinished_wide_text() {
    for (from, to, input, expected) in [
        (5, 10, "界界界", &["界界界X"][..]),
        (10, 5, "界界界界界", &["界界", "界界", "界X"]),
        (5, 20, "界界界ab", &["界界界abX"]),
    ] {
        let mut grid = create_grid_with_size_and_raw(6, from, input.as_bytes());
        grid.change_size(6, to);
        feed_bytes(&mut grid, b"X");
        assert_eq!(screen(&grid).0, expected, "{from} to {to}");
    }
}

#[test]
fn a_saved_cursor_follows_wide_text_across_a_resize() {
    let mut grid = create_grid_with_size_and_raw(6, 5, "界界界\x1b7\r".as_bytes());
    grid.change_size(6, 10);
    assert_eq!(grid.cursor.x, 4);
    feed_bytes(&mut grid, b"\x1b8X");
    assert_eq!(screen(&grid).0, ["界界界X"]);
}

#[test]
fn a_cursor_before_a_wide_character_follows_it_to_the_next_row() {
    let mut grid = create_grid_with_size_and_raw(6, 10, "界界界ab\x1b[5G".as_bytes());
    grid.change_size(6, 5);
    assert_eq!((grid.cursor.y, grid.cursor.x), (1, 0));
    feed_bytes(&mut grid, b"X");
    assert_eq!(viewport_texts(&grid)[..2], ["界界", "X ab"]);
}

#[test]
fn a_saved_cursor_in_blank_space_keeps_its_row_after_an_early_wrap() {
    let mut grid = create_grid_with_size_and_raw(6, 12, "界界界\x1b[11G\x1b7\r\nnext".as_bytes());
    grid.change_size(6, 5);
    feed_bytes(&mut grid, b"\x1b8X");
    assert_eq!(viewport_texts(&grid), ["界界", "界", " X", "next"]);
}

#[test]
fn a_pending_wrap_and_a_row_start_stay_on_opposite_sides_of_a_full_row() {
    let mut grid = create_grid_with_size_and_raw(6, 5, "界界\x1b7界\r".as_bytes());
    grid.change_size(6, 4);
    assert_eq!((grid.cursor.y, grid.cursor.x), (1, 0));
    feed_bytes(&mut grid, b"\x1b8");
    assert_eq!((grid.cursor.y, grid.cursor.x), (0, 4));
}

#[test]
fn a_wide_line_that_begins_in_scrollback_keeps_the_cursor_after_its_text() {
    let mut grid = create_grid_with_size_and_raw(2, 5, "界界界界界".as_bytes());
    assert_eq!(scrollback_texts(&grid), ["界界"]);
    grid.change_size(2, 12);
    feed_bytes(&mut grid, b"X");
    assert_eq!(screen(&grid).0, ["界界界界界X"]);
}

#[test]
fn both_cursors_follow_wide_text_through_a_one_column_pane() {
    let mut grid = create_grid_with_size_and_raw(6, 8, "界\x1b7界".as_bytes());
    grid.change_size(6, 1);
    let saved = grid.saved_cursor_position.as_ref().unwrap();
    assert_eq!((saved.y, saved.x), (1, 1));
    assert_eq!((grid.cursor.y, grid.cursor.x), (2, 1));
    grid.change_size(6, 8);
    assert_eq!(grid.cursor.x, 4);
    feed_bytes(&mut grid, b"\x1b8X");
    assert_eq!(screen(&grid).0, ["界X"]);
}

#[test]
fn widening_on_the_alternate_screen_keeps_both_cursors_after_wide_text() {
    for (columns, text, end) in [(1, "界", 2), (8, "界界", 4)] {
        for restore in [false, true] {
            let mut grid = create_grid_with_size_and_raw(6, columns, text.as_bytes());
            if restore {
                feed_bytes(&mut grid, b"\x1b7\r");
            }
            grid.change_size(6, 1);
            feed_bytes(&mut grid, b"\x1b[?1049h");
            grid.change_size(6, 8);
            feed_bytes(&mut grid, b"\x1b[?1049l");
            if restore {
                feed_bytes(&mut grid, b"\x1b8");
            }
            assert_eq!((grid.cursor.x, grid.cursor.y), (end, 0));
            feed_bytes(&mut grid, b"X");
            assert_eq!(screen(&grid).0, [format!("{text}X")]);
        }
    }
}

/// Everything the grid holds, from the oldest line on, and the part before the cursor.
fn text_and_text_before_cursor(grid: &Grid) -> (String, String) {
    let cells = |rows: &mut dyn Iterator<Item = &Row>| -> String {
        rows.flat_map(|row| row.columns.iter().map(|cell| cell.character))
            .filter(|character| *character != ' ')
            .collect()
    };
    let rows = || grid.lines_above.iter().chain(&grid.viewport);
    let above = grid.lines_above.len() + grid.cursor.y;
    let mut before = cells(&mut rows().take(above));
    if let Some(row) = grid.viewport.get(grid.cursor.y) {
        let end = row
            .absolute_character_index(grid.cursor.x)
            .min(row.columns.len());
        before.extend(
            row.columns
                .range(..end)
                .map(|cell| cell.character)
                .filter(|character| *character != ' '),
        );
    }
    (cells(&mut rows().chain(&grid.lines_below)), before)
}

#[hegel::test]
fn no_resize_loses_text_or_moves_the_cursor_before_it(tc: hegel::TestCase) {
    use hegel::generators as gs;
    let mut grid = create_grid_with_size_and_raw(6, 12, b"");
    let mut cursor_follows_text = true;
    for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(12)) {
        let output = tc.draw(gs::sampled_from(vec![
            "ab\r\n",
            "\r\n",
            "\r\n\r\n\r\n",
            "abcdefghijklmnopqrstuvwxyzabcdefghijklm\r\n",
            "界界界界界",
            "界界界ab",
            "$ ",
            "\x1b[H\x1b[2J",
            "\x1b[H\x1b[J",
            "\x1b[3J",
            "\x1b[2A",
            "\x1b[J",
            "\x1b[H",
            "\x1b7",
            "\x1b8x",
            "\x1b[5;3H",
        ]));
        feed_bytes(&mut grid, output.as_bytes());
        let rows = tc.draw(gs::integers::<usize>().min_value(1).max_value(9));
        let columns = tc.draw(gs::sampled_from(vec![12, 12, 5, 20]));
        let expected = text_and_text_before_cursor(&grid);
        let before = format!("{grid:?}");
        grid.force_change_size(rows, columns);
        let context = format!("{output:?} then {rows}x{columns}\n{before}\n{grid:?}");
        let (text, before_cursor) = text_and_text_before_cursor(&grid);
        assert_eq!(text, expected.0, "{context}");
        // Text after the cursor that no longer fits can push the cursor's own row off the screen.
        cursor_follows_text &= expected.0 == expected.1;
        if cursor_follows_text {
            assert_eq!(before_cursor, expected.1, "{context}");
        }
        assert!(
            grid.cursor.y < rows && grid.cursor.x <= columns,
            "{context}"
        );
        assert!(grid.viewport.len() <= rows, "{context}");
        assert!(
            grid.lines_above.is_empty() || grid.viewport.len() == rows,
            "{context}"
        );
        if let Some(saved) = &grid.saved_cursor_position {
            assert!(saved.y < rows && saved.x <= columns, "{context}");
        }
    }
}

#[hegel::test]
fn a_pane_that_is_scrolled_back_resizes_like_one_that_is_not(tc: hegel::TestCase) {
    use hegel::generators as gs;
    let mut scrolled = create_grid_with_size_and_raw(6, 12, b"");
    let mut expected = create_grid_with_size_and_raw(6, 12, b"");
    let shown = |grid: &Grid| (viewport_texts(grid), scrollback_texts(grid));
    // The characters below the viewport, and those from its last row on.
    let below = |grid: &Grid| {
        let characters = |row: &Row| row.columns.iter().filter(|c| c.character != ' ').count();
        let below: usize = grid.lines_below.iter().map(characters).sum();
        (below, below + grid.viewport.back().map_or(0, characters))
    };
    for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(12)) {
        let output = tc.draw(gs::sampled_from(vec![
            "ab\r\n",
            "\r\n\r\n\r\n",
            "abcdefghijklmnopqrstuvwxyzabcdefghijklm\r\n",
            "abcdefghijklmnopqrstuvwxyz",
            "\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\r\n",
            "$ ",
            "\x1b[H\x1b[2J",
            "\x1b[H\x1b[J",
            "\x1b[J",
            "\x1b[Hx\x1b[J",
        ]));
        for grid in [&mut scrolled, &mut expected] {
            feed_bytes(grid, output.as_bytes());
        }
        scrolled.move_viewport_up(tc.draw(gs::integers::<usize>().max_value(30)));
        let is_scrolled = !scrolled.lines_below.is_empty();
        let rows = tc.draw(gs::integers::<usize>().min_value(1).max_value(9));
        let columns = tc.draw(gs::sampled_from(vec![12, 12, 5, 20]));
        let context = format!("{output:?}, {rows}x{columns}\n{expected:?}\n{scrolled:?}");
        let same_height = rows == scrolled.height;
        let place = below(&scrolled);
        scrolled.force_change_size(rows, columns);
        expected.force_change_size(rows, columns);
        let context = format!("{context}\n{scrolled:?}");
        if same_height && is_scrolled {
            // The place that the viewport ended at is in its last row, or above it if the text
            // does not reach further up.
            let (below, from_last_row) = below(&scrolled);
            let at_top = scrolled.lines_above.is_empty();
            assert!(below <= place.0, "{context}");
            assert!(place.0 <= from_last_row || at_top, "{context}");
        }
        assert!(
            scrolled.is_scrolled() || scrolled.lines_below.is_empty(),
            "{context}"
        );
        scrolled.reset_viewport();
        assert_eq!(shown(&scrolled), shown(&expected), "{context}");
        assert_eq!(
            (scrolled.cursor.y, scrolled.cursor.x),
            (expected.cursor.y, expected.cursor.x),
            "{context}"
        );
    }
}

/// A program that marks the end of incomplete output, or draws a bar as wide as the pane, wraps
/// to the next row and erases it. That row is empty, but the next output belongs there.
#[test]
fn output_after_a_resize_does_not_overwrite_a_line_that_fills_the_width() {
    let full = "0123456789".repeat(6);
    let history: String = (0..20).map(|n| format!("old{n}\r\n")).collect();
    for erase in ["\x08\x1b[K", "\r\x1b[2K", "\x08\x1b[J", "\x1b[1K\r"] {
        let content = format!("{history}{full} {erase}");
        for sizes in [
            &[(6, 60), (12, 60)][..],
            &[(6, 60)],
            &[(16, 60)],
            &[(12, 60)],
            &[(12, 30)],
            &[(12, 20), (8, 60)],
        ] {
            let mut grid = create_grid_with_size_and_raw(12, 60, content.as_bytes());
            for &(rows, columns) in sizes {
                grid.force_change_size(rows, columns);
            }
            feed_bytes(&mut grid, b"NEXT\r\n");
            let text = grid.dump_screen(true);
            assert!(text.contains(&full), "{erase:?} {sizes:?}: {text}");
            assert!(text.contains("NEXT"), "{erase:?} {sizes:?}: {text}");
        }
    }
}

#[test]
fn a_line_can_be_inserted_after_a_resize_moved_the_cursor_off_its_text() {
    for columns in [10, 20, 40] {
        let content = format!("$ x\r\n{}\x1b[2K", "y".repeat(70));
        let mut grid = create_grid_with_size_and_raw(24, 80, content.as_bytes());
        grid.force_change_size(24, columns);
        feed_bytes(&mut grid, b"\x1b[Lnext");
        assert!(grid.cursor.y < 24);
        let text = grid.dump_screen(true);
        assert!(
            text.contains("$ x") && text.contains("next"),
            "{columns}: {text}"
        );
    }
}
