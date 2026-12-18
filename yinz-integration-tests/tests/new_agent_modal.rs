#![cfg(unix)]

//! Where the new-agent modal's widgets really are on screen.
//!
//! The forms library records a rectangle for every widget as it draws it and hit-tests
//! clicks against those rectangles, so it can only be right if what the host draws lands
//! on the row the plugin printed it at. It used to not: the dialog padded its centred
//! rows out to its full width from an already-indented column, which ran past the pane,
//! wrapped, and - on the bottom row, where the help line sits whenever the dialog was
//! given exactly the rows it asked for - scrolled the whole frame up by one. Every widget
//! then answered to a click one row *below* itself, and the title scrolled off the top.

use yinz_integration_tests::{keys, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE};

/// The modal as the shipped config opens it, minus every background plugin: a floating
/// plugin pane that sizes itself to the dialog, with the mouse on.
const NEW_AGENT_CONFIG: &str = r#"mouse_mode true
keybinds {
  normal {
    bind "Ctrl b" {
      LaunchOrFocusPlugin "new-agent" {
        floating true
        move_to_focused_tab true
      }
    }
  }
}
plugins {
  new-agent location="yinz:new-agent"
}
load_plugins clear-defaults=true {
}
"#;

/// The modal as the shipped keybinding actually opens it: an overlay, and a modal one - the
/// collection whose frame the mouse can drag.
const NEW_AGENT_OVERLAY_CONFIG: &str = r#"mouse_mode true
keybinds {
  normal {
    bind "Ctrl b" {
      LaunchOrFocusPlugin "new-agent" {
        floating true
        overlay true
        modal true
        move_to_focused_tab true
      }
    }
  }
}
plugins {
  new-agent location="yinz:new-agent"
}
load_plugins clear-defaults=true {
}
"#;

const SHELL_ONLY: &str = r#"layout {
    pane
}
"#;

#[test]
fn duplicate_agent_never_shows_the_spawn_form() {
    duplicate_agent_shortcut(true);
}

#[test]
fn duplicate_of_a_shell_notifies_without_showing_the_spawn_form() {
    duplicate_agent_shortcut(false);
}

