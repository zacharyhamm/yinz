#![cfg(unix)]

use insta::assert_snapshot;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, normalized,
    split_right_and_wait_for_prompt, start_yinz, tab_bar_shows_no_lone_pane_id, GridSnapshot, Size,
    TestRunner, TestSession, TERMINAL_SIZE,
};

/// Names its own pane. Otherwise the pane takes the running program's name once the server
/// notices it, which can happen at any point in a test.
const TITLED_SHELL: &str = "printf '\\033]0;Pane #%s\\007$ ' $((YINZ_PANE_ID + 1)); exec cat";

/// Two real shells side by side with the right one focused. The pane-group overlay is an SDK
/// builtin, which runs only under the real plugin server.
fn start_with_two_shells(size: Size) -> TestSession {
    let yinz = TestRunner::new(size).start_with_plugin_server(TITLED_SHELL);
    // A narrow status bar keeps only this much of its keys.
    let status_bar_appears = |grid: &GridSnapshot| grid.contains("Ctrl +");
    yinz.wait_until("first shell prompt rendered in loaded app", |grid| {
        grid.tab_bar_appears()
            && status_bar_appears(grid)
            && grid.contains("Pane #1")
            && grid.cursor_is_at(col(2).row(2))
    });
    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('r'));
    yinz.wait_until("right shell prompt rendered", |grid| {
        status_bar_appears(grid)
            && grid.contains("Pane #2")
            && grid.cursor_is_at(col(size.cols / 2 + 2).row(2))
            && tab_bar_shows_no_lone_pane_id(grid)
    });
    yinz
}

#[test]
fn write_byte_to_focused_pane_via_tmux_mode() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('b'));
    yinz.send_stdin(&keys::ctrl('b'));

    let stdin_bytes = terminal.wait_for_stdin("ctrl-b byte reached the pane", |stdin_bytes| {
        stdin_bytes.contains(&0x02)
    });
    assert!(stdin_bytes.contains(&0x02));
    let grid_snapshot = yinz.wait_until("mode settled back to normal", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn focus_next_pane_via_tmux_mode() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    split_right_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('b'));
    yinz.send_stdin(&keys::key('o'));
    yinz.send_stdin(&keys::ENTER);

    let grid_snapshot = yinz.wait_until("focus cycled to the other pane", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.cursor_is_at(col(2).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn toggle_group_marking() {
    let mut yinz = start_with_two_shells(TERMINAL_SIZE);

    yinz.send_stdin(&keys::alt('P'));

    let grid_snapshot = yinz.wait_until("group marking engaged", |grid_snapshot| {
        grid_snapshot.contains("GROUP ACTIONS")
            && grid_snapshot.contains("SELECTED PANE")
            && grid_snapshot.contains("Follow Focus")
            && grid_snapshot.status_bar_appears()
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn toggle_pane_in_group() {
    let mut yinz = start_with_two_shells(TERMINAL_SIZE);

    yinz.send_stdin(&keys::alt('p'));

    let grid_snapshot = yinz.wait_until("pane added to group", |grid_snapshot| {
        grid_snapshot.contains("GROUP ACTIONS")
            && grid_snapshot.contains("SELECTED PANE")
            && grid_snapshot.contains("Follow Focus")
            && grid_snapshot.status_bar_appears()
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn pane_group_overlay_constrained_width() {
    let mut yinz = start_with_two_shells(Size { cols: 44, rows: 16 });

    yinz.send_stdin(&keys::alt('p'));

    // The overlay asks for 48 columns and gets 42, so its shortcuts and Follow Focus are cut.
    let overlay = [
        "  ┌ Multiple Pane Select ──────────────────┐",
        "  │<ESC> - cancel, <TAB> - move            │",
        "  │                                        │",
        "  │GROUP ACTIONS (1 SELECTED PANE)         │",
        "  │<b> - break out, <s> - stack, <c> - clos│",
        "  │<l> - break left, <r> - break right     │",
        "  │<e> - embed, <f> - float                │",
        "  │                                        │",
        "  │Alt + \u{e0b0} <p> Toggle \u{e0b0}\u{e0b0} <Shift p> Follow \u{e0b0}│",
        "  └────────────────────────────────────────┘",
    ];
    yinz.wait_until(
        "the clipped overlay is drawn above the bottom rows",
        |grid| {
            let text = normalized(grid);
            let lines: Vec<_> = text.lines().collect();
            lines
                .iter()
                .position(|line| line.contains("Yinz (test)"))
                .is_some_and(|top| lines.get(top + 4..top + 14) == Some(&overlay[..]))
        },
    );
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("the overlay closed", |grid| {
        !grid.contains("Multiple Pane Select")
    });
    yinz.quit();
}

#[test]
fn pane_group_overlay_breaks_out_to_new_tab() {
    let mut yinz = start_with_two_shells(TERMINAL_SIZE);

    yinz.send_stdin(&keys::alt('p'));
    yinz.wait_until("pane added to group", |grid| {
        grid.contains("GROUP ACTIONS (1 SELECTED PANE)")
    });
    yinz.send_stdin(&keys::key('b'));

    yinz.wait_until("the marked pane moved to its own tab", |grid| {
        let Some(bar) = grid.tab_bar_line() else {
            return false;
        };
        let mut panes = grid.text.lines().filter(|line| *line != bar);
        // A tab with one titled pane is named after it.
        bar.contains("[0] Pane #1")
            && bar.contains("[1] Pane #2")
            && grid.cursor_is_at(col(2).row(2))
            && !panes.any(|line| line.contains("Pane #1"))
            && !grid.contains("GROUP ACTIONS")
            && !grid.contains("Multiple Pane Select")
    });
    yinz.quit();
}

#[test]
fn next_swap_layout() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    split_right_and_wait_for_prompt(&yinz);
    yinz.wait_until("swap layout at base", |grid_snapshot| {
        grid_snapshot.contains("BASE")
    });

    yinz.send_stdin(&keys::alt(']'));

    yinz.wait_until("swap layout advanced to vertical", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("VERTICAL")
            && !grid_snapshot.contains("BASE")
    });
    yinz.send_stdin(&keys::alt(']'));
    yinz.wait_until("swap layout advanced to three columns", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("THREE-COLUMNS")
            && !grid_snapshot.contains("VERTICAL")
    });
    yinz.send_stdin(&keys::alt(']'));
    yinz.wait_until("swap layout advanced to quad", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("QUAD")
            && !grid_snapshot.contains("THREE-COLUMNS")
    });
    yinz.send_stdin(&keys::alt(']'));
    let grid_snapshot = yinz.wait_until("swap layout advanced to horizontal", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && !grid_snapshot.contains("QUAD")
            && !grid_snapshot.contains("VERTICAL")
            && grid_snapshot.contains("HORIZONTAL")
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn previous_swap_layout() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    split_right_and_wait_for_prompt(&yinz);
    yinz.wait_until("swap layout at base", |grid_snapshot| {
        grid_snapshot.contains("BASE")
    });

    yinz.send_stdin(&keys::alt('['));

    let grid_snapshot = yinz.wait_until("swap layout moved back to stacked", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("STACKED")
            && !grid_snapshot.contains("HALF-STACKED")
            && !grid_snapshot.contains("BASE")
            // The tab bar is a plugin; wait for it to name the visible stack member.
            && grid_snapshot
                .tab_bar_line()
                .is_some_and(|bar| bar.contains("[1] Tab #1"))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}
