#![forbid(unsafe_code)]
#![cfg(unix)]

use yinz_types::internal_ids::TerminalId;
use yinz_types::plugin_data::REV_ABSENT;

use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    keys, test_env::TEST_HOSTNAME, LayoutInfo, TestRunner, PROMPT, TERMINAL_SIZE,
};

const DO: &[u8] = b"\x1b[112;7u"; // Ctrl+Alt+p, encoded with CSI u.

#[path = "unit/command_palette/last_project.rs"]
mod last_project;
#[path = "unit/command_palette/macros.rs"]
mod macros;

/// The prompt, then an echo of every line. Plugin servers own real PTYs.
const SHELL: &str = "printf '$ '; exec cat";

#[test]
fn command_palette_refreshes_shortcuts_after_reconfigure_without_input() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
            load_plugins clear-defaults=true {}
            pane_animations false
            default_mode "locked"
            keybinds clear-defaults=true {
                locked {
                    bind "Ctrl Alt p" { ToggleCommandPalette; }
                    bind "Ctrl g" { SwitchToMode "Normal"; }
                }
                normal {
                    bind "Ctrl p" { SwitchToMode "Pane"; }
                    bind "Ctrl b" { SwitchToMode "Tmux"; }
                }
                pane { bind "f" { ToggleFocusFullscreen; }; }
                tmux { bind "z" { ToggleFocusFullscreen; }; }
            }
            "#,
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    yinz.send_stdin(DO);
    yinz.wait_until("palette opened", |snapshot| {
        snapshot.contains("Do · Project:")
    });
    yinz.send_stdin(b"Fullscreen");
    yinz.wait_until("regular route wins over Tmux route", |snapshot| {
        snapshot.contains("> Fullscreen")
            && snapshot.contains("Ctrl p → f")
            && !snapshot.contains("Ctrl g →")
    });

    // No keyboard input or terminal output after opening and filtering the palette.
    for (kdl, hint, old_hint) in [
        (
            r#"keybinds { pane { unbind "f"; bind "x" { ToggleFocusFullscreen; }; }; }"#,
            "Ctrl p → x",
            "Ctrl p → f",
        ),
        (
            r#"keybinds { normal { unbind "Ctrl p"; bind "Ctrl o" { SwitchToMode "Pane"; }; }; }"#,
            "Ctrl o → x",
            "Ctrl p → x",
        ),
        (
            r#"keybinds { pane { unbind "x"; }; }"#,
            "Ctrl b → z",
            "Ctrl o → x",
        ),
        (r#"keybinds { tmux { unbind "z"; }; }"#, "", "Ctrl b → z"),
        (
            r#"keybinds { normal { bind "Alt f" { ToggleFocusFullscreen; }; }; }"#,
            "Alt f",
            "Ctrl b → z",
        ),
    ] {
        assert_eq!(
            yinz.run_cli_action(CliAction::Reconfigure {
                kdl: Some(kdl.into()),
                file: None,
                write: false,
            }),
            0
        );
        yinz.wait_until("open palette reflects the new bindings", |snapshot| {
            snapshot.contains("> Fullscreen")
                && snapshot.contains("Fullscreen/restore pane")
                && snapshot.contains("Esc Close")
                && snapshot.contains(hint)
                && !snapshot.contains(old_hint)
                && !snapshot.contains("Ctrl g →")
        });
    }
    assert!(shell.stdin_bytes().is_empty());
    yinz.quit();
}

#[test]
fn command_palette_receives_original_keys_before_write_bindings() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            r#"
            load_plugins clear-defaults=true {}
            default_mode "locked"
            keybinds {
                locked {
                    bind "Esc" { Write 27; }
                    bind "x" { WriteChars "remapped"; }
                    bind "n" { Write 65; WriteChars "second"; }
                }
            }
            "#,
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    let before = shell.stdin_bytes();
    yinz.send_stdin(DO);
    yinz.wait_until("palette opened", |snapshot| {
        snapshot.contains("Do · Project:")
    });
    yinz.send_stdin(b"x");
    yinz.wait_until("WriteChars preserves the original key", |snapshot| {
        snapshot.contains("> x") && !snapshot.contains("remapped")
    });
    yinz.send_stdin(b"n");
    yinz.wait_until("multiple writes insert the original key once", |snapshot| {
        snapshot.contains("> xn") && !snapshot.contains("second")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("Escape bound to Write dismisses the palette", |snapshot| {
        !snapshot.contains("Esc Close") && !snapshot.contains("> xn")
    });
    assert_eq!(shell.stdin_bytes(), before);
    yinz.send_stdin(b"xn\x1b");
    let expected = [before, b"remappedAsecond\x1b".to_vec()].concat();
    shell.wait_for_stdin(
        "bindings resume after dismissal without leaked input",
        |bytes| bytes == expected,
    );
    yinz.quit();
}

#[test]
fn command_palette_requires_visible_results_before_activation() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    yinz.send_stdin(DO);
    yinz.wait_until("compact palette opened", |snapshot| {
        snapshot.contains("Do · Project:") && !snapshot.contains("New pane")
    });
    yinz.send_stdin(b"\r\x1b[B");
    yinz.wait_until("Enter ignored and Down reveals commands", |snapshot| {
        snapshot.contains("New pane") && snapshot.contains("Esc Close")
    });
    let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: false,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0);
    let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
    assert_eq!(
        panes
            .as_array()
            .unwrap()
            .iter()
            .filter(|pane| pane["is_plugin"] == false)
            .count(),
        1,
        "{panes}"
    );
    yinz.send_stdin(&keys::ENTER);
    let child = yinz.expect_pty_spawn();
    child.output(b"CREATED FROM VISIBLE RESULT");
    yinz.wait_until("visible new-pane command activated", |snapshot| {
        snapshot.contains("CREATED FROM VISIBLE RESULT") && !snapshot.contains("Esc Close")
    });
    yinz.quit();
}

#[test]
fn command_palette_default_binding_captures_keys_and_paste_without_running_commands() {
    use yinz_types::{data::InputMode, input::actions::Action};

    let config = yinz_config::config::Config::from_default_assets().unwrap();
    for mode in config.keybinds.0.into_keys() {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config(
                r#"
                load_plugins clear-defaults=true {}
                keybinds {
                    normal { bind "Ctrl x" { WriteChars "unlocked"; }; }
                    locked { bind "Ctrl x" { WriteChars "locked"; }; }
                }
                "#,
            )
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            .start();
        let shell = yinz.expect_pty_spawn();
        shell.output(PROMPT);
        yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
        assert_eq!(
            yinz.run_actions_reporting(vec![Action::SwitchModeForAllClients { input_mode: mode }])
                .0,
            0,
        );
        let mut expected = shell.stdin_bytes();
        for close in [DO, keys::ESC.as_slice()] {
            yinz.send_stdin(DO);
            yinz.wait_until("palette opens with an empty query", |snapshot| {
                snapshot.contains("Do · Project:") && !snapshot.contains("New tab")
            });
            // The timed unlock prefix must not swallow the following g inside the palette.
            yinz.send_stdin(b"\x07g");
            yinz.wait_until(
                "Ctrl+g leaves the following key for the palette",
                |snapshot| snapshot.contains("> g"),
            );
            yinz.send_stdin(&keys::ctrl('u'));
            assert_eq!(
                yinz.run_actions_reporting(vec![
                    Action::SwitchToMode {
                        input_mode: InputMode::Normal
                    },
                    Action::SwitchModeForAllClients {
                        input_mode: InputMode::Normal
                    },
                ])
                .0,
                0,
            );
            // Ctrl+p normally enters Pane mode; it must stay inside the palette.
            yinz.send_stdin(&keys::ctrl('p'));
            yinz.send_stdin(b"N");
            yinz.send_stdin(b"\x1b[200~ew\npane\x1b[201~");
            yinz.wait_until("typing and paste filtered", |snapshot| {
                snapshot.contains("> New pane") && !snapshot.contains("New tab")
            });
            assert_eq!(shell.stdin_bytes(), expected, "{mode:?}");
            yinz.send_stdin(close);
            yinz.wait_until("toggle or Escape closes palette", |snapshot| {
                !snapshot.contains("Selected:") && !snapshot.contains("Esc Close")
            });
            if mode == InputMode::Notifications {
                // Browsing resumes after dismissal; leave it before checking terminal input.
                assert_eq!(
                    yinz.run_actions_reporting(vec![Action::SwitchToMode {
                        input_mode: InputMode::Normal,
                    }])
                    .0,
                    0
                );
            }
            yinz.send_stdin(b"still focused\x04");
            expected.extend_from_slice(b"still focused\x04");
            // Observe the server's keybinding mode without a quit binding ending the test.
            yinz.send_stdin(&keys::ctrl('x'));
            expected.extend_from_slice(if mode == InputMode::Locked {
                b"locked"
            } else {
                b"unlocked"
            });
            shell.wait_for_stdin(
                "original lock state and Ctrl+d passthrough restored",
                |bytes| bytes == expected,
            );
        }
        yinz.quit();
    }
}

#[test]
fn command_palette_captures_paste_before_every_mode_fallback() {
    for mode in ["renamepane", "renametab", "entersearch", "pane"] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                r#"
                load_plugins clear-defaults=true {{}}
                default_mode "{mode}"
                pane_frame_style "full"
                "#,
            ))
            .with_layout(LayoutInfo::Stringified(
                r#"layout {
                    pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                    pane
                }"#
                .into(),
            ))
            .start();
        let shell = yinz.expect_pty_spawn();
        shell.output(PROMPT);
        yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
        yinz.send_stdin(b"\x1b[200~base\x1b[201~");
        if mode != "pane" {
            yinz.wait_until("closed palette accepts rename/search paste", |snapshot| {
                snapshot.contains("base")
            });
        }
        // Opening and dismissing the palette also drains any ignored Pane-mode paste.
        yinz.send_stdin(DO);
        yinz.wait_until("palette opened", |snapshot| {
            snapshot.contains("Do · Project:")
        });
        yinz.send_stdin(&keys::ESC);
        let before = yinz.wait_until("baseline after dismissal", |snapshot| {
            !snapshot.contains("Do · Project:") && snapshot.tab_bar_appears()
        });
        let stdin_before = shell.stdin_bytes();
        yinz.send_stdin(DO);
        yinz.wait_until("palette reopened", |snapshot| {
            snapshot.contains("Do · Project:")
        });
        yinz.send_stdin("\x1b[200~café\n東京\x1b[201~".as_bytes());
        yinz.send_stdin("\x1b[200~Ω\x1b[201~".as_bytes());
        yinz.wait_until("each paste reaches the palette exactly once", |snapshot| {
            snapshot.contains("> café 東京Ω ")
        });
        yinz.send_stdin(&keys::ESC);
        let after = yinz.wait_until("palette dismissed", |snapshot| {
            !snapshot.contains("Do · Project:") && snapshot.tab_bar_appears()
        });
        yinz_integration_tests::assert_same_rendered_grid(
            &after,
            &before,
            &format!("paste must preserve the underlying {mode} state"),
        );
        assert_eq!(shell.stdin_bytes(), stdin_before, "{mode}");
        // Unlocked submodes return to Normal, where paste reaches the terminal.
        yinz.send_stdin("\x1b[200~é\x1b[201~".as_bytes());
        let expected = [stdin_before, "é".as_bytes().to_vec()].concat();
        shell.wait_for_stdin(
            "normal paste reaches the terminal after dismissal",
            |bytes| bytes == expected,
        );
        yinz.quit();
    }
}

#[test]
fn command_palette_closed_paste_reaches_normal_locked_and_synchronized_terminals() {
    use yinz_types::input::actions::Action;

    for mode in ["normal", "locked"] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                "load_plugins clear-defaults=true {{}}\ndefault_mode \"{mode}\""
            ))
            .with_layout(LayoutInfo::Stringified("layout { pane; pane; }".into()))
            .start();
        let first = yinz.expect_pty_spawn_for(TerminalId::new(0));
        let second = yinz.expect_pty_spawn_for(TerminalId::new(1));
        first.output(b"\x1b[?2004hFIRST");
        second.output(b"\x1b[?2004hSECOND");
        yinz.wait_until("both terminals enabled bracketed paste", |snapshot| {
            snapshot.contains("FIRST") && snapshot.contains("SECOND")
        });
        let pasted = "\x1b[200~café\n東京\x1b[201~".as_bytes();
        yinz.send_stdin(pasted);
        // The layout focuses the first pane.
        first.wait_for_stdin("paste reaches the focused terminal", |bytes| {
            bytes == pasted
        });
        assert!(second.stdin_bytes().is_empty());
        assert_eq!(
            yinz.run_actions_reporting(vec![Action::ToggleActiveSyncTab])
                .0,
            0
        );
        yinz.send_stdin(pasted);
        first.wait_for_stdin("synchronized paste reaches the focused pane", |bytes| {
            bytes == [pasted, pasted].concat()
        });
        second.wait_for_stdin("synchronized paste reaches the other pane", |bytes| {
            bytes == pasted
        });
        yinz.quit();
    }
}

