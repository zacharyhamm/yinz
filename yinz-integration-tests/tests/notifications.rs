#![forbid(unsafe_code)]
#![cfg(unix)]

use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, start_yinz, FakePtyHandle, GridSnapshot,
    LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE,
};
use yinz_types::data::ListPanesResponse;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_id::PaneId;

const TOAST_TOP_LEFT_CORNER: &str = "╭";
const TOAST_BOTTOM_LEFT_CORNER: &str = "╰";

fn notify(yinz: &TestSession, text: &str) {
    let exit_code = yinz.run_cli_action(CliAction::Notify {
        pane_id: None,
        text: text.to_owned(),
    });
    assert_eq!(exit_code, 0, "notify exited cleanly");
}

fn label_terminal(yinz: &TestSession, id: u32, label: &str) -> FakePtyHandle {
    let pty = yinz.expect_pty_spawn_for(TerminalId::new(id));
    pty.output(format!("\x1b[6;1H{label}").as_bytes());
    pty
}

fn cursor_follows_label(snapshot: &GridSnapshot, label: &str) -> bool {
    snapshot.text.lines().enumerate().any(|(y, line)| {
        line.find(label).is_some_and(|x| {
            snapshot.cursor_is_at(col(line[..x].chars().count() + label.len()).row(y))
        })
    })
}

fn notify_target(yinz: &TestSession, target: &FakePtyHandle) {
    assert_eq!(
        yinz.run_cli_action(CliAction::Notify {
            pane_id: Some(target.terminal_id().get()),
            text: "Targeted notification".into(),
        }),
        0
    );
}

fn return_and_check_input(yinz: &TestSession, key: &[u8], origin: &FakePtyHandle, label: &str) {
    let start = origin.stdin_bytes().len();
    let marker = "notification-return-input";
    yinz.send_stdin(key);
    yinz.send_stdin(marker.as_bytes());
    origin.wait_for_stdin("the immediate input goes to the saved pane", |bytes| {
        bytes
            .get(start..)
            .is_some_and(|fresh| fresh.ends_with(marker.as_bytes()))
    });
    let echoed = format!("{label}{marker}");
    yinz.wait_until("the saved pane renders the input and cursor", |snapshot| {
        cursor_follows_label(snapshot, &echoed)
    });
}

#[test]
fn notification_return_same_tab() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
            notification_timeout 30
            keybinds {
                unbind "Alt u";
                normal { bind "Alt z" { ReturnFromNotification; }; }
            }
        "#,
        )
        .with_layout(LayoutInfo::Stringified(
            r#"
            layout {
                pane split_direction="vertical" {
                    pane name="Origin" focus=true
                    pane name="Destination"
                }
            }
        "#
            .into(),
        ))
        .start();
    let origin = label_terminal(&yinz, 0, "Origin prompt");
    let destination = label_terminal(&yinz, 1, "Destination prompt");
    yinz.wait_until("both panes are ready with the origin focused", |snapshot| {
        snapshot.contains("Destination prompt") && cursor_follows_label(snapshot, "Origin prompt")
    });
    notify_target(&yinz, &destination);
    yinz.wait_until("delivery leaves the origin focused", |snapshot| {
        snapshot.contains("Targeted notification")
            && snapshot.contains("Alt+a to activate")
            && cursor_follows_label(snapshot, "Origin prompt")
    });
    yinz.send_stdin(&keys::alt('a'));
    yinz.wait_until("activation focuses the destination", |snapshot| {
        cursor_follows_label(snapshot, "Destination prompt")
    });
    return_and_check_input(&yinz, &keys::alt('z'), &origin, "Origin prompt");
    yinz.quit();
}

