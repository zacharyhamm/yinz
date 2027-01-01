use crate::{Launch, Picture, Session};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use test_app::{background, CLOSED, PART, PATCH, PATCH_PLACE, PATCH_SIZE};
use yinz_test_support::{default_timeout, reexec_test_with, Watched};

#[path = "test_app.rs"]
mod test_app;

const KEYMAPS: &str = "/usr/share/X11/xkb";
const WINDOW: (usize, usize) = (1280, 720);

/// Not a test of its own: the other tests start it as their app.
#[test]
fn app() {
    if let Ok(part) = std::env::var(PART) {
        test_app::run(&part);
    }
}

/// Everything logged by this process. Tests can share it, so each looks for its own lines.
fn log_lines() -> &'static Watched<Vec<String>> {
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
    log_lines();
    let sockets = tempfile::tempdir().unwrap();
    let session = Session::start(&Launch {
        command: OsStr::new(command),
        args,
        sockets: sockets.path(),
        keymaps,
    });
    (session, sockets)
}

fn open(command: &str, args: &[&str]) -> Opened {
    let args: Vec<_> = args.iter().map(OsString::from).collect();
    let (session, sockets) = start(command, &args, KEYMAPS.as_ref());
    Opened {
        session: session.unwrap(),
        sockets,
    }
}

/// Open the test app. `env` becomes the app, so the display still watches the right process.
fn open_part(part: &str) -> Opened {
    let binary = std::env::current_exe().unwrap();
    open(
        "env",
        &[
            &format!("{PART}={part}"),
            binary.to_str().unwrap(),
            "--exact",
            "tests::app",
            "--nocapture",
        ],
    )
}

impl Opened {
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

    fn picture(&self) -> &Picture {
        self.session.picture().expect("the window has a picture")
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
fn a_window_gets_its_size_and_keeps_an_exact_picture() {
    let mut app = open_part("window");
    app.wait_for_line("env: output (1280, 720) scale 1");
    app.wait_for_line("env: window (1280, 720)");
    // The app has its buffer back and its frame callback. It then overwrites the buffer.
    app.wait_for_line("env: buffer reused");
    let picture = app.picture();
    assert_eq!((picture.width(), picture.height()), WINDOW);
    for (at, pixel) in picture.pixels().iter().enumerate() {
        let (x, y) = (at % WINDOW.0, at / WINDOW.0);
        assert_eq!(*pixel, expected_pixel(x, y), "pixel {x},{y}: {pixel:08x}");
    }

    app.session.close();
    assert_eq!(app.wait_for_exit(), CLOSED);
    drop(app.session);
    assert_eq!(app.sockets.path().read_dir().unwrap().count(), 0);
}

#[test]
fn a_hidden_window_can_come_back() {
    let mut app = open_part("hide");
    let shown = |session: &Session| session.picture().map(|picture| picture.width());
    assert_eq!(app.wait_for("the window", shown), WINDOW.0);
    app.wait_for("the window to hide", |session| {
        session.picture().is_none().then_some(())
    });
    // The subsurface belongs to the window, and comes back with it.
    let width = app.wait_for("the window to come back", shown);
    assert_eq!(width, PATCH_PLACE.0 + PATCH_SIZE.0);
}

#[test]
fn another_window_and_a_popup_are_closed() {
    let mut app = open_part("more-windows");
    app.wait_for_line("env: second window closed");
    app.wait_for_line("env: popup dismissed");
    app.wait_for_line("closing another window of env: a pane shows only one");
    app.wait_for_line("dismissing a popup of env: a pane shows only the window");
    assert_eq!(app.session.status(), None, "the app still runs");
    assert_eq!((app.picture().width(), app.picture().height()), WINDOW);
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
            .env("XDG_SESSION_TYPE", "tty");
    }) {
        return;
    }
    let script = r#"echo "x11 ${DISPLAY-unset} socket ${WAYLAND_SOCKET-unset}"
        echo "session $XDG_SESSION_TYPE"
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
        lines.contains(&"sh: session wayland".to_owned()),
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
    assert_eq!(sockets.path().read_dir().unwrap().count(), 0);
}

#[test]
fn missing_keymaps_are_named_before_the_app_starts() {
    let directory = tempfile::tempdir().unwrap();
    let (keymaps, started) = (directory.path().join("xkb"), directory.path().join("ran"));
    let (session, sockets) = start("touch", &[started.clone().into()], &keymaps);
    let error = format!("{:#}", session.err().unwrap());
    assert!(error.contains(keymaps.to_str().unwrap()), "{error}");
    assert!(!started.exists());
    assert_eq!(sockets.path().read_dir().unwrap().count(), 0);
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
