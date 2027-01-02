//! Who gets the pointer: the session or an app in a pane (#1397). Each step of a test looks at
//! what reached both of them.
use super::*;
use crate::window::app_pointer::straight_rgba;
use winit::{dpi::PhysicalPosition, event::DeviceId, event::TouchPhase};
use yinz_display::{Cursor, CursorIcon};

const LEFT: MouseButton = MouseButton::Left;
const RIGHT: MouseButton = MouseButton::Right;
const MIDDLE: MouseButton = MouseButton::Middle;

/// A window of 30 by 9 cells with an app that records what it gets.
struct Desk {
    window: Window,
    app: Link,
    listener: Listener,
    /// The size of the app's pane in pixels.
    size: (u32, u32),
}

#[derive(Debug, Clone, Copy)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    Corner,
}

/// The app's pane in the middle, over another pane. Its cells start at column 10 and row 3.
fn middle(flags: u8) -> [(Option<[u8; 12]>, PaneRect); 2] {
    [
        (Some(OTHER), area(0, 0, 30, 9, PANE_FOCUSED & !flags)),
        (Some(PANE), area(10, 3, 10, 3, PANE_FLOATING | flags)),
    ]
}

/// The palette, or another popup that has the keyboard.
fn popup(x: u16, y: u16, cols: u16, rows: u16) -> (Option<[u8; 12]>, PaneRect) {
    (None, area(x, y, cols, rows, PANE_POPUP | PANE_FOCUSED))
}

fn modifiers(held: ModifiersState) -> String {
    let names = [
        (held.shift_key(), "shift+"),
        (held.control_key(), "ctrl+"),
        (held.alt_key(), "alt+"),
        (held.super_key(), "logo+"),
    ];
    names
        .iter()
        .filter(|(held, _)| *held)
        .map(|(_, name)| *name)
        .collect()
}

impl Desk {
    fn open(panes: Panes<'_>) -> Self {
        Self::with_greeting(panes, POINTER_GREETING)
    }

    fn with_greeting(panes: Panes<'_>, greeting: &[u8]) -> Self {
        let mut window = Window::open();
        window.size = (30, 9);
        let listener = Listener::new(&window.app);
        window.show(panes);
        let (app, asked) = listener.asked_after(greeting);
        let Request::Show(view) = asked else {
            panic!("expected the pane's size, got {asked:?}");
        };
        let mut desk = Self {
            window,
            app,
            listener,
            size: (view.width, view.height),
        };
        desk.expect("the start", &[], &[]);
        desk
    }

    fn event(&mut self, event: WindowEvent) {
        let app = &mut self.window.app;
        app.event(event, || panic!("the window exited")).unwrap();
    }

