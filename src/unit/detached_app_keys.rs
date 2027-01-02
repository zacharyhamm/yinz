//! The keys of an app of this computer, in a session here or behind a tunnel (#1666). The app gets
//! them from its window, and a stand-in for the session's connections shows that the session gets
//! none of them. The tests of `pane_apps.rs` say which keys these are, as they are the same ones.
use super::{
    detached_apps::DetachedApp,
    native_restart::Restart,
    pane_apps::{self, until, use_window, KeySession, OpenApp},
    session_line::SessionLine,
    *,
};

/// The user is in the app's pane, and has typed only in the first one.
struct Desk {
    restart: Restart,
    shown: OpenApp,
    line: SessionLine,
    app: DetachedApp,
}

#[derive(Clone, Copy)]
enum Place {
    Here,
    Remote,
}

fn open(place: Place, session: KeySession) -> Desk {
    let (mut restart, line) = Restart::start_recorded(matches!(place, Place::Remote), |fixture| {
        session.configure(fixture)
    });
    use_window(&mut restart);
    let app = DetachedApp::open_part(&restart.fixture, &mut restart.source, "keys");
    let shown = app.shown_in(&restart.fixture, SESSION);
    shown.is_ready_for_keys(&restart.source);
    line.typed();
    Desk {
        restart,
        shown,
        line,
        app,
    }
}

impl Desk {
    /// Wait until the session has got as much as this, and compare all of it.
    #[track_caller]
    fn session_got(&self, expected: &[&str]) {
        let mut typed = Vec::new();
        until(&format!("the session to get {expected:?}"), || {
            typed.extend(self.line.typed());
            (typed.len() >= expected.len()).then_some(())
        });
        assert_eq!(typed, expected);
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("the app got {:?}", self.shown.said("key "));
            eprintln!("the session also got {:?}", self.line.typed());
        }
    }
}

fn gets_the_keys_that_are_not_for_yinz(place: Place) {
    let mut desk = open(place, KeySession::new("normal"));
    pane_apps::keys_that_are_not_for_yinz(&mut desk.restart, &desk.shown);
    desk.session_got(&[
        "Ctrl p",
        "ESC",
        "Alt n",
        "text for the shell",
        "Ctrl Alt p",
        "z",
        "ESC",
    ]);
}

#[test]
fn detached_app_gets_the_keys_that_are_not_for_yinz() {
    gets_the_keys_that_are_not_for_yinz(Place::Here);
}

#[test]
fn detached_app_gets_the_keys_that_are_not_for_yinz_in_a_remote_session() {
    gets_the_keys_that_are_not_for_yinz(Place::Remote);
}

fn gets_the_shortcuts_of_yinz_in_locked_mode(place: Place) {
    let mut desk = open(place, KeySession::new("locked"));
    pane_apps::shortcuts_of_yinz_in_locked_mode(&mut desk.restart, &desk.shown);
    // The second of the first pair is the window's answer to it.
    desk.session_got(&["Ctrl g", "Ctrl g", "Alt n"]);
}

#[test]
fn detached_app_gets_the_shortcuts_of_yinz_in_locked_mode() {
    gets_the_shortcuts_of_yinz_in_locked_mode(Place::Here);
}

#[test]
fn detached_app_gets_the_shortcuts_of_yinz_in_locked_mode_of_a_remote_session() {
    gets_the_shortcuts_of_yinz_in_locked_mode(Place::Remote);
}

fn gets_the_shortcuts_of_the_window_in_locked_mode(place: Place) {
    let mut desk = open(place, KeySession::new("normal"));
    pane_apps::shortcuts_of_the_window_in_locked_mode(&mut desk.restart, &desk.shown);
    // Only what was pasted in the palette and in the terminal.
    let pasted = "paste from the clipboard";
    desk.session_got(&[
        "Ctrl g",
        "Ctrl Alt p",
        pasted,
        "ESC",
        "Ctrl g",
        "Alt n",
        pasted,
        "Ctrl g",
        pasted,
    ]);
}

#[test]
fn detached_app_gets_the_shortcuts_of_the_window_in_locked_mode() {
    gets_the_shortcuts_of_the_window_in_locked_mode(Place::Here);
}