#[test]
fn notification_return_leaves_rename_target_in_place() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_timeout 30\npane_frames true")
        .with_layout(LayoutInfo::Stringified(
            r#"
            layout {
                default_tab_template {
                    pane size=1 borderless=true { plugin location="tab-bar"; }
                    children
                    pane size=1 borderless=true { plugin location="status-bar"; }
                }
                tab name="Origin Tab" focus=true split_direction="vertical" {
                    pane name="Origin Pane" focus=true
                    pane
                }
                tab name="Destination Tab" split_direction="vertical" {
                    pane name="Destination Pane" focus=true
                    pane
                }
            }
            "#
            .into(),
        ))
        .start();
    let origin = label_terminal(&yinz, 0, "Origin prompt");
    let destination = label_terminal(&yinz, 2, "Destination prompt");
    let pane_names = |pane_id| {
        let (status, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: true,
            command: false,
            state: true,
            geometry: false,
            all: false,
            json: true,
        });
        assert_eq!(status, 0, "{json}");
        let entry = serde_json::from_str::<ListPanesResponse>(&json)
            .unwrap()
            .into_iter()
            .find(|entry| entry.pane_info.id == PaneId::Terminal(pane_id))
            .unwrap();
        (entry.tab_name, entry.pane_info.title)
    };
    let origin_names = pane_names(origin.terminal_id());
    let destination_names = pane_names(destination.terminal_id());
    assert_eq!(origin_names, ("Origin Tab".into(), "Origin Pane".into()));
    assert_eq!(
        destination_names,
        ("Destination Tab".into(), "Destination Pane".into())
    );

    for tab_rename in [true, false] {
        yinz.wait_until("the origin is focused", |grid| {
            cursor_follows_label(grid, "Origin prompt")
        });
        notify_target(&yinz, &destination);
        yinz.wait_until("the new notification can be activated", |grid| {
            grid.contains("Targeted notification") && grid.contains("Alt+a to activate")
        });
        yinz.send_stdin(&keys::alt('a'));
        yinz.wait_until("the destination is focused", |grid| {
            cursor_follows_label(grid, "Destination prompt")
        });
        let (mode, rename) = if tab_rename { ('t', b"r") } else { ('p', b"c") };
        yinz.send_stdin(&keys::ctrl(mode));
        yinz.send_stdin(rename);
        yinz.send_stdin(b"Temporary");
        let mode_label = if tab_rename {
            "RENAMING TAB"
        } else {
            "RENAMING PANE"
        };
        yinz.wait_until("the new name is being edited", |grid| {
            grid.contains("Temporary") && grid.contains(mode_label)
        });
        yinz.send_stdin(&keys::alt('u'));
        yinz.send_stdin(b"append");
        yinz.wait_until("the edit renders its suffix", |grid| {
            grid.contains("append")
        });
        let (tab, pane) = pane_names(destination.terminal_id());
        if tab_rename {
            assert_eq!(tab, "Temporaryappend");
            assert_eq!(pane, "Destination Pane");
        } else {
            assert_eq!(tab, destination_names.0);
            assert_eq!(pane, "Temporaryappend");
        }
        yinz.send_stdin(&keys::ESC);
        yinz.wait_until("Escape restores the destination name and focus", |grid| {
            !grid.contains("Temporary") && cursor_follows_label(grid, "Destination prompt")
        });
        assert_eq!(pane_names(destination.terminal_id()), destination_names);
        assert_eq!(pane_names(origin.terminal_id()), origin_names);
        yinz.send_stdin(&keys::alt('u'));
        yinz.wait_until("the return chord still finds the saved origin", |grid| {
            cursor_follows_label(grid, "Origin prompt")
        });
        // Esc canceled the edit back to Tab or Pane mode. Restore Normal for the next edit.
        yinz.send_stdin(&keys::ctrl(mode));
    }
    yinz.quit();
}

#[test]
fn notification_return_cross_tab() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_timeout 30")
        .with_layout(LayoutInfo::Stringified(
            r#"
            layout {
                tab name="Origin tab" focus=true split_direction="vertical" {
                    pane name="Before delivery" focus=true
                    pane name="Saved origin"
                }
                tab name="Destination tab" {
                    pane name="Destination"
                }
            }
        "#
            .into(),
        ))
        .start();
    label_terminal(&yinz, 0, "First prompt");
    let origin = label_terminal(&yinz, 1, "Saved prompt");
    let destination = label_terminal(&yinz, 2, "Destination prompt");
    yinz.wait_until("the first pane is focused", |snapshot| {
        snapshot.contains("Saved prompt") && cursor_follows_label(snapshot, "First prompt")
    });
    notify_target(&yinz, &destination);
    yinz.wait_until("delivery leaves the first pane focused", |snapshot| {
        snapshot.contains("Targeted notification")
            && snapshot.contains("Alt+a to activate")
            && cursor_follows_label(snapshot, "First prompt")
    });
    yinz.send_stdin(&keys::alt('l'));
    yinz.wait_until("another pane takes focus before activation", |snapshot| {
        cursor_follows_label(snapshot, "Saved prompt")
    });
    yinz.send_stdin(&keys::alt('a'));
    yinz.wait_until("activation focuses the other tab", |snapshot| {
        cursor_follows_label(snapshot, "Destination prompt")
    });

    yinz.send_stdin(&keys::ctrl('t'));
    yinz.send_stdin(b"1");
    yinz.wait_until(
        "normal tab navigation revisits the origin tab",
        |snapshot| cursor_follows_label(snapshot, "Saved prompt"),
    );
    yinz.send_stdin(&keys::alt('h'));
    yinz.wait_until("the origin tab now remembers the first pane", |snapshot| {
        cursor_follows_label(snapshot, "First prompt")
    });
    yinz.send_stdin(&keys::ctrl('t'));
    yinz.send_stdin(b"2");
    yinz.wait_until(
        "normal tab navigation revisits the destination",
        |snapshot| cursor_follows_label(snapshot, "Destination prompt"),
    );
    return_and_check_input(&yinz, &keys::alt('u'), &origin, "Saved prompt");
    yinz.quit();
}

fn scroll_offset_is(grid: &GridSnapshot, pane: &str, offset: usize) -> bool {
    grid.text.lines().any(|line| {
        line.contains(pane)
            && line
                .split_once("SCROLL:")
                .is_some_and(|(_, value)| value.trim_start().starts_with(&format!("{offset}/")))
    })
}

