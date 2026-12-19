#![cfg(unix)]

//! Closing the last pane of a tab - by whatever road - never leaves the session broken: the
//! tab goes, and the session with it unless something asked it to stay, in which case the user
//! lands in a fresh tab rather than an empty one.

use std::fs;
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, keys, split_right_and_wait_for_prompt, start_yinz,
    LayoutInfo, TestRunner, TestSession, PROMPT, TERMINAL_SIZE,
};
use yinz_types::data::PaneListEntry;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::Size;

fn wait_for_goodbye(yinz: &TestSession, what: &str) {
    yinz.wait_until(what, |grid_snapshot| {
        grid_snapshot.contains("Bye from Yinz!")
    });
}

/// A session built from `layout` alone, with no background plugins to muddy the count of
/// what is in a tab.
fn yinz_with_layout(layout: &str) -> TestSession {
    TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(layout.to_owned()))
        .start()
}

#[test]
fn closing_the_only_pane_from_the_cli_ends_the_session() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    assert_eq!(
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(format!("terminal_{}", terminal.terminal_id())),
        }),
        0
    );

    wait_for_goodbye(&yinz, "yinz exited after the CLI closed the only pane");
    yinz.wait_for_exit();
}

#[test]
fn closing_the_only_tab_ends_the_session() {
    let mut yinz = start_yinz();
    claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('t'));
    yinz.send_stdin(&keys::key('x'));

    wait_for_goodbye(&yinz, "yinz exited after the only tab closed");
    yinz.wait_for_exit();
}

#[test]
fn a_floating_pane_as_the_last_pane_ends_the_session_when_it_exits() {
    let mut yinz = yinz_with_layout(
        r#"layout {
    pane
    floating_panes {
        pane x=10 y=2 width=40 height=10
    }
}"#,
    );
    let tiled = yinz.expect_pty_spawn_for(TerminalId::new(0));
    let floating = yinz.expect_pty_spawn_for(TerminalId::new(1));
    tiled.output(PROMPT);
    floating.output(b"floating prompt$ ");
    yinz.wait_until("both panes rendered", |grid_snapshot| {
        grid_snapshot.contains("floating prompt$ ")
    });

    // The tiled pane goes first; the floating one alone keeps the tab, and the session.
    tiled.exit(Some(0));
    floating.output(b"still here\r\n");
    yinz.wait_until("the floating pane survives its tiled neighbour", |s| {
        s.contains("still here")
    });

    floating.exit(Some(0));
    wait_for_goodbye(&yinz, "yinz exited after the last floating pane exited");
    yinz.wait_for_exit();
}

#[test]
fn the_last_member_of_a_stack_ends_the_session_when_it_exits() {
    let mut yinz = yinz_with_layout(
        r#"layout {
    pane stacked=true {
        pane
        pane
    }
}"#,
    );
    let first = yinz.expect_pty_spawn();
    let second = yinz.expect_pty_spawn();
    first.output(PROMPT);
    second.output(PROMPT);
    yinz.wait_until("the stack rendered", |grid_snapshot| {
        grid_snapshot.contains("$ ")
    });

    second.exit(Some(0));
    first.output(b"still here\r\n");
    yinz.wait_until("the remaining member survives", |s| {
        s.contains("still here")
    });

    first.exit(Some(0));
    wait_for_goodbye(&yinz, "yinz exited after the last stack member exited");
    yinz.wait_for_exit();
}

#[test]
fn a_fullscreen_last_pane_ends_the_session_when_it_exits() {
    let mut yinz = start_yinz();
    let first = claim_first_terminal_and_wait_for_prompt(&yinz);
    let second = split_right_and_wait_for_prompt(&yinz);

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('f'));
    second.output(b"fullscreen now\r\n");
    yinz.wait_until("the pane is fullscreen", |grid_snapshot| {
        grid_snapshot.contains("fullscreen now")
    });

    // The hidden pane exits behind the fullscreen one, then the fullscreen one does.
    first.exit(Some(0));
    second.output(b"still here\r\n");
    yinz.wait_until("the fullscreen pane survives", |s| s.contains("still here"));

    second.exit(Some(0));
    wait_for_goodbye(&yinz, "yinz exited after the fullscreen pane exited");
    yinz.wait_for_exit();
}

