#![forbid(unsafe_code)]
#![cfg(unix)]

//! The Configuration pane and its first-run setup in a real session.
//!
//! Its decisions, texts and layouts are unit-tested in `yinz-builtins`. These tests cover what
//! only the whole app has: the server's guard and its managed file, the bindings each client
//! really gets, the stored ownership, terminal input as bytes, and launches that fail.
//!
//! These tests run the SDK pane under the real plugin server with real shells.

use std::path::{Path, PathBuf};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    keys, test_env, GridSnapshot, LayoutInfo, Size, TestClient, TestRunner, TestSession,
};
use yinz_storage::plugin_data_store::{private_namespace, PluginDataStore};
use yinz_types::plugin_data::{DataValue, FetchRequest};

/// Half of it, which a floating pane gets, has room for the wide layouts.
const SIZE: Size = Size {
    cols: 200,
    rows: 60,
};
/// A common default. The editor then has 38 columns and 9 rows.
const SMALL: Size = Size { cols: 80, rows: 24 };
/// Says where it runs and echoes what it is sent.
const SHELL: &str = "printf 'SHELL IN <%s>\\r\\n' \"$(pwd -P)\"; exec cat";
/// The default background plugins would do work of their own while the test watches.
const NO_BACKGROUND_PLUGINS: &str = "load_plugins clear-defaults=true {\n}\n";
/// What the Default preset binds under a Ctrl primary leader.
const CTRL_PRIMARY: &str = r#"
keybinds {
    locked { bind "Ctrl g" { SwitchToMode "Normal"; }; }
    shared_except "locked" "select" {
        bind "Ctrl g" { SwitchToMode "Locked"; }
        bind "Ctrl q" { Quit; }
    }
    shared_except "pane" "locked" { bind "Ctrl p" { SwitchToMode "Pane"; }; }
    shared_except "resize" "locked" { bind "Ctrl n" { SwitchToMode "Resize"; }; }
    shared_except "scroll" "locked" { bind "Ctrl s" { SwitchToMode "Scroll"; }; }
    shared_except "session" "locked" { bind "Ctrl o" { SwitchToMode "Session"; }; }
    shared_except "tab" "locked" { bind "Ctrl t" { SwitchToMode "Tab"; }; }
    shared_except "move" "locked" { bind "Ctrl h" { SwitchToMode "Move"; }; }
    shared_except "agent" "locked" { bind "Ctrl e" { SwitchToMode "Agent"; }; }
    pane { bind "Ctrl p" { SwitchToMode "Normal"; }; }
    resize { bind "Ctrl n" { SwitchToMode "Normal"; }; }
    scroll { bind "Ctrl s" { SwitchToMode "Normal"; }; }
    search { bind "Ctrl s" { SwitchToMode "Normal"; }; }
    session { bind "Ctrl o" { SwitchToMode "Normal"; }; }
    tab { bind "Ctrl t" { SwitchToMode "Normal"; }; }
    move { bind "Ctrl h" { SwitchToMode "Normal"; }; }
    agent { bind "Ctrl e" { SwitchToMode "Normal"; }; }
}
"#;
const NO_SECONDARY: &str = include_str!(
    "../../src/unit/builtin_packaging/fixtures/keybind-presets/default-no-secondary.kdl"
);

const DOWN: &[u8] = b"\x1b[B";
const RIGHT: &[u8] = b"\x1b[C";
const F5: &[u8] = b"\x1b[15~";
const APPLIED: &str = "Configuration applied to current session.";
const SAVED: &str = "Applied and saved to config.d/yinz-managed.kdl.";
const EDITOR: &str = "Rebind leader keys";
const UNBOUND: &str = "<UNBOUND>";

/// The rows of the modifier lists.
const CTRL: usize = 0;
const ALT: usize = 1;
const SUPER: usize = 2;

/// An attached client, whether or not it started the session.
trait Screen {
    fn send(&self, bytes: &[u8]);
    fn wait(&self, what: &str, predicate: impl Fn(&GridSnapshot) -> bool) -> GridSnapshot;

    /// Tell the client that its terminal can send exact chords. It arrives before later keys.
    fn answer_kitty_keyboard_query(&self) {
        self.send(b"\x1b[?1u");
    }

    fn shows(&self, text: &str) -> GridSnapshot {
        self.wait(text, |grid| grid.contains(text))
    }

    /// Wait for a message that can take several lines.
    fn says(&self, text: &str) -> GridSnapshot {
        self.wait(text, |grid| {
            let words = grid.text.replace('│', " ");
            words
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains(text)
        })
    }

    fn open_editor(&self, keys: &[u8]) {
        self.send(keys);
        self.shows(EDITOR);
    }

    fn close_editor(&self) {
        self.send(&keys::ESC);
        self.wait("the editor to close", |grid| !grid.contains(EDITOR));
    }

