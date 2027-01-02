//! Macros from a key, the palette and the command line, through a real server.
use super::*;

fn start(config: &str) -> yinz_integration_tests::TestSession {
    TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\npane_frame_style \"full\"\n{config}"
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start()
}

const REVIEW: &str = r#"
    macros {
        "Review branch" {
            description "A branch beside its log"
            arg "branch" default="main"
            new-tab name="on {branch}"
            WriteChars "git switch {branch}\n"
            split-right "git" "log" "{branch}" name="log of {branch}"
        }
    }
    keybinds { normal { bind "Alt r" { RunMacro "Review branch" branch="topic"; }; }; }
"#;

/// The steps build on each other: the text goes to the new tab's shell, and the log opens beside
/// that shell.
fn review_ran(yinz: &yinz_integration_tests::TestSession, branch: &str) {
    let shell = yinz.expect_pty_spawn();
    shell.output(b"REVIEW SHELL");
    let typed = format!("git switch {branch}\n");
    shell.wait_for_stdin("the text reaches the new tab", |bytes| {
        bytes == typed.as_bytes()
    });
    let log = yinz.expect_pty_spawn();
    log.output(b"REVIEW LOG");
    let Some(yinz_types::input::command::TerminalAction::RunCommand(command)) =
        log.terminal_action()
    else {
        panic!("expected a command");
    };
    assert_eq!(command.command, std::path::Path::new("git"));
    assert_eq!(command.args, ["log", branch]);
    yinz.wait_until("both panes are in the new tab", |grid| {
        grid.contains("REVIEW SHELL")
            && grid.contains("REVIEW LOG")
            && grid.contains(&format!("log of {branch}"))
    });
    yinz.send_stdin(b"x");
    log.wait_for_stdin("the last pane has focus", |bytes| bytes == b"x");
}

#[test]
fn a_key_runs_a_macro_with_its_arguments() {
    let mut yinz = start(REVIEW);
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    yinz.send_stdin(b"\x1br");
    review_ran(&yinz, "topic");
    assert!(root.stdin_bytes().is_empty());
    yinz.quit();
}

#[test]
fn the_palette_asks_for_the_arguments_of_a_macro() {
    let mut yinz = start(REVIEW);
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    palette_query(&yinz, "Review branch");
    yinz.wait_until("the form has the default", |grid| {
        grid.contains("branch:") && grid.contains("main")
    });
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(b"fix-1\r\r");
    review_ran(&yinz, "fix-1");
    yinz.quit();
}

#[test]
fn the_command_line_runs_a_macro_and_reports_its_failure() {
    let mut yinz = start(
        r#"
        macros {
            "Name" { arg "name"; rename-pane "{name}"; }
            "Lost" { switch-project "nowhere"; rename-pane "never"; }
        }
        "#,
    );
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    let run = |name: &str, args: &[(&str, &str)]| {
        yinz.run_cli_action(CliAction::RunMacro {
            name: name.into(),
            args: args
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        })
    };
    assert_eq!(run("Name", &[("name", "from-the-cli")]), 0);
    // The command returned only after the step was done.
    yinz.wait_until("pane renamed", |grid| grid.contains("from-the-cli"));
    assert_ne!(run("Lost", &[]), 0);
    assert_ne!(run("Nobody", &[]), 0);
    assert_ne!(run("Name", &[("nmae", "x")]), 0);
    yinz.wait_until("the name is as it was", |grid| {
        grid.contains("from-the-cli") && !grid.contains("never")
    });
    yinz.quit();
}