#[test]
fn ctrl_r_recalls_a_past_prompt_from_the_archive_into_the_draft() {
    use agent_proto::{
        agents::{AgentRun, RunEntry, RunEntryKind, RunOutcome},
        store,
    };
    use yinz_types::data::PaneId;
    use yinz_types::plugin_data::REV_ABSENT;

    const CTRL_R: &[u8] = b"\x12";
    const BACKSPACE: &[u8] = b"\x7f";

    let root = yinz_integration_tests::test_env::init();
    let data = yinz_storage::data_access::DataAccess::sqlite(&root.join("data"));
    for definition in store::shared_defs() {
        data.plugin_data()
            .define_entity(store::SHARED, "test", &definition, false)
            .unwrap();
    }
    let prompt = |revision, text: &str| RunEntry {
        worker_id: None,
        conversation_turn_id: None,
        revision,
        event_id: None,
        kind: RunEntryKind::Prompt,
        text: text.into(),
        created_at_ms: Some(100 + revision as i64),
        tool: None,
    };
    let run = AgentRun {
        id: "codex:past-prompts".into(),
        pane_id: 1,
        yinz_session_name: "archived-session".into(),
        host_id: yinz_integration_tests::test_env::host_id(),
        origin_run_id: None,
        previous_run_id: None,
        start_cwd: None,
        session_id: "past-prompts".into(),
        kind: "codex".into(),
        cwd: Some(root.join("cwd").to_string_lossy().into_owned()),
        host: None,
        settings: Default::default(),
        bubblewrap: None,
        started_at_ms: 100,
        ended_at_ms: None,
        outcome: RunOutcome::Active,
        revision: 3,
        summarized_revision: 0,
        summary: None,
        entries: vec![
            prompt(1, "Deploy it\nreport back"),
            prompt(
                2,
                "<task-notification>\n<status>done</status>\n</task-notification>",
            ),
            prompt(3, "fix the flaky render test"),
        ],
    };
    data.plugin_data()
        .apply(
            store::SHARED,
            &agent_proto::agents::rows::run_mutations(&run, REV_ABSENT),
        )
        .unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    assert_eq!(
        yinz.run_cli_action(CliAction::AgentReport {
            pane_id: Some(PaneId::Terminal(shell.terminal_id()).to_string()),
            kind: Some("codex".into()),
            state: Some("idle".into()),
            detail: Some("palettepicker".into()),
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: Some(run.id.clone())
        }),
        0
    );
    yinz.send_stdin(DO);
    yinz.send_stdin(b"palettepicker");
    yinz.wait_until("live agent search", |s| {
        s.contains("codex") && s.contains("idle")
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("agent timeline", |s| s.contains("Latest / Refresh"));
    yinz.send_stdin(b"\t\t"); // Search -> messages -> prompt.
    yinz.send_stdin(b"draft");
    yinz.wait_until("typed draft", |s| s.contains("Prompt: [ draft"));

    // The draft seeds the search, and Esc returns to it untouched.
    yinz.send_stdin(CTRL_R);
    yinz.wait_until("seeded search finds nothing", |s| {
        s.contains("Past prompts") && s.contains("> draft") && s.contains("No matching prompts")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("draft restored", |s| s.contains("Prompt: [ draft"));

    yinz.send_stdin(CTRL_R);
    yinz.wait_until("seeded picker reopened", |s| s.contains("> draft"));
    yinz.send_stdin(&BACKSPACE.repeat("draft".len()));
    let listing = yinz.wait_until("every prompt, without machinery", |s| {
        // Both prompts also match the intermediate query "d" in reverse order.
        s.contains("> █")
            && !s.contains("Searching prompts")
            && s.contains("fix the flaky render test")
            && s.contains("Deploy it report back")
    });
    assert!(!listing.contains("task-notification"), "{listing}");
    let line = |needle: &str| {
        listing
            .lines()
            .iter()
            .position(|l| l.contains(needle))
            .unwrap()
    };
    assert!(
        line("fix the flaky render test") < line("Deploy it report back"),
        "newest first: {listing}"
    );

    // Fuzzy, not substring. Accepting keeps the line break and sends nothing.
    yinz.send_stdin(b"dply");
    yinz.wait_until("fuzzy results replace the list", |s| {
        s.contains("> dply")
            && !s.contains("Searching prompts")
            && s.contains("Deploy it report back")
            && !s.contains("fix the flaky render test")
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("draft replaced", |s| {
        s.contains("Prompt: [ Deploy it↵")
            && s.contains("[ report back")
            && !s.contains("Past prompts")
    });
    // Focus stays on the prompt field, ready for editing.
    yinz.send_stdin(b"!");
    yinz.wait_until("still editing the prompt", |s| {
        s.contains("Prompt: [ Deploy it↵") && s.contains("[ report back!")
    });
    yinz.quit();
}

fn palette_query(yinz: &yinz_integration_tests::TestSession, query: &str) {
    client_palette_query(yinz.main_client(), query);
}

fn client_palette_query(yinz: &yinz_integration_tests::TestClient, query: &str) {
    yinz.send_stdin(DO);
    // A repeated query must not match the previous opening's results before input is processed.
    yinz.wait_until("palette opened", |snapshot| {
        snapshot.contains("Do · Project:") && snapshot.contains("│> █")
    });
    yinz.send_stdin(query.as_bytes());
    yinz.wait_until("palette query rendered", |snapshot| {
        yinz_integration_tests::client_screen::palette_choice_ready(&snapshot.text, query, query)
    });
    yinz.send_stdin(&keys::ENTER);
}

/// No palette view is drawn. A pending action keeps the palette open but replaces `Esc Close` or
/// `Esc Back` with `Working…`, so a missing hint alone does not mean the palette closed. Until it
/// closes, it consumes input and the toggle key dismisses it instead of opening a new one.
fn palette_closed(snapshot: &yinz_integration_tests::GridSnapshot) -> bool {
    !["Do · Project:", "Esc Close", "Esc Back", "Working…"]
        .iter()
        .any(|text| snapshot.contains(text))
}

#[test]
fn palette_actions_must_finish_before_another_toggle() {
    let mut snapshot = yinz_integration_tests::GridSnapshot {
        text: String::new(),
        cursor: None,
        styles: Vec::new(),
    };
    for frame in ["Do · Project: demo", "Esc Close", "Esc Back", "Working…"] {
        snapshot.text = frame.into();
        assert!(!palette_closed(&snapshot), "{frame}");
    }
    snapshot.text = "demo $ ".into();
    assert!(palette_closed(&snapshot));
}

fn replace_name(yinz: &yinz_integration_tests::TestSession, name: &str) {
    yinz.wait_until("name form opened", |snapshot| snapshot.contains("Name:"));
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(name.as_bytes());
    yinz.send_stdin(b"\r\r");
}

#[test]
fn tab_group_palette_and_resurrection_preserve_names_membership_and_focus() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("session_serialization true\nserialize_pane_viewport true")
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(b"DEFAULT_GROUP_CONTENT");
    yinz.wait_until("default group ready", |grid| {
        grid.contains("DEFAULT_GROUP_CONTENT") && grid.tab_bar_appears()
    });
    palette_query(&yinz, "New tab group");
    let first = yinz.expect_pty_spawn();
    first.output(b"FIRST_GROUP_TAB");
    yinz.wait_until("created group ready", |grid| {
        grid.contains("Group 1") && grid.contains("FIRST_GROUP_TAB")
    });
    palette_query(&yinz, "Rename tab group…");
    replace_name(&yinz, "Work");
    yinz.wait_until("group renamed", |grid| {
        grid.lines()[0].contains("Work") && !grid.contains("Name:")
    });
    yinz.send_stdin(b"\x14n");
    let second = yinz.expect_pty_spawn();
    second.output(b"SECOND_GROUP_TAB");
    yinz.wait_until("second group tab ready", |grid| {
        grid.contains("SECOND_GROUP_TAB")
    });
    yinz.send_stdin(b"\x1bH");
    yinz.wait_until("default focused before saving", |grid| {
        grid.contains("DEFAULT_GROUP_CONTENT") && !grid.contains("SECOND_GROUP_TAB")
    });
    yinz.save_session();
    yinz.wait_for_serialized_session();
    yinz.quit();
    yinz.resurrect(TERMINAL_SIZE);
    for _ in 0..3 {
        yinz.expect_pty_spawn();
    }
    yinz.wait_until("groups restored with default focused", |grid| {
        grid.contains("DEFAULT_GROUP_CONTENT")
            && grid.lines()[0].contains("Work")
            && grid.tab_bar_appears()
    });
    palette_query(&yinz, "Switch tab group…");
    yinz.wait_until("group picker ready", |grid| {
        grid.contains("Switch tab group") && grid.contains("Esc Back")
    });
    yinz.send_stdin(b"Work");
    yinz.wait_until("group picker selects Work", |grid| grid.contains("› Work"));
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("saved group focus restored", |grid| {
        grid.contains("SECOND_GROUP_TAB") && !grid.contains("DEFAULT_GROUP_CONTENT")
    });
    palette_query(&yinz, "Close tab group…");
    yinz.wait_until("group closure asks for confirmation", |grid| {
        grid.contains("Close Work (2 tabs,") && grid.contains("Cancel")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("group and both tabs closed", |grid| {
        grid.contains("DEFAULT_GROUP_CONTENT") && !grid.contains("Work")
    });
    yinz.quit();
}

#[test]
fn command_palette_creates_renames_navigates_and_confirms_closing() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_frame_style \"full\"")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "Rename pane…");
    replace_name(&yinz, "palette-root");
    yinz.wait_until("root renamed", |snapshot| {
        snapshot.contains("palette-root") && !snapshot.contains("Name:")
    });

    palette_query(&yinz, "New pane…");
    yinz.wait_until("creation form opened", |snapshot| {
        snapshot.contains("Placement:")
    });
    yinz.send_stdin(b"palette-child\r/tmp\r\x1b[C\r\r");
    let child = yinz.expect_pty_spawn();
    child.output(b"CHILD");
    yinz.wait_until("named child created", |snapshot| {
        snapshot.contains("palette-child") && snapshot.contains("CHILD")
    });
    let Some(yinz_types::input::command::TerminalAction::RunCommand(command)) =
        child.terminal_action()
    else {
        panic!("expected shell command");
    };
    assert_eq!(command.cwd.as_deref(), Some(std::path::Path::new("/tmp")));
    yinz.send_stdin(b"child input");
    child.wait_for_stdin("new pane is focused", |bytes| {
        bytes.ends_with(b"child input")
    });
    assert!(root.stdin_bytes().is_empty());

    palette_query(&yinz, "New tab…");
    yinz.wait_until("new tab form opened", |snapshot| {
        snapshot.contains("Directory:")
    });
    yinz.send_stdin(b"palette-tab\r/tmp\r\r");
    let tab_shell = yinz.expect_pty_spawn();
    tab_shell.output(b"TAB CONTENT");
    yinz.wait_until("new tab focused", |snapshot| {
        snapshot.contains("TAB CONTENT") && !snapshot.contains("CHILD")
    });
    palette_query(&yinz, "Rename tab…");
    replace_name(&yinz, "palette-renamed-tab");
    yinz.wait_until("tab rename submitted", |snapshot| {
        !snapshot.contains("Name:") && snapshot.contains("TAB CONTENT")
    });

    let focus = |pane: &yinz_integration_tests::FakePtyHandle| {
        assert_eq!(
            yinz.run_cli_action(CliAction::FocusPaneId {
                pane_id: format!("terminal_{}", pane.terminal_id().get()),
            }),
            0
        );
    };
    focus(&root);
    yinz.wait_until("original pane focused", |snapshot| {
        snapshot.contains("CHILD") && !snapshot.contains("TAB CONTENT")
    });
    yinz.send_stdin(b"root input");
    root.wait_for_stdin("destination receives input", |bytes| bytes == b"root input");
    focus(&tab_shell);
    yinz.wait_until("tab destination focused", |snapshot| {
        snapshot.contains("TAB CONTENT") && !snapshot.contains("CHILD")
    });

    palette_query(&yinz, "Close tab…");
    yinz.wait_until("tab confirmation identifies target and count", |snapshot| {
        snapshot.contains("palette-renamed-tab")
            && snapshot.contains("1 panes")
            && snapshot.contains("Cancel")
    });
    yinz.send_stdin(&keys::ENTER); // default Cancel
    yinz.wait_until("cancel restores search", |snapshot| {
        snapshot.contains("> Close tab…")
    });
    assert!(!tab_shell.is_exited());
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("confirmation reopened", |snapshot| {
        snapshot.contains("Cancel")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("tab closed", |snapshot| {
        snapshot.contains("CHILD")
            && !snapshot.contains("TAB CONTENT")
            && !snapshot.contains("Cancel")
    });
    assert!(tab_shell.is_exited());

    focus(&child);
    palette_query(&yinz, "Close pane…");
    yinz.wait_until("pane confirmation identifies target", |snapshot| {
        snapshot.contains(&format!("Close [{}] palette-child", child.terminal_id()))
            && snapshot.contains("Cancel")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("child closed", |snapshot| {
        !snapshot.contains("CHILD")
            && !snapshot.contains("Cancel")
            && snapshot.contains("palette-root")
    });
    assert!(child.is_exited());
    yinz.quit();
}

/// The Find pickers reach panes and tabs the native palette just created. SDK builtins need a
/// real plugin server, so this half has real PTYs.
#[test]
fn command_palette_finds_created_tabs_and_panes() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\npane_frame_style \"full\"")
        .with_layout(LayoutInfo::Stringified("layout { pane name=\"palette-root\"; }".into()))
        .start_with_plugin_server("printf 'PANE-%s$ ' \"$YINZ_PANE_ID\"; exec cat");
    yinz.wait_until("shell ready", |s| s.contains("PANE-0$"));
    palette_query(&yinz, "New pane…");
    yinz.wait_until("creation form opened", |s| s.contains("Placement:"));
    yinz.send_stdin(b"palette-child\r/tmp\r\x1b[C\r\r");
    yinz.wait_until("named child created", |s| {
        s.contains("palette-child") && s.contains("PANE-1$")
    });
    palette_query(&yinz, "New tab…");
    yinz.wait_until("new tab form opened", |s| s.contains("Directory:"));
    yinz.send_stdin(b"palette-tab\r/tmp\r\r");
    yinz.wait_until("new tab focused", |s| {
        s.contains("PANE-2$") && !s.contains("PANE-1$")
    });
    palette_query(&yinz, "Rename tab…");
    replace_name(&yinz, "palette-renamed-tab");
    yinz.wait_until("tab rename submitted", |s| {
        !s.contains("Name:") && s.contains("PANE-2$")
    });

    // Direct pane destinations switch tabs as well as focus the pane.
    find_destination(
        &yinz,
        "Find pane…",
        "terminal_0",
        "[terminal_0] palette-root",
    );
    yinz.wait_until("original pane focused", |s| {
        s.contains("PANE-1$") && !s.contains("PANE-2$")
    });
    yinz.send_stdin(b"root input");
    yinz.wait_until("destination receives input", |s| {
        s.contains("PANE-0$ root input")
    });
    find_destination(
        &yinz,
        "Find tab…",
        "palette-renamed-tab",
        "palette-renamed-tab",
    );
    yinz.wait_until("tab destination focused", |s| {
        s.contains("PANE-2$") && !s.contains("PANE-1$")
    });
    find_destination(
        &yinz,
        "Find pane…",
        "palette-child",
        "[terminal_1] palette-child",
    );
    yinz.wait_until("child tab focused", |s| {
        s.contains("PANE-1$") && !s.contains("PANE-2$") && !s.contains("Esc Back")
    });
    yinz.send_stdin(b"child input");
    yinz.wait_until("child receives input", |s| {
        s.contains("PANE-1$ child input")
    });
    yinz.quit();
}

/// Choose the highlighted result for `query` in one of the session palette's Find pickers.
fn find_destination(
    yinz: &yinz_integration_tests::TestSession,
    command: &str,
    query: &str,
    row: &str,
) {
    highlight_destination(yinz, command, query, row);
    yinz.send_stdin(&keys::ENTER);
}

fn highlighted(snapshot: &yinz_integration_tests::GridSnapshot, row: &str) -> bool {
    snapshot
        .lines()
        .iter()
        .any(|line| line.contains('›') && line.contains(row))
}

fn highlight_destination(
    yinz: &yinz_integration_tests::TestSession,
    command: &str,
    query: &str,
    row: &str,
) {
    palette_query(yinz, command);
    yinz.wait_until("destination picker ready", |s| {
        s.contains("Esc Back") && !s.contains("Working")
    });
    yinz.send_stdin(query.as_bytes());
    yinz.wait_until("destination highlighted", |s| {
        s.contains(&format!("> {query}")) && highlighted(s, row) && !s.contains("Loading")
    });
}

#[test]
fn command_palette_new_session_validates_then_hands_off_name_and_directory() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "New session…");
    yinz.wait_until("session form opened", |snapshot| {
        snapshot.contains("Name (optional):")
    });
    yinz.send_stdin(b"bad/name\r\r");
    yinz.wait_until("invalid name rejected", |snapshot| {
        snapshot.contains("valid session name")
    });
    yinz.send_stdin(b"\x1b[A");
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(b".session-locks\r\x1b[B\r");
    yinz.wait_until("configuration preserves name", |s| {
        s.contains("Layout (type to search)") && s.contains(".session-locks")
    });
    yinz.send_stdin(b"\r\r/tmp\r\r");
    yinz.wait_until("reserved name rejected with configuration intact", |s| {
        s.contains("valid session name") && s.contains("Default") && s.contains("/tmp")
    });
    yinz.send_stdin(b"\x1b[A\x1b[A\x1b[A");
    yinz.send_stdin(&keys::ctrl('u'));
    let name = format!("{}-new", yinz.session_name());
    yinz.send_stdin(name.as_bytes());
    yinz.send_stdin(b"\r\r\r\r");
    let connection = yinz.take_session_switch();
    assert_eq!(
        connection.name.as_ref().map(|name| name.as_str()),
        Some(name.as_str())
    );
    assert_eq!(
        connection.cwd.as_deref(),
        Some(std::path::Path::new("/tmp"))
    );
    assert!(connection.layout.is_none(), "use default session layout");
    yinz.quit();
}

#[test]
fn command_palette_switches_to_a_live_session() {
    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    let mut destination = TestRunner::new(TERMINAL_SIZE)
        .skip_concurrency_slot()
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let destination_pane = destination.expect_pty_spawn();
    destination_pane.output(b"DESTINATION_SESSION\r\n$ ");

    source.wait_until("source ready", |snapshot| snapshot.contains("$"));
    palette_query(&source, "Switch session…");
    let current = format!("Local / {} — Current session", source.session_name());
    source.wait_until("the picker marks the current session", |s| {
        s.contains(&current)
    });
    source.send_stdin(destination.session_name().as_bytes());
    source.wait_until("live session is offered", |snapshot| {
        snapshot.contains(&format!("> {}", destination.session_name()))
            && snapshot.contains(&format!("› Local / {}", destination.session_name()))
            && snapshot.contains("Running")
            && !snapshot.contains("Loading")
    });
    source.send_stdin(&keys::ENTER);
    source.wait_until("destination attached", |s| {
        s.contains("DESTINATION_SESSION") && !s.contains("Esc Back")
    });
    source.send_stdin(b"destination input");
    destination_pane.wait_for_stdin("input reached destination", |bytes| {
        bytes == b"destination input"
    });
    // The source reaps every child of this process, so the destination ends first. Its clients
    // include the one that left the source, whose server is ended by name.
    destination.quit();
    yinz_session::sessions::kill_session(
        &yinz_integration_tests::test_env::paths(),
        &yinz_types::internal_ids::SessionName::new(source.session_name()),
    )
    .unwrap();
    source.wait_for_exit();
}

#[test]
fn command_palette_saves_and_renames_the_session() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\nsession_serialization false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "Save current session");
    yinz.wait_for_serialized_session();
    yinz.wait_until("save dismissed palette", palette_closed);
    palette_query(&yinz, "Rename current session…");
    let name = format!("{}-renamed", yinz.session_name());
    replace_name(&yinz, &name);
    yinz.wait_until("rename dismissed palette", |snapshot| {
        !snapshot.contains("Name:")
    });
    // Screen queue ordering makes a subsequent palette show the new session name.
    palette_query(&yinz, "Rename current session…");
    yinz.wait_until("renamed session prefilled", |snapshot| {
        snapshot.contains(&name)
    });
    yinz.send_stdin(&keys::ESC);
    yinz.send_stdin(&keys::ESC);
    yinz.quit();
}

#[test]
fn command_palette_detaches_only_its_client() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let pane = yinz.expect_pty_spawn();
    pane.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("other client ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "Detach");
    yinz.wait_until_raw_output("palette detached client", |bytes| {
        String::from_utf8_lossy(bytes).contains("Bye from Yinz!")
    });
    other.send_stdin(b"still attached");
    pane.wait_for_stdin("other client still works", |bytes| {
        bytes == b"still attached"
    });
    assert!(!pane.is_exited());
    other.quit();
    pane.exit(Some(0));
    yinz.wait_for_exit();
}

#[test]
fn command_palette_offers_saved_sessions_and_keeps_source_when_resurrection_fails() {
    use yinz_runtime::session_checkpoint::write_checkpoint;
    let paths = yinz_integration_tests::test_env::paths();
    std::fs::create_dir_all(paths.session_info_dir()).unwrap();
    let saved = tempfile::Builder::new()
        .prefix("exited-")
        .tempdir_in(paths.session_info_dir())
        .unwrap();
    let name = saved.path().file_name().unwrap().to_str().unwrap();
    write_checkpoint(
        saved.path(),
        "",
        &("layout { pane; }".into(), Default::default()),
    )
    .unwrap();
    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    source.wait_until("source ready", |snapshot| snapshot.contains("$"));
    palette_query(&source, "Switch session…");
    source.wait_until("session picker ready", |s| {
        s.contains("Esc Back") && !s.contains("Working")
    });
    source.send_stdin(name.as_bytes());
    source.wait_until("exited session is offered", |snapshot| {
        snapshot.contains(&format!("> {name}"))
            && snapshot.contains(&format!("› Local / {name}"))
            && snapshot.contains("Saved")
            && !snapshot.contains("Loading")
    });
    source.send_stdin(&keys::ENTER);
    // This in-process client's executable is the test runner, so it cannot bootstrap a server.
    // Successful saved-session attachment is covered by the real SSH fixture.
    source.wait_until("resurrection failure stays in the picker", |s| {
        s.contains("resurrection failed")
    });
    source.send_stdin(DO);
    source.send_stdin(b"still here");
    source.wait_until("failed resurrection preserves source input", |s| {
        s.contains("$ still here")
    });

    source.quit();
}

fn palette_project() -> tempfile::TempDir {
    let repository = tempfile::tempdir_in(yinz_test_support::sandbox_fixture_parent()).unwrap();
    let root = repository.path().canonicalize().unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
        vec![
            "worktree",
            "add",
            ".worktrees/palette",
            "-b",
            "palette-branch",
        ],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let test_root = yinz_integration_tests::test_env::init();
    let data = yinz_storage::data_access::DataAccess::sqlite(&test_root.join("data"));
    for definition in agent_proto::store::shared_defs() {
        data.plugin_data()
            .define_entity(agent_proto::store::SHARED, "test", &definition, false)
            .unwrap();
    }
    let project =
        agent_proto::projects::validate("palette-project", root.to_str().unwrap()).unwrap();
    data.plugin_data()
        .apply(
            agent_proto::store::SHARED,
            &[agent_proto::projects::to_mutation(&project)],
        )
        .unwrap();
    repository
}

#[test]
fn command_palette_launches_agent_in_selected_worktree_and_focuses_it() {
    let repository = palette_project();
    let root = repository.path().canonicalize().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane cwd={:?}; }}",
            root.to_str().unwrap()
        )))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    yinz.send_stdin(DO);
    yinz.wait_until("palette open", |s| s.contains("Do · Project:"));
    yinz.send_stdin(b"claude project");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("caller repository offered", |s| {
        s.contains("Caller’s repository")
    });
    yinz.send_stdin(b"palette-project");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("searchable worktrees", |s| s.contains("palette-branch"));
    yinz.send_stdin(b"palette-branch");
    yinz.send_stdin(&keys::ENTER);
    let agent = yinz.expect_pty_spawn();
    let command = agent.run_command();
    assert_eq!(command.cwd, Some(root.join(".worktrees/palette")));
    assert_eq!(
        yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
        Some("claude")
    );
    agent.output(b"PALETTE AGENT READY\r\n");
    yinz.wait_until("palette closes after launch", |s| {
        s.contains("PALETTE AGENT READY") && !s.contains("Do · Project:")
    });
    yinz.send_stdin(b"focused-agent");
    agent.wait_for_stdin("new agent is focused", |bytes| {
        bytes.ends_with(b"focused-agent")
    });
    assert!(!shell
        .stdin_bytes()
        .windows(13)
        .any(|s| s == b"focused-agent"));
    yinz.quit();
}

