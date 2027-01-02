#![forbid(unsafe_code)]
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
#[path = "unit/clients/over_ssh.rs"]
mod over_ssh;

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

#[test]
fn compact_tooltip_shared_bar_uses_the_acting_attachment() {
    use yinz_cli::args::CliAction;
    let layout = r#"layout {
        pane
        pane size=1 borderless=true {
            plugin location="yinz:compact-bar" {
                tooltip "Ctrl y"
                shared " true "
            }
        }
    }"#;
    let size = Size {
        cols: 240,
        rows: 40,
    };
    let mut session = TestRunner::new(size)
        .with_config("load_plugins clear-defaults=true {\n}\n")
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .start_with_plugin_server("printf 'READY\\r\\n'\ncat\n");
    let floats = |session: &yinz_integration_tests::TestSession| {
        let (status, json) = session.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(status, 0, "{json}");
        let panes: yinz_types::data::ListPanesResponse = serde_json::from_str(&json).unwrap();
        let bars: Vec<_> = panes
            .into_iter()
            .map(|p| p.pane_info)
            .filter(|p| p.process.plugin_url.as_deref() == Some("yinz:compact-bar"))
            .collect();
        assert_eq!(bars.iter().filter(|p| !p.focus.is_floating).count(), 1);
        bars.into_iter()
            .filter(|p| p.focus.is_floating)
            .map(|p| {
                assert!(!p.focus.is_selectable);
                p.id
            })
            .collect::<Vec<_>>()
    };
    session.wait_until("compact bar loaded", |grid| {
        grid.contains("READY") && grid.contains("Tooltip")
    });
    let peer = session.attach_client(size);
    peer.wait_until("second attachment has the shared bar", |grid| {
        grid.contains("Tooltip")
    });
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("second attachment opens help", |grid| grid.contains("Quit"));
    session.wait_until("shared frame without peer output", |grid| {
        grid.contains("Normal") && !grid.contains("Quit")
    });
    session.save_session();
    let saved = session
        .wait_for_serialized_layout("saved compact bar", |layout| layout.contains("compact-bar"));
    assert!(!saved.contains("is_tooltip"));
    assert_eq!(saved.matches("compact-bar").count(), 1);
    let first = floats(&session);
    assert_eq!(first.len(), 1);
    session.send_stdin(&keys::ctrl('y'));
    session.wait_until("first attachment opens its own help", |grid| {
        grid.contains("Quit")
    });
    let both = floats(&session);
    assert_eq!(both.len(), 2);
    assert!(both.contains(&first[0]));
    session.send_stdin(&keys::ctrl('y'));
    peer.wait_until("underlying tooltip is visible again", |grid| {
        grid.contains("Quit")
    });
    session.wait_until("first attachment dismissed help", |grid| {
        !grid.contains("Quit")
    });
    assert_eq!(floats(&session), first);
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("second attachment dismissed help", |grid| {
        !grid.contains("Quit")
    });
    assert!(floats(&session).is_empty());
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("second attachment reopened help", |grid| {
        grid.contains("Quit")
    });
    let reopened = floats(&session);
    assert_ne!(reopened, first);
    assert_eq!(
        session.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(reopened[0].to_string())
        }),
        0
    );
    peer.wait_until("explicit close removes help", |grid| !grid.contains("Quit"));
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("next key opens fresh help", |grid| grid.contains("Quit"));
    assert_ne!(floats(&session), reopened);
    peer.quit();
    session.wait_until("shared frame removed", |grid| !grid.contains("Normal"));
    assert!(floats(&session).is_empty());
    let survivor = session.attach_client(size);
    survivor.wait_until("new client sees bar", |grid| grid.contains("Tooltip"));
    session.detach_main_client();
    for open in [true, false, true] {
        survivor.send_stdin(&keys::ctrl('y'));
        survivor.wait_until("toggle after shared parent rekey", |grid| {
            grid.contains("Quit") == open
        });
        assert_eq!(floats(&session).len(), usize::from(open));
    }
    survivor.quit();
    session.quit();
}

