//! A graphical app in a pane as a user has it (#1393): the real `yinz open` runs it in a real
//! session, and production windows without a surface show it. The app is the `native_restart` shim
//! again, which draws a numbered picture each time the last one was shown. Its numbers go on only
//! while the same app and the same display run.
use super::native_restart::{shim_binary, Event, Proc, Restart, Stage};
use super::*;
use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use yinz_types::session_update::ReleaseChannel;

/// An app that runs in a pane of its own.
pub(super) struct OpenApp {
    app: Pid,
    /// The pane's reference or the app's ID, as windows report it and as the socket is named.
    reference: String,
    /// The pane, as the command line names it.
    pane: String,
    sockets: PathBuf,
    /// What the app says about its window.
    log: PathBuf,
}

/// One picture of an app in a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    pub count: u64,
    pub size: (u64, u64),
}

/// The arguments after `yinz` that open a part of the test app. It writes its pid and pane to
/// `file`.
fn open_args(file: &Path, part: &str) -> Vec<String> {
    let script = "printf '%s %s\\n' $$ \"$YINZ_PANE_REF\" > \"$0.new\" && mv \"$0.new\" \"$0\"\n\
                  exec \"$1\" > \"$0.log\" 2>&1";
    let (file, shim) = (file.display().to_string(), shim_binary());
    let part = format!("YINZ_DISPLAY_TEST_APP={part}");
    ["open", "env", &part, "sh", "-c", script, &file]
        .into_iter()
        .map(str::to_owned)
        .chain([shim.display().to_string()])
        .collect()
}

/// The command line of a shell that opens a part of the app.
fn open_line(fixture: &Fixture, file: &Path, part: &str) -> String {
    let yinz = fixture.binary.display().to_string();
    let args = [yinz].into_iter().chain(open_args(file, part));
    let quoted = args.map(|arg| format!("'{}'", arg.replace('\'', r"'\''")));
    quoted.collect::<Vec<_>>().join(" ")
}