fn assert_tab_groups(yinz: &yinz_integration_tests::TestSession, tabs_per_group: &[usize]) {
    let (status, output) = yinz.run_cli_action_reporting(CliAction::ListTabGroups { json: true });
    assert_eq!(status, 0, "{output}");
    let groups: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
    let counts: Vec<_> = groups
        .iter()
        .map(|group| group["tab_ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(counts, tabs_per_group, "{output}");
    assert_eq!(groups.last().unwrap()["active"], true, "{output}");
}

#[test]
fn command_palette_launches_agents_in_new_tabs_and_tab_groups() {
    launch_agents_in_tabs(false);
}

#[cfg(target_os = "linux")]
#[test]
fn command_palette_sandbox_inherits_the_primary_environment_in_both_tab_destinations() {
    launch_agents_in_tabs(true);
}

fn sandbox_layout(root: &std::path::Path) -> String {
    // An implicit tab would also make this command the template for every new tab.
    format!("layout {{ tab {{ pane command=\"sh\" cwd={root:?} bubblewrap={root:?}; }}; }}")
}

fn launch_agents_in_tabs(sandboxed: bool) {
    use yinz_types::command::PaneTarget;
    let repository = palette_project();
    let project = repository.path().canonicalize().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let (layout, target) = if sandboxed {
        let test_root = yinz_integration_tests::test_env::init();
        yinz_test_support::write_warm_script(
            &test_root.join("provider-bin/bwrap"),
            "echo 'bubblewrap 0.10.0'",
        );
        let metadata = yinz_integration_tests::test_env::paths()
            .xdg_data_dir()
            .join("bubblewrap/environments")
            .join(yinz_config::project_config::root_key(&project));
        std::fs::create_dir_all(&metadata).unwrap();
        std::fs::write(
            metadata.join("accepted.json"),
            serde_json::to_vec(&serde_json::json!({
                "root": project, "ready": true,
                "declaration": {"mounts": [], "paths": [], "env": {}, "inherit": [],
                    "seeds": [], "setup": [], "checks": []}
            }))
            .unwrap(),
        )
        .unwrap();
        (
            sandbox_layout(&project),
            PaneTarget::Bubblewrap {
                root: project.clone(),
            },
        )
    } else {
        let root = cwd.path().canonicalize().unwrap();
        (
            format!("layout {{ pane cwd={root:?}; }}"),
            PaneTarget::Local,
        )
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified(layout))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(b"ORIGINAL SHELL\r\n");
    yinz.wait_until("shell ready", |s| s.contains("ORIGINAL SHELL"));

    let choose_project = |destination: &str| {
        palette_query(&yinz, &format!("Spawn claude agent in {destination}…"));
        yinz.wait_until("choose a project before opening a tab", |s| {
            s.contains("Choose project") && s.contains("palette-project")
        });
        yinz.send_stdin(b"palette-project\r");
        yinz.wait_until("choose or create a worktree", |s| {
            s.contains("palette-project · Worktrees") && s.contains("palette-branch")
        });
    };
    choose_project("new tab group");
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back to the selected project", |s| {
        s.contains("Choose project") && s.contains("› palette-project")
    });
    yinz.send_stdin(DO);
    yinz.wait_until("cancelled before choosing a worktree", palette_closed);
    assert_tab_groups(&yinz, &[1]);

    for (destination, query, checkout, marker, groups) in [
        (
            "new tab",
            "palette-branch",
            project.join(".worktrees/palette"),
            "FIRST AGENT",
            &[2][..],
        ),
        (
            "new tab group",
            "new-topic",
            project.join(".worktrees/new-topic"),
            "SECOND AGENT",
            &[2, 1][..],
        ),
        (
            "new tab",
            "main",
            project.clone(),
            "PRIMARY AGENT",
            &[2, 2][..],
        ),
    ] {
        choose_project(destination);
        yinz.send_stdin(query.as_bytes());
        yinz.wait_until("worktree selection", |s| {
            s.contains(&format!("› {query}")) || s.contains(&format!("› Create worktree ‘{query}’"))
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("checkout launch accepted", palette_closed);
        let agent = yinz.expect_pty_spawn();
        let command = agent.run_command();
        assert_eq!(command.cwd, Some(checkout));
        assert_eq!(command.target, target);
        assert_eq!(
            yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
            Some("claude")
        );
        agent.output(marker.as_bytes());
        yinz.wait_until("agent in its own tab", |s| {
            s.contains(marker) && !s.contains("ORIGINAL SHELL") && palette_closed(s)
        });
        yinz.send_stdin(b"agent-input");
        agent.wait_for_stdin("new agent has focus", |bytes| {
            bytes.ends_with(b"agent-input")
        });
        assert_tab_groups(&yinz, groups);
    }
    yinz.quit();
}

#[test]
fn command_palette_confirms_host_worktree_before_creating_a_tab_or_checkout() {
    let repository = palette_project();
    let checkout = repository
        .path()
        .canonicalize()
        .unwrap()
        .join(".worktrees/host-branch");
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified(sandbox_layout(&root)))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Spawn codex agent in new tab group…");
    yinz.wait_until("host project offered", |s| s.contains("palette-project"));
    yinz.send_stdin(b"palette-project\r");
    yinz.wait_until("choose worktree", |s| {
        s.contains("palette-project · Worktrees")
    });
    yinz.send_stdin(b"host-branch");
    for cancel in [true, false] {
        yinz.wait_until("worktree query", |s| {
            s.contains("› Create worktree ‘host-branch’")
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("explicit host confirmation", |s| {
            s.contains("Cancel")
                && s.contains("Launch on host")
                && s.contains("Bubblewrap")
                && s.contains("host-branch")
                && s.contains("codex")
        });
        assert!(!checkout.exists());
        yinz.assert_no_pty_spawn();
        assert_tab_groups(&yinz, &[1]);
        if cancel {
            yinz.send_stdin(&keys::ENTER);
        }
    }
    yinz.send_stdin(b"\x1b[B\r");
    let agent = yinz.expect_pty_spawn();
    let command = agent.run_command();
    assert!(command.target.is_local());
    assert_eq!(command.cwd.as_ref(), Some(&checkout));
    assert_eq!(
        yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
        Some("codex")
    );
    agent.output(b"HOST AGENT READY");
    yinz.wait_until("host launch completed", |s| {
        s.contains("HOST AGENT READY") && palette_closed(s)
    });
    assert_tab_groups(&yinz, &[1, 1]);
    yinz.quit();
}

#[test]
fn command_palette_duplicates_and_forks_into_the_source_tab() {
    let cwd = tempfile::tempdir().unwrap();
    for (action, kind) in [
        ("Duplicate focused agent", "codex"),
        ("Fork focused agent", "cursor"),
    ] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config("load_plugins clear-defaults=true {}\npane_animations false")
            .with_layout(LayoutInfo::Stringified(format!(
                "layout {{ tab name=\"source\" focus=true {{ pane command=\"codex\" cwd={:?}; }}; tab name=\"spare\" {{ pane; }}; }}",
                cwd.path().to_str().unwrap()
            )))
            .start();
        let source = yinz.expect_pty_spawn_for(TerminalId::new(0));
        yinz.expect_pty_spawn_for(TerminalId::new(1)).output(PROMPT);
        source.output(b"SOURCE AGENT\r\n");
        yinz.wait_until("source agent is visible", |s| s.contains("SOURCE AGENT"));
        assert_eq!(
            yinz.run_cli_action(CliAction::AgentReport {
                pane_id: Some(format!("terminal_{}", source.terminal_id())),
                kind: Some("codex".into()),
                state: Some("idle".into()),
                detail: None,
                cwd: Some(cwd.path().to_owned()),
                hook_json: false,
                clear: false,
                run_id: None,
            }),
            0
        );
        palette_query(&yinz, action);
        if kind == "cursor" {
            yinz.wait_until("fork offers providers", |s| s.contains("Choose agent"));
            yinz.send_stdin(b"cursor");
            yinz.wait_until("cursor is selected", |s| s.contains("› cursor"));
            yinz.send_stdin(&keys::ENTER);
        }
        let child = yinz.expect_pty_spawn();
        let command = child.run_command();
        assert_eq!(command.cwd.as_deref(), Some(cwd.path()));
        let executable = if kind == "cursor" {
            "cursor-agent"
        } else {
            kind
        };
        assert_eq!(
            yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
            Some(executable)
        );
        child.output(b"CHILD AGENT\r\n");
        yinz.wait_until("both agents share the source tab", |s| {
            s.contains("SOURCE AGENT") && s.contains("CHILD AGENT") && palette_closed(s)
        });
        yinz.send_stdin(b"child-input");
        child.wait_for_stdin("new agent is focused", |bytes| {
            bytes.ends_with(b"child-input")
        });
        assert!(!source.stdin_bytes().ends_with(b"child-input"));
        yinz.quit();
    }
}

#[test]
fn command_palette_creates_a_project_and_focuses_its_agent() {
    create_project_and_launch_agent("Spawn claude agent in project…", &[1], false);
}

#[test]
fn command_palette_creates_a_project_and_launches_in_the_requested_tab() {
    create_project_and_launch_agent("Spawn claude agent in new tab…", &[2], false);
}

#[test]
fn command_palette_confirms_host_creation_after_new_project_details() {
    create_project_and_launch_agent("Spawn claude agent in new tab group…", &[1, 1], true);
}

fn create_project_and_launch_agent(command: &str, tabs_per_group: &[usize], sandboxed: bool) {
    use agent_proto::store;
    use yinz_storage::data_access::DataAccess;
    let test_root = yinz_integration_tests::test_env::init();
    let data = DataAccess::sqlite(&test_root.join("data"));
    let parent = tempfile::tempdir().unwrap();
    let destination = parent.path().canonicalize().unwrap().join("new-app");
    let layout = if sandboxed {
        sandbox_layout(parent.path())
    } else {
        "layout { pane; }".into()
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified(layout))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, command);
    yinz.wait_until("project picker", |s| {
        s.contains("Choose project") && s.contains("Create new project")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("new project form", |s| {
        s.contains("Project name") && s.contains("Destination directory")
    });
    assert!(!destination.exists());
    yinz.send_stdin(b"chosen-name");
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(destination.to_str().unwrap().as_bytes());
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    if sandboxed {
        let confirm = || {
            yinz.wait_until("confirm host project creation", |s| {
                s.contains("Launch on host")
                    && s.contains("Cancel")
                    && s.contains("chosen-name")
                    && s.contains("new-app")
            });
            assert!(!destination.exists());
            yinz.assert_no_pty_spawn();
            assert_tab_groups(&yinz, &[1]);
        };
        confirm();
        yinz.send_stdin(&keys::ENTER);
        // The form clips long paths. Resubmit unchanged to verify the full destination.
        yinz.wait_until("cancel returns to the completed project form", |s| {
            s.contains("Destination directory")
                && s.contains("chosen-name")
                && s.contains("[ Create and launch ]")
        });
        yinz.send_stdin(&keys::ENTER);
        confirm();
        yinz.send_stdin(b"\x1b[B\r");
    }
    let agent = yinz.expect_pty_spawn();
    let command = agent.run_command();
    assert!(command.target.is_local());
    assert_eq!(command.cwd.as_ref(), Some(&destination));
    assert_eq!(
        yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
        Some("claude")
    );
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&destination)
        .args(["symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "refs/heads/main"
    );
    let rows = data
        .plugin_data()
        .fetch(
            store::SHARED,
            &yinz_types::plugin_data::FetchRequest::entity("project"),
        )
        .unwrap();
    let projects = agent_proto::projects::from_rows(&rows);
    assert_eq!(projects["chosen-name"].root, destination.to_str().unwrap());
    agent.output(b"NEW PROJECT AGENT READY\r\n");
    yinz.wait_until("palette closes after project launch", |s| {
        s.contains("NEW PROJECT AGENT READY") && !s.contains("Create and launch")
    });
    yinz.send_stdin(b"project-agent-input");
    agent.wait_for_stdin("new project agent is focused", |bytes| {
        bytes.ends_with(b"project-agent-input")
    });
    assert_tab_groups(&yinz, tabs_per_group);
    assert!(shell.stdin_bytes().is_empty());
    yinz.quit();
}

fn create_project_from_palette(
    destination: &std::path::Path,
) -> (
    yinz_integration_tests::TestSession,
    yinz_integration_tests::FakePtyHandle,
) {
    use agent_proto::store;
    use yinz_storage::data_access::DataAccess;
    let test_root = yinz_integration_tests::test_env::init();
    let data = DataAccess::sqlite(&test_root.join("data"));
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Create new project…");
    yinz.wait_until("create project form", |s| {
        s.contains("Project path") && s.contains("Project name")
    });
    yinz.send_stdin(format!("\x1b[200~{}\r\n\x1b[201~", destination.display()).as_bytes());
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("project choices", |s| {
        s.contains("Open in") && s.contains("Open terminal")
    });
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(destination)
        .args(["symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let rows = data
        .plugin_data()
        .fetch(
            store::SHARED,
            &yinz_types::plugin_data::FetchRequest::entity("project"),
        )
        .unwrap();
    let projects = agent_proto::projects::from_rows(&rows);
    assert_eq!(projects["new-app"].root, destination.to_str().unwrap());
    (yinz, shell)
}

#[test]
fn command_palette_adopts_folders_from_the_root_and_both_project_pickers() {
    use agent_proto::store;
    use yinz_storage::data_access::DataAccess;
    let test_root = yinz_integration_tests::test_env::init();
    let data = DataAccess::sqlite(&test_root.join("data"));
    let parent = tempfile::tempdir().unwrap();
    let parent = parent.path().canonicalize().unwrap();
    for (route, name, launch) in [
        (
            "Adopt existing project…",
            "here",
            "Spawn codex agent in new tab group",
        ),
        ("Switch current project…", "elsewhere", "Open terminal"),
        (
            "Spawn claude agent in project…",
            "repo",
            "Spawn claude agent in new tab",
        ),
        ("Spawn claude agent in new tab group…", "checkout", "keep"),
    ] {
        let folder = parent.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("notes"), "original").unwrap();
        let git_project = matches!(name, "repo" | "checkout");
        if git_project {
            assert!(std::process::Command::new("git")
                .args(["init", "--initial-branch=keep", "--template="])
                .arg(&folder)
                .output()
                .unwrap()
                .status
                .success());
        }
        let cwd = if name == "here" { &folder } else { &parent };
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config("load_plugins clear-defaults=true {}\npane_animations false")
            .with_layout(LayoutInfo::Stringified(format!(
                "layout {{ pane cwd={cwd:?}; }}"
            )))
            .start();
        let shell = yinz.expect_pty_spawn();
        shell.output(PROMPT);
        yinz.wait_until("shell ready", |s| s.contains("$"));
        palette_query(&yinz, route);
        if name != "here" {
            yinz.wait_until("adopt action in project picker", |s| {
                s.contains("Adopt existing project…")
            });
            yinz.send_stdin(b"Adopt existing project");
            yinz.wait_until("adopt selected", |s| s.contains("› Adopt existing project"));
            yinz.send_stdin(&keys::ENTER);
        }
        yinz.wait_until("existing folder form", |s| {
            s.contains("Project path") && s.contains("Project name")
        });
        if name != "here" {
            yinz.send_stdin(folder.to_str().unwrap().as_bytes());
        }
        yinz.send_stdin(b"\r\r\r");
        yinz.wait_until("adopted folder launch choices", |s| {
            if name == "checkout" {
                s.contains("checkout · Worktrees") && s.contains("keep")
            } else {
                s.contains(&format!("Adopted {name}")) && s.contains("Open terminal")
            }
        });
        let rows = data
            .plugin_data()
            .fetch(store::SHARED, &store::project_list_request())
            .unwrap();
        assert_eq!(
            agent_proto::projects::from_rows(&rows)[name].root,
            folder.to_str().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(folder.join("notes")).unwrap(),
            "original"
        );
        if git_project {
            assert_eq!(
                std::fs::read_to_string(folder.join(".git/HEAD"))
                    .unwrap()
                    .trim(),
                "ref: refs/heads/keep"
            );
        } else {
            assert!(!folder.join(".git").exists());
        }
        yinz.send_stdin(launch.as_bytes());
        yinz.wait_until("launch selected", |s| s.contains(&format!("› {launch}")));
        yinz.send_stdin(&keys::ENTER);
        let pane = yinz.expect_pty_spawn();
        assert_eq!(pane.run_command().cwd.as_ref(), Some(&folder));
        pane.output(b"PROJECT READY\r\n");
        yinz.wait_until("the project opened", |s| {
            s.contains("PROJECT READY") && palette_closed(s)
        });
        if name == "checkout" {
            assert_tab_groups(&yinz, &[1, 1]);
        }
        yinz.quit();
    }
}

#[test]
fn command_palette_shows_the_adoption_name_and_defaults_at_60_columns() {
    let mut yinz = TestRunner::new(yinz_integration_tests::Size {
        cols: 60,
        ..TERMINAL_SIZE
    })
    .with_config("load_plugins clear-defaults=true {}")
    .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
    .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Adopt existing project…");
    yinz.wait_until("adoption defaults", |s| {
        s.contains("registered name") && s.contains("folder name")
    });
    yinz.send_stdin(b"/projects/app\tapp-2");
    yinz.wait_until("visible name before submission", |s| {
        s.contains("Project name: app-2█")
    });
    yinz.quit();
}

#[test]
fn command_palette_rejects_a_replaced_project_before_opening_a_terminal() {
    let parent = tempfile::tempdir().unwrap();
    let destination = parent.path().canonicalize().unwrap().join("new-app");
    let (mut yinz, _shell) = create_project_from_palette(&destination);
    std::fs::rename(&destination, parent.path().join("original")).unwrap();
    std::fs::create_dir(&destination).unwrap();
    yinz.send_stdin(b"Open terminal");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("project choice rejected", |s| {
        s.contains("Project folder changed") && s.contains("Select it again")
    });
    yinz.assert_no_pty_spawn();
    yinz.quit();
}

#[test]
fn command_palette_creates_a_project_and_opens_a_terminal_in_it() {
    let parent = tempfile::tempdir().unwrap();
    let destination = parent.path().canonicalize().unwrap().join("new-app");
    let (mut yinz, shell) = create_project_from_palette(&destination);
    yinz.send_stdin(b"Open terminal");
    yinz.send_stdin(&keys::ENTER);
    let terminal = yinz.expect_pty_spawn();
    assert_eq!(terminal.run_command().cwd.as_ref(), Some(&destination));
    assert!(terminal.run_command().require_cwd);
    terminal.output(b"PROJECT TERMINAL READY\r\n");
    yinz.wait_until("palette closes after terminal opens", |s| {
        s.contains("PROJECT TERMINAL READY") && !s.contains("Open in")
    });
    yinz.send_stdin(b"terminal-input");
    terminal.wait_for_stdin("project terminal is focused", |bytes| {
        bytes.ends_with(b"terminal-input")
    });
    assert!(shell.stdin_bytes().is_empty());
    yinz.quit();
}

#[test]
fn command_palette_creates_a_project_and_launches_a_chosen_agent_in_it() {
    let parent = tempfile::tempdir().unwrap();
    let destination = parent.path().canonicalize().unwrap().join("new-app");
    let (mut yinz, shell) = create_project_from_palette(&destination);
    yinz.send_stdin(b"Spawn claude agent");
    yinz.send_stdin(&keys::ENTER);
    let agent = yinz.expect_pty_spawn();
    let command = agent.run_command();
    assert_eq!(command.cwd.as_ref(), Some(&destination));
    assert_eq!(
        yinz_types::agent::agent_kind_of(&command.command, &command.args).as_deref(),
        Some("claude")
    );
    agent.output(b"PROJECT AGENT READY\r\n");
    yinz.wait_until("palette closes after agent launch", |s| {
        s.contains("PROJECT AGENT READY") && !s.contains("Open in")
    });
    yinz.send_stdin(b"agent-input");
    agent.wait_for_stdin("project agent is focused", |bytes| {
        bytes.ends_with(b"agent-input")
    });
    assert!(shell.stdin_bytes().is_empty());
    yinz.quit();
}

fn palette_history_fixture() -> (
    yinz_storage::data_access::DataAccess,
    agent_proto::agents::AgentRun,
) {
    use agent_proto::{
        agents::{AgentRun, RunEntry, RunEntryKind, RunOutcome},
        store,
    };
    let root = yinz_integration_tests::test_env::init();
    let data = yinz_storage::data_access::DataAccess::sqlite(&root.join("data"));
    for definition in store::shared_defs() {
        data.plugin_data()
            .define_entity(store::SHARED, "test", &definition, false)
            .unwrap();
    }
    let run = AgentRun {
        id: "codex:palette-history".into(),
        pane_id: 1,
        yinz_session_name: "archived-session".into(),
        host_id: yinz_integration_tests::test_env::host_id(),
        origin_run_id: None,
        previous_run_id: None,
        start_cwd: None,
        session_id: "palette-history".into(),
        kind: "codex".into(),
        cwd: Some(root.join("cwd").to_string_lossy().into_owned()),
        host: None,
        settings: yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("high")),
        bubblewrap: None,
        started_at_ms: 100,
        ended_at_ms: Some(200),
        outcome: RunOutcome::Completed,
        revision: 1,
        summarized_revision: 0,
        summary: None,
        entries: vec![RunEntry {
            worker_id: None,
            conversation_turn_id: None,
            revision: 1,
            event_id: None,
            kind: RunEntryKind::Message,
            text: "**Unique retained palette conversation**\n\n- Exact second line\n\n```rust\nlet answer = 42;\n```\n\nReader-only final paragraph".into(),
            created_at_ms: Some(150),
            tool: None,
        }],
    };
    (data, run)
}

fn seed_palette_history() -> String {
    use agent_proto::store;
    let (data, run) = palette_history_fixture();
    data.plugin_data()
        .apply(
            store::SHARED,
            &agent_proto::agents::rows::run_mutations(&run, REV_ABSENT),
        )
        .unwrap();
    run.id
}

#[test]
fn command_palette_resume_distinguishes_matching_destinations_before_enter() {
    use agent_proto::{
        agents::{rows, Summary},
        store,
    };
    let (data, mut run) = palette_history_fixture();
    run.summary = Some(Summary {
        title: "Review the deployment plan".into(),
        text: String::new(),
        awaiting: false,
        hash: 0,
        created_at_ms: None,
    });
    let root = yinz_integration_tests::test_env::init();
    for (session, project) in [("older", "shop"), ("newer", "shop"), ("news", "news")] {
        let path = root.join(project).join("main");
        std::fs::create_dir_all(&path).unwrap();
        run.id = format!("codex:{session}");
        run.session_id = session.into();
        run.cwd = Some(path.to_string_lossy().into_owned());
        run.entries[0].text =
            format!("Check all release tasks before proceeding with the rollback for {project}");
        data.plugin_data()
            .apply(store::SHARED, &rows::run_mutations(&run, REV_ABSENT))
            .unwrap();
    }
    let mut yinz = TestRunner::new(yinz_integration_tests::Size {
        cols: 140,
        rows: 30,
    })
    .with_config("load_plugins clear-defaults=true {}\npane_animations false")
    .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
    .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Resume past agent");
    yinz.wait_until("resume picker opened", |s| s.contains("Search history"));
    yinz.send_stdin(b"rollback");
    yinz.wait_until(
        "matching previews identify both checkouts and both shop runs",
        |s| {
            s.contains("> rollback")
                && s.contains("Check all")
                && s.contains("news/main")
                && s.contains("codex:newer · shop/main")
                && s.contains("codex:older · shop/main")
        },
    );
    yinz.send_stdin(b"\x1b[B");
    yinz.wait_until("selected shop conversation", |s| {
        s.contains("› codex:newer · shop/main")
    });
    yinz.send_stdin(&keys::ENTER);
    let resumed = yinz.expect_pty_spawn();
    let command = resumed.run_command();
    assert!(command.args.iter().any(|arg| arg == "newer"));
    assert_eq!(command.cwd.unwrap(), root.join("shop/main"));
    yinz.quit();
}

#[test]
fn command_palette_resumes_a_past_agent_by_worktree_and_text() {
    seed_palette_history();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Resume agent by worktree");
    yinz.wait_until("recorded worktree", |s| {
        s.contains("Choose a worktree") && s.contains("/cwd")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("runs in worktree", |s| s.contains("› palette-history"));
    yinz.send_stdin(b"paragraph provider:codex");
    yinz.wait_until("matching archived message", |s| {
        s.contains("> paragraph provider:codex")
            && s.contains("› palette-history")
            && !s.contains("Loading")
    });
    yinz.send_stdin(&keys::ENTER);
    let resumed = yinz.expect_pty_spawn();
    let command = resumed.run_command();
    assert!(command.args.iter().any(|arg| arg == "palette-history"));
    assert!(command.cwd.unwrap().ends_with("cwd"));
    resumed.output(b"WORKTREE RESUMED\r\n");
    yinz.wait_until("resumed pane focused", |s| {
        s.contains("WORKTREE RESUMED") && palette_closed(s)
    });
    yinz.quit();
}

#[test]
fn command_palette_sorts_filtered_archived_agents_and_opens_the_selected_run() {
    use agent_proto::{
        agents::{rows, RunEntryKind},
        store,
    };
    let (data, mut run) = palette_history_fixture();
    run.entries[0].kind = RunEntryKind::Prompt;
    for (provider, name) in [("codex", "alpha"), ("codex", "Zulu"), ("claude", "Other")] {
        run.kind = provider.into();
        run.id = format!("{provider}:{name}");
        run.session_id = name.into();
        run.entries[0].text = format!("{name} · report");
        data.plugin_data()
            .apply(store::SHARED, &rows::run_mutations(&run, REV_ABSENT))
            .unwrap();
    }
    let mut yinz = TestRunner::new(yinz_integration_tests::Size { cols: 80, rows: 24 })
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    yinz.expect_pty_spawn().output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Archived agents");
    yinz.wait_until("archive table", |s| {
        s.contains("Other · report") && s.contains("Provider")
    });
    yinz.send_stdin(b"report provider:codex");
    let newest = yinz.wait_until("filtered archive table", |s| {
        s.contains("alpha · report") && s.contains("Zulu · report") && !s.contains("Other · report")
    });
    assert!(
        newest.row_of_line("Zulu · report") < newest.row_of_line("alpha · report"),
        "{}",
        newest.text
    );
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("archive sort choices", |s| {
        s.contains("Sort by") && s.contains("provider: codex")
    });
    yinz.send_stdin(b"\t\x1b[C\x1b[C"); // Search -> Sort by -> oldest -> title.
    yinz.wait_until("title selected", |s| s.contains("‹ title ›"));
    yinz.send_stdin(b"\x1b[A\x1b[A\r"); // Wrap through Search to Apply.
    let sorted = yinz.wait_until("filtered titles sorted alphabetically", |s| {
        s.contains("Sorted by title") && s.contains("alpha · report") && s.contains("Zulu · report")
    });
    assert!(!sorted.contains("Other · report"), "{}", sorted.text);
    assert!(
        sorted.row_of_line("alpha · report") < sorted.row_of_line("Zulu · report"),
        "{}",
        sorted.text
    );
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("first sorted hit opens its own conversation", |s| {
        s.contains("Latest / Refresh") && s.contains("alpha · report")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("sort and selection restored", |s| {
        s.contains("Sorted by title") && s.contains("› alpha · report")
    });
    yinz.send_stdin(&keys::ctrl('u'));
    yinz.send_stdin(b"sort:oldest provider:missing");
    yinz.wait_until("empty archive search retains the selected order", |s| {
        s.contains("No matching archived agents")
            && s.contains("Oldest stored first")
            && !s.contains("alpha · report")
    });
    yinz.quit();
}

#[test]
fn command_palette_keeps_the_selected_archive_title_when_sorting() {
    use agent_proto::{
        agents::{rows, RunEntryKind},
        store,
    };
    let (data, mut run) = palette_history_fixture();
    run.entries[0].kind = RunEntryKind::Prompt;
    for name in ["alpha", "Zulu", "Other"] {
        run.id = format!("codex:{name}");
        run.session_id = name.into();
        run.entries[0].text = format!("Review deployment checklist for {name}");
        data.plugin_data()
            .apply(store::SHARED, &rows::run_mutations(&run, REV_ABSENT))
            .unwrap();
    }
    let mut yinz = TestRunner::new(yinz_integration_tests::Size { cols: 80, rows: 24 })
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    yinz.expect_pty_spawn().output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Archived agents");
    let newest = yinz.wait_until("archive table", |s| s.contains("Review deployment"));
    for name in ["alpha", "Zulu", "Other"] {
        assert!(newest.contains(name), "{}", newest.text);
    }
    yinz.send_stdin(b"\x1b[B\x1b[B\x1b[B");
    yinz.wait_until("oldest run selected with worktree", |s| {
        s.contains("/cwd") && s.row_of_line("Zulu") < s.row_of_line("› Review deployment")
    });
    yinz.send_stdin(b"\x1b[200~sort:title\x1b[201~");
    let sorted = yinz.wait_until("sorted archive", |s| {
        s.contains("Sorted by title") && s.contains("alpha")
    });
    assert!(
        sorted.contains("› Review deployment")
            && sorted.row_of_line("› Review deployment") < sorted.row_of_line("alpha")
            && sorted.row_of_line("alpha") < sorted.row_of_line("Other")
            && sorted.row_of_line("Other") < sorted.row_of_line("Zulu"),
        "{}",
        sorted.text
    );
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("selected run opens after sorting", |s| {
        s.contains("Latest / Refresh") && s.contains("checklist for alpha")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back to the same sorted row", |s| {
        s.contains("Sorted by title")
            && s.contains("› Review deployment")
            && s.row_of_line("› Review deployment") < s.row_of_line("alpha")
    });
    yinz.quit();
}

#[test]
fn command_palette_agent_history_event_back_focus_and_archive_resume() {
    use yinz_types::data::PaneId;
    let run_id = seed_palette_history();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    assert_eq!(
        yinz.run_cli_action(CliAction::AgentReport {
            pane_id: Some(PaneId::Terminal(shell.terminal_id()).to_string()),
            kind: Some("codex".into()),
            state: Some("idle".into()),
            detail: Some("paletteinspect".into()),
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: Some(run_id)
        }),
        0
    );
    yinz.send_stdin(DO);
    yinz.send_stdin(b"paletteinspect");
    yinz.wait_until("live agent search", |s| {
        s.contains("codex") && s.contains("idle")
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("agent timeline", |s| {
        s.contains("Unique retained palette conversation")
    });
    yinz.send_stdin(b"\t"); // Search -> messages.
    yinz.send_stdin(b"\r");
    yinz.wait_until("expanded event", |s| {
        s.contains("Reader-only final paragraph") && s.contains("Agent info · Reader")
    });
    yinz.send_stdin(b"/READER-ONLY");
    yinz.wait_until("find inside the full event", |s| {
        s.contains("Find source") && s.contains("1/1") && s.contains("READER-ONLY")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("restore the formatted reader", |s| {
        s.contains("Reader-only final paragraph") && !s.contains("Find source")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back to timeline", |s| {
        s.contains("Focus") && s.contains("Latest / Refresh")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("search restored", |s| s.contains("> paletteinspect"));
    yinz.send_stdin(b"\x1b[13;5u"); // Ctrl+Enter.
    yinz.send_stdin(b"focusedbyagent");
    shell.wait_for_stdin("direct focus", |bytes| bytes.ends_with(b"focusedbyagent"));
    yinz.send_stdin(DO);
    yinz.send_stdin(b"Archived agents");
    yinz.send_stdin(b"\r");
    yinz.wait_until("archive browser", |s| s.contains("Ended runs"));
    yinz.send_stdin(b"Unique retained palette conversation");
    // The query can render with old rows before the debounced search completes.
    let hit = yinz.wait_until("archive search hit", |s| {
        s.contains("> Unique retained palette conversation")
            && s.contains("Completed")
            && !s.contains("Loading")
    });
    assert!(hit.contains("gpt-5 · high"), "{}", hit.text);
    yinz.send_stdin(b"\x1b[B"); // Sort and filter, then the matching run.
    yinz.wait_until("archive run selected", |s| s.contains("› agent run"));
    yinz.send_stdin(b"\r");
    let info = yinz.wait_until("archived info", |s| {
        s.contains("Resume") && s.contains("Latest / Refresh")
    });
    assert!(
        info.contains("gpt-5") && info.contains("high"),
        "{}",
        info.text
    );
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("archive query restored", |s| {
        s.contains("> Unique retained palette conversation")
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("archive selection restored", |s| {
        s.contains("Resume") && s.contains("Latest / Refresh")
    });
    yinz.send_stdin(b"\t\t"); // Search -> messages -> actions (no prompt for an archived run).
    yinz.send_stdin(b"\r");
    let resumed = yinz.expect_pty_spawn();
    assert!(resumed
        .run_command()
        .args
        .iter()
        .any(|arg| arg == "palette-history"));
    resumed.output(b"RESUMED PALETTE AGENT\r\n");
    yinz.wait_until("resumed agent focused", |s| {
        s.contains("RESUMED PALETTE AGENT") && !s.contains("Latest / Refresh")
    });
    yinz.quit();
}

fn assert_terminal_background(shell: &yinz_integration_tests::FakePtyHandle, rgb: (u8, u8, u8)) {
    // Querying apps use raw mode: echoing the reply would set an application color override.
    shell.disable_echo();
    let before = shell.stdin_bytes().len();
    shell.output(b"\x1b]11;?\x07");
    let (r, g, b) = rgb;
    let expected = format!("\x1b]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x07");
    let bytes = shell.wait_for_stdin("terminal background reply", |bytes| {
        bytes[before..].starts_with(b"\x1b]11;") && bytes[before..].ends_with(b"\x07")
    });
    assert_eq!(String::from_utf8_lossy(&bytes[before..]), expected);
}

#[test]
fn theme_picker_can_cancel_while_config_file_is_locked() {
    let directory = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(
            r#"
            load_plugins clear-defaults=true {}
            pane_animations false
            theme "nightfox"
            pane_frame_style "full"
            keybinds { normal { bind "Ctrl Alt p" { ToggleCommandPalette; }; }; }
            "#,
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    let initial = yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    let frame = initial.cell_foreground(0, 0);
    let overlay = directory.path().join("config.d");
    std::fs::create_dir_all(&overlay).unwrap();
    // Dropping the file releases the lock, including if an input assertion panics.
    let lock = std::fs::File::create(overlay.join(".yinz-managed.kdl.lock")).unwrap();
    lock.lock().unwrap();

    yinz.send_stdin(DO);
    yinz.send_stdin(b"Change theme");
    yinz.send_stdin(b"\r");
    yinz.wait_until("theme picker ready", |snapshot| {
        snapshot.contains("↑↓ Preview")
    });
    yinz.send_stdin(b"dracula");
    yinz.wait_until("theme selected", |snapshot| {
        snapshot.contains("> dracula") && snapshot.cell_foreground(0, 0) != frame
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("theme destination", |snapshot| {
        snapshot.contains("Apply to this session")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("contended save reports an error", |snapshot| {
        snapshot.contains("Configuration is busy") && snapshot.contains("Apply theme dracula")
    });
    assert_terminal_background(&shell, (0x19, 0x23, 0x30));
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("palette closes while the lock is held", |snapshot| {
        !snapshot.contains("↑↓ Preview")
            && !snapshot.contains("Esc Close")
            && snapshot.contains("$")
            && snapshot.cell_foreground(0, 0) == frame
    });
    let before_paste = shell.stdin_bytes().len();
    yinz.send_stdin(b"\x1b[200~after cancellation\x1b[201~");
    shell.wait_for_stdin(
        "input reaches the shell while the config lock is held",
        |bytes| &bytes[before_paste..] == b"after cancellation",
    );
    shell.output(b"\r\nRENDER WHILE LOCKED\r\n");
    yinz.wait_until(
        "terminal output renders while the lock is held",
        |snapshot| snapshot.contains("RENDER WHILE LOCKED"),
    );
    assert!(!overlay.join("yinz-managed.kdl").exists());

    yinz.send_stdin(DO);
    yinz.send_stdin(b"Change theme\r");
    yinz.wait_until("theme picker reopens", |snapshot| {
        snapshot.contains("↑↓ Preview")
    });
    yinz.send_stdin(b"dracula\r");
    yinz.wait_until("theme destination again", |snapshot| {
        snapshot.contains("Apply to this session")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("second contended save reports an error", |snapshot| {
        snapshot.contains("Configuration is busy") && snapshot.contains("Apply theme dracula")
    });
    drop(lock);
    yinz.send_stdin(b"\r");
    yinz.wait_until("retry saves the theme and closes the picker", |snapshot| {
        !snapshot.contains("> dracula")
            && snapshot.contains("Theme: dracula (saved)")
            && !snapshot.contains("↑↓ Preview")
            && !snapshot.contains("Esc Close")
            && snapshot.contains("RENDER WHILE LOCKED")
            && snapshot.cell_foreground(0, 0) != frame
    });
    let saved = std::fs::read_to_string(overlay.join("yinz-managed.kdl")).unwrap();
    assert!(saved.contains("theme \"dracula\""));
    yinz.quit();
}

#[test]
fn theme_picker_preview_cancel_save_and_reload() {
    let directory = tempfile::tempdir().unwrap();
    let config = r#"
        load_plugins clear-defaults=true {}
        pane_animations false
        theme "nightfox"
        pane_frame_style "full"
        keybinds { normal { bind "Ctrl Alt p" { ToggleCommandPalette; }; }; }
    "#;
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(config)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    let initial = yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    let frame = initial.cell_foreground(0, 0);
    assert_terminal_background(&shell, (0x19, 0x23, 0x30));
    let managed = directory.path().join("config.d/yinz-managed.kdl");
    yinz.send_stdin(DO);
    yinz.send_stdin(b"Change theme");
    yinz.send_stdin(b"\r");
    yinz.wait_until("theme picker ready", |snapshot| {
        snapshot.contains("↑↓ Preview")
    });
    yinz.send_stdin(b"dracula");
    let preview = yinz.wait_until("preview repaints existing pane frame", |snapshot| {
        snapshot.contains("↑↓ Preview")
            && snapshot.contains("> dracula")
            && snapshot.cell_foreground(0, 0) != frame
    });
    // A preview restyles the session for the viewer, but applications keep the
    // session's baseline (docs/TERMINAL_COLORS.md).
    assert_terminal_background(&shell, (0x19, 0x23, 0x30));
    assert!(!managed.exists());
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("cancel restores frame", |snapshot| {
        snapshot.contains("Esc Close") && snapshot.cell_foreground(0, 0) == frame
    });
    assert!(!managed.exists());
    assert_terminal_background(&shell, (0x19, 0x23, 0x30));
    yinz.send_stdin(b"\r");
    yinz.wait_until("theme picker reopened", |snapshot| {
        snapshot.contains("↑↓ Preview")
    });
    yinz.send_stdin(b"dracula");
    yinz.wait_until("theme selected again", |snapshot| {
        snapshot.contains("> dracula")
            && snapshot.cell_foreground(0, 0) == preview.cell_foreground(0, 0)
    });
    yinz.send_stdin(b"\r");
    yinz.wait_until("theme destination", |snapshot| {
        snapshot.contains("Apply to this session")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("saved picker closes", |snapshot| {
        !snapshot.contains("↑↓ Preview")
            && !snapshot.contains("Esc Close")
            && snapshot.contains("$")
            && snapshot.cell_foreground(0, 0) == preview.cell_foreground(0, 0)
            && snapshot.contains("Theme: dracula (saved)")
    });
    assert_terminal_background(&shell, (0x28, 0x2a, 0x36));
    let saved = std::fs::read_to_string(&managed).unwrap();
    assert!(saved.contains("theme \"dracula\""), "{saved}");
    let loaded = yinz_config::config::Config::load(
        None,
        Some(directory.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert!(loaded.options.theme_dark.is_none(), "{saved}");
    assert!(loaded.options.theme_light.is_none(), "{saved}");
    yinz.quit();

    let mut reloaded = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(directory.path().to_owned())
        .with_config(config)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = reloaded.expect_pty_spawn();
    shell.output(PROMPT);
    reloaded.wait_until("saved theme survives reload", |snapshot| {
        snapshot.contains("$") && snapshot.cell_foreground(0, 0) == preview.cell_foreground(0, 0)
    });
    assert_terminal_background(&shell, (0x28, 0x2a, 0x36));
    reloaded.quit();
}

#[test]
fn theme_picker_saving_active_light_theme_preserves_terminal_theme_queries() {
    let directory = tempfile::tempdir().unwrap();
    let config = r#"
        load_plugins clear-defaults=true {}
        pane_animations false
        theme "dayfox"
        keybinds { normal { bind "Ctrl Alt p" { ToggleCommandPalette; }; }; }
    "#;
    for reload in [false, true] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config(config)
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            .start();
        let shell = yinz.expect_pty_spawn();
        shell.output(PROMPT);
        yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
        if !reload {
            yinz.send_stdin(DO);
            yinz.send_stdin(b"Change theme\r");
            yinz.wait_until("theme picker ready", |snapshot| {
                snapshot.contains("↑↓ Preview")
            });
            yinz.send_stdin(b"dayfox");
            yinz.wait_until("active light theme selected", |snapshot| {
                snapshot.contains("> dayfox")
            });
            yinz.send_stdin(b"\r");
            yinz.wait_until("theme destination", |snapshot| {
                snapshot.contains("Apply to this session")
            });
            yinz.send_stdin(b"\x1b[B\r");
            yinz.wait_until("saved picker closes", |snapshot| {
                !snapshot.contains("↑↓ Preview")
                    && !snapshot.contains("Esc Close")
                    && snapshot.contains("$")
                    && snapshot.contains("Theme: dayfox (saved)")
            });
        }
        shell.output(b"\x1b[?996n");
        shell.wait_for_stdin("terminal theme query still reports light", |bytes| {
            bytes.windows(9).any(|window| window == b"\x1b[?997;2n")
        });
        yinz.quit();
    }
}

#[test]
fn command_palette_reports_readable_builtin_completion() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "Split right");
    let child = yinz.expect_pty_spawn();
    child.output(b"CHILD");
    yinz.wait_until("readable split completion", |snapshot| {
        snapshot.contains("Completed: Split right") && snapshot.contains("CHILD")
    });
    yinz.quit();
}

#[test]
fn command_palette_rejected_float_reports_failure_and_keeps_the_pane_tiled() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    palette_query(&yinz, "Float/embed pane");
    yinz.wait_until("rejected float reports failure", |snapshot| {
        snapshot.contains("Float/embed pane: action failed") && !snapshot.contains("Esc Close")
    });
    let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: true,
        all: true,
        json: true,
    });
    assert_eq!(status, 0);
    let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
    let terminals: Vec<_> = panes
        .as_array()
        .unwrap()
        .iter()
        .filter(|pane| pane["is_plugin"] == false)
        .collect();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["is_floating"], false, "{panes}");
    assert_ne!(
        yinz.run_cli_action(CliAction::TogglePaneEmbedOrFloating {
            pane_id: Some(format!("terminal_{}", root.terminal_id().get())),
        }),
        0
    );
    let (status, message) =
        yinz.run_cli_action_reporting(CliAction::TogglePaneEmbedOrFloating { pane_id: None });
    assert_ne!(status, 0, "{message}");
    assert!(message.contains("last tiled pane"), "{message}");
    yinz.quit();
}

#[test]
fn command_palette_float_embed_succeeds_and_small_surface_rejects_embedding() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true {}\npane_animations false\nnotification_timeout 1",
        )
        .with_layout(LayoutInfo::Stringified(
            "layout split_direction=\"vertical\" { pane; pane; }".into(),
        ))
        .start();
    let first = yinz.expect_pty_spawn();
    let second = yinz.expect_pty_spawn();
    first.output(PROMPT);
    second.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    for floating in [true, false, true] {
        palette_query(&yinz, "Float/embed pane");
        yinz.wait_until("float/embed completion", |snapshot| {
            snapshot.contains("Completed: Float/embed pane") && !snapshot.contains("Esc Close")
        });
        let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
            tab: false,
            command: false,
            state: true,
            geometry: true,
            all: true,
            json: true,
        });
        assert_eq!(status, 0);
        let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
        assert_eq!(
            panes
                .as_array()
                .unwrap()
                .iter()
                .filter(|pane| pane["is_floating"] == true)
                .count(),
            usize::from(floating),
            "{panes}"
        );
        yinz.wait_until("previous completion toast expires", |snapshot| {
            !snapshot.contains("Completed: Float/embed pane")
        });
    }
    yinz.resize(yinz_integration_tests::Size { cols: 5, rows: 3 });
    yinz.wait_until("small terminal applied", |snapshot| {
        snapshot.row_count() == 3
    });
    let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: true,
        all: true,
        json: true,
    });
    assert_eq!(status, 0);
    let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
    let floating = panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["is_floating"] == true)
        .unwrap();
    let (status, message) = yinz.run_cli_action_reporting(CliAction::TogglePaneEmbedOrFloating {
        pane_id: Some(format!("terminal_{}", floating["id"])),
    });
    assert_ne!(status, 0, "{message}");
    assert!(message.contains("not enough room"), "{message}");
    let (_, after) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: true,
        all: true,
        json: true,
    });
    let after: serde_json::Value = serde_json::from_str(&after).unwrap();
    assert_eq!(after, panes);
    yinz.quit();
}

#[test]
fn command_palette_suspends_notifications_mode_and_restores_history() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true {}\npane_animations false\nnotification_timeout 1",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let root = yinz.expect_pty_spawn();
    root.output(PROMPT);
    yinz.wait_until("shell ready", |snapshot| snapshot.contains("$"));
    assert_eq!(
        yinz.run_cli_action(CliAction::Notify {
            pane_id: None,
            text: "Retained history".into()
        }),
        0
    );
    yinz.wait_until("toast appears", |snapshot| {
        snapshot.contains("Retained history")
    });
    yinz.wait_until("toast expires", |snapshot| {
        !snapshot.contains("Retained history")
    });
    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(b"n");
    yinz.wait_until("history opens", |snapshot| {
        snapshot.contains("Retained history")
    });
    yinz.send_stdin(DO);
    yinz.wait_until("palette suspends history", |snapshot| {
        snapshot.contains("Do · Project:") && !snapshot.contains("Retained history")
    });
    yinz.send_stdin(b"Rename tab");
    yinz.wait_until("palette receives keys in notifications mode", |snapshot| {
        snapshot.contains("> Rename tab")
    });
    assert_eq!(
        yinz.run_cli_action(CliAction::Notify {
            pane_id: None,
            text: "Live over palette".into()
        }),
        0
    );
    yinz.wait_until("live toast appears above palette", |snapshot| {
        snapshot.contains("Live over palette")
            && snapshot.contains("> Rename tab")
            && !snapshot.contains("Retained history")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("history restored", |snapshot| {
        snapshot.contains("Retained history") && !snapshot.contains("Esc Close")
    });
    assert!(root.stdin_bytes().is_empty());
    yinz.quit();
}

#[test]
fn session_palette_loads_by_default_and_keeps_clients_independent() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "New session…");
    yinz.wait_until("session form loaded by default", |s| {
        s.contains("Name (optional):")
    });
    yinz.send_stdin(b"private-first-client");
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("other client ready", |s| s.contains("$"));
    other.send_stdin(DO);
    other.send_stdin(b"New session");
    other.wait_until("shared provider serves second client", |s| {
        s.contains("› New session…")
    });
    other.send_stdin(&keys::ENTER);
    other.wait_until("independent form", |s| {
        s.contains("Name (optional):") && !s.contains("private-first-client")
    });
    other.send_stdin(b"private-second-client");
    other.wait_until("second input", |s| s.contains("private-second-client"));
    assert!(yinz.snapshot().contains("private-first-client"));
    assert!(!yinz.snapshot().contains("private-second-client"));
    other.quit();
    yinz.quit();
}

#[test]
fn plugin_palette_loads_by_default_and_keeps_clients_independent() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Load plugin…");
    yinz.wait_until("load form opened by default", |s| {
        s.contains("Plugin URL or alias:")
    });
    yinz.send_stdin(b"private-first-client");
    yinz.wait_until("first input", |s| s.contains("private-first-client"));
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("other client ready", |s| s.contains("$"));
    other.send_stdin(DO);
    other.send_stdin(b"Load plugin");
    other.wait_until("shared provider serves second client", |s| {
        s.contains("› Load plugin…")
    });
    other.send_stdin(&keys::ENTER);
    other.wait_until("independent form", |s| {
        s.contains("Plugin URL or alias:") && !s.contains("private-first-client")
    });
    other.send_stdin(b"private-second-client");
    other.wait_until("second input", |s| s.contains("private-second-client"));
    assert!(yinz.snapshot().contains("private-first-client"));
    assert!(!yinz.snapshot().contains("private-second-client"));
    other.quit();
    yinz.quit();
}

#[test]
fn session_palette_notifications_and_cancel_first_disconnect_confirmation() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    assert_eq!(
        yinz.run_cli_action(CliAction::Notify {
            pane_id: None,
            text: "palette notification full message".into()
        }),
        0
    );
    palette_query(&yinz, "Notifications…");
    yinz.wait_until("notification listed", |s| {
        s.contains("› palette notification full message")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("notification detail", |s| {
        s.contains("Esc Back") && s.contains("palette notification full message")
    });
    yinz.send_stdin(DO);
    yinz.wait_until("palette closed", palette_closed);
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("other client ready", |s| s.contains("$"));
    palette_query(&yinz, "Disconnect other clients");
    yinz.wait_until("disconnection confirmation", |s| {
        s.contains("Cancel") && s.contains("processes keep running")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("cancel returned to root", |s| s.contains("Esc Close"));
    other.send_stdin(b"still connected");
    other.wait_until("Cancel kept other client connected", |s| {
        s.contains("$ still connected")
    });
    other.quit();
    yinz.quit();
}

fn picker_returned(screen: &str, chosen: &str) -> bool {
    screen.contains(chosen)
        && screen.contains("kept-name")
        && !screen.contains("Working")
        && !screen.contains("Retained picker history")
}

#[test]
fn session_picker_waits_for_the_selected_child_even_when_the_parent_is_visible() {
    let selected = |text| picker_returned(text, "Directory: parent/chosen-project");
    assert!(!selected("Directory: parent\nkept-name"));
    assert!(!selected(
        "Directory: parent/chosen-project\nkept-name\nWorking"
    ));
    assert!(selected("Directory: parent/chosen-project\nkept-name"));
}

#[test]
fn session_palette_directory_picker_keeps_notifications_suspended_until_close() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let project = root_path.join("chosen-project");
    std::fs::create_dir(&project).unwrap();
    let chosen_directory = format!("Directory: {}", project.display());
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\npane_animations false\nnotification_timeout 1",
        )
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane cwd={root_path:?}; }}",
        )))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    assert_eq!(
        yinz.run_cli_action(CliAction::Notify {
            pane_id: None,
            text: "Retained picker history".into()
        }),
        0
    );
    yinz.wait_until("toast appears", |s| s.contains("Retained picker history"));
    yinz.wait_until("toast expires", |s| !s.contains("Retained picker history"));
    yinz.send_stdin(&keys::ctrl('o'));
    yinz.send_stdin(b"n");
    yinz.wait_until("history opens", |s| s.contains("Retained picker history"));
    palette_query(&yinz, "New session…");
    yinz.wait_until("name form", |s| s.contains("Name (optional):"));
    yinz.send_stdin(b"kept-name\r\x1b[B\r");
    yinz.wait_until("configuration form", |s| {
        s.contains("Directory:") && s.contains("kept-name")
    });
    yinz.send_stdin(b"\x1b[A\r");
    yinz.wait_until("picker owns screen", |s| {
        s.contains("chosen-project/")
            && s.contains("Ctrl+Enter")
            && !s.contains("Configure new session")
            && !s.contains("Retained picker history")
    });
    yinz.send_stdin(b"chosen\r");
    yinz.wait_until("chosen folder opens", |s| {
        s.contains("chosen-project")
            && !s.contains("chosen-project/")
            && s.contains("Ctrl+Enter")
            && !s.contains("Retained picker history")
    });
    yinz.send_stdin(b"\x1b[13;5u"); // Ctrl+Enter selects the current directory.
    yinz.wait_until("chosen directory and name preserved", |s| {
        picker_returned(&s.text, &chosen_directory)
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("picker reopens at chosen directory", |s| {
        s.contains("chosen-project")
            && s.contains("Ctrl+Enter")
            && !s.contains("Configure new session")
            && !s.contains("Retained picker history")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("cancel preserves directory and name", |s| {
        picker_returned(&s.text, &chosen_directory)
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("back preserves initial name", |s| {
        s.contains("kept-name")
            && !s.contains("Directory:")
            && !s.contains("Retained picker history")
    });
    yinz.send_stdin(DO);
    yinz.wait_until("closing palette restores history", |s| {
        s.contains("Retained picker history") && !s.contains("Name (optional):")
    });
    yinz.quit();
}

#[test]
fn session_palette_finds_tabs_in_other_sessions() {
    session_palette_cross_session_destination("Find tab…");
}

#[test]
fn session_palette_finds_panes_in_other_sessions() {
    session_palette_cross_session_destination("Find pane…");
}

fn session_palette_cross_session_destination(command: &str) {
    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    source.wait_until("source ready", |s| s.contains("$"));
    let mut destination = TestRunner::new(TERMINAL_SIZE)
        .skip_concurrency_slot()
        .with_config("load_plugins clear-defaults=true {}\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { tab name=\"first\" { pane; }; tab name=\"target-tab\" { pane name=\"cross-pane\"; }; }".into()))
        .start();
    destination
        .expect_pty_spawn_for(TerminalId::new(0))
        .output(PROMPT);
    let target = destination.expect_pty_spawn_for(TerminalId::new(1));
    target.output(b"CROSS SESSION TARGET");
    destination.wait_until("destination ready", |s| s.contains("$"));
    palette_query(&source, command);
    source.wait_until("destination picker ready", |s| {
        s.contains("Esc Back") && !s.contains("Working")
    });
    // The lone pane lends its title to the tab, replacing the layout's name.
    source.send_stdin(b"cross-pane");
    source.wait_until("cross-session result", |s| {
        s.lines()
            .iter()
            .any(|line| line.contains('›') && line.contains("cross-pane"))
            && s.contains(destination.session_name())
            && !s.contains("Loading")
    });
    source.send_stdin(&keys::ENTER);
    let connection = source.take_session_switch();
    assert_eq!(
        connection.name.as_ref().map(|name| name.as_str()),
        Some(destination.session_name())
    );
    assert_eq!(
        connection.tab_position,
        Some(yinz_types::internal_ids::TabNumber::new(2))
    );
    if command == "Find pane…" {
        assert_eq!(
            connection.pane_id,
            Some(yinz_types::data::PaneId::Terminal(target.terminal_id()))
        );
    }
    // The source reaps every child of this process, so the destination ends first.
    destination.quit();
    source.quit();
}

#[test]
fn session_palette_refuses_a_replaced_tab_and_keeps_the_source_attached() {
    session_palette_refuses_a_replaced_destination("Find tab…");
}

#[test]
fn session_palette_refuses_a_pane_of_a_replaced_tab_and_keeps_the_source_attached() {
    session_palette_refuses_a_replaced_destination("Find pane…");
}

/// The highlighted tab closes and another takes its ID before Enter. The source may have refreshed
/// by then, so the choice is either refused inline or no longer highlighted. It never switches.
fn session_palette_refuses_a_replaced_destination(command: &str) {
    use yinz_types::internal_ids::{TabId, TabNumber};
    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    source.wait_until("source ready", |s| s.contains("$"));
    let mut destination = TestRunner::new(TERMINAL_SIZE)
        .skip_concurrency_slot()
        .with_config("load_plugins clear-defaults=true {}\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { tab focus=true { pane name=\"bystander-pane\"; }; tab { pane name=\"closing-pane\"; }; }".into()))
        .start();
    destination
        .expect_pty_spawn_for(TerminalId::new(0))
        .output(b"BYSTANDER CONTENT");
    destination
        .expect_pty_spawn_for(TerminalId::new(1))
        .output(b"CLOSING CONTENT");
    destination.wait_until("destination ready", |s| s.contains("BYSTANDER CONTENT"));

    highlight_destination(&source, command, "closing-pane", "closing-pane");
    assert_eq!(
        destination.run_cli_action(CliAction::CloseTab {
            tab_id: Some(TabId::new(1)),
        }),
        0
    );
    let (status, created) = destination.run_cli_action_reporting(CliAction::NewTab {
        name: None,
        layout: None,
        layout_string: Some("layout { pane name=\"replacement-pane\"; }".into()),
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
    assert_eq!(status, 0, "{created}");
    assert_eq!(
        created.trim(),
        "1",
        "the new tab reuses the closed tab's ID"
    );
    let replacement = destination.expect_pty_spawn();
    replacement.output(b"REPLACEMENT CONTENT");
    assert_eq!(
        destination.run_cli_action(CliAction::GoToTab {
            index: TabNumber::new(1),
        }),
        0
    );
    destination.wait_until("the other destination tab is active", |s| {
        s.contains("BYSTANDER CONTENT") && !s.contains("REPLACEMENT CONTENT")
    });

    source.send_stdin(&keys::ENTER);
    source.wait_until("the closed destination is refused or gone", |s| {
        !s.contains("Working") && (s.contains("Select again") || !highlighted(s, "closing-pane"))
    });
    source.send_stdin(DO);
    source.wait_until("the palette closes", |s| {
        !s.contains("Esc Back") && !s.contains("closing-pane")
    });
    // This input follows Enter through the same client, so Enter has been handled.
    source.send_stdin(b"still attached\r");
    source.wait_until("the source shell takes input and answers", |s| {
        s.text.matches("still attached").count() == 2
    });
    let untouched = destination.snapshot();
    assert!(
        untouched.contains("BYSTANDER CONTENT") && !untouched.contains("REPLACEMENT CONTENT"),
        "{untouched}"
    );

    find_destination(&source, command, "replacement-pane", "replacement-pane");
    let connection = source.take_session_switch();
    assert_eq!(
        connection.name.as_ref().map(|name| name.as_str()),
        Some(destination.session_name())
    );
    assert_eq!(connection.tab_position, Some(TabNumber::new(2)));
    if command == "Find pane…" {
        assert_eq!(
            connection.pane_id,
            Some(yinz_types::data::PaneId::Terminal(
                replacement.terminal_id()
            ))
        );
    }
    // The source reaps every child of this process, so the destination ends first.
    destination.quit();
    source.quit();
}

#[test]
fn session_palette_creates_on_an_empty_host_from_either_picker() {
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
    yinz_integration_tests::test_env::init();
    let paths = yinz_integration_tests::test_env::paths();
    yinz_runtime::remote_hosts::remember(paths.cache_dir(), "build-box").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let attempts = bin.path().join("attempts");
    let empty = serde_json::json!({
        "yinz_version": VERSION,
        "contract_version": CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": REMOTE_BOOTSTRAP_VERSION,
        "sessions": [],
    });
    yinz_test_support::write_warm_script(
        &bin.path().join("ssh"),
        &format!(
            r#"
case "$*" in
    *remote-sessions*) echo '{empty}' ;;
    *remote-session*) echo "$*" >> '{}'; exit 255 ;;
esac
"#,
            attempts.display()
        ),
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{ \"yinz:session-palette\" {{ shared true; }}; }}\nenv {{ PATH \"{}:/usr/bin:/bin\"; }}", bin.path().display()
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    for command in ["Switch session…", "New remote session…"] {
        highlight_destination(&yinz, command, "build-box", "build-box");
        yinz.wait_until("creation offered on the remote host", |s| {
            s.contains("Create a new session")
                && (command != "Switch session…" || s.contains("no live sessions"))
        });
        yinz.send_stdin(&keys::ENTER);
        yinz.wait_until("the host is fixed in the name form", |s| {
            s.contains("New session on build-box")
                && s.contains("Name (optional):")
                && s.contains("already be running")
        });
        yinz.send_stdin(b"\x1b[200~project\n\x1b[201~\r\r");
        yinz.wait_until("bootstrap errors leave the form open", |s| {
            s.contains("SSH bootstrap on build-box failed") && s.contains("project")
        });
        yinz.send_stdin(DO);
        yinz.wait_until("palette closed", palette_closed);
    }
    let calls = std::fs::read_to_string(attempts).unwrap();
    assert_eq!(calls.lines().count(), 2);
    for line in calls.lines() {
        assert!(
            line.contains("build-box") && line.contains("--new") && line.ends_with("'project'"),
            "{line}"
        );
    }
    yinz.quit();
}

/// Hosts whose aliases differ only where a row would clip them still show which is which.
#[test]
fn session_palette_distinguishes_colliding_ssh_aliases() {
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
    yinz_integration_tests::test_env::init();
    let paths = yinz_integration_tests::test_env::paths();
    let alias = |region: &str, part: &str| {
        format!(
            "build-{}-{region}-{}-{part}-{}.net",
            "x".repeat(40),
            "z".repeat(30),
            "y".repeat(32)
        )
    };
    for region in ["east", "west"] {
        for part in ["a", "b", "failed"] {
            yinz_runtime::remote_hosts::remember(paths.cache_dir(), &alias(region, part)).unwrap();
        }
    }
    // Discovery runs `ssh … -- <host> <command>`. The aliases are longer than a row.
    let bin = tempfile::tempdir().unwrap();
    let sessions = serde_json::json!({
        "yinz_version": VERSION,
        "contract_version": CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": REMOTE_BOOTSTRAP_VERSION,
        "sessions": [["shared-work", {"secs": 60, "nanos": 0}, "Running"]],
    });
    yinz_test_support::write_warm_script(
        &bin.path().join("ssh"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*-failed-*) echo 'Connection refused' >&2; exit 255 ;;\nesac\necho '{sessions}'\n"
        ),
    );
    let search_path = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{ \"yinz:session-palette\" {{ shared true; }}; }}\nenv {{ PATH {search_path:?}; }}"
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Switch session…");
    yinz.wait_until("session picker ready", |s| {
        s.contains("Esc Back") && !s.contains("Working")
    });
    let rows = |query: &str, status: &str, count: usize| {
        yinz.send_stdin(&keys::ctrl('u'));
        yinz.send_stdin(query.as_bytes());
        let found = |s: &yinz_integration_tests::GridSnapshot| {
            s.lines()
                .iter()
                .filter(|line| line.contains("-east-") || line.contains("-west-"))
                .map(|line| line.trim_matches(|c: char| "│› ".contains(c)).to_owned())
                .collect::<Vec<_>>()
        };
        let snapshot = yinz.wait_until("every matching host is listed", |s| {
            s.contains(&format!("> {query}"))
                && s.text.matches(status).count() == count
                && found(s).len() == count
        });
        let rows = found(&snapshot);
        let distinct: std::collections::BTreeSet<_> = rows.iter().collect();
        assert_eq!(distinct.len(), count, "{snapshot}");
        for region in ["east", "west"] {
            assert_eq!(
                rows.iter().filter(|row| row.contains(region)).count(),
                count / 2,
                "{snapshot}"
            );
        }
    };
    rows("shared-work", "Running", 4);
    rows("failed", "— discover", 2);
    yinz.quit();
}

/// The session did not close, so its row stays highlighted below the reason while its machine is
/// asked again, and Enter then tries again. Messages about waiting end when the check does.
#[test]
fn session_palette_keeps_the_highlight_after_a_failed_remote_switch() {
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
    yinz_integration_tests::test_env::init();
    let paths = yinz_integration_tests::test_env::paths();
    yinz_runtime::remote_hosts::remember(paths.cache_dir(), "box").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let [hold, deny, attempts] = ["hold", "deny", "attempts"].map(|name| bin.path().join(name));
    let sessions = serde_json::json!({
        "yinz_version": VERSION,
        "contract_version": CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": REMOTE_BOOTSTRAP_VERSION,
        "sessions": [["work", {"secs": 60, "nanos": 0}, "Running"]],
    });
    // The machine answers after `hold` is gone. It lists its session unless `deny` exists, and
    // refuses every attachment.
    yinz_test_support::write_warm_script(
        &bin.path().join("ssh"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*remote-sessions*) while [ -e '{}' ]; do sleep 0.05; done; [ -e '{}' ] && exit 255; echo '{sessions}' ;;\n*) echo attempt >> '{}'; echo 'Connection refused' >&2; exit 255 ;;\nesac\n",
            hold.display(),
            deny.display(),
            attempts.display()
        ),
    );
    let attempted = || {
        std::fs::read_to_string(&attempts)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let search_path = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            "load_plugins clear-defaults=true {{ \"yinz:session-palette\" {{ shared true; }}; }}\nenv {{ PATH {search_path:?}; }}"
        ))
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |s| s.contains("$"));
    palette_query(&yinz, "Switch session…");
    yinz.wait_until("session picker ready", |s| {
        s.contains("Esc Back") && !s.contains("Working")
    });
    yinz.send_stdin(b"box / work");
    yinz.wait_until("the remote session is highlighted", |s| {
        highlighted(s, "box / work") && s.contains("Running") && !s.contains("loading…")
    });
    std::fs::write(&hold, "").unwrap();
    let before = attempted();
    yinz.send_stdin(&keys::ENTER);
    let failed = |s: &yinz_integration_tests::GridSnapshot| {
        highlighted(s, "box / work")
            && s.lines()
                .iter()
                .any(|line| line.contains("│ ") && line.contains("SSH bootstrap on box failed"))
            && !s.contains("Select again")
    };
    yinz.wait_until("the reason stays while the machine is asked again", |s| {
        failed(s) && s.contains("Not confirmed")
    });
    let first = attempted();
    assert!(first > before);
    std::fs::remove_file(&hold).unwrap();
    yinz.wait_until("the reason stays when the machine has answered", |s| {
        failed(s) && !s.contains("Not confirmed")
    });
    std::fs::write(&hold, "").unwrap();
    std::fs::write(&deny, "").unwrap();
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("Enter tries again without another selection", |s| {
        attempted() > first && failed(s) && s.contains("Not confirmed")
    });

    let says = |s: &yinz_integration_tests::GridSnapshot, text: &str| {
        s.contains(&format!("│{text}")) && highlighted(s, "box / work")
    };
    let check_failed = |s: &yinz_integration_tests::GridSnapshot| {
        says(s, "Select again to retry: discovery failed")
    };
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the machine is still being asked", |s| {
        says(s, "box / work: Still checking this machine")
    });
    std::fs::remove_file(&hold).unwrap();
    yinz.wait_until("the failure replaces the first message", check_failed);

    std::fs::write(&hold, "").unwrap();
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the machine is asked again", |s| {
        says(s, "box / work: Checking again: discovery failed")
    });
    std::fs::remove_file(&hold).unwrap();
    yinz.wait_until("the failure replaces the second message", check_failed);

    std::fs::remove_file(&deny).unwrap();
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the session is listed again without a message", |s| {
        highlighted(s, "box / work")
            && !s.contains("Not confirmed")
            && ["box / work: ", "Select again"]
                .iter()
                .all(|text| !says(s, text))
    });
    yinz.quit();
}

