#![cfg(unix)]

//! The tab bar is the one place the project name is actually for.
//!
//! Both ends are unit-tested — agent works out the label from the agents in a
//! tab, and the server turns labels into names — but they are in different
//! processes with a protobuf between them, and neither test can say the name
//! made it onto the bar. Only a real session with a real grid says that.

use yinz_cli::args::CliAction;
use yinz_integration_tests::test_env::{self, write_git_repository, write_git_worktree};
use yinz_integration_tests::{keys, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE};
use yinz_test_support::write_warm_script;
use yinz_types::internal_ids::TerminalId;

/// agent, the daemon that finds the agents, and the store that turns the
/// checkouts they are in into projects. All three are needed: without the store
/// there is a checkout but no project, and so nothing to name a tab after.
const AGENT_PROJECT_CONFIG: &str = r#"plugins {
  agent-service location="yinz:agent-service"
  project-store location="yinz:project-store"
}
load_plugins clear-defaults=true {
  "agent-service"
  "project-store"
}
"#;

/// Programs that panes run. Each is the system shell under another name, so the server sees that
/// name in the foreground, and the test decides what the program prints and when it exits.
const PROGRAMS: [&str; 4] = ["zsh", "vim", "codex", "claude"];

/// Reads commands from the test, as [`PROGRAMS`] do without arguments.
const COMMAND_LOOP: &str = "while read -r line; do eval \"$line\"; done";

/// A shell with job control that prints one prompt and then only what it is told to print.
fn shell_script() -> String {
    format!("export PS1= PS2=\nset -m\nstty -echo\nprintf '$ '\n{COMMAND_LOOP}")
}

/// Start a session whose default shell is [`shell_script`]. A command sent before the panes
/// exist is lost.
fn start(runner: TestRunner) -> TestSession {
    // The harness puts this folder first in PATH, with a failing Codex stub.
    let bin = test_env::init().join("provider-bin");
    for program in PROGRAMS {
        let path = bin.join(program);
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink("/bin/sh", path).unwrap();
    }
    let yinz = runner.start_with_plugin_server(&shell_script());
    yinz.wait_until("the focused shell's prompt", |screen| screen.contains("$ "));
    yinz
}

/// The same shell for a pane with a command of its own, which titles show by name.
fn zsh() -> std::path::PathBuf {
    let path = test_env::init().join("home/zsh");
    let script = path.with_extension("rc");
    std::fs::write(&script, shell_script()).unwrap();
    write_warm_script(&path, &format!("exec zsh '{}'", script.display()));
    path
}

/// A pane whose foreground program reads commands from the test.
struct Program<'a> {
    yinz: &'a TestSession,
    id: TerminalId,
}

impl<'a> Program<'a> {
    fn new(yinz: &'a TestSession, id: u32) -> Self {
        let id = TerminalId::new(id);
        Self { yinz, id }
    }

    fn run(&self, command: &str) {
        let code = self.yinz.run_cli_action(CliAction::WriteChars {
            chars: format!("{command}\n"),
            pane_id: Some(self.id.to_string()),
        });
        assert_eq!(code, 0, "{command}");
    }

    /// The server looks at the foreground again only after output. This output draws nothing.
    fn run_foreground(&self, command: &str) {
        self.run(command);
        self.output("\\033[0m");
    }

    fn return_to_shell(&self) {
        self.run_foreground("exit");
    }

    fn output(&self, text: &str) {
        self.run(&format!("printf '{text}'"));
    }

    fn title(&self, title: &str) {
        self.output(&format!("\\033]2;{title}\\007"));
    }

    /// Move, and report it as shells with integration do.
    fn change_directory(&self, path: &std::path::Path) {
        let path = path.display();
        self.run(&format!(
            "cd '{path}' && printf '\\033]7;file://localhost%s\\007' '{path}'"
        ));
    }
}

fn mutate_store(yinz: &TestSession, op: &str, args: serde_json::Value) {
    let (code, output) = yinz.run_cli_action_reporting(CliAction::Pipe {
        focus_plugin: false,
        name: Some("store_mutate".into()),
        payload: Some(
            serde_json::json!({"op": op, "args": args, "structured_reply": true}).to_string(),
        ),
        args: None,
        plugin: None,
        plugin_configuration: None,
        configuration_json: None,
        force_launch_plugin: false,
        skip_plugin_cache: false,
        floating_plugin: None,
        in_place_plugin: None,
        plugin_cwd: None,
        plugin_title: None,
    });
    assert_eq!(code, 0, "{output}");
    let reply: serde_json::Value = serde_json::from_str(&output).expect("mutation reply");
    assert_eq!(reply["ok"], true, "{op}: {output}");
}