    fn point_at(&mut self, x: f64, y: f64) {
        self.event(WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(x, y),
        });
    }

    /// Move the pointer to the middle of this cell of the window.
    fn move_to(&mut self, col: i32, row: i32) {
        let cell = self.window.app.cache.metrics();
        let origin = self.window.app.content_origin((0, 0));
        let middle = |cell: i32, size: u32, origin: i32| {
            (f64::from(cell) + 0.5) * f64::from(size) + f64::from(origin)
        };
        self.point_at(
            middle(col, cell.width, origin.0),
            middle(row, cell.height, origin.1),
        );
    }

    /// Move the pointer into the window's margin, just past this edge of the grid.
    fn move_beside(&mut self, side: Edge) {
        let cell = self.window.app.cache.metrics();
        let origin = self.window.app.content_origin((0, 0));
        let (cols, rows) = self.window.size;
        let width = f64::from(cell.width) * cols as f64;
        let height = f64::from(cell.height) * rows as f64;
        let (x, y) = match side {
            Edge::Left => (-2.0, height / 2.0),
            Edge::Right => (width + 2.0, height / 2.0),
            Edge::Top => (width / 2.0, -2.0),
            Edge::Bottom => (width / 2.0, height + 2.0),
            Edge::Corner => (width + 2.0, height + 2.0),
        };
        self.point_at(x + f64::from(origin.0), y + f64::from(origin.1));
    }

    fn button(&mut self, button: MouseButton, state: ElementState) {
        self.event(WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state,
            button,
        });
    }

    fn press(&mut self, button: MouseButton) {
        self.button(button, ElementState::Pressed);
    }

    fn release(&mut self, button: MouseButton) {
        self.button(button, ElementState::Released);
    }

    fn click(&mut self, button: MouseButton) {
        self.press(button);
        self.release(button);
    }

    fn wheel(&mut self, delta: MouseScrollDelta) {
        self.event(WindowEvent::MouseWheel {
            device_id: DeviceId::dummy(),
            delta,
            phase: TouchPhase::Moved,
        });
    }

    fn hold(&mut self, held: ModifiersState) {
        self.event(WindowEvent::ModifiersChanged(held.into()));
    }

    fn enter(&mut self) {
        self.event(WindowEvent::CursorEntered {
            device_id: DeviceId::dummy(),
        });
    }

    fn leave(&mut self) {
        self.event(WindowEvent::CursorLeft {
            device_id: DeviceId::dummy(),
        });
    }

    fn mouse_mode(&mut self, enabled: bool) {
        let message = ServerToClientMsg::SetMouseMode { enabled };
        self.window.session.message(&mut self.window.app, message);
    }

    /// What the session got since the last call, without anything that is not the pointer's.
    fn session(&mut self) -> Vec<String> {
        self.window.app.action(Action::NoOp).unwrap();
        let mut got = Vec::new();
        loop {
            let event = match self.window.session.receive() {
                ClientToServerMsg::Action { action, .. } => match action {
                    Action::NoOp => return got,
                    Action::MouseEvent { event } => event,
                    Action::FocusTerminalPaneWithId { pane_id, .. } => {
                        got.push(format!("focus {pane_id}"));
                        continue;
                    },
                    action => panic!("unexpected {action:?}"),
                },
                ClientToServerMsg::Mouse { event, .. } => event,
                ClientToServerMsg::PointerLeft => {
                    got.push("left".into());
                    continue;
                },
                message @ (ClientToServerMsg::PaneMouse(_)
                | ClientToServerMsg::PixelMotion(_)
                | ClientToServerMsg::PaneTextSize(_)
                | ClientToServerMsg::Key { .. }) => panic!("unexpected {message:?}"),
                _ => continue,
            };
            let mut held = ModifiersState::empty();
            held.set(ModifiersState::SHIFT, event.shift);
            held.set(ModifiersState::CONTROL, event.ctrl);
            held.set(ModifiersState::ALT, event.alt);
            let what = [
                (event.left, "left "),
                (event.right, "right "),
                (event.middle, "middle "),
                (event.wheel_up, "up "),
                (event.wheel_down, "down "),
            ];
            let what: String = what
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, name)| *name)
                .collect();
            let kind = match event.event_type {
                MouseEventType::Press => "press",
                MouseEventType::Release => "release",
                MouseEventType::Motion => "move",
            };
            let (col, row) = (event.position.column(), event.position.line());
            got.push(format!("{}{kind} {what}{col},{row}", modifiers(held)));
        }
    }

    /// What the app got since the last call. Positions are in cells from its corner.
    fn app(&mut self) -> Vec<String> {
        // The app hears of this picture after all that was sent before.
        self.app.draw(self.size, COLOR);
        self.window.receive();
        self.window.present(false);
        let cell = self.window.app.cache.metrics();
        let mut got = Vec::new();
        loop {
            let input = match self
                .app
                .request()
                .unwrap_or_else(|| panic!("no window after {got:?}"))
            {
                Request::Input(input) => input,
                Request::Presented => return got,
                Request::Show(_) | Request::Take => continue,
                Request::Hide => {
                    got.push("hide".into());
                    return got;
                },
                other => panic!("unexpected {other:?}"),
            };
            let name = |held: Modifiers| {
                let mut state = ModifiersState::empty();
                state.set(ModifiersState::SHIFT, held.shift);
                state.set(ModifiersState::CONTROL, held.ctrl);
                state.set(ModifiersState::ALT, held.alt);
                state.set(ModifiersState::SUPER, held.logo);
                modifiers(state)
            };
            got.push(match input {
                Input::Motion { x, y, modifiers } => format!(
                    "{}move {},{}",
                    name(modifiers),
                    (x / f64::from(cell.width)).floor(),
                    (y / f64::from(cell.height)).floor()
                ),
                Input::Button {
                    button,
                    pressed,
                    modifiers,
                } => {
                    let kind = if pressed { "press" } else { "release" };
                    format!("{}{kind} {button:#x}", name(modifiers))
                },
                Input::Wheel {
                    x,
                    y,
                    unit,
                    ended,
                    modifiers,
                } => {
                    format!("{}wheel {x},{y} {unit:?} {ended}", name(modifiers))
                },
                Input::Leave => "leave".into(),
            });
        }
    }

    #[track_caller]
    fn expect(&mut self, what: &str, session: &[&str], app: &[&str]) {
        assert_eq!(self.session(), session, "the session: {what}");
        assert_eq!(self.app(), app, "the app: {what}");
    }

    /// The same for an app that is not in the frame, which gets no request after these.
    #[track_caller]
    fn expect_hidden(&mut self, what: &str, session: &[&str], app: &[&str]) {
        assert_eq!(self.session(), session, "the session: {what}");
        let got = std::iter::from_fn(|| match self.app.request() {
            Some(Request::Hide) => None,
            request => Some(format!("{request:?}")),
        });
        assert_eq!(got.collect::<Vec<_>>(), app, "the app: {what}");
    }

    fn send_cursor(&mut self, kind: u8, numbers: [u32; 3], memory: Option<&OwnedFd>) {
        let mut message = vec![kind];
        message.extend(numbers.map(u32::to_le_bytes).as_flattened());
        self.app.send(&message, memory).unwrap();
        self.window.receive();
    }

    fn cursor(&self) -> Option<&Cursor> {
        self.window
            .app
            .app_pointer
            .cursor()
            .map(|(_, cursor)| cursor)
    }
}