#[test]
fn session_palette_confirms_killing_others_and_deleting_their_saved_state() {
    use yinz_types::input::actions::Action;

    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    source.wait_until("source ready", |s| s.contains("$"));
    let mut destination = TestRunner::new(TERMINAL_SIZE)
        .skip_concurrency_slot()
        .with_config("load_plugins clear-defaults=true {}\ndisable_session_metadata false")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let other = destination.expect_pty_spawn();
    other.output(PROMPT);
    destination.wait_until("destination ready", |s| s.contains("$"));
    assert_eq!(
        destination
            .run_actions_reporting(vec![Action::SaveSession])
            .0,
        0
    );
    destination.wait_for_serialized_session();
    palette_query(&source, "Kill all other sessions…");
    source.wait_until("kill targets and consequences", |s| {
        s.contains(destination.session_name())
            && s.contains("Stops their processes")
            && s.contains("Cancel")
    });
    source.send_stdin(&keys::ENTER);
    source.wait_until("kill cancelled", |s| {
        s.contains("> Kill all other sessions…")
    });
    assert!(!other.is_exited());
    source.send_stdin(&keys::ENTER);
    source.wait_until("kill confirmation reopened", |s| {
        s.contains(destination.session_name())
            && s.contains("Stops their processes")
            && s.contains("Esc Back")
    });
    source.send_stdin(b"\x1b[B\r");
    source.wait_until("kill completed", palette_closed);
    destination.wait_for_exit();
    source.send_stdin(b"still running");
    source.wait_until("bulk kill excludes the current session", |s| {
        s.contains("$ still running")
    });

    let saved = yinz_integration_tests::test_env::paths()
        .session_info_dir()
        .to_path_buf()
        .join(destination.session_name());
    assert!(saved.exists());
    palette_query(&source, "Delete all saved sessions…");
    source.wait_until("delete targets and consequences", |s| {
        s.contains(destination.session_name())
            && s.contains("Permanently removes saved state")
            && s.contains("Cancel")
    });
    source.send_stdin(&keys::ENTER);
    source.wait_until("deletion cancelled", |s| {
        s.contains("> Delete all saved sessions…")
    });
    assert!(saved.exists());
    source.send_stdin(&keys::ENTER);
    source.wait_until("delete confirmation reopened", |s| {
        s.contains(destination.session_name())
            && s.contains("Permanently removes saved state")
            && s.contains("Esc Back")
    });
    source.send_stdin(b"\x1b[B\r");
    source.wait_until("deletion acknowledged", palette_closed);
    assert!(!saved.exists());
    source.quit();
}

