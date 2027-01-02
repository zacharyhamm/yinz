//! Who gets the keys of an app of this window: the session or the app itself (#1666). The test is
//! both of them, and decides when the session has handled what it got.
use super::*;
use std::time::Duration;
use winit::{dpi::PhysicalPosition, event::DeviceId};
use yinz_types::{
    keys::{BareKey, KeyModifier, KeyWithModifier},
    structured_render::{AppKeys, AppKeysRequest, AppPanePlace, KeySet, MenuKeys, OtherKeys},
};

/// From an app that takes the pointer and keys, and from one from before the keys.
const KEYS_GREETING: &[u8] = b"yinz-app\x01\0\0\0\x03\0\0\0";
const APP: AppPaneId = AppPaneId::new(1);

/// A window of a remote session. An app of this computer floats over a terminal there.
struct Desk {
    window: Window,
    app: Link,
    listener: Listener,
    panes: Vec<(Option<[u8; 12]>, PaneRect)>,
    /// What the session said last.
    report: AppKeys,
    /// The last request that the session got.
    asked: u64,
}

/// The app's pane over a terminal. One of them has the focus.
fn panes(app_focused: bool) -> Vec<(Option<[u8; 12]>, PaneRect)> {
    let focus = |focused| if focused { PANE_FOCUSED } else { 0 };
    vec![
        (None, area(0, 0, 30, 9, focus(!app_focused))),
        (None, area(10, 3, 10, 3, PANE_FLOATING | focus(app_focused))),
    ]
}

fn key(name: &str) -> KeyWithModifier {
    name.parse().unwrap()
}

/// The keys that Yinz takes in its usual mode.
fn normal() -> KeySet {
    KeySet {
        moving: ["Alt Left", "Alt Right", "Ctrl g", "Ctrl p"]
            .map(key)
            .into(),
        steady: [key("Alt =")].into(),
        ..KeySet::default()
    }
}

fn locked() -> KeySet {
    KeySet {
        moving: [key("Ctrl g")].into(),
        ..KeySet::default()
    }
}

/// The keys of Scroll mode, in which each one can end it.
fn scroll() -> KeySet {
    KeySet {
        moving: ["j", "Ctrl s"].map(key).into(),
        others: OtherKeys::Yinz,
        text: true,
        ..KeySet::default()
    }
}

/// A shortcut of the window.
fn shortcut(character: &str) -> keyboard::Press {
    keyboard::Press::new(
        Key::Character(character.into()),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    )
}

fn press(name: &str) -> keyboard::Press {
    let key = key(name);
    let logical = match key.bare_key {
        BareKey::Char(character) => Key::Character(character.to_string().into()),
        BareKey::Left => Key::Named(NamedKey::ArrowLeft),
        BareKey::Right => Key::Named(NamedKey::ArrowRight),
        BareKey::Enter => Key::Named(NamedKey::Enter),
        BareKey::Esc => Key::Named(NamedKey::Escape),
        BareKey::F(5) => Key::Named(NamedKey::F5),
        other => panic!("no such key here: {other:?}"),
    };
    let held = |modifier| key.key_modifiers.contains(&modifier);
    let mut modifiers = ModifiersState::empty();
    modifiers.set(ModifiersState::SHIFT, held(KeyModifier::Shift));
    modifiers.set(ModifiersState::CONTROL, held(KeyModifier::Ctrl));
    modifiers.set(ModifiersState::ALT, held(KeyModifier::Alt));
    keyboard::Press::new(logical, modifiers)
}

impl Desk {
    /// The app has the focus and has drawn itself, and the session has answered everything.
    fn open(keys: KeySet) -> Self {
        Self::with_greeting(keys, KEYS_GREETING)
    }

    fn with_greeting(keys: KeySet, greeting: &[u8]) -> Self {
        let panes = panes(true);
        let (window, listener, app, view) = Window::with_placeholder(&panes, greeting);
        let mut desk = Self {
            window,
            app,
            listener,
            panes,
            report: AppKeys {
                keys: Some(keys),
                focus: Some(APP),
                ..AppKeys::default()
            },
            asked: 0,
        };
        desk.app.draw((view.width, view.height), COLOR);
        desk.window.receive();
        let mouse = ServerToClientMsg::SetMouseMode { enabled: true };
        desk.window.session.message(&mut desk.window.app, mouse);
        desk.session();
        desk.answers();
        desk.session();
        desk.app();
        desk
    }