pub(super) fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(result) = ready() {
            return result;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

/// Run `command` in a new pane of `session` and return the pane.
fn run_in_pane(mut yinz: Command, session: &str, command: &[String]) -> String {
    let output = yinz
        .args(["--session", session, "run", "--close-on-exit", "--"])
        .args(command)
        .output()
        .unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl OpenApp {
    /// Open an app in a new pane of `session`, with `yinz` as the command line of `fixture`.
    pub(super) fn start(fixture: &Fixture, yinz: Command, session: &str, name: &str) -> Self {
        Self::start_part(fixture, yinz, session, name, "frames")
    }

    fn start_part(fixture: &Fixture, yinz: Command, session: &str, name: &str, part: &str) -> Self {
        Self::start_with(fixture, yinz, session, name, part, &[])
    }

    /// Open a part of the app from a shell that has these variables too.
    pub(super) fn start_with(
        fixture: &Fixture,
        yinz: Command,
        session: &str,
        name: &str,
        part: &str,
        environment: &[String],
    ) -> Self {
        let file = fixture.root.path().join(name);
        let mut command = vec!["env".to_owned()];
        command.extend_from_slice(environment);
        command.push(fixture.binary.display().to_string());
        command.extend(open_args(&file, part));
        let pane = run_in_pane(yinz, session, &command);
        Self::started(fixture, &file, pane)
    }

    fn started(fixture: &Fixture, file: &Path, pane: String) -> Self {
        let started = until("the app to start", || fs::read_to_string(file).ok());
        let (pid, reference) = started.trim().split_once(' ').unwrap();
        Self {
            app: Pid::from_raw(pid.parse().unwrap()),
            reference: reference.to_owned(),
            pane,
            sockets: fixture
                .socket()
                .with_file_name(yinz_runtime::session_socket::APP_SOCKET_DIR),
            log: PathBuf::from(format!("{}.log", file.display())),
        }
    }

    /// An app that windows know as `name`, for its pictures. It has no terminal.
    pub(super) fn outside(
        app: Pid,
        name: &str,
        pane: String,
        sockets: &Path,
        log: PathBuf,
    ) -> Self {
        Self {
            app,
            reference: name.to_owned(),
            pane,
            sockets: sockets.to_owned(),
            log,
        }
    }

    /// Its pane, for commands of `yinz action`.
    pub(super) fn pane(&self) -> &str {
        &self.pane
    }

    fn socket(&self) -> PathBuf {
        self.sockets.join(&self.reference)
    }

    /// The `yinz open` that runs the app.
    pub(super) fn display(&self) -> Pid {
        let status = fs::read_to_string(format!("/proc/{}/status", self.app)).unwrap();
        let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"));
        Pid::from_raw(parent.unwrap().trim().parse().unwrap())
    }

    /// Wait until this many windows are connected to the app. Only one of them has it.
    pub(super) fn wait_for_windows(&self, count: usize) {
        let socket = self.socket().display().to_string();
        until("the windows to connect", || {
            let sockets = fs::read_to_string("/proc/net/unix").unwrap();
            // The state of a connected socket, and its path. The app's ends have one.
            let connected = sockets.lines().filter(|line| {
                let mut fields = line.split_whitespace().skip(5);
                fields.next() == Some("03") && fields.nth(1) == Some(socket.as_str())
            });
            (connected.count() == count).then_some(())
        });
    }

    fn runs(&self) -> bool {
        kill(self.app, None).is_ok()
    }

    /// What `event` says about this app: its picture, or none.
    fn shown(&self, event: &Event) -> Option<Option<Shown>> {
        let own = event.name() == "app" && event.value["pane"] == self.reference.as_str();
        own.then(|| {
            Some(Shown {
                count: event.value["count"].as_u64()?,
                size: (
                    event.value["size"][0].as_u64()?,
                    event.value["size"][1].as_u64()?,
                ),
            })
        })
    }

    /// Wait until `window`, after its first event `after`, shows a picture that `accept` takes.
    pub(super) fn picture(
        &self,
        window: &Proc,
        after: Option<&str>,
        accept: impl Fn(Shown) -> bool,
    ) -> Shown {
        let what = format!("a picture of the app in {}", self.reference);
        window.events.wait_until(&what, TIMEOUT, |events| {
            let start = match after {
                Some(after) => events.iter().position(|event| event.name() == after)?,
                None => 0,
            };
            events[start..]
                .iter()
                .filter_map(|event| self.shown(event)?)
                .find(|shown| accept(*shown))
        })
    }

    /// Wait for a picture that is some frames later than `last`.
    pub(super) fn goes_on(&self, window: &Proc, last: Shown) -> Shown {
        assert!(self.runs());
        self.picture(window, None, |shown| shown.count > last.count + 3)
    }

    /// The last picture that `window` has.
    pub(super) fn latest(&self, window: &Proc) -> Shown {
        let events = window.events();
        let last = events.iter().rev().find_map(|event| self.shown(event));
        last.flatten().expect("the window has a picture")
    }

    pub(super) fn end(&self) {
        kill(self.app, Signal::SIGKILL).unwrap();
    }

    /// Wait until `window` gets no further pictures, and return the last one. An animation at the
    /// pace of any display would send several in this time.
    pub(super) fn pauses(&self, window: &Proc) -> Shown {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let before = self.latest(window);
            std::thread::park_timeout(Duration::from_millis(500));
            if self.latest(window) == before {
                return before;
            }
            assert!(Instant::now() < deadline, "the app never paused");
        }
    }

    /// Wait until the app hears that no window shows it. While its pane hides in one window after
    /// the other, it can be in each of them.
    pub(super) fn hides(&self) {
        until("the app to hide", || {
            let log = fs::read_to_string(&self.log).ok()?;
            let asked = log.lines().rfind(|line| line.starts_with("asked for"))?;
            asked.ends_with(" suspended").then_some(())
        });
    }

    /// Wait until `window` has nothing of the app to show.
    pub(super) fn leaves(&self, window: &Proc) {
        let what = format!("the window to lose the app in {}", self.reference);
        window.events.wait_until(&what, TIMEOUT, |events| {
            let last = events.iter().rev().find_map(|event| self.shown(event))?;
            last.is_none().then_some(())
        });
    }
}

fn first(_: Shown) -> bool {
    true
}

/// Whether the window can run Wayland apps, or why not.
pub(super) fn support(window: &Proc, nth: usize) -> Option<String> {
    let event = window.nth("app-support", nth, |_| true);
    event.value["refusal"].as_str().map(str::to_owned)
}

fn open(restart: &Restart, name: &str) -> OpenApp {
    OpenApp::start(&restart.fixture, restart.fixture.command(), SESSION, name)
}

/// The update replaces the session's server and the window's program. The app and `yinz open` go on.
#[test]
fn pane_app_goes_on_through_an_update() {
    let restart = Restart::start("", 0);
    assert_eq!(support(&restart.source, 0), None);
    let app = open(&restart, "app");
    let display = app.display();
    let before = app.picture(&restart.source, None, |shown| shown.count > 3);
    restart.coordinate(None, false);
    restart.source.event("promoted");
    let after = app.picture(&restart.source, Some("promoted"), first);
    assert!(after.count > before.count, "{before:?} then {after:?}");
    app.goes_on(&restart.source, after);
    assert_eq!(app.display(), display);
    assert_eq!(support(&restart.source, 1), None, "after the restart");
}

/// The app starts before its window, loses it, and another window takes over from the next one
/// until it closes.
#[test]
fn pane_app_goes_on_when_windows_come_and_go() {
    let mut restart = Restart::start("", 0);
    restart.source.kill();
    let app = open(&restart, "app");
    let (mut window, client) = restart.fresh_window("window", "");
    let shown = app.goes_on(&window, app.picture(&window, None, first));

    // The pane gets smaller when another one shares its space.
    let sleep = ["sleep", "600"].map(str::to_owned);
    run_in_pane(restart.fixture.command(), SESSION, &sleep);
    let smaller = app.picture(&window, None, |next| {
        next.count > shown.count && next.size != shown.size
    });
    assert!(
        smaller.size.0 * smaller.size.1 < shown.size.0 * shown.size.1,
        "{shown:?} then {smaller:?}"
    );

    // The session tells this window to go, as when its user detaches it.
    let detach = ClientToServerMsg::DetachSession {
        client_ids: vec![client],
    };
    let mut peer = Peer::connect(&restart.fixture.socket());
    peer.sender.send_client_msg(detach).unwrap();
    window.wait_exit();
    let (window, _) = restart.fresh_window("attached-again", "");
    let shown = app.goes_on(&window, smaller);

    let (mut other, _) = restart.fresh_window("other", "");
    let shown = app.goes_on(&other, shown);
    app.leaves(&window);
    let shown = app.goes_on(&other, shown);
    other.kill();
    app.goes_on(&window, shown);
}

/// A window connects by the pane and not by the name of its session.
#[test]
fn pane_app_goes_on_when_its_session_gets_a_new_name() {
    let restart = Restart::start("", 0);
    let app = open(&restart, "app");
    let shown = app.picture(&restart.source, None, first);
    let rename = ["--session", SESSION, "action", "rename-session", "renamed"];
    restart.fixture.success(&rename);
    let renamed = restart.fixture.socket().with_file_name("renamed");
    until("the new name", || renamed.exists().then_some(()));
    // A new window attaches by the new name, and the first one still runs.
    let shown = app.goes_on(
        &restart.source,
        app.picture(&restart.source, None, |next| next.count > shown.count),
    );
    let window = attach(&restart, "renamed");
    app.goes_on(&window, shown);
}

/// A window of `session`, which is not the fixture's own.
pub(super) fn attach(restart: &Restart, session: &str) -> Proc {
    let mut command = restart.shim(&restart.window.executable, "");
    command.args(["source", "--session", session]);
    let window = restart.spawn(session, command);
    window.event("attached");
    window
}

#[test]
fn pane_app_goes_on_in_another_session() {
    let restart = Restart::start("", 0);
    let sleep = "layout { pane command=\"sleep\" { args \"600\"; }; }";
    let create = ["attach", "--create-background", "destination"];
    let layout = ["--layout-string", sleep];
    restart.fixture.success(&[&layout[..], &create].concat());
    let socket = restart.fixture.socket().with_file_name("destination");
    until("the other session", || {
        crate::live_update::transport::Connection::connect(&socket).ok()
    })
    .request(&uuid::Uuid::new_v4().to_string(), SessionCommand::Inventory)
    .unwrap();
    let window = attach(&restart, "destination");
    let app = open(&restart, "app");
    let shown = app.picture(&restart.source, None, |shown| shown.count > 3);
    let warp = ["action", "warp-pane", "--to-session", "destination"];
    let pane = ["--pane-id", &app.pane, "--focused-tab"];
    restart
        .fixture
        .success(&[&["--session", SESSION], &warp[..], &pane].concat());
    app.goes_on(&window, shown);
    app.leaves(&restart.source);
}

/// `yinz open` was killed and left its socket. The next app in the pane replaces it, and the next
/// window removes one that nobody uses.
#[test]
fn pane_app_replaces_the_socket_of_one_that_was_killed() {
    let mut restart = Restart::start("", 0);
    // A window would remove the socket at once.
    restart.source.kill();
    let root = restart.fixture.root.path();
    let next = root.join("next");
    nix::unistd::mkfifo(&next, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let files = ["killed", "app"].map(|name| root.join(name));
    let script = format!(
        "{}\nread -r line < '{1}'\n{2}\nread -r line < '{1}'",
        open_line(&restart.fixture, &files[0], "frames"),
        next.display(),
        open_line(&restart.fixture, &files[1], "frames"),
    );
    let command = ["sh", "-c", &script].map(str::to_owned);
    let pane = run_in_pane(restart.fixture.command(), SESSION, &command);
    let killed = OpenApp::started(&restart.fixture, &files[0], pane.clone());
    until("the app's socket", || {
        killed.socket().exists().then_some(())
    });
    kill(killed.display(), Signal::SIGKILL).unwrap();
    until("the app to end", || (!killed.runs()).then_some(()));
    assert!(killed.socket().exists());

    fs::write(&next, "go\n").unwrap();
    let app = OpenApp::started(&restart.fixture, &files[1], pane);
    assert_eq!(app.reference, killed.reference);
    let (window, _) = restart.fresh_window("window", "");
    app.goes_on(&window, app.picture(&window, None, first));
    kill(app.display(), Signal::SIGKILL).unwrap();
    app.leaves(&window);
    assert!(app.socket().exists());
    let (_next, _) = restart.fresh_window("next-window", "");
    until("the socket to go", || {
        (!app.socket().exists()).then_some(())
    });
    fs::write(&next, "go\n").unwrap();
}

/// What was typed for the app is not for the shell behind it, which finds its terminal as it was.
#[test]
fn pane_app_leaves_no_typed_text_for_the_shell() {
    let mut restart = Restart::start("", 0);
    let root = restart.fixture.root.path();
    let (file, line) = (root.join("app"), root.join("line"));
    let script = format!(
        "before=$(stty -g)\n{}\ntest \"$before\" = \"$(stty -g)\" && echo the shell reads\n\
         read -r line\nprintf %s \"$line\" > '{1}.new'\nmv '{1}.new' '{1}'\nexec sleep 600",
        open_line(&restart.fixture, &file, "frames"),
        line.display(),
    );
    let command = ["sh", "-c", &script].map(str::to_owned);
    let pane = run_in_pane(restart.fixture.command(), SESSION, &command);
    let app = OpenApp::started(&restart.fixture, &file, pane);
    app.goes_on(&restart.source, app.picture(&restart.source, None, first));
    // The window's focus is in another pane.
    let write = ["action", "write-chars", "--pane-id", app.pane()];
    restart.fixture.success(
        &[
            &["--session", SESSION],
            &write[..],
            &["typed over the app\n"],
        ]
        .concat(),
    );
    app.end();
    restart.source.screen_showing(None, &["the shell reads"]);
    use_window(&mut restart);
    app.focus(&restart);
    restart
        .source
        .screen_until("the focus", |screen| screen.contains("MY FOCUS"));
    // A program that wants every key would get another sequence for this one.
    restart.source.press("ctrl a");
    restart.source.type_text("typed in the shell");
    let read = until("the shell to read a line", || {
        fs::read_to_string(&line).ok()
    });
    assert_eq!(read, "\u{1}typed in the shell");
}

/// Type in the window, whose focus is in the first pane. Commands then move the focus of the
/// window, and not the one of the terminal that is attached too.
pub(super) fn use_window(restart: &mut Restart) {
    restart.source.type_text("in the window");
    let typed = ["ECHO-first:in the window"];
    restart.source.screen_showing(None, &typed);
}

/// A session with the command palette.
pub(super) struct KeySession {
    /// The one in which its windows start.
    pub(super) mode: &'static str,
    /// How long it waits for the `g` after `Ctrl+g`, in milliseconds.
    pub(super) unlock: u32,
}

impl KeySession {
    /// It waits long enough for the key after `Ctrl+g` that it cannot miss one.
    pub(super) fn new(mode: &'static str) -> Self {
        Self { mode, unlock: 5000 }
    }

    pub(super) fn configure(&self, fixture: &Fixture) {
        let config = format!(
            "detachable_panes true\nmirror_session false\npane_animations false\n\
             screensaver false\ndefault_mode \"{}\"\nlocked_escape_timeout_ms {}\n\
             load_plugins clear-defaults=true {{ \"yinz:session-palette\" {{ shared true; }}; }}\n",
            self.mode, self.unlock,
        );
        fs::write(fixture.root.path().join("config.kdl"), config).unwrap();
    }
}

/// Such a session with the app that says what its keyboard does. The user is in the app's pane.
fn open_for_keys(mode: &'static str) -> (Restart, OpenApp) {
    let mut restart = Restart::start_on(
        "headless",
        ReleaseChannel::Prerelease,
        "",
        0,
        Stage::Release(&shim_binary()),
        |fixture| KeySession::new(mode).configure(fixture),
        |_| {},
    );
    let (fixture, yinz) = (&restart.fixture, restart.fixture.command());
    let app = OpenApp::start_part(fixture, yinz, SESSION, "app", "keys");
    use_window(&mut restart);
    app.focus(&restart);
    app.is_ready_for_keys(&restart.source);
    (restart, app)
}

impl OpenApp {
    /// Move the focus to the app's pane where the user typed last.
    pub(super) fn focus(&self, restart: &Restart) {
        let focus = ["--session", SESSION, "action", "focus-pane-id", self.pane()];
        restart.fixture.success(&focus);
    }

    /// Wait until the app has the keyboard for the first time and is on the screen.
    pub(super) fn is_ready_for_keys(&self, window: &Proc) {
        self.hears("has the keyboard", 1);
        // Before the window has a picture of the pane's size, `Ctrl+c` would end the app.
        self.picture(window, None, |shown| shown.size != (1280, 720));
    }

    /// What the app said, as far as it starts with this.
    pub(super) fn said(&self, start: &str) -> Vec<String> {
        let log = fs::read_to_string(&self.log).unwrap_or_default();
        let said = log.lines().filter_map(|line| line.strip_prefix(start));
        said.map(|line| line.trim().to_owned()).collect()
    }

    /// Wait until the app said this for the `count`th time.
    pub(super) fn hears(&self, line: &str, count: usize) {
        until(&format!("the app to say {line:?} {count} times"), || {
            let said = self.said(line).len();
            assert!(said <= count, "{said} times {line:?}");
            (said == count).then_some(())
        });
    }

    /// Wait until the app has got as many keys as these, and compare all of them.
    pub(super) fn got(&self, expected: &[&str]) {
        until(&format!("the app to get {expected:?}"), || {
            (self.said("key ").len() >= expected.len()).then_some(())
        });
        assert_eq!(self.said("key "), expected);
    }
}

#[test]
fn pane_app_gets_the_keys_that_are_not_for_yinz() {
    let (mut restart, app) = open_for_keys("normal");
    keys_that_are_not_for_yinz(&mut restart, &app);
}

/// `app` has the focus in a session that is not in Locked mode.
pub(super) fn keys_that_are_not_for_yinz(restart: &mut Restart, app: &OpenApp) {
    for key in [
        "a",
        "A",
        "ctrl c",
        "tab",
        "enter",
        "up",
        "shift left",
        "f5",
        "ctrl delete",
        // What a compose sequence makes, which no key of the app's keymap has.
        "é",
        "ctrl é",
    ] {
        restart.source.press(key);
    }
    // An input method sends several characters at once.
    restart.source.type_field("漢字");
    restart.source.hold("x", 3);
    let mut expected = vec![
        "a",
        "Shift+A",
        "Ctrl+c",
        "Tab",
        "Return",
        "Up",
        "Shift+Left",
        "F5",
        "Ctrl+Delete",
        "eacute",
        "Ctrl+eacute",
        "U6F22",
        "U5B57",
        "x",
        "x",
        "x",
        "x",
    ];
    app.got(&expected);

    // A mode of Yinz takes all keys until it ends. The app keeps the keyboard.
    for key in ["ctrl p", "escape", "b"] {
        restart.source.press(key);
    }
    expected.push("b");
    app.got(&expected);

    // The new pane has the focus, and its keys.
    restart.source.press("alt n");
    app.hears("loses the keyboard", 1);
    restart.source.type_field("for the shell");
    restart
        .source
        .screen_until("what was typed", |screen| screen.contains("for the shell"));
    app.focus(restart);
    app.hears("has the keyboard", 2);
    restart.source.press("c");
    expected.push("c");
    app.got(&expected);

    // So has the command palette.
    let palette = |screen: &str| screen.contains("Do · Project");
    restart.source.press("ctrl alt p");
    restart.source.screen_until("the command palette", palette);
    restart.source.type_field("z");
    restart.source.press("escape");
    restart
        .source
        .screen_until("no command palette", |screen| !palette(screen));
    restart.source.press("d");
    expected.push("d");
    app.got(&expected);
}

/// Only a terminal is attached, so the pane shows the app's name and the keys go nowhere.
#[test]
fn pane_app_that_no_window_shows_ends_with_ctrl_c() {
    let fixture = Fixture::new();
    let config = "detachable_panes true\nload_plugins clear-defaults=true\n\
                  default_mode \"locked\"\nscreensaver false\n";
    fs::write(fixture.root.path().join("config.kdl"), config).unwrap();
    fixture.start();
    let mut terminal = Attached::start(&fixture);
    terminal.wait_for("READY-first");
    let app = OpenApp::start_part(&fixture, fixture.command(), SESSION, "app", "keys");
    app.hears("drew ", 1);
    terminal.master.write_all(b"\x03").unwrap();
    until("the app to end", || (!app.runs()).then_some(()));
    assert_eq!(app.said("key "), [] as [String; 0]);
}

/// A shell started it with `&`. The app gets the keys once the user brings it back with `fg`.
#[test]
fn pane_app_gets_the_keys_after_fg() {
    let mut restart = Restart::start("", 0);
    let file = restart.fixture.root.path().join("app");
    let line = open_line(&restart.fixture, &file, "keys");
    let script = format!("set -m\n{line} &\nread -r line\nfg\nexec sleep 600");
    let command = ["sh", "-c", &script].map(str::to_owned);
    let pane = run_in_pane(restart.fixture.command(), SESSION, &command);
    let app = OpenApp::started(&restart.fixture, &file, pane);
    use_window(&mut restart);
    app.focus(&restart);
    app.hears("has the keyboard", 1);
    restart.source.type_text("for the shell");
    restart.source.press("a");
    app.got(&["a"]);
    restart.source.press("ctrl c");
    app.got(&["a", "Ctrl+c"]);
}

#[test]
fn pane_app_gets_the_shortcuts_of_yinz_in_locked_mode() {
    let (mut restart, app) = open_for_keys("locked");
    shortcuts_of_yinz_in_locked_mode(&mut restart, &app);
}

pub(super) fn shortcuts_of_yinz_in_locked_mode(restart: &mut Restart, app: &OpenApp) {
    // The session said so when the window attached.
    locked(&restart.source, 0, true);
    // The second `g` sends the first one to the app.
    for key in ["alt n", "ctrl p", "ctrl g", "g", "a", "ctrl shift V"] {
        restart.source.press(key);
    }
    let expected = ["Alt+n", "Ctrl+p", "Ctrl+g", "a", "Ctrl+Shift+V"];
    app.got(&expected);
    for key in ["ctrl g", "alt n"] {
        restart.source.press(key);
    }
    app.hears("loses the keyboard", 1);
    app.got(&expected);
}

/// Wait for what the session says about Locked mode the `nth` time.
fn locked(window: &Proc, nth: usize, expected: bool) {
    let event = window.nth("locked", nth, |_| true);
    assert_eq!(event.value["locked"], expected, "report {nth}");
}

/// Those of the window too, which then does not paste (#1401). The palette takes them while it is open.
#[test]
fn pane_app_gets_the_shortcuts_of_the_window_in_locked_mode() {
    let (mut restart, app) = open_for_keys("normal");
    shortcuts_of_the_window_in_locked_mode(&mut restart, &app);
}

/// The session is not in Locked mode at first.
pub(super) fn shortcuts_of_the_window_in_locked_mode(restart: &mut Restart, app: &OpenApp) {
    let window = &mut restart.source;
    window.input("clipboard:from the clipboard");
    let paste = ["ctrl shift V", "shift insert"];
    for key in paste.into_iter().chain(["a", "ctrl g"]) {
        window.press(key);
    }
    let mut expected = vec!["a"];
    app.got(&expected);
    locked(window, 0, true);
    for key in paste {
        window.press(key);
    }
    expected.extend(["Ctrl+Shift+V", "Shift+Insert"]);
    app.got(&expected);

    let palette = |screen: &str| screen.contains("Do · Project");
    let pasted = |screen: &str| screen.contains("from the clipboard");
    window.press("ctrl alt p");
    window.screen_until("the command palette", palette);
    window.press("ctrl shift V");
    window.screen_until("the pasted text", pasted);
    window.press("escape");
    window.screen_until("no command palette", |screen| !palette(screen));

    // The session unlocks with the key after `Ctrl+g`.
    for key in ["ctrl g", "b"] {
        window.press(key);
    }
    locked(window, 1, false);
    for key in paste.into_iter().chain(["c"]) {
        window.press(key);
    }
    expected.extend(["b", "c"]);
    app.got(&expected);

    // The same keys in a terminal, where the text shows, and in each mode.
    window.press("alt n");
    app.hears("loses the keyboard", 1);
    let count = |screen: &str| screen.matches("from the clipboard").count();
    window.press(paste[0]);
    window.screen_until("the pasted text", |screen| count(screen) == 1);
    window.press("ctrl g");
    locked(window, 2, true);
    window.press(paste[1]);
    window.screen_until("the text again", |screen| count(screen) == 2);
    app.got(&expected);
    assert_eq!(window.named("locked").len(), 3);
}

/// The pane changes its size several times while the user types.
#[test]
fn pane_app_gets_fast_typing_during_a_resize() {
    let (mut restart, app) = open_for_keys("locked");
    fast_typing_during_a_resize(&mut restart, &app);
}

/// The session is in Locked mode.
pub(super) fn fast_typing_during_a_resize(restart: &mut Restart, app: &OpenApp) {
    let sizes = app.said("drew ").len();
    let letters: Vec<String> = ('a'..='z').cycle().take(600).map(String::from).collect();
    for (count, letter) in letters.iter().enumerate() {
        restart.source.press(letter);
        if count % 100 == 50 {
            let resize = ["--session", SESSION, "action", "resize", "increase", "up"];
            restart.fixture.success(&resize);
        }
    }
    let letters: Vec<_> = letters.iter().map(String::as_str).collect();
    app.got(&letters);
    assert!(app.said("drew ").len() > sizes, "the pane got another size");
}

/// The panes of a remote session never lead to a socket here. This host is the same machine, so
/// one even exists. A local window next to it shows the app.
#[test]
fn pane_app_stays_hidden_in_a_remote_window() {
    let restart = Restart::start_remote("");
    assert_eq!(support(&restart.source, 0), None);
    let app = open(&restart, "app");
    let mut command = restart.fixture.isolated_command(&restart.window.executable);
    command
        .env("XDG_DATA_HOME", &restart.window.xdg)
        .env(super::native_restart::YINZ_ENV, &restart.fixture.binary)
        .args(["source", "--session", SESSION]);
    let window = restart.spawn("local", command);
    app.goes_on(&window, app.picture(&window, None, first));
    assert!(restart.source.named("app").is_empty());
}

/// A computer without keymaps cannot run apps itself. Its terminal works, and shows the app of a
/// session that started with them.
#[test]
fn pane_app_support_can_be_missing() {
    let mut restart = Restart::start_on(
        "headless",
        ReleaseChannel::Prerelease,
        "",
        0,
        Stage::Release(&shim_binary()),
        |_| {},
        |command| {
            command.env("XKB_CONFIG_ROOT", "/missing/xkb");
        },
    );
    let refusal = support(&restart.source, 0).expect("apps need keymaps");
    assert!(refusal.contains("/missing/xkb is missing"), "{refusal}");
    restart.source.type_text("still typing");
    restart
        .source
        .screen_showing(None, &["ECHO-first:still typing"]);
    let app = open(&restart, "app");
    app.goes_on(&restart.source, app.picture(&restart.source, None, first));
}