#[test]
fn notification_return_cross_tab_uses_saved_pane_scroll_mode() {
    for origin_scrolled in [false, true] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config("notification_timeout 30")
            .with_layout(LayoutInfo::Stringified(
                r#"
                layout {
                    default_tab_template {
                        children
                        pane size=1 borderless=true { plugin location="status-bar"; }
                    }
                    tab name="Origin tab" focus=true split_direction="vertical" {
                        pane name="Saved pane" focus=true
                        pane name="Remembered pane"
                    }
                    tab name="Target tab" { pane name="Target pane"; }
                }
            "#
                .into(),
            ))
            .start();
        let origin = label_terminal(&yinz, 0, "Saved prompt");
        let remembered = label_terminal(&yinz, 1, "Remembered prompt");
        let target = label_terminal(&yinz, 2, "Target prompt");
        let (scroll_pty, pane, prompt) = if origin_scrolled {
            (&origin, "Saved pane", "Saved prompt")
        } else {
            (&remembered, "Remembered pane", "Remembered prompt")
        };
        let scroll_and_leave_mode = || {
            let mut history = "history\r\n".repeat(50);
            history.push_str(prompt);
            scroll_pty.output(history.as_bytes());
            yinz.wait_until("scrollback is present at the focused pane", |grid| {
                grid.contains("history") && cursor_follows_label(grid, prompt)
            });
            yinz.send_stdin(&keys::ctrl('s'));
            yinz.send_stdin(b"k");
            yinz.wait_until("the focused pane is scrolled one line", |grid| {
                grid.contains("PgDn|PgUp") && scroll_offset_is(grid, pane, 1)
            });
            yinz.send_stdin(b"\x1b");
            yinz.wait_until("Normal mode preserves the scroll position", |grid| {
                grid.status_bar_appears() && scroll_offset_is(grid, pane, 1)
            });
        };
        yinz.wait_until("the saved pane starts focused in Normal mode", |grid| {
            grid.status_bar_appears() && cursor_follows_label(grid, "Saved prompt")
        });
        if origin_scrolled {
            scroll_and_leave_mode();
        }
        notify_target(&yinz, &target);
        yinz.wait_until("the other tab's notification is ready", |grid| {
            grid.contains("Alt+a to activate")
        });
        yinz.send_stdin(&keys::alt('a'));
        yinz.wait_until("activation leaves focus in the target tab", |grid| {
            grid.status_bar_appears() && cursor_follows_label(grid, "Target prompt")
        });
        yinz.send_stdin(&keys::ctrl('t'));
        yinz.send_stdin(b"1");
        yinz.wait_until("the origin tab is visible again", |grid| {
            grid.contains("Remembered prompt")
                && (!origin_scrolled || scroll_offset_is(grid, "Saved pane", 1))
        });
        yinz.send_stdin(&keys::alt('l'));
        yinz.wait_until(
            "ordinary focus changes the origin tab's remembered pane",
            |grid| grid.status_bar_appears() && cursor_follows_label(grid, "Remembered prompt"),
        );
        if !origin_scrolled {
            scroll_and_leave_mode();
        }
        yinz.send_stdin(&keys::ctrl('t'));
        yinz.send_stdin(b"2");
        yinz.wait_until("the target tab has settled in Normal mode", |grid| {
            grid.status_bar_appears() && cursor_follows_label(grid, "Target prompt")
        });

        yinz.send_stdin(&keys::alt('u'));
        if origin_scrolled {
            yinz.wait_until("return restores the saved pane's Scroll mode", |grid| {
                grid.contains("PgDn|PgUp") && scroll_offset_is(grid, "Saved pane", 1)
            });
            let start = origin.stdin_bytes();
            yinz.send_stdin(b"k");
            yinz.wait_until("the next key scrolls the saved pane", |grid| {
                scroll_offset_is(grid, "Saved pane", 2)
            });
            assert_eq!(origin.stdin_bytes(), start);
        } else {
            yinz.wait_until("return restores the saved pane in Normal mode", |grid| {
                grid.status_bar_appears() && cursor_follows_label(grid, "Saved prompt")
            });
            let start = origin.stdin_bytes().len();
            yinz.send_stdin(b"normal-input");
            origin.wait_for_stdin(
                "Normal input reaches the saved pane after return",
                |bytes| {
                    bytes
                        .get(start..)
                        .is_some_and(|fresh| fresh.ends_with(b"normal-input"))
                },
            );
        }
        yinz.quit();
    }
}

/// Wait for `expected` toasts, then report the row each one's top border sits on, top-to-bottom.
fn toast_border_rows(yinz: &TestSession, what: &str, expected: usize) -> Vec<usize> {
    wait_for_toasts(yinz, what, expected).0
}

const TOAST_TOP_RIGHT_CORNER: &str = "\u{256e}";
const TOAST_BOTTOM_RIGHT_CORNER: &str = "\u{256f}";