    /// Say this to the window, for everything that the session got so far.
    fn says(&mut self, change: impl FnOnce(&mut AppKeys)) {
        change(&mut self.report);
        self.report.handled = self.asked;
        let report = self.report.clone();
        self.shows(&report);
    }

    /// The session has handled everything, and nothing else has changed.
    fn answers(&mut self) {
        self.says(|_| {});
    }

    fn shows(&mut self, report: &AppKeys) {
        let panes = self.panes.clone();
        let locked = report.keys.as_ref().map(|keys| *keys == locked());
        self.window.show_with(&panes, &[], |frame| {
            frame.push_app_keys(report);
            if let Some(locked) = locked {
                frame.push_locked(locked);
            }
        });
    }

    /// The focus is now in the app or in the terminal.
    fn focuses(&mut self, app: bool) {
        self.panes = panes(app);
        self.says(|report| report.focus = app.then_some(APP));
    }

    fn types(&mut self, names: &[&str]) {
        for name in names {
            self.window.app.key_pressed(&press(name), false).unwrap();
        }
    }

    /// Press a key and hold it for this many repeats.
    fn holds(&mut self, name: &str, repeats: usize) {
        self.types(&[name]);
        for _ in 0..repeats {
            self.window.app.key_pressed(&press(name), true).unwrap();
        }
    }

    /// Press the shortcuts for another zoom and a bookmark, and say which of them the window has
    /// done by now.
    fn shortcuts(&mut self) -> (bool, bool) {
        for key in ["+", "2"] {
            let app = &mut self.window.app;
            app.key_pressed(&shortcut(key), false).unwrap();
        }
        self.shortcuts_done()
    }

    fn shortcuts_done(&mut self) -> (bool, bool) {
        let app = &mut self.window.app;
        let zoomed = app.zoom != 1.0;
        app.zoom = 1.0;
        (zoomed, app.switch_notice.take().is_some())
    }

    fn pastes(&mut self) {
        self.window.app.set_clipboard("pasted".into());
        self.window.app.paste().unwrap();
    }

    fn event(&mut self, event: WindowEvent) {
        let app = &mut self.window.app;
        app.event(event, || panic!("the window exited")).unwrap();
    }

    fn move_to(&mut self, column: u32, row: u32) {
        let cell = self.window.app.cache.metrics();
        let origin = self.window.app.content_origin((0, 0));
        let middle = |cell: u32, size: u32, origin: i32| {
            (f64::from(cell) + 0.5) * f64::from(size) + f64::from(origin)
        };
        self.event(WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(
                middle(column, cell.width, origin.0),
                middle(row, cell.height, origin.1),
            ),
        });
    }

    fn button(&mut self, button: MouseButton, state: ElementState) {
        self.event(WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state,
            button,
        });
    }

    fn click(&mut self) {
        self.click_with(MouseButton::Left);
    }

    fn click_with(&mut self, button: MouseButton) {
        self.button(button, ElementState::Pressed);
        self.button(button, ElementState::Released);
    }

    /// Select text of the terminal and press the shortcut that copies it.
    fn copies(&mut self) {
        let app = &mut self.window.app;
        // A paste before it leaves this selection alone.
        app.paste_worker.selection += 1;
        app.selection.start(&app.state, 0, 0);
        app.selection.extend(0, 5);
        app.key_pressed(&shortcut("C"), false).unwrap();
    }

    fn has_copied(&self) -> bool {
        let text = self.window.app.get_clipboard();
        text.expect("the clipboard has text") != "pasted"
    }

    fn wheel(&mut self) {
        self.event(WindowEvent::MouseWheel {
            device_id: DeviceId::dummy(),
            delta: MouseScrollDelta::LineDelta(0.0, 1.0),
            phase: winit::event::TouchPhase::Moved,
        });
    }

    /// The input that the session got since the last call, and what it was asked.
    fn session(&mut self) -> Vec<String> {
        let marker = ClientToServerMsg::Action {
            action: Action::NoOp,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        };
        self.window.app.send(marker).unwrap();
        let mut got = Vec::new();
        loop {
            let pointer = |event: &MouseEvent| {
                let (column, row) = (event.position.column(), event.position.line());
                format!("{:?} {column},{row}", event.event_type)
            };
            got.push(match self.window.session.receive() {
                ClientToServerMsg::Action { action, .. } => match action {
                    Action::NoOp => return got,
                    Action::MouseEvent { event } => pointer(&event),
                    Action::FocusTerminalPaneWithId { pane_id, .. } => format!("focus {pane_id}"),
                    action => panic!("unexpected {action:?}"),
                },
                ClientToServerMsg::Mouse { event, .. } => pointer(&event),
                ClientToServerMsg::Key { key, .. } => format!("key {key}")
                    .replace('←', "Left")
                    .replace('→', "Right"),
                ClientToServerMsg::Text(text) => format!("text {text}"),
                ClientToServerMsg::Paste(text) => format!("paste {text}"),
                ClientToServerMsg::AppKeys { number, request } => {
                    assert!(number > self.asked, "{number} after {}", self.asked);
                    self.asked = number;
                    match request {
                        AppKeysRequest::Settle => "settle",
                        AppKeysRequest::Quote => "quote",
                        AppKeysRequest::Interrupt => "interrupt",
                    }
                    .to_owned()
                },
                ClientToServerMsg::AppPane(_) => "app pane".to_owned(),
                _ => continue,
            });
        }
    }

    /// The keys and buttons that the app got since the last call.
    fn app(&mut self) -> Vec<String> {
        let apps = self.window.app.pane_apps.running_mut().unwrap();
        apps.flush(Duration::from_secs(30));
        let mut got = Vec::new();
        while let Ok(request) = self.app.receive() {
            match request.expect("the window keeps the app") {
                Request::Key(key) => got.push(format!("key {key}")),
                Request::Input(Input::Button { pressed, .. }) => {
                    got.push(if pressed { "press" } else { "release" }.to_owned());
                },
                _ => {},
            }
        }
        got
    }

    #[track_caller]
    fn expect(&mut self, what: &str, session: &[&str], app: &[&str]) {
        assert_eq!(self.session(), session, "the session: {what}");
        assert_eq!(self.app(), app, "the app: {what}");
    }
}

