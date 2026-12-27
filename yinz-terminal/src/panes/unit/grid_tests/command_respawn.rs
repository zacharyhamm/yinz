//! `reset_terminal_state_preserving_scrollback`: the reset a command-pane respawn uses when the
//! next command should append to the pane's transcript rather than erase it.

use super::*;

fn assert_clean_viewport(grid: &Grid) {
    // Check before scrolling or searching so a short viewport fails instead of hanging search.
    assert_eq!(grid.viewport.len(), grid.height);
    assert!(grid
        .viewport
        .iter()
        .all(|row| row.is_empty() && row.is_canonical));
    assert_eq!((grid.cursor.x, grid.cursor.y), (0, 0));
}

#[test]
fn terminal_reset_discards_the_previous_commands_modes_and_repeat_character() {
    for preserve in [true, false] {
        let mut grid = create_grid_with_content("X\x1b[4h\x1b[?2004h\x1b[?2031h\x1b[3g");
        if preserve {
            grid.reset_terminal_state_preserving_scrollback();
        } else {
            feed_bytes(&mut grid, b"\x1bc");
        }
        assert!(!grid.bracketed_paste_mode());
        assert!(!grid.color_palette_notification_enabled);
        feed_bytes(&mut grid, b"\x1b[b");
        assert_eq!(grid.cursor.x, 0);
        feed_bytes(&mut grid, b"abc\rX\tY");
        assert_eq!(viewport_texts(&grid)[0], "Xbc     Y");
    }
}

#[test]
fn a_preserving_reset_scrolls_the_screen_into_history() {
    let mut grid = create_grid_with_content("step one says hello\r\nand a second line");
    grid.reset_terminal_state_preserving_scrollback();
    assert_clean_viewport(&grid);
    assert_eq!(
        scrollback_texts(&grid),
        vec!["step one says hello", "and a second line"],
        "what was on screen is history now, with the trailing blank rows trimmed"
    );
    assert!(
        viewport_texts(&grid).iter().all(|line| line.is_empty()),
        "the screen itself starts clean, got: {:?}",
        viewport_texts(&grid)
    );
}

#[test]
fn preserved_history_can_be_scrolled_and_searched_after_repeated_resets() {
    let mut grid = grid_with_thirty_lines();
    let mut expected: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    for output in ["", "partial output", ""] {
        feed_bytes(&mut grid, output.as_bytes());
        if !output.is_empty() {
            expected.push(output.to_owned());
        }
        grid.reset_terminal_state_preserving_scrollback();
        assert_clean_viewport(&grid);
        assert_eq!(scrollback_texts(&grid), expected);
        let blank_viewport = viewport_texts(&grid);
        let scrollback_count = grid.scrollback_buffer_lines;

        grid.scroll_up_one_line();
        assert_eq!(viewport_texts(&grid)[0], *expected.last().unwrap());
        assert_eq!(grid.lines_below.len(), 1);
        grid.scroll_down_one_line();
        assert_eq!(viewport_texts(&grid), blank_viewport);
        assert_eq!(scrollback_texts(&grid), expected);
        assert_eq!(grid.scrollback_buffer_lines, scrollback_count);

        for downward in [false, true] {
            grid.search_results.needle = "line 7".to_owned();
            grid.search_results.wrap_search = downward;
            grid.search_viewport();
            if downward {
                grid.search_down();
            } else {
                grid.search_up();
            }
            let selection = grid
                .search_results
                .active
                .expect("preserved text is searchable");
            assert_eq!(
                grid.text_for_selection(&selection).as_deref(),
                Some("line 7")
            );
            grid.clear_search();
            grid.reset_viewport();
            assert_eq!(viewport_texts(&grid), blank_viewport);
            assert_eq!(scrollback_texts(&grid), expected);
        }

        for wrap in [false, true] {
            for scrolled in [false, true] {
                if scrolled {
                    grid.move_viewport_up(5);
                }
                let viewport = viewport_texts(&grid);
                let above = scrollback_texts(&grid);
                let below: Vec<_> = grid.lines_below.iter().map(row_text).collect();
                let count = grid.scrollback_buffer_lines;
                grid.search_results.wrap_search = wrap;
                grid.set_search_string("absent text");
                grid.search_up();
                grid.search_down();
                assert!(grid.search_results.selections.is_empty());
                assert!(grid.search_results.active.is_none());
                assert_eq!(viewport_texts(&grid), viewport);
                assert_eq!(scrollback_texts(&grid), above);
                assert_eq!(
                    grid.lines_below.iter().map(row_text).collect::<Vec<_>>(),
                    below
                );
                assert_eq!(grid.scrollback_buffer_lines, count);
                grid.clear_search();
                grid.reset_viewport();
            }
        }
    }
}

