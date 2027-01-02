//! Real Wayland and X11 windows copy through the session before and after exec.
//! An independent desktop client reads each new OSC 52 copy.
//!
//! `pane_app_follows_a_real_window` and `pane_app_stays_in_the_focused_window` show apps that
//! `yinz open` runs in panes (#1393). `detached_app_ends_with_a_real_desktop_*` start one in a process
//! of its own and end the desktop (#1664). `app_pane_is_drawn_*` show such an app in its pane (#1665).
//! `app_clipboard.rs` has the clipboard that apps share (#1402).
//! `app_pane_gets_the_keys_of_a_real_keyboard` types in one (#1666).
//!
//! S1 is the source update (#259), on a rootful Xwayland. The window's installation starts
//! unprepared ([`Stage::Source`]): the coordinator streams it the stripped, marked real `yinz`
//! and prepares and publishes it, so the exec'd successor is the real `yinz`, not the shim, and
//! emits no progress lines. The case observes it through the journal, the inventories,
//! `/proc/<pid>/exe` and the desktop: the test types into its window with XTEST and reads the
//! window's pixels with GetImage.
//!
//! Run with (Linux, `sway`, `Xwayland`, `wl-clipboard` and `wtype` on PATH):
//! `cargo x test -- -p yinz --run-ignored only -j 2
//!  -E 'binary(yinz) & test(/^(live_update::tests::client_update_real::restart_desktop|desktop_fixture)::/)'
//!  --no-tests fail`

use super::native_restart::{shim_binary, Proc, Restart, Stage};
use super::*;
use crate::desktop_fixture::Desktop;
use crate::live_update::journal::Phase;

#[path = "app_clipboard.rs"]
mod app_clipboard;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    Wayland,
    X11,
}

/// One update of a session whose native window runs on a private desktop.
struct Case {
    desktop: Desktop,
    backend: Backend,
    restart: Restart,
}

impl Case {
    fn start(label: &str, backend: Backend, stage: Stage<'_>) -> Self {
        Self::configured(label, backend, stage, "")
    }

    /// A Wayland window of a session on an SSH host, which is this machine again.
    fn remote(label: &str) -> Self {
        let desktop = Desktop::sway(label);
        let runtime = desktop.runtime.clone();
        let socket = desktop.socket_name.clone();
        let restart = Restart::start_remote_on("desktop", "", move |command| {
            command
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("WAYLAND_DISPLAY", &socket);
        });
        Self {
            desktop,
            backend: Backend::Wayland,
            restart,
        }
    }

    /// [`Self::start`] with more lines in Yinz's configuration.
    fn configured(label: &str, backend: Backend, stage: Stage<'_>, lines: &'static str) -> Self {
        let mut desktop = Desktop::sway(label);
        let display = (backend == Backend::X11).then(|| desktop.start_xwayland());
        let runtime = desktop.runtime.clone();
        let socket = desktop.socket_name.clone();
        let restart = Restart::start_on(
            "desktop",
            yinz_types::session_update::ReleaseChannel::Prerelease,
            "",
            0,
            stage,
            move |fixture| {
                let path = fixture.root.path().join("config.kdl");
                let config = fs::read_to_string(&path).unwrap();
                fs::write(path, format!("{config}{lines}\n")).unwrap();
            },
            move |command: &mut Command| {
                // The desktop's runtime directory; Yinz's own paths come from TMPDIR and
                // YINZ_SOCKET_DIR, which stay the fixture's.
                command
                    .env("XDG_RUNTIME_DIR", &runtime)
                    .env("LIBGL_ALWAYS_SOFTWARE", "1");
                match &display {
                    Some(display) => command
                        .env("DISPLAY", display)
                        .env("WINIT_X11_SCALE_FACTOR", "1"),
                    None => command.env("WAYLAND_DISPLAY", &socket),
                };
            },
        );
        Self {
            desktop,
            backend,
            restart,
        }
    }

    /// Copy `text` through the session: a new pane writes it as OSC 52.
    fn copy(&self, text: &str) {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        let script = format!("printf '\\033]52;c;{encoded}\\007'; exec sleep 600");
        let output = self
            .restart
            .fixture
            .command()
            .args(["--session", SESSION, "run", "--", "sh", "-c", &script])
            .output()
            .unwrap();
        assert!(output.status.success(), "open the copying pane: {output:?}");
    }

    /// Show another workspace of the desktop.
    fn workspace(&self, name: &str) {
        self.sway(&format!("workspace {name}"));
    }