fn wait_for_tab(yinz: &TestSession, name: &str, absent: &[&str]) {
    yinz.wait_until(&format!("the tab shows {name}"), |screen| {
        screen
            .tab_bar_line()
            .is_some_and(|bar| bar.contains(name) && absent.iter().all(|old| !bar.contains(old)))
    });
}

/// Wait until the server has detected the program of a shell started by [`start`].
///
/// Detection needs output, and a CWD report discards output not yet inspected, so a shell that
/// reports a CWD first may stay undetected. Once detected, its program outranks the project name
/// and `Tab #1` in the title of a lone pane outside a checkout.
fn wait_for_shell_program(yinz: &TestSession, title: &str) {
    yinz.wait_until(&format!("the shell's program reaches {title}"), |screen| {
        screen.contains(title)
    });
}

#[test]
fn ordinary_checkout_panes_follow_program_osc_and_manual_titles() {
    let repository = write_git_repository("titles", "topic");
    let layout = format!(
        r#"layout {{
        pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
        pane command="{}" cwd="{}"
        pane
    }}"#,
        zsh().display(),
        repository.display()
    );
    // `vim FILE` runs the file.
    for file in ["main.rs", "other.rs"] {
        std::fs::write(repository.join(file), COMMAND_LOOP).unwrap();
    }
    let yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config(AGENT_PROJECT_CONFIG)
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    let shell = Program::new(&yinz, 0);
    yinz.wait_until("shell checkout and program reach its frame", |screen| {
        screen
            .lines()
            .iter()
            .skip(1)
            .any(|line| line.contains("titles:topic: zsh"))
    });
    shell.run_foreground("vim main.rs");
    yinz.wait_until(
        "foreground executable reaches the frame without arguments",
        |screen| {
            screen
                .lines()
                .iter()
                .skip(1)
                .any(|line| line.contains("titles:topic: vim") && !line.contains("main.rs"))
        },
    );
    shell.return_to_shell();
    yinz.wait_until("shell fallback returns to the frame", |screen| {
        screen
            .lines()
            .iter()
            .skip(1)
            .any(|line| line.contains("titles:topic: zsh"))
    });
    shell.title("editing main.rs");
    yinz.wait_until("OSC title reaches the frame", |screen| {
        screen
            .lines()
            .iter()
            .skip(1)
            .any(|line| line.contains("titles:topic: editing main.rs"))
    });
    assert_eq!(
        yinz.run_cli_action(CliAction::RenamePane {
            name: "manual".into(),
            pane_id: Some(shell.id.to_string()),
        }),
        0
    );
    yinz.wait_until("manual title reaches the frame", |screen| {
        screen
            .lines()
            .iter()
            .skip(1)
            .any(|line| line.contains("titles:topic: manual"))
    });
    assert_eq!(
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some("1".into()),
        }),
        0
    );
    wait_for_tab(&yinz, "titles:topic: manual", &[]);
    shell.run_foreground("vim other.rs");
    assert_eq!(
        yinz.run_cli_action(CliAction::RenamePane {
            name: String::new(),
            pane_id: Some(shell.id.to_string()),
        }),
        0
    );
    wait_for_tab(&yinz, "titles:topic: editing main.rs", &["manual"]);
    assert_eq!(
        yinz.run_cli_action(CliAction::RenameTab {
            name: "my tab".into(),
            tab_id: None
        }),
        0
    );
    shell.title("changed OSC");
    wait_for_tab(&yinz, "my tab", &["changed OSC"]);
}

