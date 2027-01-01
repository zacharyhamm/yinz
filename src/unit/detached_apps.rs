//! Graphical apps outside any pane (#1664): production windows start them, each in a process of
//! the real `yinz`, and find them again. Nothing but the windows' own code can ask for one, and
//! that is not there yet, so the tests ask through the `native_restart` shim. The same shim is the
//! app.
use super::native_restart::{shim_binary, Proc, Restart, Stage};
use super::pane_apps::{attach, until};
use super::*;
use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use serde_json::Value;
use std::os::unix::net::UnixListener;
use yinz_types::session_update::ReleaseChannel;

/// An argument that must not get anywhere but to the app.
const SECRET: &str = "secret-argument";

/// An app outside any pane, in its own process.
pub(super) struct DetachedApp {
    pub(super) id: String,
    app: Pid,
    process: Pid,
    sockets: PathBuf,
}

/// The state of a process, and its parent.
fn status(process: Pid) -> Option<(String, Pid)> {
    let stat = fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
    // The name before this can contain anything.
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let state = fields.next()?.to_owned();
    Some((state, Pid::from_raw(fields.next()?.parse().ok()?)))
}

/// The parent of a process. None once it has ended, also if nobody has reaped it.
fn running(process: Pid) -> Option<Pid> {
    let (state, parent) = status(process)?;
    (!matches!(state.as_str(), "Z" | "X")).then_some(parent)
}

fn sockets(restart: &Restart) -> PathBuf {
    let session = restart.fixture.socket();
    session.with_file_name(yinz_runtime::session_socket::APP_SOCKET_DIR)
}

