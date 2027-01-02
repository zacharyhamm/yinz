//! A window's end, with an app's end that the test controls step by step. The session tests use
//! a real app.
use super::*;
use crate::{
    input::Modifiers,
    socket::Listener,
    wire::{greet, Outbox, Packet},
};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use yinz_key_codec::keys::{BareKey, KeyWithModifier};
use yinz_test_support::default_timeout;

const PANE: &str = "abcdef012345";
const OTHER: &str = "0123456789ab";
/// A pane that only the harness uses.
const LAST: &str = "ffffffffffff";
const VIEW: View = View {
    width: 64,
    height: 48,
    focused: true,
};

struct Window {
    apps: Apps,
    sockets: PathBuf,
    _root: TempDir,
}

fn wait<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + default_timeout();
    loop {
        if let Some(result) = done() {
            return result;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

/// An app's end of one connection.
struct App(OwnedFd);

impl App {
    fn accept(listener: &Listener) -> Self {
        Self(wait("a window", || listener.accept().unwrap()))
    }

    fn greeted(listener: &Listener) -> Self {
        let app = Self::accept(listener);
        greet(&app.0, Greeting::OWN).unwrap();
        app
    }

    /// The first connection that asks for the app. A window also connects to every socket once
    /// to see whether its app still runs.
    fn asked(listener: &Listener) -> (Self, Request) {
        loop {
            let app = Self::accept(listener);
            if greet(&app.0, Greeting::OWN).is_ok()
                && let Some(packet) = app.packet()
            {
                return (app, Request::read(&packet).unwrap());
            }
        }
    }

    fn packet(&self) -> Option<Packet> {
        wait("a packet", || match wire::receive(&self.0) {
            Ok(packet) => Some(packet),
            Err(error) => {
                assert_eq!(error, Errno::WOULDBLOCK);
                None
            },
        })
    }

    fn request(&self) -> Request {
        Request::read(&self.packet().expect("the window keeps this connection")).unwrap()
    }

    fn assert_ended(&self) {
        assert!(self.packet().is_none());
    }
}

impl Window {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let sockets = root.path().join("apps");
        let window = Self {
            apps: Apps::start(sockets.clone(), || true).unwrap(),
            sockets,
            _root: root,
        };
        // The window has looked at the sockets that were there, and watches for new ones.
        let first = window.app(LAST);
        window.show(&[(LAST, VIEW)]);
        App::asked(&first);
        window
    }

    fn show(&self, panes: &[(&str, View)]) {
        let panes = panes.iter().map(|(name, view)| ((*name).to_owned(), *view));
        self.apps.show(panes.collect());
    }

    fn app(&self, pane: &str) -> Listener {
        Directory::open(&self.sockets)
            .unwrap()
            .listen(pane)
            .unwrap()
    }

    fn news(&self) -> News {
        wait("news", || self.apps.news().find(|news| news.pane != LAST))
    }

    /// Wait until the window's thread has done everything that it was asked before. A pane with
    /// an app of its own appears last, and the thread handles one request after the other.
    fn settle(&self, panes: &[(&str, View)]) {
        self.show(panes);
        let last = self.app(LAST);
        self.show(&[panes, &[(LAST, VIEW)]].concat());
        App::accept(&last);
    }
}

#[test]
fn only_visible_panes_are_looked_for() {
    let window = Window::new();
    let (shown, hidden) = (window.app(PANE), window.app(OTHER));
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&shown);
    assert_eq!(app.request(), Request::Show(VIEW));

    // A change goes out once, and a pane that leaves keeps its connection.
    let moved = View { width: 65, ..VIEW };
    window.show(&[(PANE, moved)]);
    window.show(&[(PANE, moved)]);
    window.show(&[]);
    window.show(&[]);
    window.show(&[(PANE, VIEW)]);
    assert_eq!(app.request(), Request::Show(moved));
    assert_eq!(app.request(), Request::Hide);
    assert_eq!(app.request(), Request::Show(VIEW));

    window.settle(&[(PANE, VIEW)]);
    assert!(hidden.accept().unwrap().is_none());
    assert!(shown.accept().unwrap().is_none());
}

