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

use std::path::{Path, PathBuf};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    keys, wait_for_plugins, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE,
};
use yinz_types::cli::PluginState;
use yinz_types::data::Event;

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

/// A shell that says when it is up and repeats each line typed into it.
const SHELL: &str = "printf 'SHELL READY\\r\\n'\nwhile IFS= read -r line; do printf 'SHELL GOT <%s>\\r\\n' \"$line\"; done\n";

/// Stub agents. These sessions use the real plugin server, so launches start real processes: each
/// stub records how it was started, says which launch it is, and repeats what is typed into it.
struct Agents {
    records: tempfile::TempDir,
    /// The folder the source agent works in.
    topic: PathBuf,
}

/// How one stub agent was started.
struct Launch {
    cwd: PathBuf,
    args: Vec<String>,
    inline_hooks: bool,
}

impl Agents {
    fn install() -> Self {
        let records = tempfile::tempdir().unwrap();
        let root = records.path().canonicalize().unwrap();
        let topic = root.join("topic");
        std::fs::create_dir(&topic).unwrap();
        let agents = Self { records, topic };
        for kind in ["claude", "codex"] {
            agents.stub(kind);
        }
        agents
    }

    /// Install a stub on the PATH, where the harness puts provider-bin first.
    fn stub(&self, kind: &str) {
        let root = self.topic.parent().unwrap();
        let script = format!(
            r#"[ "$*" = 'app-server daemon start' ] && exit 0
[ "$1" = app-server ] && exit 1
[ "$*" = --version ] && exit 0
n=1
while ! mkdir "{root}/{kind}-$n" 2>/dev/null; do n=$((n + 1)); done
record="{root}/{kind}-$n"
printf '%s' "$PWD" > "$record/cwd"
printf '%s' "$YINZ_CLAUDE_INLINE_HOOKS" > "$record/hooks"
for arg; do printf '%s\0' "$arg"; done > "$record/args"
printf '{kind} %s READY\r\n' "$n"
while IFS= read -r line; do printf '{kind} %s GOT <%s>\r\n' "$n" "$line"; done
"#,
            root = root.display(),
        );
        let provider_bin = yinz_integration_tests::test_env::init().join("provider-bin");
        yinz_test_support::write_warm_script(&provider_bin.join(kind), &script);
    }

    fn layout(&self, kind: &str) -> LayoutInfo {
        LayoutInfo::Stringified(format!(
            "layout {{ pane command=\"{kind}\" cwd=\"{}\"; }}",
            self.topic.display()
        ))
    }

    /// How the `number`th `kind` was started. Read it once that agent is on screen.
    fn launch(&self, kind: &str, number: usize) -> Launch {
        let record = self.records.path().join(format!("{kind}-{number}"));
        let read = |name| std::fs::read_to_string(record.join(name)).unwrap();
        Launch {
            cwd: read("cwd").into(),
            args: read("args")
                .split_terminator('\0')
                .map(str::to_owned)
                .collect(),
            inline_hooks: read("hooks") == "1",
        }
    }

    /// How many times `kind` was started, the source included.
    fn count(&self, kind: &str) -> usize {
        std::fs::read_dir(self.records.path())
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_str()
                    .unwrap()
                    .strip_prefix(kind)
                    .is_some_and(|rest| rest.starts_with('-'))
            })
            .count()
    }

    /// The launch went through `yinz agent <kind>`, in the source's folder.
    fn assert_wrapped(&self, kind: &str, number: usize) {
        let launch = self.launch(kind, number);
        assert_eq!(launch.cwd, self.topic);
        if kind == "codex" {
            assert_eq!(launch.args[0], "--remote", "{:?}", launch.args);
            assert!(launch.args[1].starts_with("unix://"), "{:?}", launch.args);
            assert_eq!(launch.args[2..], ["--cd", self.topic.to_str().unwrap()]);
        } else {
            assert!(launch.inline_hooks, "{:?}", launch.args);
            assert_eq!(launch.args[0], "--settings", "{:?}", launch.args);
        }
    }
}

/// Type a line into the focused pane, and wait for `pane` to repeat it.
fn type_into(yinz: &TestSession, pane: &str, line: &str) {
    yinz.send_stdin(format!("{line}\r").as_bytes());
    let echo = format!("{pane} GOT <{line}>");
    yinz.wait_until(&echo, |screen| screen.contains(&echo));
}