/// The names of the files that apps have now.
fn files(sockets: &Path) -> Vec<String> {
    let files = fs::read_dir(sockets).unwrap();
    files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn start(window: &mut Proc, command: &[&str]) {
    let command = serde_json::to_string(command).unwrap();
    window.input(&format!("app-start:{command}"));
}

/// Wait until every child of the window that ended is reaped. A zombie stays as long as its parent
/// does not ask for it.
fn assert_no_zombies(window: &Proc) {
    let window = Pid::from_raw(window.pid() as i32);
    until("the window to reap its children", || {
        let mut processes = fs::read_dir("/proc").unwrap().filter_map(|entry| {
            let name = entry.ok()?.file_name();
            status(Pid::from_raw(name.to_str()?.parse().ok()?))
        });
        let zombie = processes.any(|(state, parent)| state == "Z" && parent == window);
        (!zombie).then_some(())
    });
}

impl DetachedApp {
    /// Start the test app in `window`, as the `nth` one that it starts. Its pane is not open yet.
    pub(super) fn start(restart: &Restart, window: &mut Proc, nth: usize) -> Self {
        let file = restart.fixture.root.path().join("detached-app");
        let script = "printf '%s %s\\n' $$ $PPID > \"$0.new\" && mv \"$0.new\" \"$0\"\n\
                      exec \"$1\" > \"$0.log\" 2>&1";
        let (path, shim) = (file.display().to_string(), shim_binary());
        let part = "YINZ_DISPLAY_TEST_APP=frames";
        let shim = shim.display().to_string();
        start(
            window,
            &["env", part, "sh", "-c", script, &path, &shim, SECRET],
        );
        let id = window.nth("app-started", nth, |_| true).value["app"].clone();
        let pids = until("the app to start", || fs::read_to_string(&file).ok());
        fs::remove_file(&file).unwrap();
        let (app, process) = pids.trim().split_once(' ').unwrap();
        let app = Self {
            id: id.as_str().unwrap().to_owned(),
            app: Pid::from_raw(app.parse().unwrap()),
            process: Pid::from_raw(process.parse().unwrap()),
            sockets: sockets(restart),
        };
        app.assert_runs();
        assert_no_zombies(window);
        let window = Pid::from_raw(window.pid() as i32);
        assert_ne!(
            running(app.process),
            Some(window),
            "a window can be replaced"
        );
        app
    }

    /// Start the test app, and give it the pane that #1665 opens for it.
    pub(super) fn open(restart: &Restart, window: &mut Proc) -> Self {
        let app = Self::start(restart, window, 0);
        app.ask(window, "app-opened");
        app.settles(window, None);
        app
    }

    pub(super) fn ask(&self, window: &mut Proc, request: &str) {
        window.input(&format!("{request}:{}", self.id));
    }

    /// The same app and the same process as at the start, which no window has as a child.
    pub(super) fn assert_runs(&self) {
        assert_eq!(running(self.app), Some(self.process));
        let program = fs::read_link(format!("/proc/{}/exe", self.process)).unwrap();
        assert!(program.to_string_lossy().contains("yinz"), "{program:?}");
        assert!(running(self.process).is_some());
    }

    fn hears(&self, window: &Proc, name: &str, after: Option<&str>) {
        let what = format!("{name} of {}", self.id);
        window.events.wait_until(&what, TIMEOUT, |events| {
            let start = match after {
                Some(after) => events.iter().position(|event| event.name() == after)?,
                None => 0,
            };
            events[start..]
                .iter()
                .any(|event| event.name() == name && event.value["app"] == self.id.as_str())
                .then_some(())
        });
    }

    /// Wait until `window`, after its first event `after`, has found the app.
    pub(super) fn is_found(&self, window: &Proc, after: Option<&str>) {
        self.hears(window, "app-found", after);
    }

    /// Wait until `window` knows that no window is opening the app's pane.
    pub(super) fn settles(&self, window: &Proc, after: Option<&str>) {
        self.hears(window, "app-settled", after);
    }

    /// The app's private record.
    fn record(&self) -> Value {
        let path = self.sockets.join(format!("{}.json", self.id));
        let mode = std::os::unix::fs::MetadataExt::mode(&fs::metadata(&path).unwrap());
        assert_eq!(mode & 0o777, 0o600);
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// Wait until the app and its process have ended, and check that they left nothing.
    pub(super) fn assert_gone(&self) {
        until("the app and its process to end", || {
            (running(self.app).is_none() && running(self.process).is_none()).then_some(())
        });
        assert_eq!(files(&self.sockets), [] as [String; 0]);
    }

    /// Close the app in `window`, as when its pane was closed.
    pub(super) fn close(&self, window: &mut Proc) {
        self.ask(window, "app-close");
        self.hears(window, "app-ended", None);
        self.assert_gone();
        assert_no_zombies(window);
    }
}

impl Drop for DetachedApp {
    fn drop(&mut self) {
        // A test that failed would leave it running. The app ends with its process.
        if running(self.process).is_some() {
            let _ = kill(self.process, Signal::SIGKILL);
        }
    }
}

/// The apps that have to close after the session says that it has only these panes for apps.
fn without_pane(window: &mut Proc, panes: &[&DetachedApp]) -> Vec<String> {
    let nth = window.named("apps-without-pane").len();
    let panes: Vec<_> = panes.iter().map(|app| app.id.as_str()).collect();
    window.input(&format!("app-panes:{}", panes.join(",")));
    let event = window.nth("apps-without-pane", nth, |_| true);
    serde_json::from_value(event.value["apps"].clone()).unwrap()
}

/// The update replaces the session's server and the window's program in place.
#[test]
fn detached_app_goes_on_through_an_update() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart, &mut window);
    let record = app.record();
    restart.coordinate(None, false);
    window.event("promoted");
    app.is_found(&window, Some("promoted"));
    app.settles(&window, Some("promoted"));
    app.assert_runs();
    assert_eq!(app.record(), record);
    assert_eq!(without_pane(&mut window, &[&app]), [] as [String; 0]);

    // The app is no child of the window that ran before, which would stay as a zombie.
    app.close(&mut window);
}

/// The first window of the session, for a test that also needs the rest.
fn take_window(restart: &mut Restart) -> Proc {
    let ended = restart.spawn("ended", Command::new("/usr/bin/true"));
    std::mem::replace(&mut restart.source, ended)
}