#[test]
fn an_app_gets_every_key_that_yinz_does_not_take() {
    let mut desk = Desk::open(normal());
    desk.types(&["a", "A", "Ctrl c", "F5", "Alt x", "Enter", "漢"]);
    let keys = [
        "key a",
        "key A",
        "key Ctrl c",
        "key F5",
        "key Alt x",
        "key ENTER",
        "key 漢",
    ];
    desk.expect("keys for the app", &[], &keys);
    // Composed text, and a key that has it.
    desk.window.app.type_text("日本\r".into()).unwrap();
    desk.expect("text", &[], &["key 日", "key 本", "key ENTER"]);
    desk.types(&["Alt =", "b"]);
    desk.expect("a resize needs no wait", &["key Alt ="], &["key b"]);

    desk.focuses(false);
    desk.types(&["a", "Alt ="]);
    desk.window.app.type_text("日本".into()).unwrap();
    let keys = ["key a", "key Alt =", "text 日本"];
    desk.expect("the terminal has the focus", &keys, &[]);
}

/// A name or a search of Yinz takes text. Other modes take every key, and no text.
#[test]
fn modes_of_yinz_take_keys_and_text_as_the_server_says() {
    let mut desk = Desk::open(KeySet {
        others: OtherKeys::Text,
        text: true,
        ..KeySet::default()
    });
    desk.types(&["a", "B"]);
    desk.window.app.type_text("日本".into()).unwrap();
    desk.expect("a name", &["key a", "key B", "text 日本"], &[]);
    desk.types(&["Enter", "x"]);
    desk.expect("its end", &["key ENTER", "settle"], &[]);
    desk.says(|report| {
        report.keys = Some(KeySet {
            others: OtherKeys::Yinz,
            ..KeySet::default()
        });
    });
    desk.expect("another mode", &["key x", "settle"], &[]);
    desk.answers();
    desk.window.app.type_text("日本".into()).unwrap();
    desk.expect("text in a mode without any", &[], &["key 日", "key 本"]);
}