/// Wait for the source agent and report its kind as its hooks would: a stub's foreground program
/// is its shell. Plugins have the record once a pane report lists it.
fn source_ready(yinz: &TestSession, kind: &str) {
    let ready = format!("{kind} 1 READY");
    yinz.wait_until(&ready, |screen| screen.contains(&ready));
    let reports = yinz.stream_events(&["pane_update"]);
    reports.wait_for_event("PaneUpdate");
    let report = CliAction::AgentReport {
        pane_id: Some("terminal_0".into()),
        kind: Some(kind.into()),
        state: Some("idle".into()),
        detail: None,
        cwd: None,
        hook_json: false,
        clear: false,
        run_id: None,
    };
    assert_eq!(yinz.run_cli_action(report), 0);
    let record = format!("\"kind\":\"{kind}\"");
    reports.wait_for_event_matching("PaneUpdate", |json| json.contains(&record));
}

fn terminal_count(yinz: &TestSession) -> usize {
    list_panes(yinz)
        .iter()
        .filter(|pane| !pane.pane_info.is_plugin())
        .count()
}

#[test]
fn duplicate_agent_never_shows_the_spawn_form() {
    duplicate_agent_shortcut(true);
}

#[test]
fn duplicate_of_a_shell_notifies_without_showing_the_spawn_form() {
    duplicate_agent_shortcut(false);
}

const DUPLICATE_CONFIG: &str = r#"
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