#[test]
fn the_first_click_on_an_app_only_focuses_its_pane() {
    let mut desk = Desk::open(&middle(0));
    desk.move_to(15, 4);
    desk.expect("the pane gets hover", &["move 15,4"], &[]);
    desk.click(LEFT);
    desk.expect("the first click", &["focus 5"], &[]);
    // The frame with the new focus is not here yet.
    desk.click(LEFT);
    desk.expect("a double click", &["focus 5"], &[]);
    desk.wheel(MouseScrollDelta::LineDelta(0.0, 3.0));
    desk.expect("the wheel", &[], &[]);
    for button in [RIGHT, MIDDLE, MouseButton::Back] {
        desk.click(button);
        desk.expect(&format!("{button:?}"), &["focus 5"], &[]);
    }
    for held in [
        ModifiersState::CONTROL,
        ModifiersState::SHIFT,
        ModifiersState::ALT,
    ] {
        desk.hold(held);
        desk.click(LEFT);
        desk.expect(&format!("{held:?}"), &["focus 5"], &[]);
        assert!(!desk.window.app.has_local_selection());
    }
    desk.hold(ModifiersState::empty());
    desk.mouse_mode(false);
    desk.click(LEFT);
    desk.press(LEFT);
    desk.move_to(17, 5);
    desk.release(LEFT);
    desk.expect("without mouse mode", &["focus 5", "focus 5"], &[]);
    assert!(!desk.window.app.has_local_selection());
    desk.mouse_mode(true);

    // The focus comes while the button is down. That press is not the app's.
    desk.press(LEFT);
    desk.window.show(&middle(PANE_FOCUSED));
    desk.move_to(16, 4);
    desk.expect("the rest of the first click", &["focus 5"], &[]);
    desk.release(LEFT);
    desk.expect("the app gets the pointer", &["left"], &["move 6,1"]);
    desk.click(LEFT);
    desk.expect("the second click", &[], &["press 0x110", "release 0x110"]);
}

#[test]
fn a_drag_stays_with_the_side_that_it_started_on() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    for (col, row) in [(5, 4), (25, 4), (15, 1), (15, 7)] {
        let edge = format!("across the edge to {col},{row}");
        let outside = format!("{col},{row}");
        let from_app = format!("move {},{}", col - 10, row - 3);
        desk.move_to(15, 4);
        desk.press(LEFT);
        desk.expect(&edge, &["left"], &["move 5,1", "press 0x110"]);
        desk.move_to(col, row);
        desk.press(RIGHT);
        desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
        desk.release(LEFT);
        desk.expect(
            &edge,
            &[],
            &[
                &from_app,
                "press 0x111",
                "wheel 0,-1 Lines false",
                "release 0x110",
            ],
        );
        desk.release(RIGHT);
        desk.expect(&edge, &[], &["release 0x111", "leave"]);

        desk.move_to(col, row);
        desk.press(LEFT);
        desk.move_to(15, 4);
        // A further button over the app is nobody's. So is the wheel.
        desk.press(RIGHT);
        desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
        desk.release(RIGHT);
        desk.expect(
            &edge,
            &[
                &format!("move {outside}"),
                &format!("press left {outside}"),
                "move left 15,4",
            ],
            &[],
        );
        desk.release(LEFT);
        desk.expect(&edge, &["release left 15,4", "left"], &["move 5,1"]);
        desk.move_to(col, row);
        desk.expect(&edge, &[&format!("move {outside}")], &["leave"]);
        // The next round starts with a report from another cell.
        desk.move_to(0, 0);
        desk.expect(&edge, &["move 0,0"], &[]);
    }
}

