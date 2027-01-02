#![forbid(unsafe_code)]
#![cfg(unix)]

use insta::assert_snapshot;
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, col, keys, normalized,
    runner::{new_pane_cli_action, CliClientHandle},
    split_right_and_wait_for_prompt, start_yinz, tab_bar_shows_no_lone_pane_id, Size, TestRunner,
    TestSession, PROMPT, TERMINAL_SIZE,
};

#[test]
fn a_broadcast_pipe_with_no_plugins_completes() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { pane; }".into(),
        ))
        .start();
    yinz.expect_pty_spawn().output(b"READY WITHOUT PLUGINS\r\n");
    yinz.wait_until("terminal ready without plugins", |grid| {
        grid.contains("READY WITHOUT PLUGINS")
    });
    for stdin in [None, Some(""), Some("input\n")] {
        let (status, output) =
            yinz.run_cli_action_reporting_with_stdin(cli_pipe(None, None), stdin);
        assert_eq!(status, 0);
        assert!(output.is_empty(), "unexpected pipe output: {output}");
    }
    yinz.quit();
}

fn cli_pipe(plugin: Option<&str>, payload: Option<&str>) -> CliAction {
    CliAction::Pipe {
        focus_plugin: false,
        name: Some("test-pipe".into()),
        payload: payload.map(str::to_owned),
        args: None,
        plugin: plugin.map(str::to_owned),
        plugin_configuration: None,
        configuration_json: None,
        force_launch_plugin: false,
        skip_plugin_cache: false,
        floating_plugin: None,
        in_place_plugin: None,
        plugin_cwd: None,
        plugin_title: None,
    }
}

fn pipe_recipient_session() -> (TestSession, String) {
    let (session, url, _) = pipe_recipient_session_with_terminal();
    (session, url)
}

fn pipe_recipient_session_with_terminal(
) -> (TestSession, String, yinz_integration_tests::FakePtyHandle) {
    let root = tempfile::tempdir_in(yinz_integration_tests::test_env::init())
        .unwrap()
        .into_path();
    let path = yinz_test_support::stage_sdk_peer(
        &root,
        "pipe-pane",
        r#"pane
permissions "ReadCliPipes" "ChangeApplicationState""#,
    );
    let url = format!("file:{}", path.display());
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "plugins {{ recipient location=\"{url}\"; }}\nload_plugins clear-defaults=true {{}}"
        ))
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { pane; }".into(),
        ))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"PIPE SESSION READY\r\n");
    yinz.wait_until("pipe session ready", |grid| {
        grid.contains("PIPE SESSION READY")
    });
    (yinz, url, terminal)
}

#[test]
fn eof_does_not_replace_a_self_closing_pipe_recipient() {
    let (mut yinz, url) = pipe_recipient_session();
    for address in ["recipient", url.as_str(), "id"] {
        for explicit_payload in [false, true] {
            let (status, id) =
                yinz.run_cli_action_reporting(cli_pipe(Some("recipient"), Some("identity")));
            assert_eq!(status, 0, "{id}");
            let id = id.parse::<u32>().unwrap();
            let destination = if address == "id" {
                format!("plugin_{id}")
            } else {
                address.to_owned()
            };
            let (payload, stdin) = if explicit_payload {
                (Some("close"), "")
            } else {
                (None, "close\n")
            };
            let mut action = cli_pipe(Some(&destination), payload);
            if let CliAction::Pipe { focus_plugin, .. } = &mut action {
                *focus_plugin = true;
            }
            let (status, output) = yinz.run_cli_action_reporting_with_stdin(action, Some(stdin));
            assert_eq!(
                (status, output.as_str()),
                (0, "response\n"),
                "{destination}"
            );
            // The pipe unblocks before CloseSelf reaches the screen thread.
            yinz.wait_until("pipe recipient closed without being replaced", |_| {
                let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
                    tab: false,
                    command: false,
                    state: false,
                    geometry: false,
                    all: true,
                    json: true,
                });
                assert_eq!(status, 0, "{panes}");
                let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
                panes.as_array().unwrap().iter().all(|pane| {
                    pane["plugin_url"] != "recipient"
                        && pane["plugin_url"].as_str() != Some(url.as_str())
                })
            });
        }
    }
    yinz.quit();
}

#[test]
fn live_pipe_recipients_receive_eof_and_initial_empty_requests_still_load() {
    let (mut yinz, _) = pipe_recipient_session();
    for stdin in [Some(""), None, Some("input\n")] {
        let (status, output) =
            yinz.run_cli_action_reporting_with_stdin(cli_pipe(Some("recipient"), None), stdin);
        let expected = if stdin == Some("input\n") {
            "input\neof\n"
        } else {
            "eof\n"
        };
        assert_eq!((status, output.as_str()), (0, expected));
        // Each iteration starts without a recipient, so both kinds of empty initial
        // request have to load it. A terminal request has no follow-up EOF.
        assert_eq!(
            yinz.run_cli_action_reporting(cli_pipe(Some("recipient"), Some("close"))),
            (0, "response\n".into())
        );
    }
    for destination in [
        "plugin_999999",
        "plugin_invalid",
        "file:unsupported.lua",
        "no-such-alias",
    ] {
        for stdin in [Some(""), Some("input\n"), None] {
            let (status, output) =
                yinz.run_cli_action_reporting_with_stdin(cli_pipe(Some(destination), None), stdin);
            assert_eq!(status, 2, "{destination}, stdin={stdin:?}: {output}");
            assert!(
                !output.is_empty(),
                "missing destination diagnostic for {destination}"
            );
            if destination == "no-such-alias" {
                assert!(output.contains(destination), "{output}");
            }
        }
    }
    yinz.quit();
}

#[test]
fn lazy_plugin_load_failures_reach_cli_with_an_attached_ui() {
    let root = yinz_integration_tests::test_env::init().join("failed-pipe-loads");
    std::fs::create_dir_all(&root).unwrap();
    let invalid = root.join("invalid.scm");
    std::fs::write(&invalid, b"(define broken").unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { pane; }".into(),
        ))
        .start();
    let terminal = yinz.expect_pty_spawn();
    terminal.output(b"PIPE SESSION READY\r\n");
    yinz.wait_until("UI attached before lazy plugin load", |grid| {
        grid.contains("PIPE SESSION READY")
    });
    for url in [
        format!("file:{}", root.join("missing.scm").display()),
        format!("file:{}", invalid.display()),
        "yinz:not-a-builtin".into(),
    ] {
        let (status, diagnostic) =
            yinz.run_cli_action_reporting(cli_pipe(Some(&url), Some("request")));
        assert_eq!(status, 2, "{url}: {diagnostic}");
        assert!(
            !diagnostic.trim().is_empty(),
            "missing load error for {url}"
        );
        if url == "yinz:not-a-builtin" {
            assert!(
                diagnostic.contains("Failed to resolve plugin: not-a-builtin"),
                "{diagnostic}"
            );
        }
    }
    let peer = yinz_test_support::stage_sdk_peer(&root, "cold", "");
    let entered = peer.join("entered");
    std::fs::write(
        peer.join("plugin.kdl"),
        format!(
            "runner \"exec\"\ncommand \"./peer\" \"marker\" \"fail:COLD_PIPE_LOAD\" {entered:?}\n"
        ),
    )
    .unwrap();
    let url = format!("file:{}", peer.display());
    let (status, diagnostic) = yinz.run_cli_action_reporting(cli_pipe(Some(&url), Some("request")));
    assert_eq!(status, 2, "{diagnostic}");
    assert!(diagnostic.contains("COLD_PIPE_LOAD"), "{diagnostic}");
    assert_eq!(std::fs::read_to_string(entered).unwrap(), "COLD_PIPE_LOAD");
    let input = b"after-cold-pipe-failure";
    yinz.send_stdin(input);
    terminal.wait_for_stdin("terminal received input after Load failure", |bytes| {
        bytes.ends_with(input)
    });
    terminal.output(b"UI STILL LIVE\r\n");
    yinz.wait_until("UI responsive after Load failure", |grid| {
        grid.contains("UI STILL LIVE")
    });
    yinz.quit();
}

