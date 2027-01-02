use crate::{
    socket::Directory,
    wire::{self, Packet, Request, Update, View},
    Apps, Launch, News, Pane, Picture, Session,
};
use nix::sys::termios::{tcflush, FlushArg};
use smithay::reexports::rustix::io::ioctl_fionread;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use test_app::{background, frame_pixel, CLOSED, MINIMUM, PART, PATCH, PATCH_PLACE, PATCH_SIZE};
use yinz_test_support::{default_timeout, reexec_test, reexec_test_with, Watched};

#[path = "test_app.rs"]
mod test_app;

/// Says which part the test app plays.
pub(crate) const APP_PART: &str = PART;
const KEYMAPS: &str = "/usr/share/X11/xkb";
const WINDOW: (usize, usize) = (1280, 720);
const PANE: &str = "abcdef012345";

/// Not a test of its own: the other tests start it as their app.
#[test]
fn app() {
    if let Ok(part) = std::env::var(PART) {
        test_app::run(&part);
    }
}

/// Everything logged by this process. Tests can share it, so each looks for its own lines.
pub(crate) fn log_lines() -> &'static Watched<Vec<String>> {
    struct Lines(Watched<Vec<String>>);
    impl log::Log for Lines {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            if record.target().starts_with("yinz_display") {
                self.0.lock().push(record.args().to_string());
            }
        }
        fn flush(&self) {}
    }
    static LINES: OnceLock<Lines> = OnceLock::new();
    let mut first = false;
    let lines = LINES.get_or_init(|| {
        first = true;
        Lines(Watched::default())
    });
    if first {
        log::set_logger(lines).unwrap();
        log::set_max_level(log::LevelFilter::Info);
    }
    &lines.0
}

struct Opened {
    session: Session,
    sockets: TempDir,
}

fn start(command: &str, args: &[OsString], keymaps: &Path) -> (anyhow::Result<Session>, TempDir) {
    start_in(command, args, keymaps, tempfile::tempdir().unwrap())
}

fn start_in(
    command: &str,
    args: &[OsString],
    keymaps: &Path,
    sockets: TempDir,
) -> (anyhow::Result<Session>, TempDir) {
    log_lines();
    let session = Session::start(&Launch {
        command: OsStr::new(command),
        args,
        sockets: sockets.path(),
        keymaps,
        pane: Some(Pane {
            reference: PANE,
            sockets: &app_sockets(&sockets),
        }),
    });
    (session, sockets)
}

fn app_sockets(sockets: &TempDir) -> PathBuf {
    sockets.path().join(".apps")
}

/// What the display left in its directory, other than the directory for panes.
fn left(sockets: &TempDir) -> Vec<PathBuf> {
    let files = |path: &Path| -> Vec<_> {
        path.read_dir()
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .collect()
    };
    let apps = app_sockets(sockets);
    let mut left = files(&apps);
    left.extend(
        files(sockets.path())
            .into_iter()
            .filter(|path| *path != apps),
    );
    left
}

/// The real window's end, with the app's pane in it. The user is there, unless the test says
/// otherwise.
struct Window {
    apps: Apps,
    /// The size of every picture that came, or none.
    history: Vec<Option<(usize, usize)>>,
    picture: Option<Picture>,
}

impl Window {
    fn new(sockets: &Path) -> Self {
        let apps = Apps::start(sockets.to_owned(), || true).unwrap();
        apps.focus(true);
        Self {
            apps,
            history: Vec::new(),
            picture: None,
        }
    }

    fn show(&self, (width, height): (usize, usize)) {
        let view = View {
            width: width as u32,
            height: height as u32,
            focused: true,
        };
        self.apps.show(BTreeMap::from([(PANE.to_owned(), view)]));
    }

    fn hide(&self) {
        self.apps.show(BTreeMap::new());
    }