/// Everything that the user does after a key that can move the focus waits for the session, and
/// keeps its order.
#[test]
fn input_after_a_key_that_moves_the_focus_waits_and_keeps_its_order() {
    let mut desk = Desk::open(normal());
    desk.types(&["a", "Alt Left", "b"]);
    desk.window.app.set_clipboard("pasted".into());
    desk.window.app.paste().unwrap();
    desk.move_to(2, 2);
    desk.click();
    desk.types(&["c"]);
    desk.expect("before the answer", &["key Alt Left", "settle"], &["key a"]);
    // Something else changed on the screen.
    let report = desk.report.clone();
    desk.shows(&report);
    desk.expect("another frame", &[], &[]);
    desk.focuses(false);
    let mut got = desk.session();
    got.retain(|what| !what.starts_with("Motion"));
    let expected = [
        "key b",
        "paste pasted",
        "Press 2,2",
        "settle",
        "Release 2,2",
    ];
    assert_eq!(got, expected);
    desk.answers();
    desk.answers();
    // The release asked for another answer. The key came after that.
    let mut got = desk.session();
    if got == ["settle"] {
        desk.answers();
        got = desk.session();
    }
    assert_eq!(got, ["key c"]);

    desk.types(&["Alt Right", "d", "e"]);
    desk.expect("back to the app", &["key Alt Right", "settle"], &[]);
    desk.focuses(true);
    desk.types(&["f"]);
    desk.expect("in the app", &[], &["key d", "key e", "key f"]);
}

/// A shortcut can leave everything as it was. The hold ends all the same.
#[test]
fn an_answer_that_changes_nothing_ends_the_wait() {
    let mut desk = Desk::open(normal());
    desk.types(&["Alt Left", "a"]);
    desk.expect("the shortcut", &["key Alt Left", "settle"], &[]);
    let same = AppKeys {
        handled: desk.asked,
        same_keys: true,
        keys: None,
        ..desk.report.clone()
    };
    desk.shows(&same);
    desk.expect("the answer", &[], &["key a"]);
    desk.types(&["Alt Left", "b"]);
    desk.expect("the keys are still known", &["key Alt Left", "settle"], &[]);
}

/// The session says so when it cannot know yet who gets the keys.
#[test]
fn keys_wait_while_the_session_is_not_sure() {
    let mut desk = Desk::open(normal());
    desk.says(|report| report.unsettled = true);
    desk.types(&["a"]);
    desk.expect("not sure", &[], &[]);
    desk.says(|report| report.unsettled = false);
    desk.expect("sure", &[], &["key a"]);
}

#[test]
fn a_g_after_the_unlock_key_gives_the_app_one_ctrl_g_if_it_is_in_time() {
    for (answers_first, in_time) in [(false, true), (false, false), (true, true), (true, false)] {
        let what = format!("answers first: {answers_first}, in time: {in_time}");
        let mut desk = Desk::open(locked());
        desk.types(&["Ctrl g"]);
        desk.expect(&what, &["key Ctrl g", "settle"], &[]);
        if answers_first {
            desk.says(|report| report.keys.as_mut().unwrap().pair = true);
        }
        desk.types(&["g", "x"]);
        // The session hears of it at once, or the pair would be over.
        desk.expect(&what, &["quote"], &[]);
        let quote = desk.asked;
        if in_time {
            desk.says(|report| {
                report.keys = Some(locked());
                report.quoted = quote;
            });
            desk.expect(&what, &[], &["key Ctrl g", "key x"]);
        } else {
            desk.says(|report| report.keys = Some(normal()));
            desk.expect(&what, &[], &["key g", "key x"]);
        }
    }
}

/// The `g` came too late, and the focus has gone to another pane since.
#[test]
fn a_late_g_goes_where_the_focus_is() {
    let mut desk = Desk::open(locked());
    desk.types(&["Ctrl g", "g"]);
    desk.expect("the pair", &["key Ctrl g", "settle", "quote"], &[]);
    desk.report.keys = Some(normal());
    desk.focuses(false);
    desk.expect("in the terminal", &["key g"], &[]);
}

#[test]
fn another_key_ends_the_pair_without_its_name() {
    let mut desk = Desk::open(locked());
    desk.types(&["Ctrl g", "s", "g"]);
    desk.expect("the pair", &["key Ctrl g", "settle", "interrupt"], &[]);
    desk.says(|report| report.keys = Some(normal()));
    desk.expect("the keys of the app", &[], &["key s", "key g"]);

    // One that Yinz takes once the pair is over.
    desk.says(|report| report.keys = Some(locked()));
    desk.types(&["Ctrl g", "Ctrl p"]);
    desk.expect("the pair", &["key Ctrl g", "settle", "interrupt"], &[]);
    desk.says(|report| report.keys = Some(normal()));
    desk.expect("a key of Yinz", &["key Ctrl p", "settle"], &[]);
}

/// The session writes the `Ctrl+g` for a terminal itself.
#[test]
fn a_terminal_gets_its_quoted_ctrl_g_from_the_session() {
    let mut desk = Desk::open(locked());
    desk.focuses(false);
    desk.types(&["Ctrl g", "g", "x"]);
    let sent = ["key Ctrl g", "settle", "key g", "settle"];
    desk.expect("at once", &sent, &[]);
    desk.answers();
    desk.expect("the next key", &["key x"], &[]);
}