    fn focus(&self, window: &Proc) {
        self.sway(&format!("[pid={}] focus", window.pid()));
    }

    /// Run a command of the desktop.
    fn sway(&self, run: &str) {
        let control = fs::read_dir(&self.desktop.runtime)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains("sway-ipc."))
            .expect("sway's control socket");
        let mut command = self.desktop.wayland_client("swaymsg");
        command.env("SWAYSOCK", control).args(["--", run]);
        let output = crate::desktop_fixture::bounded_output(&mut command, Duration::from_secs(10));
        assert!(output.status.success(), "{output:?}");
    }

    fn paste(&self) -> Option<String> {
        match self.backend {
            Backend::Wayland => self.desktop.paste(false),
            Backend::X11 => crate::desktop_fixture::x11_read(
                self.desktop.display.as_deref().unwrap(),
                yinz_native_terminal::input::clipboard::ClipboardTarget::Regular,
                Duration::from_secs(10),
            )
            .unwrap(),
        }
    }

    /// Wait until the regular selection reads `expected`.
    fn wait_paste(&self, expected: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let pasted = self.paste();
            if pasted.as_deref() == Some(expected) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the selection reads {pasted:?}, not {expected:?}"
            );
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }
}

fn forward_replacement(backend: Backend) {
    let case = Case::start(
        &format!("forward-{backend:?}"),
        backend,
        Stage::Release(&shim_binary()),
    );
    let source = case.restart.source.pid();
    case.copy("before the restart");
    case.wait_paste("before the restart");
    case.restart.coordinate(None, false);
    let launch = case.restart.source.event("launch");
    assert_eq!(launch.value["failed"], false);
    case.restart.source.event("promoted");
    case.restart.source.event("consumed");
    case.restart.source.event("retired");
    let journal = case.restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert_eq!(case.restart.source.pid(), source, "a real execve");
    case.copy("after the restart");
    case.wait_paste("after the restart");
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_forward_copies_wayland() {
    forward_replacement(Backend::Wayland);
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_forward_copies_x11() {
    forward_replacement(Backend::X11);
}

/// The test's own X11 client of the rootful Xwayland: it finds a process's window, types into
/// it with XTEST and reads its drawn pixels (#259).
struct X11 {
    connection: x11rb::rust_connection::RustConnection,
    root: u32,
}

impl X11 {
    fn connect(display: &str) -> Self {
        let (connection, screen) = x11rb::connect(Some(display)).unwrap();
        let root = x11rb::connection::Connection::setup(&connection).roots[screen].root;
        Self { connection, root }
    }

    /// Wait for the viewable top-level window whose `_NET_WM_PID` is `pid`. There is no window
    /// manager, so winit's windows are the root's children.
    fn window_of(&self, pid: u32) -> u32 {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState};
        let atom = self
            .connection
            .intern_atom(false, b"_NET_WM_PID")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let children = self
                .connection
                .query_tree(self.root)
                .unwrap()
                .reply()
                .unwrap()
                .children;
            let found = children.into_iter().find(|&window| {
                let viewable = self
                    .connection
                    .get_window_attributes(window)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE);
                let owner = self
                    .connection
                    .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .and_then(|reply| reply.value32().and_then(|mut values| values.next()));
                viewable && owner == Some(pid)
            });
            if let Some(window) = found {
                return window;
            }
            assert!(
                Instant::now() < deadline,
                "process {pid} mapped no X11 window"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    /// Focus `window` and type `text` with XTEST: printable ASCII, `\x1b` (Escape) and `\r`
    /// (Return), each an unshifted key of the server's keymap.
    fn type_into(&self, window: u32, text: &str) {
        use x11rb::protocol::{
            xproto::{ConnectionExt as _, InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
            xtest::ConnectionExt as _,
        };
        let setup = x11rb::connection::Connection::setup(&self.connection);
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let mapping = self
            .connection
            .get_keyboard_mapping(first, last - first + 1)
            .unwrap()
            .reply()
            .unwrap();
        let per = usize::from(mapping.keysyms_per_keycode);
        self.connection
            .set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap();
        for character in text.chars() {
            let keysym = match character {
                '\x1b' => 0xff1b,
                '\r' => 0xff0d,
                ' '..='~' => u32::from(character),
                other => panic!("cannot type {other:?}"),
            };
            let index = mapping
                .keysyms
                .chunks(per)
                .position(|keysyms| keysyms.first() == Some(&keysym))
                .unwrap_or_else(|| panic!("no unshifted key types {character:?}"));
            let code = first + u8::try_from(index).unwrap();
            for event in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
                self.connection
                    .xtest_fake_input(event, code, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
                    .unwrap();
            }
        }
        // A round trip: the server has processed every fake event.
        self.connection.get_input_focus().unwrap().reply().unwrap();
    }

    /// How many of `window`'s on-screen pixels are within `tolerance` of `rgb`.
    fn pixels(&self, window: u32, rgb: [u8; 3], tolerance: u8) -> usize {
        use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder};
        let setup = x11rb::connection::Connection::setup(&self.connection);
        let screen = setup
            .roots
            .iter()
            .find(|screen| screen.root == self.root)
            .unwrap();
        let geometry = self
            .connection
            .get_geometry(window)
            .unwrap()
            .reply()
            .unwrap();
        // GetImage needs a rectangle inside the screen.
        let width = (i32::from(screen.width_in_pixels) - i32::from(geometry.x.max(0)))
            .min(i32::from(geometry.width));
        let height = (i32::from(screen.height_in_pixels) - i32::from(geometry.y.max(0)))
            .min(i32::from(geometry.height));
        assert!(
            width > 0 && height > 0,
            "the window is off screen: {geometry:?}"
        );
        let image = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                u16::try_from(width).unwrap(),
                u16::try_from(height).unwrap(),
                !0,
            )
            .unwrap()
            .reply()
            .unwrap();
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|depth| depth.visuals.iter())
            .find(|visual| visual.visual_id == image.visual)
            .unwrap();
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|format| format.depth == image.depth)
            .unwrap()
            .bits_per_pixel;
        assert!(
            bits == 32
                && setup.image_byte_order == ImageOrder::LSB_FIRST
                && (visual.red_mask, visual.green_mask, visual.blue_mask)
                    == (0xff0000, 0xff00, 0xff),
            "unexpected pixel format: {bits} bpp, {:?}, {visual:?}",
            setup.image_byte_order
        );
        let close = |a: u8, b: u8| a.abs_diff(b) <= tolerance;
        image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| {
                close(pixel[2], rgb[0]) && close(pixel[1], rgb[1]) && close(pixel[0], rgb[2])
            })
            .count()
    }
}

