#![cfg(unix)]

//! Lifecycle coverage for the `file-finder` plugin.
//!
//! The plugin's own decisions are unit-tested in `yinz-builtins`. What cannot be tested there is the
//! part welded to the host: which events actually arrive, and whether the pane handoff and teardown
//! really happen.
//!
//! The finder is an SDK builtin, which runs only under the real plugin server, so these sessions
//! have real PTYs. No real `fzf` is involved: a stand-in on `PATH` reads the test's choice from its
//! terminal. Scripted viewers take the place of editors.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{keys, TestRunner, TestSession, PROMPT, TERMINAL_SIZE};
use yinz_types::{
    data::{LayoutInfo, PaneId, PaneListEntry},
    internal_ids::TerminalId,
};

const FINDER_TITLE: &str = "Find file";
const FINDER_READY: &str = "FZF READY";
const VIEWER_READY: &str = "VIEWER READY";
const SHELL: &str = "printf '$ '; exec cat";

/// Keep the session to just the shell pane: the default background plugins would otherwise do work
/// of their own while the test watches the panes.
const NO_BACKGROUND_PLUGINS: &str = "load_plugins clear-defaults=true {\n}\n";

/// Wait for state of the server process, which can change without any output to a client. Nothing
/// can signal this process, so this asks again until the deadline.
fn wait_for<T>(what: &str, mut observe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        if let Some(observed) = observe() {
            return observed;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// Put the stand-in for `fzf` on `PATH`. An empty line cancels it, `say:` makes it answer, and it
/// selects any other line. Its answer tells its input apart from what a terminal echoes.
fn install_fzf() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        yinz_test_support::write_warm_script(
            &yinz_integration_tests::test_env::init().join("provider-bin/fzf"),
            &format!(
                r#"exec 3<>/dev/tty
printf '{FINDER_READY}\r\n' >&3
while IFS= read -r line <&3; do
    case "$line" in
        say:*) printf 'FZF HEARD <%s>\r\n' "${{line#say:}}" >&3 ;;
        '') exit 130 ;;
        *) printf '%s\n' "$line"; exit 0 ;;
    esac
done
exit 2"#
            ),
        );
    });
}

/// A program that records how it was started and stays open until it reads an empty line.
struct Viewer {
    path: PathBuf,
    _root: Option<tempfile::TempDir>,
}

impl Viewer {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut viewer = Self::at(root.path().join("viewer"));
        viewer._root = Some(root);
        viewer
    }

    fn at(path: PathBuf) -> Self {
        yinz_test_support::write_warm_script(
            &path,
            &format!(
                r#"printf '%s\0' "$(pwd -P)" "$@" > "$0.new"
mv "$0.new" "$0.started"
printf '{VIEWER_READY}\r\n'
while IFS= read -r line; do
    case "$line" in
        say:*) printf 'VIEWER HEARD <%s>\r\n' "${{line#say:}}" ;;
        '') exit 0 ;;
    esac
done"#
            ),
        );
        Self { path, _root: None }
    }

    /// Wait until the viewer runs in a pane that replaced the finder, then return that pane, the
    /// viewer's directory and its arguments.
    fn started(&self, yinz: &TestSession, finder: &Finder) -> (TerminalId, PathBuf, Vec<String>) {
        let record = wait_for("the viewer to start", || {
            std::fs::read_to_string(format!("{}.started", self.path.display())).ok()
        });
        let mut arguments = record.strip_suffix('\0').unwrap().split('\0');
        let cwd = PathBuf::from(arguments.next().unwrap());
        let pane = wait_for("the viewer to replace the finder", || {
            let floating: Vec<_> = terminals(yinz)
                .into_iter()
                .filter(|pane| pane.pane_info.focus.is_floating)
                .map(|pane| terminal_id(&pane))
                .collect();
            match floating[..] {
                [pane] if pane != finder.id => Some(pane),
                _ => None,
            }
        });
        (pane, cwd, arguments.map(str::to_owned).collect())
    }
}

/// A session whose shell is at its prompt, that shell's pane, and the session's editor.
fn start() -> (TestSession, TerminalId, Viewer) {
    let editor = Viewer::new();
    let (yinz, shell) = start_with(
        &format!(
            "{NO_BACKGROUND_PLUGINS}scrollback_editor \"{}\"\n",
            editor.path.display()
        ),
        None,
    );
    yinz.wait_for_app_load();
    (yinz, shell, editor)
}