#[test]
fn agent_names_follow_moves_to_existing_and_new_tabs() {
    use yinz_types::input::actions::{hook_report_actions, Action};

    let repository = write_git_repository("moves", "main")
        .canonicalize()
        .unwrap();
    let worktree = write_git_worktree(&repository, "topic", "topic");
    let other = write_git_repository("other", "main");
    let layout = format!(
        r#"layout {{
        default_tab_template {{
            pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
            children
        }}
        tab focus=true {{
            pane command="{zsh}" cwd="{root}"
            pane command="{zsh}" cwd="{root}" focus=true
        }}
        tab {{ pane command="{zsh}" cwd="{other}"; }}
    }}"#,
        zsh = zsh().display(),
        root = repository.display(),
        other = other.display(),
    );
    let yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config(AGENT_PROJECT_CONFIG)
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    let [source, agent, destination] = [0, 1, 2].map(|id| Program::new(&yinz, id));
    source.output("SOURCE");
    agent.run_foreground("codex");
    agent.output("MOVING_AGENT");
    destination.output("DESTINATION");
    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({"name": "moves", "root": repository}),
    );
    let pane_id = yinz_types::data::PaneId::Terminal(agent.id);
    let report = |prompt: &str| {
        // The agent's worktree differs from its shell CWD, as it does after a checkout change.
        let raw = serde_json::json!({
            "hook_event_name": "UserPromptSubmit", "session_id": "moving-agent",
            "cwd": worktree, "prompt": prompt,
        })
        .to_string();
        let hook = serde_json::from_str(&raw).unwrap();
        let (code, output) =
            yinz.run_actions_reporting(hook_report_actions("codex", pane_id, &hook, raw));
        assert_eq!(code, 0, "{output}");
    };
    report("Before move");
    wait_for_tab(&yinz, "moves:main + topic", &[]);
    yinz.wait_until(
        "the agent event names the pane from its worktree",
        |screen| screen.contains("moves:topic: Before move"),
    );

    let (code, output) = yinz.run_actions_reporting(vec![Action::BreakPaneRight]);
    assert_eq!(code, 0, "{output}");
    wait_for_tab(&yinz, "moves:topic + other:main", &["main + topic"]);
    yinz.wait_until("the existing tab contains both panes", |screen| {
        screen.contains("MOVING_AGENT") && screen.contains("DESTINATION")
    });
    report("After existing move");
    yinz.wait_until("later events still name the moved pane", |screen| {
        screen.contains("moves:topic: After existing move")
    });

    let (code, output) = yinz.run_actions_reporting(vec![Action::BreakPane]);
    assert_eq!(code, 0, "{output}");
    wait_for_tab(
        &yinz,
        "moves:topic: After existing move",
        &["moves:topic + other:main"],
    );
    report("After new move");
    wait_for_tab(
        &yinz,
        "moves:topic: After new move",
        &["After existing move"],
    );
    let screen = yinz.wait_until("the new tab retains the moved terminal", |screen| {
        screen.contains("MOVING_AGENT") && !screen.contains("DESTINATION")
    });
    let bar = screen.tab_bar_line().unwrap();
    assert!(
        bar.contains("moves:main") && bar.contains("other:main"),
        "{bar}"
    );
}

#[test]
fn a_tab_is_named_after_the_project_its_agent_is_in() {
    let repository = write_git_repository("tab-project", "trunk");
    // The tab bar has to be in the layout: `clear-defaults` above took it away
    // along with everything else, and it is the thing under test. agent floats below it
    // (`y=1`): an overlay at the top-left row would cover the very line the test reads.
    let layout = format!(
        r#"layout {{
    pane size=1 borderless=true {{
        plugin location="yinz:tab-bar"
    }}
    pane cwd="{}"
}}
"#,
        repository.display()
    );
    let yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config(AGENT_PROJECT_CONFIG)
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    Program::new(&yinz, 0).run_foreground("claude");

    // The whole chain: the daemon probes the pane's folder, the store makes a
    // project of it, agent labels the tab, and the server puts the label on the
    // bar in place of the "Tab #1" the tab was born with.
    let screen = yinz.wait_until("the tab is named after the project", |grid_snapshot| {
        grid_snapshot
            .tab_bar_line()
            .is_some_and(|tab_bar| tab_bar.contains("tab-project"))
    });
    let tab_bar = screen.tab_bar_line().map(str::to_owned).unwrap_or_default();
    assert!(
        !tab_bar.contains("Tab #1"),
        "the project replaced the default name rather than sitting beside it:\n{screen}"
    );
}