/// A key that the menu does not use closes it and is for the app.
#[test]
fn a_key_that_a_menu_does_not_use_closes_it_and_goes_to_the_app() {
    let mut desk = Desk::open(normal());
    desk.says(|report| report.menu = Some(MenuKeys::Ready));
    desk.types(&["j", "x"]);
    desk.expect("a key of the menu", &["key j", "settle"], &[]);
    desk.answers();
    desk.expect("another key", &["interrupt"], &["key x"]);
    desk.types(&["j"]);
    desk.expect("the menu can still be there", &[], &[]);
    desk.says(|report| report.menu = None);
    desk.expect("it is gone", &[], &["key j"]);
}

/// The window's shortcuts go by the mode that the client has when it is the key's turn.
#[test]
fn a_key_that_waited_is_a_shortcut_of_the_window_only_outside_locked_mode() {
    for (before, after, for_window) in [(locked(), normal(), true), (normal(), locked(), false)] {
        let mut desk = Desk::open(before);
        desk.types(&["Ctrl g"]);
        desk.window.app.key_pressed(&shortcut("+"), false).unwrap();
        desk.session();
        assert_eq!(desk.shortcuts_done(), (false, false), "{for_window}");
        desk.says(|report| report.keys = Some(after));
        let keys: &[_] = if for_window {
            &[]
        } else {
            &["key Ctrl Shift +"]
        };
        desk.expect("the shortcut", &[], keys);
        assert_eq!(desk.shortcuts_done(), (for_window, false));
    }
}

/// The app pastes with its own key. The session's host gets a paste only where it also gets what
/// the user types.
#[test]
fn a_paste_goes_to_the_session_only_if_the_app_does_not_have_the_focus() {
    let mut desk = Desk::open(normal());
    desk.pastes();
    desk.window.app.key_pressed(&shortcut("V"), false).unwrap();
    desk.expect("in the app", &[], &[]);
    desk.says(|report| {
        report.keys = Some(KeySet {
            others: OtherKeys::Text,
            text: true,
            ..KeySet::default()
        });
    });
    desk.pastes();
    desk.expect("in a name", &["paste pasted"], &[]);
    desk.report.keys = Some(normal());
    desk.focuses(false);
    desk.pastes();
    desk.expect("in the terminal", &["paste pasted"], &[]);

    // It goes by the focus that it has in its turn.
    for (key, app) in [("Alt Right", true), ("Alt Left", false)] {
        desk.types(&[key]);
        desk.pastes();
        let moved = format!("key {key}");
        desk.expect("a paste waits", &[&moved, "settle"], &[]);
        desk.focuses(app);
        let pasted: &[_] = if app { &[] } else { &["paste pasted"] };
        desk.expect("its turn", pasted, &[]);
    }
}

/// The session gets one repeat for each answer, and nothing more once the key is up.
#[test]
fn a_held_key_does_not_go_on_after_its_release() {
    let mut desk = Desk::open(scroll());
    desk.focuses(false);
    desk.holds("j", 30);
    desk.types(&["Ctrl s"]);
    desk.expect("the first", &["key j", "settle"], &[]);
    desk.answers();
    desk.expect("one repeat", &["key j", "settle"], &[]);
    desk.answers();
    desk.expect("the next key", &["key Ctrl s", "settle"], &[]);
    // Someone who types the same letter twice means it.
    desk.types(&["j", "j"]);
    for _ in 0..2 {
        desk.answers();
        desk.expect("each of them", &["key j", "settle"], &[]);
    }
    desk.answers();
    desk.expect("no more", &[], &[]);
}

/// Another window may still open the pane, or someone has closed it.
#[test]
fn nothing_waits_while_the_session_has_no_pane_for_the_app() {
    let mut desk = Desk::open(normal());
    desk.window.answer = Some(AppPanes {
        question: 1,
        apps: [(APP, AppPanePlace::Missing)].into(),
    });
    desk.report.keys = None;
    desk.focuses(false);
    desk.move_to(2, 2);
    desk.session();
    desk.click();
    desk.types(&["Alt Left", "a"]);
    desk.pastes();
    let sent = [
        "Press 2,2",
        "Release 2,2",
        "key Alt Left",
        "key a",
        "paste pasted",
    ];
    desk.expect("at once", &sent, &[]);

    // Its pane is there again.
    desk.window.answer.as_mut().unwrap().apps = [(
        APP,
        AppPanePlace::Visible {
            pane: 1,
            terminal: TerminalId::new(5),
        },
    )]
    .into();
    desk.report.keys = Some(normal());
    desk.answers();
    desk.click();
    desk.types(&["b"]);
    let sent = ["Press 2,2", "settle", "Release 2,2", "settle"];
    desk.expect("the focus can come to it", &sent, &[]);
}