    /// Take the pictures that came, as a window that draws each of them at once.
    fn draw(&mut self) {
        for News {
            pane,
            connection,
            picture,
        } in self.apps.news()
        {
            assert_eq!(pane, PANE);
            if picture.is_some() {
                self.apps.presented(connection);
            }
            self.history.push(
                picture
                    .as_ref()
                    .map(|picture| (picture.width(), picture.height())),
            );
            self.picture = picture;
        }
    }

    fn size(&self) -> Option<(usize, usize)> {
        *self.history.last()?
    }
}

/// A window's end without a thread, to see exactly what the app sends and when.
struct Peer(OwnedFd);

impl Peer {
    fn connect(app: &mut Opened) -> Self {
        let sockets = app_sockets(&app.sockets);
        let socket = Directory::open(&sockets).unwrap().connect(PANE).unwrap();
        let peer = Self(socket.expect("the app waits for windows"));
        assert_eq!(peer.packet(app).greeting(), Some(wire::VERSION));
        peer
    }

    fn ask(&self, request: Request) {
        request.send(&self.0).unwrap();
    }

    fn show(&self, width: u32, height: u32, focused: bool) {
        self.ask(Request::Show(View {
            width,
            height,
            focused,
        }));
    }

    fn packet(&self, app: &mut Opened) -> Packet {
        app.wait_for("the app to send something", |_| {
            match wire::receive(&self.0) {
                Ok(packet) => Some(packet.expect("the app keeps this connection")),
                Err(error) => {
                    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                    None
                },
            }
        })
    }

    /// The number and the size of the next picture of an animation.
    fn frame(&self, app: &mut Opened) -> (u32, usize, usize) {
        let Update::Picture(picture) = Update::read(self.packet(app)).unwrap() else {
            panic!("the app's window vanished");
        };
        let count = picture.pixels()[0] & 0x00ff_ffff;
        assert!(picture
            .pixels()
            .iter()
            .all(|pixel| *pixel == frame_pixel(count)));
        (count, picture.width(), picture.height())
    }

    /// Answer each picture at once, until one has this size. An older one can come first, and
    /// the app can have been elsewhere in between.
    fn draws(&self, app: &mut Opened, size: (usize, usize)) {
        loop {
            if let Update::Picture(picture) = Update::read(self.packet(app)).unwrap() {
                self.ask(Request::Presented);
                if (picture.width(), picture.height()) == size {
                    return;
                }
            }
        }
    }

    /// The app is in this window and stays. At most one picture waits from before, as each of
    /// them waits for an answer.
    fn has_app(&self, app: &mut Opened, size: (usize, usize)) {
        for _ in 0..3 {
            self.draws(app, size);
        }
    }

