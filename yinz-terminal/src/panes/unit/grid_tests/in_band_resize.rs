//! Mode 2048. The PTY writer asks for each report once the PTY has its size, so these tests stand
//! in for it.

use super::*;
use yinz_types::pane_size::TerminalSize;

const SIZE: TerminalSize = TerminalSize {
    cols: 20,
    rows: 10,
    width_in_pixels: Some(160),
    height_in_pixels: Some(200),
};
const UNKNOWN_CELL: TerminalSize = TerminalSize {
    width_in_pixels: None,
    height_in_pixels: None,
    ..SIZE
};

fn report(grid: &Grid, size: TerminalSize) -> Option<String> {
    grid.in_band_resize()
        .report(size)
        .map(|bytes| String::from_utf8(bytes).unwrap())
}

fn sent(report: &str) -> Option<String> {
    Some(report.to_owned())
}

fn query(grid: &mut Grid) -> Vec<Vec<u8>> {
    feed_bytes(grid, b"\x1b[?2048$p");
    grid.take_pending_messages_to_pty()
}

#[test]
fn in_band_resize_is_set_reset_and_queried() {
    let mut grid = new_grid_for_forwarding_test();
    assert_eq!(query(&mut grid), [b"\x1b[?2048;2$y"]);
    assert_eq!(report(&grid, SIZE), None);
    feed_bytes(&mut grid, b"\x1b[?2048h");
    assert_eq!(query(&mut grid), [b"\x1b[?2048;1$y"]);
    feed_bytes(&mut grid, b"\x1b[?2048l");
    assert_eq!(query(&mut grid), [b"\x1b[?2048;2$y"]);
    // The report that the set request was owed went with the mode.
    assert_eq!(report(&grid, SIZE), None);
}

#[test]
fn in_band_resize_reports_on_enabling_and_then_only_changes() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(&mut grid, b"\x1b[?2048h");
    assert!(grid.in_band_resize().is_report_owed());
    assert_eq!(report(&grid, SIZE), sent("\x1b[48;10;20;200;160t"));
    assert!(!grid.in_band_resize().is_report_owed());
    assert_eq!(report(&grid, SIZE), None);

    let larger_cells = TerminalSize {
        width_in_pixels: Some(180),
        height_in_pixels: Some(220),
        ..SIZE
    };
    assert_eq!(report(&grid, larger_cells), sent("\x1b[48;10;20;220;180t"));
    let wider = TerminalSize { cols: 21, ..SIZE };
    assert_eq!(report(&grid, wider), sent("\x1b[48;10;21;200;160t"));
    assert_eq!(report(&grid, TerminalSize { rows: 0, ..SIZE }), None);
    assert_eq!(report(&grid, wider), None);
}

#[test]
fn in_band_resize_answers_every_set_request_even_if_the_mode_is_on() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(&mut grid, b"\x1b[?2048h");
    assert_eq!(report(&grid, SIZE), sent("\x1b[48;10;20;200;160t"));
    feed_bytes(&mut grid, b"\x1b[?2048h\x1b[?2048h");
    assert_eq!(
        report(&grid, SIZE),
        Some("\x1b[48;10;20;200;160t".repeat(2))
    );
    assert_eq!(report(&grid, SIZE), None);
}

#[test]
fn in_band_resize_reports_zero_pixels_until_the_cell_size_is_known() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(&mut grid, b"\x1b[?2048h");
    assert_eq!(report(&grid, UNKNOWN_CELL), sent("\x1b[48;10;20;0;0t"));
    assert_eq!(report(&grid, UNKNOWN_CELL), None);
    assert_eq!(report(&grid, SIZE), sent("\x1b[48;10;20;200;160t"));
}

#[test]
fn in_band_resize_is_cleared_silently_by_a_terminal_reset() {
    for new_process in [false, true] {
        let mut grid = new_grid_for_forwarding_test();
        feed_bytes(&mut grid, b"\x1b[?2048h");
        assert!(report(&grid, SIZE).is_some());
        // The second request is still waiting when the reset arrives.
        feed_bytes(&mut grid, b"\x1b[?2048h");
        if new_process {
            grid.reset_terminal_state_preserving_scrollback();
        } else {
            feed_bytes(&mut grid, b"\x1bc");
        }
        assert!(grid.take_pending_messages_to_pty().is_empty());
        assert_eq!(query(&mut grid), [b"\x1b[?2048;2$y"]);
        assert_eq!(report(&grid, TerminalSize { cols: 30, ..SIZE }), None);

        feed_bytes(&mut grid, b"\x1b[?2048h");
        assert_eq!(report(&grid, SIZE), sent("\x1b[48;10;20;200;160t"));
    }
}

fn migrated(source: &Grid) -> Grid {
    let mut destination = new_grid_for_forwarding_test();
    destination
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();
    destination
}

#[test]
fn in_band_resize_survives_migration_without_a_spurious_report() {
    let mut source = new_grid_for_forwarding_test();
    feed_bytes(&mut source, b"\x1b[?2048h");
    assert!(report(&source, SIZE).is_some());

    let mut restored = migrated(&source);
    assert_eq!(query(&mut restored), [b"\x1b[?2048;1$y"]);
    // No client has attached yet, and then one does with the same cell size.
    assert_eq!(report(&restored, UNKNOWN_CELL), None);
    assert_eq!(report(&restored, SIZE), None);
    let wider = TerminalSize { cols: 21, ..SIZE };
    assert_eq!(report(&restored, wider), sent("\x1b[48;10;21;200;160t"));
}

#[test]
fn in_band_resize_request_waiting_at_migration_is_answered_afterwards() {
    let mut source = new_grid_for_forwarding_test();
    feed_bytes(&mut source, b"\x1b[?2048h");
    assert!(report(&source, SIZE).is_some());
    feed_bytes(&mut source, b"\x1b[?2048h");
    assert_eq!(
        report(&migrated(&source), SIZE),
        sent("\x1b[48;10;20;200;160t")
    );
}

#[test]
fn in_band_resize_is_off_in_snapshots_from_older_servers() {
    let mut source = new_grid_for_forwarding_test();
    // This is also what an older server reads, so a mode that is off adds nothing.
    let older = source.migration_state().unwrap();
    assert!(older.get("in_band_resize").is_none());
    feed_bytes(&mut source, b"\x1b[?2048h");
    source.restore_migration_state(older).unwrap();
    assert_eq!(query(&mut source), [b"\x1b[?2048;2$y"]);
    assert_eq!(report(&source, SIZE), None);
}