#[test]
fn what_covers_an_app_gets_the_pointer() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    let [below, app] = middle(PANE_FOCUSED);
    let toast = (None, area(16, 3, 10, 2, PANE_POPUP));
    desk.window.show(&[below, app, toast]);
    desk.move_to(17, 4);
    desk.click(LEFT);
    desk.expect(
        "a notification leaves the app its focus",
        &["move 17,4", "press left 17,4", "release left 17,4"],
        &[],
    );
    desk.move_to(12, 4);
    desk.press(LEFT);
    desk.expect("beside it", &["left"], &["move 2,1", "press 0x110"]);

    // The palette opens below the pointer while the button is down.
    desk.window.show(&[below, app, popup(5, 2, 10, 5)]);
    desk.move_to(13, 4);
    desk.release(LEFT);
    desk.expect(
        "a cover during a press",
        &[],
        &["move 3,1", "release 0x110", "leave"],
    );
    desk.click(LEFT);
    desk.expect(
        "on the palette",
        &["press left 13,4", "release left 13,4"],
        &[],
    );
    desk.move_to(18, 4);
    desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
    desk.hold(ModifiersState::CONTROL);
    desk.click(RIGHT);
    desk.click(RIGHT);
    desk.hold(ModifiersState::empty());
    desk.expect(
        "beside the palette, which one plain click closes",
        &["move 18,4", "press left 18,4", "release left 18,4"],
        &[],
    );
    desk.window.show(&[below, app]);
    desk.expect("the palette is closed", &["left"], &["move 8,1"]);

    // It opens in the same place again.
    desk.window.show(&[below, app, popup(5, 2, 10, 5)]);
    desk.expect("open again", &[], &["leave"]);
    desk.click(LEFT);
    desk.expect(
        "one more click",
        &["press left 18,4", "release left 18,4"],
        &[],
    );
    desk.window.show(&[below, app]);
    desk.expect("closed again", &["left"], &["move 8,1"]);

    // Something that covers all of the app does not end a press either.
    desk.press(LEFT);
    desk.window.show(&[below, app, popup(0, 0, 30, 9)]);
    desk.move_to(11, 3);
    desk.release(LEFT);
    desk.expect(
        "a full cover",
        &[],
        &["press 0x110", "move 1,0", "release 0x110", "leave"],
    );
}

#[test]
fn an_app_that_is_hidden_during_a_press_loses_the_pointer() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(15, 4);
    desk.press(LEFT);
    desk.expect("held", &["left"], &["move 5,1", "press 0x110"]);
    // Another tab.
    desk.window
        .show(&[(Some(OTHER), area(0, 0, 30, 9, PANE_FOCUSED))]);
    desk.move_to(16, 4);
    desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
    let leave = format!("{:?}", Some(Request::Input(Input::Leave)));
    desk.expect_hidden("its tab is gone", &[], &[&leave]);
    desk.window.show(&middle(PANE_FOCUSED));
    desk.move_to(17, 4);
    desk.release(LEFT);
    desk.expect("nobody gets the rest", &["left"], &["move 7,1"]);

    desk.press(LEFT);
    desk.expect("held again", &[], &["press 0x110"]);
    // The app shows nothing any more.
    desk.app.withdraw();
    desk.window.receive();
    desk.move_to(18, 4);
    desk.release(LEFT);
    desk.move_to(19, 4);
    assert_eq!(desk.session(), ["move 19,4"]);
    assert_eq!(desk.app.request(), Some(Request::Input(Input::Leave)));
}

#[test]
fn an_app_with_another_connection_gets_no_rest_of_a_press() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(15, 4);
    desk.press(LEFT);
    desk.expect("held", &["left"], &["move 5,1", "press 0x110"]);
    let (next, _) = {
        // `yinz open` was replaced.
        let Desk {
            window,
            app,
            listener,
            ..
        } = &mut desk;
        let gone = std::mem::replace(app, Link(fs::File::open("/dev/null").unwrap().into()));
        drop(gone);
        window.receive();
        // The window looks for apps again when the user comes back to it.
        for focused in [false, true] {
            window.app.set_focused(focused).unwrap();
            window.app.follow_pane_apps();
        }
        listener.asked_after(POINTER_GREETING)
    };
    desk.app = next;
    desk.move_to(16, 4);
    desk.expect("still held", &[], &[]);
    desk.release(LEFT);
    desk.click(LEFT);
    desk.expect(
        "a new press",
        &["left"],
        &["move 6,1", "press 0x110", "release 0x110"],
    );
}

