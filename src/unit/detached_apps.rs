//! Graphical apps in processes of their own (#1664) and their panes in a session (#1665).
//! Production windows start each in the real `yinz`, ask the session for its pane, and find both
//! again. Nothing but the windows' own code can start one, and the user's way to it is not there yet,
//! so the tests ask through the `native_restart` shim. The same shim is the app.
use super::native_restart::{shim_binary, Proc, Restart, Stage};
use super::pane_apps::{attach, until, OpenApp};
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

/// The name of the test app's program, and so the title of its pane.
const PROGRAM: &str = "env";

/// What the pane says to everyone who does not have the app.
const PLACEHOLDER: &str = "runs on a client's computer";

/// An app in its own process.
pub(super) struct DetachedApp {
    pub(super) id: String,
    app: Pid,
    process: Pid,
    sockets: PathBuf,
    log: PathBuf,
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

fn sockets(fixture: &Fixture) -> PathBuf {
    let session = fixture.socket();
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

/// The panes of `session` that are placeholders for the test app.
pub(super) fn placeholders(fixture: &Fixture, session: &str) -> Vec<String> {
    let list = ["--session", session, "action", "list-panes", "--json"];
    let panes: Value = serde_json::from_slice(&fixture.success(&list)).unwrap();
    let panes = panes.as_array().unwrap().iter();
    panes
        .filter(|pane| pane["title"] == PROGRAM)
        .map(|pane| format!("terminal_{}", pane["id"]))
        .collect()
}

fn close_pane(fixture: &Fixture, session: &str, pane: &str) {
    let close = ["action", "close-pane", "--pane-id", pane];
    fixture.success(&[&["--session", session][..], &close].concat());
}

/// Wait until `session` has no pane for an app, and no app has left anything in `sockets`.
fn assert_no_trace(fixture: &Fixture, session: &str, sockets: &Path) {
    until("the apps' panes and files to go", || {
        let panes = placeholders(fixture, session);
        (panes.is_empty() && files(sockets).is_empty()).then_some(())
    });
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
    /// Start the test app in `window`, as the `nth` one that it starts.
    pub(super) fn start(fixture: &Fixture, window: &mut Proc, nth: usize) -> Self {
        Self::start_part(fixture, window, nth, "frames")
    }

    /// [`Self::start`] with a part of the test app.
    pub(super) fn start_part(fixture: &Fixture, window: &mut Proc, nth: usize, part: &str) -> Self {
        let name = format!("detached-app-{}-{nth}", window.pid());
        let file = fixture.root.path().join(name);
        let script = "printf '%s %s\\n' $$ $PPID > \"$0.new\" && mv \"$0.new\" \"$0\"\n\
                      exec \"$1\" > \"$0.log\" 2>&1";
        let (path, shim) = (file.display().to_string(), shim_binary());
        let part = format!("YINZ_DISPLAY_TEST_APP={part}");
        let shim = shim.display().to_string();
        start(
            window,
            &[PROGRAM, &part, "sh", "-c", script, &path, &shim, SECRET],
        );
        let id = window.nth("app-started", nth, |_| true).value["app"].clone();
        let pids = until("the app to start", || fs::read_to_string(&file).ok());
        let (app, process) = pids.trim().split_once(' ').unwrap();
        let app = Self {
            id: id.as_str().unwrap().to_owned(),
            app: Pid::from_raw(app.parse().unwrap()),
            process: Pid::from_raw(process.parse().unwrap()),
            sockets: sockets(fixture),
            log: PathBuf::from(format!("{path}.log")),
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

    /// Start the test app, and wait until the session has a pane for it. `fixture` is the window's.
    pub(super) fn open(fixture: &Fixture, window: &mut Proc) -> Self {
        Self::open_part(fixture, window, "frames")
    }

    /// The same for another part of the test app.
    pub(super) fn open_part(fixture: &Fixture, window: &mut Proc, part: &str) -> Self {
        let app = Self::start_part(fixture, window, 0, part);
        app.settles(window, None);
        app
    }

    /// The app in its placeholder, which is the only one in `session` of `fixture`.
    pub(super) fn shown_in(&self, fixture: &Fixture, session: &str) -> OpenApp {
        let [pane] = placeholders(fixture, session).try_into().unwrap();
        OpenApp::outside(self.app, &self.id, pane, &self.sockets, self.log.clone())
    }

    /// The same app and the same process as at the start, which no window has as a child.
    pub(super) fn assert_runs(&self) {
        assert_eq!(running(self.app), Some(self.process));
        let program = fs::read_link(format!("/proc/{}/exe", self.process)).unwrap();
        assert!(program.to_string_lossy().contains("yinz"), "{program:?}");
        assert!(running(self.process).is_some());
    }

    /// The app's process does nothing until it is told to go on.
    pub(super) fn set_busy(&self, busy: bool) {
        let signal = if busy {
            Signal::SIGSTOP
        } else {
            Signal::SIGCONT
        };
        kill(self.process, signal).unwrap();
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

    /// Wait until the app and its process have ended.
    fn assert_ended(&self) {
        until("the app and its process to end", || {
            (running(self.app).is_none() && running(self.process).is_none()).then_some(())
        });
    }

    /// Wait until the app has ended, and its pane and its files are gone.
    fn assert_gone(&self, fixture: &Fixture, session: &str) {
        self.assert_ended();
        assert_no_trace(fixture, session, &self.sockets);
    }

    /// Wait until the app has ended without a window. Its record then says that its pane has to go.
    pub(super) fn assert_leaves_its_record(&self) {
        self.assert_ended();
        let record = format!("{}.json", self.id);
        until("only the record to stay", || {
            (files(&self.sockets) == [record.as_str()]).then_some(())
        });
    }

    /// Close the app's pane, as its user does anywhere.
    pub(super) fn close(&self, fixture: &Fixture, session: &str, window: &Proc) {
        close_pane(fixture, session, self.shown_in(fixture, session).pane());
        self.hears(window, "app-ended", None);
        self.assert_gone(fixture, session);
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

/// The first window of the session, for a test that also needs the rest.
fn take_window(restart: &mut Restart) -> Proc {
    let ended = restart.spawn("ended", Command::new("/usr/bin/true"));
    std::mem::replace(&mut restart.source, ended)
}

/// A session with one pane, which is not the fixture's own.
fn other_session(restart: &Restart) {
    let sleep = "layout { pane command=\"sleep\" { args \"600\"; }; }";
    let create = ["attach", "--create-background", "destination"];
    restart
        .fixture
        .success(&[&["--layout-string", sleep][..], &create].concat());
    let socket = restart.fixture.socket().with_file_name("destination");
    until("the other session", || {
        crate::live_update::transport::Connection::connect(&socket).ok()
    })
    .request(&uuid::Uuid::new_v4().to_string(), SessionCommand::Inventory)
    .unwrap();
}

/// The update replaces the session's server and the window's program in place. Both the app and its
/// pane go on.
#[test]
fn detached_app_goes_on_through_an_update() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let shown = app.shown_in(&restart.fixture, SESSION);
    let before = shown.picture(&window, None, |shown| shown.count > 3);
    let record = app.record();
    restart.coordinate(None, false);
    window.event("promoted");
    app.is_found(&window, Some("promoted"));
    app.settles(&window, Some("promoted"));
    app.assert_runs();
    assert_eq!(app.record(), record);
    let after = shown.picture(&window, Some("promoted"), |_| true);
    assert!(after.count > before.count, "{before:?} then {after:?}");
    shown.goes_on(&window, after);
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());

    // The app is no child of the window that ran before, which would stay as a zombie.
    app.close(&restart.fixture, SESSION, &window);
}

/// The window is detached, and the next one is killed. An app that runs for no window keeps its
/// record and its pane, and the next window of the session finds both.
#[test]
fn detached_app_goes_on_when_its_window_closes() {
    let mut restart = Restart::start("", 0);
    // Only one window at a time has the app.
    restart.source.kill();
    let (mut window, client) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let shown = app.shown_in(&restart.fixture, SESSION);
    let last = shown.picture(&window, None, |_| true);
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
    let last = shown.goes_on(&window, last);
    window.kill();
    app.assert_runs();
    let (window, _) = restart.fresh_window("last", "");
    app.is_found(&window, None);
    shown.goes_on(&window, last);
    app.assert_runs();
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());
    app.close(&restart.fixture, SESSION, &window);
}

/// The window's program was replaced, and it still starts the one that it is.
#[test]
fn detached_app_exits_without_a_trace() {
    let mut restart = Restart::start("", 0);
    fs::remove_file(&restart.window.executable).unwrap();
    let mut window = take_window(&mut restart);
    start(&mut window, &[PROGRAM, "true", SECRET]);
    let first = window.event("app-started").value["app"].clone();
    window.nth("app-ended", 0, |event| event["app"] == first);
    assert_no_trace(&restart.fixture, SESSION, &sockets(&restart.fixture));

    // Here the user closes the app, or it fails.
    let app = DetachedApp::start(&restart.fixture, &mut window, 1);
    let record = serde_json::json!({
        "app": app.id,
        "program": PROGRAM,
        "host": null,
        "session": SESSION,
    });
    assert_eq!(app.record(), record);
    app.settles(&window, None);
    assert_eq!(placeholders(&restart.fixture, SESSION).len(), 1);
    kill(app.app, Signal::SIGTERM).unwrap();
    app.hears(&window, "app-ended", None);
    app.assert_gone(&restart.fixture, SESSION);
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
    assert_eq!(files(&sockets(&restart.fixture)), [] as [String; 0]);
    assert_no_zombies(&window);
    // The window works as before, and has no pane for the failed one.
    let app = DetachedApp::open(&restart.fixture, &mut window);
    app.close(&restart.fixture, SESSION, &window);
}

/// Its app ends with it. Without a window, the pane stays until the next one of the session comes.
#[test]
fn detached_app_ends_with_its_killed_process() {
    let mut restart = Restart::start("", 0);
    let (mut window, _) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart.fixture, &mut window);
    kill(app.process, Signal::SIGKILL).unwrap();
    app.hears(&window, "app-ended", None);
    app.assert_gone(&restart.fixture, SESSION);

    let app = DetachedApp::start(&restart.fixture, &mut window, 1);
    app.settles(&window, None);
    let pane = app.shown_in(&restart.fixture, SESSION);
    drop(window);
    restart.source.kill();
    kill(app.process, Signal::SIGKILL).unwrap();
    app.assert_ended();
    assert_eq!(files(&app.sockets).len(), 3, "the record and two sockets");
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), pane.pane());
    let (next, _) = restart.fresh_window("next", "");
    app.assert_gone(&restart.fixture, SESSION);
    assert!(next.named("app-found").is_empty());
}

/// Every window of the session follows the app and its pane. One of them opened it.
#[test]
fn app_pane_closes_its_app_from_any_client() {
    let restart = Restart::start("", 0);
    let (mut opening, _) = restart.fresh_window("opening", "");
    let (window, _) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart.fixture, &mut opening);
    app.is_found(&window, None);
    app.settles(&window, None);
    let shown = app.shown_in(&restart.fixture, SESSION);