#[test]
fn the_step_after_a_move_to_a_new_tab_acts_on_the_moved_pane() {
    let mut yinz =
        start(r#"macros { "Apart" { split-right; move-pane-new; rename-pane "moved pane"; }; }"#);
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    let run = || {
        yinz.run_cli_action(CliAction::RunMacro {
            name: "Apart".into(),
            args: vec![],
        })
    };
    assert_eq!(run(), 0);
    let moved = yinz.expect_pty_spawn();
    moved.output(b"MOVED SHELL");
    yinz.wait_until("the moved pane has the name", |grid| {
        grid.contains("MOVED SHELL") && grid.contains("moved pane") && !grid.contains("$")
    });
    yinz.quit();
}

#[test]
fn a_macro_written_in_the_palette_is_saved_and_can_be_renamed_and_deleted() {
    let config_dir = yinz_integration_tests::test_env::init()
        .join("config")
        .join("palette-macros");
    std::fs::create_dir_all(&config_dir).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_frame_style \"full\"")
        .with_config_dir(config_dir.clone())
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    let managed = config_dir.join("config.d").join("yinz-managed.kdl");

    palette_query(&yinz, "Create macro…");
    yinz.wait_until("editor opened", |grid| grid.contains("Commands:"));
    yinz.send_stdin(b"Mark pane\rNames it\rrename-pane \"marked\"\r\r");
    yinz.wait_until("macro saved", |grid| {
        palette_closed(grid) && grid.contains("Completed: Save macro Mark pane")
    });
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(text.contains("rename-pane \"marked\""), "{text}");

    palette_query(&yinz, "Mark pane");
    yinz.wait_until("the new macro ran", |grid| grid.contains("marked"));

    let edit = |name: &str| {
        palette_query(&yinz, "Edit macro…");
        yinz.wait_until("macro list", |grid| {
            grid.contains("Edit macro") && grid.contains(name) && grid.contains("Esc Back")
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("editor opened", |grid| {
            grid.contains("Commands:") && grid.contains("Delete macro…")
        });
    };
    edit("Mark pane");
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(b"Tag pane\r\r\r\r");
    yinz.wait_until("macro renamed", |grid| {
        palette_closed(grid) && grid.contains("Completed: Save macro Tag pane")
    });
    let macros = |text: &str| {
        let config = yinz_config::config::Config::from_kdl(text, None).unwrap();
        config.macros.into_keys().collect::<Vec<_>>()
    };
    let text = std::fs::read_to_string(&managed).unwrap();
    assert_eq!(macros(&text), ["Tag pane"], "{text}");

    edit("Tag pane");
    yinz.send_stdin(b"\r\r\r\x1b[B\r");
    yinz.wait_until("deleting asks first", |grid| {
        grid.contains("Delete macro Tag pane?") && grid.contains("Cancel")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("macro deleted", |grid| {
        palette_closed(grid) && grid.contains("Completed: Delete macro Tag pane")
    });
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(macros(&text).is_empty(), "{text}");
    yinz.quit();
}

/// The step after the move must not act on the tab that the pane was meant to leave.
#[test]
fn a_macro_stops_if_its_pane_cannot_move() {
    let mut yinz = start(
        r#"
        macros {
            "Next" { move-pane-next; rename-pane "wrong pane"; }
            "Previous" { move-pane-previous; rename-pane "wrong pane"; }
            "Key next" { BreakPaneRight; rename-pane "wrong pane"; }
            "Key previous" { BreakPaneLeft; rename-pane "wrong pane"; }
            "Back" { new-tab; move-pane-previous; rename-pane "moved pane"; }
        }
        "#,
    );
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));
    let run = |name: &str| {
        yinz.run_cli_action(CliAction::RunMacro {
            name: name.into(),
            args: vec![],
        })
    };
    for name in ["Next", "Previous", "Key next", "Key previous"] {
        assert_ne!(run(name), 0, "{name}");
    }
    assert_eq!(run("Back"), 0);
    let moved = yinz.expect_pty_spawn();
    moved.output(b"MOVED SHELL");
    yinz.wait_until("the new pane is beside the first", |grid| {
        grid.contains("MOVED SHELL")
            && grid.contains("moved pane")
            && grid.contains("$")
            && !grid.contains("wrong pane")
    });
    yinz.quit();
}

#[test]
fn a_macro_that_cannot_be_saved_stays_in_its_form() {
    let config_dir = yinz_integration_tests::test_env::init()
        .join("config")
        .join("palette-macros-refused");
    let managed = config_dir.join("config.d").join("yinz-managed.kdl");
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_frame_style \"full\"")
        .with_config_dir(config_dir.clone())
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));

    std::fs::write(&managed, "macros {").unwrap();
    palette_query(&yinz, "Create macro…");
    yinz.wait_until("editor opened", |grid| grid.contains("Commands:"));
    yinz.send_stdin(b"Mark pane\rNames it\rrename-pane \"marked\"\r\r");
    yinz.wait_until("the form says why", |grid| {
        grid.contains("Changes refused")
            && grid.contains("Mark pane")
            && grid.contains("rename-pane \"marked\"")
    });

    std::fs::write(&managed, "").unwrap();
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("macro saved", |grid| {
        palette_closed(grid) && grid.contains("Completed: Save macro Mark pane")
    });
    let text = std::fs::read_to_string(&managed).unwrap();
    assert!(text.contains("rename-pane \"marked\""), "{text}");
    yinz.quit();
}

