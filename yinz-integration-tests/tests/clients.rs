#![cfg(unix)]

use insta::assert_snapshot;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, normalized, start_yinz,
    tab_bar_shows_no_lone_pane_id, GridSnapshot, LayoutInfo, Size, TestRunner, PROMPT,
    TERMINAL_SIZE,
};

fn session_name_rendered(grid_snapshot: &GridSnapshot) -> bool {
    grid_snapshot.contains("(test-")
}

#[test]
fn different_tabs_resize_their_ptys_from_their_own_clients() {
    let large = Size {
        cols: 160,
        rows: 50,
    };
    let small = Size { cols: 80, rows: 24 };
    let mut yinz = TestRunner::new(large)
        .with_config(
            "mirror_session false\npane_frame_style \"none\"\nload_plugins clear-defaults=true {}",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane }".into()))
        .start();
    let first = yinz.expect_pty_spawn();
    first.output(b"FIRST");
    yinz.wait_until("first tab rendered", |grid| grid.contains("FIRST"));
    // The default tab template reserves one row each for the tab and status bars.
    first.wait_for_size("first tab fits its large viewer", |cols, rows| {
        cols == 160 && rows == 48
    });
    let first_history_start = first.size_history().len();
    let expected_first_resizes = [(80, 22), (160, 48), (200, 58), (80, 22), (200, 58)];
    // History records actual size changes, so duplicate requests for the same dimensions
    // are harmless. A wrong intermediate size followed by recovery must still fail.
    let assert_first_resizes = |completed| {
        assert_eq!(
            &first.size_history()[first_history_start..],
            &expected_first_resizes[..completed],
            "the first tab must reach each viewer-derived size without intermediate resizes"
        );
    };

    let second_client = yinz.attach_client(small);
    second_client.wait_until("small client joined the first tab", |grid| {
        grid.contains("FIRST")
    });
    first.wait_for_size("shared tab fits the smaller viewer", |cols, rows| {
        cols == 80 && rows == 22
    });
    assert_first_resizes(1);

    second_client.send_stdin(&keys::ctrl('t'));
    second_client.send_stdin(&keys::key('n'));
    let second = yinz.expect_pty_spawn();
    second.output(b"SECOND");
    second_client.wait_until("small client moved to its own tab", |grid| {
        grid.contains("SECOND")
    });
    second.wait_for_size("second tab fits its small viewer", |cols, rows| {
        cols == 80 && rows == 22
    });
    let second_history_start = second.size_history().len();
    let assert_second_unchanged = || {
        assert_eq!(second.size(), Some((80, 22)));
        assert!(
            second.size_history()[second_history_start..].is_empty(),
            "the second tab must not resize even temporarily: {:?}",
            second.size_history()
        );
    };
    first.wait_for_size(
        "first tab grows after the smaller viewer leaves",
        |cols, rows| cols == 160 && rows == 48,
    );
    assert_first_resizes(2);
    assert_second_unchanged();

    yinz.resize(Size {
        cols: 200,
        rows: 60,
    });
    first.wait_for_size("first tab follows its viewer's resize", |cols, rows| {
        cols == 200 && rows == 58
    });
    assert_first_resizes(3);
    assert_second_unchanged();

    second_client.send_stdin(&keys::ctrl('t'));
    second_client.send_stdin(&keys::key('h'));
    second_client.send_stdin(&keys::ENTER);
    second_client.wait_until("small client returned to the first tab", |grid| {
        grid.contains("FIRST")
    });
    first.wait_for_size("first tab shrinks when viewers reunite", |cols, rows| {
        cols == 80 && rows == 22
    });
    assert_first_resizes(4);
    assert_second_unchanged();
    second_client.quit();
    first.wait_for_size(
        "first tab grows after the small client detaches",
        |cols, rows| cols == 200 && rows == 58,
    );
    assert_first_resizes(5);
    assert_second_unchanged();
    yinz.quit();
}