#[test]
fn override_layout_from_default_to_compact() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.override_layout("compact");

    let grid_snapshot =
        yinz.wait_until("compact bar rendered with session name", |grid_snapshot| {
            grid_snapshot.contains("Yinz (test")
                && grid_snapshot.contains("NORMAL")
                && grid_snapshot.contains("Tab #1")
                && !grid_snapshot.status_bar_appears()
        });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn send_command_through_the_cli() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.run_suspended_command(&["suspended-command"]);
    yinz.wait_until("suspended command pane waiting to run", |grid_snapshot| {
        grid_snapshot.contains("<Ctrl-c>")
    });

    yinz.send_stdin(&keys::ENTER);
    let command_terminal = yinz.expect_pty_spawn();
    yinz.wait_until("command running", |grid_snapshot| {
        !grid_snapshot.contains("<Ctrl-c>")
    });
    command_terminal.output(b"foo\r\n");
    yinz.wait_until("first run printed foo", |grid_snapshot| {
        grid_snapshot.contains("foo")
    });
    command_terminal.exit(Some(0));
    yinz.wait_until("command pane held again after exit", |grid_snapshot| {
        grid_snapshot.contains("EXIT CODE")
    });

    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("command re-running", |grid_snapshot| {
        !grid_snapshot.contains("EXIT CODE")
    });
    command_terminal.output(b"foo\r\nfoo\r\n");
    let grid_snapshot = yinz.wait_until("command re-ran", |grid_snapshot| {
        grid_snapshot.text.matches("foo").count() >= 2
            && !grid_snapshot.contains("EXIT CODE")
            && !grid_snapshot.contains("<Ctrl-c>")
            && tab_bar_shows_no_lone_pane_id(grid_snapshot)
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

#[test]
fn send_blocking_command_through_the_cli() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let blocking_command = yinz.run_blocking_floating_command(&["blocking-command"]);
    let floating_terminal = yinz.expect_pty_spawn();
    yinz.wait_until("floating command pane appeared", |grid_snapshot| {
        grid_snapshot.contains("PIN")
    });

    floating_terminal.exit(Some(42));
    assert_eq!(blocking_command.wait_for_exit(), 42);

    let grid_snapshot = yinz.wait_until("floating pane closed on exit", |grid_snapshot| {
        !grid_snapshot.contains("PIN") && grid_snapshot.cursor_is_at(col(2).row(2))
    });
    assert_snapshot!(normalized(&grid_snapshot));
    yinz.quit();
}

/// The server broadcasts `UnblockInputThread` to every client whenever any pane closes, so a
/// plain `--blocking` used to come back with 0 the moment an unrelated pane went away. It has to
/// wait for its own command, and answer with that command's status.
#[test]
fn a_plain_blocking_command_outlives_an_unrelated_pane_closing() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let unrelated = split_right_and_wait_for_prompt(&yinz);

    let blocking_command = yinz.run_plain_blocking_command(&["blocking-command"]);
    let command_terminal = yinz.expect_pty_spawn();
    yinz.wait_until("blocking command pane appeared", |grid_snapshot| {
        grid_snapshot.contains("blocking-command")
    });

    yinz.run_cli_action(CliAction::ClosePane {
        pane_ref: None,
        pane_id: Some(format!("terminal_{}", unrelated.terminal_id())),
    });
    yinz.wait_until("unrelated pane closed", |grid_snapshot| {
        !grid_snapshot.contains("Pane #2") && grid_snapshot.contains("blocking-command")
    });
    assert!(
        !blocking_command.is_finished(),
        "the blocking client returned on another pane's close"
    );

    command_terminal.exit(Some(7));
    assert_eq!(blocking_command.wait_for_exit(), 7);
    yinz.quit();
}

/// Every blocking form also ends when its own pane is closed. The command did not finish, so the
/// client must not report that it succeeded.
#[test]
fn a_blocking_command_ends_when_its_own_pane_is_closed() {
    type Start = fn(&TestSession, &[&str]) -> CliClientHandle;
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    for (form, start) in [
        (
            "--blocking",
            TestSession::run_plain_blocking_command as Start,
        ),
        (
            "--block-until-exit",
            TestSession::run_blocking_command_holding_on_exit,
        ),
    ] {
        let command = start(&yinz, &["blocking-command"]);
        let terminal = yinz.expect_pty_spawn();
        yinz.wait_until("blocking command pane appeared", |grid_snapshot| {
            grid_snapshot.contains("blocking-command")
        });
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(format!("terminal_{}", terminal.terminal_id())),
        });
        yinz.wait_until("blocking command pane closed", |grid_snapshot| {
            !grid_snapshot.contains("blocking-command")
        });
        assert_ne!(command.wait_for_exit(), 0, "{form}");
    }
    yinz.quit();
}

/// A command that a signal ends has no exit status. It has still exited, and not successfully.
#[test]
fn a_blocking_command_ends_when_a_signal_ends_its_command() {
    type Start = fn(&TestSession, &[&str]) -> CliClientHandle;
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    for (form, start) in [
        // The pane is held when its command exits, so nothing else can end the wait.
        (
            "--block-until-exit",
            TestSession::run_blocking_command_holding_on_exit as Start,
        ),
        (
            "--block-until-exit --close-on-exit",
            TestSession::run_blocking_command,
        ),
        (
            "--blocking --close-on-exit",
            TestSession::run_plain_blocking_command,
        ),
    ] {
        let command = start(&yinz, &["blocking-command"]);
        yinz.expect_pty_spawn().exit(None);
        assert_ne!(command.wait_for_exit(), 0, "{form}");
    }
    yinz.quit();
}

/// A pane that starts suspended is held before its command has run. That is not an exit, so the
/// client keeps waiting and answers with the status of the run that follows.
#[test]
fn a_blocking_command_that_starts_suspended_waits_for_its_first_run() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let command = yinz.run_suspended_blocking_command(&["suspended-command"]);
    yinz.wait_until("suspended command pane waiting to run", |grid_snapshot| {
        grid_snapshot.contains("<Ctrl-c>")
    });
    assert!(
        !command.is_finished(),
        "the client returned before its command ran"
    );

    yinz.send_stdin(&keys::ENTER);
    yinz.expect_pty_spawn().exit(Some(3));
    // A client released by the suspended start would have answered with a failure of its own.
    assert_eq!(command.wait_for_exit(), 3);
    yinz.quit();
}

/// The last pane of a session takes the session with it. The status of its command comes from the
/// thread that serves the client and the end of the session from the server's main loop, and the
/// status has to win however late that thread gets to run.
#[test]
fn a_blocking_command_in_the_last_pane_answers_before_the_session_ends() {
    for exit_status in [0, 3] {
        let mut yinz = start_yinz();
        let shell = claim_first_terminal_and_wait_for_prompt(&yinz);
        let command = yinz.run_plain_blocking_command(&["blocking-command"]);
        let terminal = yinz.expect_pty_spawn();
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(format!("terminal_{}", shell.terminal_id())),
        });
        yinz.wait_until("only the blocking command left", |grid_snapshot| {
            !grid_snapshot.contains("$ ") && grid_snapshot.contains("blocking-command")
        });

        // The pane's ID is the first part of the answer. The status follows it.
        let (answering, release) = yinz.hold_next_client_log();
        terminal.exit(Some(exit_status));
        answering
            .recv_timeout(yinz_integration_tests::default_timeout())
            .unwrap();
        yinz.wait_until("the session told its window that it ended", |s| {
            s.contains("Bye from Yinz!")
        });
        release.send(()).unwrap();

        assert_eq!(command.wait_for_exit(), exit_status);
        yinz.wait_for_exit();
    }
}

/// `yinz action new-tab`, waiting for `command` if there is one.
fn new_tab(layout: Option<&str>, command: &[&str], close_on_exit: bool) -> CliAction {
    CliAction::NewTab {
        name: None,
        layout: None,
        layout_string: layout.map(str::to_owned),
        layout_dir: None,
        cwd: None,
        initial_command: command.iter().map(|part| part.to_string()).collect(),
        initial_plugin: None,
        close_on_exit,
        start_suspended: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: !command.is_empty(),
        no_focus: false,
    }
}