#[test]
fn the_palette_says_that_a_later_file_still_defines_a_macro() {
    let config_dir = yinz_integration_tests::test_env::init()
        .join("config")
        .join("palette-macros-later-file");
    let overlays = config_dir.join("config.d");
    std::fs::create_dir_all(&overlays).unwrap();
    let later = r#"macros { "Mark pane" { rename-pane "later"; }; }"#;
    std::fs::write(overlays.join("zz.kdl"), later).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{}}\npane_frame_style \"full\"\n{later}"
        ))
        .with_config_dir(config_dir.clone())
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |grid| grid.contains("$"));

    let edit = || {
        palette_query(&yinz, "Edit macro…");
        yinz.wait_until("macro list", |grid| {
            grid.contains("Edit macro") && grid.contains("Mark pane") && grid.contains("Esc Back")
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("editor opened", |grid| {
            grid.contains("Commands:") && grid.contains("Delete macro…")
        });
    };
    // The notice wraps, so its parts are on two rows.
    let overridden = |change: &str| {
        yinz.wait_until("the change is not called completed", |grid| {
            palette_closed(grid)
                && grid.contains(&format!("{change} macro Mark pane: another configuration"))
                && grid.contains("file still defines \"Mark pane\"")
        });
    };
    let managed = || std::fs::read_to_string(overlays.join("yinz-managed.kdl")).unwrap();

    edit();
    yinz.send_stdin(b"\r\r");
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(b"rename-pane \"edited\"\r\r");
    overridden("Save");
    assert!(managed().contains("edited"), "{}", managed());

    edit();
    yinz.send_stdin(b"\r\r\r\x1b[B\r");
    yinz.wait_until("deleting asks first", |grid| {
        grid.contains("Delete macro Mark pane?") && grid.contains("Cancel")
    });
    yinz.send_stdin(b"\x1b[B\r");
    overridden("Delete");
    assert!(managed().contains("remove"), "{}", managed());

    let run = CliAction::RunMacro {
        name: "Mark pane".into(),
        args: vec![],
    };
    assert_eq!(yinz.run_cli_action(run), 0);
    yinz.wait_until("the later file decides", |grid| {
        grid.contains("later") && !grid.contains("edited")
    });
    yinz.quit();
}

/// The plugin registers its actions some time after the step that loads it.
#[test]
fn a_macro_loads_a_plugin_and_opens_its_page() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
            load_plugins clear-defaults=true {}
            macros {
                "Layouts" {
                    LaunchPlugin "yinz:layout-palette" { floating true; }
                    plugin-action provider="layouts" action="layouts"
                }
            }
            "#,
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf 'READY$ '; exec cat");
    yinz.wait_until("shell ready", |grid| grid.contains("READY$"));
    let run = CliAction::RunMacro {
        name: "Layouts".into(),
        args: vec![],
    };
    assert_eq!(yinz.run_cli_action(run), 0);
    yinz.wait_until("the page of the plugin", |grid| {
        grid.contains("Layouts") && grid.contains("compact") && !grid.contains("Loading…")
    });
    yinz.quit();
}
