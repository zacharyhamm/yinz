//! What an app hears of the keys that the user types. The test app says every event, and the test
//! is its window and its terminal.
use super::{
    pointer::{LEFT, NONE},
    *,
};
use crate::{Input, Modifiers};
use smithay::reexports::rustix::io::ioctl_fionread;
use std::os::unix::net::UnixStream;
use yinz_key_codec::keys::KeyWithModifier;

/// An app, a window that shows it, and the end of its terminal where keys come from.
pub(super) struct Typist {
    pub(super) app: Opened,
    pub(super) window: Peer,
    keys: UnixStream,
    terminal: UnixStream,
}

impl Typist {
    fn new(app: Opened) -> Self {
        let mut app = app;
        let (keys, terminal) = UnixStream::pair().unwrap();
        let input = terminal.try_clone().unwrap().into();
        app.session.read_keys_from(input).unwrap();
        let window = Peer::connect(&mut app);
        Self {
            app,
            window,
            keys,
            terminal,
        }
    }

    /// The user is in the app's pane, and the app knows.
    fn focused() -> Self {
        Self::focused_in(open_part("keys"))
    }

    pub(super) fn focused_in(app: Opened) -> Self {
        let mut typist = Self::new(app);
        typist.window.show(64, 48, true);
        // The app hears of the modifiers right after the focus, and says that in a line of its own.
        typist.app.wait_for("the app to have the keyboard", |_| {
            heard(&[])
                .ends_with(&["has the keyboard", "holds 0"].map(str::to_owned))
                .then_some(())
        });
        typist.app.wait_for_line("env: drew 64x48");
        typist.window.draws(&mut typist.app, (64, 48));
        log_lines().lock().clear();
        typist
    }

    /// Type this, and wait until the display has read it.
    pub(super) fn types(&mut self, bytes: &str) {
        self.keys.write_all(bytes.as_bytes()).unwrap();
        let terminal = &self.terminal;
        self.app.wait_for("the keys to be read", |_| {
            (ioctl_fionread(terminal).unwrap() == 0).then_some(())
        });
    }

    /// Wait until the user sees no app, as its picture has not fitted the pane for a while.
    fn shows_text(&mut self) {
        self.app.wait_for("the pane to show its text", |session| {
            session.shows_text().then_some(())
        });
    }

    /// The display reads what the window sent, one packet at a time.
    pub(super) fn takes_packets(&mut self) {
        for _ in 0..4 {
            self.app.session.dispatch(Some(Duration::ZERO)).unwrap();
        }
    }

    /// The app hears exactly this of its keyboard after what it heard before.
    fn hears(&mut self, expected: &[&str]) {
        self.app.wait_for(&format!("{expected:?}"), |_| {
            (heard(&[]).len() >= expected.len()).then_some(())
        });
        assert_eq!(heard(&[]), expected);
        log_lines().lock().clear();
    }

    /// The next keys of the app are these.
    fn gets(&mut self, expected: &[&str]) {
        self.app.wait_for(&format!("{expected:?}"), |_| {
            (keys().len() >= expected.len()).then_some(())
        });
        assert_eq!(keys(), expected);
        log_lines().lock().clear();
    }
}

/// What the app said, without what it drew and the lines that start with one of these.
fn heard(without: &[&str]) -> Vec<String> {
    let lines = log_lines().lock();
    let said = lines.iter().filter_map(|line| line.strip_prefix("env: "));
    said.filter(|line| !line.starts_with("drew") && !without.iter().any(|w| line.starts_with(w)))
        .map(str::to_owned)
        .collect()
}

/// The keys that went down in the app.
fn keys() -> Vec<String> {
    let lines = log_lines().lock();
    let key = |line: &String| line.strip_prefix("env: key ").map(str::to_owned);
    lines.iter().filter_map(key).collect()
}

#[test]
fn the_app_gets_each_key_whole_and_the_modifiers_that_are_held() {
    alone!();
    let mut typist = Typist::focused();
    typist.types("aA\x1b[99;5u");
    typist.hears(&[
        "holds 0",
        "key a",
        "up a",
        "holds 0", // a
        "holds 1",
        "key Shift+A",
        "up Shift+A",
        "holds 0", // A
        "holds 4",
        "key Ctrl+c",
        "up Ctrl+c",
        "holds 0", // Ctrl+c
    ]);

    // The window says that the user holds Shift. That is no part of a key, and comes back.
    typist.window.point(Input::Motion {
        x: 10.0,
        y: 10.0,
        modifiers: Modifiers {
            shift: true,
            ..NONE
        },
    });
    typist.hears(&["holds 1", "pointer: enter window 10,10"]);
    typist.types("a漢");
    typist.hears(&[
        "holds 0",
        "key a",
        "up a",
        "holds 1", //
        // A new keymap starts without any.
        "holds 0",
        "holds 0",
        "key U6F22",
        "up U6F22",
        "holds 1",
    ]);
    typist.window.point(Input::Leave);
    typist.hears(&["pointer: leave window", "holds 0"]);
}

