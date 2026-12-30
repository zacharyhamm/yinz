/*
 *
 * NOTE: These tests are very heavy and are used as smoke tests just to verify the app is working
 * end-to-end. Avoid adding new ones, preferring instead to use the yinz-integration-tests module
 * it tests the app as a whole, only mocking the OS interaction parts
 *
 */
use insta::assert_snapshot;
use regex::Regex;
use yinz_types::pane_size::Size;

use super::remote_runner::{run_scenario, RemoteTerminal, Step};
use std::thread::sleep;
use std::time::Duration;

#[path = "unit/cases.rs"]
mod unit;

const QUIT: [u8; 1] = [17]; // ctrl-q
const ENTER: [u8; 1] = [13];
const PANE_MODE: [u8; 1] = [16]; // ctrl-p
const SPLIT_RIGHT_IN_PANE_MODE: &[u8] = b"r";

fn account_for_races_in_snapshot(snapshot: &str) -> String {
    // Until plugins become unselectable at layout time, their asynchronous startup
    // can briefly enable the BASE hint. Match its default and tmux key orders.
    let base =
        Regex::new(r"Alt (?:<\[\]>|\[\|SPACE\|Alt \]|\[\|Alt \]\|SPACE)  BASE \s*\n").unwrap();
    let snapshot = base.replace_all(snapshot, "\n");
    let eol_arrow = Regex::new(r"\s*\n").unwrap();
    let snapshot = eol_arrow.replace_all(&snapshot, "\n");
    // The wall clock changes on every run. Include its leading padding so normalizing a
    // single-digit day consumes the extra alignment space and preserves the line's width.
    let clock =
        Regex::new(r"(?m)( *\d{2}:\d{2}  [A-Z][a-z]{2} \d{1,2} [A-Z][a-z]{2})( *)$").unwrap();

    clock
        .replace_all(&snapshot, |captures: &regex::Captures| {
            format!(
                "{:>width$}{}",
                "00:00  Mon 01 Jan",
                &captures[2],
                width = captures[1].len()
            )
        })
        .into_owned()
}

const DEFAULT_SIZE: Size = Size {
    cols: 120,
    rows: 24,
};

fn first_pane_ready(terminal: &RemoteTerminal) -> bool {
    terminal.status_bar_appears()
        && terminal.cursor_position_is(2, 2)
        && terminal.snapshot_contains("Pane #1")
}

fn split_pane_ready(terminal: &RemoteTerminal) -> bool {
    terminal.cursor_position_is(62, 2)
        && terminal.status_bar_appears()
        && terminal.snapshot_contains("Pane #2")
}

const SPLIT_PANE: Step = Step {
    name: "Split pane to the right",
    instruction: |mut terminal| {
        if !first_pane_ready(&terminal) {
            return false;
        }
        terminal.send_key(&PANE_MODE);
        sleep(Duration::from_millis(100));
        terminal.send_key(SPLIT_RIGHT_IN_PANE_MODE);
        true
    },
};

const NAME_SPLIT_PANE: Step = Step {
    name: "Name the split pane",
    instruction: |terminal| {
        if !terminal.cursor_position_is(62, 2) || !terminal.status_bar_appears() {
            return false;
        }
        terminal.name_split_pane();
        true
    },
};

#[test]
#[ignore = "requires the Docker E2E fixture"]
fn starts_with_one_terminal() {
    let snapshot = run_scenario(
        DEFAULT_SIZE,
        None,
        &[Step {
            name: "Wait for app to load",
            instruction: |terminal| first_pane_ready(&terminal),
        }],
    );
    let last_snapshot = account_for_races_in_snapshot(&snapshot);
    assert_snapshot!(last_snapshot);
}

#[test]
#[ignore = "requires the Docker E2E fixture"]
fn typing_exit_closes_pane() {
    let snapshot = run_scenario(
        DEFAULT_SIZE,
        None,
        &[
            SPLIT_PANE,
            NAME_SPLIT_PANE,
            Step {
                name: "Type exit",
                instruction: |mut terminal| {
                    if !split_pane_ready(&terminal) {
                        return false;
                    }
                    for key in b"exit" {
                        terminal.send_key(&[*key]);
                        sleep(Duration::from_millis(100));
                    }
                    terminal.send_key(b"\n");
                    true
                },
            },
            Step {
                name: "Wait for pane to close",
                instruction: |terminal| first_pane_ready(&terminal),
            },
        ],
    );
    let last_snapshot = account_for_races_in_snapshot(&snapshot);
    assert_snapshot!(last_snapshot);
}