    // While its pane is hidden, it goes on.
    let list = ["--session", SESSION, "action", "list-panes", "--json"];
    let panes: Value = serde_json::from_slice(&restart.fixture.success(&list)).unwrap();
    let mut panes = panes.as_array().unwrap().iter();
    let first = panes.find(|pane| pane["title"] == "first").unwrap();
    let first = format!("terminal_{}", first["id"]);
    let cover = ["action", "toggle-fullscreen", "--pane-id", &first];
    restart
        .fixture
        .success(&[&["--session", SESSION][..], &cover].concat());
    shown.hides();
    app.assert_runs();
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());

    close_pane(&restart.fixture, SESSION, shown.pane());
    app.hears(&window, "app-ended", None);
    app.hears(&opening, "app-ended", None);
    app.assert_gone(&restart.fixture, SESSION);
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
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let (connection, _) = desktop.accept().unwrap();
    app.assert_runs();
    drop((desktop, connection));
    app.hears(&window, "app-ended", None);
    app.assert_gone(&restart.fixture, SESSION);

    start(&mut window, &[PROGRAM, "true"]);
    let failed = window.event("app-failed");
    let error = failed.value["error"].as_str().unwrap();
    assert!(error.contains("connect to the Wayland desktop"), "{error}");
    assert_no_trace(&restart.fixture, SESSION, &sockets(&restart.fixture));
}