/// A click moves the focus and locks nothing, so no app can get these shortcuts.
#[test]
fn shortcuts_of_the_window_do_not_wait_for_a_click() {
    let mut desk = Desk::open(normal());
    desk.focuses(false);
    desk.move_to(2, 2);
    desk.session();
    desk.click();
    assert_eq!(desk.shortcuts(), (true, true));
    desk.types(&["a"]);
    desk.session();
    desk.answers();
    desk.answers();
    desk.expect("the key waited", &["key a"], &[]);
    assert_eq!(desk.shortcuts_done(), (false, false), "only once");
}

#[test]
fn shortcuts_of_the_window_do_not_wait_for_a_silent_session() {
    for (keys, first) in [(normal(), "Ctrl p"), (locked(), "Ctrl g")] {
        let mut desk = Desk::open(keys);
        desk.types(&[first]);
        let asked = Instant::now();
        let sent = format!("key {first}");
        // The app may have to get them.
        assert_eq!(desk.shortcuts(), (false, false), "{first}");
        desk.session();
        desk.types(&["a"]);
        desk.session();
        let app = &mut desk.window.app;
        let wake = app.app_keys_wake().expect("a time to go on");
        assert!(wake <= asked + Duration::from_secs(2), "{first}");
        app.run_overdue_shortcuts(wake - Duration::from_secs(1))
            .unwrap();
        assert_eq!(desk.shortcuts_done(), (false, false), "{first}");
        desk.window.app.run_overdue_shortcuts(wake).unwrap();
        assert_eq!(desk.shortcuts_done(), (true, true), "{first}");
        // From now on they do not wait at all.
        let app = &mut desk.window.app;
        app.key_pressed_at(&shortcut("+"), false, wake).unwrap();
        assert_eq!(desk.shortcuts_done(), (true, false), "{first}");

        // What is for the session or the app still waits, and comes after the answer.
        desk.expect(&sent, &[], &[]);
        desk.says(|report| report.keys = Some(normal()));
        desk.expect(&sent, &[], &["key a"]);
        assert_eq!(desk.shortcuts_done(), (false, false), "{first}");
    }
}

/// A paste that waits takes what the clipboard has then, however long the session is silent.
#[test]
fn a_copy_does_not_overtake_a_paste() {
    let insert = keyboard::Press::new(Key::Named(NamedKey::Insert), ModifiersState::SHIFT);
    for key in [None, Some(shortcut("V")), Some(insert)] {
        let mut desk = Desk::open(normal());
        desk.focuses(false);
        desk.move_to(2, 2);
        desk.session();
        desk.window.app.set_clipboard("pasted".into());
        desk.click();
        match &key {
            Some(key) => desk.window.app.key_pressed(key, false).unwrap(),
            None => desk.click_with(MouseButton::Middle),
        }
        desk.copies();
        assert!(!desk.has_copied(), "at once: {key:?}");
        let app = &mut desk.window.app;
        let wake = app.app_keys_wake().expect("a time to go on");
        app.run_overdue_shortcuts(wake).unwrap();
        app.key_pressed_at(&shortcut("C"), false, wake).unwrap();
        assert!(!desk.has_copied(), "in a silent session: {key:?}");
        desk.session();
        desk.answers();
        desk.answers();
        let got = desk.session();
        assert_eq!(got.first().unwrap(), "paste pasted", "{key:?}");
        // The middle button was released before the copy.
        desk.answers();
        // A paste by key takes the selection that there is in its turn with it.
        assert_eq!(desk.has_copied(), key.is_none(), "{key:?}");
    }
}

#[test]
fn a_copy_does_not_wait_for_a_later_paste() {
    let mut desk = Desk::open(normal());
    desk.focuses(false);
    desk.window.app.set_clipboard("pasted".into());
    desk.types(&["Ctrl p"]);
    desk.copies();
    desk.window.app.key_pressed(&shortcut("V"), false).unwrap();
    assert!(!desk.has_copied(), "the key before it can lock the client");
    let app = &mut desk.window.app;
    let wake = app.app_keys_wake().expect("a time to go on");
    app.run_overdue_shortcuts(wake).unwrap();
    assert!(desk.has_copied());
}

