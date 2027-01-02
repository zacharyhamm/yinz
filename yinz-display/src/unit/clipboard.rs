//! The clipboard that an app shares with a desktop. The test is the desktop and everybody else on
//! it, and the app says what it can paste and what it pasted.
use super::{
    desktop::{types, Desktop, Protocol},
    keyboard::Typist,
    test_app::{copied_text, image, pasted, IMAGE_TYPE, TEXT_TYPES},
    *,
};
use std::{io::Read, thread::JoinHandle};

/// More copies than fit into a connection that nobody reads.
const MANY: u32 = 400;

struct Case {
    typist: Typist,
    desktop: Desktop,
    go_on: tempfile::NamedTempFile,
}

/// Open the app with the clipboard of the desktop at `socket`.
fn open_app(socket: Option<&Path>) -> (Opened, tempfile::NamedTempFile) {
    let go_on = tempfile::NamedTempFile::new().unwrap();
    let mut args = part_args("clipboard").to_vec();
    args.insert(0, format!("{GO_ON}={}", go_on.path().display()));
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let app = open_sharing("env", &args, tempfile::tempdir().unwrap(), socket);
    (app, go_on)
}

/// Take the log up to this line of the app, if it is there.
fn take_line(line: &str) -> Option<Vec<String>> {
    let line = format!("env: {line}");
    let mut lines = log_lines().lock();
    let at = lines.iter().position(|logged| *logged == line)?;
    Some(lines.drain(..=at).collect())
}

fn can_paste(copy: u32) -> String {
    format!("can paste {}", types(copy).join(" "))
}

fn can_paste_own() -> String {
    format!("can paste {}", TEXT_TYPES.join(" "))
}

fn pasted_own(copy: u32) -> String {
    pasted(TEXT_TYPES[0], copied_text(copy).as_bytes())
}

impl Typist {
    /// Run the display until the app has said this, and return what it said before.
    fn says(&mut self, line: &str) -> Vec<String> {
        self.app.wait_for(line, |_| take_line(line))
    }

    /// The app has handled everything that it was sent, and the display what the app then asked
    /// for, as both do one thing after the other.
    fn catches_up(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        for _ in 0..2 {
            self.types("m");
            lines.extend(self.says("up m"));
        }
        lines
    }
}

impl Case {
    fn new(protocol: Protocol) -> Self {
        let desktop = Desktop::new(protocol);
        let (app, go_on) = open_app(Some(&desktop.socket()));
        Self {
            typist: Typist::focused_in(app),
            desktop,
            go_on,
        }
    }

    /// An app that the desktop has answered.
    fn connected(protocol: Protocol) -> Self {
        let mut case = Self::new(protocol);
        case.desktop.copy(0);
        case.says(&can_paste(0));
        case
    }

    /// Run the desktop and the display until `done` returns something.
    fn until<T>(&mut self, what: &str, mut done: impl FnMut(&mut Desktop) -> Option<T>) -> T {
        let desktop = &mut self.desktop;
        let deadline = Instant::now() + default_timeout();
        loop {
            desktop.turn();
            if let Some(result) = done(desktop) {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; log {:#?}",
                log_lines().get()
            );
            let session = &mut self.typist.app.session;
            session.dispatch(Some(Duration::from_millis(5))).unwrap();
        }
    }

    fn says(&mut self, line: &str) -> Vec<String> {
        self.until(line, |_| take_line(line))
    }

    /// The app pastes this copy of another program, which answers with `content`.
    fn pastes(&mut self, copy: u32, content: &[u8]) {
        self.typist.types("v");
        self.until("the app to paste", |desktop| {
            (!desktop.seen.pastes.is_empty()).then_some(())
        });
        self.desktop.answer(copy, content);
        self.says(&pasted(&types(copy)[0], content));
    }

    /// Another program reads the app's copy to its end.
    fn reads(&mut self, mime_type: &str) -> Vec<u8> {
        let mut content = self.desktop.paste(mime_type);
        let reader: JoinHandle<Vec<u8>> = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            content.read_to_end(&mut bytes).unwrap();
            bytes
        });
        self.until("the app's copy", |_| reader.is_finished().then_some(()));
        reader.join().unwrap()
    }

    /// Wait until the app has copied this often.
    fn copies(&mut self, count: usize) {
        self.until("the app's copy", |desktop| {
            (desktop.seen.copies.len() >= count).then_some(())
        });
    }

    /// Wait until the app, its display and the desktop have nothing more to say to each other. Each
    /// round hands on everything that the one before led to, so a loop would never get there.
    fn is_idle(&mut self) {
        let mut quiet = 0;
        for _ in 0..20 {
            let said = self.typist.catches_up();
            let about = |line: &String| line.contains("paste") || line.contains("clipboard");
            let busy = self.desktop.turn() > 0 || self.desktop.is_asked();
            quiet = if busy || said.iter().any(about) {
                0
            } else {
                quiet + 1
            };
            if quiet == 3 {
                return;
            }
        }
        panic!("the clipboard is never idle: {:#?}", log_lines().get());
    }
}