fn duplicate_agent_shortcut(is_agent: bool) {
    const CONFIG: &str = r#"
agent_pane_min_columns 80
agent_pane_min_rows 24
keybinds {
  normal {
    bind "Ctrl d" {
      LaunchPlugin "duplicate-agent" {
        floating true
        overlay true
        modal true
      }
    }
  }
}
plugins {
  duplicate-agent location="yinz:new-agent" { duplicate_focused true; }
  agent-service location="yinz:agent-service"
}
load_plugins clear-defaults=true { "agent-service"; }
"#;
    let layout = if is_agent {
        "layout { pane command=\"claude\"; }"
    } else {
        SHELL_ONLY
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(CONFIG)
        .with_layout(LayoutInfo::Stringified(layout.to_owned()))
        .start();
    let source = yinz.expect_pty_spawn();
    source.output(b"SOURCE READY\r\n");
    yinz.wait_until("the source pane is ready", |snapshot| {
        snapshot.contains("SOURCE READY")
    });
    // The duplicate plugin unloads once it has duplicated, so a pane it had would be gone by the
    // time the session is listed: every pane report it could have appeared in is kept instead.
    let pane_reports = yinz.stream_events(&["pane_update"]);
    pane_reports.wait_for_event("PaneUpdate");
    for attempt in 1..=if is_agent { 2 } else { 1 } {
        yinz.send_stdin(&keys::ctrl('d'));
        if is_agent {
            let agent = yinz.expect_pty_spawn();
            assert_eq!(agent.run_command().command.to_str(), Some("env"));
            assert_eq!(
                &agent.run_command().args[..7],
                [
                    "YINZ_CLAUDE_INLINE_HOOKS=1",
                    "yinz",
                    "agent",
                    "claude",
                    "--command",
                    "claude",
                    "--"
                ]
            );
            let marker = format!("DUPLICATE {attempt} READY");
            agent.output(format!("{marker}\r\n").as_bytes());
            yinz.wait_until("the duplicate is visible", |snapshot| {
                snapshot.contains(&marker)
            });
            let input = format!("duplicate-{attempt}");
            yinz.send_stdin(input.as_bytes());
            agent.wait_for_stdin("the duplicate has focus", |bytes| {
                bytes
                    .windows(input.len())
                    .any(|window| window == input.as_bytes())
            });
        } else {
            yinz.wait_until("duplication reports a non-agent pane", |snapshot| {
                snapshot.contains("the focused pane is not an agent")
            });
            let input = format!("source-{attempt}");
            yinz.send_stdin(input.as_bytes());
            source.wait_for_stdin("the source keeps focus", |bytes| {
                bytes
                    .windows(input.len())
                    .any(|window| window == input.as_bytes())
            });
        }
        assert!(!yinz.snapshot().contains("Create agent"));
        assert!(
            !String::from_utf8_lossy(&yinz.raw_bytes()).contains("Create agent"),
            "the form must never flash during duplication"
        );
        // Duplication runs headless: it adds the duplicate (or nothing, for a shell) and never a
        // plugin pane, not even a hidden one.
        let panes = list_panes(&yinz);
        let plugin_panes: Vec<_> = panes
            .iter()
            .filter(|pane| pane.pane_info.is_plugin())
            .collect();
        assert!(
            plugin_panes.is_empty(),
            "duplication left a plugin pane: {plugin_panes:#?}"
        );
        let expected_terminals = if is_agent { 1 + attempt } else { 1 };
        assert_eq!(panes.len(), expected_terminals, "{panes:#?}");
    }
    // Renaming the source is reported after everything the duplications did, so once its report
    // arrives the stream holds every report that could have listed the plugin.
    let (code, output) = yinz.run_cli_action_reporting(yinz_cli::args::CliAction::RenamePane {
        name: "DUPLICATION SETTLED".into(),
        pane_id: Some("terminal_0".into()),
    });
    assert_eq!(code, 0, "{output}");
    pane_reports.wait_for_event_matching("PaneUpdate", |json| json.contains("DUPLICATION SETTLED"));
    let reported_plugins: Vec<_> = pane_reports
        .streamed_events()
        .into_iter()
        .filter(|(event_type, _)| event_type == "PaneUpdate")
        .flat_map(|(_, json)| reported_plugin_urls(&json))
        .collect();
    assert!(
        reported_plugins.is_empty(),
        "a pane report listed a plugin pane during duplication: {reported_plugins:?}"
    );
    yinz.quit();
}

/// The plugin URL of every plugin pane one `PaneUpdate` lists, suppressed ones included.
fn reported_plugin_urls(json: &str) -> Vec<String> {
    let event: serde_json::Value = serde_json::from_str(json).unwrap();
    event["PaneUpdate"]["panes"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|panes| panes.as_array().unwrap().clone())
        .filter(|pane| pane["is_plugin"] == true)
        .map(|pane| pane["plugin_url"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Every pane in the session, suppressed ones included.
fn list_panes(yinz: &TestSession) -> Vec<yinz_types::data::PaneListEntry> {
    let (code, json) = yinz.run_cli_action_reporting(yinz_cli::args::CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{json}");
    serde_json::from_str(&json).unwrap()
}

/// The shipped `Agent n` binding still opens the modal: new-agent declares its pane unless it
/// runs as the duplicate, which `n` does not ask for.
#[test]
fn agent_mode_n_opens_the_new_agent_modal_in_a_pane() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("mouse_mode true\nload_plugins clear-defaults=true {\n}\n")
        .with_layout(LayoutInfo::Stringified(SHELL_ONLY.to_owned()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(b"AGENT MODE SOURCE READY\r\n");
    yinz.wait_until("source pane is on screen", |grid| {
        grid.contains("AGENT MODE SOURCE READY")
    });
    yinz.send_stdin(&keys::ctrl('e'));
    yinz.send_stdin(&keys::key('n'));
    yinz.wait_until("the new agent modal is up", |snapshot| {
        snapshot.contains("New agent")
            && snapshot.contains("Create and switch branch")
            && snapshot.contains("<Enter> open")
    });
    let modal: Vec<_> = list_panes(&yinz)
        .into_iter()
        .filter(|pane| pane.pane_info.is_plugin())
        .collect();
    assert_eq!(modal.len(), 1, "{modal:#?}");
    assert_eq!(
        modal[0].pane_info.process.plugin_url.as_deref(),
        Some("new-agent"),
        "{modal:#?}"
    );
    assert!(modal[0].pane_info.focus.is_focused && !modal[0].pane_info.focus.is_suppressed);
    yinz.quit();
}

fn open_modal(yinz: &TestSession) {
    let shell = yinz.expect_pty_spawn();
    // PTY creation precedes ApplyLayout; wait for the pane before sending its shortcut.
    shell.output(b"MODAL SOURCE READY\r\n");
    yinz.wait_until("source pane is on screen", |grid| {
        grid.contains("MODAL SOURCE READY")
    });
    yinz.send_stdin(&keys::ctrl('b'));
}

/// SGR mouse reports, 1-based, as `floating_pane_overlay.rs` sends them.
fn sgr_press(column: usize, line: usize) -> Vec<u8> {
    format!("\u{1b}[<0;{column};{line}M").into_bytes()
}
fn sgr_left_motion(column: usize, line: usize) -> Vec<u8> {
    format!("\u{1b}[<32;{column};{line}M").into_bytes()
}
fn sgr_release(column: usize, line: usize) -> Vec<u8> {
    format!("\u{1b}[<0;{column};{line}m").into_bytes()
}

/// The 0-based (column, row) of `needle` in the snapshot.
fn position_of(snapshot: &yinz_integration_tests::GridSnapshot, needle: &str) -> (usize, usize) {
    snapshot
        .text
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find(needle)
                .map(|byte_index| (line[..byte_index].chars().count(), row))
        })
        .unwrap_or_else(|| panic!("{needle} is not on the screen:\n{}", snapshot.text))
}

/// The other way the frame used to move: opening a list scrolled the form.
///
/// A dropdown is an overlay - it covers the rows under it and takes none of its own -
/// so the form has no reason to move when one opens. It used to anyway: the viewport
/// scrolled a row to reserve space for the list, which put the select at the top of the
/// form and took the field above it off screen.
#[test]
fn opening_a_dropdown_leaves_the_rest_of_the_form_where_it_was() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NEW_AGENT_CONFIG)
        .with_layout(LayoutInfo::Stringified(SHELL_ONLY.to_owned()))
        .start();
    open_modal(&yinz);
    let snapshot = yinz.wait_until("the new agent modal is up", |snapshot| {
        snapshot.contains("Create and switch branch")
            && snapshot.contains("[x]")
            && snapshot.contains("<Enter> open")
    });
    let title = position_of(&snapshot, "New agent");
    let project = position_of(&snapshot, "Project");
    let (column, row) = position_of(&snapshot, "Agent:");

    yinz.send_stdin(&sgr_press(column + 1, row + 1));
    yinz.send_stdin(&sgr_release(column + 1, row + 1));

    // An option that is only on screen while the list is open.
    let snapshot = yinz.wait_until("the agent list is open", |snapshot| {
        snapshot.contains("Cursor")
    });
    assert_eq!(
        position_of(&snapshot, "Project"),
        project,
        "the field above the select moved when the list opened:\n{}",
        snapshot.text
    );
    assert_eq!(
        position_of(&snapshot, "Agent:"),
        (column, row),
        "the select itself moved when its list opened:\n{}",
        snapshot.text
    );
    assert_eq!(
        position_of(&snapshot, "New agent"),
        title,
        "the dialog's title moved when the list opened:\n{}",
        snapshot.text
    );

    yinz.quit();
}

#[test]
fn a_click_on_a_form_widget_acts_on_the_widget_under_the_pointer() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NEW_AGENT_CONFIG)
        .with_layout(LayoutInfo::Stringified(SHELL_ONLY.to_owned()))
        .start();
    open_modal(&yinz);
    let snapshot = yinz.wait_until("the new agent modal is up", |snapshot| {
        snapshot.contains("Create and switch branch")
            && snapshot.contains("[x]")
            && snapshot.contains("<Enter> open")
    });
    // The dialog's own title, on the row that used to be scrolled off the top.
    assert!(
        snapshot.contains("New agent"),
        "the modal's title is missing, so the frame scrolled:\n{}",
        snapshot.text
    );

    let (column, row) = position_of(&snapshot, "Create and switch branch");
    yinz.send_stdin(&sgr_press(column + 1, row + 1));
    yinz.send_stdin(&sgr_release(column + 1, row + 1));

    let snapshot = yinz.wait_until("the checkbox under the pointer toggled", |snapshot| {
        snapshot
            .text
            .lines()
            .any(|line| line.contains("Create and switch branch") && line.contains("[ ]"))
    });
    assert!(
        snapshot.contains("New agent"),
        "the modal's title is missing, so the frame scrolled:\n{}",
        snapshot.text
    );

    yinz.quit();
}