#[test]
fn a_held_last_pane_keeps_the_session_alive_until_it_is_closed() {
    let mut yinz = start_yinz();
    let shell = claim_first_terminal_and_wait_for_prompt(&yinz);
    assert_eq!(
        yinz.run_cli_action(CliAction::NewPane {
            direction: None,
            command: vec!["held-command".to_owned()],
            remote_host: None,

            plugin: None,
            cwd: None,
            floating: false,
            in_place: true,
            close_replaced_pane: true,
            pane_id: Some(format!("terminal_{}", shell.terminal_id())),
            name: None,
            close_on_exit: false,
            start_suspended: false,
            configuration: None,
            configuration_json: None,
            skip_plugin_cache: false,
            x: None,
            y: None,
            width: None,
            height: None,
            pinned: None,
            overlay: None,
            modal: None,
            stacked: false,
            blocking: false,
            block_until_exit_success: false,
            block_until_exit_failure: false,
            block_until_exit: false,
            unblock_condition: None,
            near_current_pane: false,
            no_focus: false,
            borderless: None,
            tab_id: None,
        }),
        0
    );
    let command = yinz.expect_pty_spawn();
    command.output(b"working\r\n");
    yinz.wait_until("the command pane took over the lone tab", |s| {
        s.contains("working")
    });

    // Held after its command exits: the tab bar says so, and the session goes on.
    command.exit(Some(0));
    yinz.wait_until("the pane is held after its command exits", |s| {
        s.contains("EXIT CODE: 0")
    });

    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('x'));
    wait_for_goodbye(&yinz, "yinz exited after the held pane was closed");
    yinz.wait_for_exit();
}

#[test]
fn a_detached_session_ends_when_its_last_pane_exits() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.detach_main_client();
    terminal.exit(Some(0));

    // Nobody is attached to see a goodbye; the server itself has to go.
    yinz.wait_for_exit();
}

#[test]
fn every_client_leaves_when_the_last_pane_closes() {
    let mut yinz = start_yinz();
    let terminal = claim_first_terminal_and_wait_for_prompt(&yinz);
    let second_client = yinz.attach_client(TERMINAL_SIZE);
    second_client.wait_until("the second client sees the prompt", |s| s.contains("$ "));

    terminal.exit(Some(0));

    wait_for_goodbye(&yinz, "the first client said goodbye");
    second_client.wait_until("the second client said goodbye", |s| {
        s.contains("Bye from Yinz!")
    });
    yinz.wait_for_exit();
}