#[test]
fn detached_app_follows_the_new_name_of_its_session() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let rename = ["--session", SESSION, "action", "rename-session", "renamed"];
    restart.fixture.success(&rename);
    until("the new name", || {
        (app.record()["session"] == "renamed").then_some(())
    });
    let next = attach(&restart, "renamed");
    app.is_found(&next, None);
    app.assert_runs();
    let shown = app.shown_in(&restart.fixture, "renamed");
    shown.picture(&next, None, |_| true);
    app.close(&restart.fixture, "renamed", &next);
}

/// The session's host is the same machine here, so its session and the local one even have the
/// same name. Only a window that reaches it in the same way finds the app. To any other one, and to
/// a terminal, the session shows its placeholder.
#[test]
fn detached_app_of_a_remote_session_stays_with_its_host() {
    let mut restart = Restart::start_remote("");
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    assert_eq!(app.record()["host"], "box");
    let shown = app.shown_in(&restart.fixture, SESSION);
    shown.goes_on(&window, shown.picture(&window, None, |_| true));
    let mut command = restart.fixture.isolated_command(&restart.window.executable);
    command
        .env("XDG_DATA_HOME", &restart.window.xdg)
        .env(super::native_restart::YINZ_ENV, &restart.fixture.binary)
        .args(["source", "--session", SESSION]);
    let mut local = restart.spawn("local", command);
    local.event("attached");
    local.screen_showing(None, &[PLACEHOLDER]);

    // It has its own app, and would have found the other one with it.
    let own = DetachedApp::open(&restart.fixture, &mut local);
    let both = placeholders(&restart.fixture, SESSION);
    let [pane] = both
        .into_iter()
        .filter(|pane| pane != shown.pane())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    close_pane(&restart.fixture, SESSION, &pane);
    own.hears(&local, "app-ended", None);
    let others = |event: &super::native_restart::Event| {
        matches!(event.name(), "app" | "app-found")
            && event.value["app"] != own.id.as_str()
            && event.value["pane"] != own.id.as_str()
    };
    assert!(!local.events().iter().any(others));
    app.assert_runs();

    window.kill();
    app.assert_runs();
    let next = restart.spawn_source("next", "", 0);
    app.is_found(&next, None);
    app.settles(&next, None);
    app.close(&restart.fixture, SESSION, &next);
}