/// A switch to another session would drop the paste.
#[test]
fn a_bookmark_waits_for_a_paste_unless_the_session_is_silent() {
    for silent in [false, true] {
        let mut desk = Desk::open(normal());
        desk.focuses(false);
        desk.move_to(2, 2);
        desk.session();
        desk.window.app.set_clipboard("pasted".into());
        desk.click();
        desk.click_with(MouseButton::Middle);
        assert_eq!(desk.shortcuts(), (true, false), "only the zoom");
        if silent {
            let app = &mut desk.window.app;
            let wake = app.app_keys_wake().expect("a time to go on");
            app.run_overdue_shortcuts(wake - Duration::from_secs(1))
                .unwrap();
            assert_eq!(desk.shortcuts_done(), (false, false), "too early");
            desk.window.app.run_overdue_shortcuts(wake).unwrap();
            assert_eq!(desk.shortcuts_done(), (false, true), "overdue");
        }
        desk.session();
        desk.answers();
        desk.answers();
        desk.expect("the paste", &["paste pasted", "Release 2,2", "settle"], &[]);
        assert_eq!(desk.shortcuts_done(), (false, false), "{silent}");
        desk.answers();
        assert_eq!(desk.shortcuts_done(), (false, !silent), "{silent}");
    }
}

#[test]
fn each_wait_that_is_too_long_for_all_input_is_reported() {
    let mut desk = Desk::open(normal());
    for _ in 0..2 {
        let reports = logged_during(log::Level::Warn, || {
            desk.types(&["Alt Left"]);
            for _ in 0..paste::MAX_HELD_INPUT + 2 {
                desk.types(&["a"]);
            }
        });
        let dropped = reports.iter().filter(|line| line.contains("was dropped"));
        assert_eq!(dropped.count(), 1, "{reports:?}");
        desk.session();
        desk.answers();
    }
}

/// The frame still shows the focus in the app. The click says that the user wants it there.
#[test]
fn a_click_on_an_app_that_has_lost_the_focus_brings_it_back() {
    let mut desk = Desk::open(normal());
    desk.move_to(15, 4);
    desk.click();
    desk.expect("with the focus", &[], &["press", "release"]);
    desk.types(&["Alt Left", "a"]);
    desk.click();
    desk.types(&["b"]);
    desk.expect("it can have left", &["key Alt Left", "settle"], &[]);
    desk.focuses(false);
    let sent = ["key a", "focus 5", "settle"];
    desk.expect("it has left", &sent, &[]);
    desk.focuses(true);
    desk.expect("it is back", &[], &["key b"]);

    desk.types(&["Alt Left"]);
    desk.click();
    desk.types(&["c"]);
    desk.expect("once more", &["key Alt Left", "settle"], &[]);
    desk.answers();
    desk.expect("it has stayed", &[], &["press", "release", "key c"]);
}

/// Each click and turn of the wheel can move the focus. One answer stands for many of them.
#[test]
fn the_pointer_asks_once_for_each_answer() {
    let mut desk = Desk::open(normal());
    desk.move_to(2, 2);
    desk.session();
    desk.answers();
    for _ in 0..20 {
        desk.wheel();
    }
    let sent = desk.session();
    assert_eq!(sent.iter().filter(|what| *what == "settle").count(), 1);
    assert_eq!(
        sent.iter().filter(|what| what.starts_with("Press")).count(),
        20
    );
    desk.answers();
    desk.expect("for the rest", &["settle"], &[]);
    desk.types(&["a"]);
    desk.expect("the key waits", &[], &[]);
    desk.answers();
    desk.expect("no more", &[], &["key a"]);

    // A key does not wait for two answers.
    desk.click();
    desk.types(&["b"]);
    let sent = ["Press 2,2", "settle", "Release 2,2", "settle"];
    desk.expect("a click and a key", &sent, &[]);
}

/// A pane can get the focus from the pointer alone.
#[test]
fn keys_wait_after_the_pointer_comes_to_another_pane_that_takes_the_focus() {
    let mut desk = Desk::open(normal());
    desk.move_to(2, 2);
    desk.types(&["a"]);
    desk.expect("no hover", &["Motion 2,2"], &["key a"]);
    desk.says(|report| report.hover = true);
    desk.move_to(3, 2);
    desk.types(&["b"]);
    desk.expect("hover", &["Motion 3,2", "settle"], &[]);
    desk.focuses(false);
    desk.move_to(4, 2);
    desk.types(&["c"]);
    desk.expect("the same pane", &["key b", "Motion 4,2", "key c"], &[]);
}