/// The modal is an overlay, so it drags by its frame like any other - but it is the one overlay
/// that re-asserts its own placement on every `TabUpdate`, and a drag *is* a `TabUpdate`: moving
/// it reported session state, the plugin answered by asking for `x: None, y: 20%` again, and the
/// modal snapped back to where it started. It read as a popup that could not be moved at all.
#[test]
fn the_new_agent_modal_can_be_dragged_by_its_frame() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NEW_AGENT_OVERLAY_CONFIG)
        .with_layout(LayoutInfo::Stringified(SHELL_ONLY.to_owned()))
        .start();
    open_modal(&yinz);
    let snapshot = yinz.wait_until("the new agent modal is up", |snapshot| {
        snapshot.contains("Use worktree") && snapshot.contains("[x]")
    });
    let (column, row) = position_of(&snapshot, "New agent");

    // its top frame is the row above its title; carry it left and up
    let drag_to_column = column - 20;
    let drag_to_row = row - 1;
    yinz.send_stdin(&sgr_press(column + 1, row));
    yinz.send_stdin(&sgr_left_motion(drag_to_column + 1, drag_to_row));
    yinz.send_stdin(&sgr_release(drag_to_column + 1, drag_to_row));

    let snapshot = yinz.wait_until("the modal is where it was dropped", |snapshot| {
        snapshot.contains("New agent")
            && position_of(snapshot, "New agent") == (drag_to_column, drag_to_row)
    });
    assert!(
        snapshot.contains("Use worktree"),
        "the whole dialog moved with the frame, not just its title:\n{}",
        snapshot.text
    );

    // and it stays there: the plugin gets its `TabUpdate` for the drag either way, and the
    // position it would ask for is no longer the one that wins
    yinz.send_stdin(&keys::ctrl('b'));
    let snapshot = yinz.snapshot();
    assert_eq!(
        position_of(&snapshot, "New agent"),
        (drag_to_column, drag_to_row),
        "the modal went back to where it was opened:\n{}",
        snapshot.text
    );

    yinz.quit();
}