fn tab_count(yinz: &TestSession) -> usize {
    let (status, json) = yinz.run_cli_action_reporting(CliAction::ListTabs {
        state: false,
        dimensions: false,
        panes: false,
        layout: false,
        all: false,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    let tabs: serde_json::Value = serde_json::from_str(&json).unwrap();
    tabs.as_array().unwrap().len()
}

/// The server answers each tab with its ID, the ID of its first pane and an unblock. Only the tab's
/// ID is the answer.
#[test]
fn a_layout_of_several_tabs_prints_one_id_for_each() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    assert_eq!(
        yinz.run_cli_action_reporting(new_tab(Some("layout { tab; tab; tab; tab; }"), &[], false)),
        (0, "1\n2\n3\n4\n".to_owned())
    );
    assert_eq!(
        yinz.run_cli_action_reporting(new_tab(None, &[], false)),
        (0, "5\n".to_owned())
    );
    yinz.quit();
}

#[test]
fn a_blocking_new_tab_answers_with_the_status_of_its_command() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let start = |close_on_exit| {
        let command =
            yinz.run_cli_action_async(new_tab(None, &["blocking-command"], close_on_exit));
        let terminal = yinz.expect_pty_spawn();
        terminal.wait_for_command("blocking-command");
        let id = format!("terminal_{}", terminal.terminal_id());
        (command, terminal, id)
    };
    for close_on_exit in [false, true] {
        for (exit_status, expected) in [(Some(7), 7), (Some(0), 0), (None, 2)] {
            let (command, terminal, id) = start(close_on_exit);
            terminal.exit(exit_status);
            let (status, printed) = command.wait_for_outcome();
            assert_eq!(status, expected, "{exit_status:?}: {printed}");
            assert_eq!(printed, format!("{id}\n"), "{exit_status:?}");
        }
    }
    // A pane that is closed ends the wait without a status.
    let (command, _terminal, id) = start(false);
    yinz.run_cli_action(CliAction::ClosePane {
        pane_ref: None,
        pane_id: Some(id),
    });
    assert_eq!(command.wait_for_exit(), 2);
    yinz.quit();
}

/// Each tab of a layout carries the blocking flag and runs the command.
#[test]
fn a_blocking_layout_opens_its_tabs_until_a_command_fails() {
    for (statuses, expected) in [(vec![0, 0, 0], 0), (vec![0, 7], 7)] {
        let mut yinz = start_yinz();
        claim_first_terminal_and_wait_for_prompt(&yinz);
        let command = yinz.run_cli_action_async(new_tab(
            Some("layout { tab; tab; tab; }"),
            &["blocking-command"],
            false,
        ));
        let mut ids = String::new();
        for exit_status in &statuses {
            let terminal = yinz.expect_pty_spawn();
            terminal.wait_for_command("blocking-command");
            assert!(!command.is_finished(), "{statuses:?}");
            ids.push_str(&format!("terminal_{}\n", terminal.terminal_id()));
            terminal.exit(Some(*exit_status));
        }
        assert_eq!(command.wait_for_outcome(), (expected, ids), "{statuses:?}");
        yinz.assert_no_pty_spawn();
        assert_eq!(tab_count(&yinz), 1 + statuses.len());
        yinz.quit();
    }
}

/// As `a_blocking_command_in_the_last_pane_answers_before_the_session_ends`, for a tab.
#[test]
fn a_blocking_new_tab_in_the_last_pane_answers_before_the_session_ends() {
    let mut yinz = start_yinz();
    let shell = claim_first_terminal_and_wait_for_prompt(&yinz);
    let command = yinz.run_cli_action_async(new_tab(None, &["blocking-command"], true));
    let terminal = yinz.expect_pty_spawn();
    yinz.run_cli_action(CliAction::ClosePane {
        pane_ref: None,
        pane_id: Some(format!("terminal_{}", shell.terminal_id())),
    });
    yinz.wait_until("only the blocking tab left", |grid_snapshot| {
        !grid_snapshot.contains("$ ") && grid_snapshot.contains("blocking-command")
    });

    let (answering, release) = yinz.hold_next_client_log();
    terminal.exit(Some(3));
    answering
        .recv_timeout(yinz_integration_tests::default_timeout())
        .unwrap();
    yinz.wait_until("the session told its window that it ended", |s| {
        s.contains("Bye from Yinz!")
    });
    release.send(()).unwrap();

    assert_eq!(command.wait_for_exit(), 3);
    yinz.wait_for_exit();
}

/// The command goes to the first empty pane of the layout, which need not be its first pane. The
/// wait follows the command.
#[test]
fn a_blocking_new_tab_waits_for_its_command_and_not_for_another_pane_of_the_layout() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let command = yinz.run_cli_action_async(new_tab(
        Some(r#"layout { pane command="server"; pane; }"#),
        &["blocking-command"],
        false,
    ));
    let spawned = [yinz.expect_pty_spawn(), yinz.expect_pty_spawn()];
    let runs = |name: &str| {
        spawned
            .iter()
            .find(|terminal| terminal.run_command().command == std::path::Path::new(name))
            .unwrap_or_else(|| panic!("{name} was not started"))
    };
    let (server, requested) = (runs("server"), runs("blocking-command"));
    server.exit(Some(0));
    yinz.wait_until("the other command ended", |grid_snapshot| {
        grid_snapshot.contains("EXIT CODE: 0")
    });
    assert!(
        !command.is_finished(),
        "the client returned when another command of the layout ended"
    );
    requested.exit(Some(7));
    assert_eq!(
        command.wait_for_outcome(),
        (7, format!("terminal_{}\n", requested.terminal_id()))
    );
    yinz.quit();
}

#[test]
fn a_blocking_new_tab_without_room_for_its_command_is_refused() {
    // Explicit layouts are now rejected by the CLI. Only the server knows this template.
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            r#"layout { new_tab_template { pane command="server"; }; tab { pane; }; }"#.into(),
        ))
        .start();
    yinz.expect_pty_spawn().output(b"INITIAL TAB READY\r\n");
    yinz.wait_until("initial tab loaded", |grid| {
        grid.contains("INITIAL TAB READY")
    });
    for blocking in [false, true] {
        let mut action = new_tab(None, &["requested"], false);
        let CliAction::NewTab {
            block_until_exit, ..
        } = &mut action
        else {
            unreachable!()
        };
        *block_until_exit = blocking;
        let (status, printed) = yinz.run_cli_action_reporting(action);
        assert_eq!(status, 2, "{printed}");
        assert!(
            printed.contains("the layout has no empty pane for the command"),
            "{printed}"
        );
        yinz.assert_no_pty_spawn();
        assert_eq!(tab_count(&yinz), 1);
    }
    yinz.quit();
}

/// Waits until an action that began before this call has outlasted the ordinary limit. The limit
/// is the behavior under test, so there is no event to wait for.
fn outlast_the_action_timeout() {
    let (_open, silent) = std::sync::mpsc::channel::<()>();
    let limit = std::time::Duration::from_secs(1);
    silent
        .recv_timeout(limit + std::time::Duration::from_millis(500))
        .unwrap_err();
}

/// A discovery hook or a busy PTY thread can hold the layout back for more than a second. The
/// command used to exit with status 0 and no output then, which empties `dump-layout > file`.
#[test]
fn a_layout_dump_that_takes_more_than_a_second_is_printed() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let (entered, release) = yinz.hold_next_metadata_collection();
    let dump = yinz.run_cli_action_async(CliAction::DumpLayout);
    entered
        .recv_timeout(yinz_integration_tests::default_timeout())
        .unwrap();
    // The PTY thread panics if it is held for 10 s.
    outlast_the_action_timeout();
    let finished_early = dump.is_finished();
    release.send(()).unwrap();
    assert!(!finished_early, "the client did not wait for the layout");
    let (status, layout) = dump.wait_for_outcome();
    assert_eq!(status, 0, "{layout}");
    assert!(layout.starts_with("layout {"), "{layout}");
    yinz.quit();
}