#[test]
fn keys_arrive_with_their_names_and_modifiers() {
    alone!();
    let mut typist = Typist::focused();
    typist.types("\r\t\x7f\x1b[A\x1b[1;2D\x1b[H\x1b[6~\x1b[3;5~\x1b[15~\x1b[24~");
    typist.gets(&[
        "Return",
        "Tab",
        "BackSpace",
        "Up",
        "Shift+Left",
        "Home",
        "Next",
        "Ctrl+Delete",
        "F5",
        "F12",
    ]);
    // Keys that the keymap does not have get one. Every chord keeps its modifiers.
    typist.types("é\x1b[233;5uЖ€\x1b[97;9u\x1bn\x1b[57376u\x1b[116;6u\x07");
    typist.gets(&[
        "eacute",
        "Ctrl+eacute",
        "Cyrillic_ZHE",
        "EuroSign",
        "Super+a",
        "Alt+n",
        "F13",
        "Ctrl+Shift+T",
        "Ctrl+g",
    ]);
    // A paste, a media key, a modifier and a lock are no keys for the app.
    typist.types("\x1b[200~rm -rf\r\x1b[201~\x1b[57428u\x1b[57441;2u\x1b[57358ux");
    typist.gets(&["x"]);
    // Nothing follows this one.
    typist.types("\x1b");
    typist.gets(&["Escape"]);
    typist.types("\x1b[1;");
    typist.types("5C");
    typist.gets(&["Ctrl+Right"]);
}

/// The window of an app that runs outside any pane sends the keys itself.
#[test]
fn keys_from_the_window_are_typed_like_those_from_the_terminal() {
    alone!();
    let mut typist = Typist::focused();
    for name in [
        "a",
        "Shift A",
        "漢",
        "Ctrl c",
        "Alt Enter",
        "Left",
        "F5",
        "Super Tab",
    ] {
        let key: KeyWithModifier = name.parse().unwrap();
        let modifiers = Modifiers::from(&key.key_modifiers);
        typist.window.ask(Request::Key(key.bare_key, modifiers));
    }
    typist.gets(&[
        "a",
        "Shift+A",
        "U6F22",
        "Ctrl+c",
        "Alt+Return",
        "Left",
        "F5",
        "Super+Tab",
    ]);
}

#[test]
fn the_app_has_the_keyboard_while_the_user_is_in_its_pane() {
    alone!();
    let mut typist = Typist::focused();
    typist.window.show(64, 48, false);
    typist.hears(&["loses the keyboard"]);
    // The window tells of the focus after the session sent the first key there.
    typist.types("a");
    assert_eq!(typist.app.session.waiting_keys(), 1);
    typist.window.show(64, 48, true);
    typist.hears(&[
        "has the keyboard",
        "holds 0",
        "holds 0",
        "key a",
        "up a",
        "holds 0",
    ]);
    // This goes to the app, as the user was there when they typed it.
    typist.types("b");
    typist.window.ask(Request::Hide);
    typist.hears(&["holds 0", "key b", "up b", "holds 0", "loses the keyboard"]);

    // A key for an app that no window shows does not come later.
    typist.types("lost");
    assert_eq!(typist.app.session.waiting_keys(), 4);
    typist.app.wait_for("the keys to be dropped", |session| {
        (session.waiting_keys() == 0).then_some(())
    });
    typist.window.show(64, 48, true);
    typist.types("c");
    typist.hears(&[
        "has the keyboard",
        "holds 0",
        "holds 0",
        "key c",
        "up c",
        "holds 0",
    ]);
}

#[test]
fn keys_wait_for_an_app_that_has_no_window_yet() {
    alone!();
    let (app, go_on) = open_waiting_part("keys-late");
    let mut typist = Typist::new(app);
    typist.app.wait_for_line("env: has no window");
    typist.window.show(64, 48, true);
    typist.types("fast\r");
    assert_eq!(typist.app.session.waiting_keys(), 5);
    std::fs::write(go_on.path(), "now").unwrap();
    typist.gets(&["f", "a", "s", "t", "Return"]);

    // The user can leave before the app has a window. Then nobody waits for it.
    let (app, _go_on) = open_waiting_part("keys-late");
    let mut typist = Typist::new(app);
    typist.window.show(64, 48, true);
    typist.types("lost");
    typist.window.show(64, 48, false);
    typist.app.wait_for("the keys to be dropped", |session| {
        (session.waiting_keys() == 0).then_some(())
    });
}