fn start_with(config: &str, layout: Option<String>) -> (TestSession, TerminalId) {
    install_fzf();
    let mut runner = TestRunner::new(TERMINAL_SIZE).with_config(config);
    if let Some(layout) = layout {
        runner = runner.with_layout(LayoutInfo::Stringified(layout));
    }
    let yinz = runner.start_with_plugin_server(SHELL);
    yinz.wait_until("the shell's prompt", |grid| grid.contains("$ "));
    let shell = match &terminals(&yinz)[..] {
        [shell] => terminal_id(shell),
        other => panic!("expected only the shell: {other:#?}"),
    };
    (yinz, shell)
}

fn panes(yinz: &TestSession) -> Vec<PaneListEntry> {
    list_panes(yinz, false)
}

/// Every pane. With `command`, each one also has the directory its process runs in.
fn list_panes(yinz: &TestSession, command: bool) -> Vec<PaneListEntry> {
    let (status, json) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    serde_json::from_str(&json).unwrap()
}

fn terminals(yinz: &TestSession) -> Vec<PaneListEntry> {
    let mut panes = panes(yinz);
    panes.retain(|pane| !pane.pane_info.is_plugin());
    panes
}

fn terminal_id(pane: &PaneListEntry) -> TerminalId {
    match pane.pane_info.id {
        PaneId::Terminal(id) => id,
        PaneId::Plugin(_) => panic!("expected a terminal: {pane:?}"),
    }
}