    /// Wait until the editor shows these leaders. Neither of them then needs confirming.
    fn shows_leaders(&self, primary: &str, secondary: &str) {
        self.wait(&format!("leaders {primary} and {secondary}"), |grid| {
            leader(grid, "Primary: ").as_deref() == Some(primary)
                && leader(grid, "Secondary: ").as_deref() == Some(secondary)
                && !grid.contains("Needs confirming")
        });
    }

    /// Change the modifiers in these rows of one list.
    fn toggle(&self, secondary: bool, modifiers: &[usize]) {
        self.send(DOWN);
        if secondary {
            self.send(RIGHT);
        }
        for row in 0..4 {
            if modifiers.contains(&row) {
                self.send(&keys::SPACE);
            }
            self.send(DOWN);
        }
    }

    fn toggle_primary(&self, modifiers: &[usize]) {
        self.toggle(false, modifiers);
    }

    fn toggle_secondary(&self, modifiers: &[usize]) {
        self.toggle(true, modifiers);
    }

    fn dismiss(&self, message: &str) {
        self.send(b"x");
        self.wait("the message to go away", |grid| !grid.contains(message));
    }

    fn apply(&self) {
        self.send(&keys::ENTER);
        self.shows(APPLIED);
        self.dismiss(APPLIED);
    }

    fn save(&self) {
        self.send(&keys::ctrl('a'));
        self.shows(SAVED);
        self.dismiss(SAVED);
    }

    /// Apply a preset from the ordinary editor, then return to the leaders.
    fn apply_preset(&self, unlock_first: bool, save: bool) {
        self.send(&keys::TAB);
        self.shows("Override keybindings with one of the following presets:");
        self.send(DOWN);
        if unlock_first {
            self.send(DOWN);
        }
        if save {
            self.save();
        } else {
            self.apply();
        }
        self.send(&keys::TAB);
        self.shows(EDITOR);
    }

    /// Only Locked mode hides the keys of the other modes.
    fn is_locked(&self) {
        self.wait("Locked mode", |grid| {
            grid.contains("LOCK") && !grid.contains("PANE")
        });
    }

    fn is_unlocked(&self) {
        self.wait("the modes", |grid| grid.contains("PANE"));
    }

    /// Enter Pane mode with `key`, and leave it again.
    fn opens_pane_mode_with(&self, key: &[u8]) {
        self.send(key);
        self.wait("Pane mode", |grid| last_line(grid).contains("Fullscreen"));
        self.send(&keys::ESC);
        self.wait("Normal mode", |grid| {
            !last_line(grid).contains("Fullscreen") && grid.contains("PANE")
        });
    }
}

impl Screen for TestSession {
    fn send(&self, bytes: &[u8]) {
        self.send_stdin(bytes);
    }

    fn wait(&self, what: &str, predicate: impl Fn(&GridSnapshot) -> bool) -> GridSnapshot {
        self.wait_until(what, predicate)
    }
}

impl Screen for TestClient {
    fn send(&self, bytes: &[u8]) {
        self.send_stdin(bytes);
    }

    fn wait(&self, what: &str, predicate: impl Fn(&GridSnapshot) -> bool) -> GridSnapshot {
        self.wait_until(what, predicate)
    }
}

/// Keybindings that give a way into the editor and out of Locked mode without a leader.
fn spare_keys(more: &str) -> String {
    format!(
        r#"keybinds {{
    locked {{ bind "F4" {{ SwitchToMode "Normal"; }}; }}
    shared {{ bind "F5" {{ LaunchOrFocusPlugin "configuration" {{ floating true; move_to_focused_tab true; }}; }}; }}
    {more}
}}
"#
    )
}

fn last_line(grid: &GridSnapshot) -> String {
    grid.lines().pop().unwrap_or_default()
}

/// The value after a label of the editor.
fn leader(grid: &GridSnapshot, label: &str) -> Option<String> {
    let (_, rest) = grid.text.split_once(label)?;
    let value = rest.split("  ").next()?;
    Some(value.trim_end_matches(['│', '\n']).trim().to_owned())
}