/// What a user sees of an app while the window and its session part and meet again: in the window
/// the app, and everywhere else the placeholder. Nobody gets a second app or a second pane. A
/// forwarded window of this kind stays on its session, see `native_switch.rs` for the other ones.
fn app_pane_comes_back(mut restart: Restart) {
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let shown = app.shown_in(&restart.fixture, SESSION);
    let last = shown.goes_on(&window, shown.picture(&window, None, |_| true));
    // A terminal of the same session is no window of this computer.
    restart.first.wait_for(PLACEHOLDER);

    restart.coordinate(None, false);
    window.event("promoted");
    let after = shown.picture(&window, Some("promoted"), |_| true);
    assert!(after.count > last.count, "{last:?} then {after:?}");
    let last = shown.goes_on(&window, after);

    if restart.is_remote() {
        let helper = restart.helper();
        kill(helper, Signal::SIGTERM).unwrap();
        until("another tunnel", || {
            let helpers = restart.helpers();
            (helpers.len() == 1 && helpers[0] != helper).then_some(())
        });
        shown.goes_on(&window, last);
    } else {
        other_session(&restart);
        // The command moves the client that was used last. What the app gets does not count, but
        // the key that unlocks the session does.
        window.press("ctrl g");
        window.nth("locked", 0, |event| event["locked"] == false);
        let switch = |from: &str, to: &str| {
            let switch = ["--session", from, "action", "switch-session", to];
            restart.fixture.success(&switch);
        };
        switch(SESSION, "destination");
        shown.leaves(&window);
        app.assert_runs();
        assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());
        assert_eq!(
            placeholders(&restart.fixture, "destination"),
            [] as [String; 0]
        );
        switch("destination", SESSION);
        shown.goes_on(&window, last);
    }
    app.assert_runs();
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());
    app.close(&restart.fixture, SESSION, &window);
}

#[test]
fn app_pane_comes_back_to_a_local_session() {
    app_pane_comes_back(Restart::start("", 0));
}

#[test]
fn app_pane_comes_back_to_a_forwarded_session() {
    app_pane_comes_back(Restart::start_remote(""));
}

/// An update that fails gives the session its terminals back, and the app's pane with them.
#[test]
fn app_pane_returns_to_its_session_after_a_failed_update() {
    let mut restart = Restart::start("", 0);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let shown = app.shown_in(&restart.fixture, SESSION);
    let last = shown.goes_on(&window, shown.picture(&window, None, |_| true));

    let operation = uuid::Uuid::new_v4().to_string();
    let snapshot = restart.fixture.root.path().join("failed-update.json");
    let mut source =
        crate::live_update::transport::Connection::connect(&restart.fixture.socket()).unwrap();
    settled_session::prepare_update(
        Instant::now() + TIMEOUT,
        |command| source.request(&operation, command).unwrap(),
        |_| {},
    );
    for command in [
        SessionCommand::ReleaseMigration {
            snapshot: snapshot.clone(),
            forward_agent_reports: false,
            destination_pane_metadata: true,
            destination_app_panes: true,
        },
        // No other server took it.
        SessionCommand::AdoptMigration { snapshot },
        SessionCommand::FinishMigration,
    ] {
        source.request(&operation, command).unwrap();
    }

    app.assert_runs();
    assert_eq!(app.shown_in(&restart.fixture, SESSION).pane(), shown.pane());
    shown.goes_on(&window, last);
    let list = ["--session", SESSION, "action", "list-panes", "--json"];
    let panes: Value = serde_json::from_slice(&restart.fixture.success(&list)).unwrap();
    let mut panes = panes.as_array().unwrap().iter();
    let first = panes.find(|pane| pane["title"] == "first").unwrap();
    let first = format!("terminal_{}", first["id"]);
    let write = ["action", "write-chars", "--pane-id", &first, "usable\n"];
    restart
        .fixture
        .success(&[&["--session", SESSION][..], &write].concat());
    restart.first.wait_for("ECHO-first:usable");
    app.close(&restart.fixture, SESSION, &window);
    assert!(window.named("notice").is_empty(), "the user closed it");
}