/// A plugin can move the focus after any key.
#[test]
fn keys_wait_after_each_one_for_a_plugin() {
    let mut desk = Desk::open(normal());
    desk.report.plugin = true;
    desk.focuses(false);
    desk.types(&["a", "b"]);
    desk.expect("the first", &["key a", "settle"], &[]);
    desk.report.plugin = false;
    desk.focuses(true);
    desk.expect("the second", &[], &["key b"]);
}

#[test]
fn what_waited_is_dropped_with_the_session() {
    let mut desk = Desk::open(normal());
    desk.move_to(15, 4);
    desk.button(MouseButton::Left, ElementState::Pressed);
    desk.types(&["Alt Left", "a"]);
    desk.button(MouseButton::Left, ElementState::Released);
    desk.expect("a button is down", &["key Alt Left", "settle"], &["press"]);
    // Another connection to the session, in which the app has the focus.
    desk.window.app.connection_id += 1;
    desk.window.app.follow_pane_apps();
    desk.expect(
        "the app hears of the release",
        &["app pane", "settle"],
        &["release"],
    );
    desk.types(&["b"]);
    desk.expect("the new session has not answered", &[], &[]);
    desk.answers();
    desk.expect("nothing from before", &[], &["key b"]);
}

/// The window is back in the session, and has not looked at its apps again.
#[test]
fn keys_right_after_a_reconnection_wait_for_its_answer() {
    let mut desk = Desk::open(normal());
    desk.window.app.connection_id += 1;
    desk.types(&["a"]);
    desk.expect("nothing was asked", &[], &[]);
    desk.window.app.follow_pane_apps();
    desk.expect("the question", &["app pane", "settle"], &[]);
    desk.answers();
    desk.expect("the answer", &[], &["key a"]);
}

/// An app that runs since before this change, a server from before it, and a server that has more
/// keys than fit in a report.
#[test]
fn without_support_all_keys_go_to_the_session() {
    let mut desk = Desk::with_greeting(normal(), POINTER_GREETING);
    desk.types(&["a", "Alt Left", "b"]);
    let keys = ["key a", "key Alt Left", "key b"];
    desk.expect("an older app", &keys, &[]);

    let mut desk = Desk::open(normal());
    desk.says(|report| report.keys = None);
    desk.types(&["a", "Alt Left", "b"]);
    desk.expect("no keys", &keys, &[]);

    let mut older = desk.window.agreement.clone();
    older.features &= !caps::APP_KEYS;
    desk.window.app.state.negotiate(older, None);
    let panes = desk.panes.clone();
    desk.window.show(&panes);
    desk.types(&["a", "Alt Left", "b"]);
    desk.move_to(15, 4);
    desk.click();
    desk.expect("an older server", &keys, &["press", "release"]);
    drop(desk.listener);
}

/// An accent belongs to the keys around it, also while they wait.
#[test]
fn text_that_is_composed_during_a_wait_keeps_its_place() {
    let mut desk = Desk::open(normal());
    desk.types(&["Alt Left", "a"]);
    let accent = keyboard::Press::new(Key::Dead(Some('´')), ModifiersState::empty());
    desk.window.app.key_pressed(&accent, false).unwrap();
    let mut composed = press("é");
    composed.text = Some("é".into());
    desk.window.app.key_pressed(&composed, false).unwrap();
    desk.types(&["b"]);
    desk.expect("the wait", &["key Alt Left", "settle"], &[]);
    desk.answers();
    desk.expect("in order", &[], &["key a", "key é", "key b"]);
}

/// The pane of a new app gets the focus.
#[test]
fn keys_wait_for_the_pane_of_a_new_app() {
    let mut desk = Desk::open(normal());
    desk.focuses(false);
    let running = &mut desk.window.app.detached_apps.running;
    running.get_mut(&APP).unwrap().pane = crate::window::detached_apps::Pane::Wanted;
    desk.window.app.follow_pane_apps();
    desk.types(&["a"]);
    // One for the pane, and one that asks where it is.
    let sent = ["app pane", "app pane", "settle"];
    desk.expect("the request", &sent, &[]);
    desk.focuses(true);
    desk.expect("the new app", &[], &["key a"]);
}