/// A configuration folder that outlives each session using it.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn runner(&self, config: &str) -> TestRunner {
        self.runner_at(SIZE, config)
    }

    fn runner_at(&self, size: Size, config: &str) -> TestRunner {
        TestRunner::new(size)
            .with_config(&format!("{NO_BACKGROUND_PLUGINS}{config}"))
            .with_config_dir(self.0.path().to_owned())
    }

    fn start(&self, config: &str) -> TestSession {
        self.start_at(SIZE, config)
    }

    fn start_at(&self, size: Size, config: &str) -> TestSession {
        let yinz = self.runner_at(size, config).start_with_plugin_server(SHELL);
        yinz.shows("SHELL IN <");
        yinz
    }

    /// Start a session that opens the first-run setup, with a shell the test can break.
    fn start_setup(&self, shell: &Shell) -> TestSession {
        let yinz = self
            .runner("")
            .with_layout(LayoutInfo::Stringified(
                r#"layout {
                    pane
                    pane size=1 borderless=true { plugin location="yinz:status-bar"; }
                    floating_panes { pane { plugin location="yinz:configuration" { is_setup_wizard "true"; }; }; }
                }"#
                .into(),
            ))
            .start_with_plugin_server_and_shell(&shell.0);
        yinz.shows("Step 1/3");
        yinz.shows("1. Default");
        yinz
    }

    fn drop_ins(&self) -> PathBuf {
        self.0.path().join("config.d")
    }

    /// The managed file, or nothing if there is none.
    fn managed(&self) -> String {
        std::fs::read_to_string(self.drop_ins().join("yinz-managed.kdl")).unwrap_or_default()
    }
}

/// A folder where the lock file of the managed file belongs, so that no save works until this is
/// dropped. Unlike a read-only folder, it does no harm if a killed test leaves it behind.
struct SavesFail(PathBuf);

impl SavesFail {
    fn new(drop_ins: &Path) -> Self {
        let lock = drop_ins.join(".yinz-managed.kdl.lock");
        // An earlier save leaves its lock file. Nobody holds it between saves.
        let _ = std::fs::remove_file(&lock);
        std::fs::create_dir(&lock).unwrap();
        Self(lock)
    }
}

impl Drop for SavesFail {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct Shell(PathBuf);

impl Shell {
    fn new() -> Self {
        let shell = Self(test_env::init().join("setup-shell"));
        shell.install();
        shell
    }

    fn install(&self) {
        yinz_test_support::write_warm_script(&self.0, SHELL);
    }