#[test]
fn a_pane_that_hides_before_the_greeting_takes_no_app() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::accept(&listener);
    window.show(&[]);
    window.settle(&[]);
    greet(&app.0, Greeting::OWN).unwrap();
    window.show(&[(PANE, VIEW)]);
    // Not `Hide`, which would take the app from the window that shows it.
    assert_eq!(app.request(), Request::Show(VIEW));
}

#[test]
fn an_ended_connection_waits_for_the_user_or_a_new_app() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    drop(App::greeted(&listener));
    assert!(window.news().picture.is_none());
    let moved = View { width: 65, ..VIEW };
    window.settle(&[(PANE, moved)]);
    assert!(listener.accept().unwrap().is_none());

    window.apps.focus(true);
    drop(App::greeted(&listener));
    assert!(window.news().picture.is_none());
    window.apps.focus(false);
    window.show(&[]);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));

    // The new app is there before the window hears that the old one is gone.
    drop(listener);
    let listener = window.app(PANE);
    app.assert_ended();
    assert_eq!(App::greeted(&listener).request(), Request::Show(VIEW));
}

#[test]
fn an_app_of_another_version_is_left_alone_until_it_restarts() {
    let logged = crate::tests::log_lines();
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::accept(&listener);
    let later = Greeting {
        version: VERSION + 1,
        ..Greeting::OWN
    };
    greet(&app.0, later).unwrap();
    app.assert_ended();
    assert!(window.news().picture.is_none());
    let advice = format!(
        "another version of Yinz started the app in pane {PANE}. Restart the app to show it in \
         this window. (The app uses version {} of the connection, and this window version \
         {VERSION}.)",
        VERSION + 1
    );
    let logged = logged.get();
    assert!(logged.contains(&advice), "{logged:#?}");

    window.apps.focus(true);
    window.show(&[]);
    window.settle(&[(PANE, VIEW)]);
    assert!(listener.accept().unwrap().is_none());

    drop(listener);
    let listener = window.app(PANE);
    assert_eq!(App::greeted(&listener).request(), Request::Show(VIEW));
}

/// The app decides which window has it, so a window only says when the user is there.
#[test]
fn a_window_takes_apps_only_while_the_user_is_there() {
    let window = Window::new();
    let (first, second) = (window.app(PANE), window.app(OTHER));
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&first);
    assert_eq!(app.request(), Request::Show(VIEW));
    // Behind another window, the pane that comes back takes nothing.
    window.show(&[]);
    window.show(&[(PANE, VIEW)]);
    assert_eq!(app.request(), Request::Hide);
    assert_eq!(app.request(), Request::Show(VIEW));

    // The user comes, and another pane and its app appear.
    window.apps.focus(true);
    assert_eq!(app.request(), Request::Take);
    window.show(&[(PANE, VIEW), (OTHER, VIEW)]);
    let other = App::greeted(&second);
    assert_eq!(other.request(), Request::Show(VIEW));
    assert_eq!(other.request(), Request::Take);
    // A change of a visible pane does not take the app again.
    let moved = View { width: 65, ..VIEW };
    window.show(&[(PANE, moved), (OTHER, VIEW)]);
    window.show(&[(OTHER, VIEW)]);
    window.show(&[(PANE, VIEW), (OTHER, VIEW)]);
    for expected in [
        Request::Show(moved),
        Request::Hide,
        Request::Show(VIEW),
        Request::Take,
    ] {
        assert_eq!(app.request(), expected);
    }

    // Nor does a hidden pane when the user comes back.
    window.show(&[(OTHER, VIEW)]);
    window.apps.focus(false);
    window.apps.focus(true);
    assert_eq!(app.request(), Request::Hide);
    assert_eq!(other.request(), Request::Take);
    window.show(&[(PANE, VIEW), (OTHER, VIEW)]);
    assert_eq!(app.request(), Request::Show(VIEW));
}

