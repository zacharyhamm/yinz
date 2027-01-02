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
    /// The pane's reference, as windows report it and as the app's socket is named.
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

/// The arguments after `yinz` that open the app. It writes its pid and pane to `file`.
fn open_args(file: &Path) -> Vec<String> {
    let script = "printf '%s %s\\n' $$ \"$YINZ_PANE_REF\" > \"$0.new\" && mv \"$0.new\" \"$0\"\n\
                  exec \"$1\" > \"$0.log\" 2>&1";
    let (file, shim) = (file.display().to_string(), shim_binary());
    let part = "YINZ_DISPLAY_TEST_APP=frames";
    ["open", "env", part, "sh", "-c", script, &file]
        .into_iter()
        .map(str::to_owned)
        .chain([shim.display().to_string()])
        .collect()
}

/// The command line of a shell that opens the app.
fn open_line(fixture: &Fixture, file: &Path) -> String {
    let yinz = fixture.binary.display().to_string();
    let args = [yinz].into_iter().chain(open_args(file));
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
        let file = fixture.root.path().join(name);
        let mut command = vec![fixture.binary.display().to_string()];
        command.extend(open_args(&file));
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

    /// Its pane, for commands of `yinz action`.
    pub(super) fn pane(&self) -> &str {
        &self.pane
    }

    fn socket(&self) -> PathBuf {
        self.sockets.join(&self.reference)
    }

    /// The `yinz open` that runs the app.
    fn display(&self) -> Pid {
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
        open_line(&restart.fixture, &files[0]),
        next.display(),
        open_line(&restart.fixture, &files[1]),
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

/// The picture hides what the user types, and the shell behind it must not run that later.
#[test]
fn pane_app_leaves_no_typed_text_for_the_shell() {
    let restart = Restart::start("", 0);
    let root = restart.fixture.root.path();
    let (file, line) = (root.join("app"), root.join("line"));
    let script = format!(
        "{}\necho the shell reads\nread -r line\nprintf %s \"$line\" > '{1}.new'\n\
         mv '{1}.new' '{1}'\nexec sleep 600",
        open_line(&restart.fixture, &file),
        line.display(),
    );
    let command = ["sh", "-c", &script].map(str::to_owned);
    let pane = run_in_pane(restart.fixture.command(), SESSION, &command);
    let app = OpenApp::started(&restart.fixture, &file, pane);
    let window = &restart.source;
    // The window's focus is in another pane.
    let type_line = |text: &str| {
        let write = ["action", "write-chars", "--pane-id", app.pane()];
        let line = format!("{text}\n");
        restart
            .fixture
            .success(&[&["--session", SESSION], &write[..], &[line.as_str()]].concat());
    };
    app.goes_on(window, app.picture(window, None, first));
    type_line("typed over the app");
    window.screen_showing(None, &["typed over the app"]);
    app.end();
    window.screen_showing(None, &["the shell reads"]);
    type_line("typed in the shell");
    let read = until("the shell to read a line", || {
        fs::read_to_string(&line).ok()
    });
    assert_eq!(read, "typed in the shell");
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
