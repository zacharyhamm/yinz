#![forbid(unsafe_code)]
#![cfg(unix)]

use insta::assert_snapshot;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, normalized,
    split_right_and_wait_for_prompt, TestRunner, TestSession, PROMPT, TERMINAL_SIZE,
};

fn start_yinz() -> TestSession {
    TestRunner::new(TERMINAL_SIZE)
        .with_config("mouse_mode true")
        .start()
}

fn sgr_mouse_report(column: usize, line: usize, button: u8) -> Vec<u8> {
    format!("\u{1b}[<{};{};{}M", button, column, line).into_bytes()
}

#[test]
fn focus_pane_with_mouse() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    split_right_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&sgr_mouse_report(2, 5, 0));
    let grid_snapshot = yinz.wait_until("focus moved back to the left pane", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.cursor_is_at(col(2).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn scrolling_inside_a_pane_with_mouse() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let right_terminal = split_right_and_wait_for_prompt(&yinz);

    for line in 1..=21 {
        right_terminal.output(format!("line{}\r\n", line).as_bytes());
    }
    yinz.wait_until("right pane filled past its viewport", |grid_snapshot| {
        grid_snapshot.contains("line21")
    });

    yinz.send_stdin(&sgr_mouse_report(64, 4, 64));
    // Scrolling the pane puts the client in Scroll mode, so the status bar is the scroll hints
    // rather than the normal-mode bar.
    let grid_snapshot = yinz.wait_until("scrolled up inside the right pane", |grid_snapshot| {
        grid_snapshot.contains("PgDn|PgUp")
            && grid_snapshot.contains("SCROLL:")
            && grid_snapshot.contains("line1 ")
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn pin_floating_panes() {
    let mut yinz = start_yinz();
    let tiled_terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('w'));
    let floating_terminal = yinz.expect_pty_spawn();
    floating_terminal.output(PROMPT);
    yinz.wait_until("floating pane shows the unpinned button", |grid_snapshot| {
        grid_snapshot.contains("PIN [ ]")
    });

    yinz.send_stdin(&sgr_mouse_report(87, 8, 0));
    yinz.wait_until("floating pane became pinned", |grid_snapshot| {
        grid_snapshot.contains("PIN [+]")
    });

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('w'));
    yinz.wait_until(
        "focus settled on the tiled pane while the pinned pane stays up",
        |grid_snapshot| {
            grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("PIN [+]")
                && grid_snapshot.cursor_is_at(col(2).row(2))
        },
    );

    for line in 1..=13 {
        tiled_terminal.output(format!("line{}{}\r\n", line, "a".repeat(112)).as_bytes());
    }

    let grid_snapshot = yinz.wait_until(
        "pinned pane stays visible over the filled tiled pane",
        |grid_snapshot| {
            grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("PIN [+]")
                && grid_snapshot.contains("line13")
        },
    );
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

/// A host that reports the mouse in pixels is asked for motion inside a cell once a program
/// wants it, and the program gets each step of that motion in its own pane's pixels.
#[test]
fn pixel_mouse_motion_within_a_cell_reaches_the_program() {
    const CELL: (usize, usize) = (9, 18);
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    terminal.disable_echo();
    yinz.send_stdin(b"\x1b[6;18;9t\x1b[?1016;2$y\x1b[?1016;1$y");
    terminal.wait_for_cell_size(9, 18);

    // The pane's content begins in the first column of the third row.
    let content = (0, 2 * CELL.1);
    let motion = |x: usize, y: usize| sgr_mouse_report(content.0 + x, content.1 + y, 35);
    let reported = |x: usize, y: usize| sgr_mouse_report(x, y, 35);
    terminal.output(b"\x1b[?1003;1016hREADY");
    yinz.wait_until("program tracks the mouse", |grid| grid.contains("READY"));
    let before = terminal.stdin_bytes().len();
    // Entering the cell is ordinary motion. It makes the server ask for the rest.
    let (x, y) = (4 * CELL.0 + 1, 3 * CELL.1 + 1);
    yinz.send_stdin(&motion(x, y));
    yinz.wait_for_server_messages("request for motion inside a cell", |messages| {
        messages.iter().any(|message| message == "SetPixelMotion")
    });
    terminal.wait_for_stdin("report of the cell", |stdin| {
        stdin[before..] == reported(x, y)
    });
    // The client has the request, but may not act on it yet. Move until it does.
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    for dx in [1, 2].into_iter().cycle() {
        yinz.send_stdin(&motion(x + dx, y));
        if terminal.stdin_bytes().len() > before + reported(x, y).len() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no motion arrives");
        std::thread::yield_now();
    }
    let mut expected = Vec::new();
    for (dx, dy) in [(3, 0), (4, 5), (CELL.0 - 2, CELL.1 - 2)] {
        yinz.send_stdin(&motion(x + dx, y + dy));
        expected.extend(reported(x + dx, y + dy));
    }
    terminal.wait_for_stdin("reports of motion inside the cell", |stdin| {
        stdin.ends_with(&expected)
    });
    yinz.quit();
}