/// The window of a desktop shows an app at the desktop's pace, which a window without a surface only
/// imitates (#1393). A hidden window draws no frames, so the app waits as well.
#[test]
#[ignore = "needs headless sway"]
fn pane_app_follows_a_real_window() {
    use super::pane_apps::{support, OpenApp};
    let case = Case::start("app", Backend::Wayland, Stage::Release(&shim_binary()));
    let restart = &case.restart;
    let window = &restart.source;
    assert_eq!(support(window, 0), None);
    let app = OpenApp::start(&restart.fixture, restart.fixture.command(), SESSION, "app");
    let shown = app.goes_on(window, app.picture(window, None, |_| true));

    let started = Instant::now();
    let later = app.picture(window, None, |next| next.count > shown.count + 60);
    let frames = later.count - shown.count;
    let pace = started.elapsed() / u32::try_from(frames).unwrap();
    assert!(
        pace >= Duration::from_millis(8),
        "{frames} pictures in {pace:?} each on a 60 Hz output"
    );

    // The user looks at another workspace of the desktop, and comes back.
    case.workspace("2");
    let still = app.pauses(window);
    case.workspace("1");
    app.goes_on(window, still);

    restart.coordinate(None, false);
    restart.source.event("promoted");
    let after = app.picture(window, Some("promoted"), |_| true);
    assert!(after.count > still.count, "{still:?} then {after:?}");
    app.goes_on(window, after);
    assert_eq!(support(window, 1), None);
}

/// A keyboard that nobody types on. Without one, the desktop gives no window the focus.
struct Keyboard(Child);

impl Keyboard {
    fn plug_in(desktop: &Desktop) -> Self {
        Self::typing(desktop, &[])
    }

    /// Press keys, as the arguments of wtype, and keep the keyboard plugged in. The desktop takes
    /// the focus from the window for a moment whenever a keyboard comes or goes.
    fn typing(desktop: &Desktop, keys: &[&str]) -> Self {
        let mut command = desktop.wayland_client("wtype");
        // It keeps its keyboard while it waits to go on.
        command.args(keys).args(["-s", "3600000"]);
        Self(command.spawn().expect("start wtype"))
    }