#[test]
fn a_lone_pane_title_takes_priority_over_its_project() {
    let folder = tempfile::tempdir().expect("shell folder");
    let layout = format!(
        r#"layout {{
    pane size=1 borderless=true {{
        plugin location="yinz:tab-bar"
    }}
    pane cwd="{}"
}}
"#,
        folder.path().display()
    );
    // This shell prints nothing. After any output the server would detect its program, and a lone
    // pane's program takes priority over its project too.
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(AGENT_PROJECT_CONFIG)
        .with_layout(LayoutInfo::Stringified(layout))
        .start_with_plugin_server("exec cat");
    let shell = Program::new(&yinz, 0);
    yinz.wait_until("the shell tab has its default name", |screen| {
        screen
            .tab_bar_line()
            .is_some_and(|bar| bar.contains("Tab #1"))
    });

    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({
            "name": "quiet-shell-project", "root": folder.path(),
        }),
    );
    // No focus change or further shell output: the background plugins must publish it.
    yinz.wait_until(
        "the quiet shell tab takes the newly known project",
        |screen| {
            screen
                .tab_bar_line()
                .is_some_and(|bar| bar.contains("quiet-shell-project"))
        },
    );
    assert_eq!(
        yinz.run_cli_action(CliAction::RenamePane {
            name: "quiet-command".into(),
            pane_id: Some(shell.id.to_string()),
        }),
        0
    );
    wait_for_tab(&yinz, "quiet-command", &["quiet-shell-project"]);
    assert_eq!(
        yinz.run_cli_action(CliAction::RenameTab {
            name: "my-explicit-name".into(),
            tab_id: None,
        }),
        0
    );
    wait_for_tab(&yinz, "my-explicit-name", &["quiet-command"]);
    mutate_store(
        &yinz,
        "project_forget",
        serde_json::json!({"name": "quiet-shell-project"}),
    );
    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({
            "name": "renamed-project", "root": folder.path(),
        }),
    );
    assert_eq!(
        yinz.run_cli_action(CliAction::UndoRenameTab { tab_id: None }),
        0
    );
    wait_for_tab(
        &yinz,
        "quiet-command",
        &["my-explicit-name", "renamed-project"],
    );
    assert_eq!(
        yinz.run_cli_action(CliAction::RenameTab {
            name: "another-name".into(),
            tab_id: None,
        }),
        0
    );
    wait_for_tab(&yinz, "another-name", &["quiet-command"]);
    assert_eq!(
        yinz.run_cli_action(CliAction::RenameTab {
            name: String::new(),
            tab_id: None,
        }),
        0
    );
    wait_for_tab(&yinz, "quiet-command", &["another-name"]);
    assert_eq!(
        yinz.run_cli_action(CliAction::RenamePane {
            name: String::new(),
            pane_id: Some(shell.id.to_string()),
        }),
        0
    );
    wait_for_tab(&yinz, "renamed-project", &["quiet-command"]);
    mutate_store(
        &yinz,
        "project_forget",
        serde_json::json!({"name": "renamed-project"}),
    );
    wait_for_tab(&yinz, "Tab #1", &["renamed-project"]);
}

#[test]
fn tab_projects_follow_cwd_changes_and_pane_closure_without_agent() {
    let a = write_git_repository("project-alpha", "main");
    let b = write_git_repository("project-beta", "main");
    let unknown = tempfile::tempdir().unwrap();
    let layout = format!(
        r#"layout {{
        pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
        pane cwd="{}"
        pane cwd="{}"
    }}"#,
        a.display(),
        unknown.path().display()
    );
    let yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config(AGENT_PROJECT_CONFIG)
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    let [first, second] = [0, 1].map(|id| Program::new(&yinz, id));
    wait_for_tab(&yinz, "project-alpha", &["project-beta"]);
    wait_for_shell_program(&yinz, "[1] sh");

    let worktree = a.join("topic-tree");
    let status = std::process::Command::new("git")
        .current_dir(&a)
        .args(["worktree", "add", "-b", "topic"])
        .arg(&worktree)
        .status()
        .expect("create worktree");
    assert!(status.success());
    second.change_directory(&worktree);
    wait_for_tab(&yinz, "project-alpha:main + topic", &[]);
    let status = std::process::Command::new("git")
        .current_dir(&worktree)
        .args(["checkout", "-b", "updated"])
        .status()
        .expect("change branch");
    assert!(status.success());
    // Refresh explicitly instead of waiting for the minute-long Git polling interval.
    assert_eq!(
        yinz.run_cli_action(CliAction::Pipe {
            focus_plugin: false,
            name: Some("agent_refresh".into()),
            payload: None,
            args: None,
            plugin: None,
            plugin_configuration: None,
            configuration_json: None,
            force_launch_plugin: false,
            skip_plugin_cache: false,
            floating_plugin: None,
            in_place_plugin: None,
            plugin_cwd: None,
            plugin_title: None,
        }),
        0
    );
    wait_for_tab(&yinz, "project-alpha:main + updated", &["topic"]);

    // Only the CWD notification, with no prompt output or focus change to trigger a redraw.
    second.change_directory(&b);
    wait_for_tab(&yinz, "project-alpha:main + project-beta:main", &[]);
    assert_eq!(
        yinz.run_cli_action(CliAction::ClosePane {
            pane_ref: None,
            pane_id: Some(first.id.to_string()),
        }),
        0
    );
    wait_for_tab(&yinz, "project-beta", &["project-alpha"]);
    second.change_directory(unknown.path());
    wait_for_tab(&yinz, "[1] sh", &["project-beta"]);
}