#[test]
fn mirrored_sessions() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("mirror_session true")
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let second_client = yinz.attach_client(TERMINAL_SIZE);
    second_client.wait_until("second client loaded on the first tab", |grid_snapshot| {
        grid_snapshot.tab_bar_appears()
            && grid_snapshot.status_bar_appears()
            && grid_snapshot.cursor_is_at(col(2).row(2))
    });

    second_client.send_stdin(&keys::ctrl('p'));
    second_client.send_stdin(&keys::key('r'));
    let right_terminal = yinz.expect_pty_spawn();
    right_terminal.output(PROMPT);

    let mirror_focused_right_pane = |grid_snapshot: &GridSnapshot| {
        grid_snapshot.tab_bar_appears()
            && tab_bar_shows_no_lone_pane_id(grid_snapshot)
            && session_name_rendered(grid_snapshot)
            && grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("Pane #2")
            && grid_snapshot.cursor_is_at(col(62).row(2))
    };
    let main_grid = yinz.wait_until(
        "main client follows the second client's focus into the split it never asked for",
        mirror_focused_right_pane,
    );
    let second_grid = second_client.wait_until(
        "second client shows the split it created",
        mirror_focused_right_pane,
    );
    assert_eq!(
        normalized(&main_grid),
        normalized(&second_grid),
        "mirrored clients must render an identical view"
    );
    assert_snapshot!(normalized(&main_grid));
    second_client.quit();
    yinz.quit();
}

#[test]
fn multiple_users_in_same_pane_and_tab() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("pane_frame_style \"full\"")
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_until("first terminal prompt rendered", |grid_snapshot| {
        grid_snapshot.tab_bar_appears()
            && grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("$ ")
    });

    let second_client = yinz.attach_client(TERMINAL_SIZE);
    let second_grid =
        second_client.wait_until("second client shares the focused pane", |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && grid_snapshot.contains("Tab #1 [ ]")
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("MY FOCUS")
                && grid_snapshot.cursor_is_at(col(3).row(2))
        });
    let main_grid = yinz.wait_until(
        "main client shows the shared-focus indicator",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && grid_snapshot.contains("Tab #1 [ ]")
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("MY FOCUS")
                && grid_snapshot.cursor_is_at(col(3).row(2))
        },
    );
    assert_snapshot!(normalized(&main_grid));
    assert_snapshot!(normalized(&second_grid));
    second_client.quit();
    yinz.quit();
}

#[test]
fn multiple_users_in_different_panes_and_same_tab() {
    let mut yinz = start_yinz();
    let left_terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    let second_client = yinz.attach_client(TERMINAL_SIZE);
    second_client.wait_until("second client loaded on the first tab", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.cursor_is_at(col(2).row(2))
    });

    second_client.send_stdin(&keys::ctrl('p'));
    second_client.send_stdin(&keys::key('r'));
    let right_terminal = yinz.expect_pty_spawn();
    right_terminal.output(PROMPT);

    let second_grid = second_client.wait_until(
        "second client focused the new right pane",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && tab_bar_shows_no_lone_pane_id(grid_snapshot)
                && grid_snapshot.contains("Tab #1 [ ]")
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.cursor_is_at(col(62).row(2))
        },
    );
    let main_grid = yinz.wait_until(
        "main client sees the second client's split while staying on the left pane",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && tab_bar_shows_no_lone_pane_id(grid_snapshot)
                && grid_snapshot.contains("Tab #1 [ ]")
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.contains("Pane #2")
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.cursor_is_at(col(2).row(2))
        },
    );
    assert_snapshot!(normalized(&main_grid));
    assert_snapshot!(normalized(&second_grid));
    yinz.send_stdin(b"left-client;");
    left_terminal.wait_for_stdin("main client's input reached the left pane", |bytes| {
        bytes.ends_with(b";")
    });
    second_client.send_stdin(b"right-client;");
    right_terminal.wait_for_stdin("second client's input reached the right pane", |bytes| {
        bytes.ends_with(b";")
    });
    assert_eq!(left_terminal.stdin_bytes(), b"left-client;");
    assert_eq!(right_terminal.stdin_bytes(), b"right-client;");
    second_client.quit();
    yinz.quit();
}