/// The program may never read what a command wrote, so the command cannot report success. The bytes
/// stay queued.
#[test]
fn a_write_to_a_pane_that_reads_nothing_is_reported_as_unconfirmed() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    terminal.set_stdin_full(true);
    let (status, printed) = yinz.run_cli_action_reporting(CliAction::WriteChars {
        chars: "late".into(),
        pane_id: None,
    });
    assert_eq!(status, 2, "{printed}");
    assert!(
        printed.contains("was not confirmed in time; it may still take effect"),
        "{printed}"
    );
    assert!(terminal.stdin_bytes().is_empty());
    terminal.set_stdin_full(false);
    terminal.wait_for_stdin("the queued characters", |stdin| stdin == b"late");
    yinz.quit();
}

/// `send-keys` sends one action for each key. All of them are queued although none is confirmed, so
/// that the program does not read half an answer later.
#[test]
fn every_key_sent_to_a_pane_that_reads_nothing_stays_queued() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let mut expected = vec![];
    for pane_id in [Some("terminal_0".to_owned()), None] {
        terminal.set_stdin_full(true);
        let (status, printed) = yinz.run_cli_action_reporting(CliAction::SendKeys {
            keys: ["a", "b", "Enter"].map(String::from).to_vec(),
            pane_id,
        });
        assert_eq!(status, 2, "{printed}");
        assert!(
            printed.contains("was not confirmed in time; it may still take effect"),
            "{printed}"
        );
        assert_eq!(terminal.stdin_bytes(), expected);
        terminal.set_stdin_full(false);
        expected.extend_from_slice(b"ab\r");
        terminal.wait_for_stdin("every key in order", |stdin| stdin == expected);
    }
    yinz.quit();
}

/// `yinz events` streams the session's state as it changes: a subscriber starts from the
/// state as it stands, a new pane is a pane report and a tab report, and a filter keeps the
/// rest out.
#[test]
fn events_stream_the_session_state() {
    fn terminal_ids_by_tab(json: &str) -> Vec<(usize, u64)> {
        let event: serde_json::Value = serde_json::from_str(json).unwrap();
        let mut ids = vec![];
        for (tab, panes) in event["PaneUpdate"]["panes"].as_object().unwrap() {
            for pane in panes.as_array().unwrap() {
                if !pane["is_plugin"].as_bool().unwrap() {
                    ids.push((tab.parse().unwrap(), pane["id"].as_u64().unwrap()));
                }
            }
        }
        ids.sort_unstable();
        ids
    }

    let mut yinz = start_yinz();
    let first = claim_first_terminal_and_wait_for_prompt(&yinz);

    let everything = yinz.stream_events(&[]);
    let only_panes = yinz.stream_events(&["pane_update"]);
    // A new subscriber is sent the state as it stands.
    for subscriber in [&everything, &only_panes] {
        subscriber.wait_for_event_matching("PaneUpdate", |json| {
            terminal_ids_by_tab(json) == vec![(0, u64::from(first.terminal_id().get()))]
        });
    }
    let initial_tabs: serde_json::Value =
        serde_json::from_str(&everything.wait_for_event_matching("TabUpdate", |_| true)).unwrap();
    let initial_tabs = initial_tabs["TabUpdate"].as_array().unwrap();
    assert_eq!(initial_tabs.len(), 1);
    assert_eq!(initial_tabs[0]["position"], 0);
    assert_eq!(initial_tabs[0]["selectable_tiled_panes_count"], 1);

    let right = split_right_and_wait_for_prompt(&yinz);
    let expected_panes = vec![
        (0, u64::from(first.terminal_id().get())),
        (0, u64::from(right.terminal_id().get())),
    ];
    for subscriber in [&everything, &only_panes] {
        subscriber.wait_for_event_matching("PaneUpdate", |json| {
            terminal_ids_by_tab(json) == expected_panes
        });
    }
    // The initial TabUpdate is insufficient: the report must describe the split.
    let split_tabs: serde_json::Value =
        serde_json::from_str(&everything.wait_for_event_matching("TabUpdate", |json| {
            let event: serde_json::Value = serde_json::from_str(json).unwrap();
            event["TabUpdate"][0]["selectable_tiled_panes_count"] == 2
        }))
        .unwrap();
    let split_tabs = split_tabs["TabUpdate"].as_array().unwrap();
    assert_eq!(split_tabs.len(), 1);
    assert_eq!(split_tabs[0]["position"], 0);
    assert_eq!(split_tabs[0]["tab_id"], initial_tabs[0]["tab_id"]);
    assert!(
        only_panes
            .streamed_event_types()
            .iter()
            .all(|t| t == "PaneUpdate"),
        "a filtered stream carries only what was asked for: {:?}",
        only_panes.streamed_event_types()
    );
    yinz.quit();
}

/// `yinz action agent-report` is how an agent tells the session what it is doing; the record
/// then rides on the pane for every reader, `list-panes --json` included, until it is cleared.
#[test]
fn an_agent_report_is_carried_on_the_pane() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let pane_id = format!("terminal_{}", terminal.terminal_id());
    let list_panes = || CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    };

    let (exit_code, _) = yinz.run_cli_action_reporting(CliAction::AgentReport {
        pane_id: Some(pane_id.clone()),
        kind: Some("codex".to_owned()),
        state: Some("waiting".to_owned()),
        detail: Some("y/n".to_owned()),
        cwd: None,
        hook_json: false,
        clear: false,
        run_id: None,
    });
    assert_eq!(exit_code, 0);
    let (_, listed) = yinz.run_cli_action_reporting(list_panes());
    let panes: serde_json::Value = serde_json::from_str(&listed)
        .unwrap_or_else(|e| panic!("list-panes --json did not answer with JSON: {e}\n{listed}"));
    let reported = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["id"] == terminal.terminal_id().get() && pane["is_plugin"] == false)
        .unwrap_or_else(|| panic!("pane {pane_id} is not listed: {panes}"));
    assert_eq!(reported["agent"]["kind"], "codex", "{reported}");
    assert_eq!(reported["agent"]["state"], "Waiting", "{reported}");
    assert_eq!(reported["agent"]["source"], "Reported", "{reported}");
    assert_eq!(reported["agent"]["detail"], "y/n", "{reported}");

    // A hook event - what `--hook-json` reads off stdin - is sent on to `yinz events` typed:
    // the state the session derived and the agent's own words, keyed by the pane's number.
    let agent_events = yinz.stream_events(&["agent_event", "pane_update"]);
    // The initial state report confirms the subscription before this one-shot event is sent.
    agent_events.wait_for_event("PaneUpdate");
    let json =
        r#"{"hook_event_name":"Stop","session_id":"cc-1","last_assistant_message":"all green"}"#;
    let hook: yinz_types::agent::AgentHook = serde_json::from_str(json).unwrap();
    let (exit_code, reported) =
        yinz.run_actions_reporting(yinz_types::input::actions::hook_report_actions(
            "claude",
            yinz_types::data::PaneId::Terminal(terminal.terminal_id()),
            &hook,
            json.to_owned(),
        ));
    assert_eq!(exit_code, 0, "{reported}");
    agent_events.wait_for_event("AgentEvent");
    let (_, streamed) = agent_events
        .streamed_events()
        .into_iter()
        .find(|(event_type, _)| event_type == "AgentEvent")
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&streamed).unwrap();
    let event = &event["AgentEvent"];
    assert_eq!(event["pane_id"], terminal.terminal_id().get(), "{event}");
    assert_eq!(event["kind"], "claude", "{event}");
    assert_eq!(event["hook"], "Stop", "{event}");
    assert_eq!(event["state"], "Busy", "{event}");
    assert_eq!(event["last_message"], "all green", "{event}");
    assert_eq!(event["raw"], json, "{event}");

    yinz.run_cli_action(CliAction::AgentReport {
        pane_id: Some(pane_id.clone()),
        kind: None,
        state: None,
        detail: None,
        cwd: None,
        hook_json: false,
        clear: true,
        run_id: None,
    });
    let (_, listed) = yinz.run_cli_action_reporting(list_panes());
    let panes: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let cleared = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["id"] == terminal.terminal_id().get() && pane["is_plugin"] == false)
        .unwrap();
    assert!(cleared["agent"].is_null(), "{cleared}");
    yinz.quit();
}