/// A background plugin that asks for the quit to be confirmed, the way agent does mid-reply.
const GUARD_PLUGIN: &str = r#"
(define announced #f)
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("ChangeApplicationState" "ReadApplicationState"))
    (lambda (_)
      (yinz-command (hash "SetQuitNotice"
        (hash "notice" "the fixture is still working" "guard" #t)))
      (yinz-command (hash "Subscribe" '("TabUpdate"))))))
(define (update event)
  ;; Background plugins can load before the first tab exists.
  (when (and (not announced) (hash-contains? event "TabUpdate")
             (not (null? (hash-ref event "TabUpdate"))))
    (set! announced #t)
    (yinz-command (hash "RenameTabWithId" (list 0 "Guard ready"))))
  #f)
(define (render rows columns) "")
"#;

/// Write the fixture to disk with its permissions already granted, so no prompt has to be
/// answered: a background plugin asking would surface as a floating pane, which is exactly the
/// kind of selectable thing these tests must not have around.
fn write_guard_plugin(name: &str) -> String {
    let root = yinz_integration_tests::test_env::init().join(name);
    fs::create_dir_all(&root).unwrap();
    let path = root.join("guard.scm");
    fs::write(&path, GUARD_PLUGIN).unwrap();
    let url = format!("file:{}", path.display());
    let key = yinz_runtime::plugin_location::parse_plugin_location(&url, None)
        .unwrap()
        .to_string();
    let cache_path = yinz_integration_tests::test_env::paths()
        .permissions_cache()
        .to_path_buf();
    fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
    let mut cache = yinz_config::permission::PermissionCache::from_path(cache_path);
    cache.cache(
        key,
        vec![
            yinz_types::data::PermissionType::ChangeApplicationState,
            yinz_types::data::PermissionType::ReadApplicationState,
        ],
    );
    cache.write_to_file().unwrap();
    url
}

fn expect_replacement_shell(yinz: &TestSession, what: &str) {
    yinz.wait_until(what, |grid_snapshot| {
        grid_snapshot.contains("fresh shell$ ")
            && grid_snapshot.contains("Quit Yinz?")
            && grid_snapshot.contains("the fixture is still working")
    });
}

// The first shell must also be able to exit while the client is detached.
fn guarded_session(name: &str, replacement: &str) -> (TestSession, std::path::PathBuf) {
    let url = write_guard_plugin(name);
    let fifo = yinz_integration_tests::test_env::init()
        .join("home")
        .join(name);
    let script = format!(
        r#"
set -e
fifo="$HOME/{name}"
if [ ! -p "$fifo" ]; then
    mkfifo "$fifo"
    exec 3<>"$fifo"
    printf '$ '
    read -r line <&3
    exit 0
fi
if [ ! -d "$0.replaced" ]; then
    mkdir "$0.replaced"
    {replacement}
fi
printf 'fresh shell$ '
exec cat"#
    );
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{ \"{url}\"; }}"
        ))
        .start_with_plugin_server(&script);
    yinz.wait_until("initial shell and quit guard are ready", |s| {
        s.contains("Guard ready")
            && s.status_bar_appears()
            && s.cursor_is_at(yinz_integration_tests::col(2).row(2))
    });
    (yinz, fifo)
}

fn exit_first_shell(fifo: &std::path::Path) {
    use std::io::Write;
    let mut pipe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fifo)
        .unwrap();
    writeln!(pipe, "0").unwrap();
}

#[test]
fn a_guarded_session_replaces_its_last_tab_and_asks_before_quitting() {
    let (mut yinz, fifo) = guarded_session("last-pane-guard", ":");

    exit_first_shell(&fifo);

    // A fresh tab with a shell, and the confirmation over it saying why it is asking.
    expect_replacement_shell(&yinz, "a fresh shell comes up under the confirmation");

    yinz.send_stdin(&keys::ESC);
    yinz.wait_until(
        "cancelling leaves a usable shell in a tab with its chrome",
        |s| {
            !s.contains("Quit Yinz?")
                && s.contains("fresh shell$ ")
                // The replacement holds a later pane than the one that closed. Its name
                // changes from "Tab #2" to the shell's command once that is discovered.
                && s.tab_bar_line().is_some_and(|bar| bar.contains(" [1] "))
                && s.status_bar_appears()
        },
    );
    // The replacement is a later tab than the one that closed.
    let (status, json) = yinz.run_cli_action_reporting(CliAction::ListTabs {
        state: false,
        dimensions: false,
        panes: false,
        layout: false,
        all: false,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    let tabs: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
    assert_eq!(tabs.len(), 1, "{json}");
    assert_eq!(tabs[0]["tab_id"], 1, "{json}");

    // Closing that shell with the guard still up asks again.
    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('x'));
    expect_replacement_shell(
        &yinz,
        "the second close asks again over another fresh shell",
    );

    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    wait_for_goodbye(&yinz, "confirming the quit ends the session");
    yinz.wait_for_exit();
}

#[test]
fn a_guarded_session_with_nobody_attached_waits_for_a_client() {
    let (mut yinz, fifo) = guarded_session("last-pane-guard-detached", ":");

    yinz.detach_main_client();
    // The server drops the connection before the screen processes its detach instruction.
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let (status, clients) = yinz.run_cli_action_reporting(CliAction::ListClients);
        assert_eq!(status, 0, "{clients}");
        assert!(clients.contains("CLIENT_ID"), "{clients}");
        if clients
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count()
            == 1
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "screen still has attached clients: {clients}"
        );
    }
    exit_first_shell(&fifo);

    // The FIFO write can finish before the screen processes the shell exit.
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let (status, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(status, 0, "{json}");
        let panes: Vec<PaneListEntry> = serde_json::from_str(&json).unwrap();
        if panes.iter().all(|pane| pane.pane_info.is_plugin()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "terminal still present while detached: {json}"
        );
    }

    let client = yinz.attach_client(Size { cols: 80, rows: 24 });
    client.wait_until("the attaching client gets a fresh shell", |s| {
        s.contains("fresh shell$ ") && s.contains("Quit Yinz?")
    });
    client.send_stdin(&keys::TAB);
    client.send_stdin(&keys::ENTER);
    client.wait_until("confirming the quit ends the session", |s| {
        s.contains("Bye from Yinz!")
    });
    yinz.wait_for_exit();
}

fn replacement_exit_is_held(exit_before_render: bool) {
    let replacement = if exit_before_render {
        "exit 17"
    } else {
        "printf 'replacement ready$ '; read -r line; exit 17"
    };
    let (mut yinz, fifo) = guarded_session(
        if exit_before_render {
            "immediate"
        } else {
            "natural"
        },
        replacement,
    );
    exit_first_shell(&fifo);
    if !exit_before_render {
        yinz.wait_until("replacement rendered with confirmation", |s| {
            s.contains("replacement ready$") && s.contains("Quit Yinz?")
        });
        yinz.send_stdin(&keys::ESC);
        yinz.wait_until("confirmation cancelled", |s| !s.contains("Quit Yinz?"));
        yinz.send_stdin(&keys::ENTER);
    }
    yinz.wait_until("replacement exit is held", |s| s.contains("EXIT CODE: 17"));
    if exit_before_render {
        yinz.wait_until("confirmation over the held replacement", |s| {
            s.contains("Quit Yinz?")
        });
        yinz.send_stdin(&keys::ESC);
        yinz.wait_until("confirmation cancelled", |s| !s.contains("Quit Yinz?"));
    }
    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('x'));
    expect_replacement_shell(&yinz, "explicit close still replaces and confirms");
    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    wait_for_goodbye(&yinz, "confirmed quit");
    yinz.wait_for_exit();
}

#[test]
fn replacement_shell_natural_exit_is_held() {
    replacement_exit_is_held(false);
}

#[test]
fn replacement_shell_immediate_exit_is_held() {
    replacement_exit_is_held(true);
}

#[test]
fn collapsed_stack_commands_start_and_survive_expansion_with_full_frames() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\nstacked_pane_list false\npane_frame_style \"full\"")
        .with_layout(LayoutInfo::Stringified(
            "layout { pane stacked=true { pane; pane; }; }".into(),
        ))
        .start();
    let first = yinz.expect_pty_spawn_for(TerminalId::new(0));
    let second = yinz.expect_pty_spawn_for(TerminalId::new(1));
    for (pane, marker) in [(&first, "FIRST STARTED"), (&second, "SECOND STARTED")] {
        assert_eq!(
            yinz.run_cli_action(CliAction::FocusPaneId {
                pane_id: format!("terminal_{}", pane.terminal_id()),
            }),
            0
        );
        pane.output(marker.as_bytes());
        yinz.wait_until("expanded member displays its command output", |grid| {
            grid.contains(marker)
        });
        assert!(!pane.is_exited());
    }
    assert!(!first.is_exited());
    yinz.quit();
}
