//! What an app hears of the pointer. The test app says every event, and the test is its window.
use super::{test_app::*, *};
use crate::{Cursor, CursorIcon, Input, Modifiers, Unit};

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;
const MOVE_PATCH: u32 = 0x113;
const UNMAP: u32 = 0x114;
const NONE: Modifiers = Modifiers {
    shift: false,
    ctrl: false,
    alt: false,
    logo: false,
};

impl Peer {
    fn point(&self, input: Input) {
        self.ask(Request::Input(input));
    }

    fn motion(&self, x: f64, y: f64) {
        self.point(Input::Motion {
            x,
            y,
            modifiers: NONE,
        });
    }

    fn button(&self, button: u32, pressed: bool) {
        self.point(Input::Button {
            button,
            pressed,
            modifiers: NONE,
        });
    }

    fn click(&self, button: u32) {
        self.button(button, true);
        self.button(button, false);
    }

    /// The next cursor. Pictures in between are shown.
    fn cursor(&self, app: &mut Opened) -> Cursor {
        loop {
            match Update::read(self.packet(app)).unwrap() {
                Update::Cursor(cursor) => return cursor,
                Update::Picture(_) => self.ask(Request::Presented),
                update => panic!("{update:?} instead of a cursor"),
            }
        }
    }
}

/// What the app said about its pointer and the held keys.
fn heard() -> Vec<String> {
    let lines = log_lines().get();
    let said = |line: &String| {
        let line = line.strip_prefix("env: ")?;
        let pointer = line.strip_prefix("pointer: ");
        pointer
            .or_else(|| line.starts_with("holds").then_some(line))
            .map(str::to_owned)
    };
    lines.iter().filter_map(said).collect()
}

impl Opened {
    /// The app hears exactly this after what it heard before.
    fn hears(&mut self, expected: &[&str]) {
        self.wait_for(&format!("{expected:?}"), |_| {
            (heard().len() >= expected.len()).then_some(())
        });
        assert_eq!(heard(), expected);
        log_lines().lock().clear();
    }
}

fn open_recorder() -> (Opened, Peer) {
    let mut app = open_part("pointer");
    let window = Peer::connect(&mut app);
    window.show(1280, 720, true);
    app.wait_for_line("env: ready for the pointer");
    log_lines().lock().clear();
    (app, window)
}

/// Each test looks at every line of the log.
macro_rules! alone {
    () => {
        if reexec_test() {
            return;
        }
    };
}

#[test]
fn the_pointer_is_over_the_surface_that_the_picture_shows_there() {
    alone!();
    let (mut app, window) = open_recorder();
    // The picture leaves out the shadow.
    window.motion(100.5, 50.0);
    app.hears(&["enter window 110.5,60"]);
    window.motion(f64::from(DEAD_COLUMNS) - 0.5, 50.0);
    app.hears(&["leave window"]);
    window.motion(f64::from(DEAD_COLUMNS), 50.0);
    app.hears(&["enter window 15,60"]);
    window.motion(21.0, 11.0);
    app.hears(&["leave window", "enter patch 1,1"]);
    // The shadow is no part of the picture.
    window.motion(1281.0, 50.0);
    app.hears(&["leave patch"]);
    window.motion(22.0, 12.0);
    window.point(Input::Leave);
    app.hears(&["enter patch 2,2", "leave patch"]);
}

#[test]
fn a_press_keeps_the_pointer_until_the_last_release() {
    alone!();
    let (mut app, window) = open_recorder();
    window.motion(21.0, 11.0);
    window.button(LEFT, true);
    window.motion(-7.0, 800.0);
    window.button(RIGHT, true);
    window.button(LEFT, false);
    window.motion(100.0, 50.0);
    window.button(RIGHT, false);
    app.hears(&[
        "enter patch 1,1",
        "press 0x110",
        "motion -27,790",
        "press 0x111",
        "release 0x110",
        "motion 80,40",
        "release 0x111",
        "leave patch",
        "enter window 110,60",
    ]);
    // A release that belongs to no press, and a press whose release got lost.
    window.button(LEFT, false);
    window.button(LEFT, true);
    window.button(LEFT, true);
    window.button(LEFT, false);
    app.hears(&[
        "press 0x110",
        "release 0x110",
        "press 0x110",
        "release 0x110",
    ]);
    // Where the app takes no pointer, a drag into it is not the app's either.
    window.motion(1.0, 50.0);
    window.button(LEFT, true);
    window.motion(100.0, 50.0);
    window.button(LEFT, false);
    app.hears(&["leave window", "enter window 110,60"]);
}

#[test]
fn the_wheel_and_the_held_keys_reach_an_app_without_the_keyboard() {
    alone!();
    let (mut app, window) = open_recorder();
    let ctrl = Modifiers { ctrl: true, ..NONE };
    window.point(Input::Motion {
        x: 100.0,
        y: 50.0,
        modifiers: ctrl,
    });
    let wheel = |x, y, unit, ended, modifiers| {
        window.point(Input::Wheel {
            x,
            y,
            unit,
            ended,
            modifiers,
        });
    };
    wheel(0.0, 2.0, Unit::Lines, false, ctrl);
    wheel(-1.5, 3.25, Unit::Pixels, false, NONE);
    wheel(0.0, 0.0, Unit::Pixels, true, NONE);
    window.point(Input::Button {
        button: LEFT,
        pressed: true,
        modifiers: Modifiers {
            shift: true,
            alt: true,
            logo: true,
            ..NONE
        },
    });
    window.point(Input::Leave);
    app.hears(&[
        "holds 4",
        "enter window 110,60",
        "steps y 2, scroll y 30",
        "holds 0",
        "scroll x -1.5, scroll y 3.25",
        "stop x, stop y",
        "holds 73",
        "press 0x110",
        "motion 110,60, leave window",
        "holds 0",
    ]);
    assert!(!log_lines()
        .get()
        .iter()
        .any(|line| line.contains("has the keyboard")));
}