#[test]
fn hidden_panes_keep_naming_the_tab_and_follow_cwd_changes() {
    let a = write_git_repository("hidden-alpha", "main");
    let b = write_git_repository("editor-beta", "main");
    let unknown = tempfile::tempdir().unwrap();
    let layout = format!(
        r#"layout {{
        pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
        pane cwd="{}"
    }}"#,
        a.display()
    );
    let editor = test_env::init().join("home/editor");
    write_warm_script(&editor, COMMAND_LOOP);
    let yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                "{AGENT_PROJECT_CONFIG}\nscrollback_editor {editor:?}"
            ))
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    let shell = Program::new(&yinz, 0);
    shell.output("SCROLLBACK_SOURCE");
    yinz.wait_until("scrollback source is available", |screen| {
        screen.contains("SCROLLBACK_SOURCE")
    });
    wait_for_tab(&yinz, "hidden-alpha", &[]);
    wait_for_shell_program(&yinz, "[0] hidden-alpha:main: sh");
    assert_eq!(
        yinz.run_cli_action(CliAction::EditScrollback {
            pane_id: Some(shell.id.to_string()),
            ansi: false,
        }),
        0
    );
    let editor = Program::new(&yinz, 1);
    // The tab bar truncates long labels; the pane frame retains the full title.
    wait_for_tab(&yinz, "hidden-alpha:main: EDITING", &[]);
    yinz.wait_until(
        "the editor frame retains its project and full title",
        |screen| screen.contains("hidden-alpha:main: EDITING SCROLLBACK"),
    );
    assert_eq!(
        yinz.run_cli_action(CliAction::RenamePane {
            name: String::new(),
            pane_id: Some(editor.id.to_string()),
        }),
        0
    );
    wait_for_tab(&yinz, &format!("[{}] hidden-alpha", editor.id), &[]);
    editor.change_directory(&b);
    wait_for_tab(&yinz, "editor-beta:main", &["hidden-alpha"]);
    shell.change_directory(unknown.path());
    wait_for_tab(&yinz, "editor-beta", &["hidden-alpha"]);
    editor.run("exit");
    wait_for_tab(&yinz, "[0] sh", &["editor-beta", "hidden-alpha"]);
}

#[test]
fn registry_updates_palette_and_switching_project_preserves_focus() {
    let folder = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let updated = tempfile::tempdir().unwrap();
    let config = format!(
        r#"{AGENT_PROJECT_CONFIG}
        keybinds {{ shared {{ bind "Ctrl Alt p" {{ ToggleCommandPalette; }}; }}; }}
    "#
    );
    // Keep the focused pane outside these projects so discovery cannot change the selection.
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&config)
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf '$ '; exec cat");
    yinz.wait_until("shell ready", |screen| screen.contains("$"));
    yinz.send_stdin(b"\x1b[112;7u");
    yinz.wait_until("empty project context", |screen| {
        screen.contains("Project: None")
    });
    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({
            "name": "alpha", "root": folder.path(),
        }),
    );
    yinz.wait_until("registry reaches open palette", |screen| {
        screen.contains("Project: alpha")
    });
    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({
            "name": "beta", "root": other.path(),
        }),
    );
    yinz.send_stdin(b"Switch current project");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("projects without panes appear", |screen| {
        screen.contains("beta")
            && screen.contains("Current")
            && screen.contains(other.path().to_str().unwrap())
    });
    mutate_store(
        &yinz,
        "project_remember",
        serde_json::json!({"name": "beta", "root": updated.path()}),
    );
    yinz.wait_until("source edit refreshes open picker", |screen| {
        screen.contains("beta")
            && screen.contains(updated.path().to_str().unwrap())
            && !screen.contains(other.path().to_str().unwrap())
    });
    yinz.send_stdin(b"beta");
    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("selection clears the previous search", |screen| {
        screen.contains("Project: beta")
            && !screen.contains("Switch current project")
            && !screen.contains("> beta")
    });
    yinz.send_stdin(&keys::ESC);
    yinz.wait_until("palette closed", |screen| !screen.contains("Do · Project:"));
    yinz.send_stdin(b"still focused");
    yinz.wait_until("input reaches original pane", |screen| {
        screen.contains("$ still focused")
    });
    yinz.send_stdin(b"\x1b[112;7u");
    yinz.wait_until("selection survives palette lifetime", |screen| {
        screen.contains("Project: beta")
    });
    yinz.quit();
}