#[test]
#[ignore = "requires the Docker E2E fixture"]
fn resize_terminal_window() {
    let snapshot = run_scenario(
        DEFAULT_SIZE,
        None,
        &[
            SPLIT_PANE,
            NAME_SPLIT_PANE,
            Step {
                name: "Change terminal window size",
                instruction: |mut terminal| {
                    if !split_pane_ready(&terminal) {
                        return false;
                    }
                    terminal.change_size(100, 24);
                    true
                },
            },
            Step {
                name: "Wait for the terminal to resize and redraw",
                instruction: |terminal| {
                    terminal.cursor_position_is(52, 2)
                        && terminal.snapshot_contains("Ctrl +")
                        && terminal.snapshot_contains("Pane #1")
                        && terminal.snapshot_contains("Pane #2")
                },
            },
        ],
    );
    let last_snapshot = account_for_races_in_snapshot(&snapshot);
    assert_snapshot!(last_snapshot);
}

#[test]
#[ignore = "requires the Docker E2E fixture"]
fn quit_and_resurrect_session() {
    let snapshot = run_scenario(
        DEFAULT_SIZE,
        Some("layout_for_resurrection.kdl"),
        &[
            Step {
                name: "Wait for session to be serialized",
                instruction: |mut terminal| {
                    if !terminal.snapshot_contains("Waiting to run: top") {
                        return false;
                    }
                    sleep(Duration::from_secs(5)); // Wait for session serialization.
                    terminal.send_key(&QUIT);
                    true
                },
            },
            Step {
                name: "Confirm quitting the session",
                instruction: |mut terminal| {
                    if !terminal.snapshot_contains("Quit Yinz?") {
                        return false;
                    }
                    terminal.send_key(b"\t\r");
                    true
                },
            },
            Step {
                name: "Resurrect session by attaching",
                instruction: |mut terminal| {
                    if !terminal.snapshot_contains("Bye from Yinz!") {
                        return false;
                    }
                    terminal.attach_to_original_session();
                    true
                },
            },
            Step {
                name: "Wait for session to be resurrected",
                instruction: |terminal| {
                    terminal.snapshot_contains("(FLOATING PANES VISIBLE)")
                        && terminal.status_bar_appears()
                        && terminal.snapshot_contains("Tab #1")
                },
            },
        ],
    );
    let last_snapshot = account_for_races_in_snapshot(&snapshot);
    assert_snapshot!(last_snapshot);
}

#[test]
#[ignore = "requires the Docker E2E fixture"]
fn send_blocking_command_through_the_cli() {
    let snapshot = run_scenario(
        Size {
            cols: 150,
            ..DEFAULT_SIZE
        },
        None,
        &[
            Step {
                name: "Run blocking command through the CLI",
                instruction: |mut terminal| {
                    if !first_pane_ready(&terminal) {
                        return false;
                    }
                    sleep(Duration::from_millis(100));
                    terminal.send_blocking_command_through_the_cli("bash -c 'sleep 2 && exit 42'");
                    sleep(Duration::from_millis(100));
                    terminal.send_key(&ENTER);
                    sleep(Duration::from_millis(100));
                    true
                },
            },
            Step {
                name: "Wait for floating pane to appear",
                instruction: |terminal| {
                    if !terminal.snapshot_contains("PIN [ ]") {
                        return false;
                    }
                    // The command runs longer than the default one-second timeout.
                    sleep(Duration::from_secs(2));
                    true
                },
            },
            Step {
                name: "Wait for command to complete and verify exit status",
                instruction: |mut terminal| {
                    // Wait for the shell prompt before asking for the exit code.
                    if terminal.snapshot_contains("PIN [ ]")
                        || !terminal.snapshot_contains("$ \u{2588}")
                        || !terminal.status_bar_appears()
                    {
                        return false;
                    }
                    terminal.send_key(b"echo $?");
                    sleep(Duration::from_millis(100));
                    terminal.send_key(&ENTER);
                    sleep(Duration::from_millis(100));
                    true
                },
            },
            Step {
                name: "Verify the CLI returned the command's exit status",
                instruction: |terminal| {
                    terminal.snapshot_contains("Pane #1")
                        && terminal.snapshot_contains("echo $?")
                        && terminal.snapshot_contains("42")
                        && terminal.snapshot_contains("$ \u{2588}")
                        && terminal.status_bar_appears()
                },
            },
        ],
    );
    let last_snapshot = account_for_races_in_snapshot(&snapshot);
    assert_snapshot!(last_snapshot);
}