/// The finder plugins that run in the session. They declare no pane, so no pane lists them.
fn drivers(yinz: &TestSession) -> Vec<yinz_types::cli::PluginStatus> {
    let mut plugins = yinz_client::store_client::plugin_request(
        &yinz_client::session_target::SessionTarget::local(
            &yinz_integration_tests::test_env::paths(),
            &yinz.session_name().into(),
        ),
        yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::List,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
    .plugins;
    plugins.retain(|status| status.location.ends_with("file-finder"));
    plugins
}

/// Whether `list-panes` reports `pane` as focused. A tiled pane keeps its focus under a focused
/// floating one, so it is one answer per pane rather than one pane per answer.
fn is_focused(yinz: &TestSession, pane: TerminalId) -> bool {
    terminals(yinz)
        .iter()
        .any(|entry| terminal_id(entry) == pane && entry.pane_info.focus.is_focused)
}

/// Type a line into a pane, focused or not, in place of anything typed there before.
fn enter(yinz: &TestSession, pane: TerminalId, line: &str) {
    assert_eq!(
        yinz.run_cli_action(CliAction::WriteChars {
            chars: format!("\u{15}{line}\r"),
            pane_id: Some(PaneId::Terminal(pane).to_string()),
        }),
        0
    );
}

struct Finder {
    id: TerminalId,
    /// The file that the script writes the selection to.
    selection: PathBuf,
}

/// Open the finder and wait until it takes input.
fn open_finder(yinz: &TestSession) -> Finder {
    yinz.send_stdin(&keys::alt('e'));
    let pane = wait_for("a finder pane", || {
        terminals(yinz)
            .into_iter()
            .find(|pane| pane.pane_info.title.contains(FINDER_TITLE))
    });
    let command = pane.pane_info.process.terminal_command.as_deref().unwrap();
    for part in [
        "/bin/sh -c",
        "fzf --prompt",
        "git rev-parse --show-toplevel",
    ] {
        assert!(command.contains(part), "{part} is missing: {command}");
    }
    let selection = command
        .rsplit_once("esac > '")
        .and_then(|(_, tail)| tail.split_once('\''))
        .expect("the script should redirect into a quoted selection file")
        .0;
    yinz.wait_until("the finder is shown", |grid| {
        grid.contains(FINDER_TITLE) && grid.contains(FINDER_READY)
    });
    Finder {
        id: terminal_id(&pane),
        selection: selection.into(),
    }
}

/// Play the user: select a path in the finder.
fn choose(yinz: &TestSession, finder: &Finder, chosen: &str) {
    enter(yinz, finder.id, chosen);
}

fn cancel(yinz: &TestSession, finder: &Finder) {
    enter(yinz, finder.id, "");
}

/// Wait until the finder's plugin, its pane and its selection file are gone.
fn assert_retired(yinz: &TestSession, finder: &Finder) {
    wait_for("the finder to retire", || {
        (!finder.selection.exists()
            && drivers(yinz).is_empty()
            && terminals(yinz)
                .iter()
                .all(|pane| terminal_id(pane) != finder.id))
        .then_some(())
    });
}

#[test]
fn a_chosen_file_opens_in_the_finder_pane_and_closes_with_the_viewer() {
    let viewer = Viewer::new();
    let (mut yinz, shell) = start_with(
        &format!(
            "{NO_BACKGROUND_PLUGINS}plugins {{\n  file-finder location=\"yinz:file-finder\" {{\n    open_rs \"{}\"\n  }}\n}}\n",
            viewer.path.display()
        ),
        None,
    );
    yinz.wait_for_app_load();

    let finder = open_finder(&yinz);
    choose(&yinz, &finder, "/tmp/main.rs");

    // The viewer replaces the finder rather than opening alongside it.
    let (pane, _, arguments) = viewer.started(&yinz, &finder);
    assert_eq!(arguments, ["/tmp/main.rs"]);
    yinz.wait_until("the viewer is shown in place of the finder", |grid| {
        grid.contains(VIEWER_READY) && !grid.contains(FINDER_TITLE)
    });

    // Quitting the viewer takes the floating pane with it and leaves nothing behind.
    enter(&yinz, pane, "");
    yinz.wait_until("the overlay is gone once the viewer quits", |grid| {
        !grid.contains(VIEWER_READY) && grid.status_bar_appears()
    });
    assert_retired(&yinz, &finder);
    assert_eq!(
        terminals(&yinz).iter().map(terminal_id).collect::<Vec<_>>(),
        [shell]
    );
    yinz.quit();
}

#[test]
fn cancelling_the_finder_dismisses_the_overlay() {
    let (mut yinz, _shell, _editor) = start();
    let finder = open_finder(&yinz);

    // fzf exits non-zero on Esc and writes nothing.
    cancel(&yinz, &finder);

    yinz.wait_until("the overlay is dismissed", |grid| {
        !grid.contains(FINDER_TITLE) && grid.status_bar_appears()
    });
    assert_retired(&yinz, &finder);
    yinz.quit();
}

/// A cancelled finder retires its plugin, so the next press starts a fresh one. Nothing left over
/// from the first may close or remove what belongs to the second.
#[test]
fn a_finder_opened_after_a_cancelled_one_stays_usable() {
    let (mut yinz, shell, editor) = start();
    let first = open_finder(&yinz);
    cancel(&yinz, &first);
    yinz.wait_until("the first finder is dismissed", |grid| {
        !grid.contains(FINDER_TITLE) && !grid.contains(FINDER_READY)
    });

    let second = open_finder(&yinz);
    assert_ne!(second.id, first.id);
    assert_ne!(second.selection, first.selection);
    assert_retired_pane_only(&yinz, &first);
    yinz.send_stdin(b"/tmp/second.txt\r");
    let (pane, _, arguments) = editor.started(&yinz, &second);
    assert_eq!(arguments, ["/tmp/second.txt"]);
    enter(&yinz, pane, "");
    assert_retired(&yinz, &second);
    assert_eq!(
        terminals(&yinz).iter().map(terminal_id).collect::<Vec<_>>(),
        [shell]
    );
    yinz.quit();
}

/// The first finder is gone while another one is open.
fn assert_retired_pane_only(yinz: &TestSession, finder: &Finder) {
    assert!(!finder.selection.exists());
    assert!(terminals(yinz)
        .iter()
        .all(|pane| terminal_id(pane) != finder.id));
    assert_eq!(drivers(yinz).len(), 1);
}

/// The plugin has no pane that a second press could focus. The host hands the press to the running
/// plugin, which focuses its finder, so what the user types next still reaches the finder.
#[test]
fn pressing_the_keybinding_again_returns_focus_to_the_open_finder() {
    let (mut yinz, _shell, _editor) = start();
    let finder = open_finder(&yinz);

    yinz.send_stdin(&keys::alt('e'));
    yinz.send_stdin(b"say:again\r");
    yinz.wait_until("typing after a second press reaches the finder", |grid| {
        grid.contains("FZF HEARD <again>")
    });

    cancel(&yinz, &finder);
    assert_retired(&yinz, &finder);
    yinz.quit();
}

#[path = "unit/file_finder/host_paths.rs"]
mod host_paths;

#[path = "unit/file_finder/structured_openers.rs"]
mod structured_openers;

#[path = "unit/file_finder/pick.rs"]
mod pick;

#[path = "unit/file_finder/lifecycle.rs"]
mod lifecycle;