    fn remove(&self) {
        std::fs::remove_file(&self.0).unwrap();
    }
}

fn rows(namespace: &str, entity: &str, columns: &[&str]) -> Vec<Vec<DataValue>> {
    let store = PluginDataStore::new(&test_env::init().join("data"));
    let request = FetchRequest::entity(entity).select(columns.iter().copied());
    let mut rows = match store.fetch(namespace, &request) {
        Ok(rows) => rows.rows,
        Err(error) if error.to_string().contains("entity") => vec![],
        Err(error) => panic!("{error}"),
    };
    rows.sort_by_key(|row| format!("{row:?}"));
    rows
}

/// What the pane remembers: which kind of row, for which client, and the record.
fn ownership() -> Vec<Vec<DataValue>> {
    rows(
        &private_namespace("yinz:configuration"),
        "configuration_ownership",
        &["kind", "client_id", "record"],
    )
}

fn ownership_of(kind: &str) -> Vec<Vec<DataValue>> {
    let mut rows = ownership();
    rows.retain(|row| row[0] == DataValue::from(kind));
    rows
}

/// The registered projects as name and root.
fn projects() -> Vec<Vec<DataValue>> {
    rows(agent_proto::store::SHARED, "project", &["name", "root"])
}

fn registered(name: &str, root: &Path) -> Vec<DataValue> {
    vec![name.into(), root.to_str().unwrap().into()]
}

fn write_to_managed_file(yinz: &TestSession, kdl: &str) {
    let (status, output) = yinz.run_cli_action_reporting(CliAction::Reconfigure {
        kdl: Some(kdl.into()),
        file: None,
        write: true,
    });
    assert_eq!(status, 0, "{output}");
}

fn replace_line(yinz: &impl Screen, text: &str) {
    yinz.send(&keys::ENTER);
    yinz.send(&keys::ctrl('u'));
    yinz.send(text.as_bytes());
}

/// Take the setup to its last step with an existing folder.
fn register_folder(yinz: &TestSession, folder: &Path) {
    yinz.send(&keys::ENTER);
    yinz.shows("Choose your first project");
    replace_line(yinz, folder.to_str().unwrap());
    yinz.shows(folder.to_str().unwrap());
    for key in [&keys::TAB[..], &keys::TAB, &keys::ENTER] {
        yinz.send(key);
    }
    yinz.shows("Start working");
}

const OPEN_TERMINAL: &[&[u8]] = &[b"\t", b"\t", b"\r"];

fn assert_setup_failed_to_launch(yinz: &TestSession, folder: &Path) {
    let grid = yinz.shows("Could not open a terminal");
    for text in [
        "Start working",
        "Launch agent",
        "Open terminal",
        "Finish without launching",
    ] {
        assert!(grid.contains(text), "{text}\n{grid}");
    }
    assert!(!grid.contains("Check existing panes"), "{grid}");
    assert_eq!(projects(), [registered("project", folder)]);
}

fn assert_terminal_replaced_setup(yinz: &TestSession, folder: &Path) {
    let prompt = format!("SHELL IN <{}>", folder.display());
    yinz.wait("a terminal in the project", |grid| {
        grid.contains(&prompt) && !grid.contains("First Run Setup Wizard")
    });
    yinz.send(b"typed into the project\r");
    yinz.shows("typed into the project");
}

fn project_folder() -> PathBuf {
    let folder = test_env::init().canonicalize().unwrap().join("cwd/project");
    std::fs::create_dir(&folder).unwrap();
    folder
}

#[test]
fn skipping_project_setup_keeps_the_saved_preset_and_registers_nothing() {
    let home = Home::new();
    let mut yinz = home.start_setup(&Shell::new());
    yinz.send(&keys::ENTER);
    yinz.shows("Choose your first project");
    yinz.send(&keys::ESC);
    yinz.wait("setup to close", |grid| {
        !grid.contains("First Run Setup Wizard")
    });
    assert!(home.managed().contains("keybinds clear-defaults=true"));
    assert_eq!(projects(), Vec::<Vec<DataValue>>::new());
    yinz.opens_pane_mode_with(&keys::ctrl('p'));
    yinz.quit();
}

#[test]
fn setup_creates_a_git_project_and_opens_a_terminal_in_it() {
    let home = Home::new();
    let mut yinz = home.start_setup(&Shell::new());
    let parent = project_folder();
    yinz.send(&keys::ENTER);
    yinz.shows("Choose your first project");
    for key in [&keys::SHIFT_TAB[..], &keys::ENTER, DOWN, &keys::ENTER] {
        yinz.send(key);
    }
    yinz.shows("Parent directory");
    replace_line(&yinz, parent.to_str().unwrap());
    yinz.send(&keys::TAB);
    yinz.send(b"created");
    for key in [&keys::TAB[..], &keys::TAB, &keys::ENTER] {
        yinz.send(key);
    }
    yinz.shows("Start working");
    let root = parent.join("created");
    assert!(root.join(".git").is_dir());
    assert_eq!(projects(), [registered("created", &root)]);
    OPEN_TERMINAL.iter().for_each(|key| yinz.send(key));
    assert_terminal_replaced_setup(&yinz, &root);
    yinz.quit();
}

#[test]
fn a_shell_that_cannot_start_keeps_setup_open_for_another_try() {
    let home = Home::new();
    let shell = Shell::new();
    let mut yinz = home.start_setup(&shell);
    yinz.wait("the first shell", |grid| grid.contains("SHELL IN <"));
    let folder = project_folder();
    register_folder(&yinz, &folder);
    shell.remove();
    OPEN_TERMINAL.iter().for_each(|key| yinz.send(key));
    assert_setup_failed_to_launch(&yinz, &folder);
    shell.install();
    yinz.send(&keys::ENTER);
    assert_terminal_replaced_setup(&yinz, &folder);
    yinz.quit();
}

#[test]
fn a_project_folder_that_disappears_keeps_setup_open_for_another_try() {
    let home = Home::new();
    let mut yinz = home.start_setup(&Shell::new());
    let folder = project_folder();
    register_folder(&yinz, &folder);
    std::fs::remove_dir(&folder).unwrap();
    OPEN_TERMINAL.iter().for_each(|key| yinz.send(key));
    assert_setup_failed_to_launch(&yinz, &folder);
    std::fs::create_dir(&folder).unwrap();
    yinz.send(&keys::ENTER);
    assert_terminal_replaced_setup(&yinz, &folder);
    yinz.quit();
}

#[test]
fn a_saved_preset_is_live_and_recognized_in_the_next_session() {
    let home = Home::new();
    let mut first = home.start_setup(&Shell::new());
    first.send(DOWN);
    first.send(&keys::ENTER);
    first.shows("Choose your first project");
    first.send(&keys::ESC);
    first.is_locked();
    first.quit();

    let mut second = home.start("");
    second.is_locked();
    second.send(&keys::ctrl('g'));
    second.is_unlocked();
    second.open_editor(b"oc");
    second.wait("the saved toggle", |grid| {
        leader(grid, "Unlock Toggle: ").as_deref() == Some("Ctrl g")
            && leader(grid, "Secondary Modifier: ").as_deref() == Some("Alt")
    });
    second.close_editor();
    second.quit();
}

#[test]
fn reset_discards_the_draft_and_changes_nothing() {
    let home = Home::new();
    let mut yinz = home.start("");
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_primary(&[CTRL, SUPER]);
    yinz.shows_leaders("Super", "Alt");
    yinz.send(&keys::ctrl('c'));
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.close_editor();
    yinz.opens_pane_mode_with(&keys::ctrl('p'));
    assert_eq!(home.managed(), "");
    assert!(ownership().is_empty());
    yinz.quit();
}

#[test]
fn a_failed_save_says_so_and_keeps_the_earlier_saved_leader() {
    let home = Home::new();
    let mut yinz = home.start("");
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_secondary(&[ALT, SUPER]);
    yinz.shows_leaders("Ctrl", "Super");
    yinz.save();
    let (managed, saved) = (home.managed(), ownership_of("saved"));
    assert_eq!(saved.len(), 1);

    let saves_fail = SavesFail::new(&home.drop_ins());
    yinz.toggle_secondary(&[ALT, SUPER]);
    yinz.send(&keys::ctrl('a'));
    let grid = yinz.says("Applied to this session, but not saved.");
    assert!(
        grid.contains("Failed to write configuration file"),
        "{grid}"
    );
    assert!(!grid.contains("Applied and saved"), "{grid}");
    drop(saves_fail);
    assert_eq!(home.managed(), managed);
    assert_eq!(ownership_of("saved"), saved);

    // The failed save still changed this session.
    yinz.dismiss("Failed to write configuration file");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.close_editor();
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.close_editor();
    yinz.quit();

    let mut next = home.start("");
    next.open_editor(b"\x0fc");
    next.shows_leaders("Ctrl", "Super");
    next.close_editor();
    next.quit();
}

#[test]
fn a_failed_save_says_that_the_change_is_live_in_an_80x24_terminal() {
    let home = Home::new();
    std::fs::create_dir_all(home.drop_ins()).unwrap();
    let mut yinz = home.start_at(SMALL, &spare_keys(""));
    yinz.open_editor(F5);
    // The narrow layout has no labels in front of the leaders.
    yinz.wait("the leaders", |grid| grid.contains("> Alt"));
    yinz.toggle_secondary(&[ALT, SUPER]);
    let saves_fail = SavesFail::new(&home.drop_ins());
    yinz.send(&keys::ctrl('a'));
    yinz.says("Applied to this session, but not saved. Failed to write configuration file");
    drop(saves_fail);
    assert_eq!(home.managed(), "");
    yinz.quit();
}

#[test]
fn a_long_leader_question_keeps_its_heading_in_an_80x24_terminal() {
    let home = Home::new();
    let mut yinz = home.start_at(
        SMALL,
        &spare_keys(r#"shared { unbind "Ctrl q" "Ctrl o" "Ctrl s" "Ctrl e" "Ctrl t"; }"#),
    );
    yinz.open_editor(F5);
    yinz.shows("Needs confirming");
    yinz.send(DOWN);
    yinz.send(&keys::SPACE);
    yinz.wait("the beginning of the question", |grid| {
        grid.contains("Confirm primary leader: 1 of 1 ↓ more")
            && grid.contains("1. Ctrl g")
            && grid.contains("scroll/choose")
    });
    for _ in 0..5 {
        yinz.send(DOWN);
    }
    yinz.shows("Confirm primary leader: 1 of 1 ↑ more");
    yinz.send(&keys::ENTER);
    yinz.wait("the answer", |grid| {
        grid.contains(EDITOR) && !grid.contains("Needs confirming")
    });
    yinz.quit();
}

#[test]
fn moved_and_cleared_leaders_reopen_without_the_shortcut_they_left_alone() {
    let home = Home::new();
    let mut yinz = home.start(&spare_keys(
        r#"normal { bind "Ctrl y" { SwitchToMode "Pane"; }; }"#,
    ));
    yinz.answer_kitty_keyboard_query();
    yinz.open_editor(F5);
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_primary(&[CTRL, SUPER]);
    yinz.shows_leaders("Super", "Alt");
    yinz.apply();
    yinz.close_editor();
    yinz.opens_pane_mode_with(b"\x1b[112;9u");
    yinz.opens_pane_mode_with(b"\x19");

    yinz.open_editor(b"\x1b[111;9uc");
    yinz.shows_leaders("Super", "Alt");
    yinz.toggle_primary(&[SUPER]);
    yinz.shows_leaders(UNBOUND, "Alt");
    yinz.apply();
    yinz.close_editor();
    yinz.opens_pane_mode_with(b"\x19");

    yinz.open_editor(F5);
    yinz.shows_leaders(UNBOUND, "Alt");
    yinz.close_editor();
    yinz.quit();
}

#[test]
fn a_cleared_leader_that_returns_to_the_managed_file_is_found_again() {
    let home = Home::new();
    let mut first = home.start(&spare_keys(""));
    first.open_editor(F5);
    first.shows_leaders("Ctrl", "Alt");
    first.toggle_primary(&[CTRL]);
    first.shows_leaders(UNBOUND, "Alt");
    first.save();
    first.close_editor();
    write_to_managed_file(&first, CTRL_PRIMARY);
    first.quit();

    let mut second = home.start(&spare_keys(""));
    second.open_editor(F5);
    second.shows_leaders("Ctrl", "Alt");
    second.close_editor();
    second.opens_pane_mode_with(&keys::ctrl('p'));
    second.quit();
}

#[test]
fn a_moved_leader_whose_old_shortcuts_return_must_be_confirmed() {
    let home = Home::new();
    let mut first = home.start(&spare_keys(""));
    first.open_editor(F5);
    first.shows_leaders("Ctrl", "Alt");
    first.toggle_primary(&[CTRL, SUPER]);
    first.save();
    first.close_editor();
    write_to_managed_file(&first, CTRL_PRIMARY);
    first.quit();

    let mut second = home.start(&spare_keys(""));
    second.open_editor(F5);
    assert_two_leaders(&second, &home, ["Ctrl g", "Super g"]);
    second.quit();
}

/// Both leaders are offered, and nothing can change before one is confirmed.
fn assert_two_leaders(client: &impl Screen, home: &Home, leaders: [&str; 2]) {
    let before = (home.managed(), ownership());
    client.wait("two leaders", |grid| {
        leader(grid, "Primary: ").as_deref() == Some("2 found") && grid.contains("Needs confirming")
    });
    client.send(DOWN);
    client.send(&keys::SPACE);
    client.wait("the question", |grid| {
        grid.contains("Confirm the primary leader")
            && leaders.iter().all(|leader| grid.contains(leader))
    });
    client.send(&keys::ESC);
    client.shows("Needs confirming");
    assert_eq!((home.managed(), ownership()), before);
    client.close_editor();
}

/// A session on the generated Default preset, with the editor open.
fn start_on_default_preset(home: &Home, save: bool) -> TestSession {
    let yinz = home.start("");
    yinz.open_editor(b"\x0fc");
    yinz.apply_preset(false, save);
    yinz.shows_leaders("Ctrl", "Alt");
    yinz
}

#[test]
fn an_applied_preset_reopens_moves_and_clears() {
    let home = Home::new();
    let mut yinz = start_on_default_preset(&home, false);
    yinz.answer_kitty_keyboard_query();
    yinz.close_editor();
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");

    yinz.toggle_primary(&[CTRL, SUPER]);
    yinz.shows_leaders("Super", "Alt");
    yinz.apply();
    yinz.close_editor();
    yinz.opens_pane_mode_with(b"\x1b[112;9u");

    yinz.open_editor(b"\x1b[111;9uc");
    yinz.shows_leaders("Super", "Alt");
    yinz.toggle_secondary(&[ALT]);
    yinz.shows_leaders("Super", UNBOUND);
    yinz.apply();
    yinz.close_editor();

    yinz.open_editor(b"\x1b[111;9uc");
    yinz.shows_leaders("Super", UNBOUND);
    yinz.toggle_primary(&[SUPER]);
    yinz.apply();
    yinz.shows_leaders(UNBOUND, UNBOUND);
    yinz.close_editor();
    assert_eq!(home.managed(), "");
    yinz.quit();
}

#[test]
fn a_preset_without_a_secondary_leader_can_be_given_one() {
    let home = Home::new();
    let mut yinz = home.start(NO_SECONDARY);
    for _ in 0..2 {
        yinz.open_editor(b"\x0fc");
        yinz.shows_leaders("Ctrl", UNBOUND);
        yinz.close_editor();
    }
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", UNBOUND);
    yinz.toggle_secondary(&[ALT]);
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.apply();
    yinz.close_editor();
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.close_editor();
    yinz.send(&keys::alt('n'));
    yinz.wait("a pane from the new leader", |grid| {
        grid.text.matches("SHELL IN <").count() == 2
    });
    yinz.quit();
}

#[test]
fn clients_reopen_with_their_own_unsaved_leaders() {
    let home = Home::new();
    let mut yinz = home.start(&spare_keys(""));
    let peer = yinz.attach_client(SIZE);
    peer.is_unlocked();

    yinz.open_editor(F5);
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_secondary(&[ALT, SUPER]);
    yinz.shows_leaders("Ctrl", "Super");
    yinz.apply();
    yinz.close_editor();

    peer.open_editor(F5);
    peer.shows_leaders("Ctrl", "Alt");
    peer.toggle_primary(&[CTRL, SUPER]);
    peer.shows_leaders("Super", "Alt");
    peer.apply();
    peer.close_editor();

    assert_eq!(ownership_of("client").len(), 2);
    assert_eq!(ownership().len(), 2);
    yinz.open_editor(F5);
    yinz.shows_leaders("Ctrl", "Super");
    yinz.close_editor();
    peer.open_editor(F5);
    peer.shows_leaders("Super", "Alt");
    peer.close_editor();
    assert_eq!(home.managed(), "");
    peer.quit();
    yinz.quit();
}

#[test]
fn an_unsaved_leader_beside_one_a_peer_saved_must_be_confirmed() {
    let home = Home::new();
    // The stock keymap has another Ctrl Alt p.
    let mut yinz = start_on_default_preset(&home, true);
    yinz.close_editor();
    yinz.answer_kitty_keyboard_query();
    let peer = yinz.attach_client(SIZE);
    peer.is_unlocked();

    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_primary(&[CTRL, SUPER]);
    yinz.shows_leaders("Super", "Alt");
    yinz.apply();
    yinz.close_editor();

    peer.open_editor(b"\x0fc");
    peer.shows_leaders("Ctrl", "Alt");
    peer.toggle_primary(&[ALT]);
    peer.shows_leaders("Ctrl-Alt", "Alt");
    peer.save();
    peer.close_editor();

    yinz.open_editor(b"\x1b[111;9uc");
    assert_two_leaders(&yinz, &home, ["Ctrl Alt g", "Super g"]);
    peer.quit();
    yinz.quit();
}

/// A stock keymap whose Ctrl+q the user changed. The editor asks before it manages the rest,
/// and never touches Ctrl+q.
fn assert_changed_quit_key_survives(change: &str, ctrl_q_is_the_users: impl Fn(&TestSession)) {
    let home = Home::new();
    let mut yinz = home.start(&spare_keys(change));
    yinz.answer_kitty_keyboard_query();
    let question = |yinz: &TestSession| {
        yinz.shows("Needs confirming");
        yinz.send(DOWN);
        yinz.send(&keys::SPACE);
        let grid = yinz.shows("Confirm the primary leader");
        assert!(grid.contains("Ctrl q"), "{grid}");
    };
    yinz.open_editor(F5);
    question(&yinz);
    yinz.send(&keys::ESC);
    yinz.shows("Needs confirming");
    yinz.close_editor();
    assert_eq!(home.managed(), "");
    assert!(ownership().is_empty());
    yinz.opens_pane_mode_with(&keys::ctrl('p'));
    ctrl_q_is_the_users(&yinz);

    yinz.open_editor(F5);
    question(&yinz);
    yinz.send(&keys::ENTER);
    yinz.shows_leaders("Ctrl", "Alt");
    // Reset also puts the selection back where `toggle_primary` starts.
    yinz.send(&keys::ctrl('c'));
    yinz.toggle_primary(&[CTRL, SUPER]);
    yinz.shows_leaders("Super", "Alt");
    yinz.apply();
    yinz.close_editor();
    yinz.opens_pane_mode_with(b"\x1b[112;9u");
    ctrl_q_is_the_users(&yinz);
    // Super+q must not have become Quit.
    yinz.send(b"\x1b[113;9u");

    yinz.open_editor(F5);
    yinz.shows_leaders("Super", "Alt");
    yinz.toggle_primary(&[SUPER]);
    yinz.shows_leaders(UNBOUND, "Alt");
    yinz.apply();
    yinz.close_editor();
    ctrl_q_is_the_users(&yinz);
    yinz.quit();
}

#[test]
fn an_unbound_quit_key_stays_unbound() {
    assert_changed_quit_key_survives(
        r#"shared_except "locked" "select" { unbind "Ctrl q"; }"#,
        // The session must still be there to echo the next line.
        |yinz| {
            yinz.send(b"\x11\x15");
            let line = format!("still here {}", ownership().len());
            yinz.send(line.as_bytes());
            yinz.shows(&line);
            yinz.send(&keys::ctrl('u'));
            yinz.wait("the line to go away", |grid| !grid.contains(&line));
        },
    );
}

#[test]
fn a_reassigned_quit_key_keeps_its_action() {
    assert_changed_quit_key_survives(
        r#"shared_except "locked" "select" { bind "Ctrl q" { SwitchToMode "RenamePane"; }; }"#,
        |yinz| {
            yinz.send(b"\x11");
            yinz.shows("Enter name...");
            yinz.send(&keys::ctrl('c'));
            yinz.wait("the pane's own name", |grid| {
                !grid.contains("Enter name...")
            });
        },
    );
}

/// Without another way into Locked mode, no exit is needed once the leader is cleared.
const F6_LOCKS: &str = r#"normal { bind "F6" { SwitchToMode "Locked"; }; }"#;
const F6: &[u8] = b"\x1b[17~";

fn another_exit(key: &str) -> String {
    format!(r#"locked {{ bind "{key}" {{ SwitchToMode "Normal"; }}; }}"#)
}

/// `exit` leaves Locked mode after the primary leader is gone. The bar then has no names of
/// modes, so this uses the secondary leader, which works only outside Locked mode.
fn assert_leaves_locked_mode_with(client: &impl Screen, exit: &[u8]) {
    let shells = |grid: &GridSnapshot| grid.text.matches("SHELL IN <").count();
    let before = shells(&client.shows("SHELL IN <"));
    client.send(F6);
    client.send(&keys::alt('n'));
    // The shell echoes what Locked mode passes on.
    client.send(b"locked\r");
    let grid = client.shows("locked");
    assert_eq!(shells(&grid), before, "{grid}");
    client.send(exit);
    client.send(&keys::alt('n'));
    client.wait("a pane from the secondary leader", |grid| {
        shells(grid) == before + 1
    });
}

#[test]
fn shared_save_cannot_remove_the_legacy_peers_unlock_key() {
    let home = Home::new();
    let mut legacy = home.start(&format!(
        "keybinds {{\n{}\n{}\n}}",
        another_exit("Ctrl m"),
        F6_LOCKS
    ));
    let kitty = legacy.attach_client(SIZE);
    kitty.is_unlocked();
    kitty.answer_kitty_keyboard_query();

    kitty.open_editor(b"\x0fc");
    kitty.shows_leaders("Ctrl", "Alt");
    kitty.toggle_primary(&[CTRL]);
    kitty.send(&keys::ctrl('a'));
    kitty.says("Nothing changed: another client would have no key to leave Locked mode");
    kitty.dismiss("Nothing changed");
    kitty.close_editor();
    assert_eq!(home.managed(), "");
    kitty.opens_pane_mode_with(&keys::ctrl('p'));
    assert_leaves_locked_mode_with(&legacy, &keys::ctrl('g'));
    kitty.quit();
    legacy.quit();
}

#[test]
fn only_a_keyboard_with_exact_chords_may_rely_on_ctrl_m() {
    let home = Home::new();
    let mut legacy = home.start(&format!(
        "keybinds {{\n{}\n{}\n}}",
        another_exit("Ctrl m"),
        F6_LOCKS
    ));
    let kitty = legacy.attach_client(SIZE);
    kitty.is_unlocked();
    kitty.answer_kitty_keyboard_query();

    legacy.open_editor(b"\x0fc");
    legacy.shows_leaders("Ctrl", "Alt");
    legacy.toggle_primary(&[CTRL]);
    legacy.send(&keys::ENTER);
    legacy.says("No key that your keyboard can send would leave Locked mode without Ctrl g.");
    legacy.dismiss("Nothing changed.");
    legacy.close_editor();
    legacy.opens_pane_mode_with(&keys::ctrl('p'));

    kitty.open_editor(b"\x0fc");
    kitty.shows_leaders("Ctrl", "Alt");
    kitty.toggle_primary(&[CTRL]);
    kitty.apply();
    kitty.close_editor();
    assert_leaves_locked_mode_with(&kitty, b"\x1b[109;5u");
    kitty.quit();
    legacy.quit();
}

#[test]
fn a_legacy_keyboard_may_rely_on_ctrl_j() {
    let home = Home::new();
    let mut yinz = home.start(&format!(
        "keybinds {{\n{}\n{}\n}}",
        another_exit("Ctrl j"),
        F6_LOCKS
    ));
    yinz.open_editor(b"\x0fc");
    yinz.shows_leaders("Ctrl", "Alt");
    yinz.toggle_primary(&[CTRL]);
    yinz.shows_leaders(UNBOUND, "Alt");
    yinz.apply();
    yinz.close_editor();
    assert_leaves_locked_mode_with(&yinz, b"\x0a");
    yinz.quit();
}

#[test]
fn every_suggested_toggle_works_from_the_bytes_of_a_legacy_keyboard() {
    let home = Home::new();
    let mut yinz = home.start("");
    yinz.open_editor(b"\x0fc");
    yinz.apply_preset(true, false);
    let toggle_is = |toggle: &'static str| {
        yinz.wait(toggle, |grid| {
            leader(grid, "Unlock Toggle: ").as_deref() == Some(toggle)
        });
    };
    toggle_is("Ctrl g");
    for (toggle, bytes) in [
        ("Alt g", &b"\x1bg"[..]),
        ("Alt ESC", b"\x1b\x1b"),
        ("Ctrl SPACE", b"\0"),
        ("Ctrl g", b"\x07"),
    ] {
        yinz.send(DOWN);
        yinz.send(&keys::SPACE);
        yinz.shows("[Enter new key]");
        yinz.send(bytes);
        toggle_is(toggle);
        yinz.apply();
        yinz.close_editor();
        yinz.is_locked();
        yinz.send(bytes);
        yinz.is_unlocked();
        yinz.send(bytes);
        yinz.is_locked();
        yinz.send(bytes);
        yinz.is_unlocked();
        yinz.open_editor(b"oc");
        toggle_is(toggle);
    }
    yinz.close_editor();
    yinz.quit();
}

#[test]
fn a_ctrl_alt_leader_works_from_the_bytes_of_a_legacy_keyboard() {
    let home = Home::new();
    let mut yinz = start_on_default_preset(&home, false);
    yinz.toggle_primary(&[ALT]);
    yinz.shows_leaders("Ctrl-Alt", "Alt");
    yinz.apply();
    yinz.close_editor();
    for _ in 0..2 {
        yinz.send(b"\x1b\x07");
        yinz.is_locked();
        yinz.send(b"\x1b\x07");
        yinz.is_unlocked();
    }
    yinz.quit();
}