#[test]
fn non_git_provider_labels_discovers_and_filters_agents() {
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::agent::control::{AgentOutcome, AgentRequest};
    let directory = tempfile::tempdir().unwrap();
    let first_root = directory.path().join("first");
    let second_root = directory.path().join("second");
    std::fs::create_dir(&first_root).unwrap();
    std::fs::create_dir(&second_root).unwrap();
    let provider = directory.path().join("provider.scm");
    for root in [&first_root, &second_root] {
        let marker = root.join(".yinz-project");
        std::fs::create_dir(&marker).unwrap();
        std::fs::write(marker.join("identity"), "shared-work").unwrap();
        std::fs::write(marker.join("name"), "MarkerWork").unwrap();
    }
    // Resolve interpreter shims before the harness replaces HOME.
    let python = std::process::Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "resolve Python 3: {}",
        String::from_utf8_lossy(&python.stderr)
    );
    let python = String::from_utf8(python.stdout).unwrap();
    let source = include_str!("../../docs/examples/marker-project.scm")
        .replace("\"python3\"", &serde_json::json!(python.trim()).to_string());
    std::fs::write(&provider, source).unwrap();
    let config = AGENT_PROJECT_CONFIG.replace(
        "  \"project-store\"\n",
        &format!(
            "  \"project-store\"\n  \"file:{}\" {{ shared true; }}\n",
            provider.display()
        ),
    );
    let layout = format!(
        r#"layout {{
      tab {{
        pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
        pane cwd="{}"
      }}
      tab focus=true {{
        pane size=1 borderless=true {{ plugin location="yinz:tab-bar"; }}
        pane cwd="{}"
      }}
    }}"#,
        first_root.display(),
        second_root.display()
    );
    let mut yinz = start(
        TestRunner::new(TERMINAL_SIZE)
            .with_config_dir(directory.path().to_owned())
            .with_config(&config)
            .with_layout(LayoutInfo::Stringified(layout)),
    );
    let [first, second] = [0, 1].map(|id| Program::new(&yinz, id));
    first.output("MARKER_FIRST");
    second.output("MARKER_SECOND");
    yinz.wait_until("project provider permission prompt", |screen| {
        screen.contains("Plugin permissions")
    });
    yinz.send_stdin(b"\t\r");
    yinz.wait_until("both ordinary tabs receive the provider label", |screen| {
        screen.contains("MARKER_SECOND")
            && screen
                .tab_bar_line()
                .is_some_and(|bar| bar.matches("MarkerWork").count() == 2)
    });
    first.run_foreground("codex");
    second.run_foreground("codex");
    yinz.send_stdin(b"\x05a");
    yinz.wait_until(
        "both non-Git agents are discovered in the picker",
        |screen| {
            screen.contains("MarkerWork")
                && screen
                    .lines()
                    .iter()
                    .filter(|line| line.contains("codex"))
                    .count()
                    >= 2
        },
    );
    let socket = yinz_ipc::consts::ipc_connect(
        &yinz_integration_tests::test_env::paths()
            .socket_dir()
            .to_path_buf()
            .join(yinz.session_name()),
    )
    .unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(socket);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver
        .set_recv_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    sender
        .send_client_msg(ClientToServerMsg::AgentControl(AgentRequest::List {
            project: Some("MarkerWork".into()),
        }))
        .unwrap();
    let response = loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => break response,
            IpcRecv::Msg(_, _) => {},
            _ => panic!("missing agent list"),
        }
    };
    assert_eq!(response.outcome, AgentOutcome::Ok, "{response:?}");
    use yinz_types::data::PaneId;
    let mut agents = response
        .agents
        .iter()
        .map(|agent| agent.pane_id)
        .collect::<Vec<_>>();
    agents.sort();
    assert_eq!(
        agents,
        [PaneId::Terminal(first.id), PaneId::Terminal(second.id),],
        "{response:?}"
    );
    assert_ne!(response.agents[0].tab_id, response.agents[1].tab_id);
    yinz.quit();
}