/// A CLI connection has no mode of its own. With a client attached that has not pressed a key
/// yet, `yinz action switch-mode` switches that client instead of reporting success for nothing.
#[test]
fn switch_mode_from_the_cli_acts_for_a_client_that_has_not_pressed_a_key() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let (exit_code, reported) = yinz.run_cli_action_reporting(CliAction::SwitchMode {
        input_mode: yinz_types::data::InputMode::Pane,
    });
    assert_eq!(exit_code, 0, "{reported}");
    yinz.wait_until("pane mode active", |grid_snapshot| {
        grid_snapshot.contains("PANE") && !grid_snapshot.contains("LOCK")
    });
    yinz.quit();
}

/// `yinz action reconfigure` changes the running session: a keybind added from a shell is a
/// keybind the next keypress honours.
#[test]
fn a_reconfigure_from_the_cli_takes_effect_at_once() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let exit_code = yinz.run_cli_action(CliAction::Reconfigure {
        kdl: Some(
            "keybinds {\n    normal {\n        bind \"Ctrl y\" { NewPane; }\n    }\n}\n".to_owned(),
        ),
        file: None,
        write: false,
    });
    assert_eq!(exit_code, 0);

    yinz.send_stdin(&keys::ctrl('y'));
    let new_pane = yinz.expect_pty_spawn();
    new_pane.output(PROMPT);
    yinz.wait_until("the bound key opened a pane", |grid_snapshot| {
        grid_snapshot.contains("Pane #2")
    });
    yinz.quit();
}

/// `--write` persists into `config.d/yinz-managed.kdl` under the session's config dir, one
/// block merged into the next, and never into the user's own config file.
#[test]
fn a_reconfigure_with_write_lands_in_the_managed_drop_in() {
    let config_dir = yinz_integration_tests::test_env::init()
        .join("config")
        .join("managed-writes");
    std::fs::create_dir_all(&config_dir).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.clone())
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    let fragment = "keybinds {\n    normal {\n        bind \"Ctrl y\" { NewPane; }\n    }\n}\n";
    assert_eq!(
        yinz.run_cli_action(CliAction::Reconfigure {
            kdl: Some(fragment.to_owned()),
            file: None,
            write: true,
        }),
        0
    );
    assert_eq!(
        yinz.run_cli_action(CliAction::SetHook {
            point: "agent_exit".to_owned(),
            url: String::new(),
            write: true,
        }),
        0
    );
    let managed = config_dir.join("config.d").join("yinz-managed.kdl");
    let text = std::fs::read_to_string(&managed)
        .unwrap_or_else(|e| panic!("{} was not written: {e}", managed.display()));
    assert!(text.contains("bind \"Ctrl y\""), "{text}");
    assert!(text.contains("agent_exit \"\""), "{text}");
    assert!(
        std::fs::read_dir(&config_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .all(|e| e.file_name() == "config.d"),
        "nothing but the drop-in folder was written to the config dir"
    );

    // And it is live, not just on disk.
    yinz.send_stdin(&keys::ctrl('y'));
    let new_pane = yinz.expect_pty_spawn();
    new_pane.output(PROMPT);
    yinz.wait_until("the persisted keybind opened a pane", |grid_snapshot| {
        grid_snapshot.contains("Pane #2")
    });
    yinz.quit();
}

#[test]
fn watcher_client_functionality() {
    let mut yinz = start_yinz();
    let first_terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    first_terminal.output(b"\r\nWATCHER_OUTPUT_1\r\n");
    yinz.wait_until("first output line", |grid_snapshot| {
        grid_snapshot.contains("WATCHER_OUTPUT_1")
    });

    let watcher = yinz.attach_watcher(TERMINAL_SIZE);
    watcher.wait_until("watcher connected and sees the output", |grid_snapshot| {
        grid_snapshot.status_bar_appears() && grid_snapshot.contains("WATCHER_OUTPUT_1")
    });

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('r'));
    let right_terminal = yinz.expect_pty_spawn();
    right_terminal.output(PROMPT);
    watcher.wait_until("watcher sees the split", |grid_snapshot| {
        grid_snapshot.contains("│")
    });

    let ignored_new_tab_from_watcher = [keys::ctrl('t'), keys::key('n')].concat();
    watcher.send_stdin(&ignored_new_tab_from_watcher);

    yinz.detach_main_client();
    first_terminal.output(b"WATCHER_OUTPUT_2\r\nWATCHER_OUTPUT_3\r\nWATCHER_DONE\r\n");
    watcher.wait_until(
        "watcher keeps receiving output while no main client is attached",
        |grid_snapshot| {
            grid_snapshot.contains("WATCHER_DONE")
                && grid_snapshot.contains("│")
                && !grid_snapshot.contains("Tab #2")
        },
    );

    // `tab_bar_appears()` in both predicates below is not decoration. A re-attaching
    // client gets a *new* client id, and plugin panes keep one grid per client, so the
    // tab bar starts blank for it and draws nothing at all until its first `TabUpdate`.
    // Without this clause the status bar alone can satisfy the wait, and the snapshot
    // catches a blank top row — which also makes the `Tab #2` guards below vacuous.
    let main = yinz.attach_client(TERMINAL_SIZE);
    let main_snapshot = main.wait_until(
        "re-attached main converges on the same state",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("WATCHER_DONE")
                && grid_snapshot.contains("│")
                // The tab bar can first replay its old single-pane label.
                && tab_bar_shows_no_lone_pane_id(grid_snapshot)
        },
    );
    assert_snapshot!(normalized(&main_snapshot));

    let watcher_snapshot =
        watcher.wait_until("watcher mirrors the re-attached session", |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.contains("WATCHER_DONE")
                && grid_snapshot.contains("│")
                && !grid_snapshot.contains("Tab #2")
                && tab_bar_shows_no_lone_pane_id(grid_snapshot)
        });
    assert_snapshot!(normalized(&watcher_snapshot));

    main.quit();
    watcher.quit();
    yinz.quit();
}

#[test]
fn watcher_larger_than_the_followed_content_has_blank_margins_without_padding() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "pane_frame_style \"none\"\ndisable_splash_screen true\nload_plugins clear-defaults=true {}",
        )
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { default_tab_template { children; }; pane; }".into(),
        ))
        .start();
    let first_terminal = yinz.expect_pty_spawn();
    first_terminal.wait_for_size("initial followed PTY size", |cols, rows| {
        cols == 120 && rows == 24
    });
    first_terminal
        .output(b"\x1b[3;5HWATCHER_MARGINS\x1b[5;105HRIGHT_MARGIN\x1b[21;5HBOTTOM_MARGIN\x1b[1;1H");

    let watcher = yinz.attach_watcher(Size {
        cols: TERMINAL_SIZE.cols + 20,
        rows: TERMINAL_SIZE.rows + 6,
    });
    let before = watcher.wait_until("watcher has content in both future margins", |grid| {
        grid.contains("WATCHER_MARGINS")
            && grid.contains("RIGHT_MARGIN")
            && grid.contains("BOTTOM_MARGIN")
    });

    let followed_size = Size {
        cols: TERMINAL_SIZE.cols - 20,
        rows: TERMINAL_SIZE.rows - 4,
    };
    assert!(before.text.lines().any(|line| line
        .find("RIGHT_MARGIN")
        .is_some_and(|col| col >= followed_size.cols)));
    assert!(before.row_of_line("BOTTOM_MARGIN").unwrap() >= followed_size.rows);
    let output_start = watcher.raw_bytes().len();

    yinz.resize(followed_size);
    // Snapshot dimensions come from the harness's local size, even before the server
    // handles the resize. Wait for its PTY request and then for fresh rendered content.
    first_terminal.wait_for_size("followed PTY shrank", |cols, rows| {
        cols == 100 && rows == 20
    });
    // Model an application redrawing after SIGWINCH: discard text reflowed inside the
    // smaller pane. Its local clear cannot erase the watcher's uncovered host margins.
    first_terminal.output(b"\x1b[2J\x1b[3;5HWATCHER_MARGINS\x1b[7;5HAFTER_RESIZE\x1b[1;1H");
    let snapshot = watcher.wait_until("watcher rendered content after resize", |grid| {
        grid.contains("WATCHER_MARGINS") && grid.contains("AFTER_RESIZE")
    });
    assert!(!snapshot.contains("RIGHT_MARGIN"), "{}", snapshot.text);
    assert!(!snapshot.contains("BOTTOM_MARGIN"), "{}", snapshot.text);
    for (row, line) in snapshot.text.lines().enumerate() {
        let content_cols = if row < followed_size.rows {
            followed_size.cols
        } else {
            0
        };
        assert!(
            line.chars().skip(content_cols).all(|c| c == ' '),
            "{line:?}"
        );
    }

    let clear_below_content = format!("\u{1b}[{};1H\u{1b}[m\u{1b}[J", followed_size.rows + 1);
    let clear_to_end_of_content_line =
        format!("\u{1b}[1;{}H\u{1b}[m\u{1b}[K", followed_size.cols + 1);
    let bytes = watcher.raw_bytes();
    let output = String::from_utf8_lossy(&bytes[output_start..]);
    assert!(output.contains("\x1b[2J"));
    assert!(!output.contains(&clear_below_content));
    assert!(!output.contains(&clear_to_end_of_content_line));

    watcher.quit();
    yinz.quit();
}