/// The `(top border rows, bottom border rows)` of the toasts on screen once there are `expected` of
/// them and they have stopped moving. Both are top-to-bottom, so a toast's own height is the
/// difference between the two at the same index - which is worth asking now that toasts are not all
/// the same height.
///
/// "Stopped moving" is asserted on the *content* rather than waited out on a timer. A mid-animation
/// stack is observably different from a settled one in two ways, both of which fall straight out of
/// how the animation works:
///
/// - **Not fully revealed.** The slide is a column clip that pins the edge nearest the anchored
///   corner, so a partly-revealed right-anchored toast has no `\u{256d}` and a left-anchored one has
///   no `\u{256e}`. Counting all four corners catches either anchor.
/// - **Not contiguous.** The stack has a gap or an overlap for exactly as long as a survivor is
///   gliding into its new slot; closing that gap *is* the animation.
///
/// This deliberately replaces a `sleep` tied to the animation's own constants. A stability
/// predicate ("the layout stopped changing") would be the wrong tool - it can read as settled on a
/// spurious wake against an unchanged snapshot - but neither of the properties above can be true
/// mid-animation, so there is nothing to race.
fn wait_for_toasts(yinz: &TestSession, what: &str, expected: usize) -> (Vec<usize>, Vec<usize>) {
    let rows_with =
        |grid_snapshot: &yinz_integration_tests::GridSnapshot, marker: &str| -> Vec<usize> {
            grid_snapshot
                .lines()
                .iter()
                .enumerate()
                .filter(|(_, line)| line.contains(marker))
                .map(|(row, _)| row)
                .collect()
        };
    let snapshot = yinz.wait_until(what, |grid_snapshot| {
        let tops = rows_with(grid_snapshot, TOAST_TOP_LEFT_CORNER);
        let bottoms = rows_with(grid_snapshot, TOAST_BOTTOM_LEFT_CORNER);
        tops.len() == expected
            && bottoms.len() == expected
            && rows_with(grid_snapshot, TOAST_TOP_RIGHT_CORNER).len() == expected
            && rows_with(grid_snapshot, TOAST_BOTTOM_RIGHT_CORNER).len() == expected
            && stack_is_contiguous(&tops, &bottoms)
    });
    (
        rows_with(&snapshot, TOAST_TOP_LEFT_CORNER),
        rows_with(&snapshot, TOAST_BOTTOM_LEFT_CORNER),
    )
}

/// Whether `grid_snapshot` shows a toast that has finished sliding in.
///
/// The slide is a column clip that pins the edge nearest the anchored corner, so a right-anchored
/// toast draws its text before it draws its left border. A test that waits only for the text and
/// then looks for `\u{256d}` is racing the reveal - it has to wait for the far edge too.
fn a_toast_is_fully_revealed(grid_snapshot: &yinz_integration_tests::GridSnapshot) -> bool {
    [
        TOAST_TOP_LEFT_CORNER,
        TOAST_TOP_RIGHT_CORNER,
        TOAST_BOTTOM_LEFT_CORNER,
        TOAST_BOTTOM_RIGHT_CORNER,
    ]
    .iter()
    .all(|corner| grid_snapshot.contains(corner))
}

/// Whether the stack has neither a gap nor an overlap: every toast's bottom border is the row
/// immediately above the next one's top border. A stack mid-glide has one or the other.
fn stack_is_contiguous(tops: &[usize], bottoms: &[usize]) -> bool {
    tops.windows(2).zip(bottoms).all(|(pair, bottom)| {
        let [_, next_top] = pair else {
            return true;
        };
        *bottom + 1 == *next_top
    })
}

#[test]
fn notification_appears_top_right_and_dismisses_itself() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 1")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "build finished");

    let snapshot = yinz.wait_until("notification is drawn", |grid_snapshot| {
        grid_snapshot.contains("build finished")
    });
    let toast_row = snapshot
        .lines()
        .iter()
        .position(|line| line.contains("build finished"))
        .expect("notification text is on screen");
    let toast_line = &snapshot.lines()[toast_row];
    let text_column = toast_line.find("build finished").unwrap();
    assert!(
        text_column > TERMINAL_SIZE.cols / 2,
        "top-right notification should sit in the right half, was at column {} of {:?}",
        text_column,
        toast_line
    );

    yinz.wait_until("notification dismisses itself", |grid_snapshot| {
        !grid_snapshot.contains("build finished")
            && !grid_snapshot.contains(TOAST_TOP_LEFT_CORNER)
            // whatever the toast covered has been repainted
            && grid_snapshot.status_bar_appears()
    });

    yinz.quit();
}

#[test]
fn alt_a_dismisses_newest_first_and_shares_consumption_between_clients() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    notify(&yinz, "older pending");
    notify(&yinz, "newer pending");
    wait_for_toasts(&yinz, "both pending toasts are settled", 2);
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("second client sees the activation stack", |grid| {
        grid.contains("older pending") && grid.contains("newer pending")
    });

    yinz.send_stdin(&keys::alt('a'));
    other.wait_until(
        "hint transfers to the older toast for both clients",
        |grid| {
            grid.contains("older pending")
                && grid.contains("Alt+a to dismiss")
                && !grid.contains("newer pending")
        },
    );
    other.send_stdin(&keys::alt('a'));
    yinz.wait_until("second client consumes the remaining toast", |grid| {
        !grid.contains("older pending")
            && !grid.contains("newer pending")
            && !grid.contains("Alt+a to dismiss")
    });
    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(&keys::key('n'));
    yinz.wait_until("consumed notifications remain in history", |grid| {
        grid.contains("older pending") && grid.contains("newer pending")
    });
    other.quit();
    yinz.quit();
}

#[test]
fn notifications_stack_downwards_from_a_top_corner() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-left\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "first");
    let first = toast_border_rows(&yinz, "one notification is drawn", 1);
    notify(&yinz, "second");
    let both = toast_border_rows(&yinz, "two notifications are drawn", 2);

    assert_eq!(
        both[0], first[0],
        "the newest toast takes the corner, pushing the older one away from it"
    );
    assert!(
        both[1] > both[0],
        "a top-anchored stack grows downwards, got rows {:?}",
        both
    );

    let snapshot = yinz.wait_until("both messages visible", |grid_snapshot| {
        grid_snapshot.contains("first") && grid_snapshot.contains("second")
    });
    assert_eq!(
        snapshot
            .lines()
            .iter()
            .filter(|line| line.contains("Alt+a to dismiss"))
            .count(),
        1
    );
    let newest_row = snapshot
        .lines()
        .iter()
        .position(|line| line.contains("second"))
        .unwrap();
    let oldest_row = snapshot
        .lines()
        .iter()
        .position(|line| line.contains("first"))
        .unwrap();
    assert!(
        newest_row < oldest_row,
        "the newest notification sits nearest the corner"
    );

    yinz.quit();
}