#[test]
fn session_palette_disconnect_targets_preserve_watchers() {
    let mut host = TestRunner::new(TERMINAL_SIZE)
        .with_config(
            "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }",
        )
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    host.wait_until("host ready", |s| s.contains("$"));
    let watcher = host.attach_watcher(TERMINAL_SIZE);
    watcher.wait_until("watcher connected", |s| s.contains("$"));
    palette_query(&host, "Disconnect other clients");
    host.wait_until("watchers excluded", |s| {
        s.contains("No other clients are connected")
    });
    host.send_stdin(&keys::ESC);
    // The next identical query must not match the palette's outgoing animation.
    host.wait_until("the first palette is dismissed", |s| {
        !s.contains("Do · Project:")
    });
    let client = host.attach_client(TERMINAL_SIZE);
    client.wait_until("ordinary client connected", |s| s.contains("$"));
    palette_query(&host, "Disconnect other clients");
    // Client ids are never reused, so the ordinary client's id depends on how many
    // connections came before it. Only it is a target: one id, not the watcher's too.
    host.wait_until("exact ordinary target", |s| {
        s.contains("Cancel")
            && s.lines().iter().any(|line| {
                line.split_once("Disconnect clients ")
                    .and_then(|(_, rest)| rest.split_once('?'))
                    .is_some_and(|(targets, _)| targets.trim().parse::<u32>().is_ok())
            })
    });
    let arrival = host.attach_client(TERMINAL_SIZE);
    arrival.wait_until("new client connected", |s| s.contains("$"));
    host.send_stdin(b"\x1b[B\r");
    host.wait_until("changed membership requires renewed consent", |s| {
        s.contains("Clients changed") && s.contains("Cancel")
    });
    host.send_stdin(b"\x1b[B\r");
    host.wait_until("disconnect completed", palette_closed);
    client.wait_until_raw_output("ordinary client kicked", |bytes| {
        String::from_utf8_lossy(bytes).contains("Disconnected by host")
    });
    arrival.wait_until_raw_output("new client kicked after confirmation", |bytes| {
        String::from_utf8_lossy(bytes).contains("Disconnected by host")
    });
    arrival.quit();
    client.quit();
    host.send_stdin(b"watcher-survived\r");
    watcher.wait_until("watcher remains connected", |s| {
        s.contains("watcher-survived")
    });
    watcher.quit();
    host.quit();
}

