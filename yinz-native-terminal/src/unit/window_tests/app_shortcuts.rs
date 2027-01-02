//! Who handles the window's shortcuts: the window, or the app in the focused pane while the client
//! is in Locked mode (#1401).
use super::*;
use yinz_types::structured_render::{PaneGrid, PaneGrids, PaneMetrics};

/// What a key did.
#[derive(Debug, PartialEq)]
enum Did {
    /// The session got these messages, which are keys.
    Key(ClientToServerMsg),
    Paste(String),
    Copy,
    Zoom,
    TextSize,
    Bookmark,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum For {
    App,
    Window,
}

const CONTROL: ModifiersState = ModifiersState::CONTROL.union(ModifiersState::SHIFT);
const SUPER: ModifiersState = ModifiersState::SUPER;
const ALT: ModifiersState = ModifiersState::ALT;
const CLIPBOARD: &str = "from the clipboard";

/// Not the normal zoom, so that the key for that changes it too.
const ZOOM: f32 = 1.25;

/// Every shortcut that the window has in a pane.
fn shortcuts() -> Vec<(Key, ModifiersState, Did)> {
    let paste = || Did::Paste(CLIPBOARD.into());
    let character = |key: &str| Key::Character(key.into());
    let mut shortcuts = vec![
        (Key::Named(NamedKey::Insert), ModifiersState::SHIFT, paste()),
        (character("V"), CONTROL, paste()),
        (character("v"), SUPER, paste()),
        (character("C"), CONTROL, Did::Copy),
        (character("c"), SUPER, Did::Copy),
        // No number is free or used in a window that has no bookmarks yet.
        (character("2"), CONTROL, Did::Bookmark),
        (character("2"), CONTROL | ALT, Did::Bookmark),
        (character("B"), CONTROL, Did::Bookmark),
    ];
    for modifiers in [CONTROL, SUPER] {
        for key in ["+", "=", "-", "_", "0", ")"] {
            shortcuts.push((character(key), modifiers, Did::Zoom));
            shortcuts.push((character(key), modifiers | ALT, Did::TextSize));
        }
    }
    shortcuts
}

/// A window of 30 by 9 cells with an app in one of its panes.
struct Desk {
    window: Window,
    app: Link,
    _listener: Listener,
}

/// The app's pane over another one. One of them has the focus.
fn panes(app_focused: bool) -> Vec<(Option<[u8; 12]>, PaneRect)> {
    let focus = |focused| if focused { PANE_FOCUSED } else { 0 };
    vec![
        (Some(OTHER), area(0, 0, 30, 9, focus(!app_focused))),
        (
            Some(PANE),
            area(10, 3, 10, 3, PANE_FLOATING | focus(app_focused)),
        ),
    ]
}

impl Desk {
    /// The app is connected and has not drawn yet.
    fn open() -> Self {
        let mut window = Window::open();
        window.size = (30, 9);
        let listener = Listener::new(&window.app);
        window.show(&panes(true));
        let (app, _) = listener.asked();
        Self::with((window, listener, app), &panes(true))
    }

    fn with((mut window, listener, app): (Window, Listener, Link), panes: Panes<'_>) -> Self {
        assert_ne!(window.agreement.features & caps::LOCKED_MODE, 0);
        // This server makes no attachment generation, without which the window offers no text sizes.
        window.agreement.features |= caps::PANE_GRIDS;
        let agreement = window.agreement.clone();
        window.app.state.negotiate(agreement, None);
        let mut desk = Self {
            window,
            app,
            _listener: listener,
        };
        desk.show(panes, None);
        desk
    }

    fn draw(&mut self) {
        let view = self.window.view(10, 3, true);
        self.app.draw((view.width, view.height), COLOR);
        self.window.receive();
        assert_eq!(self.window.pictures().len(), 1);
    }

    /// Show these panes, with a text size for each that is no popup.
    fn show(&mut self, panes: Panes<'_>, locked: Option<bool>) {
        self.show_with_headers(panes, &[], locked);
    }

    fn show_with_headers(&mut self, panes: Panes<'_>, headers: &[u16], locked: Option<bool>) {
        let next = self.window.frames + 1;
        let grids = PaneGrids {
            // Panes in other places need another epoch.
            metrics: PaneMetrics {
                epoch: next,
                revision: next,
                ..self.window.app.measured_metrics()
            },
            panes: (1..)
                .zip(panes)
                .map(|(token, (_, pane))| {
                    if pane.flags & PANE_POPUP != 0 {
                        return PaneGrid::default();
                    }
                    PaneGrid {
                        token,
                        changeable: true,
                        ..Default::default()
                    }
                })
                .collect(),
        };
        self.window.show_with(panes, headers, |frame| {
            frame.push_pane_grids(&grids);
            if let Some(locked) = locked {
                frame.push_locked(locked);
            }
        });
    }