#[test]
fn an_app_gets_buttons_wheel_and_modifiers_as_they_are() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(15, 4);
    desk.expect("it comes", &["left"], &["move 5,1"]);
    desk.hold(ModifiersState::SHIFT);
    desk.click(LEFT);
    desk.expect(
        "shift",
        &[],
        &["shift+move 5,1", "shift+press 0x110", "shift+release 0x110"],
    );
    assert!(!desk.window.app.has_local_selection());
    desk.hold(ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER);
    desk.wheel(MouseScrollDelta::LineDelta(1.0, -0.5));
    desk.click(LEFT);
    desk.expect(
        "the others",
        &[],
        &[
            "ctrl+alt+logo+move 5,1",
            "ctrl+alt+logo+wheel -1,0.5 Lines false",
            "ctrl+alt+logo+press 0x110",
            "ctrl+alt+logo+release 0x110",
        ],
    );
    desk.hold(ModifiersState::empty());
    for (button, code) in [
        (MIDDLE, "0x112"),
        (MouseButton::Back, "0x113"),
        (MouseButton::Forward, "0x114"),
        (MouseButton::Other(0x115), "0x115"),
    ] {
        desk.app();
        desk.click(button);
        desk.expect(
            code,
            &[],
            &[&format!("press {code}"), &format!("release {code}")],
        );
    }
    // X11 has other numbers for these.
    desk.window.app.x11 = true;
    desk.click(MouseButton::Other(10));
    desk.expect("an X11 button", &[], &[]);
    desk.window.app.x11 = false;
    desk.event(WindowEvent::MouseWheel {
        device_id: DeviceId::dummy(),
        delta: MouseScrollDelta::PixelDelta(PhysicalPosition::new(-2.5, 8.0)),
        phase: TouchPhase::Ended,
    });
    desk.expect("a touchpad", &[], &["wheel 2.5,-8 Pixels true"]);

    // The place is exact, from the corner of the pane.
    let cell = desk.window.app.cache.metrics();
    let origin = desk.window.app.content_origin((0, 0));
    let corner = (
        f64::from(origin.0) + f64::from(10 * cell.width),
        f64::from(origin.1) + f64::from(3 * cell.height),
    );
    desk.point_at(corner.0 + 7.25, corner.1);
    let motion = Input::Motion {
        x: 7.25,
        y: 0.0,
        modifiers: Modifiers::default(),
    };
    assert_eq!(desk.app.request(), Some(Request::Input(motion)));
    desk.point_at(corner.0 - 0.25, corner.1);
    desk.expect("one step to the left", &["move 9,3"], &["leave"]);
}

/// The session scrolls on after a flick until an app is where the pointer is.
#[test]
fn an_app_ends_scroll_momentum() {
    let swipe = |desk: &mut Desk, start: Instant| {
        let height = f64::from(desk.window.app.cache.metrics().height);
        for (at, phase, lines) in [
            (0, TouchPhase::Started, 2.0),
            (10, TouchPhase::Moved, 2.0),
            (20, TouchPhase::Ended, 0.0),
        ] {
            let app = &mut desk.window.app;
            if phase == TouchPhase::Ended {
                // What a frame that scrolled the pane says.
                let target = app.scroll_target();
                app.momentum.note_frame(target, true);
            }
            let event = WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, lines * height)),
                phase,
            };
            let now = start + Duration::from_millis(at);
            app.event_at(event, now, || panic!("the window exited"))
                .unwrap();
        }
        desk.window.app.momentum.is_gliding()
    };
    let start = Instant::now();
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(15, 4);
    assert!(!swipe(&mut desk, start), "a swipe over an app");

    desk.move_to(5, 4);
    assert!(swipe(&mut desk, start));
    desk.move_to(15, 4);
    assert!(!desk.window.app.momentum.is_gliding(), "a move to the app");

    // The app comes to a pointer that stands still, whether or not its pane has the focus.
    for flags in [PANE_FOCUSED, 0] {
        desk.window
            .show(&[(Some(OTHER), area(0, 0, 30, 9, PANE_FOCUSED))]);
        assert!(swipe(&mut desk, start));
        desk.window.show(&middle(flags));
        let app = &mut desk.window.app;
        app.advance_momentum(start + Duration::from_millis(60))
            .unwrap();
        assert!(!app.momentum.is_gliding(), "{flags}");
    }
}

#[test]
fn the_pointer_leaves_the_side_that_has_it() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(5, 4);
    desk.leave();
    desk.expect("from the session", &["move 5,4", "left"], &[]);
    desk.move_to(15, 4);
    desk.leave();
    desk.window.app.follow_pane_apps();
    desk.expect("from the app", &["left"], &["move 5,1", "leave"]);

    // Wayland sends no release after this, and X11 does.
    desk.move_to(15, 4);
    desk.press(LEFT);
    desk.leave();
    desk.move_to(16, 4);
    desk.expect(
        "a press on Wayland",
        &["left", "left"],
        &["move 5,1", "press 0x110", "leave", "move 6,1"],
    );
    desk.window.app.x11 = true;
    desk.press(LEFT);
    desk.leave();
    desk.move_to(31, 4);
    desk.release(LEFT);
    desk.expect(
        "a press on X11",
        &[],
        &["press 0x110", "move 21,1", "release 0x110", "leave"],
    );
}