#[test]
fn normalized_lifecycle_stream_is_opt_in_and_ready_before_live_updates() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let pane = format!("terminal_{}", terminal.terminal_id());
    let lifecycle = yinz.stream_events(&["agent_lifecycle"]);
    let legacy = yinz.stream_events(&[]);
    legacy.wait_for_event("PaneUpdate");
    let ready: serde_json::Value = serde_json::from_str(
        &lifecycle.wait_for_event_matching("agent_lifecycle", |json| {
            serde_json::from_str::<serde_json::Value>(json).unwrap()["event_type"] == "ready"
        }),
    )
    .unwrap();
    assert!(ready["cursor"].is_string());
    let (code, _) = yinz.run_cli_action_reporting(CliAction::AgentReport {
        pane_id: Some(pane.clone()),
        kind: Some("codex".into()),
        state: Some("waiting".into()),
        detail: Some("private prompt".into()),
        cwd: None,
        hook_json: false,
        clear: false,
        run_id: None,
    });
    assert_eq!(code, 0);
    let state: serde_json::Value = serde_json::from_str(&lifecycle.wait_for_event_matching(
        "agent_lifecycle",
        |json| {
            let value: serde_json::Value = serde_json::from_str(json).unwrap();
            value["pane_id"] == pane
                && value["event_type"] == "state_changed"
                && value["state"] == "waiting"
        },
    ))
    .unwrap();
    assert!(state["sequence"].as_u64() > ready["sequence"].as_u64());
    assert!(!state.to_string().contains("private prompt"));
    assert!(!legacy
        .streamed_event_types()
        .iter()
        .any(|event| event == "agent_lifecycle"));
    yinz.quit();
}

fn pipe_panes(yinz: &yinz_integration_tests::TestSession) -> Vec<yinz_types::data::PaneListEntry> {
    let (status, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    // Provider services are suppressed panes even when load_plugins is cleared.
    serde_json::from_str::<Vec<yinz_types::data::PaneListEntry>>(&json)
        .unwrap()
        .into_iter()
        .filter(|pane| !pane.pane_info.focus.is_suppressed)
        .collect()
}

#[test]
fn pipe_focus_only_reveals_and_selects_new_panes() {
    for focus in [false, true] {
        let (mut yinz, url) = pipe_recipient_session();
        let tab_id = Some(pipe_panes(&yinz)[0].tab_id);
        let send = |destination: &str, payload: &str, focus: bool, force: bool| {
            let mut action = cli_pipe(Some(destination), Some(payload));
            if let CliAction::Pipe {
                focus_plugin,
                force_launch_plugin,
                ..
            } = &mut action
            {
                *focus_plugin = focus;
                *force_launch_plugin = force;
            }
            assert_eq!(yinz.run_cli_action_reporting(action).0, 0);
        };
        let visible = || {
            let (status, output) =
                yinz.run_cli_action_reporting(CliAction::AreFloatingPanesVisible { tab_id });
            assert!(
                matches!(output.trim(), "true" | "false"),
                "{status}: {output}"
            );
            status == 0
        };
        assert!(!visible());
        send("recipient", "cold", focus, false);
        yinz.wait_until("cold pipe pane exists with requested focus", |_| {
            let panes = pipe_panes(&yinz);
            panes.len() == 2
                && panes
                    .iter()
                    .any(|p| p.pane_info.is_plugin() && p.pane_info.focus.is_focused == focus)
        });
        assert_eq!(visible(), focus);
        let panes = pipe_panes(&yinz);
        let pane = &panes
            .iter()
            .find(|p| p.pane_info.is_plugin())
            .unwrap()
            .pane_info;
        let id = pane.id.to_string();
        assert!(pane.focus.is_floating && !pane.focus.is_suppressed);
        if !focus {
            assert!(panes
                .iter()
                .any(|p| !p.pane_info.is_plugin() && p.pane_info.focus.is_focused));
            assert!(!yinz.snapshot().contains("PIPE PAYLOAD: cold"));
            assert_eq!(
                yinz.run_cli_action(CliAction::ShowFloatingPanes { tab_id }),
                0
            );
        }
        yinz.wait_until("cold pipe payload visible", |g| {
            g.contains("PIPE PAYLOAD: cold KEYS: 0")
        });
        // The pipe client has exited; the UI still owns the recipient and can type into it.
        yinz.send_stdin(b"x");
        yinz.wait_until("pipe recipient accepts UI input", |g| g.contains("KEYS: 1"));
        for (destination, payload) in [
            (url.as_str(), "warm-url"),
            ("recipient", "warm-alias"),
            (id.as_str(), "warm-id"),
        ] {
            assert_eq!(
                yinz.run_cli_action(CliAction::HideFloatingPanes { tab_id }),
                0
            );
            send(destination, payload, true, false);
            assert!(!visible());
            let panes = pipe_panes(&yinz);
            assert_eq!(panes.len(), 2);
            assert!(panes
                .iter()
                .any(|p| !p.pane_info.is_plugin() && p.pane_info.focus.is_focused));
            assert_eq!(
                yinz.run_cli_action(CliAction::ShowFloatingPanes { tab_id }),
                0
            );
            yinz.wait_until("warm pipe updated the same pane", |g| {
                g.contains(&format!("PIPE PAYLOAD: {payload} KEYS: 1"))
            });
        }
        // A visible floating layer is preserved and its focused pane is not displaced by default.
        send("recipient", "unfocused-new", false, true);
        yinz.wait_until("new pipe pane preserves existing floating focus", |_| {
            let panes = pipe_panes(&yinz);
            panes.len() == 3
                && panes
                    .iter()
                    .any(|p| p.pane_info.id.to_string() == id && p.pane_info.focus.is_focused)
        });
        assert!(visible());
        send("recipient", "forced-focus", true, true);
        yinz.wait_until("forced new pipe pane is focused", |g| {
            g.contains("PIPE PAYLOAD: forced-focus KEYS: 0")
        });
        let panes = pipe_panes(&yinz);
        assert_eq!(panes.len(), 4);
        assert!(panes.iter().any(|p| p.pane_info.is_plugin()
            && p.pane_info.id.to_string() != id
            && p.pane_info.focus.is_focused));
        yinz.quit();
    }
}

/// `list-panes --json` gathers every terminal pane's command and folder from the pty thread in
/// one batch; each pane must still get its own answer, not a neighbour's or none.
#[test]
fn list_panes_json_reports_each_panes_command_and_cwd() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let mut expected = Vec::new();
    for index in 1..=3 {
        let command = format!("listed-{index}");
        let cwd = format!("/work/listed-{index}");
        let mut request = new_pane_cli_action(&[&command], false, false, false, false);
        if let CliAction::NewPane { cwd: dir, .. } = &mut request {
            *dir = Some(cwd.clone().into());
        }
        assert_eq!(yinz.run_cli_action(request), 0);
        let pane = yinz.expect_pty_spawn();
        expected.push((pane.terminal_id().get(), command, cwd));
    }

    let (status, listed) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: false,
        geometry: false,
        all: false,
        json: true,
    });
    assert_eq!(status, 0, "{listed}");
    let panes: serde_json::Value = serde_json::from_str(&listed)
        .unwrap_or_else(|e| panic!("list-panes --json did not answer with JSON: {e}\n{listed}"));
    for (terminal_id, command, cwd) in expected {
        let pane = panes
            .as_array()
            .unwrap()
            .iter()
            .find(|pane| pane["id"] == terminal_id && pane["is_plugin"] == false)
            .unwrap_or_else(|| panic!("terminal {terminal_id} is not listed: {panes}"));
        assert_eq!(pane["pane_cwd"], cwd, "{pane}");
        assert!(
            pane["pane_command"]
                .as_str()
                .is_some_and(|listed| listed.contains(&command)),
            "{pane}"
        );
    }
    yinz.quit();
}