/// The pane shows only text, as for a program in a terminal. The user ends one with these keys.
#[test]
fn the_user_can_end_an_app_that_no_window_has_drawn() {
    alone!();
    // No window shows the pane.
    for end in ["\x03", "\x1c", "\x1b[99;5u"] {
        let mut typist = Typist::new(open_part("keys"));
        typist.app.wait_for_line("env: drew 1280x720");
        typist.types("a");
        typist.types(end);
        assert_eq!(typist.app.wait_for_exit(), CLOSED);
        assert_eq!(keys(), [] as [String; 0]);
        log_lines().lock().clear();
    }

    // The app starts slowly. Wayland cannot close it before it has a window.
    let (app, _go_on) = open_waiting_part("keys-late");
    let mut typist = Typist::new(app);
    typist.app.wait_for_line("env: has no window");
    typist.window.show(64, 48, true);
    typist.types("\x03");
    assert_eq!(typist.app.wait_for_exit(), 128 + libc::SIGTERM);

    // The pane is too small for the app.
    let mut typist = Typist::new(open_part("minimum"));
    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    typist.types("\x03");
    assert_eq!(typist.app.wait_for_exit(), CLOSED);
}

#[test]
fn the_user_can_end_an_app_that_no_longer_fits_its_pane() {
    alone!();
    let mut typist = Typist::new(open_part("minimum"));
    typist.window.show(400, 250, true);
    typist.window.draws(&mut typist.app, (400, 250));
    typist.app.wait_for_line("env: has the keyboard");
    typist.types("\x03");
    typist.gets(&["Ctrl+c"]);
    // The pane was too small only for a while.
    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    typist.window.show(400, 250, true);
    typist.window.draws(&mut typist.app, (400, 250));
    typist.types("\x03");
    typist.gets(&["Ctrl+c"]);

    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    // The app gets the first ones, as it could still draw the new size.
    let mut next = Instant::now();
    let status = typist.app.wait_for("the app to exit", |session| {
        if next <= Instant::now() {
            typist.keys.write_all(b"\x03").unwrap();
            next = Instant::now() + Duration::from_millis(100);
        }
        session.status()
    });
    assert_eq!(status, CLOSED);
}

/// The app has no reason to draw again when its pane gets the size of its picture, and the window
/// shows the picture that it has.
#[test]
fn an_app_gets_its_keys_when_its_pane_grows_to_the_size_of_its_picture() {
    alone!();
    let (width, height) = (MINIMUM.0 as u32, MINIMUM.1 as u32);
    let kept = format!("env: keeps its picture for {width}x{height}");
    let mut typist = Typist::new(open_part("minimum-still"));
    // The pane is too small from the start.
    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    typist.window.show(width, height, true);
    typist.app.wait_for_line(&kept);
    typist.types("\x03");
    typist.gets(&["Ctrl+c"]);

    // It becomes too small after a window drew the app.
    typist.window.show(400, 250, true);
    typist.window.draws(&mut typist.app, (400, 250));
    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    typist.shows_text();
    typist.window.show(width, height, true);
    typist.app.wait_for_line(&kept);
    typist.types("\x03");
    typist.gets(&["Ctrl+c"]);
}

/// The app does not draw again either when its pane becomes too small for its picture.
#[test]
fn the_user_can_end_an_app_whose_pane_shrinks_below_the_size_of_its_picture() {
    alone!();
    let mut typist = Typist::new(open_part("minimum-still"));
    typist.window.show(64, 48, true);
    typist.window.draws(&mut typist.app, MINIMUM);
    let (width, height) = MINIMUM;
    typist.window.show(width as u32, height as u32, true);
    let kept = format!("env: keeps its picture for {width}x{height}");
    typist.app.wait_for_line(&kept);
    assert!(!typist.app.session.shows_text());
    typist.window.show(64, 48, true);
    typist.shows_text();
    typist.types("\x03");
    assert_eq!(typist.app.wait_for_exit(), CLOSED);
}

#[test]
fn the_user_can_end_an_app_whose_windows_are_gone() {
    alone!();
    let asked = || {
        log_lines()
            .get()
            .contains(&"asking env to close".to_owned())
    };
    let mut typist = Typist::focused();
    // The window still has the pane, and the user can have typed this before they left it.
    typist.window.ask(Request::Hide);
    typist.app.wait_for_line("env: loses the keyboard");
    typist.types("\x03");
    typist.app.wait_for("the key to be dropped", |session| {
        (session.waiting_keys() == 0).then_some(())
    });
    assert!(!asked());

    // Another window comes soon, as during an update.
    typist.window = Peer::connect(&mut typist.app);
    typist.types("\x03");
    assert_eq!(typist.app.session.waiting_keys(), 1);
    typist.window.show(64, 48, true);
    typist.gets(&["Ctrl+c"]);
    assert!(!asked());

    typist.window = Peer::connect(&mut typist.app);
    typist.types("\x03");
    assert_eq!(typist.app.wait_for_exit(), CLOSED);
}

