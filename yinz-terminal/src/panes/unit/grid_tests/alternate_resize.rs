//! A program on the alternate screen may not redraw after its pane shrinks.
use super::*;

/// A pane whose program wrote a line to each of its 40 rows, and then lost half of them.
fn shrunken_grid() -> Grid {
    let lines: Vec<_> = (0..40).map(|line| format!("old {line}")).collect();
    let content = format!("\x1b[?1049h{}", lines.join("\r\n"));
    let mut grid = create_grid_with_size_and_raw(40, 20, content.as_bytes());
    assert_eq!(grid.cursor.y, 39);
    grid.change_size(20, 10);
    grid
}

#[test]
fn output_after_a_shrink_scrolls_on_the_visible_rows() {
    for terminator in ["\r\n", "0123456789"] {
        let mut grid = shrunken_grid();
        for line in 0..100 {
            // The second kind never feeds a line. It wraps at the edge of the pane.
            feed_bytes(&mut grid, format!("new {line:06}{terminator}").as_bytes());
            assert!(grid.viewport.len() <= 40);
        }
        feed_bytes(&mut grid, b"\rnewest");
        assert_eq!(grid.cursor_coordinates(), Some((6, 19, true)));
        assert!(viewport_texts(&grid)[19].starts_with("newest"));
        assert_eq!(grid.viewport.len(), 20);
    }
}

#[test]
fn a_scroll_after_a_shrink_does_not_reveal_the_rows_that_were_cut_off() {
    let mut grid = shrunken_grid();
    feed_bytes(&mut grid, b"\x1b[Hredrawn\x1b[20;1Hstatus\n");
    let rows = viewport_texts(&grid);
    assert!(rows[18].starts_with("status"), "{rows:?}");
    assert_eq!(rows[19..], [""]);
}

/// A layout change can shrink a pane and grow it back before its program hears of either.
#[test]
fn a_cursor_moved_by_a_shrink_returns_when_the_pane_grows_back() {
    let position = |grid: &Grid| (grid.cursor.x, grid.cursor.y);
    // The last column waits for a wrap, past the last cell.
    for (place, before) in [("\x1b[40;18H", (17, 39)), ("\x1b[40;20Hx", (20, 39))] {
        let content = format!("\x1b[?1049h{place}");
        let mut grid = create_grid_with_size_and_raw(40, 20, content.as_bytes());
        for (rows, columns) in [(20, 10), (5, 30), (30, 10)] {
            grid.change_size(rows, columns);
            assert_eq!(position(&grid), (before.0.min(columns), rows - 1));
        }
        grid.change_size(40, 20);
        assert_eq!(position(&grid), before);
        grid.change_size(50, 30);
        assert_eq!(position(&grid), before);
    }
}

/// Where the program goes on writing after a shrink is where it is once the pane grows.
#[test]
fn a_cursor_stays_where_output_after_a_shrink_left_it() {
    for (output, after) in [
        ("x", (10, 19)),
        ("\r", (0, 19)),
        // These end where the shrink left the cursor.
        ("\r\x1b[10C", (9, 19)),
        ("\x1b[20;10H", (9, 19)),
        ("\x1b7\x1b8", (9, 19)),
        ("\x08\t", (9, 19)),
    ] {
        let mut grid = create_grid_with_size_and_raw(40, 20, b"\x1b[?1049h\x1b[40;10H");
        grid.change_size(20, 10);
        feed_bytes(&mut grid, output.as_bytes());
        grid.change_size(40, 20);
        assert_eq!((grid.cursor.x, grid.cursor.y), after, "{output:?}");
    }
}

#[test]
fn a_cursor_saved_before_a_shrink_is_restored_within_the_pane() {
    let mut grid = create_grid_with_size_and_raw(40, 20, b"\x1b[?1049h\x1b[40;18H\x1b7\x1b[H");
    grid.change_size(20, 10);
    feed_bytes(&mut grid, b"\x1b8");
    assert_eq!((grid.cursor.x, grid.cursor.y), (10, 19));
    feed_bytes(&mut grid, b"\rtext");
    assert_eq!(grid.cursor_coordinates(), Some((4, 19, true)));
}

#[test]
fn a_shrunken_pane_survives_a_live_update() {
    let original = shrunken_grid();
    let snapshot = original.migration_state().unwrap();
    let restore = |snapshot| {
        let mut grid = create_grid_with_size_and_raw(5, 5, b"");
        grid.restore_migration_state(snapshot).unwrap();
        grid
    };
    let restored = restore(snapshot.clone());
    assert_eq!(
        (restored.cursor.x, restored.cursor.y),
        (original.cursor.x, original.cursor.y)
    );

    // Older servers left the cursor where it was before the shrink.
    let mut older = snapshot.clone();
    older["cursor"]["x"] = 17.into();
    older["cursor"]["y"] = 39.into();
    let mut restored = restore(older);
    assert_eq!((restored.cursor.x, restored.cursor.y), (10, 19));
    feed_bytes(&mut restored, b"\r\nnewest");
    assert!(viewport_texts(&restored)[19].starts_with("newest"));

    for (field, value) in [
        ("width", serde_json::json!(0)),
        ("height", serde_json::json!(0)),
        ("scroll_region", serde_json::json!([0, 20])),
    ] {
        let mut invalid = snapshot.clone();
        invalid[field] = value;
        let mut grid = create_grid_with_size_and_raw(5, 5, b"");
        assert!(grid.restore_migration_state(invalid).is_err(), "{field}");
    }
}
