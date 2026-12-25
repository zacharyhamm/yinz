//! The bars of clients that reached one session in different ways.
use super::*;
use yinz_integration_tests::{TestClient, TestSession};

const SIZE: Size = Size {
    cols: 160,
    rows: 30,
};

const MARK: &str = " 🌐 (test-";
const TOOLTIP: &str = " SSH only · echo prediction off ";

/// A pointer motion to these columns and rows, counted from 1.
fn sgr_motion(column: usize, line: usize) -> Vec<u8> {
    format!("\x1b[<35;{column};{line}M").into_bytes()
}

/// The row with the names and the tabs.
fn bar(grid: &GridSnapshot) -> Option<&str> {
    grid.text
        .lines()
        .find(|row| row.contains("(test-") && row.contains("Tab #1"))
}

fn shows(grid: &GridSnapshot, marked: bool, text: &str) -> bool {
    bar(grid).is_some_and(|bar| bar.contains(MARK) == marked && bar.contains(text))
}

/// The compact bar names the mode, and the status bar has only one key in it. A shared bar cannot
/// tell, because it shows the mode of whichever client it heard about last.
fn is_locked(grid: &GridSnapshot) -> bool {
    grid.contains("LOCK") && !grid.contains("PANE")
}

fn assert_never_marked(frames: Vec<(std::time::Instant, GridSnapshot)>) {
    for (_, frame) in frames {
        assert!(!frame.contains("🌐"), "{}", frame.text);
        assert!(!frame.contains(TOOLTIP), "{}", frame.text);
    }
}

/// Opens a tab from this client.
fn open_tab(session: &TestSession, client: &TestClient) {
    client.send_stdin(&keys::ctrl('t'));
    client.send_stdin(&keys::key('n'));
    session.expect_pty_spawn().output(PROMPT);
}

/// One session with a local client, one over SSH and one that is too old to say.
fn each_client_keeps_its_own_bar(layout: LayoutInfo) {
    let mut local = TestRunner::new(SIZE).with_layout(layout).start();
    local.expect_pty_spawn().output(PROMPT);
    local.wait_until("the local bar", |grid| shows(grid, false, "Tab #1"));
    let ssh = local.attach_client_with_over_ssh(SIZE, Some(true));
    ssh.wait_until("the marked bar", |grid| shows(grid, true, "Tab #1"));
    let older = local.attach_client_with_over_ssh(SIZE, None);
    older.wait_until("the bar of an older client", |grid| {
        shows(grid, false, "Tab #1")
    });

    // Either client's input mode changes.
    let mode = |grid: &GridSnapshot, marked, locked| {
        shows(grid, marked, "Tab #1") && is_locked(grid) == locked
    };
    let in_normal_mode = |local: &TestSession, ssh: &TestClient| {
        local.wait_until("normal mode locally", |grid| mode(grid, false, false));
        ssh.wait_until("normal mode over SSH", |grid| mode(grid, true, false));
    };
    in_normal_mode(&local, &ssh);
    ssh.send_stdin(&keys::ctrl('g'));
    ssh.wait_until("locked over SSH", |grid| mode(grid, true, true));
    ssh.send_stdin(&keys::ctrl('g'));
    in_normal_mode(&local, &ssh);
    local.send_stdin(&keys::ctrl('g'));
    local.wait_until("locked locally", |grid| mode(grid, false, true));
    local.send_stdin(&keys::ctrl('g'));
    in_normal_mode(&local, &ssh);

    // The mark says how its client is connected while the pointer is on it.
    let grid = ssh.wait_until("the marked bar", |grid| shows(grid, true, "Tab #1"));
    let row = grid
        .text
        .lines()
        .position(|row| row.contains(MARK))
        .unwrap();
    let before = grid
        .text
        .lines()
        .nth(row)
        .unwrap()
        .split_once("🌐")
        .unwrap()
        .0;
    ssh.send_stdin(&sgr_motion(before.chars().count() + 1, row + 1));
    ssh.wait_until("the tooltip", |grid| grid.contains(TOOLTIP));
    ssh.send_stdin(&sgr_motion(SIZE.cols / 2, SIZE.rows / 2));
    ssh.wait_until("the bar without the tooltip", |grid| {
        !grid.contains(TOOLTIP) && shows(grid, true, "Tab #1")
    });

    // Every bar is drawn again for a new tab.
    open_tab(&local, &older);
    for (client, marked) in [(&ssh, true), (&older, false)] {
        client.wait_until("the second tab", |grid| shows(grid, marked, "Tab #2"));
    }
    local.wait_until("the second tab", |grid| shows(grid, false, "Tab #2"));

    // The client over SSH leaves, and another one comes in its place.
    ssh.quit();
    open_tab(&local, &older);
    local.wait_until("the third tab", |grid| shows(grid, false, "Tab #3"));
    older.wait_until("the third tab", |grid| shows(grid, false, "Tab #3"));
    let ssh = local.attach_client_with_over_ssh(SIZE, Some(true));
    ssh.wait_until("the marked bar", |grid| shows(grid, true, "Tab #3"));

    // The local client, which loaded the bars, leaves.
    assert_never_marked(local.frames_after(0));
    local.detach_main_client();
    open_tab(&local, &older);
    ssh.wait_until("the fourth tab", |grid| shows(grid, true, "Tab #4"));
    older.wait_until("the fourth tab", |grid| shows(grid, false, "Tab #4"));
    assert_never_marked(older.frames_after(0));

    older.quit();
    ssh.quit();
    local.quit();
}

/// A bar that one plugin draws for every client.
fn shared(bar: &str, configuration: &str) -> LayoutInfo {
    LayoutInfo::Stringified(format!(
        "layout {{
            default_tab_template {{
                pane size=1 borderless=true {{ plugin location=\"yinz:{bar}\" {{ shared \"true\"; {configuration} }}; }}
                children
                pane size=1 borderless=true {{ plugin location=\"yinz:status-bar\"; }}
            }}
            tab {{ pane; }}
        }}"
    ))
}

#[test]
fn over_ssh_marks_only_that_clients_tab_bar() {
    each_client_keeps_its_own_bar(LayoutInfo::BuiltIn("default".into()));
}

#[test]
fn over_ssh_marks_only_that_clients_compact_bar() {
    each_client_keeps_its_own_bar(LayoutInfo::BuiltIn("compact".into()));
}

#[test]
fn over_ssh_marks_only_that_client_in_a_shared_tab_bar() {
    each_client_keeps_its_own_bar(shared("tab-bar", ""));
}

#[test]
fn over_ssh_marks_only_that_client_in_a_shared_compact_bar() {
    each_client_keeps_its_own_bar(shared("compact-bar", ""));
}

#[test]
fn over_ssh_marks_only_that_client_in_a_shared_compact_bar_with_a_tooltip() {
    each_client_keeps_its_own_bar(shared("compact-bar", "tooltip \"Ctrl y\";"));
}