#[test]
fn a_picture_that_was_taken_back_is_answered_once() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    let mut outbox = Outbox::default();
    let picture = Picture::new(2, 1, vec![1, 2]);
    outbox.send(&app.0, Some(&picture)).unwrap();
    outbox.send(&app.0, None).unwrap();
    let news = window.news();
    assert!(news.picture.is_some());
    assert!(window.news().picture.is_none());
    assert_eq!(app.request(), Request::Presented);
    // The window had drawn it before it heard of that.
    window.apps.presented(news.connection);
    window.show(&[]);
    assert_eq!(app.request(), Request::Hide);
    // The app can send the next one.
    outbox.send(&app.0, Some(&picture)).unwrap();
    assert!(window.news().picture.is_some());
}

#[test]
fn a_picture_waits_for_the_last_one() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    let mut outbox = Outbox::default();
    let picture = Picture::new(2, 1, vec![1, 2]);
    outbox.send(&app.0, Some(&picture)).unwrap();
    let news = window.news();
    assert_eq!(
        (news.pane.as_str(), news.picture.as_ref()),
        (PANE, Some(&picture))
    );
    // A report about another connection is not for this app.
    window.apps.presented(news.connection + 1);
    window.apps.presented(news.connection);
    assert_eq!(app.request(), Request::Presented);

    outbox.send(&app.0, None).unwrap();
    assert!(window.news().picture.is_none());
    outbox.send(&app.0, Some(&picture)).unwrap();
    assert!(window.news().picture.is_some());
    // An app that does not wait could fill the window's memory.
    outbox.send(&app.0, Some(&picture)).unwrap();
    assert!(window.news().picture.is_none());
    app.assert_ended();
}

fn motion(x: f64) -> Input {
    Input::Motion {
        x,
        y: 2.0,
        modifiers: Modifiers::default(),
    }
}

fn button(pressed: bool) -> Input {
    Input::Button {
        button: 0x110,
        pressed,
        modifiers: Modifiers::default(),
    }
}

/// An app that Yinz started before it could send the pointer.
#[test]
fn an_app_from_before_the_pointer_is_shown_and_hears_nothing_of_it() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::accept(&listener);
    let old = Greeting {
        takes_pointer: false,
        ..Greeting::OWN
    };
    greet(&app.0, old).unwrap();
    assert_eq!(app.request(), Request::Show(VIEW));
    let mut outbox = Outbox::default();
    let picture = Picture::new(1, 1, vec![7]);
    outbox.send(&app.0, Some(&picture)).unwrap();
    let news = window.news();
    assert_eq!(news.picture, Some(picture));
    window.apps.point(news.connection, motion(1.0));
    window.apps.point(news.connection, Input::Leave);
    window.apps.presented(news.connection);
    assert_eq!(app.request(), Request::Presented);
}

fn typed(text: &str) -> Vec<KeyWithModifier> {
    text.chars()
        .map(|character| KeyWithModifier::new(BareKey::Char(character)))
        .collect()
}

fn key(character: char) -> Request {
    Request::Key(BareKey::Char(character), Modifiers::default())
}

/// An app that Yinz started before it could send keys would end the connection over one.
#[test]
fn an_app_from_before_the_keys_gets_only_the_pointer() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::accept(&listener);
    let old = Greeting {
        takes_keys: false,
        ..Greeting::OWN
    };
    greet(&app.0, old).unwrap();
    assert_eq!(app.request(), Request::Show(VIEW));
    window.apps.type_key(PANE, &typed("a")[0]);
    window.apps.type_key(OTHER, &typed("a")[0]);
    window.show(&[]);
    assert_eq!(app.request(), Request::Hide);
}

