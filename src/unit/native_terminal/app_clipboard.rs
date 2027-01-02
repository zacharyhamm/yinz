//! Apps share the clipboard of a real sway (#1402). A production window shows them, `wl-copy` and
//! `wl-paste` are the other programs of the desktop, and a shell is in another pane. Each test
//! runs the test app's part "clipboard": `c` copies a text, `i` an image, and `v` pastes.
use super::super::pane_apps::{until, OpenApp, Shown};
use super::*;
use std::io::Write;
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_pointer::ButtonState, wl_registry::WlRegistry},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const TEXT: &str = "text/plain;charset=utf-8";
const IMAGE: &str = "image/png";

/// The size of an app's first picture, which it draws before it knows its pane.
const SCREEN: (u64, u64) = (1280, 720);

/// What the test app copies the `count`th time that it copies a text.
fn own(count: usize) -> String {
    format!("copied in the app {count} ✓")
}

/// How the test app names an image that it pasted.
fn image_sum(content: &[u8]) -> String {
    let sum = content.iter().fold(0u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u32::from(*byte))
    });
    format!("{IMAGE}: {} bytes {sum:08x}", content.len())
}

/// A program that has copied something, and serves it until something else is copied.
struct Copier(Child);

impl Copier {
    fn signal(&self, signal: nix::sys::signal::Signal) {
        let process = nix::unistd::Pid::from_raw(self.0.id() as i32);
        nix::sys::signal::kill(process, signal).unwrap();
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Desktop {
    /// Copy this in another program, which the clipboard has soon.
    fn copier(&self, mime_type: &str, content: &[u8]) -> Copier {
        let mut command = self.wayland_client("wl-copy");
        command
            .args(["--foreground", "--type", mime_type])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut copier = Copier(command.spawn().expect("start wl-copy"));
        let mut input = copier.0.stdin.take().unwrap();
        input.write_all(content).unwrap();
        copier
    }

    fn read(&self, mime_type: &str) -> Option<Vec<u8>> {
        let mut command = self.wayland_client("wl-paste");
        command.args(["--no-newline", "--type", mime_type]);
        let output = crate::desktop_fixture::bounded_output(&mut command, Duration::from_secs(10));
        output.status.success().then_some(output.stdout)
    }

    /// Wait until another program reads this.
    fn reads(&self, mime_type: &str, expected: &[u8]) {
        until("the desktop to have the copy", || {
            (self.read(mime_type)? == expected).then_some(())
        });
    }
}

/// A session with apps on a desktop where the user types.
struct Panes {
    case: Case,
    keyboard: Keyboard,
}

impl Panes {
    fn start(label: &str) -> Self {
        let case = Case::start(label, Backend::Wayland, Stage::Release(&shim_binary()));
        let keyboard = Keyboard::plug_in(&case.desktop);
        let panes = Self { case, keyboard };
        // Commands then move the focus of the window, and not the one of the terminal that is
        // attached too. The desktop gives the window the focus some time after the keyboard is there.
        until("the shell to read a line", || {
            panes.press("Return");
            panes.shell_read()
        });
        panes
    }

    /// The last line that the shell in the first pane read.
    fn shell_read(&self) -> Option<String> {
        let typed = self.case.restart.fixture.root.path().join("first-input");
        let typed = fs::read_to_string(typed).ok()?;
        typed.lines().last().map(str::to_owned)
    }

    /// Open an app as from a shell that the desktop started. The user is in its pane.
    fn open(&self, name: &str) -> OpenApp {
        let desktop = &self.case.desktop;
        let environment = [
            format!("XDG_RUNTIME_DIR={}", desktop.runtime.display()),
            format!("WAYLAND_DISPLAY={}", desktop.socket_name),
        ];
        let restart = &self.case.restart;
        let (fixture, yinz) = (&restart.fixture, restart.fixture.command());
        let app = OpenApp::start_with(fixture, yinz, SESSION, name, "clipboard", &environment);
        self.enter(&app);
        app
    }

    fn press(&self, key: &str) {
        self.keyboard.press(&self.case.desktop, &["-k", key]);
    }

    /// Press keys until what this returns is dropped, so that the app still has the focus when it
    /// does what they say.
    fn types(&self, keys: &[&str]) -> Keyboard {
        Keyboard::typing(&self.case.desktop, keys)
    }

    /// Go to an app's pane.
    fn enter(&self, app: &OpenApp) {
        app.focus(&self.case.restart);
        until("the app to have the keyboard", || {
            let said = app.said("");
            let last = said.iter().rfind(|line| line.ends_with(" the keyboard"))?;
            (last == "has the keyboard").then_some(())
        });
    }

    /// Paste in the app, whose pane has the focus.
    fn pastes(&self, app: &OpenApp, expected: &str) {
        let before = app.said("pasted ").len();
        let _keys = self.types(&["-k", "v"]);
        let pasted = until("the app to paste", || {
            app.said("pasted ").get(before).cloned()
        });
        assert_eq!(pasted, expected);
    }

    fn pastes_text(&self, app: &OpenApp, text: &str) {
        self.pastes(app, &format!("{TEXT}: {text:?}"));
    }

    /// Copy in the app, until another program reads the copy.
    fn copies(&self, key: &str, mime_type: &str, expected: &[u8]) {
        let _keys = self.types(&["-k", key]);
        self.case.desktop.reads(mime_type, expected);
    }
}

/// Wait until the app has copied a text `count` times and has it in its own clipboard.
fn has_copied(app: &OpenApp, count: usize) {
    until("the app to copy", || {
        let said = app.said("");
        let (last, _) = said
            .iter()
            .enumerate()
            .filter(|(_, line)| *line == "key c")
            .nth(count - 1)?;
        let own = format!("can paste {TEXT} text/plain");
        said[last..].contains(&own).then_some(())
    });
}

/// How often the process went to sleep, which it does after each thing that it did.
fn wakeups(process: nix::unistd::Pid) -> u64 {
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    let count = status
        .lines()
        .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"));
    count.unwrap().trim().parse().unwrap()
}

/// Every pair of two apps, a shell and another program of the desktop.
#[test]
#[ignore = "needs headless sway, wl-clipboard and wtype"]
fn pane_app_shares_the_clipboard_with_everything_on_the_desktop() {
    let panes = Panes::start("app-clipboard");
    let desktop = &panes.case.desktop;
    // Before the app starts.
    let first = "copied on the desktop ✓";
    let _copier = desktop.copier(TEXT, first.as_bytes());
    desktop.reads(TEXT, first.as_bytes());
    let app = panes.open("app");
    panes.pastes_text(&app, first);

    // Back to the desktop, and to the app itself.
    panes.copies("c", TEXT, own(1).as_bytes());
    panes.pastes_text(&app, &own(1));

    // To another app, and back.
    let other = panes.open("other");
    panes.pastes_text(&other, &own(1));
    panes.copies("c", TEXT, own(1).as_bytes());
    until("the first app to lose the clipboard", || {
        (app.said("lost the clipboard").len() == 1).then_some(())
    });
    panes.copies("c", TEXT, own(2).as_bytes());
    panes.enter(&app);
    panes.pastes_text(&app, &own(2));

    // To a shell. The window pastes there, in Locked mode too.
    panes.case.action(&["focus-pane-id", "0"]);
    let paste = ["-M", "ctrl", "-M", "shift", "-k", "v"];
    let enter = ["-m", "shift", "-m", "ctrl", "-k", "Return"];
    let keys = panes.types(&[paste, enter].concat());
    until("the shell to read what was pasted", || {
        (panes.shell_read()? == own(2)).then_some(())
    });
    drop(keys);

    // And from a shell, to an app and the desktop.
    panes.case.copy("copied in a shell");
    panes.case.wait_paste("copied in a shell");
    panes.enter(&app);
    panes.pastes_text(&app, "copied in a shell");
}

/// An image is larger than a pipe, and passes both ways unchanged.
#[test]
#[ignore = "needs headless sway, wl-clipboard and wtype"]
fn pane_app_shares_images_in_the_clipboard() {
    let panes = Panes::start("app-clipboard-image");
    let desktop = &panes.case.desktop;
    // The app's own one is the start of it.
    let image: Vec<u8> = (0..3_000_000u32)
        .map(|at| (at.wrapping_mul(0x9e37_79b9) >> 24) as u8)
        .collect();
    let _copier = desktop.copier(IMAGE, &image);
    desktop.reads(IMAGE, &image);
    let app = panes.open("app");
    panes.pastes(&app, &image_sum(&image));
    panes.copies("i", IMAGE, &image[..300_000]);
    panes.pastes(&app, &image_sum(&image[..300_000]));
}

/// The last copy is everywhere after many of them on both sides, and then `yinz open` does nothing
/// more. An owner that does not answer stops neither the app nor the next copy.
#[test]
#[ignore = "needs headless sway, wl-clipboard and wtype"]
fn pane_app_settles_on_the_last_copy_in_the_clipboard() {
    let panes = Panes::start("app-clipboard-burst");
    let desktop = &panes.case.desktop;
    let app = panes.open("app");
    let mut copied = 0;
    for last_in_app in [true, false] {
        let keys = panes.types(&["-k", "c", "-s", "20"].repeat(10));
        let mut copiers: Vec<_> = (0..10)
            .map(|round| desktop.copier(TEXT, format!("round {round}").as_bytes()))
            .collect();
        copied += 10;
        has_copied(&app, copied);
        drop(keys);
        // Each of them copies when it gets to it, and ends once something replaces that.
        until("the other programs to copy", || {
            let ended = |copier: &mut Copier| copier.0.try_wait().unwrap().is_some();
            if copiers.iter_mut().all(ended) {
                return Some(());
            }
            let _keys = panes.types(&["-k", "c"]);
            copied += 1;
            has_copied(&app, copied);
            None
        });
        let expected = if last_in_app {
            own(copied)
        } else {
            copiers.push(desktop.copier(TEXT, b"the last one"));
            "the last one".to_owned()
        };
        desktop.reads(TEXT, expected.as_bytes());
        panes.pastes_text(&app, &expected);

        // The focus has settled as well once the app is idle.
        let quiet = Duration::from_millis(500);
        until("yinz open to do nothing", || {
            let before = (wakeups(app.display()), app.said(""));
            std::thread::park_timeout(quiet);
            (before == (wakeups(app.display()), app.said(""))).then_some(())
        });
        desktop.reads(TEXT, expected.as_bytes());
        panes.pastes_text(&app, &expected);
    }

    let silent = desktop.copier(TEXT, b"never read");
    desktop.reads(TEXT, b"never read");
    silent.signal(nix::sys::signal::Signal::SIGSTOP);
    let (pasted, typed) = (app.said("pasted ").len(), app.said("key v").len());
    let keys = panes.types(&["-k", "v"]);
    app.hears("key v", typed + 1);
    drop(keys);
    let drawn = app.said("drew ").last().cloned();
    let split = ["new-pane", "--direction", "right", "--", "sleep", "600"];
    panes.case.action(&split);
    until("the app to draw its new size", || {
        (app.said("drew ").last() != drawn.as_ref()).then_some(())
    });
    panes.enter(&app);
    assert_eq!(app.said("pasted ").len(), pasted, "nobody answers");
    // Another program that read now would get the same silence. So only the type says what is there.
    let other = "application/x-answered";
    let _next = desktop.copier(other, b"answered");
    until("the app to hear of the next copy", || {
        (app.said("can paste ").last()? == other).then_some(())
    });
    panes.pastes(&app, &format!("{other}: \"answered\""));
    desktop.reads(other, b"answered");
}

/// A mouse that the test moves and clicks.
struct Mouse {
    queue: wayland_client::EventQueue<NoEvents>,
    pointer: ZwlrVirtualPointerV1,
}

struct NoEvents;

wayland_client::delegate_noop!(NoEvents: ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(NoEvents: ZwlrVirtualPointerV1);

impl wayland_client::Dispatch<WlRegistry, GlobalListContents> for NoEvents {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

impl Mouse {
    fn plug_in(desktop: &Desktop) -> Self {
        let socket = std::os::unix::net::UnixStream::connect(desktop.socket()).unwrap();
        let connection = wayland_client::Connection::from_socket(socket).unwrap();
        let (globals, queue) = registry_queue_init::<NoEvents>(&connection).unwrap();
        let handle = queue.handle();
        let manager: ZwlrVirtualPointerManagerV1 = globals.bind(&handle, 1..=1, ()).unwrap();
        let pointer = manager.create_virtual_pointer(None, &handle, ());
        Self { queue, pointer }
    }

    /// Wait until the desktop has done what the mouse did.
    fn done(&mut self) {
        self.pointer.frame();
        self.queue.roundtrip(&mut NoEvents).unwrap();
    }

    /// A quarter of the way across the screen and down.
    fn move_over_the_app(&mut self) {
        self.pointer.motion_absolute(0, 1, 1, 4, 4);
        self.done();
    }

    fn click(&mut self, button: u32) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.pointer.button(0, button, state);
            self.done();
        }
    }
}

/// An app that a window runs in a process of its own shares the clipboard of that window's desktop
/// while the user is in its pane. The user copies and pastes with its buttons and with its keys.
#[test]
#[ignore = "needs headless sway, wl-clipboard and wtype"]
fn detached_app_shares_the_clipboard_of_its_desktop() {
    use super::super::detached_apps::DetachedApp;
    let mut panes = Panes::start("detached-clipboard");
    let ended = Command::new("/usr/bin/true");
    let ended = panes.case.restart.spawn("ended", ended);
    let mut window = std::mem::replace(&mut panes.case.restart.source, ended);
    let (fixture, desktop) = (&panes.case.restart.fixture, &panes.case.desktop);
    let app = DetachedApp::start_part(fixture, &mut window, 0, "clipboard");
    app.settles(&window, None);
    let pane = app.shown_in(fixture, SESSION);
    panes.enter(&pane);

    // The user is in another pane, so the app does not hear of a copy.
    panes.case.action(&["focus-pane-id", "0"]);
    until("the app to lose the keyboard", || {
        (!pane.said("loses the keyboard").is_empty()).then_some(())
    });
    let heard = pane.said("can paste ").len();
    let _copier = desktop.copier(TEXT, b"copied on the desktop");
    desktop.reads(TEXT, b"copied on the desktop");
    assert_eq!(pane.said("can paste ").len(), heard);
    panes.enter(&pane);

    // The app then has most of the screen, and the whole part where the mouse is.
    let in_pane = |shown: Shown| shown.size != SCREEN;
    let before = pane.picture(&window, None, in_pane).size;
    panes
        .case
        .action(&["toggle-fullscreen", "--pane-id", pane.pane()]);
    pane.picture(&window, None, |shown| {
        in_pane(shown) && shown.size.0 > before.0
    });
    let mut mouse = Mouse::plug_in(desktop);
    mouse.move_over_the_app();
    until("the pointer to be in the app", || {
        let moves = pane.said("pointer: ");
        moves
            .iter()
            .any(|moved| moved.starts_with("enter"))
            .then_some(())
    });
    let (left, right) = (0x110, 0x111);
    let pastes = |mouse: &mut Mouse, text: &str| {
        let before = pane.said("pasted ").len();
        mouse.click(right);
        let pasted = until("the app to paste", || {
            pane.said("pasted ").get(before).cloned()
        });
        assert_eq!(pasted, format!("{TEXT}: {text:?}"));
    };
    pastes(&mut mouse, "copied on the desktop");
    mouse.click(left);
    desktop.reads(TEXT, own(1).as_bytes());
    let heard = pane.said("can paste ").len();
    let _next = desktop.copier(TEXT, b"copied later");
    desktop.reads(TEXT, b"copied later");
    until("the app to hear of the next copy", || {
        (pane.said("can paste ").len() > heard).then_some(())
    });
    pastes(&mut mouse, "copied later");

    // The window gives the app its keys.
    panes.pastes_text(&pane, "copied later");
    panes.copies("c", TEXT, own(2).as_bytes());
    panes.pastes_text(&pane, &own(2));
    app.assert_runs();
}