    /// Press keys on another one beside it, as the arguments of wtype.
    fn press(&self, desktop: &Desktop, keys: &[&str]) {
        let mut command = desktop.wayland_client("wtype");
        command.args(keys);
        let output = crate::desktop_fixture::bounded_output(&mut command, Duration::from_secs(10));
        assert!(output.status.success(), "{keys:?}: {output:?}");
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Two windows show the same tab, and only the desktop tells them which one the user is in. What
/// the user does there never gives an app to the other window, until the user goes to it.
#[test]
#[ignore = "needs headless sway and wtype"]
fn pane_app_stays_in_the_focused_window() {
    use super::pane_apps::OpenApp;
    let case = Case::start(
        "app-focus",
        Backend::Wayland,
        Stage::Release(&shim_binary()),
    );
    let _keyboard = Keyboard::plug_in(&case.desktop);
    let restart = &case.restart;
    let front = &restart.source;
    let open = |name| OpenApp::start(&restart.fixture, restart.fixture.command(), SESSION, name);
    let app = open("app");
    let shown = app.goes_on(front, app.picture(front, None, |_| true));

    // A window that opens without the focus hears nothing about it.
    case.sway("no_focus [app_id=\"yinz\"]");
    let (mut behind, _) = restart.fresh_window("behind", "");
    app.wait_for_windows(2);
    let shown = app.goes_on(front, shown);
    assert!(behind.named("app").is_empty());

    // Both windows find a new app at the same time.
    let next = open("next");
    next.wait_for_windows(2);
    next.goes_on(front, next.picture(front, None, |_| true));

    // Both windows hide and show the panes of the apps.
    let fullscreen = || {
        let toggle = ["action", "toggle-fullscreen", "--pane-id", "0"];
        restart
            .fixture
            .success(&[&["--session", SESSION], &toggle[..]].concat());
    };
    let mut shown = app.goes_on(front, shown);
    for _ in 0..3 {
        fullscreen();
        app.hides();
        fullscreen();
        shown = app.goes_on(front, shown);
    }

    case.focus(&behind);
    let shown = app.goes_on(&behind, shown);
    app.leaves(front);
    behind.kill();
    app.goes_on(front, shown);
}

/// An app outside any pane goes on when a real window restarts in place or closes, and only then
/// does the desktop end.
fn detached_app_ends_with(backend: Backend) {
    use super::detached_apps::DetachedApp;
    let mut case = Case::start(
        &format!("detached-{backend:?}"),
        backend,
        Stage::Release(&shim_binary()),
    );
    let ended = case.restart.spawn("ended", Command::new("/usr/bin/true"));
    let mut window = std::mem::replace(&mut case.restart.source, ended);
    let app = DetachedApp::open(&case.restart.fixture, &mut window);
    case.restart.coordinate(None, false);
    window.event("promoted");
    app.is_found(&window, Some("promoted"));
    app.settles(&window, Some("promoted"));
    app.assert_runs();
    window.kill();
    app.assert_runs();
    let (next, _) = case.restart.fresh_window("next", "");
    app.is_found(&next, None);
    app.assert_runs();
    drop(next);
    app.assert_runs();
    case.desktop.end();
    app.assert_leaves_its_record();
}

#[test]
#[ignore = "needs headless sway"]
fn detached_app_ends_with_a_real_desktop_wayland() {
    detached_app_ends_with(Backend::Wayland);
}

#[test]
#[ignore = "needs headless sway and Xwayland"]
fn detached_app_ends_with_a_real_desktop_x11() {
    detached_app_ends_with(Backend::X11);
}

/// Where a screenshot of the desktop has the colour of an app's picture. The pictures of the test
/// app count in blue and green, without any red. Nothing else that large has such a colour.
#[derive(Clone, Copy, Debug, PartialEq)]
struct OnScreen {
    /// How many pixels have it.
    pixels: usize,
    /// The smallest rectangle around them: left, top, right and bottom.
    bounds: (usize, usize, usize, usize),
}

impl OnScreen {
    fn size(&self) -> (u64, u64) {
        let (left, top, right, bottom) = self.bounds;
        ((right - left) as u64, (bottom - top) as u64)
    }

    /// Nothing covers a part of it.
    fn whole(&self) -> bool {
        let (width, height) = self.size();
        self.pixels as u64 == width * height
    }
}

impl Case {
    /// What the screen shows of an app now.
    fn app_on_screen(&self) -> Option<OnScreen> {
        let mut grim = self.desktop.wayland_client("grim");
        grim.args(["-t", "ppm", "-"]);
        let shot = crate::desktop_fixture::bounded_output(&mut grim, Duration::from_secs(10));
        assert!(
            shot.status.success(),
            "{}",
            String::from_utf8_lossy(&shot.stderr)
        );
        let mut parts = shot.stdout.splitn(4, |byte| *byte == b'\n');
        let size = str::from_utf8(parts.nth(1).unwrap()).unwrap();
        let width: usize = size.split(' ').next().unwrap().parse().unwrap();
        let (pixels, _) = parts.nth(1).unwrap().as_chunks::<3>();
        let mut counts = std::collections::HashMap::new();
        for pixel in pixels.iter().filter(|pixel| pixel[0] == 0 && pixel[1] < 64) {
            *counts.entry(*pixel).or_insert(0) += 1;
        }
        let (color, _) = counts
            .into_iter()
            .filter(|(color, count)| color[1..] != [0, 0] && *count > 10_000)
            .max_by_key(|(_, count)| *count)?;
        let mut shown = OnScreen {
            pixels: 0,
            bounds: (usize::MAX, usize::MAX, 0, 0),
        };
        for (at, _) in pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| **pixel == color)
        {
            let (x, y) = (at % width, at / width);
            let (left, top, right, bottom) = shown.bounds;
            shown.pixels += 1;
            shown.bounds = (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1));
        }
        Some(shown)
    }