#[test]
fn normal_fork_shortcut_starts_a_new_pane_and_focuses_it() {
    normal_agent_shortcut("fork_focused", "codex");
}

#[test]
fn normal_duplicate_shortcut_starts_a_new_pane_and_focuses_it() {
    normal_agent_shortcut("duplicate_focused", "claude");
}

#[test]
fn normal_codex_duplicate_shortcut_starts_a_new_pane_and_focuses_it() {
    normal_agent_shortcut("duplicate_focused", "codex");
}

fn normal_agent_shortcut(action: &str, kind: &str) {
    let source_kind = if action == "fork_focused" {
        "claude"
    } else {
        kind
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            r#"
agent_pane_min_columns 80
agent_pane_min_rows 24
keybinds {{
  normal {{
    bind "Ctrl b" {{
      LaunchOrFocusPlugin "new-agent" {{ floating true; {action} true; }}
    }}
  }}
}}
plugins {{ new-agent location="yinz:new-agent"; }}
load_plugins clear-defaults=true {{ "yinz:agent-service"; }}
"#
        ))
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane command=\"{source_kind}\" cwd=\"/host/topic\"; }}"
        )))
        .start();
    let original = yinz.expect_pty_spawn();
    original.output(b"ORIGINAL AGENT\r\n");
    yinz.wait_until("the original agent is running", |s| {
        s.contains("ORIGINAL AGENT")
    });
    yinz.send_stdin(&keys::ctrl('b'));
    if action == "fork_focused" {
        yinz.wait_until("the normal fork picker", |s| {
            s.contains("forking claude in topic") && s.contains("Codex")
        });
        yinz.send_stdin(&keys::TAB);
        yinz.send_stdin(&keys::ENTER);
    }
    let new = yinz.expect_pty_spawn();
    assert_ne!(new.terminal_id(), original.terminal_id());
    let Some(yinz_types::input::command::TerminalAction::RunCommand(command)) =
        new.terminal_action()
    else {
        panic!("the shortcut must start a command");
    };
    if kind == "codex" {
        assert_eq!(command.command, std::path::PathBuf::from("yinz"));
        assert_eq!(command.args, ["agent", "codex", "--command", "codex", "--"]);
    } else if kind == "claude" {
        assert_eq!(command.command, std::path::PathBuf::from("env"));
        assert_eq!(
            &command.args[..7],
            [
                "YINZ_CLAUDE_INLINE_HOOKS=1",
                "yinz",
                "agent",
                "claude",
                "--command",
                "claude",
                "--"
            ]
        );
    } else {
        assert_eq!(command.command, std::path::PathBuf::from(kind));
    }
    assert_eq!(
        yinz_types::agent::kind_from_program_and_args(&command.command, &command.args).as_deref(),
        Some(kind)
    );
    assert_eq!(
        command.cwd.as_deref(),
        Some(std::path::Path::new("/host/topic"))
    );
    assert!(!original.is_exited());
    new.output(b"NEW AGENT\r\n");
    yinz.wait_until(
        "the picker closes and both agent panes are visible in the source tab",
        |s| s.contains("ORIGINAL AGENT") && s.contains("NEW AGENT") && !s.contains("Fork agent"),
    );
    yinz.send_stdin(b"NEW INPUT");
    new.wait_for_stdin("the new pane receives focus", |s| s.ends_with(b"NEW INPUT"));
    assert!(!original.stdin_bytes().ends_with(b"NEW INPUT"));
    yinz.quit();
}