    /// The app has sent nothing that this has not read.
    fn assert_quiet(&self) {
        assert!(
            matches!(wire::receive(&self.0), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}

fn open(command: &str, args: &[&str]) -> Opened {
    open_in(command, args, tempfile::tempdir().unwrap())
}

fn open_in(command: &str, args: &[&str], sockets: TempDir) -> Opened {
    let args: Vec<_> = args.iter().map(OsString::from).collect();
    let (session, sockets) = start_in(command, &args, KEYMAPS.as_ref(), sockets);
    Opened {
        session: session.unwrap(),
        sockets,
    }
}

/// Open the test app. `env` becomes the app, so the display still watches the right process.
fn open_part(part: &str) -> Opened {
    open_part_in(part, tempfile::tempdir().unwrap())
}

fn open_part_in(part: &str, sockets: TempDir) -> Opened {
    let args = part_args(part);
    open_in("env", &args.each_ref().map(String::as_str), sockets)
}

/// The arguments of `env` that start the test app.
fn part_args(part: &str) -> [String; 5] {
    let binary = std::env::current_exe().unwrap();
    [
        format!("{PART}={part}"),
        binary.to_str().unwrap().to_owned(),
        "--exact".to_owned(),
        "tests::app".to_owned(),
        "--nocapture".to_owned(),
    ]
}

impl Opened {
    /// End the app, and keep its directory.
    fn end(self) -> TempDir {
        drop(self.session);
        self.sockets
    }

    /// Run the display until `done` returns something.
    fn wait_for<T>(&mut self, what: &str, done: impl Fn(&Session) -> Option<T>) -> T {
        let deadline = Instant::now() + default_timeout();
        loop {
            if let Some(result) = done(&self.session) {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; status {:?}, log {:#?}",
                self.session.status(),
                log_lines().get()
            );
            self.session
                .dispatch(Some(Duration::from_millis(100)))
                .unwrap();
        }
    }

    fn wait_for_line(&mut self, line: &str) {
        self.wait_for(line, |_| {
            log_lines().get().contains(&line.to_owned()).then_some(())
        });
    }

    fn wait_for_exit(&mut self) -> i32 {
        self.wait_for("the app to exit", Session::status)
    }

    fn window(&self) -> Window {
        Window::new(&app_sockets(&self.sockets))
    }

    /// Run the display and a window until the window has what `done` wants.
    fn wait_in<T>(
        &mut self,
        window: &mut Window,
        what: &str,
        done: impl Fn(&Window) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + default_timeout();
        loop {
            window.draw();
            if let Some(result) = done(window) {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; pictures {:?}, status {:?}, log {:#?}",
                window.history,
                self.session.status(),
                log_lines().get()
            );
            self.session
                .dispatch(Some(Duration::from_millis(10)))
                .unwrap();
        }
    }
}

/// Wait for something outside the display.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + default_timeout();
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

/// The window of the test app: its background, with a half transparent patch.
fn expected_pixel(x: usize, y: usize) -> u32 {
    let below = background(x, y) | 0xff00_0000;
    let (left, top) = PATCH_PLACE;
    if !(left..left + PATCH_SIZE.0).contains(&x) || !(top..top + PATCH_SIZE.1).contains(&y) {
        return below;
    }
    let channel = |shift: u32| {
        let (above, below) = (PATCH >> shift & 0xff, below >> shift & 0xff);
        let hidden = 255 - (PATCH >> 24);
        ((f64::from(above) + f64::from(below * hidden) / 255.0).round() as u32) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

#[test]
fn a_window_gets_an_exact_picture() {
    let mut app = open_part("window");
    app.wait_for_line("env: output (1280, 720) scale 1");
    app.wait_for_line("env: window (1280, 720)");
    let mut window = app.window();
    window.show(WINDOW);
    let picture = app.wait_in(&mut window, "the picture", |window| window.picture.clone());
    assert_eq!((picture.width(), picture.height()), WINDOW);
    for (at, pixel) in picture.pixels().iter().enumerate() {
        let (x, y) = (at % WINDOW.0, at / WINDOW.0);
        assert_eq!(*pixel, expected_pixel(x, y), "pixel {x},{y}: {pixel:08x}");
    }
    // The app has its buffer back and its frame callback. It then overwrites the buffer.
    app.wait_for_line("env: buffer reused");

    app.session.close();
    assert_eq!(app.wait_for_exit(), CLOSED);
    drop(app.session);
    assert_eq!(left(&app.sockets), [] as [PathBuf; 0]);
}

#[test]
fn a_hidden_app_window_can_come_back() {
    let mut app = open_part("hide");
    let mut window = app.window();
    window.show(WINDOW);
    // The subsurface belongs to the window, and comes back with it.
    let back = (PATCH_PLACE.0 + PATCH_SIZE.0, PATCH_PLACE.1 + PATCH_SIZE.1);
    app.wait_in(&mut window, "the window to come back", |window| {
        (window.size() == Some(back)).then_some(())
    });
    assert_eq!(window.history, [Some(WINDOW), None, Some(back)]);
}

#[test]
fn another_window_and_a_popup_are_closed() {
    let mut app = open_part("more-windows");
    app.wait_for_line("env: second window closed");
    app.wait_for_line("env: popup dismissed");
    app.wait_for_line("closing another window of env: a pane shows only one");
    app.wait_for_line("dismissing a popup of env: a pane shows only the window");
    assert_eq!(app.session.status(), None, "the app still runs");
    let mut window = app.window();
    window.show(WINDOW);
    app.wait_in(&mut window, "the first window", |window| {
        (window.size() == Some(WINDOW)).then_some(())
    });
}

#[test]
fn an_app_finds_a_window_that_was_there_first() {
    let sockets = tempfile::tempdir().unwrap();
    // The window creates the directory that it watches.
    let mut window = Window::new(&app_sockets(&sockets));
    window.show((64, 48));
    wait_until("the window to watch", || app_sockets(&sockets).is_dir());
    let mut app = open_part_in("frames", sockets);
    app.wait_in(&mut window, "the picture", |window| {
        (window.size() == Some((64, 48))).then_some(())
    });
}

#[test]
fn an_app_follows_the_size_and_visibility_of_its_pane() {
    let mut app = open_part("frames");
    app.wait_for_line("env: drew 1 at 1280x720");
    let mut window = app.window();
    for size in [(64, 48), (80, 20)] {
        window.show(size);
        app.wait_in(&mut window, "a picture of the pane's size", |window| {
            (window.size() == Some(size)).then_some(())
        });
    }
    // The last size of a hidden pane stays.
    window.hide();
    app.wait_for_line("env: asked for 80x20 suspended");
    window.show((70, 30));
    app.wait_in(
        &mut window,
        "a picture after the pane came back",
        |window| (window.size() == Some((70, 30))).then_some(()),
    );
}

/// The log tells why the pane keeps its text, once and only after the app knew the pane's size.
#[test]
fn an_app_with_a_larger_minimum_size_is_logged_once() {
    // Apps of other tests in the same process can be logged for their sizes too.
    if reexec_test() {
        return;
    }
    let mut app = open_part("minimum");
    app.wait_for_line("env: drew 1280x720");
    // The window gets this picture first. The app had not heard of the pane's size then.
    let window = Peer::connect(&mut app);
    for (width, height) in [(64, 48), (80, 20)] {
        window.show(width, height, true);
        window.draws(&mut app, MINIMUM);
    }
    window.show(400, 250, true);
    window.draws(&mut app, (400, 250));
    let logged = log_lines().get();
    let logged: Vec<_> = logged
        .iter()
        .filter(|line| line.contains(" pixels for a pane of "))
        .collect();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(
        logged[0].starts_with("env drew 300x200 pixels for a pane of 64x48."),
        "{logged:?}"
    );
}

/// Run a part of the test app as `yinz open` does, in the terminal that is this process's stdin.
/// `shown` is the size of its pane in a window, and the size of the picture to wait for there.
/// Then the user types a line, and the app ends. Returns whether the line waits for the next
/// program.
fn typed_line_stays(
    part: &str,
    shown: Option<((usize, usize), (usize, usize))>,
    mut keyboard: &std::fs::File,
) -> bool {
    log_lines().lock().clear();
    let sockets = tempfile::tempdir().unwrap();
    let apps = app_sockets(&sockets);
    let args = part_args(part).map(OsString::from);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _window = shown.map(|(pane, drawn)| {
                let mut window = Window::new(&apps);
                window.show(pane);
                wait_until("the picture", || {
                    window.draw();
                    window.size() == Some(drawn)
                });
                window
            });
            if shown.is_none() {
                log_lines().wait_until("the app to draw", default_timeout(), |lines| {
                    let drew = |line: &String| line.starts_with("env: drew 1 at ");
                    lines.iter().any(drew).then_some(())
                });
            }
            keyboard.write_all(b"typed\n").unwrap();
            let mut echo = Vec::new();
            while !echo.ends_with(b"typed\r\n") {
                let mut bytes = [0; 64];
                let count = keyboard.read(&mut bytes).unwrap();
                echo.extend_from_slice(&bytes[..count]);
            }
            signal_hook::low_level::raise(signal_hook::consts::SIGTERM).unwrap();
        });
        let status = crate::run(&Launch {
            command: OsStr::new("env"),
            args: &args,
            sockets: sockets.path(),
            keymaps: KEYMAPS.as_ref(),
            pane: Some(Pane {
                reference: PANE,
                sockets: &apps,
            }),
        });
        assert_eq!(status.unwrap(), CLOSED);
    });
    ioctl_fionread(std::io::stdin()).unwrap() > 0
}

/// The user cannot see what they type while a picture hides it, so no shell must run it later.
/// What they could see stays, as it does for any other program.
#[test]
fn only_a_line_that_was_typed_over_a_picture_is_discarded() {
    if reexec_test() {
        return;
    }
    let pty = nix::pty::openpty(None, None).unwrap();
    nix::unistd::setsid().unwrap();
    // SAFETY: both only change this process's stdin and its terminal. It is not a group's leader.
    unsafe {
        assert_eq!(libc::dup2(pty.slave.as_raw_fd(), 0), 0);
        assert_eq!(libc::ioctl(0, libc::TIOCSCTTY, 0), 0);
    }
    let keyboard = std::fs::File::from(pty.master);
    let pane = (64, 48);
    for (part, shown, stays) in [
        ("frames", None, true),
        ("minimum", Some((pane, MINIMUM)), true),
        ("frames", Some((pane, pane)), false),
    ] {
        assert_eq!(typed_line_stays(part, shown, &keyboard), stays, "{shown:?}");
        tcflush(std::io::stdin(), FlushArg::TCIFLUSH).unwrap();
    }

    // The app runs in the background, and the line is for another program.
    let mut front = std::process::Command::new("sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = nix::unistd::Pid::from_raw(front.id() as i32);
    nix::unistd::tcsetpgrp(std::io::stdin(), group).unwrap();
    assert!(typed_line_stays("frames", Some((pane, pane)), &keyboard));
    let logged = log_lines().get();
    assert!(
        !logged.iter().any(|line| line.contains("could not discard")),
        "{logged:?}"
    );
    front.kill().unwrap();
    front.wait().unwrap();
}

#[test]
fn an_app_is_in_the_window_that_the_user_is_in() {
    let sockets = tempfile::tempdir().unwrap();
    let [mut first, mut second] = [(); 2].map(|()| Window::new(&app_sockets(&sockets)));
    second.apps.focus(false);
    first.show((64, 48));
    second.show((80, 20));
    wait_until("a window to watch", || app_sockets(&sockets).is_dir());
    // Both windows find the new app, in any order.
    let mut app = open_part_in("frames", sockets);
    let shows = |window: &Window, size| (window.size() == Some(size)).then_some(());
    let ended = |window: &Window| (window.history.last() == Some(&None)).then_some(());
    app.wait_in(&mut first, "the user's window", |window| {
        shows(window, (64, 48))
    });

    first.apps.focus(false);
    second.apps.focus(true);
    app.wait_in(&mut second, "the second window", |window| {
        shows(window, (80, 20))
    });
    app.wait_in(&mut first, "the first window to lose the app", ended);

    // A change in the first window does not take the app back. The user's return does.
    first.show((50, 50));
    second.apps.focus(false);
    first.apps.focus(true);
    app.wait_in(&mut first, "the first window to take the app", |window| {
        shows(window, (50, 50))
    });
    app.wait_in(&mut second, "the second window to lose the app", ended);

    // The app does not wait for the user when its window goes.
    drop(first);
    app.wait_in(&mut second, "the window that is left", |window| {
        shows(window, (80, 20))
    });
}

/// Each step in every order that two windows can take it.
#[test]
fn a_window_behind_another_gets_only_an_app_that_no_other_shows() {
    let mut app = open_part("frames");
    app.wait_for_line("env: drew 1 at 1280x720");
    let (front, behind) = (Peer::connect(&mut app), Peer::connect(&mut app));
    let come = || {
        front.show(64, 48, true);
        front.ask(Request::Take);
    };

    // The window behind finds a new app first, and loses it before it has drawn the picture.
    behind.show(80, 20, false);
    assert_eq!(behind.frame(&mut app), (1, 1280, 720));
    come();
    assert_eq!(
        Update::read(behind.packet(&mut app)).unwrap(),
        Update::NoPicture
    );
    front.has_app(&mut app, (64, 48));
    // It has to answer that picture before it gets another one.
    front.ask(Request::Hide);
    behind.show(81, 20, false);
    app.wait_for_line("env: asked for 81x20");
    behind.assert_quiet();
    behind.ask(Request::Presented);
    behind.has_app(&mut app, (81, 20));
    come();
    front.has_app(&mut app, (64, 48));

    // Another pane fills the tab in both windows for a while.
    for [front_hides_first, front_shows_first] in
        [[true, true], [true, false], [false, true], [false, false]]
    {
        if front_hides_first {
            front.ask(Request::Hide);
            behind.ask(Request::Hide);
        } else {
            behind.ask(Request::Hide);
            front.ask(Request::Hide);
        }
        if front_shows_first {
            come();
            behind.show(80, 20, false);
        } else {
            behind.show(80, 20, false);
            come();
        }
        front.has_app(&mut app, (64, 48));
    }

    drop(front);
    behind.has_app(&mut app, (80, 20));
    // A new window that opens behind this one waits as well.
    let next = Peer::connect(&mut app);
    next.show(70, 30, false);
    behind.has_app(&mut app, (80, 20));
    next.assert_quiet();
    behind.ask(Request::Hide);
    next.has_app(&mut app, (70, 30));
}

#[test]
fn an_app_outlives_its_windows_and_a_window_its_apps() {
    let mut app = open_part("frames");
    let mut window = app.window();
    window.show((64, 48));
    app.wait_in(&mut window, "the first window", |window| {
        (window.size() == Some((64, 48))).then_some(())
    });
    drop(window);
    app.wait_for_line("env: asked for 64x48 suspended");

    let mut window = app.window();
    window.show((80, 20));
    app.wait_in(&mut window, "the next window", |window| {
        (window.size() == Some((80, 20))).then_some(())
    });
    let sockets = app.end();
    wait_until("the app to leave", || {
        window.draw();
        window.history.last() == Some(&None)
    });
    let mut app = open_part_in("frames", sockets);
    app.wait_in(&mut window, "a new app in the pane", |window| {
        (window.size() == Some((80, 20))).then_some(())
    });
}

/// Sending the next picture only when the last one is on the screen keeps an app from drawing
/// what nobody sees.
#[test]
fn an_app_draws_once_for_each_presented_picture() {
    let mut app = open_part("frames");
    app.wait_for_line("env: drew 1 at 1280x720");
    let window = Peer::connect(&mut app);
    window.assert_quiet();
    window.show(64, 48, false);
    // The picture that it had already comes first.
    assert_eq!(window.frame(&mut app), (1, 1280, 720));
    app.wait_for_line("env: asked for 64x48");
    window.assert_quiet();
    for count in 2..6 {
        window.ask(Request::Presented);
        assert_eq!(window.frame(&mut app), (count, 64, 48));
    }

    // A hidden app may end its frame, and then draws one more that it keeps.
    window.ask(Request::Hide);
    app.wait_for_line("env: asked for 64x48 suspended");
    window.ask(Request::Presented);
    app.wait_for_line("env: drew 6 at 64x48");
    window.assert_quiet();
    // A second report does not count for the next picture.
    window.ask(Request::Presented);
    window.show(64, 48, true);
    assert_eq!(window.frame(&mut app), (6, 64, 48));
    app.wait_for_line("env: asked for 64x48 active");
    window.assert_quiet();
}

#[test]
fn a_shown_app_goes_on_when_it_has_nothing_new() {
    let mut app = open_part("unchanged");
    let window = Peer::connect(&mut app);
    window.show(1280, 720, true);
    window.packet(&mut app);
    window.ask(Request::Presented);
    app.wait_for_line("env: went on without a change");
    window.assert_quiet();
}

#[test]
fn a_shown_app_without_contents_goes_on() {
    let mut app = open_part("empty");
    let window = Peer::connect(&mut app);
    window.show(64, 48, true);
    app.wait_for_line("env: framed without contents");
    window.assert_quiet();
}

#[test]
fn closing_ends_the_wait_for_a_window() {
    for shown in [false, true] {
        let mut app = open_part("close-after-frame");
        app.wait_for_line("env: waiting for a frame");
        let window = Peer::connect(&mut app);
        if shown {
            // The window never presents this picture.
            window.show(64, 48, true);
            window.packet(&mut app);
        }
        app.session.close();
        assert_eq!(app.wait_for_exit(), CLOSED);
    }
}

#[test]
fn a_window_that_makes_no_sense_loses_the_app() {
    let mut app = open_part("frames");
    let window = Peer::connect(&mut app);
    window.show(0, 48, true);
    let gone = |app: &mut Opened, window: &Peer| {
        app.wait_for("the connection to end", |_| {
            matches!(wire::receive(&window.0), Ok(None)).then_some(())
        });
    };
    gone(&mut app, &window);
    // A window that only looked does not disturb the one that shows the app.
    let window = Peer::connect(&mut app);
    window.show(64, 48, true);
    window.frame(&mut app);
    drop(Peer::connect(&mut app));
    window.ask(Request::Presented);
    window.frame(&mut app);
}

#[test]
fn a_second_app_in_a_pane_runs_without_a_window() {
    let mut first = open_part("frames");
    first.wait_for_line("env: drew 1 at 1280x720");
    let script = "echo second; exit 4";
    let mut second = open_in("sh", &["-c", script], first.sockets);
    assert_eq!(second.wait_for_exit(), 4);
    let line = format!("no window can show sh: another app is running in pane {PANE}");
    assert!(
        log_lines().get().contains(&line),
        "{:#?}",
        log_lines().get()
    );
    first.sockets = second.end();
    // The first app still has its socket.
    Peer::connect(&mut first);
}

/// GTK 4 apps exit without one.
#[test]
fn an_app_gets_a_data_device_for_its_seat() {
    let mut app = open_part("data-device");
    app.wait_for_line("env: data device ready");
    assert_eq!(app.session.status(), None, "the app still runs");
}

#[test]
fn an_app_that_ignores_the_close_request_is_killed() {
    let mut app = open_part("ignore-close");
    app.wait_for_line("env: ready");
    let asked = Instant::now();
    app.session.close();
    // Asking again does not give the app more time.
    app.session.close();
    assert_eq!(app.wait_for_exit(), 128 + libc::SIGKILL);
    assert!(asked.elapsed() >= Duration::from_millis(1500));
}

#[test]
fn an_app_without_a_window_is_asked_with_a_signal() {
    let script = "trap 'exit 5' TERM; echo waiting for a signal; sleep 1000 & wait";
    let mut app = open("sh", &["-c", script]);
    app.wait_for_line("sh: waiting for a signal");
    app.session.close();
    assert_eq!(app.wait_for_exit(), 5);
}

#[test]
fn an_exit_ends_the_apps_group_and_keeps_its_last_output() {
    let mut app = open(
        "sh",
        &[
            "-c",
            "sleep 1000 & echo left $!; printf 'last words' >&2; exit 7",
        ],
    );
    assert_eq!(app.wait_for_exit(), 7);
    let lines = log_lines().get();
    assert!(lines.contains(&"sh: last words".to_owned()), "{lines:#?}");
    let left = lines
        .iter()
        .find_map(|line| line.strip_prefix("sh: left "))
        .unwrap();
    // A killed process stays in the list until its new parent reaps it.
    let stat = format!("/proc/{left}/stat");
    app.wait_for("the app's group to end", |_| {
        std::fs::read_to_string(&stat)
            .map_or(true, |stat| stat.contains(") Z ") || stat.contains(") X "))
            .then_some(())
    });
}

#[test]
fn an_app_finds_only_its_own_display() {
    if reexec_test_with(|test| {
        test.env("DISPLAY", ":9")
            .env("WAYLAND_SOCKET", "9")
            .env("XDG_SESSION_TYPE", "tty")
            .env("QT_QPA_PLATFORM", "xcb");
    }) {
        return;
    }
    let script = r#"echo "x11 ${DISPLAY-unset} socket ${WAYLAND_SOCKET-unset}"
        echo "session $XDG_SESSION_TYPE qt $QT_QPA_PLATFORM"
        test -S "$WAYLAND_DISPLAY" && echo "display $WAYLAND_DISPLAY"
        stat -c 'mode %a' "${WAYLAND_DISPLAY%/*}""#;
    let mut app = open("sh", &["-c", script]);
    assert_eq!(app.wait_for_exit(), 0);
    let lines = log_lines().get();
    assert!(
        lines.contains(&"sh: x11 unset socket unset".to_owned()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"sh: session wayland qt wayland".to_owned()),
        "{lines:#?}"
    );
    assert!(lines.contains(&"sh: mode 700".to_owned()), "{lines:#?}");
    let display = lines
        .iter()
        .find_map(|line| line.strip_prefix("sh: display "))
        .unwrap();
    assert!(Path::new(display).starts_with(app.sockets.path()));
}

#[test]
fn an_app_that_cannot_start_leaves_nothing_behind() {
    let (session, sockets) = start("/missing/some-app", &[], KEYMAPS.as_ref());
    let error = format!("{:#}", session.err().unwrap());
    assert!(
        error.starts_with("could not start some-app: No such file"),
        "{error}"
    );
    assert_eq!(left(&sockets), [] as [PathBuf; 0]);
}

#[test]
fn missing_keymaps_are_named_before_the_app_starts() {
    let directory = tempfile::tempdir().unwrap();
    let (keymaps, started) = (directory.path().join("xkb"), directory.path().join("ran"));
    let (session, sockets) = start("touch", &[started.clone().into()], &keymaps);
    let error = format!("{:#}", session.err().unwrap());
    assert!(error.contains(keymaps.to_str().unwrap()), "{error}");
    assert!(!started.exists());
    assert_eq!(left(&sockets), [] as [PathBuf; 0]);
}

#[test]
fn keymaps_that_do_not_load_are_named_before_the_app_starts() {
    // A directory without keymaps.
    if reexec_test_with(|test| {
        test.env("XKB_CONFIG_ROOT", env!("CARGO_MANIFEST_DIR"));
    }) {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let started = directory.path().join("ran");
    let keymaps = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (session, _sockets) = start("touch", &[started.clone().into()], keymaps);
    let error = format!("{:#}", session.err().unwrap());
    assert!(
        error.starts_with(&format!("load a keymap from {}", keymaps.display())),
        "{error}"
    );
    assert!(!started.exists());
}

#[test]
fn a_system_that_can_run_apps_is_recognized_without_one() {
    let sockets = tempfile::tempdir().unwrap();
    crate::check(sockets.path(), KEYMAPS.as_ref()).unwrap();
    assert_eq!(left(&sockets), [] as [PathBuf; 0]);
    let missing = sockets.path().join("missing");
    for (sockets, keymaps) in [
        (sockets.path(), missing.as_path()),
        (&missing, KEYMAPS.as_ref()),
    ] {
        let error = format!("{:#}", crate::check(sockets, keymaps).unwrap_err());
        assert!(error.contains(missing.to_str().unwrap()), "{error}");
    }
}