/// The rows below a pane that is scrolled to the top can be many more than the lines that the
/// scrollback is limited to.
#[test]
fn a_preserving_reset_keeps_everything_below_a_pane_that_is_scrolled_to_the_top() {
    let mut grid = create_grid_with_size_and_raw(5, 10, b"");
    let lines: Vec<String> = (0..6000).map(|line| format!("{line:040}")).collect();
    feed_bytes(&mut grid, lines.join("\r\n").as_bytes());
    grid.move_viewport_up(usize::MAX);
    assert!(grid.lines_above.is_empty());
    grid.reset_terminal_state_preserving_scrollback();
    assert_clean_viewport(&grid);
    assert!(!grid.is_scrolled);
    assert_eq!(scrollback_texts(&grid), lines);
}

#[test]
fn a_preserving_reset_appends_to_history_already_there() {
    let mut grid = create_grid_with_content("step one\r\n");
    grid.reset_terminal_state_preserving_scrollback();
    feed_bytes(&mut grid, b"step two");
    grid.reset_terminal_state_preserving_scrollback();
    assert_eq!(
        scrollback_texts(&grid),
        vec!["step one", "step two"],
        "each step's output lands below the one before it"
    );
}

#[test]
fn a_preserving_reset_merges_wrapped_rows_into_one_scrollback_line() {
    let logical_line = "x".repeat(100);
    let mut grid = create_grid_with_content(&logical_line);

    grid.reset_terminal_state_preserving_scrollback();

    assert_eq!(scrollback_texts(&grid), vec![logical_line]);
    assert_eq!(grid.lines_above.len(), 1);
}

/// 30 lines into a 20-row grid: `lines_above` is populated and the viewport is full, so the
/// pane can be scrolled back the way a user reading a finished step's output would.
fn grid_with_thirty_lines() -> Grid {
    let content: String = (1..=30).map(|i| format!("line {i}\r\n")).collect();
    create_grid_with_content(&content)
}

#[test]
fn a_preserving_reset_keeps_the_rows_below_a_scrolled_up_viewport() {
    let mut grid = grid_with_thirty_lines();
    grid.move_viewport_up(5);
    grid.reset_terminal_state_preserving_scrollback();
    let expected: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    assert_eq!(
        scrollback_texts(&grid),
        expected,
        "the whole transcript survives, not just what the scrolled-up viewport showed"
    );
    assert!(
        grid.lines_below.is_empty() && !grid.is_scrolled,
        "and the pane is back at the bottom for the next command"
    );
}

#[test]
fn a_scrolled_pane_still_appends_the_next_step_below_the_last_one() {
    let mut grid = grid_with_thirty_lines();
    grid.move_viewport_up(5);
    grid.reset_terminal_state_preserving_scrollback();
    feed_bytes(&mut grid, b"step two");
    grid.reset_terminal_state_preserving_scrollback();
    let scrollback = scrollback_texts(&grid);
    assert_eq!(
        &scrollback[scrollback.len() - 2..],
        ["line 30", "step two"],
        "the next step lands below the previous one's last line, not inside it"
    );
}

#[test]
fn a_preserving_reset_keeps_the_primary_screen_not_the_alternate() {
    // A step that died inside vim: the alternate screen is live, hiding the primary screen.
    // The transcript worth keeping is the primary one the full-screen app was drawn over.
    let mut grid = create_grid_with_content("shell output before vim\r\n");
    feed_bytes(&mut grid, b"\x1b[?1049h");
    feed_bytes(&mut grid, b"vim contents");
    grid.reset_terminal_state_preserving_scrollback();
    let scrollback = scrollback_texts(&grid).join("\n");
    assert!(
        scrollback.contains("shell output before vim"),
        "the primary screen is the transcript, got: {scrollback:?}"
    );
    assert!(
        !scrollback.contains("vim contents"),
        "alternate-screen contents are not transcript, got: {scrollback:?}"
    );
    assert!(
        !grid.is_alternate_mode_active(),
        "the reset leaves the pane on the primary screen"
    );
}