#[test]
fn reconfigure_ligatures_unsaved_inputs_report_guidance_and_refuse_sibling_keybinds() {
    for enabled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir(&config_dir).unwrap();
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(config_dir.clone())
            .with_config(&format!(
                "terminal {{ ligatures {enabled}; }}\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}"
            ))
            .start();
        claim_first_terminal_and_wait_for_prompt(&yinz);
        for alias in ["ligatures", "font_ligatures"] {
            let fragment = format!(
                "terminal {{ {alias} {}; }}\nmouse_mode false\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ Quit; }}; }}; }}",
                !enabled
            );
            let file = dir.path().join("fragment.kdl");
            std::fs::write(&file, &fragment).unwrap();
            for input in ["kdl", "file"] {
                let action = CliAction::Reconfigure {
                    kdl: (input == "kdl").then(|| fragment.clone()),
                    file: (input == "file").then(|| file.clone()),
                    write: false,
                };
                let (status, output) = yinz.run_cli_action_reporting(action);
                assert_ne!(status, 0, "{alias} via {input}: {output}");
                for guidance in [
                    "ligatures/font_ligatures",
                    "--write",
                    "configuration/drop-in",
                    "entire fragment",
                ] {
                    assert!(output.contains(guidance), "{output}");
                }
                assert!(!config_dir.join("config.d").exists());
            }
        }
        // The refused fragment tried to replace this key with Quit. Observe the original
        // action through its resulting pane content, with no absence/timing assertion.
        yinz.send_stdin(&keys::ctrl('y'));
        yinz.expect_pty_spawn().output(PROMPT);
        yinz.wait_until("original keybind survived refused fragments", |grid| {
            grid.contains("Pane #2")
        });
        yinz.quit();
    }
}

#[test]
fn reconfigure_ligatures_write_persists_both_aliases_and_restores_enabled_value() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.clone())
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    for (alias, enabled) in [("ligatures", false), ("font_ligatures", true)] {
        let (status, output) = yinz.run_cli_action_reporting(CliAction::Reconfigure {
            kdl: Some(format!("terminal {{ {alias} {enabled}; }}")),
            file: None,
            write: true,
        });
        assert_eq!(status, 0, "{output}");
        let text = std::fs::read_to_string(config_dir.join("config.d/yinz-managed.kdl")).unwrap();
        let config = yinz_config::config::Config::from_kdl(&text, None).unwrap();
        assert_eq!(config.terminal.font_ligatures, Some(enabled));
    }
    yinz.quit();
}

#[test]
fn reconfigure_ligatures_stdin_reports_refusal_before_applying_sibling_changes() {
    // Reconfigure consumes stdin while constructing the action, before the fake client
    // exists. Re-exec only this test with a real pipe to exercise that production parser.
    const CHILD_BASE: &str = "YINZ_TEST_LIGATURE_STDIN_BASE";
    if let Ok(enabled) = std::env::var(CHILD_BASE) {
        assert!(["true", "false"].contains(&enabled.as_str()));
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                "terminal {{ ligatures {enabled}; }}\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ NewPane; }}; }}; }}"
            ))
            .start();
        claim_first_terminal_and_wait_for_prompt(&yinz);
        let (status, output) = yinz.run_cli_action_reporting(CliAction::Reconfigure {
            kdl: None,
            file: None,
            write: false,
        });
        assert_ne!(status, 0, "{output}");
        for guidance in ["ligatures/font_ligatures", "--write", "entire fragment"] {
            assert!(output.contains(guidance), "{output}");
        }
        yinz.send_stdin(&keys::ctrl('y'));
        yinz.expect_pty_spawn().output(PROMPT);
        yinz.wait_until("stdin refusal preserved the original keybind", |grid| {
            grid.contains("Pane #2")
        });
        yinz.quit();
        return;
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    for enabled in [true, false] {
        for alias in ["ligatures", "font_ligatures"] {
            let fragment = format!(
                "terminal {{ {alias} {}; }}\nkeybinds {{ normal {{ bind \"Ctrl y\" {{ Quit; }}; }}; }}", !enabled
            );
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "reconfigure_ligatures_stdin_reports_refusal_before_applying_sibling_changes",
                    "--nocapture",
                ])
                .env(CHILD_BASE, enabled.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let written = child.stdin.take().unwrap().write_all(fragment.as_bytes());
            // Await even a failed pipe write, so no child survives an assertion failure.
            let output = child.wait_with_output().unwrap();
            assert!(
                written.is_ok() && output.status.success(),
                "{alias}, {enabled}: {written:?}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn watcher_sees_shared_plugin_repaint_after_last_interactive_client_detaches() {
    let dir = tempfile::tempdir().unwrap();
    let path = yinz_test_support::stage_sdk_peer(
        dir.path(),
        "watch",
        r#"pane
permissions "ReadCliPipes""#,
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\ndisable_splash_screen true")
        .with_layout(yinz_types::data::LayoutInfo::Stringified(format!(
            "layout {{ pane; pane focus=true {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",
            path.display()
        )))
        .start();
    yinz.wait_until("shared plugin ready", |grid| {
        grid.contains("before departure")
    });
    let watcher = yinz.attach_watcher(TERMINAL_SIZE);
    watcher.wait_until("watcher sees the shared plugin", |grid| {
        grid.contains("before departure")
    });
    yinz.detach_main_client();
    let (status, output) = yinz.run_cli_action_reporting(cli_pipe(None, Some("after departure")));
    assert_eq!(status, 0, "{output}");
    watcher.wait_until("watcher sees the plugin's new content", |grid| {
        grid.contains("after departure") && !grid.contains("before departure")
    });
    watcher.quit();
    yinz.quit();
}

#[test]
fn legacy_scheme_pipe_refused_without_loading_or_modifying_source() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("old.scm");
    let original = "(error \"retired source ran\")";
    std::fs::write(&path, original).unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .start();
    let terminal = session.expect_pty_spawn();
    let url = url::Url::from_file_path(&path).unwrap();
    let (status, reason) =
        session.run_cli_action_reporting(cli_pipe(Some(url.as_str()), Some("request")));
    assert_eq!(status, 2);
    assert!(reason.contains("plugin.kdl"), "{reason}");
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    terminal.output(b"STILL LIVE\r\n");
    session.wait_until("usable terminal after refusal", |grid| {
        grid.contains("STILL LIVE")
    });
    session.quit();
}

#[test]
fn send_keys_translates_escape_for_a_targeted_legacy_terminal_and_keeps_raw_bytes() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let pane_id = Some(format!("terminal_{}", terminal.terminal_id()));
    let sent = yinz.run_cli_action_reporting(CliAction::SendKeys {
        keys: vec!["Esc".into(), "x".into()],
        pane_id: pane_id.clone(),
    });
    assert_eq!(sent.0, 0, "{sent:?}");
    terminal.wait_for_stdin("legacy Escape then x", |stdin| stdin == b"\x1bx");
    let sent = yinz.run_cli_action_reporting(CliAction::Write {
        bytes: b"\x1b[27;1u".to_vec(),
        pane_id,
    });
    assert_eq!(sent.0, 0, "{sent:?}");
    terminal.wait_for_stdin("the literal CSI sequence", |stdin| {
        stdin == b"\x1bx\x1b[27;1u"
    });
    yinz.quit();
}