#[test]
fn context_menu_agent_actions_keep_each_clients_source_and_tab() {
    use yinz_cli::args::CliAction;

    // The harness prepends provider-bin to PATH; replace its failing Codex stub.
    let provider_bin = yinz_integration_tests::test_env::init().join("provider-bin");
    let directory = tempfile::tempdir().unwrap();
    let alpha = directory.path().join("alpha");
    let beta = directory.path().join("beta");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::create_dir_all(&beta).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&beta)
        .status()
        .unwrap()
        .success());
    for kind in ["claude", "codex"] {
        yinz_test_support::write_warm_script(
            &provider_bin.join(kind),
            &format!(
                "#!/bin/sh\n[ \"$*\" = 'app-server daemon start' ] && exit 0\n[ \"$1\" = app-server ] && exit 1\nif [ \"$1\" = --remote ]; then printf '%s\\n' \"$PWD\" \"$@\" > duplicate-launch; fi\nprintf 'SOURCE {kind} %s\\n' \"$PWD\"\nwhile read line; do :; done\n"
            ),
        );
    }
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
mouse_mode true
mirror_session false
agent_pane_min_columns 80
agent_pane_min_rows 24
keybinds { normal { bind "Ctrl b" { GoToTab 2; }; }; }
hooks { context_menu "yinz:context-menu"; }
load_plugins clear-defaults=true { "yinz:context-menu"; "yinz:agent-service"; }
"#,
        )
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{\n tab name=\"first\" focus=true {{ pane command=\"{}\" cwd=\"{}\"; }}\n tab name=\"second\" {{ pane command=\"{}\" cwd=\"{}\"; }}\n}}",
            provider_bin.join("claude").display(), alpha.display(), provider_bin.join("codex").display(), beta.display()
        )))
        .start_with_plugin_server("#!/bin/sh\nprintf 'SHELL READY\\n'\nwhile read line; do :; done\n");
    yinz.wait_until("client A sees its source", |s| s.contains("SOURCE claude"));
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("client B attaches", |s| s.contains("SOURCE claude"));
    other.send_stdin(&keys::ctrl('b'));
    other.wait_until("client B has a separate tab", |s| {
        s.contains("SOURCE codex")
    });
    let panes = || {
        let (code, output) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: true,
            command: false,
            state: true,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{output}");
        serde_json::from_str::<Vec<serde_json::Value>>(&output).unwrap()
    };
    let sources: Vec<_> = panes()
        .into_iter()
        .filter(|p| p["is_plugin"] == false)
        .collect();
    assert_eq!(sources.len(), 2);
    for source in &sources {
        let kind = if source["tab_id"] == sources[0]["tab_id"] {
            "claude"
        } else {
            "codex"
        };
        assert_eq!(
            yinz.run_cli_action(CliAction::AgentReport {
                pane_id: Some(format!("terminal_{}", source["id"])),
                kind: Some(kind.into()),
                state: Some("idle".into()),
                detail: None,
                cwd: None,
                hook_json: false,
                clear: false,
                run_id: None,
            }),
            0
        );
    }
    // Under load the 100ms hook deadline can install the configured fallback.
    // With no selection, only that fallback shows Copy. Reopen it to request
    // a new hook response, while still requiring the agent actions to appear.
    macro_rules! open_agent_menu {
        ($client:expr, $description:literal) => {{
            let mut attempts = 0;
            loop {
                $client.send_stdin(b"\x1b[<2;5;5M\x1b[<2;5;5m");
                let menu = $client.wait_until($description, |s| {
                    s.contains("Copy")
                        || (s.contains("Duplicate agent") && s.contains("Fork agent"))
                });
                if menu.contains("Duplicate agent") {
                    break menu;
                }
                attempts += 1;
                assert!(attempts < 5, "hook repeatedly timed out: {}", $description);
                $client.send_stdin(&keys::ESC);
                $client.wait_until("configured fallback dismissed", |s| !s.contains("Copy"));
            }
        }};
    }
    open_agent_menu!(yinz, "A's agent menu");
    yinz.send_stdin(b"\x1b[B\x1b[B\r");
    yinz.wait_until("A's fork picker", |s| s.contains("forking claude in alpha"));
    let first_picker = panes()
        .into_iter()
        .find(|p| p["plugin_url"] == "yinz:new-agent")
        .unwrap();

    let menu = open_agent_menu!(other, "B's agent menu");
    let (column, row) = position_of(&menu, "Fork agent");
    other.send_stdin(&sgr_press(column + 1, row + 1));
    other.send_stdin(&sgr_release(column + 1, row + 1));
    other.wait_until("B's distinct fork picker", |s| {
        s.contains("forking codex in beta")
    });
    let listed = panes();
    let pickers: Vec<_> = listed
        .iter()
        .filter(|p| p["plugin_url"] == "yinz:new-agent")
        .collect();
    assert_eq!(pickers.len(), 2, "{listed:?}");
    let second_picker = pickers
        .iter()
        .find(|p| p["id"] != first_picker["id"])
        .unwrap();
    assert_ne!(second_picker["tab_id"], first_picker["tab_id"]);
    assert!(listed
        .iter()
        .any(|p| p["id"] == first_picker["id"] && p["tab_id"] == first_picker["tab_id"]));
    yinz.wait_until("A's picker retains its source", |s| {
        s.contains("forking claude in alpha") && !s.contains("forking codex")
    });

    other.send_stdin(&keys::ESC);
    other.wait_until("B closes its picker", |s| {
        s.contains("SOURCE codex") && !s.contains("Fork agent")
    });
    open_agent_menu!(other, "B's duplicate menu");
    other.send_stdin(b"\x1b[B\r");
    other.wait_until("duplicate opens for B", |s| {
        s.text.matches("SOURCE codex").count() >= 2
    });
    let launch = std::fs::read_to_string(beta.join("duplicate-launch")).unwrap();
    let arguments: Vec<_> = launch.lines().collect();
    assert_eq!(arguments[0], beta.to_str().unwrap());
    assert_eq!(arguments[1], "--remote");
    assert!(arguments[2].starts_with("unix://"));
    assert_eq!(&arguments[3..], ["--cd", beta.to_str().unwrap()]);
    let listed = panes();
    let spawned = listed
        .iter()
        .find(|p| p["is_plugin"] == false && !sources.iter().any(|source| source["id"] == p["id"]))
        .unwrap();
    assert_eq!(spawned["tab_id"], second_picker["tab_id"]);
    yinz.wait_until("A's picker remains open after B duplicates", |s| {
        s.contains("forking claude in alpha") && !s.contains("SOURCE codex")
    });
    other.quit();
    yinz.quit();
}