#[test]
fn notifications_stack_upwards_from_a_bottom_corner() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"bottom-right\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "first");
    let first = toast_border_rows(&yinz, "one notification is drawn", 1);
    notify(&yinz, "second");
    let both = toast_border_rows(&yinz, "two notifications are drawn", 2);

    // rows come back top-to-bottom, so the corner-most toast is the *last* one here
    assert_eq!(
        both[1], first[0],
        "the newest toast takes the corner, pushing the older one away from it"
    );
    assert!(
        both[0] < both[1],
        "a bottom-anchored stack grows upwards, got rows {:?}",
        both
    );

    yinz.quit();
}

#[test]
fn notification_paints_over_a_floating_pane() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    // a floating pane covers most of the viewport, including the top-right corner
    let exit_code = yinz.run_cli_action(CliAction::NewPane {
        direction: None,
        command: vec![],
        remote_host: None,

        plugin: None,
        cwd: None,
        floating: true,
        in_place: false,
        stacked: false,
        name: None,
        close_on_exit: false,
        start_suspended: false,
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        x: Some("0".to_owned()),
        y: Some("0".to_owned()),
        width: Some("100%".to_owned()),
        height: Some("100%".to_owned()),
        pinned: None,
        overlay: None,
        modal: None,
        no_focus: false,
        tab_id: None,
        close_replaced_pane: false,
        pane_id: None,
        blocking: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        unblock_condition: None,
        near_current_pane: false,
        borderless: None,
    });
    assert_eq!(exit_code, 0, "new floating pane exited cleanly");
    let floating = yinz.expect_pty_spawn();
    floating.output(b"$ ");

    notify(&yinz, "over the float");
    yinz.wait_until(
        "notification is not clipped behind the floating pane",
        |grid_snapshot| grid_snapshot.contains("over the float"),
    );

    yinz.quit();
}

#[test]
fn notification_survives_a_tab_switch_without_leaving_residue() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let exit_code = yinz.run_cli_action(CliAction::NewTab {
        name: None,
        layout: None,
        layout_string: None,
        layout_dir: None,
        cwd: None,
        initial_command: vec![],
        initial_plugin: None,
        close_on_exit: false,
        start_suspended: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        no_focus: false,
    });
    assert_eq!(exit_code, 0, "new-tab exited cleanly");
    let second_tab_terminal = yinz.expect_pty_spawn();
    second_tab_terminal.output(b"$ ");
    yinz.wait_until("second tab is up", |grid_snapshot| {
        grid_snapshot.contains("Tab #2")
    });

    notify(&yinz, "still here");
    yinz.wait_until("notification drawn on the second tab", |grid_snapshot| {
        grid_snapshot.contains("still here")
    });

    let exit_code = yinz.run_cli_action(CliAction::GoToPreviousTab);
    assert_eq!(exit_code, 0, "go-to-previous-tab exited cleanly");
    yinz.wait_until(
        "notification follows the client to the first tab",
        |grid_snapshot| grid_snapshot.contains("Tab #1") && grid_snapshot.contains("still here"),
    );

    yinz.quit();
}

#[test]
fn notification_through_a_keybinding() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
notification_timeout 30
keybinds {
    normal {
        bind "Ctrl y" { Notify "from a keybinding"; }
    }
}
"#,
        )
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&[0x19]); // Ctrl-y
    yinz.wait_until("notification drawn from the keybinding", |grid_snapshot| {
        grid_snapshot.contains("from a keybinding")
    });

    yinz.quit();
}

#[test]
fn notification_browser_keeps_dismissed_session_history() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_timeout 1")
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_for_app_load();
    yinz.wait_until("shell ready", |grid_snapshot| grid_snapshot.contains("$ "));

    notify(&yinz, "history first");
    let newest = format!("{} detail tail", "newest ".repeat(20));
    notify(&yinz, &newest);
    yinz.wait_until("newest notification appears", |grid_snapshot| {
        grid_snapshot.contains("newest")
    });
    yinz.wait_until("notifications dismiss", |grid_snapshot| {
        !grid_snapshot.contains("history first") && !grid_snapshot.contains("newest")
    });

    yinz.send_stdin(b"\x1b[112;7u");
    yinz.wait_until("command palette opens", |grid_snapshot| {
        grid_snapshot.contains("Do · Project:")
    });
    yinz.send_stdin("Notifications…".as_bytes());
    yinz.wait_until("notification action is ready", |grid_snapshot| {
        grid_snapshot.contains("› Notifications…")
    });
    yinz.send_stdin(&keys::ENTER);
    let list = yinz.wait_until("notification history opens", |grid_snapshot| {
        grid_snapshot.contains("Received") && grid_snapshot.contains("history first")
    });
    let newest_row = list
        .lines()
        .iter()
        .position(|line| line.contains("newest"))
        .expect("newest notification is listed");
    let oldest_row = list
        .lines()
        .iter()
        .position(|line| line.contains("history first"))
        .expect("oldest notification is listed");
    assert!(
        newest_row < oldest_row,
        "newest notification should be first"
    );
    assert!(list.contains("…"), "the list truncates long notifications");

    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("full notification opens", |grid_snapshot| {
        grid_snapshot.contains("detail tail")
    });

    yinz.quit();
}

