#![forbid(unsafe_code)]
#![cfg(unix)]

use insta::assert_snapshot;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, normalized,
    split_right_and_wait_for_prompt, start_yinz, FakePtyHandle, TestSession,
};

fn resize_focused_pane_left(yinz: &TestSession) {
    yinz.send_stdin(&keys::ctrl('n'));
    yinz.send_stdin(&keys::key('h'));
    yinz.send_stdin(&keys::ENTER);
}

fn column_count(terminal: &FakePtyHandle, what: &str) -> u16 {
    terminal.wait_for_size(what, |_, _| true).0
}

#[test]
fn starts_with_one_terminal() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let grid_snapshot = yinz.wait_until("steady loaded state", |grid_snapshot| {
        grid_snapshot.tab_bar_appears()
            && grid_snapshot.status_bar_appears()
            && grid_snapshot.cursor_is_at(col(2).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

/// What the user types before the first shell runs is read by that shell, as in a plain terminal.
#[test]
fn input_typed_while_the_session_starts_reaches_the_first_shell() {
    let mut yinz = start_yinz();
    yinz.send_stdin(b"make test\r");
    let terminal = yinz.expect_pty_spawn();
    let typed =
        terminal.wait_for_stdin("the Enter typed at launch", |stdin| stdin.contains(&b'\r'));
    assert_eq!(typed, b"make test\r");
    yinz.quit();
}

/// A saved command asks before it runs. What was typed before the question was on the screen must
/// not start it, and a key typed after it does.
#[test]
fn input_typed_while_a_session_starts_does_not_confirm_its_suspended_command() {
    let mut yinz = yinz_integration_tests::TestRunner::new(yinz_integration_tests::TERMINAL_SIZE)
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            r#"layout { pane command="saved-command" start_suspended=true; }"#.to_owned(),
        ))
        .start();
    yinz.send_stdin(b"git status \r");
    yinz.wait_until("the notice and the question", |s| {
        s.contains("What you typed") && s.contains("Waiting to run")
    });
    yinz.assert_no_pty_spawn();
    yinz.send_stdin(b"\r");
    yinz.expect_pty_spawn();
    yinz.quit();
}

/// Keys for a program that has stopped reading wait in that pane's queue. The client's later
/// input does not wait behind them.
#[test]
fn typing_into_a_pane_that_reads_nothing_does_not_delay_a_new_tab() {
    const KEYS: usize = 20;
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    terminal.set_stdin_full(true);

    let typed_at = std::time::Instant::now();
    for _ in 0..KEYS {
        yinz.send_stdin(b"x");
    }
    yinz.send_stdin(&keys::ctrl('t'));
    yinz.send_stdin(&keys::key('n'));
    yinz.expect_pty_spawn();
    // Each key used to hold up the ones behind it for the full second of the action timeout.
    // Anything under that is only how busy the machine is.
    let delay = typed_at.elapsed();
    assert!(
        delay < std::time::Duration::from_secs(KEYS as u64),
        "the tab opened {delay:?} after {KEYS} keys were typed"
    );

    terminal.set_stdin_full(false);
    terminal.wait_for_stdin("the queued keys", |stdin| stdin == [b'x'; KEYS]);
    yinz.quit();
}

#[test]
fn split_terminals_vertically() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    split_right_and_wait_for_prompt(&yinz);
    let grid_snapshot = yinz.wait_until("split rendered in normal mode", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.cursor_is_at(col(62).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn resize_pane() {
    let mut yinz = start_yinz();
    let first_terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let right_terminal = split_right_and_wait_for_prompt(&yinz);
    let initial_cols = column_count(&right_terminal, "right terminal initial width");

    resize_focused_pane_left(&yinz);

    let resized_cols = right_terminal
        .wait_for_size("right terminal grew", |cols, _| cols > initial_cols)
        .0;
    first_terminal.wait_for_size("left terminal shrank", |cols, _| cols < initial_cols);

    let cursor_shift_left = (resized_cols.saturating_sub(initial_cols)) as usize;
    let grid_snapshot = yinz.wait_until("resized layout in normal mode", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.cursor_is_at(col(62 - cursor_shift_left).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn command_pane_closes_on_exit() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let right_terminal = split_right_and_wait_for_prompt(&yinz);

    right_terminal.output(b"about to exit");
    yinz.wait_until("right terminal output rendered", |grid_snapshot| {
        grid_snapshot.contains("about to exit")
    });

    right_terminal.exit(Some(0));
    yinz.wait_until(
        "right terminal closed, focus back on first",
        |grid_snapshot| {
            !grid_snapshot.contains("about to exit") && grid_snapshot.cursor_is_at(col(2).row(2))
        },
    );
    yinz.quit();
}