#[test]
fn send_keys_translates_until_an_unsupported_key_on_a_targeted_legacy_terminal() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let pane_id = format!("terminal_{}", terminal.terminal_id());
    let (status, reason) = yinz.run_cli_action_reporting(CliAction::SendKeys {
        keys: vec!["F24".into(), "F25".into(), "x".into()],
        pane_id: Some(pane_id.clone()),
    });
    assert_eq!(status, 2, "{reason}");
    assert!(
        reason.contains("F25") && reason.contains(&pane_id),
        "{reason}"
    );

    // A later literal write marks the end of the sequence and bypasses translation.
    let sent = yinz.run_cli_action_reporting(CliAction::Write {
        bytes: b"\x1b[57388;1u!".to_vec(),
        pane_id: Some(pane_id),
    });
    assert_eq!(sent.0, 0, "{sent:?}");
    let received = terminal.wait_for_stdin("the literal write", |bytes| bytes.ends_with(b"!"));
    assert_eq!(received, b"\x1b[45~\x1b[57388;1u!");
    yinz.quit();
}

#[test]
fn send_keys_translates_escape_and_extended_keys_for_a_targeted_kitty_terminal() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    terminal.disable_echo();
    terminal.output(b"\x1b[>1u\x1b[?u");
    let before =
        terminal.wait_for_stdin("Kitty mode enabled", |bytes| bytes.ends_with(b"\x1b[?1u"));
    let sent = yinz.run_cli_action_reporting(CliAction::SendKeys {
        keys: vec!["Esc".into(), "F24".into(), "F25".into(), "x".into()],
        pane_id: Some(format!("terminal_{}", terminal.terminal_id())),
    });
    assert_eq!(sent.0, 0, "{sent:?}");
    let received = terminal.wait_for_stdin("the final x", |bytes| bytes.ends_with(b"x"));
    assert_eq!(
        &received[before.len()..],
        b"\x1b[27;1u\x1b[57387;1u\x1b[57388;1ux"
    );
    yinz.quit();
}

#[test]
fn new_pane_with_just_a_directory_uses_the_servers_shell() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(r#"default_shell "/custom/shell""#)
        .start();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let mut request = new_pane_cli_action(&[], false, false, false, false);
    if let CliAction::NewPane { cwd, .. } = &mut request {
        *cwd = Some("/requested/path".into());
    }
    assert_eq!(yinz.run_cli_action(request), 0);
    let shell = yinz.expect_pty_spawn().run_command();
    assert_eq!(shell.command, std::path::Path::new("/custom/shell"));
    assert_eq!(shell.cwd, Some("/requested/path".into()));
    yinz.quit();
}

#[test]
fn an_in_place_plugin_closes_only_the_explicitly_requested_terminal() {
    let (mut yinz, _, target) = pipe_recipient_session_with_terminal();
    assert_eq!(
        yinz.run_cli_action(new_pane_cli_action(&["caller"], false, false, false, false)),
        0
    );
    let caller = yinz.expect_pty_spawn();
    let mut request = new_pane_cli_action(&[], false, false, false, false);
    if let CliAction::NewPane {
        plugin,
        in_place,
        close_replaced_pane,
        pane_id,
        ..
    } = &mut request
    {
        *plugin = Some("recipient".into());
        *in_place = true;
        *close_replaced_pane = true;
        *pane_id = Some(format!("terminal_{}", target.terminal_id()));
    }
    let mut missing = request.clone();
    if let CliAction::NewPane { pane_id, .. } = &mut missing {
        *pane_id = Some("terminal_999999".into());
    }
    assert_ne!(yinz.run_cli_action_in_pane(missing, &caller), 0);
    let panes = pipe_panes(&yinz);
    assert_eq!(panes.len(), 2);
    assert!(panes.iter().all(|p| !p.pane_info.is_plugin()));

    assert_eq!(yinz.run_cli_action_in_pane(request, &caller), 0);
    target.wait_for_exit();
    yinz.wait_until("recipient replaces the requested pane", |_| {
        let panes = pipe_panes(&yinz);
        panes.len() == 2 && panes.iter().any(|p| p.pane_info.is_plugin())
    });
    let remaining = pipe_panes(&yinz)
        .into_iter()
        .find(|p| !p.pane_info.is_plugin())
        .unwrap();
    assert_eq!(
        remaining.pane_info.id.legacy_parts(),
        (caller.terminal_id().get(), false)
    );
    yinz.quit();
}

#[test]
fn a_new_tabs_initial_command_runs_in_its_layout_directory() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);
    let mut action = new_tab(
        Some(r#"layout cwd="/project" { pane cwd="source"; }"#),
        &["pwd"],
        false,
    );
    let CliAction::NewTab {
        block_until_exit, ..
    } = &mut action
    else {
        unreachable!()
    };
    *block_until_exit = false;
    assert_eq!(yinz.run_cli_action(action), 0);
    let command = yinz.expect_pty_spawn().run_command();
    assert_eq!(command.command, std::path::Path::new("pwd"));
    assert_eq!(command.cwd, Some("/project/source".into()));
    yinz.quit();
}

#[test]
fn a_new_tabs_initial_command_uses_the_server_templates_subdirectory() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            r#"layout { new_tab_template { pane cwd="source"; }; tab { pane; }; }"#.into(),
        ))
        .start();
    yinz.expect_pty_spawn().output(b"INITIAL TAB READY\r\n");
    yinz.wait_until("initial tab loaded", |grid| {
        grid.contains("INITIAL TAB READY")
    });
    let mut action = new_tab(None, &["pwd"], false);
    let CliAction::NewTab {
        cwd,
        block_until_exit,
        ..
    } = &mut action
    else {
        unreachable!()
    };
    *cwd = Some("/project".into());
    *block_until_exit = false;
    assert_eq!(yinz.run_cli_action(action), 0);
    let command = yinz.expect_pty_spawn().run_command();
    assert_eq!(command.command, std::path::Path::new("pwd"));
    assert_eq!(command.cwd, Some("/project/source".into()));
    yinz.quit();
}

#[test]
fn session_usage_from_manifest_hook_stdin() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    use yinz_types::agent::{AgentEvent, AgentState};
    let example = include_str!("../../docs/AGENT_CLI.md")
        .split_once("yinz action agent-report --hook-json --kind demo-agent <<'JSON'\n")
        .unwrap()
        .1
        .split_once("\nJSON")
        .unwrap()
        .0;
    let binary =
        std::env::var_os("YINZ_TEST_WORKER_BINARY").expect("run via cargo x integration-test");
    let dir = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(dir.path().to_owned())
        .start();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let events = yinz.stream_events(&["agent_event", "pane_update"]);
    events.wait_for_event("PaneUpdate");
    let mut child = Command::new(binary)
        .args(["--session", yinz.session_name(), "--config-dir"])
        .arg(dir.path())
        .args([
            "action",
            "agent-report",
            "--hook-json",
            "--kind",
            "demo-agent",
            "--pane-id",
            &format!("terminal_{}", terminal.terminal_id()),
        ])
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_PANE_ID")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .env_remove("YINZ_REMOTE_CONTROL_SOCKET")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(example.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    events.wait_for_event("AgentEvent");
    let (_, streamed) = events
        .streamed_events()
        .into_iter()
        .find(|(kind, _)| kind == "AgentEvent")
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&streamed).unwrap();
    let event: AgentEvent = serde_json::from_value(json["AgentEvent"].clone()).unwrap();
    assert_eq!(event.kind, "demo-agent");
    assert_eq!(event.session_id.as_deref(), Some("demo-42"));
    assert_eq!(event.state, Some(AgentState::Idle));
    let usage = event.session_usage().unwrap();
    assert_eq!(usage.total_tokens, 150);
    assert_eq!(usage.cached_input_tokens, Some(80));
    assert_eq!(usage.reasoning_tokens, Some(10));
    let cost = usage.cost.unwrap();
    assert_eq!(
        (cost.micros, cost.currency.as_str(), cost.estimated),
        (12500, "USD", true)
    );
    yinz.quit();
}
