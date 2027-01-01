//! Mode 2033. The screen answers the query and sends the reports, so the grid only keeps the state.

use super::*;
use crate::host_query::HostQuery;
use crate::panes::{PaneVisibility, VisibilityReports};

fn mode_reply(grid: &mut Grid) -> Vec<Vec<u8>> {
    feed_bytes(grid, b"\x1b[?2033$p");
    grid.take_pending_messages_to_pty()
}

fn migrated(source: &Grid) -> Grid {
    let mut destination = new_grid_for_forwarding_test();
    destination
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();
    destination
}

#[test]
fn visibility_reports_are_set_reset_and_queried() {
    let mut grid = new_grid_for_forwarding_test();
    assert_eq!(mode_reply(&mut grid), [b"\x1b[?2033;2$y"]);
    feed_bytes(&mut grid, b"\x1b[?2033h");
    assert_eq!(mode_reply(&mut grid), [b"\x1b[?2033;1$y"]);
    assert_eq!(grid.visibility_reports().last, None);
    grid.visibility_reports_mut().last = Some(PaneVisibility::Hidden);
    feed_bytes(&mut grid, b"\x1b[?2033l");
    assert_eq!(mode_reply(&mut grid), [b"\x1b[?2033;2$y"]);
    assert_eq!(
        grid.visibility_reports().last,
        Some(PaneVisibility::Hidden),
        "the program still believes it"
    );
}

#[test]
fn visibility_reports_query_goes_to_the_screen_with_the_mode_on_or_off() {
    for mode in [&b""[..], b"\x1b[?2033h"] {
        let mut grid = new_grid_for_forwarding_test();
        feed_bytes(&mut grid, mode);
        feed_bytes(&mut grid, b"\x1b[?998n");
        assert_eq!(
            grid.take_pending_forwarded_queries(),
            [HostQuery::PaneVisibility]
        );
        assert!(grid.take_pending_messages_to_pty().is_empty());
    }
}

#[test]
fn visibility_reports_are_cleared_by_a_terminal_reset() {
    for new_process in [false, true] {
        let mut grid = new_grid_for_forwarding_test();
        feed_bytes(&mut grid, b"\x1b[?2033h");
        grid.visibility_reports_mut().last = Some(PaneVisibility::Hidden);
        if new_process {
            grid.reset_terminal_state_preserving_scrollback();
        } else {
            feed_bytes(&mut grid, b"\x1bc");
        }
        assert_eq!(*grid.visibility_reports(), VisibilityReports::default());
    }
}

#[test]
fn visibility_reports_survive_migration() {
    for enabled in [false, true] {
        for last in [
            None,
            Some(PaneVisibility::Visible),
            Some(PaneVisibility::Hidden),
        ] {
            let mut source = new_grid_for_forwarding_test();
            *source.visibility_reports_mut() = VisibilityReports { enabled, last };
            let restored = migrated(&source);
            assert_eq!(restored.visibility_reports(), source.visibility_reports());
        }
    }
}

#[test]
fn visibility_reports_are_off_in_snapshots_from_older_servers() {
    let mut source = new_grid_for_forwarding_test();
    // This is also what an older server reads, so a mode nobody used adds nothing.
    let older = source.migration_state().unwrap();
    assert!(older.get("visibility_reports").is_none());
    feed_bytes(&mut source, b"\x1b[?2033h");
    source.restore_migration_state(older).unwrap();
    assert_eq!(*source.visibility_reports(), VisibilityReports::default());
}