    fn until_screen<T>(&self, what: &str, accept: impl Fn(Option<OnScreen>) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let shown = self.app_on_screen();
            if let Some(result) = accept(shown) {
                return result;
            }
            assert!(Instant::now() < deadline, "{what}: {shown:?}");
        }
    }

    /// Wait until the whole app is on the screen, at a size that `accept` takes.
    fn whole_app(&self, what: &str, accept: impl Fn(OnScreen) -> bool) -> OnScreen {
        self.until_screen(what, |shown| {
            shown.filter(|shown| shown.whole() && accept(*shown))
        })
    }

    fn no_app(&self, what: &str) {
        self.until_screen(what, |shown| shown.is_none().then_some(()));
    }

    /// A floating pane covers one rectangle of the app, which is at `first`.
    fn covers_with_a_float(&self, first: OnScreen) {
        let float = ["new-pane", "--floating", "--width", "20", "--height", "6"];
        let place = ["--x", "60", "--y", "10", "--", "sleep", "600"];
        self.action(&[&float[..], &place].concat());
        self.until_screen("the floating pane", |screen| {
            screen.filter(|screen| !screen.whole() && screen.bounds == first.bounds)
        });
        self.action(&["toggle-floating-panes"]);
        self.whole_app("no floating pane", |screen| screen == first);
    }

    /// A pane beside the app takes half of its space, and then the user looks at another tab.
    fn splits_and_leaves_the_tab(&self, first: OnScreen) {
        self.action(&["new-pane", "--direction", "right", "--", "sleep", "600"]);
        self.whole_app("the split", |screen| screen.size().0 < first.size().0);
        self.action(&["new-tab"]);
        self.no_app("another tab");
        self.action(&["go-to-tab", "1"]);
        self.whole_app("its tab again", |_| true);
    }

    fn action(&self, action: &[&str]) {
        let session = ["--session", SESSION, "action"];
        self.restart
            .fixture
            .success(&[&session[..], action].concat());
    }
}