#[test]
fn the_window_gets_the_cursor_of_the_app() {
    alone!();
    let (mut app, window) = open_recorder();
    window.motion(100.0, 50.0);
    let arrow = Cursor::Named(CursorIcon::Default);
    assert_eq!(window.cursor(&mut app), arrow);
    window.click(LEFT);
    assert_eq!(window.cursor(&mut app), Cursor::Named(CursorIcon::Text));
    window.click(RIGHT);
    let Cursor::Drawn { picture, hotspot } = window.cursor(&mut app) else {
        panic!("the cursor is a picture");
    };
    // One pixel for each unit, as for the window.
    let side = |side: usize| side / CURSOR_SCALE as usize;
    assert_eq!(
        (picture.width(), picture.height()),
        (side(CURSOR_SIDES.0), side(CURSOR_SIDES.1))
    );
    assert!(picture.pixels().iter().all(|pixel| *pixel == PATCH));
    let (x, y) = CURSOR_HOTSPOT;
    assert_eq!(hotspot, (x as usize, y as usize));
    window.click(MIDDLE);
    assert_eq!(window.cursor(&mut app), Cursor::Hidden);

    // The next visit starts over, and the window gets even the cursor that it had last.
    window.point(Input::Leave);
    window.motion(100.0, 50.0);
    assert_eq!(window.cursor(&mut app), arrow);
    window.click(MIDDLE);
    assert_eq!(window.cursor(&mut app), Cursor::Hidden);
}

#[test]
fn surfaces_that_move_below_a_still_pointer_are_noticed() {
    alone!();
    let (mut app, window) = open_recorder();
    window.motion(21.0, 11.0);
    window.click(MOVE_PATCH);
    app.hears(&[
        "enter patch 1,1",
        "press 0x113",
        "release 0x113",
        "leave patch",
        "enter window 31,21",
    ]);
    window.click(UNMAP);
    app.hears(&["press 0x114", "release 0x114", "leave window"]);
}

#[test]
fn only_the_window_with_the_app_moves_the_pointer() {
    alone!();
    let (mut app, first) = open_recorder();
    let second = Peer::connect(&mut app);
    second.show(1280, 720, false);
    first.motion(100.0, 50.0);
    first.button(LEFT, true);
    second.motion(300.0, 50.0);
    second.button(LEFT, false);
    app.hears(&["enter window 110,60", "press 0x110"]);

    // The press ends with the visit, and the app hears of no release.
    second.ask(Request::Take);
    app.hears(&["motion 110,60, leave window"]);
    first.motion(110.0, 50.0);
    first.button(LEFT, false);
    second.motion(300.0, 50.0);
    second.button(LEFT, true);
    app.hears(&["enter window 310,60", "press 0x110"]);

    second.ask(Request::Hide);
    app.hears(&["motion 310,60, leave window"]);
    // The first window has the app again.
    second.button(LEFT, false);
    first.motion(100.0, 50.0);
    first.click(LEFT);
    app.hears(&["enter window 110,60", "press 0x110", "release 0x110"]);
    first.button(RIGHT, true);
    app.hears(&["press 0x111"]);
    drop(first);
    app.hears(&["motion 110,60, leave window"]);
}

#[test]
fn a_busy_app_keeps_its_connection_and_every_click() {
    alone!();
    let sockets = tempfile::tempdir().unwrap();
    let go_on = tempfile::NamedTempFile::new().unwrap();
    let mut args = part_args("busy").to_vec();
    args.insert(0, format!("{GO_ON}={}", go_on.path().display()));
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut app = open_in("env", &args, sockets);
    let window = Peer::connect(&mut app);
    window.show(1280, 720, true);
    app.wait_for_line("env: ready for the pointer");
    window.motion(100.0, 50.0);
    app.wait_for_line("env: busy");
    log_lines().lock().clear();
    // Wayland would end the connection after a few hundred of them.
    for count in 0..20_000 {
        while !wire::keeps_up(&window.0) {
            app.session.dispatch(Some(Duration::ZERO)).unwrap();
        }
        window.motion(f64::from(count % 1000) + 10.0, 300.0);
        if count % 4_000 == 0 {
            window.click(LEFT);
        }
    }
    window.motion(200.0, 60.0);
    std::fs::write(go_on.path(), "now").unwrap();
    app.wait_for("the last position", |_| {
        (heard().last().map(String::as_str) == Some("motion 210,70")).then_some(())
    });
    let heard = heard();
    let count = |event: &str| heard.iter().filter(|line| *line == event).count();
    assert_eq!((count("press 0x110"), count("release 0x110")), (5, 5));
    assert!(heard.len() < 2_000, "{} events", heard.len());
    assert_eq!(app.session.status(), None, "the app still runs");
}