#[test]
fn multiple_users_in_different_tabs() {
    let mut yinz = start_yinz();
    let first_tab_terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    let second_client = yinz.attach_client(TERMINAL_SIZE);
    second_client.wait_until("second client loaded on the first tab", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.cursor_is_at(col(2).row(2))
    });

    second_client.send_stdin(&keys::ctrl('t'));
    second_client.send_stdin(&keys::key('n'));
    let second_tab_terminal = yinz.expect_pty_spawn();
    second_tab_terminal.output(PROMPT);

    let second_grid =
        second_client.wait_until("second client moved to the new tab", |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("[1] Tab #2")
                && grid_snapshot.cursor_is_at(col(2).row(2))
        });
    let main_grid = yinz.wait_until(
        "main client sees the new tab while staying on the first tab",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                // The second client's `[1]` marker arrives in a later tab-bar frame than the
                // tab itself; the snapshot below asserts it, so wait for it.
                && grid_snapshot.contains("[1] Tab #2")
                && grid_snapshot.cursor_is_at(col(2).row(2))
        },
    );
    assert_snapshot!(normalized(&main_grid));
    assert_snapshot!(normalized(&second_grid));
    yinz.send_stdin(b"first-tab-client;");
    first_tab_terminal.wait_for_stdin("main client's input reached the first tab", |bytes| {
        bytes.ends_with(b";")
    });
    second_client.send_stdin(b"second-tab-client;");
    second_tab_terminal.wait_for_stdin("second client's input reached the second tab", |bytes| {
        bytes.ends_with(b";")
    });
    assert_eq!(first_tab_terminal.stdin_bytes(), b"first-tab-client;");
    assert_eq!(second_tab_terminal.stdin_bytes(), b"second-tab-client;");
    second_client.quit();
    yinz.quit();
}

#[test]
fn detach_and_attach_session() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('r'));
    let right_terminal = yinz.expect_pty_spawn();
    right_terminal.output(PROMPT);
    yinz.wait_until("right terminal prompt rendered", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.cursor_is_at(col(62).row(2))
            && tab_bar_shows_no_lone_pane_id(grid_snapshot)
    });

    right_terminal.output(b"I am some text");
    yinz.wait_until("text rendered in the right terminal", |grid_snapshot| {
        grid_snapshot.contains("I am some text")
    });

    yinz.detach_main_client();

    // Unspecified focus depends on whether attachment reuses the departed client's id.
    let reattached_client = yinz.attach_client_with_focus(
        TERMINAL_SIZE,
        Some(yinz_types::pane_id::PaneId::Terminal(
            right_terminal.terminal_id(),
        )),
    );
    let grid_snapshot = reattached_client.wait_until(
        "reattached client sees the restored split and text",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && session_name_rendered(grid_snapshot)
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("Pane #2")
                && grid_snapshot.contains("I am some text")
                && grid_snapshot.cursor_is_at(col(76).row(2))
        },
    );
    assert_snapshot!(normalized(&grid_snapshot));
    reattached_client.quit();
    yinz.quit();
}

#[path = "unit/clients/client_timezone.rs"]
mod client_timezone;