/// The app is in the window where its pane is, and only in the parts that nothing covers.
#[test]
#[ignore = "needs headless sway, grim and wtype"]
fn pane_app_is_drawn_in_its_pane() {
    use super::pane_apps::OpenApp;
    let case = Case::start(
        "app-drawn",
        Backend::Wayland,
        Stage::Release(&shim_binary()),
    );
    let keyboard = Keyboard::plug_in(&case.desktop);
    let restart = &case.restart;
    let window = &restart.source;
    let app = OpenApp::start(&restart.fixture, restart.fixture.command(), SESSION, "app");
    let shown = app.goes_on(window, app.picture(window, None, |_| true));
    let first = case.whole_app("the app", |screen| screen.size() == shown.size);

    // The user drags the window's edge. Each screenshot has the pane's text, or the whole app at a
    // size that the app drew. The desktop cuts off what the last frame of the window had more.
    case.sway("[app_id=\"yinz\"] floating enable");
    for step in 0..12 {
        let (width, height) = (1200 - 50 * step, 420 + 20 * step);
        case.sway(&format!(
            "[app_id=\"yinz\"] resize set {width} {height}, move position 0 0"
        ));
        if let Some(screen) = case.app_on_screen() {
            assert!(screen.whole(), "step {step}: {screen:?}");
            let (width, height) = screen.size();
            app.picture(window, None, |shown| {
                shown.size.0 >= width && shown.size.1 == height
            });
        }
    }
    let small = case.whole_app("the last size", |screen| {
        let latest = app.latest(window);
        screen.size() != first.size() && screen.size() == latest.size
    });
    case.sway("[app_id=\"yinz\"] floating disable");
    case.whole_app("the first size", |screen| screen == first);
    assert!(small.size().0 < first.size().0);

    case.covers_with_a_float(first);

    // The command palette does too, in a pane that is large enough to be below it.
    let fullscreen = ["toggle-fullscreen", "--pane-id", app.pane()];
    case.action(&fullscreen);
    let full = case.whole_app("fullscreen", |screen| screen.size().1 > first.size().1);
    for keys in [["-M", "ctrl", "-k", "g"], ["-M", "ctrl", "-k", "o"]] {
        keyboard.press(&case.desktop, &keys);
    }
    keyboard.press(&case.desktop, &["-k", "p"]);
    case.until_screen("the command palette", |screen| {
        screen.filter(|screen| !screen.whole() && screen.bounds == full.bounds)
    });
    keyboard.press(&case.desktop, &["-k", "Escape"]);
    case.whole_app("no command palette", |screen| screen == full);
    case.action(&fullscreen);
    case.whole_app("no fullscreen", |screen| screen == first);

    case.splits_and_leaves_the_tab(first);
    app.end();
    case.no_app("the app ended");
}

/// The app is in the window exactly where its placeholder is and nothing covers it, in a local
/// session and in one of another host.
fn app_pane_is_drawn(mut case: Case) {
    use super::detached_apps::DetachedApp;
    let keyboard = Keyboard::plug_in(&case.desktop);
    let ended = case.restart.spawn("ended", Command::new("/usr/bin/true"));
    let mut window = std::mem::replace(&mut case.restart.source, ended);
    let fixture = &case.restart.fixture;
    let app = DetachedApp::open(fixture, &mut window);
    let pane = app.shown_in(fixture, SESSION);
    let shown = pane.goes_on(&window, pane.picture(&window, None, |_| true));
    let first = case.whole_app("the app", |screen| screen.size() == shown.size);
    // A key of Yinz makes this the client that the commands below move. The session does not hear of
    // those that the app gets.
    keyboard.press(&case.desktop, &["-M", "ctrl", "-k", "g"]);
    case.covers_with_a_float(first);
    case.splits_and_leaves_the_tab(first);
    app.assert_runs();
    app.close(fixture, SESSION, &window);
    case.no_app("the pane closed");
}

#[test]
#[ignore = "needs headless sway, grim and wtype"]
fn app_pane_is_drawn_in_a_local_session() {
    app_pane_is_drawn(Case::start(
        "app-pane-local",
        Backend::Wayland,
        Stage::Release(&shim_binary()),
    ));
}

#[test]
#[ignore = "needs headless sway, grim and wtype"]
fn app_pane_is_drawn_in_a_remote_session() {
    app_pane_is_drawn(Case::remote("app-pane-remote"));
}

/// The desktop's keys reach the app through the window, and those of Yinz do not.
#[test]
#[ignore = "needs headless sway and wtype"]
fn app_pane_gets_the_keys_of_a_real_keyboard() {
    use super::detached_apps::DetachedApp;
    let mut case = Case::start(
        "app-pane-keys",
        Backend::Wayland,
        Stage::Release(&shim_binary()),
    );
    let keyboard = Keyboard::plug_in(&case.desktop);
    let ended = case.restart.spawn("ended", Command::new("/usr/bin/true"));
    let mut window = std::mem::replace(&mut case.restart.source, ended);
    let fixture = &case.restart.fixture;
    let app = DetachedApp::open_part(fixture, &mut window, "keys");
    let shown = app.shown_in(fixture, SESSION);
    shown.is_ready_for_keys(&window);
    // The session is in Locked mode.
    for keys in [
        &["Hi ", "-k", "eacute"][..],
        &["-M", "ctrl", "-k", "Left", "-m", "ctrl", "-k", "F5"],
        &["-M", "ctrl", "-k", "g", "-m", "ctrl", "-k", "g"],
        &["-M", "alt", "-k", "n", "-m", "alt"],
    ] {
        keyboard.press(&case.desktop, keys);
    }
    let expected = [
        "Shift+H",
        "i",
        "space",
        "eacute",
        "Ctrl+Left",
        "F5",
        "Ctrl+g",
        "Alt+n",
    ];
    shown.got(&expected);
    // Unlock, open a pane, lock again and type, without a pause.
    let file = fixture.root.path().join("typed");
    let line = format!("echo for the shell > {}", file.display());
    let prefix = ["-M", "ctrl", "-k", "g", "-m", "ctrl"];
    let open = ["-M", "alt", "-k", "n", "-m", "alt"];
    let typed = [&line, "-k", "Return"];
    keyboard.press(
        &case.desktop,
        &[&prefix[..], &open, &prefix, &typed].concat(),
    );
    super::pane_apps::until("the shell to get its line", || {
        let typed = fs::read_to_string(&file).ok()?;
        (typed == "for the shell\n").then_some(())
    });
    shown.got(&expected);
}