    /// Press a key while text is selected and other text is in the clipboard.
    fn press(&mut self, press: &keyboard::Press) -> Vec<Did> {
        let app = &mut self.window.app;
        app.set_clipboard(CLIPBOARD.into());
        app.selection.start(&app.state, 0, 0);
        app.selection.extend(0, 5);
        // The fonts stay as they are, or the app's picture would not fit its pane.
        app.zoom = ZOOM;
        app.key_pressed(press, false).unwrap();
        app.action(Action::NoOp).unwrap();
        let mut did = Vec::new();
        loop {
            did.push(match self.window.session.receive() {
                ClientToServerMsg::Action {
                    action: Action::NoOp,
                    ..
                } => break,
                message @ (ClientToServerMsg::Key { .. } | ClientToServerMsg::Text(_)) => {
                    Did::Key(message)
                },
                ClientToServerMsg::Paste(text) => Did::Paste(text),
                ClientToServerMsg::PaneTextSize(_) => Did::TextSize,
                _ => continue,
            });
        }
        let app = &mut self.window.app;
        if app.zoom != ZOOM {
            did.push(Did::Zoom);
        }
        app.change_scale(1.0, app.scale).unwrap();
        if app.switch_notice.take().is_some() {
            did.push(Did::Bookmark);
        }
        if app.clipboard.lock().unwrap().get().as_deref() != Some(CLIPBOARD) {
            did.push(Did::Copy);
        }
        did
    }

    /// Who gets each of the shortcuts. In a popup, which has no text size, those keys zoom.
    #[track_caller]
    fn expect(&mut self, who: For, popup: bool, what: &str) {
        for (key, modifiers, does) in shortcuts() {
            let press = keyboard::Press::new(key, modifiers);
            let expected = match (who, does) {
                (For::App, _) => Did::Key(keyboard::key_message(&press).unwrap()),
                (For::Window, Did::TextSize) if popup => Did::Zoom,
                (For::Window, does) => does,
            };
            assert_eq!(self.press(&press), [expected], "{what}: {press:?}");
        }
        // This is no shortcut of the window.
        let press = keyboard::Press::new(Key::Character("X".into()), CONTROL);
        let key = keyboard::key_message(&press).unwrap();
        assert_eq!(self.press(&press), [Did::Key(key)], "{what}");
    }
}

#[test]
fn an_app_gets_the_shortcuts_only_in_locked_mode_and_with_the_focus() {
    use For::{App, Window};
    let mut desk = Desk::open();
    desk.draw();
    let app = panes(true);
    let terminal = panes(false);
    // The palette, over a part of the app and over all of it. It leaves no other pane the focus.
    let palette = |x, y, cols, rows| {
        let mut panes = panes(false);
        panes[0].1.flags &= !PANE_FOCUSED;
        let popup = area(x, y, cols, rows, PANE_POPUP | PANE_FOCUSED);
        panes.push((None, popup));
        panes
    };
    let (part, all) = (palette(12, 4, 4, 2), palette(5, 1, 20, 7));
    // A right-click menu of another pane. The app's pane keeps the focus.
    let mut menu = app.clone();
    menu.push((None, area(0, 0, 5, 2, PANE_POPUP)));
    for (what, panes, who) in [
        ("the app", &app, App),
        ("another pane", &terminal, Window),
        ("a popup over a part of the app", &part, Window),
        ("a popup over the app", &all, Window),
        ("a menu", &menu, App),
    ] {
        let popup = [&part, &all].contains(&panes);
        for (locked, who) in [
            (Some(true), who),
            // A frame that says nothing leaves the mode as it was.
            (None, who),
            (Some(false), Window),
            (None, Window),
        ] {
            desk.show(panes, locked);
            desk.expect(who, popup, &format!("{what}, {locked:?}"));
        }
    }
}

/// The session has only a placeholder for the app.
#[test]
fn an_app_of_this_computer_gets_the_shortcuts_in_a_remote_session() {
    let panes = |app_focused| -> Vec<_> {
        let panes = panes(app_focused).into_iter();
        panes.map(|(_, pane)| (None, pane)).collect()
    };
    for (app_focused, locked, who) in [
        (true, true, For::App),
        (true, false, For::Window),
        (false, true, For::Window),
    ] {
        // A window of its own, as the session can have a bookmark after the keys.
        let (window, listener, app, _) = Window::with_placeholder(&panes(true), GREETING);
        let mut desk = Desk::with((window, listener, app), &panes(true));
        desk.draw();
        desk.show(&panes(app_focused), Some(locked));
        let what = format!("the app has the focus: {app_focused}, locked: {locked}");
        desk.expect(who, false, &what);
    }
}

/// Until the window draws the app, the pane shows only the app's name.
#[test]
fn an_app_that_is_not_on_the_screen_gets_no_shortcut() {
    let mut desk = Desk::open();
    desk.show(&panes(true), Some(true));
    desk.expect(For::Window, false, "before its first picture");
    desk.draw();
    desk.expect(For::App, false, "with a picture");
    // A subtitle takes rows of the pane, where no app is drawn.
    desk.show_with_headers(&panes(true), &[1], None);
    assert!(desk.window.pictures().is_empty());
    desk.expect(For::Window, false, "in a pane with a subtitle");
}

/// A server that does not report the mode may be in any.
#[test]
fn an_older_server_leaves_the_shortcuts_with_the_window() {
    let mut desk = Desk::open();
    let mut older = desk.window.agreement.clone();
    older.features &= !caps::LOCKED_MODE;
    desk.show(&panes(true), Some(true));
    desk.window.app.state.negotiate(older, None);
    desk.show(&panes(true), None);
    desk.draw();
    desk.expect(For::Window, false, "an older server");
}

/// `Esc` closes a notice of the window before the app gets it.
#[test]
fn the_keys_of_a_notice_stay_with_the_window() {
    let mut desk = Desk::open();
    desk.show(&panes(true), Some(true));
    desk.draw();
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    desk.window.app.switch_notice = Some("a notice".into());
    assert_eq!(desk.press(&escape), []);
    assert_eq!(desk.window.app.switch_notice, None);
    let key = keyboard::key_message(&escape).unwrap();
    assert_eq!(desk.press(&escape), [Did::Key(key)]);
}
