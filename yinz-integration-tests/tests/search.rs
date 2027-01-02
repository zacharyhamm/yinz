#![forbid(unsafe_code)]
#![cfg(unix)]

use insta::assert_snapshot;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, keys, normalized, start_yinz, GridSnapshot,
    TestRunner, TestSession, TERMINAL_SIZE,
};

fn toggle_search_option(key: char, name: &str) -> GridSnapshot {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("pane_frame_style \"full\"")
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"NEEDLE on screen\r\n");
    yinz.wait_until("match and full-frame bars visible", |grid_snapshot| {
        grid_snapshot.contains("NEEDLE on screen")
            && grid_snapshot.tab_bar_contains(" Tab #1")
            && grid_snapshot.status_bar_appears()
    });
    enter_search_for_needle(&yinz);
    yinz.send_stdin(&keys::key(key));
    let indicator = format!("[{key}]");
    let snapshot = yinz.wait_until(&format!("{name} toggled on"), |grid| {
        grid.contains(&indicator)
    });
    yinz.quit();
    snapshot
}

fn search_to_upper_match(yinz: &TestSession) -> GridSnapshot {
    let terminal = claim_first_terminal_and_wait_for_prompt(yinz);
    for line in 1..=40 {
        let content = match line {
            5 => "line05 NEEDLE upper\r\n".to_string(),
            35 => "line35 NEEDLE lower\r\n".to_string(),
            other => format!("line{:02}\r\n", other),
        };
        terminal.output(content.as_bytes());
    }
    yinz.wait_until(
        "pane filled with the lower match visible",
        |grid_snapshot| {
            grid_snapshot.contains("NEEDLE lower") && !grid_snapshot.contains("NEEDLE upper")
        },
    );
    enter_search_for_needle(yinz);
    yinz.send_stdin(&keys::key('p'));
    yinz.send_stdin(&keys::key('p'));
    yinz.wait_until("upper match revealed by searching up", |grid_snapshot| {
        grid_snapshot.contains("NEEDLE upper")
            && grid_snapshot.contains("PgDn|PgUp")
            && grid_snapshot.contains("SCROLL 16/20")
    })
}

fn enter_search_mode(yinz: &TestSession) {
    yinz.send_stdin(&keys::ctrl('s'));
    yinz.send_stdin(&keys::key('s'));
    yinz.wait_until("search input mode active", |grid_snapshot| {
        grid_snapshot.contains("ENTERING SEARCH TERM")
    });
}

fn enter_search_for_needle(yinz: &TestSession) {
    enter_search_mode(yinz);
    yinz.send_stdin(b"NEEDLE");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("search navigation mode active", |grid_snapshot| {
        grid_snapshot.contains("PgDn|PgUp")
    });
}

#[test]
fn search_input_jumps_to_a_match() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    for line in 1..=40 {
        let content = if line == 5 {
            "line05 NEEDLE\r\n".to_string()
        } else {
            format!("line{:02}\r\n", line)
        };
        terminal.output(content.as_bytes());
    }
    yinz.wait_until("upper match initially off screen", |grid_snapshot| {
        grid_snapshot.contains("line40") && !grid_snapshot.contains("line05")
    });

    enter_search_mode(&yinz);
    // A partial term already jumps to the same match and scroll position. Observe
    // that intermediate frame so it cannot satisfy the final snapshot wait.
    yinz.send_stdin(b"NEED");
    yinz.wait_until("scrolled to the partial search term", |grid_snapshot| {
        grid_snapshot.contains("SEARCHING: NEED ")
            && grid_snapshot.contains("line05")
            && grid_snapshot.contains("ENTERING SEARCH TERM")
            && grid_snapshot.contains("SCROLL 16/20")
    });
    yinz.send_stdin(b"LE");

    let grid_snapshot = yinz.wait_until("scrolled to the complete typed match", |grid_snapshot| {
        grid_snapshot.contains("line05")
            && grid_snapshot.contains("SEARCHING: NEEDLE")
            && grid_snapshot.contains("ENTERING SEARCH TERM")
            && grid_snapshot.contains("SCROLL 16/20")
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn search_up_to_previous_match() {
    let mut yinz = start_yinz();
    let grid_snapshot = search_to_upper_match(&yinz);
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn search_down_to_next_match() {
    let mut yinz = start_yinz();
    search_to_upper_match(&yinz);
    yinz.send_stdin(&keys::key('n'));

    let grid_snapshot =
        yinz.wait_until("lower match revealed by searching down", |grid_snapshot| {
            grid_snapshot.contains("NEEDLE lower")
                && !grid_snapshot.contains("NEEDLE upper")
                && grid_snapshot.contains("SCROLL 6/20")
                && grid_snapshot.contains("PgDn|PgUp")
        });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn search_toggle_case_sensitivity() {
    let grid_snapshot = toggle_search_option('c', "case sensitivity");
    assert_snapshot!(normalized(&grid_snapshot));
}

#[test]
fn search_toggle_wrap() {
    let grid_snapshot = toggle_search_option('w', "wrap");
    assert_snapshot!(normalized(&grid_snapshot));
}

#[test]
fn search_toggle_whole_word() {
    let grid_snapshot = toggle_search_option('o', "whole word");
    assert_snapshot!(normalized(&grid_snapshot));
}