/// Another session in the same window never shows the app, and an update brings it back.
#[test]
#[ignore = "needs headless sway, grim and wtype"]
fn pane_app_is_drawn_only_with_its_session() {
    use super::pane_apps::OpenApp;
    let case = Case::configured(
        "app-switch",
        Backend::Wayland,
        Stage::Release(&shim_binary()),
        "terminal { bookmark_swipe_duration 1000; }",
    );
    let keyboard = Keyboard::plug_in(&case.desktop);
    let restart = &case.restart;
    let window = &restart.source;
    let app = OpenApp::start(&restart.fixture, restart.fixture.command(), SESSION, "app");
    let shown = app.goes_on(window, app.picture(window, None, |_| true));
    let first = case.whole_app("the app", |screen| screen.size() == shown.size);

    let sleep = "layout { pane command=\"sleep\" { args \"600\"; }; }";
    let create = ["attach", "--create-background", "destination"];
    restart
        .fixture
        .success(&[&["--layout-string", sleep][..], &create].concat());
    // The first session has the number 1, and the other one gets 2.
    let bookmark = ["-M", "ctrl", "-M", "shift", "-k", "b"];
    let number = |number| ["-M", "ctrl", "-M", "shift", "-k", number];
    // The command moves the client that was used last.
    keyboard.press(&case.desktop, &["-k", "a"]);
    case.action(&["switch-session", "destination"]);
    case.no_app("the other session");
    keyboard.press(&case.desktop, &bookmark);

    // Each slide moves the app in or out with its session. The edge of the screen can cut it off.
    for (key, arrives) in [("1", true), ("2", false)] {
        keyboard.press(&case.desktop, &number(key));
        case.until_screen("the slide", |screen| {
            let Some(screen) = screen else {
                return (!arrives).then_some(());
            };
            assert!(screen.whole(), "{screen:?}");
            let rows = |screen: OnScreen| (screen.bounds.1, screen.bounds.3);
            assert_eq!(rows(screen), rows(first));
            (arrives && screen == first).then_some(())
        });
    }
    keyboard.press(&case.desktop, &number("1"));
    case.whole_app("the app's session again", |screen| screen == first);

    restart.coordinate(None, false);
    window.event("promoted");
    app.picture(window, Some("promoted"), |_| true);
    case.whole_app("after the update", |screen| screen == first);
}