#[test]
fn text_and_images_pass_both_ways_unchanged() {
    alone!();
    for protocol in [Protocol::Ext, Protocol::Wlr, Protocol::Both] {
        let mut case = Case::new(protocol);
        // This was there before the app.
        case.desktop.copy(1);
        case.says(&can_paste(1));
        case.pastes(1, "copied elsewhere ✓".as_bytes());
        case.desktop.copy(2);
        case.says(&can_paste(2));
        case.pastes(2, &image());
        case.pastes(2, b"");

        case.typist.types("c");
        case.copies(1);
        let used = match protocol {
            Protocol::Wlr => Protocol::Wlr,
            _ => Protocol::Ext,
        };
        let types = TEXT_TYPES.map(str::to_owned).to_vec();
        assert_eq!(case.desktop.seen.copies, [(used, types)]);
        assert_eq!(case.reads(TEXT_TYPES[1]), copied_text(1).into_bytes());
        // The app itself reads its own copy, without the desktop.
        case.typist.types("v");
        case.says(&pasted_own(1));
        case.typist.types("i");
        case.copies(2);
        assert_eq!(case.desktop.seen.copies[1].1, [IMAGE_TYPE]);
        assert!(case.reads(IMAGE_TYPE) == image());
        case.is_idle();
    }
}

/// The app hears of a copy only with the focus, and before any key that could paste it. What the
/// user selects elsewhere with the mouse is no copy.
#[test]
fn the_app_has_the_clipboard_together_with_the_keyboard() {
    alone!();
    let mut case = Case::connected(Protocol::Both);
    case.typist.window.show(64, 48, false);
    case.says("loses the keyboard");
    case.desktop.copy(1);
    case.desktop.copy_primary(7);
    case.typist.window.show(64, 48, true);
    let before = case.says("has the keyboard");
    assert!(
        before.contains(&format!("env: {}", can_paste(1))),
        "{before:?}"
    );
    case.desktop.copy_primary(8);
    case.is_idle();
    case.pastes(1, b"text");
}

#[test]
fn a_cleared_copy_is_withdrawn() {
    alone!();
    let mut case = Case::connected(Protocol::Both);
    for (at, key) in ["x", "d"].into_iter().enumerate() {
        case.typist.types("c");
        case.copies(at + 1);
        assert!(case.desktop.seen.current.is_some());
        case.typist.types(key);
        case.until("an empty clipboard", |desktop| {
            desktop.seen.current.is_none().then_some(())
        });
        case.says("can paste nothing");
        case.is_idle();
    }

    // Another program's copy stays.
    case.typist.types("c");
    case.copies(3);
    case.desktop.copy(1);
    case.says("lost the clipboard");
    case.typist.types("d");
    case.is_idle();
    case.pastes(1, b"text");
    case.desktop.clear();
    case.says("can paste nothing");

    // An app that ends takes its copy with it.
    case.typist.types("c");
    case.copies(4);
    case.typist.app.session.close();
    case.until("the app's end", |desktop| {
        desktop.seen.current.is_none().then_some(())
    });
}

/// Take the log up to the reason why the app shares nothing, if it is there.
fn take_reason(reason: &str) -> Option<()> {
    let line = format!("env has a clipboard of its own{reason}");
    let mut lines = log_lines().lock();
    let at = lines.iter().position(|logged| logged.starts_with(&line))?;
    lines.drain(..=at);
    Some(())
}