#[test]
fn configuration_palette_opens_categories_with_their_rows() {
    let config_dir = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.path().into())
        .with_config("pane_animations false\npane_frames true\npane_frame_style \"full\"\n")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    client_palette_query(yinz.main_client(), "Configuration");
    yinz.wait_until("configuration home page", |screen| {
        screen.contains("› Appearance")
    });
    yinz.send_stdin(b"\x1b[B");
    yinz.wait_until("Keyboard highlighted", |screen| {
        screen.contains("› Keyboard")
    });
    let start = yinz.raw_bytes().len();
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("key bindings highlighted", |screen| {
        screen.contains("› Key bindings")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("key binding modes", |screen| {
        screen.contains("When it is active")
    });
    // A temporary empty page makes the menu shrink and grow again during navigation.
    for (_, screen) in yinz.frames_after(start) {
        assert!(!screen.contains("Loading…"));
    }
    yinz.quit();
}

/// Search the configuration home page and open the page of a setting.
fn open_setting(yinz: &yinz_integration_tests::TestClient, label: &str) {
    client_palette_query(yinz, "Configuration");
    yinz.wait_until("configuration home page", |screen| {
        screen.contains("What it does") && screen.contains("Appearance")
    });
    yinz.send_stdin(label.as_bytes());
    yinz.wait_until("setting found", |screen| {
        screen.contains(&format!("> {label}")) && screen.contains(&format!("› {label}"))
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("setting page", setting_page);
}

fn setting_page(screen: &yinz_integration_tests::GridSnapshot) -> bool {
    screen.contains("Value: ‹") && screen.contains("[ Save permanently ]")
}

#[test]
fn configuration_palette_session_draft_can_be_saved_unchanged_permanently() {
    let config_dir = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.path().into())
        .with_config("pane_animations false\npane_frames true\npane_frame_style \"full\"\n")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("shell ready without a permission prompt", |screen| {
        screen.contains("$") && !screen.contains("Deny")
    });
    let second = yinz.attach_client(TERMINAL_SIZE);
    second.wait_until("second client sees the framed pane", |screen| {
        screen.contains("$") && screen.contains("┌")
    });
    open_setting(yinz.main_client(), "Pane frames");
    yinz.wait_until("the value of the file", |screen| {
        screen.contains("‹ Enabled ›") && screen.contains("Default: Enabled")
    });
    yinz.send_stdin(b"\x1b[C");
    yinz.wait_until("another value", |screen| screen.contains("‹ Disabled ›"));
    let managed = config_dir.path().join("config.d/yinz-managed.kdl");
    assert!(!managed.exists());
    yinz.send_stdin(b"\x1b[B");
    yinz.wait_until("session button selected", |screen| {
        screen.contains("Enter Apply to this session")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the list again, with the new value", |screen| {
        screen.contains("Pane frames: Disabled (this session)")
            && screen.lines().iter().any(|line| {
                line.contains("› Pane frames")
                    && line.contains("Disabled")
                    && line.contains("Session")
            })
    });
    second.wait_until("session edit reaches the second client", |screen| {
        screen.contains("$") && !screen.contains("┌")
    });
    let later = yinz.attach_client(TERMINAL_SIZE);
    later.wait_until("later client inherits the session edit", |screen| {
        screen.contains("$") && !screen.contains("┌")
    });
    assert!(!managed.exists());

    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("both values", |screen| {
        setting_page(screen)
            && screen.contains("‹ Disabled ›")
            && screen.contains("Saved: Enabled · This session: Disabled")
            && screen.contains("[ Undo session change ]")
    });
    yinz.send_stdin(b"\x1b[B\x1b[B");
    yinz.wait_until("save button selected", |screen| {
        screen.contains("Enter Save permanently")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("unchanged session value saved", |screen| {
        screen.contains("Pane frames: Disabled (saved)")
    });
    let saved = yinz_config::config::Config::load(
        None,
        Some(config_dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(saved.options.pane_frames, Some(false));
    assert_eq!(
        saved.options.pane_animations,
        yinz_config::config::Config::from_default_assets()
            .unwrap()
            .options
            .pane_animations
    );
    let managed = std::fs::read_to_string(managed).unwrap();
    assert!(managed.contains("pane_frames"));
    assert!(!managed.contains("pane_animations"));
    later.quit();
    second.quit();
    yinz.quit();
}

#[test]
fn configuration_palette_locked_default_routes_later_client_input_in_locked_mode() {
    let config_dir = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.path().into())
        .with_config("pane_animations false\ndefault_mode \"normal\"\n")
        .with_layout(LayoutInfo::Stringified(r#"layout { pane; pane size=2 borderless=true { plugin location="yinz:status-bar"; }; }"#.into()))
        // The raw terminal passes every key to `cat`, which shows Ctrl q as ^Q.
        .start_with_plugin_server("stty raw -echo; printf '$ '; exec cat -v");
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    open_setting(yinz.main_client(), "Starting mode");
    yinz.send_stdin(b"\x1b[C");
    yinz.wait_until("locked mode chosen", |screen| screen.contains("‹ locked ›"));
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("locked default applied", |screen| {
        screen.contains("Starting mode: locked (this session)")
    });
    let later = yinz.attach_client(TERMINAL_SIZE);
    later.wait_until("later client displays Locked", |screen| {
        screen.contains("LOCKED")
    });
    later.send_stdin(&keys::ctrl('q'));
    later.send_stdin(b"still-locked");
    later.wait_until("Ctrl q is input rather than Quit", |screen| {
        screen.contains("^Qstill-locked")
    });
    assert!(!config_dir.path().join("config.d/yinz-managed.kdl").exists());
    later.quit();
    yinz.quit();
}

#[test]
fn configuration_palette_asks_before_it_replaces_another_clients_change() {
    let config_dir = tempfile::tempdir().unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(config_dir.path().into())
        .with_config("pane_animations false\npane_frames true\npane_frame_style \"full\"\n")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    let second = yinz.attach_client(TERMINAL_SIZE);
    second.wait_until("second client ready", |screen| screen.contains("$"));
    open_setting(yinz.main_client(), "Pane frames");
    yinz.send_stdin(b"\x1b[C");
    yinz.wait_until("first draft", |screen| screen.contains("‹ Disabled ›"));

    // The other client changes another setting. That needs no question, and both changes stay.
    open_setting(&second, "Copy on select");
    second.send_stdin(b"\x1b[C");
    second.wait_until("second draft", |screen| screen.contains("‹ Disabled ›"));
    second.send_stdin(b"\x1b[B\r");
    second.wait_until("second edit applied", |screen| {
        screen.contains("Copy on select: Disabled (this session)")
    });
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("first edit applied", |screen| {
        screen.contains("Pane frames: Disabled (this session)")
    });
    second.send_stdin(DO);
    second.wait_until("the edit reaches both clients", |screen| {
        palette_closed(screen) && screen.contains("$") && !screen.contains("┌")
    });

    // Now both change the same setting.
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the page again", |screen| {
        setting_page(screen) && screen.contains("‹ Disabled ›")
    });
    open_setting(&second, "Pane frames");
    second.send_stdin(b"\x1b[D");
    second.wait_until("the other value", |screen| screen.contains("‹ Enabled ›"));
    second.send_stdin(b"\x1b[B\r");
    second.wait_until("the other value applied", |screen| {
        screen.contains("Pane frames: Enabled (this session)")
    });
    second.send_stdin(DO);
    second.wait_until("frames are back", |screen| {
        palette_closed(screen) && screen.contains("┌")
    });
    yinz.send_stdin(b"\x1b[B\r");
    let question = "Pane frames changed to Enabled meanwhile. Change it to Disabled?";
    yinz.wait_until("nothing is replaced without an answer", |screen| {
        screen.contains(question) && screen.contains("[ Cancel ]")
    });
    assert!(second.snapshot().contains("┌"));
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the draft is still there", |screen| {
        setting_page(screen) && screen.contains("‹ Disabled ›")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the question again", |screen| screen.contains(question));
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("the draft applied", |screen| {
        screen.contains("Pane frames: Disabled (this session)")
    });
    second.wait_until("the answer reaches both clients", |screen| {
        screen.contains("$") && !screen.contains("┌")
    });
    yinz.send_stdin(DO);
    yinz.wait_until("palette closed", palette_closed);
    open_setting(yinz.main_client(), "Copy on select");
    yinz.wait_until("the other client's edit remains", |screen| {
        screen.contains("This session: Disabled")
    });
    assert!(!config_dir.path().join("config.d/yinz-managed.kdl").exists());
    second.quit();
    yinz.quit();
}

#[test]
fn agent_key_sequence_opens_picker_without_a_plugin_and_returns_to_normal() {
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}\npane_animations false\nkeybinds { shared { bind \"Ctrl Alt a\" { OpenAgents; }; }; }")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let shell = yinz.expect_pty_spawn();
    shell.output(PROMPT);
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    yinz.send_stdin(b"\x05a");
    yinz.wait_until("empty Agents picker", |screen| {
        screen.contains("Agents") && screen.contains("Agent filters…")
    });
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("palette root", |screen| {
        screen.contains("Do · Project:") && !screen.contains("Agent filters…")
    });
    yinz.send_stdin(b"stale query");
    yinz.send_stdin(b"\x1b[97;7u");
    yinz.wait_until("already open palette navigates to Agents", |screen| {
        screen.contains("Agent filters…") && !screen.contains("stale query")
    });
    let (status, panes) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: false,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0);
    let panes: serde_json::Value = serde_json::from_str(&panes).unwrap();
    assert_eq!(
        panes.as_array().unwrap().len(),
        1,
        "picker launches no plugin pane: {panes}"
    );
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("back to root again", |screen| {
        screen.contains("Do · Project:") && !screen.contains("Agent filters…")
    });
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("palette closed", |screen| {
        !screen.contains("Do · Project:") && !screen.contains("Agent filters…")
    });
    yinz.send_stdin(b"a");
    shell.wait_for_stdin("normal mode forwards a", |bytes| bytes.ends_with(b"a"));
}

const SESSION_LIST_CONFIG: &str = r#"
load_plugins clear-defaults=true { "yinz:session-palette" { shared true; }; }
disable_session_metadata false
pane_animations false
keybinds { shared { bind "Ctrl Alt s" { OpenSessions; }; }; }
"#;

fn session_list_is_open(
    session: &str,
) -> impl Fn(&yinz_integration_tests::GridSnapshot) -> bool + use<> {
    let current = format!("Local / {session} — Current session");
    move |screen| {
        screen.contains("Switch session")
            && screen.contains(&current)
            && screen.contains("Esc Close")
    }
}

#[test]
fn open_sessions_key_opens_the_list_for_its_client_and_replaces_a_palette() {
    let open_sessions = b"\x1b[115;7u"; // Ctrl+Alt+s
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(SESSION_LIST_CONFIG)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("other client ready", |screen| screen.contains("$"));
    let list_is_open = session_list_is_open(yinz.session_name());

    yinz.send_stdin(open_sessions);
    yinz.wait_until("session list opened by its key", &list_is_open);
    other.send_stdin(b"other client types");
    other.wait_until("the other client keeps its pane", |screen| {
        screen.contains("other client types") && !screen.contains("Switch session")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("Escape closes the list", palette_closed);

    yinz.send_stdin(DO);
    yinz.wait_until("palette root", |screen| screen.contains("Do · Project:"));
    yinz.send_stdin(b"stale query");
    yinz.wait_until("root search", |screen| screen.contains("> stale query"));
    yinz.send_stdin(open_sessions);
    yinz.wait_until("the list replaces the open palette", |screen| {
        list_is_open(screen) && !screen.contains("stale query")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("Escape does not return to the root", palette_closed);
    other.quit();
    yinz.quit();
}

#[test]
fn clicking_the_host_name_lists_sessions_and_switches() {
    let mut source = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!("{SESSION_LIST_CONFIG}\nmouse_mode true"))
        .with_layout(LayoutInfo::Stringified(
            r#"layout {
                pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                pane
            }"#
            .into(),
        ))
        .start_with_plugin_server(SHELL);
    let mut destination = TestRunner::new(TERMINAL_SIZE)
        .skip_concurrency_slot()
        .with_config(SESSION_LIST_CONFIG)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let destination_pane = destination.expect_pty_spawn();
    destination_pane.output(b"DESTINATION_SESSION\r\n$ ");

    let names = format!(" {TEST_HOSTNAME} ({}) ", source.session_name());
    source.wait_until("source ready, with its names in the bar", |screen| {
        screen.contains("$") && screen.lines()[0].starts_with(&names)
    });
    // The first letter of the host name, in the first row.
    source.send_stdin(b"\x1b[<0;2;1M\x1b[<0;2;1m");
    source.wait_until(
        "session list opened by the click",
        session_list_is_open(source.session_name()),
    );
    source.send_stdin(destination.session_name().as_bytes());
    source.wait_until("live session is highlighted", |screen| {
        screen.contains(&format!("> {}", destination.session_name()))
            && highlighted(screen, &format!("Local / {}", destination.session_name()))
            && screen.contains("Running")
            && !screen.contains("Loading")
    });
    source.send_stdin(&keys::ENTER);
    source.wait_until("destination attached", |screen| {
        screen.contains("DESTINATION_SESSION") && palette_closed(screen)
    });
    source.send_stdin(b"destination input");
    destination_pane.wait_for_stdin("input reached destination", |bytes| {
        bytes == b"destination input"
    });
    // The destination ends first, as in `command_palette_switches_to_a_live_session`.
    destination.quit();
    yinz_session::sessions::kill_session(
        &yinz_integration_tests::test_env::paths(),
        &yinz_types::internal_ids::SessionName::new(source.session_name()),
    )
    .unwrap();
    source.wait_for_exit();
}

#[test]
fn open_sessions_cli_action_opens_the_list() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(SESSION_LIST_CONFIG)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    assert_eq!(yinz.run_cli_action(CliAction::OpenSessions), 0);
    yinz.wait_until(
        "session list opened by the CLI",
        session_list_is_open(yinz.session_name()),
    );
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("Escape closes the list", palette_closed);
    yinz.quit();
}