/// The window is detached, and the next one is killed. An app that runs for no window keeps its
/// record, and the next window of the session finds it.
#[test]
fn detached_app_goes_on_when_its_window_closes() {
    let restart = Restart::start("", 0);
    let (mut window, client) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart, &mut window);
    let detach = ClientToServerMsg::DetachSession {
        client_ids: vec![client],
    };
    let mut peer = Peer::connect(&restart.fixture.socket());
    peer.sender.send_client_msg(detach).unwrap();
    window.wait_exit();
    app.assert_runs();
    let (mut window, _) = restart.fresh_window("killed", "");
    app.is_found(&window, None);
    app.settles(&window, None);
    window.kill();
    app.assert_runs();
    let (mut window, _) = restart.fresh_window("last", "");
    app.is_found(&window, None);
    app.assert_runs();
    app.close(&mut window);
}

/// The window's program was replaced, and it still starts the one that it is.
#[test]
fn detached_app_exits_without_a_trace() {
    let mut restart = Restart::start("", 0);
    fs::remove_file(&restart.window.executable).unwrap();
    let mut window = take_window(&mut restart);
    start(&mut window, &["true", SECRET]);
    let first = window.event("app-started").value["app"].clone();
    window.nth("app-ended", 0, |event| event["app"] == first);
    assert_eq!(files(&sockets(&restart)), [] as [String; 0]);

    // A hidden app's end is heard too. Here the user closes it, or it fails.
    let app = DetachedApp::start(&restart, &mut window, 1);
    let record = serde_json::json!({
        "app": app.id,
        "program": "env",
        "host": null,
        "session": SESSION,
    });
    assert_eq!(app.record(), record);
    kill(app.app, Signal::SIGTERM).unwrap();
    app.hears(&window, "app-ended", None);
    app.assert_gone();
    assert_no_zombies(&window);

    // Only the app itself got its arguments, and any user can see those of a process.
    let log = restart
        .fixture
        .root
        .path()
        .join("tmp")
        .join(format!("yinz-{}", nix::unistd::getuid()))
        .join("yinz-log/yinz.log");
    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains(&app.id), "the log of this window");
    assert!(!log.contains(SECRET));
}

#[test]
fn detached_app_says_why_it_did_not_start() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    start(&mut window, &["/missing/editor", SECRET]);
    let failed = window.event("app-failed");
    let error = failed.value["error"].as_str().unwrap();
    assert!(error.contains("could not start editor"), "{error}");
    assert!(!error.contains(SECRET), "{error}");
    assert_eq!(files(&sockets(&restart)), [] as [String; 0]);
    assert_no_zombies(&window);
    // The window works as before.
    DetachedApp::open(&restart, &mut window).close(&mut window);
}

/// Its app ends with it, and the next window removes what it left.
#[test]
fn detached_app_ends_with_its_killed_process() {
    let restart = Restart::start("", 0);
    let (mut window, _) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart, &mut window);
    kill(app.process, Signal::SIGKILL).unwrap();
    app.hears(&window, "app-ended", None);
    app.assert_gone();

    let app = DetachedApp::start(&restart, &mut window, 1);
    drop(window);
    let mut restart = restart;
    restart.source.kill();
    kill(app.process, Signal::SIGKILL).unwrap();
    until("the app to end", || {
        running(app.app).is_none().then_some(())
    });
    assert_eq!(files(&app.sockets).len(), 3, "the record and two sockets");
    let (next, _) = restart.fresh_window("next", "");
    until("the files to go", || {
        files(&app.sockets).is_empty().then_some(())
    });
    app.assert_gone();
    assert!(next.named("app-found").is_empty());
}