/// An app that hangs until the file has contents, in the pane that the user is in.
fn busy() -> (Typist, tempfile::NamedTempFile) {
    let (app, go_on) = open_waiting_part("keys-busy");
    let mut typist = Typist::new(app);
    typist.window.show(64, 48, true);
    typist.types("!");
    typist.app.wait_for_line("env: busy");
    log_lines().lock().clear();
    typist.window.motion(10.0, 10.0);
    typist.takes_packets();
    (typist, go_on)
}

/// Type until the app has to wait for keys, and click sometimes. Returns what it has to hear.
fn type_and_click(typist: &mut Typist) -> Vec<String> {
    let mut expected = Vec::new();
    for count in 0..2_000 {
        let key = char::from(b'a' + (count % 26) as u8);
        typist.types(&key.to_string());
        expected.push(format!("key {key}"));
        if count % 10 == 0 {
            typist.window.click(LEFT);
            let click = ["pointer: press 0x110", "pointer: release 0x110"];
            expected.extend(click.map(str::to_owned));
            typist.takes_packets();
        }
        if count % 100 == 0 {
            typist.window.show(64 + count / 100, 48, true);
        }
    }
    assert!(typist.app.session.waiting_keys() > 0, "the app is busy");
    expected
}

/// The keys and clicks that the app heard once it has heard this.
fn heard_until(typist: &mut Typist, last: &str) -> Vec<String> {
    let last = format!("env: {last}");
    typist
        .app
        .wait_for(&last, |_| log_lines().lock().contains(&last).then_some(()));
    heard(&[
        "up",
        "holds",
        "goes on",
        "pointer: enter",
        "pointer: motion",
    ])
}

/// The user types, clicks and resizes the pane while the app hangs. Wayland would end the
/// connection of an app that gets everything at once.
#[test]
fn a_busy_app_gets_every_key_in_order_among_the_clicks() {
    alone!();
    let (mut typist, go_on) = busy();
    let expected = type_and_click(&mut typist);
    // Too much of the pointer after the last key. Only that is forgotten.
    for count in 0..3_000 {
        while !wire::keeps_up(&typist.window.0) {
            typist.app.session.dispatch(Some(Duration::ZERO)).unwrap();
        }
        typist.window.click(0x120 + count % 2);
    }
    typist.takes_packets();
    typist.types("?");
    std::fs::write(go_on.path(), "now").unwrap();
    let heard = heard_until(&mut typist, "key Shift+question");
    assert_eq!(heard[..expected.len()], expected);
    assert!(heard.len() < expected.len() + 3_000, "{}", heard.len());
    assert_eq!(typist.app.session.status(), None, "the app still runs");
}

/// The clicks would hit something else when the pane comes back. The keys were meant for the app.
#[test]
fn a_busy_app_gets_every_key_from_before_its_pane_was_hidden() {
    alone!();
    let (mut typist, go_on) = busy();
    let mut expected = type_and_click(&mut typist);
    typist.window.ask(Request::Hide);
    typist.takes_packets();
    typist.types("?");
    std::fs::write(go_on.path(), "now").unwrap();
    let mut heard = heard_until(&mut typist, "loses the keyboard");
    let clicks = |heard: &[String]| heard.iter().filter(|line| line.contains("press")).count();
    assert!(clicks(&heard) < clicks(&expected));
    for lines in [&mut heard, &mut expected] {
        lines.retain(|line| line.starts_with("key"));
    }
    assert_eq!(heard, expected);
}

/// The terminal keeps what the app cannot take, as for any program that does not read.
#[test]
fn more_keys_than_can_wait_arrive_later() {
    alone!();
    const COUNT: usize = 20_000;
    let (mut typist, go_on) = busy();
    let text: String = ('a'..='z').cycle().take(COUNT).collect();
    let (mut keys, terminal) = (&typist.keys, &typist.terminal);
    keys.write_all(text.as_bytes()).unwrap();
    // It stops reading at some point.
    let left = std::cell::Cell::new(COUNT as u64);
    typist.app.wait_for("the display to stop", |_| {
        let before = left.replace(ioctl_fionread(terminal).unwrap());
        (left.get() > 0 && left.get() == before).then_some(())
    });
    assert!(typist.app.session.waiting_keys() < COUNT / 2);
    std::fs::write(go_on.path(), "now").unwrap();
    typist.app.wait_for("every key", |_| {
        let lines = log_lines().lock();
        let keys = lines.iter().filter(|line| line.starts_with("env: key "));
        (keys.count() == COUNT).then_some(())
    });
    assert_eq!(keys_text(), text);
}

fn keys_text() -> String {
    keys().concat()
}