#[test]
fn detached_app_gets_the_shortcuts_of_the_window_in_locked_mode_of_a_remote_session() {
    gets_the_shortcuts_of_the_window_in_locked_mode(Place::Remote);
}

#[test]
fn detached_app_gets_fast_typing_during_a_resize() {
    let mut desk = open(Place::Here, KeySession::new("locked"));
    pane_apps::fast_typing_during_a_resize(&mut desk.restart, &desk.shown);
    // A letter that went there too would have been before this.
    desk.restart.source.press("ctrl g");
    desk.session_got(&["Ctrl g"]);
}

/// The user does not wait for anything. An answer takes longer than the session waits for the key
/// after `Ctrl+g`, also if it did so for only the usual 250 ms.
fn gets_fast_typing_on_a_slow_connection(place: Place) {
    let session = KeySession {
        mode: "normal",
        unlock: 500,
    };
    let mut desk = open(place, session);
    desk.line.slow_down(Duration::from_millis(300));
    let window = &mut desk.restart.source;
    // Each step is what the user types, and what the app and the session get of it.
    let steps: [(&[&str], &[&str], &[&str]); 9] = [
        (&["a", "b"], &["a", "b"], &[]),
        // Locked, where the app gets the shortcuts of Yinz too.
        (&["ctrl g", "c", "alt n"], &["c", "Alt+n"], &["Ctrl g"]),
        (&["ctrl g", "g", "d"], &["Ctrl+g", "d"], &["Ctrl g"]),
        // The next key ends the pair, and then the usual mode goes on.
        (&["ctrl g", "e", "f"], &["e", "f"], &["Ctrl g"]),
        // A mode that takes every key.
        (
            &["ctrl p", "q", "escape", "g"],
            &["g"],
            &["Ctrl p", "q", "ESC"],
        ),
        // Another pane, and back when it closes.
        (
            &["alt n", "h", "i", "ctrl p", "x", "j"],
            &["j"],
            &["Alt n", "h", "i", "Ctrl p", "x"],
        ),
        // The shortcut changes nothing, as there is no other tab.
        (&["alt i", "k"], &["k"], &["Alt i"]),
        (
            &["ctrl g", "l", "ctrl g", "m"],
            &["l", "m"],
            &["Ctrl g", "Ctrl g"],
        ),
        (&["é", "A", "ctrl g"], &["eacute", "Shift+A"], &["Ctrl g"]),
    ];
    let (mut app, mut session) = (Vec::new(), Vec::new());
    for (typed, for_app, for_session) in steps {
        for key in typed {
            window.press(key);
        }
        app.extend(for_app);
        session.extend(for_session);
    }
    desk.shown.got(&app);
    desk.session_got(&session);
}

#[test]
fn detached_app_gets_fast_typing_on_a_slow_connection() {
    gets_fast_typing_on_a_slow_connection(Place::Here);
}

#[test]
fn detached_app_gets_fast_typing_on_a_slow_connection_to_a_remote_session() {
    gets_fast_typing_on_a_slow_connection(Place::Remote);
}

/// It gets more than fits into its socket.
#[test]
fn detached_app_gets_what_was_typed_while_it_was_busy() {
    let mut desk = open(Place::Here, KeySession::new("normal"));
    let letters: Vec<String> = ('a'..='z').cycle().take(2000).map(String::from).collect();
    desk.app.set_busy(true);
    for letter in &letters {
        desk.restart.source.press(letter);
    }
    // The window took all of them, as it goes on with the session.
    desk.restart.source.press("ctrl t");
    desk.session_got(&["Ctrl t"]);
    desk.app.set_busy(false);
    desk.restart.source.press("escape");
    let letters: Vec<_> = letters.iter().map(String::as_str).collect();
    desk.shown.got(&letters);
    desk.session_got(&["ESC"]);
}

/// The session types into every pane of the tab. The app's window does not know of that.
#[test]
fn detached_app_keeps_its_keys_while_panes_are_synced() {
    let mut desk = open(Place::Here, KeySession::new("normal"));
    for key in ["ctrl t", "s", "a", "b"] {
        desk.restart.source.press(key);
    }
    desk.shown.got(&["a", "b"]);
    desk.session_got(&["Ctrl t", "s"]);
}