/// Another window of the session still opens the pane when this one asks the session for its
/// panes.
#[test]
fn detached_app_closes_when_its_session_has_no_pane_for_it() {
    let restart = Restart::start("", 0);
    let (mut opening, _) = restart.fresh_window("opening", "");
    let (mut window, _) = restart.fresh_window("window", "");
    let app = DetachedApp::start(&restart, &mut opening, 0);
    app.is_found(&window, None);
    assert_eq!(without_pane(&mut window, &[]), [] as [String; 0]);
    assert_eq!(without_pane(&mut opening, &[]), [] as [String; 0]);
    app.ask(&mut opening, "app-opened");
    app.settles(&window, None);
    assert_eq!(without_pane(&mut window, &[&app]), [] as [String; 0]);
    app.assert_runs();
    assert_eq!(without_pane(&mut window, &[]), [app.id.as_str()]);
    app.hears(&window, "app-ended", None);
    app.hears(&opening, "app-ended", None);
    app.assert_gone();

    // The window that opens the pane is gone before it did.
    let app = DetachedApp::start(&restart, &mut opening, 1);
    app.is_found(&window, None);
    opening.kill();
    app.settles(&window, None);
    assert_eq!(without_pane(&mut window, &[]), [app.id.as_str()]);
    app.hears(&window, "app-ended", None);
    app.assert_gone();
}

/// The desktop ends with the user's login, and nothing else tells the process. Here it is a
/// socket that takes connections and never answers.
#[test]
fn detached_app_ends_with_its_desktop() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let socket = directory.path().join("wayland-7");
    let desktop = UnixListener::bind(&socket).unwrap();
    let environment = socket.clone();
    let mut restart = Restart::start_on(
        "headless",
        ReleaseChannel::Prerelease,
        "",
        0,
        Stage::Release(&shim_binary()),
        |_| {},
        move |command| {
            command.env("WAYLAND_DISPLAY", &environment);
        },
    );
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart, &mut window);
    let (connection, _) = desktop.accept().unwrap();
    app.assert_runs();
    drop((desktop, connection));
    app.hears(&window, "app-ended", None);
    app.assert_gone();

    start(&mut window, &["true"]);
    let failed = window.event("app-failed");
    let error = failed.value["error"].as_str().unwrap();
    assert!(error.contains("connect to the Wayland desktop"), "{error}");
    assert_eq!(files(&app.sockets), [] as [String; 0]);
}

#[test]
fn detached_app_follows_the_new_name_of_its_session() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart, &mut window);
    let rename = ["--session", SESSION, "action", "rename-session", "renamed"];
    restart.fixture.success(&rename);
    until("the new name", || {
        (app.record()["session"] == "renamed").then_some(())
    });
    let next = attach(&restart, "renamed");
    app.is_found(&next, None);
    app.assert_runs();
    app.close(&mut window);
}

/// The session's host is the same machine here, so its session and the local one even have the
/// same name. Only a window that reaches it in the same way finds the app.
#[test]
fn detached_app_of_a_remote_session_stays_with_its_host() {
    let mut restart = Restart::start_remote("");
    let mut window = take_window(&mut restart);
    let app = DetachedApp::start(&restart, &mut window, 0);
    app.ask(&mut window, "app-opened");
    app.settles(&window, None);
    assert_eq!(app.record()["host"], "box");
    let mut command = restart.fixture.isolated_command(&restart.window.executable);
    command
        .env("XDG_DATA_HOME", &restart.window.xdg)
        .env(super::native_restart::YINZ_ENV, &restart.fixture.binary)
        .args(["source", "--session", SESSION]);
    let mut local = restart.spawn("local", command);
    local.event("attached");
    let own = DetachedApp::start(&restart, &mut local, 0);
    own.ask(&mut local, "app-opened");
    own.settles(&local, None);
    // It has its own app, and would have found the other one with it.
    assert_eq!(without_pane(&mut local, &[]), [own.id.as_str()]);
    own.hears(&local, "app-ended", None);
    let found = local.named("app-found");
    assert!(found
        .iter()
        .all(|event| event.value["app"] == own.id.as_str()));

    window.kill();
    app.assert_runs();
    let mut next = restart.spawn_source("next", "", 0);
    app.is_found(&next, None);
    app.settles(&next, None);
    app.close(&mut next);
}