#[test]
fn session_palette_notifications_refresh_on_each_visit() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_timeout 1")
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_for_app_load();
    yinz.wait_until("shell ready", |grid_snapshot| grid_snapshot.contains("$ "));

    for message in ["first visit", "second visit"] {
        notify(&yinz, message);
        yinz.wait_until("toast appears", |snapshot| snapshot.contains(message));
        yinz.wait_until("toast dismisses", |snapshot| !snapshot.contains(message));
        yinz.send_stdin(b"\x1b[112;7u");
        yinz.wait_until("command palette opens", |snapshot| {
            snapshot.contains("Do · Project:") && snapshot.contains("│> █")
        });
        yinz.send_stdin("Notifications…".as_bytes());
        yinz.wait_until("notification action is ready", |snapshot| {
            snapshot.contains("› Notifications…")
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("notifications refresh on entry", |snapshot| {
            snapshot.contains("Received") && snapshot.contains(message)
        });
        yinz.send_stdin(b"\x1b[112;7u");
        yinz.wait_until("command palette closes", |snapshot| {
            !snapshot.contains(message) && snapshot.status_bar_appears()
        });
    }
    yinz.quit();
}

/// Notifications mode lists the session's notifications where the toasts render, and keeps them
/// actionable after the toasts have timed out.
#[test]
fn notifications_mode_browses_dismissed_toasts_in_place() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 1")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "browse older");
    let newest = format!("{} detail tail", "newest ".repeat(20));
    notify(&yinz, &newest);
    yinz.wait_until("the newest toast appears", |grid_snapshot| {
        grid_snapshot.contains("newest")
    });
    yinz.wait_until("the toasts dismiss", |grid_snapshot| {
        !grid_snapshot.contains("browse older") && !grid_snapshot.contains("newest")
    });

    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(&keys::key('n'));
    let list = yinz.wait_until("the browser lists both notifications", |grid_snapshot| {
        grid_snapshot.contains("browse older") && grid_snapshot.contains("newest")
    });
    let row_of = |text: &str| {
        list.lines()
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("{text:?} is listed"))
    };
    assert!(
        row_of("newest") < row_of("browse older"),
        "the newest notification sits nearest the top corner"
    );
    let text_column = list.lines()[row_of("browse older")]
        .find("browse older")
        .unwrap();
    assert!(
        text_column > TERMINAL_SIZE.cols / 2,
        "the list renders where the top-right toasts do"
    );
    assert!(
        !list.contains("detail tail"),
        "a long notification is elided in the list"
    );

    yinz.send_stdin(&keys::SPACE);
    yinz.wait_until(
        "the selected notification shows its full text",
        |grid_snapshot| grid_snapshot.contains("detail tail"),
    );

    yinz.send_stdin(&keys::key('j'));
    yinz.wait_until("moving collapses the entry it left", |grid_snapshot| {
        !grid_snapshot.contains("detail tail") && grid_snapshot.contains("browse older")
    });

    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("activating leaves the mode", |grid_snapshot| {
        !grid_snapshot.contains("browse older")
            && !grid_snapshot.contains("newest")
            && grid_snapshot.status_bar_appears()
    });

    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(&keys::key('n'));
    yinz.wait_until(
        "the browser reopens with activated history",
        |grid_snapshot| grid_snapshot.contains("newest") && grid_snapshot.contains("browse older"),
    );

    yinz.send_stdin(&keys::alt('a'));
    yinz.wait_until(
        "Alt+A leaves browsing with no pending entries",
        |grid_snapshot| {
            !grid_snapshot.contains("newest")
                && !grid_snapshot.contains("browse older")
                && grid_snapshot.status_bar_appears()
        },
    );
    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(&keys::key('n'));
    yinz.wait_until("Alt+A preserves notification history", |grid_snapshot| {
        grid_snapshot.contains("newest") && grid_snapshot.contains("browse older")
    });

    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("Esc leaves the mode", |grid_snapshot| {
        !grid_snapshot.contains("newest")
            && !grid_snapshot.contains("browse older")
            && grid_snapshot.status_bar_appears()
    });

    yinz.quit();
}

/// Text wraps into a taller box now, so it takes a message past the row cap - not merely past one
/// row - to reach the ellipsis.
#[test]
fn notification_text_past_the_row_cap_is_truncated_rather_than_overflowing() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let mut message =
        "this notification message is far longer than any toast box has room to show ".repeat(7);
    message.push_str("and this tail is well past the last row");

    notify(&yinz, &message);

    let snapshot = yinz.wait_until("truncated notification is drawn", |grid_snapshot| {
        grid_snapshot.contains("…") && a_toast_is_fully_revealed(grid_snapshot)
    });
    assert!(
        !snapshot.contains("well past the last row"),
        "the tail should have been truncated away, got {}",
        snapshot
    );
    for line in snapshot.lines() {
        assert!(
            line.chars().count() <= TERMINAL_SIZE.cols,
            "notification must not overflow the viewport width: {:?}",
            line
        );
    }

    yinz.quit();
}