fn duplicate_agent_shortcut(is_agent: bool) {
    let agents = Agents::install();
    let layout = if is_agent {
        agents.layout("claude")
    } else {
        LayoutInfo::Stringified(SHELL_ONLY.to_owned())
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(DUPLICATE_CONFIG)
        .with_layout(layout)
        .start_with_plugin_server(SHELL);
    if is_agent {
        source_ready(&yinz, "claude");
    } else {
        yinz.wait_until("the source pane is ready", |snapshot| {
            snapshot.contains("SHELL READY")
        });
    }
    // The duplicate plugin unloads once it has duplicated, so a pane it had would be gone by the
    // time the session is listed: every pane report it could have appeared in is kept instead.
    let pane_reports = yinz.stream_events(&["pane_update"]);
    pane_reports.wait_for_event("PaneUpdate");
    for attempt in 1..=if is_agent { 2 } else { 1 } {
        yinz.send_stdin(&keys::ctrl('d'));
        if is_agent {
            // The source is the first launch.
            let duplicate = format!("claude {}", attempt + 1);
            yinz.wait_until("the duplicate is visible", |snapshot| {
                snapshot.contains(&format!("{duplicate} READY"))
            });
            agents.assert_wrapped("claude", attempt + 1);
            type_into(&yinz, &duplicate, &format!("duplicate-{attempt}"));
        } else {
            yinz.wait_until("duplication reports a non-agent pane", |snapshot| {
                snapshot.contains("the focused pane is not an agent")
            });
            type_into(&yinz, "SHELL", "source keeps focus");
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
    let (code, output) = yinz.run_cli_action_reporting(CliAction::RenamePane {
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

/// The plugin is shared, so one press launches once however many clients are attached.
#[test]
fn one_duplicate_press_with_two_clients_starts_one_agent() {
    let agents = Agents::install();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(DUPLICATE_CONFIG)
        .with_layout(agents.layout("claude"))
        .start_with_plugin_server(SHELL);
    source_ready(&yinz, "claude");
    let other = yinz.attach_client(TERMINAL_SIZE);
    other.wait_until("the second client attaches", |s| {
        s.contains("claude 1 READY")
    });
    yinz.send_stdin(&keys::ctrl('d'));
    yinz.wait_until("the duplicate is visible", |s| s.contains("claude 2 READY"));
    other.wait_until("the second client sees the duplicate", |s| {
        s.contains("claude 2 READY")
    });
    // The plugin closes after its only launch, so nothing can start another once it is gone.
    wait_for_plugins(&yinz, "the duplicate plugin to close", |plugins| {
        !plugins
            .iter()
            .any(|status| status.location == "yinz:new-agent")
    });
    assert_eq!(terminal_count(&yinz), 2);
    assert_eq!(agents.count("claude"), 2);
    other.quit();
    yinz.quit();
}

/// This server refuses SDK builtins, as one without a verified image to run them from does. A press
/// then reports the failure in a toast and in the plugin's status, and leaves the source as it was.
#[test]
fn a_duplicate_that_cannot_start_adds_no_pane_and_leaves_the_source_usable() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(DUPLICATE_CONFIG)
        .with_layout(LayoutInfo::Stringified(
            "layout { pane command=\"claude\"; }".into(),
        ))
        .refuse_sdk_builtins()
        .start();
    let source = yinz.expect_pty_spawn();
    source.output(b"SOURCE READY\r\n");
    yinz.wait_until("the source pane is ready", |s| s.contains("SOURCE READY"));
    yinz.send_stdin(&keys::ctrl('d'));
    let plugins = wait_for_plugins(&yinz, "the duplicate plugin to fail", |plugins| {
        plugins.iter().any(|status| {
            status.location == "yinz:new-agent" && status.state == PluginState::Failed
        })
    });
    let duplicate = plugins
        .iter()
        .find(|status| status.location == "yinz:new-agent")
        .unwrap();
    let error = duplicate.latest_error.as_deref().unwrap_or_default();
    assert!(
        error.contains("requires a verified server executable"),
        "{duplicate:#?}"
    );
    // The screen answers this after it handled the failure, and renders the marker later still.
    let panes = list_panes(&yinz);
    assert_eq!(panes.len(), 1, "{panes:#?}");
    source.output(b"AFTER THE FAILURE\r\n");
    let settled = yinz.wait_until("output after the failure", |s| {
        s.contains("AFTER THE FAILURE") && s.contains("failed to load")
    });
    assert!(!settled.contains("Create agent"), "{}", settled.text);
    yinz.send_stdin(b"still typing");
    source.wait_for_stdin("the source keeps focus", |bytes| {
        bytes.ends_with(b"still typing")
    });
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
fn list_panes(yinz: &TestSession) -> yinz_types::data::ListPanesResponse {
    let (code, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: true,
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
        .start_with_plugin_server(SHELL);
    yinz.wait_until("source pane is on screen", |grid| {
        grid.contains("SHELL READY")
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
    // PTY creation precedes ApplyLayout; wait for the pane before sending its shortcut.
    yinz.wait_until("source pane is on screen", |grid| {
        grid.contains("SHELL READY")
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
        .start_with_plugin_server(SHELL);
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
        .start_with_plugin_server(SHELL);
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

/// The modal drags by its frame like any other, though it places itself on a `TabUpdate` and a
/// drag *is* a `TabUpdate`. Answering that one by asking for its opening row again would snap it
/// back to where it started, so it asks only when its size changes. The host also keeps an overlay
/// where a person dragged it. It does not do that for a plain floating pane, so both are dragged.
#[test]
fn the_new_agent_modal_can_be_dragged_by_its_frame() {
    for config in [NEW_AGENT_OVERLAY_CONFIG, NEW_AGENT_CONFIG] {
        drag_modal_by_its_frame(config);
    }
}

fn drag_modal_by_its_frame(config: &str) {
    /// The help line while a text field has focus.
    const TEXT_HELP: &str = "<Enter> edit";
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(config)
        .with_layout(LayoutInfo::Stringified(SHELL_ONLY.to_owned()))
        .start_with_plugin_server(SHELL);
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

    // and it stays there. The host sends the drag's `TabUpdate` to the plugin before these keys,
    // and the plugin answers in order, so once their effect is on screen a placement sent for the
    // drag has been applied too.
    assert!(!snapshot.contains(TEXT_HELP), "{}", snapshot.text);
    for _past in ["Project", "Agent"] {
        yinz.send_stdin(&keys::TAB);
    }
    let snapshot = yinz.wait_until("the modal moved focus after the drag", |snapshot| {
        snapshot.contains(TEXT_HELP)
    });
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

fn shortcut_config(action: &str) -> String {
    format!(
        r#"
agent_pane_min_columns 80
agent_pane_min_rows 24
keybinds {{
  normal {{
    bind "Ctrl b" {{
      LaunchOrFocusPlugin "new-agent" {{ floating true; {action} }}
    }}
  }}
}}
plugins {{ new-agent location="yinz:new-agent"; }}
load_plugins clear-defaults=true {{ "yinz:agent-service"; }}
"#
    )
}

fn normal_agent_shortcut(action: &str, kind: &str) {
    let agents = Agents::install();
    let source_kind = if action == "fork_focused" {
        "claude"
    } else {
        kind
    };
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&shortcut_config(&format!("{action} true;")))
        .with_layout(agents.layout(source_kind))
        .start_with_plugin_server(SHELL);
    let original = format!("{source_kind} 1 READY");
    source_ready(&yinz, source_kind);
    yinz.send_stdin(&keys::ctrl('b'));
    if action == "fork_focused" {
        yinz.wait_until("the normal fork picker", |s| {
            s.contains("forking claude in topic") && s.contains("Codex")
        });
        yinz.send_stdin(&keys::TAB);
        yinz.send_stdin(&keys::ENTER);
    }
    let number = if kind == source_kind { 2 } else { 1 };
    let new = format!("{kind} {number}");
    yinz.wait_until(
        "the picker closes and both agent panes are visible in the source tab",
        |s| {
            s.contains(&original)
                && s.contains(&format!("{new} READY"))
                && !s.contains("Fork agent")
        },
    );
    agents.assert_wrapped(kind, number);
    // Only the new pane repeats the line, and the source is still there.
    type_into(&yinz, &new, "NEW INPUT");
    assert!(!yinz
        .snapshot()
        .contains(&format!("{source_kind} 1 GOT <NEW INPUT>")));
    assert_eq!(terminal_count(&yinz), 2);
    yinz.quit();
}

/// A refused launch keeps the picker, and the same press works once the cause is gone.
#[test]
#[expect(
    unsafe_code,
    reason = "the in-process server looks for agents in this process's PATH"
)]
fn a_rejected_fork_can_be_retried_from_the_same_picker() {
    let agents = Agents::install();
    let provider_bin = yinz_integration_tests::test_env::init().join("provider-bin");
    // Only the test installs this agent, even on a machine that has the real one.
    let path = std::env::join_paths([&provider_bin, Path::new("/usr/bin"), Path::new("/bin")]);
    // SAFETY: no session has started, so the test has no other threads. Under nextest the
    // process has no other test, and libtest's main thread waits for this one without reading
    // the environment.
    unsafe { std::env::set_var("PATH", path.unwrap()) };
    let config = shortcut_config("fork_focused true;");
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        // The default agent-exit plugin would cover the pane of the agent that failed to start.
        .with_config(&format!("{config}\nhooks {{ agent_exit \"\"; }}\n"))
        .with_layout(agents.layout("claude"))
        .start_with_plugin_server(SHELL);
    source_ready(&yinz, "claude");
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("the fork picker", |s| s.contains("forking claude in topic"));
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the agent list", |s| s.contains("Cursor"));
    yinz.send_stdin(b"\x1b[B\x1b[B");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the missing agent is chosen", |s| {
        s.contains("Agent: Pi") && !s.contains("Cursor")
    });
    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the picker reports the refusal", |s| {
        s.contains("Fork agent") && s.contains("command failed to start")
    });
    // Yinz keeps the pane that could not start, so the user can run it again.
    yinz.wait_until("the failed pane is held", |s| {
        s.contains("Command not found: pi")
    });
    assert_eq!(terminal_count(&yinz), 2);
    agents.stub("pi");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the retry opens the fork and closes the picker", |s| {
        s.contains("pi 1 READY") && !s.contains("Fork agent")
    });
    assert_eq!(agents.launch("pi", 1).cwd, agents.topic);
    assert_eq!(terminal_count(&yinz), 3);
    yinz.quit();
}

fn open_hook_menu(
    client: &yinz_integration_tests::TestClient,
    labels: &[&str],
) -> yinz_integration_tests::GridSnapshot {
    use yinz_integration_tests::client_screen::HookMenu;
    // Under load the 100ms hook deadline can install the configured fallback.
    // Dismiss that menu before requesting a new response from the hook.
    let read = |s: &yinz_integration_tests::GridSnapshot| HookMenu::read(&s.text, labels);
    for _ in 0..5 {
        client.send_stdin(b"\x1b[<2;5;5M\x1b[<2;5;5m");
        let menu = client.wait_until(&format!("menu with {labels:?}"), |s| {
            read(s) != HookMenu::Pending
        });
        if read(&menu) == HookMenu::Ready {
            return menu;
        }
        client.send_stdin(&keys::ESC);
        client.wait_until("configured fallback dismissed", |s| {
            read(s) == HookMenu::Pending
        });
    }
    panic!("context menu hook repeatedly timed out for {labels:?}");
}

#[test]
fn configured_context_menu_filters_copy_and_dispatches_to_the_real_shell() {
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(r#"
mouse_mode true
load_plugins clear-defaults=true { "yinz:context-menu"; }
hooks { context_menu "yinz:context-menu"; }
context_menu {
    "Copy" { Copy; }
    separator
    "Insert command" { WriteChars "from-menu"; }
}
"#)
        .start_with_plugin_server("#!/bin/sh\nprintf 'menu shell$ '\nwhile read -r line; do printf 'received %s\\n' \"$line\"; done\n");
    yinz.wait_until("the real shell loads", |s| s.contains("menu shell$"));
    open_hook_menu(yinz.main_client(), &["Insert command"]);
    yinz.send_stdin(b"\x1b[B\r");
    yinz.wait_until("configured menu action inserted text", |s| {
        s.contains("from-menu") && !s.contains("Insert command")
    });
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("command reached the shell", |s| {
        s.contains("received from-menu")
    });
    yinz.quit();
}

#[test]
fn context_menu_agent_actions_keep_each_clients_source_and_tab() {
    // The harness prepends provider-bin to PATH; replace its failing Codex stub.
    let provider_bin = yinz_integration_tests::test_env::init().join("provider-bin");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let alpha = root.join("alpha");
    let beta = root.join("beta");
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
    let panes = || list_panes(&yinz);
    let mut sources: Vec<_> = panes()
        .into_iter()
        .filter(|p| !p.pane_info.is_plugin())
        .collect();
    // Tab titles follow the active command. The two layout positions are stable.
    sources.sort_by_key(|source| source.tab_position);
    let [first, second] = sources.as_slice() else {
        panic!("expected one source per tab, got {sources:?}");
    };
    assert_eq!(
        [first.tab_position.get(), second.tab_position.get()],
        [0, 1]
    );
    for (source, kind) in [(first, "claude"), (second, "codex")] {
        assert_eq!(
            yinz.run_cli_action(CliAction::AgentReport {
                pane_id: Some(source.pane_info.id.to_string()),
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
    let agent_actions = &["Duplicate agent", "Fork agent"];
    open_hook_menu(yinz.main_client(), agent_actions);
    yinz.send_stdin(b"\x1b[B\x1b[B\r");
    yinz.wait_until("A's fork picker", |s| s.contains("forking claude in alpha"));
    let first_picker = panes()
        .into_iter()
        .find(|p| p.pane_info.process.plugin_url.as_deref() == Some("yinz:new-agent"))
        .unwrap();

    let menu = open_hook_menu(&other, agent_actions);
    let (column, row) = position_of(&menu, "Fork agent");
    other.send_stdin(&sgr_press(column + 1, row + 1));
    other.send_stdin(&sgr_release(column + 1, row + 1));
    other.wait_until("B's distinct fork picker", |s| {
        s.contains("forking codex in beta")
    });
    let listed = panes();
    let pickers: Vec<_> = listed
        .iter()
        .filter(|p| p.pane_info.process.plugin_url.as_deref() == Some("yinz:new-agent"))
        .collect();
    assert_eq!(pickers.len(), 2, "{listed:?}");
    let second_picker = pickers
        .iter()
        .find(|p| p.pane_info.id != first_picker.pane_info.id)
        .unwrap();
    assert_eq!(first_picker.tab_id, first.tab_id);
    assert_eq!(second_picker.tab_id, second.tab_id);
    assert_ne!(second_picker.tab_id, first_picker.tab_id);
    assert!(listed
        .iter()
        .any(|p| p.pane_info.id == first_picker.pane_info.id && p.tab_id == first_picker.tab_id));
    yinz.wait_until("A's picker retains its source", |s| {
        s.contains("forking claude in alpha") && !s.contains("forking codex")
    });

    other.send_stdin(&keys::ESC);
    other.wait_until("B closes its picker", |s| {
        s.contains("SOURCE codex") && !s.contains("Fork agent")
    });
    open_hook_menu(&other, agent_actions);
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
        .find(|p| {
            !p.pane_info.is_plugin()
                && !sources
                    .iter()
                    .any(|source| source.pane_info.id == p.pane_info.id)
        })
        .unwrap();
    assert_eq!(spawned.tab_id, second_picker.tab_id);
    yinz.wait_until("A's picker remains open after B duplicates", |s| {
        s.contains("forking claude in alpha") && !s.contains("SOURCE codex")
    });
    other.quit();
    yinz.quit();
}

#[test]
fn fork_refuses_a_foreign_source_reference_even_when_the_terminal_id_exists() {
    let agents = Agents::install();
    let foreign = r#"
        fork_focused true
        caller_terminal_pane_id "0"
        caller_terminal_pane_ref "ffffffffffff"
"#;
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&shortcut_config(foreign))
        .with_layout(agents.layout("claude"))
        .start_with_plugin_server(SHELL);
    source_ready(&yinz, "claude");
    assert_eq!(
        list_panes(&yinz)[0].pane_info.id,
        yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0))
    );
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("the fork picker opens", |s| {
        s.contains("forking claude in topic")
    });
    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("the fork picker reports the stale source", |s| {
        s.contains("no longer available")
    });
    assert_eq!(terminal_count(&yinz), 1);
    assert_eq!(agents.count("codex"), 0);
    // The source is still running.
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("the picker closes", |s| !s.contains("Fork agent"));
    type_into(&yinz, "claude 1", "still here");
    yinz.quit();
}

#[test]
fn cursor_beside_duplicate_and_held_rerun_without_reports() {
    let agents = Agents::install();
    agents.stub("cursor-agent");
    let config = shortcut_config("fork_focused true;").replace(
        "normal {",
        r#"normal {
    bind "Ctrl d" { LaunchPlugin "yinz:new-agent" { duplicate_focused true; }; }"#,
    );
    // Leave room for the ready line after three successive splits.
    let mut size = TERMINAL_SIZE;
    size.cols = 240;
    let mut yinz = TestRunner::new(size)
        .with_config(&config)
        .with_layout(agents.layout("claude"))
        .start_with_plugin_server(SHELL);
    source_ready(&yinz, "claude");
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("fork picker", |s| s.contains("forking claude in topic"));
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(b"cursor");
    yinz.wait_until("Cursor option", |s| s.contains("Cursor"));
    yinz.send_stdin(&keys::ENTER);
    yinz.send_stdin(&keys::TAB);
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("Cursor fork", |s| s.contains("cursor-agent 1 READY"));
    for n in 2..=3 {
        yinz.send_stdin(&keys::ctrl('d'));
        let ready = format!("cursor-agent {n} READY");
        yinz.wait_until(&ready, |s| s.contains(&ready));
    }
    let events = yinz.stream_events(&["pane_update"]);
    events.wait_for_event("PaneUpdate");
    yinz.send_stdin(&keys::ctrl('c'));
    events.wait_for_event_matching("PaneUpdate", |json| {
        reported_terminals(json).any(|pane| pane.process.is_held)
    });
    // The held pane is published before the exit plugin takes focus and accepts Enter.
    yinz.wait_until("Cursor restart controls", |s| s.contains("restart agent"));
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("Cursor reruns", |s| s.contains("cursor-agent 4 READY"));
    assert_eq!(terminal_count(&yinz), 4);
    yinz.quit();
}

fn reported_terminals(json: &str) -> impl Iterator<Item = yinz_types::data::PaneInfo> {
    let Event::PaneUpdate(manifest) = serde_json::from_str(json).unwrap() else {
        panic!("expected pane update: {json}");
    };
    manifest
        .panes
        .into_values()
        .flatten()
        .filter(|pane| !pane.is_plugin())
}

#[test]
fn retired_provider_duplicate_runnable_stub() {
    let agents = Agents::install();
    agents.stub("opencode");
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(DUPLICATE_CONFIG)
        .with_layout(agents.layout("opencode"))
        .start_with_plugin_server(SHELL);
    source_ready(&yinz, "opencode");
    let source = list_panes(&yinz)[0].pane_info.id;
    let events = yinz.stream_events(&["pane_update"]);
    events.wait_for_event("PaneUpdate");
    yinz.send_stdin(&keys::ctrl('d'));
    yinz.wait_until("duplicate rejects an unregistered agent", |s| {
        s.contains("Provider is unavailable")
    });
    wait_for_plugins(&yinz, "duplicate plugin closes", |plugins| {
        !plugins
            .iter()
            .any(|p| p.location == "yinz:new-agent" && p.state == PluginState::Running)
    });
    type_into(&yinz, "opencode 1", "still focused");
    assert_eq!(terminal_count(&yinz), 1);
    assert_eq!(agents.count("opencode"), 1);
    let (code, output) = yinz.run_cli_action_reporting(CliAction::RenamePane {
        name: "REJECTION SETTLED".into(),
        pane_id: Some(source.to_string()),
    });
    assert_eq!(code, 0, "{output}");
    events.wait_for_event_matching("PaneUpdate", |json| {
        reported_terminals(json).any(|pane| pane.id == source && pane.title == "REJECTION SETTLED")
    });
    for (event, json) in events.streamed_events() {
        if event == "PaneUpdate" {
            let ids: Vec<_> = reported_terminals(&json).map(|pane| pane.id).collect();
            assert_eq!(ids, [source], "{json}");
        }
    }
}

#[test]
fn retired_provider_modal_external_executable() {
    let agents = Agents::install();
    agents.stub("samplebot");
    agents.stub("actual-worker");
    let file = yinz_test_support::stage_sdk_peer(
        &agents.topic,
        "samplebot",
        "pane\npermissions \"RunCommands\"",
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NEW_AGENT_CONFIG)
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",
            file.display()
        )))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("registration", |grid| grid.contains("provider ready"));
    yinz.send_stdin(&keys::ctrl('b'));
    yinz.wait_until("modal", |s| s.contains("Create and switch branch"));
    yinz.send_stdin(b"\t\r");
    yinz.wait_until("chooser", |s| s.contains("Cursor"));
    for _ in 0..6 {
        yinz.send_stdin(b"\x1b[B");
    }
    yinz.wait_until("external provider", |s| s.contains("Samplebot"));
    yinz.send_stdin(b"\r\t\t\t\t\t\r");
    yinz.wait_until("no branch", |s| {
        s.text
            .lines()
            .any(|l| l.contains("Create and switch branch") && l.contains("[ ]"))
    });
    yinz.send_stdin(b"\t\t\t\t\t\t\r");
    yinz.wait_until("external executable", |s| {
        s.contains("actual-worker 1 READY")
    });
    type_into(&yinz, "actual-worker 1", "focused");
    assert_eq!(agents.count("samplebot"), 0);
    assert!(agents
        .launch("actual-worker", 1)
        .args
        .contains(&"--sample".into()));
    yinz.quit();
}

#[test]
fn context_menu_publisher_session_routes_keyboard_and_pointer_to_different_owners() {
    let roots = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let [first, second] = roots.each_ref().map(|dir| {
        yinz_test_support::stage_sdk_peer(
            dir.path(),
            "menu-publisher",
            r#"permissions "PublishContextMenuEntries" "WriteToStdin""#,
        )
    });
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(r#"
mouse_mode true
load_plugins clear-defaults=true {{
    "yinz:context-menu"
    "file:{}" {{ label "Alpha"; priority "1"; }}
    "file:{}" {{ label "Beta"; priority "5"; }}
}}
hooks {{ context_menu "yinz:context-menu"; }}
context_menu {{
    "Copy" {{ Copy; }}
    separator
    "Configured" {{ WriteChars "unexpected"; }}
}}
"#, first.display(), second.display()))
        .start_with_plugin_server("#!/bin/sh\nprintf 'menu shell$ '\nwhile read -r line; do printf 'received %s\\n' \"$line\"; done\n");
    session.wait_until("shell ready", |s| s.contains("menu shell$"));
    let plugins = wait_for_plugins(&session, "both menu publishers loaded", |plugins| {
        plugins
            .iter()
            .filter(|p| {
                p.state == PluginState::Running
                    && p.subscriptions
                        .iter()
                        .any(|s| s == "ContextMenuEntryActivated")
            })
            .count()
            == 2
    });
    // Both publish "Share" with the same local ID. Find the displayed
    // identities from the host, independently of load order and priority.
    let [alpha, beta] = ["Alpha", "Beta"].map(|name| {
        let plugin = plugins
            .iter()
            .find(|p| {
                p.configuration
                    .get("label")
                    .is_some_and(|label| label == name)
            })
            .unwrap();
        format!("#{} Share", plugin.id)
    });
    let labels = ["Configured", &alpha, &beta];
    open_hook_menu(session.main_client(), &labels);
    session.send_stdin(b"\x1b[B\x1b[B\r");
    session.wait_until("higher priority action selected by key", |s| {
        s.contains("received Beta-1")
    });
    let menu = open_hook_menu(session.main_client(), &labels);
    let row = menu.row_of_line(&alpha).unwrap() + 1;
    session.send_stdin(format!("\x1b[<0;8;{row}M\x1b[<0;8;{row}m").as_bytes());
    session.wait_until("other publisher selected by pointer", |s| {
        s.contains("received Alpha-1")
    });
    session.quit();
}
