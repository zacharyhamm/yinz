//! Control sequences whose count is larger than anything that the screen holds.
use super::*;

/// A line that starts with `line 0`, `line 1` and so on for each of `count` lines.
fn numbered_lines(count: usize) -> String {
    let lines: Vec<_> = (0..count).map(|line| format!("line {line}")).collect();
    lines.join("\r\n")
}

/// The lines scrolled out belong to the history. A larger count has no more of them to move, and
/// must not push the history out with blank ones.
#[test]
fn a_large_count_scrolls_no_more_than_the_screen_into_the_history() {
    let (rows, printed) = (5, 40);
    let lines: Vec<_> = (0..printed).map(|line| format!("line {line}")).collect();
    for scroll in ["\x1b[65535S", "\x1b[H\x1b[65535M"] {
        let mut grid = create_grid_with_size_and_raw(rows, 20, numbered_lines(printed).as_bytes());
        feed_bytes(&mut grid, scroll.as_bytes());
        assert_eq!(scrollback_texts(&grid), lines, "{scroll:?}");
        assert!(viewport_texts(&grid).iter().all(String::is_empty));
    }
}

/// Each count is as large as the sequence can use, and one more changes nothing.
#[test]
fn a_large_count_does_what_the_largest_useful_one_does() {
    let (rows, columns) = (6, 24);
    let content = "one 二 three four fi\r\n".repeat(rows) + "last";
    // Inside a scroll region that leaves the first and the last row alone.
    let place = "\x1b[2;5r\x1b[3;6H\x1b[41m";
    for (operation, useful) in [
        ('M', rows),
        ('L', rows),
        ('S', rows),
        ('T', rows),
        ('@', columns),
        ('P', columns),
        ('X', columns),
        ('I', columns),
        ('Z', columns),
    ] {
        for wrap_pending in ["", "\x1b[3;1H\x1b[Kabcdefghijklmnopqrstuvwx"] {
            let [expected, large] = [useful, 65535].map(|count| {
                let mut grid = create_grid_with_size_and_raw(rows, columns, content.as_bytes());
                let input = format!("{place}{wrap_pending}\x1b[{count}{operation}");
                feed_bytes(&mut grid, input.as_bytes());
                (grid.dump_screen_with_ansi(true), grid.cursor_coordinates())
            });
            assert_eq!(large, expected, "{operation} after {wrap_pending:?}");
        }
    }
}

/// A few kilobytes of output must not keep the screen thread, which serves every pane, busy.
#[test]
fn large_counts_take_no_longer_than_the_screen_is_large() {
    let mut grid = create_grid_with_size_and_raw(50, 200, numbered_lines(50).as_bytes());
    for operation in "MLST@PXIZ".chars() {
        feed_bytes(
            &mut grid,
            format!("\x1b[10;1H\x1b[65535{operation}")
                .repeat(100)
                .as_bytes(),
        );
    }
    feed_bytes(&mut grid, "\x1b[Hx\x1b[65535b".repeat(10).as_bytes());
}