#[test]
fn multi_line_notification_text_wraps_into_a_taller_box() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "agent needs confirmation\n  pane_id: 3");

    let snapshot = yinz.wait_until("both rows of the message are drawn", |grid_snapshot| {
        grid_snapshot.contains("agent needs confirmation")
            && grid_snapshot.contains("pane_id: 3")
            && a_toast_is_fully_revealed(grid_snapshot)
    });
    let lines = snapshot.lines();
    let top = lines
        .iter()
        .position(|line| line.contains(TOAST_TOP_LEFT_CORNER))
        .expect("a toast is drawn");
    let bottom = lines
        .iter()
        .position(|line| line.contains(TOAST_BOTTOM_LEFT_CORNER))
        .expect("the toast is closed");

    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains(TOAST_TOP_LEFT_CORNER))
            .count(),
        1,
        "one taller box, not one box per line, got {}",
        snapshot
    );
    assert_eq!(bottom - top, 4, "two message rows and the dismissal footer");
    assert!(lines[top + 3].contains("Alt+a to dismiss"));
    assert!(lines[top + 1].contains("agent needs confirmation"));
    assert!(
        lines[top + 2].contains("  pane_id: 3"),
        "the indentation survives, got {:?}",
        lines[top + 2]
    );

    yinz.quit();
}

#[test]
fn a_taller_toast_pushes_the_next_one_further_from_the_corner() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-left\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "short");
    let first = toast_border_rows(&yinz, "one notification is drawn", 1);
    notify(&yinz, "one\ntwo\nthree");
    let both = toast_border_rows(&yinz, "two notifications are drawn", 2);

    assert_eq!(both[0], first[0], "the newest toast takes the corner");
    assert_eq!(
        both[1] - both[0],
        6,
        "the older toast starts below the message and footer, got {:?}",
        both
    );

    yinz.quit();
}

/// The case the stacking maths is easiest to get wrong: growing upwards, a toast is placed by its
/// bottom edge, so a taller one must not hang off the end of the viewport.
#[test]
fn a_tall_toast_at_a_bottom_corner_still_ends_on_the_last_viewport_row() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"bottom-right\"\nnotification_timeout 30")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "short");
    let (_, short_bottoms) = wait_for_toasts(&yinz, "one notification is drawn", 1);

    notify(&yinz, "one\ntwo\nthree");
    let (tops, bottoms) = wait_for_toasts(&yinz, "two notifications are drawn", 2);

    let newest_bottom = *bottoms
        .last()
        .expect("the newest toast is nearest the corner");
    assert_eq!(
        newest_bottom, short_bottoms[0],
        "the tall toast ends on the row the short one ended on, got {:?}",
        bottoms
    );
    assert_eq!(
        newest_bottom - tops[1],
        5,
        "the three message rows and footer fit inside the borders, got tops {:?} bottoms {:?}",
        tops,
        bottoms
    );

    yinz.quit();
}

/// A toast repaints itself on every frame of its slide, and on those frames nothing underneath it
/// is dirty - so the frame's only content is the toast's own chunks, each preceded by an absolute
/// goto. The cursor used to be left at the end of the last one, blinking in the bottom-right of the
/// box, because the frame decided it had nothing to re-place and emitted no goto at all.
#[test]
fn a_notification_does_not_steal_the_cursor() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("notification_position \"top-right\"\nnotification_timeout 30")
        .start();
    // asserts the prompt's cursor is at col(2).row(2) to begin with
    claim_first_terminal_and_wait_for_prompt(&yinz);

    notify(&yinz, "build finished");

    // the toast settles and the animation clock stops, so a frame that misplaced the cursor is
    // the last word on where it is - nothing comes along afterwards to correct it
    yinz.wait_until(
        "toast is up and the cursor stayed on the prompt",
        |snapshot| {
            a_toast_is_fully_revealed(snapshot)
                && snapshot.contains("build finished")
                && snapshot.cursor_is_at(col(2).row(2))
        },
    );

    yinz.quit();
}