#[test]
fn a_pointer_that_comes_back_elsewhere_is_not_on_the_app_first() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.move_to(15, 4);
    desk.leave();
    desk.expect("it left from the app", &["left"], &["move 5,1", "leave"]);
    desk.enter();
    desk.window.app.follow_pane_apps();
    desk.expect("it has not said where it is", &[], &[]);
    desk.move_to(5, 4);
    desk.expect("over the other pane", &["move 5,4"], &[]);
    desk.leave();
    desk.enter();
    desk.move_to(15, 4);
    desk.expect("over the app", &["left", "left"], &["move 5,1"]);
}

/// The session has the pointer in the nearest cell there, which is on the hidden text.
#[test]
fn a_click_in_the_margin_beside_an_app_does_not_reach_its_text() {
    let whole = |flags| [(Some(PANE), area(0, 0, 30, 9, flags))];
    let mut desk = Desk::open(&whole(PANE_FOCUSED));
    for (edge, cell) in [
        (Edge::Left, "0,4"),
        (Edge::Right, "29,4"),
        (Edge::Top, "15,0"),
        (Edge::Bottom, "15,8"),
        (Edge::Corner, "29,8"),
    ] {
        let what = format!("{edge:?}");
        desk.window.show(&whole(PANE_FOCUSED));
        desk.move_to(15, 4);
        desk.expect(&what, &["left"], &["move 15,4"]);
        desk.move_beside(edge);
        desk.expect(&what, &[&format!("move {cell}")], &["leave"]);
        for button in [LEFT, RIGHT, MIDDLE] {
            desk.click(button);
        }
        desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
        desk.hold(ModifiersState::SHIFT);
        desk.click(LEFT);
        desk.hold(ModifiersState::empty());
        desk.expect(&what, &[], &[]);
        assert!(!desk.window.app.has_local_selection());

        // A press there is not the app's later either.
        desk.press(LEFT);
        desk.move_to(15, 4);
        desk.expect(&what, &[], &[]);
        desk.release(LEFT);
        desk.expect(&what, &["left"], &["move 15,4"]);

        desk.window.show(&whole(0));
        desk.move_beside(edge);
        desk.click(RIGHT);
        desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
        desk.expect(&what, &[&format!("move {cell}"), "focus 4"], &["leave"]);
    }

    // Beside another pane, or something that covers the app there, the session gets it.
    let other = (Some(OTHER), area(0, 0, 20, 9, 0));
    let app = (Some(PANE), area(20, 0, 10, 9, PANE_FOCUSED));
    let toast = (None, area(25, 3, 5, 3, PANE_POPUP));
    let mut desk = Desk::open(&[other, app]);
    desk.move_beside(Edge::Bottom);
    desk.click(RIGHT);
    desk.expect(
        "beside the other pane",
        &["move 15,8", "press right 15,8", "release right 15,8"],
        &[],
    );
    desk.window.show(&[other, app, toast]);
    desk.move_beside(Edge::Right);
    desk.click(LEFT);
    desk.expect(
        "beside a notification",
        &["move 29,4", "press left 29,4", "release left 29,4"],
        &[],
    );
    // A click beside an open menu closes it, here as well.
    desk.window.show(&[other, app, popup(5, 2, 10, 5)]);
    desk.click(RIGHT);
    desk.expect(
        "with a menu open",
        &["press left 29,4", "release left 29,4"],
        &[],
    );
}