/// The app works as without a desktop, and the log says why it shares nothing.
#[test]
fn an_app_without_a_desktop_has_a_clipboard_of_its_own() {
    alone!();
    let works = |app: &mut Typist, copy: u32| {
        app.types("c");
        app.says(&can_paste_own());
        app.types("v");
        app.says(&pasted_own(copy));
    };
    let sockets = tempfile::tempdir().unwrap();
    let missing = sockets.path().join("missing");
    for (socket, reason) in [
        (None, ", as WAYLAND_DISPLAY names no desktop"),
        (Some(&*missing), ": connect to "),
    ] {
        let (app, _go_on) = open_app(socket);
        take_reason(reason).expect(reason);
        works(&mut Typist::focused_in(app), 1);
    }

    let neither = ": the desktop has neither ext-data-control-v1 nor wlr-data-control-unstable-v1";
    for (protocol, reason) in [
        (Protocol::Neither, neither),
        (Protocol::NoSeat, ": the desktop has no seat"),
    ] {
        let mut case = Case::new(protocol);
        case.until(reason, |_| take_reason(reason));
        works(&mut case.typist, 1);
    }

    // The desktop ends. What was copied there is gone, and what the app copied is not.
    for own in [false, true] {
        let mut case = Case::connected(Protocol::Both);
        if own {
            case.typist.types("c");
            case.copies(1);
            case.says(&can_paste_own());
        }
        let Case {
            mut typist,
            desktop,
            ..
        } = case;
        drop(desktop);
        let reason = ": the desktop is gone";
        typist.app.wait_for(reason, |_| take_reason(reason));
        if own {
            typist.types("v");
            typist.says(&pasted_own(1));
        } else {
            typist.says("can paste nothing");
        }
        works(&mut typist, if own { 2 } else { 1 });
    }
}

/// All of them together would not fit into the app's connection, which would end it.
#[test]
fn an_offer_with_too_many_types_has_the_first_ones() {
    alone!();
    let mut case = Case::connected(Protocol::Both);
    let name = |at| format!("text/x-type-{at:050}");
    case.desktop.copy_as((0..1000).map(name).collect());
    let offered = case.until("the long offer", |_| {
        let mut lines = log_lines().lock();
        let long = lines.iter().position(|line| line.contains(" types "))?;
        Some(lines.remove(long))
    });
    let count: usize = offered.split(' ').nth(3).unwrap().parse().unwrap();
    assert!((100..1000).contains(&count), "{offered}");
    let (first, last) = (name(0), name(count - 1));
    assert_eq!(
        offered,
        format!("env: can paste {count} types {first} to {last}")
    );
    case.desktop.copy(1);
    case.says(&can_paste(1));
    case.pastes(1, b"text");
}

/// Neither the app nor its display waits for whoever copied. Another copy replaces that one.
#[test]
fn an_owner_that_never_answers_stops_nobody() {
    alone!();
    let mut case = Case::connected(Protocol::Both);
    case.typist.types("v");
    case.until("the app to paste", |desktop| {
        (!desktop.seen.pastes.is_empty()).then_some(())
    });
    let silent = std::mem::take(&mut case.desktop.seen.pastes);
    case.typist.window.show(80, 60, true);
    case.says("drew 80x60");
    case.typist.types("a");
    case.says("up a");
    case.desktop.copy(1);
    case.says(&can_paste(1));
    case.pastes(1, b"text");
    drop(silent);
    case.says(&pasted(&types(0)[0], b""));

    // The same the other way round.
    case.typist.types("s");
    case.copies(1);
    let mut content = case.desktop.paste(TEXT_TYPES[0]);
    case.says(&format!("ignores {}", TEXT_TYPES[0]));
    case.typist.types("c");
    case.copies(2);
    assert_eq!(case.reads(TEXT_TYPES[0]), copied_text(1).into_bytes());
    // The reader does not wait for an app that is gone.
    case.typist.app.session.close();
    assert_eq!(case.typist.app.wait_for_exit(), CLOSED);
    assert_eq!(content.read_to_end(&mut Vec::new()).unwrap(), 0);
}

/// The desktop has not even accepted the connection when the app copies, and later it does not
/// read that for a while.
#[test]
fn a_desktop_that_does_not_answer_gets_the_newest_copy_later() {
    alone!();
    let mut case = Case::new(Protocol::Both);
    case.desktop.copy(1);
    case.typist.types("cc");
    case.typist.says(&can_paste_own());
    case.typist.says(&can_paste_own());
    case.typist.types("v");
    case.typist.says(&pasted_own(2));
    case.typist.window.show(80, 60, true);
    case.typist.says("drew 80x60");
    case.copies(1);
    assert_eq!(case.reads(TEXT_TYPES[0]), copied_text(2).into_bytes());
    // The older copy on the desktop never got to the app.
    case.is_idle();
    assert_eq!(case.desktop.seen.copies.len(), 1);

    // The display tells the desktop of each before the next one, as long as the connection has
    // space. Nobody reads that, so only its size says how many fit, and not who runs when.
    for _ in 0..MANY {
        case.typist.types("c");
        case.typist.says(&can_paste_own());
    }
    case.until("the rest", |desktop| (!desktop.is_asked()).then_some(()));
    case.is_idle();
    let copies = case.desktop.seen.copies.len() as u32;
    assert!(copies > 10 && copies < MANY, "{copies} copies waited");
    let last = copied_text(MANY + 2).into_bytes();
    assert_eq!(case.reads(TEXT_TYPES[0]), last);
}