#[test]
fn fork_refuses_a_foreign_source_reference_even_when_the_terminal_id_exists() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
keybinds {
  normal {
    bind "Ctrl b" {
      LaunchOrFocusPlugin "new-agent" {
        floating true
        fork_focused true
        caller_terminal_pane_id "0"
        caller_terminal_pane_ref "ffffffffffff"
      }
    }
  }
}
plugins { new-agent location="yinz:new-agent"; }
load_plugins clear-defaults=true { "yinz:agent-service"; }
"#,
        )
        .with_layout(LayoutInfo::Stringified(
            r#"layout { pane command="claude" cwd="/host/topic"; }"#.into(),
        ))
        .start();
    let source = yinz.expect_pty_spawn();
    assert_eq!(source.terminal_id().get(), 0);
    source.output(b"LOCAL AGENT\r\n");
    yinz.wait_until("the local agent is visible", |s| s.contains("LOCAL AGENT"));
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("the fork picker opens", |s| {
        s.contains("forking claude in topic")
    });
    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the fork picker reports the stale source", |s| {
        s.contains("no longer available")
    });
    let terminals: Vec<_> = list_panes(&yinz)
        .into_iter()
        .filter(|entry| !entry.pane_info.is_plugin())
        .collect();
    assert_eq!(terminals.len(), 1, "{terminals:#?}");
    assert!(!source.is_exited());
    yinz.quit();
}