/// The desktop can take the pointer away during a press, and then no release comes.
#[test]
fn a_click_in_an_app_ends_a_press_that_the_session_still_has() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    for (button, name, code) in [(LEFT, "left", "0x110"), (RIGHT, "right", "0x111")] {
        desk.window.show(&middle(PANE_FOCUSED));
        desk.move_to(5, 4);
        desk.press(button);
        desk.leave();
        desk.move_to(15, 4);
        desk.expect(
            name,
            &["move 5,4", &format!("press {name} 5,4"), "left", "left"],
            &["move 5,1"],
        );
        desk.click(button);
        desk.expect(
            name,
            &[&format!("release {name} 5,4"), "left"],
            &[&format!("press {code}"), &format!("release {code}")],
        );
        desk.move_to(5, 5);
        desk.expect(name, &["move 5,5"], &["leave"]);

        // The click that only focuses the app ends it too.
        desk.press(button);
        desk.leave();
        desk.window.show(&middle(0));
        desk.move_to(15, 4);
        desk.click(button);
        desk.move_to(5, 5);
        desk.expect(
            name,
            &[
                &format!("press {name} 5,5"),
                "left",
                &format!("move {name} 15,4"),
                &format!("release {name} 15,4"),
                "focus 5",
                "move 5,5",
            ],
            &[],
        );
    }

    // A local selection does not go on, and the session knows nothing of its press.
    desk.window.show(&middle(PANE_FOCUSED));
    desk.hold(ModifiersState::SHIFT);
    desk.move_to(0, 1);
    desk.press(LEFT);
    desk.move_to(3, 1);
    desk.leave();
    desk.hold(ModifiersState::empty());
    let selected = desk.window.app.selected_text();
    assert_eq!(selected.as_deref(), Some("MMMM"));
    desk.move_to(15, 4);
    desk.session();
    desk.app();
    desk.click(LEFT);
    desk.move_to(8, 1);
    desk.expect(
        "after a local selection",
        &["move 8,1"],
        &["press 0x110", "release 0x110", "leave"],
    );
    assert_eq!(desk.window.app.selected_text(), selected);
}

#[test]
fn the_text_behind_an_app_is_not_selected() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    let text = |desk: &Desk| desk.window.app.selected_text();
    let row = "M".repeat(30);
    let beside = format!("{}{}{}", "M".repeat(10), " ".repeat(10), "M".repeat(10));
    for mouse_mode in [false, true] {
        desk.mouse_mode(mouse_mode);
        desk.hold(if mouse_mode {
            ModifiersState::SHIFT
        } else {
            ModifiersState::empty()
        });
        desk.move_to(0, 2);
        desk.press(LEFT);
        desk.move_to(14, 4);
        desk.release(LEFT);
        assert_eq!(
            text(&desk).unwrap(),
            format!("{row}\n{beside}\n{}", "M".repeat(10))
        );
        desk.move_to(0, 2);
        desk.press(LEFT);
        desk.move_to(29, 4);
        desk.release(LEFT);
        assert_eq!(text(&desk).unwrap(), format!("{row}\n{beside}\n{beside}"));
    }
    // What was selected before the app came is hidden too, and comes back with the text.
    desk.app.withdraw();
    desk.window.receive();
    assert_eq!(text(&desk).unwrap(), format!("{row}\n{row}\n{row}"));
}

#[test]
fn a_selection_ends_where_an_app_came_over_it() {
    let mut window = Window::open();
    window.size = (30, 9);
    let listener = Listener::new(&window.app);
    window.show(&middle(PANE_FOCUSED));
    let (app, _) = listener.asked_after(POINTER_GREETING);
    let size = window.view(10, 3, true);
    let mut desk = Desk {
        window,
        app,
        listener,
        size: (size.width, size.height),
    };
    desk.move_to(11, 4);
    desk.press(LEFT);
    desk.move_to(13, 4);
    assert!(desk.app().is_empty());
    desk.move_to(18, 4);
    desk.move_to(25, 4);
    desk.move_to(15, 4);
    desk.release(LEFT);
    desk.expect(
        "the session's drag",
        &[
            "move 11,4",
            "press left 11,4",
            "move left 13,4",
            "release left 13,4",
            "left",
        ],
        &["move 5,1"],
    );
}

/// An app of an older `yinz open` cannot read what the pointer does.
#[test]
fn an_app_without_pointer_input_stays_visible() {
    let mut desk = Desk::with_greeting(&middle(PANE_FOCUSED), GREETING);
    assert_eq!(desk.window.pictures().len(), 1);
    desk.move_to(15, 4);
    desk.click(LEFT);
    desk.wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
    desk.hold(ModifiersState::CONTROL);
    desk.click(LEFT);
    desk.hold(ModifiersState::empty());
    desk.move_to(5, 4);
    desk.expect("over an older app", &["left", "move 5,4"], &[]);
    desk.window.show(&middle(0));
    desk.move_to(15, 4);
    desk.click(LEFT);
    desk.expect("without the focus", &["move 15,4", "focus 5"], &[]);
}