#[test]
fn status_bar_classic_owner_keeps_pane_binding_after_peer_leaves() {
    use yinz_cli::args::CliAction;
    let size = Size {
        cols: 220,
        rows: 40,
    };
    let folder = tempfile::tempdir().unwrap();
    let config = r#"
        load_plugins clear-defaults=true {}
        mirror_session false
        keybinds {
            locked { bind "F4" { SwitchToMode "Normal"; }; }
            shared { bind "F5" { LaunchOrFocusPlugin "configuration" { floating true; move_to_focused_tab true; }; }; }
        }
    "#;
    let layout = r#"layout {
        pane
        pane size=1 borderless=true {
            plugin location="yinz:status-bar" { classic true; shared true; }
        }
    }"#;
    let mut owner = TestRunner::new(size)
        .with_config_dir(folder.path().to_owned())
        .with_config(config)
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .start_with_plugin_server("printf '$ '; exec cat");
    let owner_keys =
        |g: &GridSnapshot| g.contains("Ctrl +") && g.contains("<p> PANE") && !g.contains("Super +");
    owner.wait_until("owner Ctrl p", owner_keys);
    let peer = owner.attach_client(size);
    peer.wait_until("peer Ctrl p", owner_keys);
    peer.send_stdin(b"\x1b[15~");
    peer.wait_until("leader editor", |g| g.contains("Rebind leader keys"));
    // Replace Ctrl with Super on this attachment only.
    for key in [
        b"\x1b[B".as_slice(),
        b" ",
        b"\x1b[B",
        b"\x1b[B",
        b" ",
        b"\x1b[B",
        b"\x1b[B",
    ] {
        peer.send_stdin(key);
    }
    peer.wait_until("peer selected Super", |g| g.contains("Primary: Super"));
    peer.send_stdin(&keys::ENTER);
    peer.wait_until("peer applied", |g| {
        g.contains("Configuration applied to current session.")
    });
    peer.send_stdin(b"x");
    peer.wait_until("peer dismissed", |g| {
        !g.contains("Configuration applied to current session.")
    });
    peer.send_stdin(&keys::ESC);
    peer.wait_until("peer Super p", |g| {
        !g.contains("Rebind leader keys") && g.contains("Super +") && g.contains("<p> PANE")
    });
    owner.wait_until("owner still Ctrl p", owner_keys);
    peer.quit();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let (code, list) = owner.run_cli_action_reporting(CliAction::ListClients);
        assert_eq!(code, 0, "{list}");
        if list.contains("CLIENT_ID") && list.lines().filter(|l| !l.trim().is_empty()).count() == 2
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{list}");
    }
    owner.send_stdin(&keys::ctrl('p'));
    owner.wait_until("owner in Pane", |g| g.contains("Fullscreen"));
    owner.send_stdin(&keys::ENTER);
    owner.wait_until("owner Ctrl p restored", owner_keys);
    owner.quit();
}

#[test]
fn status_bar_peer_copy_feedback_clears_for_both_clients_on_peer_input() {
    let layout = r#"layout {
        pane
        pane size=1 borderless=true {
            plugin location="yinz:status-bar" { shared true; }
        }
    }"#;
    for (clipboard, message) in [
        (
            r#"copy_clipboard "system""#,
            "Text copied to system clipboard",
        ),
        (
            r#"copy_command "/missing/yinz-copy-command""#,
            "Error using the system clipboard",
        ),
    ] {
        let mut owner = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                "mirror_session false\nload_plugins clear-defaults=true {{}}\n{clipboard}"
            ))
            .with_layout(LayoutInfo::Stringified(layout.into()))
            .start();
        let terminal = owner.expect_pty_spawn();
        terminal.output(b"select");
        let ready = |g: &GridSnapshot| g.contains("select") && g.status_bar_appears();
        owner.wait_until("owner ready", ready);
        let peer = owner.attach_client(TERMINAL_SIZE);
        peer.wait_until("peer ready", ready);
        peer.send_stdin(&keys::ctrl('p'));
        peer.send_stdin(&keys::key('v'));
        for _ in 0..6 {
            peer.send_stdin(&keys::key('h'));
        }
        peer.send_stdin(&keys::ENTER);
        peer.wait_until(message, |g| g.contains(message));
        owner.wait_until(message, |g| g.contains(message));
        peer.send_stdin(b"x");
        peer.wait_until("peer shortcuts restored", ready);
        owner.wait_until("owner shortcuts restored", ready);
        peer.quit();
        owner.quit();
    }
}