/// The app does not read its events while others copy. Too many of them would end it.
#[test]
fn a_busy_app_gets_the_newest_copy_later() {
    alone!();
    for copies_itself in [false, true] {
        let mut case = Case::connected(Protocol::Both);
        case.typist.types(if copies_itself { "y" } else { "z" });
        case.says("busy");
        for copy in 1..=MANY {
            case.desktop.copy(copy);
            case.typist.takes_packets();
        }
        // This pastes what is there when the app reads the key.
        case.typist.types("v");
        case.desktop.copy(MANY + 1);
        case.typist.takes_packets();
        std::fs::write(case.go_on.path(), "now").unwrap();
        if copies_itself {
            case.copies(1);
            case.says(&pasted_own(1));
            case.is_idle();
            assert!(case.desktop.seen.current.is_some());
            assert_eq!(case.reads(TEXT_TYPES[0]), copied_text(1).into_bytes());
            continue;
        }
        let before = case.says(&can_paste(MANY + 1));
        let heard = before.iter().filter(|line| line.contains("can paste"));
        // The connection was full before all of them had come, whoever ran when.
        assert!(heard.count() < MANY as usize);
        case.until("the app to paste", |desktop| {
            (!desktop.seen.pastes.is_empty()).then_some(())
        });
        case.desktop.answer(MANY + 1, b"text");
        case.says(&pasted(&types(MANY + 1)[0], b"text"));
    }
}

/// The desktop handles one copy after the other, and its order counts.
#[test]
fn the_last_copy_on_the_desktop_wins() {
    alone!();
    for protocol in [Protocol::Ext, Protocol::Wlr] {
        let mut case = Case::connected(protocol);
        // The app's copy is on its way when the display hears of the other one, which is older.
        case.typist.types("c");
        let desktop = &case.desktop;
        let asked = |_: &Session| desktop.is_asked().then_some(());
        case.typist.app.wait_for("the app's copy", asked);
        case.desktop.copy(1);
        let said = case.typist.catches_up();
        assert!(
            !said.contains(&format!("env: {}", can_paste(1))),
            "{said:?}"
        );
        case.copies(1);
        case.is_idle();
        assert!(case.desktop.seen.current.is_some());
        case.typist.types("v");
        case.says(&pasted_own(1));

        // Another program copies right after the app, before the desktop says that it is done.
        case.desktop.seen.interrupt = Some(2);
        case.typist.types("c");
        case.says(&can_paste(2));
        case.is_idle();
        assert!(case.desktop.seen.current.is_none());
        case.pastes(2, b"text");
    }
}

#[test]
fn a_burst_ends_with_the_last_copy_everywhere() {
    alone!();
    let mut case = Case::connected(Protocol::Both);
    for app_is_last in [true, false] {
        let first = case.desktop.seen.copies.len() as u32;
        for copy in 1..=20 {
            if app_is_last {
                case.desktop.copy(copy);
            }
            case.typist.types("c");
            case.desktop.turn();
            if !app_is_last {
                case.desktop.copy(copy);
            }
        }
        // The display can merge copies of the app that the desktop has not been told.
        let last = first + 20;
        if app_is_last {
            case.typist.catches_up();
            case.is_idle();
            assert!(case.desktop.seen.current.is_some());
            case.typist.types("v");
            case.says(&pasted_own(last));
            assert_eq!(case.reads(TEXT_TYPES[0]), copied_text(last).into_bytes());
        } else {
            case.typist.catches_up();
            case.desktop.turn();
            // The app's last copy can have come after the desktop's, which then is not the last.
            case.desktop.copy(21);
            case.says(&can_paste(21));
            case.is_idle();
            assert!(case.desktop.seen.current.is_none());
            case.pastes(21, b"text");
        }
    }
}