#[test]
fn a_shared_external_fixture_notification_policy_and_independent_observer_survive_detach() {
    use yinz_integration_tests::LayoutInfo;
    let dir = tempfile::tempdir().unwrap();
    let policy = yinz_test_support::stage_sdk_peer(dir.path(), "policy", "");
    let observer = yinz_test_support::stage_sdk_peer(
        dir.path(),
        "observer",
        r#"pane
permissions "ReadApplicationState""#,
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(dir.path().to_owned())
        .with_config(&format!("load_plugins clear-defaults=true {{}}\nhost_notification_protocol \"osc99\"\nhooks {{ notification \"file:{}\"; }}", policy.display()))
        .with_layout(LayoutInfo::Stringified(format!("layout {{ pane {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}", observer.display())))
        .start();
    yinz.wait_until("observer subscribed", |grid| {
        grid.contains("observer ready")
    });
    notify(&yinz, "first");
    yinz.wait_until(
        "rewritten outcome reached the independent observer",
        |grid| grid.contains("first:decision-1:Both"),
    );
    yinz.wait_until_raw_output("rewritten desktop notification", |raw| {
        String::from_utf8_lossy(raw).contains("i=yinz-notification-0")
    });
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("second client shares observer state", |grid| {
        grid.contains("first:decision-1:Both")
    });
    notify(&yinz, "hide");
    other.wait_until("one suppression decision across both clients", |grid| {
        grid.contains("hide:suppressed:Toast")
    });
    notify(&yinz, "desktop");
    yinz.wait_until("desktop-only outcome is recorded", |grid| {
        grid.contains("desktop:decision-3:Desktop")
    });
    other.quit();
    yinz.detach_main_client();
    notify(&yinz, "detached");
    let reattached = yinz.attach_client(TERMINAL_SIZE);
    reattached.wait_until(
        "the retained policy and observer handled the detached arrival",
        |grid| grid.contains("detached:decision-4:Both"),
    );
    assert!(
        !String::from_utf8_lossy(&reattached.raw_bytes()).contains("i=yinz-notification-3"),
        "desktop deliveries are not replayed on attach"
    );
    reattached.quit();
    yinz.quit();
}

/// The client detaches between a palette action's two steps, leaving another client or nobody.
#[test]
fn external_fixture_palette_work_that_closed_early_finishes_after_its_client_detaches() {
    use yinz_integration_tests::keys;
    for accompanied in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let policy = yinz_test_support::stage_sdk_peer(dir.path(), "policy", "");
        let observer = yinz_test_support::stage_sdk_peer(
            dir.path(),
            "observer",
            r#"pane
permissions "ReadApplicationState""#,
        );
        let saver = yinz_test_support::stage_sdk_peer(
            dir.path(),
            "save-then-launch",
            r#"permissions "ReadApplicationState" "RunCommands""#,
        );
        let gate = saver.join("gate");
        nix::unistd::mkfifo(&gate, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(dir.path().to_owned())
            .with_config(&format!(
                "load_plugins clear-defaults=true {{ \"file:{}\" {{ shared true; }}; }}\nhooks {{ notification \"file:{}\"; }}",
                saver.display(),
                policy.display()
            ))
            .with_layout(LayoutInfo::Stringified(format!(
                "layout {{ pane {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",
                observer.display()
            )))
            .start();
        yinz.wait_until("observer subscribed", |grid| {
            grid.contains("observer ready")
        });
        yinz.send_stdin(b"\x1b[112;7u");
        yinz.send_stdin(b"Save then");
        yinz.wait_until("the shared action is offered", |grid| {
            grid.contains("› Save then launch")
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("the action closed the palette", |grid| {
            !grid.contains("Save then")
        });
        let other = accompanied.then(|| {
            let client = yinz.attach_client(TERMINAL_SIZE);
            client.wait_until("the other client is attached", |grid| {
                grid.contains("observer ready")
            });
            client
        });
        yinz.detach_main_client();
        // The writer waits for the command to open its end, so the first step is still running.
        std::fs::write(&gate, "Saved").unwrap();
        let agent = yinz.expect_pty_spawn();
        let client = other.unwrap_or_else(|| yinz.attach_client(TERMINAL_SIZE));
        client.wait_until("the completion names the pane it launched", |grid| {
            grid.contains(&format!(
                "Saved then {{\"Terminal\":{}}}:decision-1:Both",
                agent.terminal_id()
            ))
        });
        client.quit();
        yinz.quit();
    }
}

#[test]
fn missing_failed_and_unresponsive_external_fixture_policies_deliver_original_notifications() {
    for mode in ["missing", "failed", "unresponsive"] {
        let directory = tempfile::tempdir().unwrap();
        let policy = if mode == "missing" {
            directory.path().join("missing/plugin.kdl")
        } else {
            yinz_test_support::stage_sdk_peer(directory.path(), mode, "")
        };
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config(&format!(
                "load_plugins clear-defaults=true {{}}\nhooks {{ notification \"file:{}\"; }}",
                policy.display()
            ))
            .start();
        claim_first_terminal_and_wait_for_prompt(&yinz);
        notify(&yinz, "original after policy fallback");
        yinz.wait_until(
            "original delivery after failed or missing policy decision",
            |grid| {
                grid.contains("original after policy fallback") && a_toast_is_fully_revealed(grid)
            },
        );
        yinz.quit();
    }
}

#[test]
fn external_fixture_examples_hook_and_policy() {
    let dir = tempfile::tempdir().unwrap();
    let stage = |name| yinz_integration_tests::test_env::stage_example(dir.path(), name);
    let policy = stage("notification-policy");
    let hook = stage("agent-waiting");
    let mut session=TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!("load_plugins clear-defaults=true {{}}\nhooks {{ notification \"file:{}\"; agent_waiting \"file:{}\"; }}",policy.display(),hook.display()))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into())).start();
    let pane = session.expect_pty_spawn();
    pane.output(b"terminal ready\r\n");
    session.wait_until("terminal ready", |grid| grid.contains("terminal ready"));
    notify(&session, "build finished successfully");
    session.wait_until("example policy rewrote build", |grid| {
        grid.contains("Ready to review")
    });
    for state in ["busy", "waiting"] {
        let (code, output) = session.run_cli_action_reporting(CliAction::AgentReport {
            pane_id: Some(format!("terminal_{}", pane.terminal_id())),
            kind: Some("claude".into()),
            state: Some(state.into()),
            detail: None,
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: None,
        });
        assert_eq!(code, 0, "{output}");
    }
    session.wait_until("example hook fired", |grid| {
        grid.contains("is waiting for you")
    });
    session.quit();
}