/// A pane's pid, from the file its script writes when it starts.
fn pane_pid(root: &Path, name: &str) -> i32 {
    let path = root.join(name);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(pid) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// The background colour the typed line selects. No theme draws it.
const PROBE: [u8; 3] = [19, 197, 122];

/// S1 (#259): a source update ("Update Yinz from local main") replaces a local native window
/// with the pinned build. The artifact is the stripped, marked real `yinz` of
/// `source_fixture_release`, shared by the server and the window's separate installation, which
/// starts with nothing prepared: the coordinator streams the artifact to the window's own
/// participant, prepares and publishes it there, and the window execs it. Its successor is the
/// real `yinz`, not the shim. Readiness (`verify_source_readiness`) accepts the replacement
/// server and the promoted successor only with the pinned digest. Afterwards the installed and
/// running digests agree, the panes' processes are the same, the successor's keyboard input
/// reaches a pane and the pane's output is drawn in the successor's window, and the successor's
/// clipboard serves a pane's copy.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_source_update_runs_the_pinned_build() {
    use crate::live_update::artifacts::{archive_path, digest_file};
    use std::os::unix::fs::MetadataExt;
    let case = Case::start("s1-x11", Backend::X11, Stage::Source);
    let restart = &case.restart;
    let root = restart.fixture.root.path();
    let panes = [
        pane_pid(root, "first-input.pid"),
        pane_pid(root, "second-input.pid"),
    ];
    let source = restart.source.pid();
    let installed = fs::metadata(&restart.window.executable).unwrap().ino();
    let artifact = restart.release.source.as_ref().unwrap().artifacts[0].clone();
    assert_ne!(
        digest_file(&restart.window.executable).unwrap(),
        artifact.binary_sha256,
        "the window starts from another image"
    );

    restart.coordinate(None, false);

    // (1) Complete with the window restarted: readiness verified both source identities.
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.restarted_clients.contains(&restart.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    // (2) The artifact was streamed to the window's own installation.
    let received =
        archive_path(&restart.window.data(), &restart.operation, &artifact.target).unwrap();
    assert_eq!(digest_file(&received).unwrap(), artifact.sha256);
    // (3) The installed and running digests are the pinned executable's.
    assert_ne!(
        fs::metadata(&restart.window.executable).unwrap().ino(),
        installed,
        "Publish installed a new inode"
    );
    assert_eq!(
        digest_file(&restart.window.executable).unwrap(),
        artifact.binary_sha256
    );
    assert_eq!(restart.source.pid(), source, "a real execve");
    assert_eq!(
        digest_file(Path::new(&format!("/proc/{source}/exe"))).unwrap(),
        artifact.binary_sha256,
        "the window process runs the pinned executable"
    );
    assert_eq!(
        super::native_restart::running_image(source),
        yinz_client::update::resume::ExecutableIdentity::of_path(&restart.window.executable)
            .unwrap(),
        "the window process runs the published installation"
    );
    let inventory = restart.inventory();
    assert_eq!(
        inventory.running_binary_sha256.as_deref(),
        Some(artifact.binary_sha256.as_str())
    );
    let resumed = restart.resumed();
    assert_eq!(resumed.len(), 1, "{inventory:?}");
    let successor = inventory
        .clients
        .iter()
        .find(|client| client.id == resumed[0])
        .unwrap();
    assert!(
        successor.native_update && successor.supports_source_update,
        "{successor:?}"
    );
    // The successor's own participant attests its running image's source identity.
    let attested: Installation =
        serde_json::from_value(Peer::connect(&restart.fixture.socket()).participant(
            &restart.operation,
            successor.id,
            ParticipantRequest::Inventory,
        ))
        .unwrap();
    assert_eq!(attested.executable, restart.window.executable);
    assert_eq!(
        attested.capabilities.source_binary_sha256.as_deref(),
        Some(artifact.binary_sha256.as_str())
    );
    assert!(attested.capabilities.native_source_update);
    // (4) The panes' processes survived the update unchanged.
    assert_eq!(
        [
            pane_pid(root, "first-input.pid"),
            pane_pid(root, "second-input.pid")
        ],
        panes
    );
    for pid in panes {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            .expect("the pane process survives the source update");
    }
    // (5) Input and output, before any other pane opens: the line typed into the successor's
    // window reaches the first pane, whose echo selects a background colour, and the window
    // draws it.
    let x11 = X11::connect(case.desktop.display.as_deref().unwrap());
    let window = x11.window_of(source);
    assert_eq!(
        x11.pixels(window, PROBE, 8),
        0,
        "nothing draws the probe colour yet"
    );
    let line = format!(
        "\x1b[48;2;{};{};{}m{}x259",
        PROBE[0],
        PROBE[1],
        PROBE[2],
        " ".repeat(24)
    );
    x11.type_into(window, &format!("{line}\r"));
    let input = root.join("first-input");
    let deadline = Instant::now() + TIMEOUT;
    while !fs::read_to_string(&input).is_ok_and(|text| text.contains(&line)) {
        assert!(
            Instant::now() < deadline,
            "the typed line never reached the pane: {:?}",
            fs::read_to_string(&input)
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
    // 24 cells of the colour, at least a few pixels each.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let drawn = x11.pixels(window, PROBE, 8);
        if drawn >= 24 * 16 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the window drew {drawn} pixels of the echoed colour"
        );
        std::thread::park_timeout(Duration::from_millis(50));
    }
    // (6) The successor's clipboard serves a pane's copy.
    case.copy("after the source update");
    case.wait_paste("after the source update");
}