/// The user types, clicks and resizes the pane while the app does not read, and then leaves.
#[test]
fn an_app_that_does_not_read_gets_every_key_later_and_in_order() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    Outbox::default()
        .send(&app.0, Some(&Picture::new(1, 1, vec![7])))
        .unwrap();
    let connection = window.news().connection;
    let wider = View { width: 65, ..VIEW };
    let mut expected = Vec::new();
    for count in 0..5_000_u32 {
        let letter = char::from(b'a' + (count % 26) as u8);
        window.apps.type_key(PANE, &typed(&letter.to_string())[0]);
        expected.push(key(letter));
        if count % 100 == 0 {
            window.apps.point(connection, button(true));
            window.apps.point(connection, button(false));
            expected.extend([true, false].map(|pressed| Request::Input(button(pressed))));
        }
        if count == 4_990 {
            window.show(&[(PANE, wider)]);
            expected.push(Request::Show(wider));
        }
    }
    let left = View {
        focused: false,
        ..wider
    };
    window.show(&[(PANE, left)]);
    expected.push(Request::Show(left));
    window.settle(&[(PANE, left)]);
    let requests: Vec<_> = expected.iter().map(|_| app.request()).collect();
    assert!(requests == expected);

    // Once the app keeps up, nothing waits.
    window.show(&[(PANE, VIEW)]);
    assert_eq!(app.request(), Request::Show(VIEW));
}

/// The window can lose the focus while a key waits for the session. The app would not take it
/// then.
#[test]
fn a_key_for_a_pane_that_has_lost_the_focus_brings_it_back_for_a_moment() {
    let window = Window::new();
    let listener = window.app(PANE);
    let left = View {
        focused: false,
        ..VIEW
    };
    window.show(&[(PANE, left)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(left));
    window.apps.type_key(PANE, &typed("a")[0]);
    for expected in [Request::Show(VIEW), key('a'), Request::Show(left)] {
        assert_eq!(app.request(), expected);
    }
}

#[test]
fn input_waits_for_an_app_that_does_not_read_and_keeps_its_order() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    Outbox::default()
        .send(&app.0, Some(&Picture::new(1, 1, vec![7])))
        .unwrap();
    let connection = window.news().connection;
    // Far more than the connection can hold.
    for count in 0..5_000 {
        window.apps.point(connection, motion(f64::from(count)));
    }
    window.apps.point(connection, button(true));
    for count in 0..5_000 {
        window.apps.point(connection, motion(f64::from(count)));
    }
    window.apps.point(connection, button(false));
    // Everything else still gets through.
    window.apps.presented(connection);
    window.settle(&[(PANE, VIEW)]);
    let mut requests = Vec::new();
    while requests.last() != Some(&Request::Input(button(false))) {
        requests.push(app.request());
    }
    assert!(requests.len() < 500, "{} requests", requests.len());
    assert!(requests.contains(&Request::Presented));
    requests.retain(|request| *request != Request::Presented);
    let last = Request::Input(motion(4_999.0));
    assert_eq!(
        requests[requests.len() - 4..],
        [
            last,
            Request::Input(button(true)),
            last,
            Request::Input(button(false))
        ]
    );

    // A connection that is gone takes no input with it.
    window.apps.point(connection + 1, button(true));
    window.apps.point(connection, Input::Leave);
    assert_eq!(app.request(), Request::Input(Input::Leave));
}

#[test]
fn the_window_hears_which_cursor_an_app_wants() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    Outbox::default()
        .send(&app.0, Some(&Picture::new(1, 1, vec![7])))
        .unwrap();
    let connection = window.news().connection;
    wire::send_cursor(&app.0, &Cursor::Hidden).unwrap();
    let cursor = wait("a cursor", || window.apps.cursors().next());
    assert_eq!(cursor, (connection, Cursor::Hidden));
}

#[test]
fn a_directory_that_was_removed_is_watched_again() {
    let window = Window::new();
    window.settle(&[(PANE, VIEW)]);
    for _ in 0..2 {
        std::fs::remove_dir_all(&window.sockets).unwrap();
        wait("the directory", || window.sockets.is_dir().then_some(()));
    }
    let listener = window.app(PANE);
    assert_eq!(App::asked(&listener).1, Request::Show(VIEW));
}

#[test]
fn the_end_of_the_window_ends_its_connections() {
    let window = Window::new();
    let listener = window.app(PANE);
    window.show(&[(PANE, VIEW)]);
    let app = App::greeted(&listener);
    assert_eq!(app.request(), Request::Show(VIEW));
    drop(window.apps);
    app.assert_ended();
}