#[test]
fn compact_tooltip_follows_its_owner_across_real_tab_switches() {
    use yinz_cli::args::CliAction;
    let layout = r#"layout {
        tab_template name="with_bar" {
            children
            pane size=1 borderless=true {
                plugin location="yinz:compact-bar" { tooltip "Ctrl y"; }
            }
        }
        with_bar name="home" focus=true { pane command="/bin/sh" { args "-c" "echo HOME-PTY && cat"; }; }
        with_bar name="away" { pane command="/bin/sh" { args "-c" "echo AWAY-PTY && cat"; }; }
        tab name="plain" { pane command="/bin/sh" { args "-c" "echo PLAIN-PTY && cat"; }; }
    }"#;
    let size = Size {
        cols: 240,
        rows: 40,
    };
    let mut session = TestRunner::new(size)
        .with_config("mirror_session false\nload_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .start_with_plugin_server("cat\n");
    let tooltip = |tab: usize, title: Option<&str>| {
        let (status, json) = session.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(status, 0, "{json}");
        let panes: yinz_types::data::ListPanesResponse = serde_json::from_str(&json).unwrap();
        let floats: Vec<_> = panes
            .iter()
            .filter(|p| p.pane_info.focus.is_floating)
            .collect();
        let Some(title) = title else {
            assert!(floats.is_empty(), "{json}");
            return None;
        };
        assert_eq!(floats.len(), 1, "{json}");
        let pane = &floats[0].pane_info;
        assert_eq!(floats[0].tab_position.get(), tab);
        assert_eq!(pane.title, title);
        assert!(!pane.focus.is_selectable && !pane.focus.is_focused);
        Some(pane.id)
    };
    session.wait_until("home bar ready", |g| {
        g.contains("HOME-PTY") && g.contains("Tooltip")
    });
    let peer = session.attach_client(size);
    peer.wait_until("second client on home", |g| {
        g.contains("HOME-PTY") && g.contains("Tooltip")
    });
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("persisted tooltip", |g| g.contains("Quit"));
    let id = tooltip(0, Some("Normal"));
    peer.send_stdin(&keys::ctrl('t'));
    peer.send_stdin(&keys::key('2'));
    peer.wait_until("tooltip moves with peer", |g| {
        g.contains("AWAY-PTY") && g.contains("Quit")
    });
    assert_eq!(tooltip(1, Some("Normal")), id);
    session.wait_until("first client stayed home", |g| {
        g.contains("HOME-PTY") && !g.contains("Normal")
    });
    peer.send_stdin(&keys::ctrl('p'));
    peer.wait_until("mode follows peer", |g| g.contains("New pane"));
    assert_eq!(tooltip(1, Some("Pane")), id);
    peer.send_stdin(&keys::ctrl('t'));
    peer.send_stdin(&keys::key('1'));
    peer.wait_until("tooltip returns", |g| {
        g.contains("HOME-PTY") && g.contains("Quit")
    });
    assert_eq!(tooltip(0, Some("Normal")), id);
    let mut previous = id;
    for tab in [0, 1] {
        if tab == 1 {
            peer.send_stdin(&keys::ctrl('t'));
            peer.send_stdin(&keys::key('2'));
            peer.wait_until("reopened help follows to away", |g| {
                g.contains("AWAY-PTY") && g.contains("Quit")
            });
            assert_eq!(tooltip(tab, Some("Normal")), previous);
        }
        peer.send_stdin(&keys::ctrl('y'));
        peer.wait_until("dismiss on current tab", |g| {
            !g.contains("Quit") && !g.contains("Normal")
        });
        assert_eq!(tooltip(tab, None), None);
        peer.send_stdin(&keys::ctrl('y'));
        peer.wait_until("one fresh tooltip", |g| g.contains("Quit"));
        let fresh = tooltip(tab, Some("Normal"));
        assert_ne!(fresh, previous);
        previous = fresh;
    }
    peer.send_stdin(&keys::ctrl('t'));
    peer.send_stdin(&keys::key('3'));
    peer.wait_until("help follows to a tab without a bar", |g| {
        g.contains("PLAIN-PTY") && g.contains("Quit")
    });
    assert_eq!(tooltip(2, Some("Normal")), previous);
    peer.send_stdin(&keys::ctrl('y'));
    peer.wait_until("owner dismisses without a bar", |g| {
        g.contains("PLAIN-PTY") && !g.contains("Quit")
    });
    peer.send_stdin(&keys::ctrl('y'));
    peer.send_stdin(b"still-plain");
    peer.wait_until("terminal receives subsequent input", |g| {
        g.contains("still-plain")
    });
    assert_eq!(tooltip(2, None), None);
    peer.quit();
    session.quit();
}

/// The event loop itself has to wake up for a report: nothing else happens in these sessions while
/// a state settles.
#[test]
fn visibility_reports_reach_programs_in_an_idle_session() {
    const VISIBLE: &[u8] = b"\x1b[?999;1n";
    const HIDDEN: &[u8] = b"\x1b[?999;2n";
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let mut expected = terminal.stdin_bytes();
    let mut expect = |what: &str, bytes: &[u8]| {
        expected.extend_from_slice(bytes);
        let read = terminal.wait_for_stdin(what, |stdin| stdin.len() >= expected.len());
        assert_eq!(read, expected, "{what}");
    };

    terminal.output(b"\x1b[?2033h\x1b[?998n");
    expect("answer to the query", VISIBLE);

    yinz.send_stdin(&keys::ctrl('t'));
    yinz.send_stdin(&keys::key('n'));
    let second = yinz.expect_pty_spawn();
    second.output(PROMPT);
    expect("report after another tab opened", HIDDEN);

    yinz.run_cli_action(yinz_cli::args::CliAction::GoToTab {
        index: yinz_types::internal_ids::TabNumber::new(1),
    });
    expect("report after the tab came back", VISIBLE);

    // As the client's terminal reports its own window.
    yinz.send_stdin(HIDDEN);
    expect("report after the client's window was hidden", HIDDEN);
    yinz.send_stdin(VISIBLE);
    expect("report after the client's window came back", VISIBLE);

    yinz.detach_main_client();
    expect("report after the last client left", HIDDEN);

    let returned = yinz.attach_client(TERMINAL_SIZE);
    expect("report after a client returned", VISIBLE);

    returned.quit();
    yinz.quit();
}