/// The saved session does not have the pane. When it starts again, the next window therefore ends
/// the app, which still ran, and says so.
#[test]
fn app_pane_is_in_no_saved_session() {
    let restart = Restart::start("", 0);
    let (mut window, _) = restart.fresh_window("window", "");
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let action = |action: &str| {
        let output = restart
            .fixture
            .success(&["--session", SESSION, "action", action]);
        String::from_utf8(output).unwrap()
    };
    let clean = |layout: &str| {
        assert!(layout.contains("first-input"), "{layout}");
        for trace in [PROGRAM, PLACEHOLDER, &app.id] {
            assert!(!layout.contains(trace), "{trace}: {layout}");
        }
    };
    clean(&action("dump-layout"));
    action("save-session");
    let server = restart.inventory().server_pid;
    window.kill();
    let mut restart = restart;
    restart.source.kill();
    let server = Pid::from_raw(server as i32);
    kill(server, Signal::SIGKILL).unwrap();
    until("the server to end", || {
        running(server).is_none().then_some(())
    });
    restart
        .fixture
        .success(&["attach", "--create-background", SESSION]);
    let output = restart
        .fixture
        .success(&["--session", SESSION, "action", "dump-layout"]);
    clean(&String::from_utf8(output).unwrap());
    app.assert_runs();
    let next = attach(&restart, SESSION);
    app.is_found(&next, None);
    app.hears(&next, "app-ended", None);
    app.assert_gone(&restart.fixture, SESSION);
    let notice = next.event("notice").value["text"].clone();
    let expected = format!("Closed {PROGRAM}, because this session has no pane for it");
    assert!(
        notice.as_str().is_some_and(|text| text.contains(&expected)),
        "{notice}"
    );
}

/// Closing the last pane ends the session, which then has no answer for the window.
#[test]
fn app_pane_ends_its_app_with_the_session() {
    for kill_session in [false, true] {
        let mut restart = Restart::start("", 0);
        other_session(&restart);
        let mut window = attach(&restart, "destination");
        let app = DetachedApp::open(&restart.fixture, &mut window);
        let shown = app.shown_in(&restart.fixture, "destination");
        if kill_session {
            restart.fixture.success(&["kill-session", "destination"]);
        } else {
            let list = ["--session", "destination", "action", "list-panes", "--json"];
            let panes: Value = serde_json::from_slice(&restart.fixture.success(&list)).unwrap();
            for pane in panes.as_array().unwrap() {
                let id = format!("terminal_{}", pane["id"]);
                if id != shown.pane() {
                    close_pane(&restart.fixture, "destination", &id);
                }
            }
            app.assert_runs();
            close_pane(&restart.fixture, "destination", shown.pane());
        }
        window.wait_exit();
        app.assert_ended();
        until("the files to go", || {
            files(&app.sockets).is_empty().then_some(())
        });
        restart.source.kill();
    }
}

/// No other session could say which pane the app has.
#[test]
fn app_pane_stays_in_its_session() {
    let mut restart = Restart::start("", 0);
    other_session(&restart);
    let mut window = take_window(&mut restart);
    let app = DetachedApp::open(&restart.fixture, &mut window);
    let shown = app.shown_in(&restart.fixture, SESSION);
    for warp in [
        vec!["warp-pane", "--pane-id", shown.pane()],
        vec!["warp-tab"],
    ] {
        let to = ["--to-session", "destination"];
        let args = [&["--session", SESSION, "action"], &warp[..], &to].concat();
        let output = restart.fixture.command().args(&args).output().unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert!(
            text.contains("env is an app on a client's computer"),
            "{args:?}: {text}"
        );
    }
    app.assert_runs();
    assert_eq!(
        placeholders(&restart.fixture, "destination"),
        [] as [String; 0]
    );
    shown.goes_on(&window, shown.latest(&window));
    app.close(&restart.fixture, SESSION, &window);
}