#[test]
fn the_cursor_of_an_app_is_there_only_with_the_pointer() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    desk.send_cursor(5, [0; 3], None);
    assert_eq!(desk.cursor(), None, "the pointer is elsewhere");
    desk.move_to(15, 4);
    assert_eq!(desk.cursor(), None, "the app has not said anything");
    desk.send_cursor(5, [0; 3], None);
    assert_eq!(desk.cursor(), Some(&Cursor::Hidden));
    desk.send_cursor(4, [0; 3], None);
    assert!(matches!(desk.cursor(), Some(Cursor::Named(_))));
    // A name that only a later version knows.
    desk.send_cursor(4, [1000, 0, 0], None);
    assert_eq!(desk.cursor(), Some(&Cursor::Named(CursorIcon::Default)));
    let memory = memfd_create(
        "test-cursor",
        MFdFlags::MFD_ALLOW_SEALING | MFdFlags::MFD_CLOEXEC,
    )
    .unwrap();
    let pixels = [0xff10_2030_u32, 0x8040_2000];
    fs::File::from(memory.try_clone().unwrap())
        .write_all(pixels.map(u32::to_ne_bytes).as_flattened())
        .unwrap();
    fcntl(&memory, FcntlArg::F_ADD_SEALS(SealFlag::F_SEAL_SHRINK)).unwrap();
    desk.send_cursor(6, [2 | 1 << 16, 1, 0], Some(&memory));
    let Some(Cursor::Drawn { picture, hotspot }) = desk.cursor() else {
        panic!("expected a drawn cursor, got {:?}", desk.cursor());
    };
    assert_eq!((picture.pixels(), *hotspot), (&pixels[..], (1, 0)));
    desk.move_to(5, 4);
    assert_eq!(desk.cursor(), None, "the window's own cursor is back");
    desk.move_to(15, 4);
    assert_eq!(desk.cursor(), None, "the app chooses again");
}

#[test]
fn a_drawn_cursor_loses_its_premultiplied_colours() {
    let pixels = [0xff10_2030, 0x8040_2000, 0x0000_0000, 0x10ff_0000];
    let straight = [
        [0x10, 0x20, 0x30, 0xff],
        [0x80, 0x40, 0x00, 0x80],
        [0, 0, 0, 0],
        [0xff, 0, 0, 0x10],
    ];
    assert_eq!(straight_rgba(&pixels), straight.as_flattened());
}

/// This window has no pane grids, so it knows its panes by their supervisors and places.
#[test]
fn what_is_left_of_a_scroll_never_passes_an_app_or_moves_another_pane() {
    let mut desk = Desk::open(&middle(PANE_FOCUSED));
    let cell = f64::from(desk.window.app.cache.metrics().height);
    let part = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, cell * 0.75));
    desk.move_to(5, 4);
    desk.wheel(part);
    desk.wheel(part);
    desk.expect("one pane", &["move 5,4", "press up 5,4"], &[]);

    desk.move_to(6, 4);
    desk.move_to(15, 4);
    desk.expect("the app", &["move 6,4", "left"], &["move 5,1"]);
    desk.move_to(6, 4);
    desk.wheel(part);
    desk.expect("back from the app", &["move 6,4"], &["leave"]);

    // Another tab has a pane in the same place.
    desk.window.show(&[(None, area(0, 0, 30, 9, PANE_FOCUSED))]);
    desk.wheel(part);
    assert_eq!(desk.session(), [""; 0]);
    desk.wheel(part);
    assert_eq!(desk.session(), ["press up 6,4"]);
}

/// The app of a remote session, which is only a placeholder there.
#[test]
fn app_pane_of_a_remote_session_takes_the_pointer() {
    use yinz_types::{
        app_pane::AppPaneId,
        structured_render::{AppPanePlace, AppPanes},
    };
    let mut window = Window::open();
    window.size = (30, 9);
    window.app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    window.app.args.session_name = Some("main".into());
    let (_, listener) = Listener::recorded(&window.app, 1, Some("host"), "main");
    let place = AppPanePlace::Visible {
        pane: 1,
        terminal: TerminalId::new(5),
    };
    window.answer = Some(AppPanes {
        question: 0,
        apps: [(AppPaneId::new(1), place)].into(),
    });
    // The other pane has an app on the other computer.
    let middle = |flags| middle(flags).map(|(_, pane)| (None, pane));
    window.show(&middle(0));
    let app = until("the app's connection", || {
        let link = listener.accept().ok()?;
        link.send(POINTER_GREETING, None).is_ok().then_some(link)
    });
    window.receive();
    window.app.follow_pane_apps();
    let Some(Request::Show(view)) = app.request() else {
        panic!("expected the pane's size");
    };
    let mut desk = Desk {
        window,
        app,
        listener,
        size: (view.width, view.height),
    };
    desk.expect("the start", &[], &[]);
    desk.move_to(15, 4);
    desk.expect("the pane gets hover", &["move 15,4"], &[]);
    desk.click(LEFT);
    desk.expect("the first click", &["focus 5"], &[]);
    desk.window.show(&middle(PANE_FOCUSED));
    desk.expect("the app gets the pointer", &["left"], &["move 5,1"]);
    desk.click(LEFT);
    desk.expect("the second click", &[], &["press 0x110", "release 0x110"]);
}
