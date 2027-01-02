//! A native window that moves between machines from the command palette (#1130).
//!
//! Every part that ships runs as it ships: real servers with the real session palette, and the
//! production window in a process of its own. That is the `native_restart` shim, which runs the
//! window without a surface (see `examples/native_restart/`). It has to be its own process, because
//! a window starts the server of a restored local session from its own executable, which the shim
//! forwards to the real `yinz`, and because its cache, sockets and remembered hosts come from the
//! environment.
//!
//! The other machines are two [`StubHost`]s, each with its own home, cache, sockets and sessions.
//! `sequential_update_ssh.rs` has the cases over a real SSH server.
use super::native_restart::{default_data, shim_binary, Proc, HOLDS_ENV, SURFACE_ENV, YINZ_ENV};
use super::stub_ssh_host::StubHost;
use super::*;

/// The one session name that every machine uses.
const WORK: &str = "work";
/// What [`seed_saved`] saves.
const KEPT: &str = "kept";

/// The rows of the session list, as the palette labels them.
const ON_LOCAL: &str = "Local / work";
const ON_A: &str = "box-a / work";
const ON_B: &str = "box-b / work";

/// A machine as far as Yinz can tell: its own home, cache, sockets and sessions.
struct Machine {
    name: &'static str,
    fixture: Fixture,
}

impl Machine {
    /// `config` goes before the settings that every machine has.
    fn new(name: &'static str, config: &str) -> Self {
        // The clients here open sessions within the product's deadlines, and nothing is large.
        let root = real_fixture::RealFixture::in_memory("yns-");
        let data = default_data(root.path(), &root.path().join("data"));
        let fixture = Fixture::with_installed(root, Fixture::built_binary(), data);
        yinz_runtime::builtin_generation::install(&fixture.data).unwrap();
        let config = format!(
            "{config}detachable_panes false\nmirror_session false\npane_animations false\n\
             default_mode \"locked\"\n\
             load_plugins clear-defaults=true {{ \"yinz:session-palette\" {{ shared true; }}; }}\n"
        );
        fs::write(fixture.root.path().join("config.kdl"), &config).unwrap();
        // A process without `--config` reads this one on every platform.
        let home = fixture.root.path().join("home/.config/yinz");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("config.kdl"), &config).unwrap();
        Self { name, fixture }
    }

    fn cache(&self) -> PathBuf {
        self.fixture.root.path().join("cache")
    }

    /// The real `yinz` on this machine. The environment of [`Fixture::isolated_command`] has no
    /// test worker, so the server verifies its own executable and runs the builtin palette.
    fn command(&self) -> Command {
        let mut command = self.fixture.command();
        command.env("YINZ_TEST_CACHE_DIR", self.cache());
        command
    }

    fn yinz(&self, args: &[&str]) {
        let output = self.command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}: {args:?}: {output:?}",
            self.name
        );
    }

    /// The file that gets each line typed into `session`.
    fn input(&self, session: &str) -> PathBuf {
        self.fixture.root.path().join(format!("{session}-input"))
    }

    /// The lines typed into `session`.
    fn typed(&self, session: &str) -> Vec<String> {
        let input = fs::read_to_string(self.input(session)).unwrap_or_default();
        input.lines().map(str::to_owned).collect()
    }

    /// A layout with one pane, which says which session of which machine it is and what it hears.
    /// `options` are the pane's.
    fn layout(&self, session: &str, options: &str) -> String {
        let script = self.fixture.root.path().join(format!("{session}-pane"));
        yinz_test_support::write_warm_script(
            &script,
            &format!(
                "#!/bin/sh\n[ \"$1\" = run ] || exit 0\nprintf 'READY {name} {session}\\n'\n\
                 while IFS= read -r line; do\n printf '%s\\n' \"$line\" >> '{input}'\n \
                 printf '{name} {session} heard %s\\n' \"$line\"\ndone\n",
                name = self.name,
                input = self.input(session).display(),
            ),
        );
        format!(
            "layout {{ pane command=\"{}\" {options} {{ args \"run\"; }}; }}",
            script.display()
        )
    }

    fn start(&self, session: &str) {
        self.yinz(&[
            "--layout-string",
            &self.layout(session, ""),
            "attach",
            "--create-background",
            session,
        ]);
        // As `Fixture::start`: the command returns before the server's main loop answers.
        self.clients(session);
    }

    fn socket(&self, session: &str) -> PathBuf {
        self.fixture.socket().with_file_name(session)
    }

    fn clients(&self, session: &str) -> Vec<yinz_types::session_update::Client> {
        Peer::connect(&self.socket(session))
            .inventory(&uuid::Uuid::new_v4().to_string())
            .clients
    }

    /// Wait until `session` has this many clients. A client leaves some time after its window has.
    fn clients_until(&self, session: &str, count: usize) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let clients = self.clients(session);
            if clients.len() == count {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{} / {session} should have {count} clients: {clients:?}",
                self.name
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    /// Save `session`, which does not run, as an ended server leaves it: its command waits.
    fn seed_saved(&self, session: &str) {
        let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs {
            test_cache_dir: Some(self.cache()),
            ..yinz_runtime::PathInputs::for_root(self.fixture.root.path())
        })
        .unwrap();
        let info = yinz_types::data::SessionInfo {
            name: session.into(),
            ..Default::default()
        };
        yinz_runtime::session_checkpoint::write_checkpoint(
            &paths.session_info_folder(&session.into()),
            &yinz_session::metadata::session_info::to_string(&info).unwrap(),
            &(
                self.layout(session, "start_suspended=true"),
                Default::default(),
            ),
        )
        .unwrap();
    }
}

/// The window's machine, the two hosts that it remembers, and their `ssh`. They end in this order:
/// the window before the sessions it shows, and `local` after the hosts, because a session that the
/// window restores on a host is a descendant of the window and keeps the lease of its fixture.
struct Machines {
    window: Option<Proc>,
    a: Machine,
    b: Machine,
    local: Machine,
    host_a: StubHost,
    /// Kept for its `ssh`, which the window uses.
    _host_b: StubHost,
}

impl Machines {
    /// Every machine runs [`WORK`].
    fn start() -> Self {
        let machines = Self::with_empty_a();
        machines.a.start(WORK);
        machines
    }

    fn with_empty_a() -> Self {
        Self::configured("")
    }

    fn configured(bindings: &str) -> Self {
        let machines = Self::without_local_session(bindings);
        machines.local.start(WORK);
        machines
    }

    fn without_local_session(bindings: &str) -> Self {
        let (a, b) = (Machine::new("box-a", ""), Machine::new("box-b", ""));
        let [host_a, host_b] = [&a, &b].map(|host| StubHost::new(&host.command(), "127.0.0.1"));
        let bin = host_a.root().join("bin");
        fs::create_dir(&bin).unwrap();
        // The destination is an argument of its own in each call of the client, whether for the
        // configuration, a remote command or a forward.
        yinz_test_support::write_warm_script(
            &bin.join("ssh"),
            &format!(
                "#!/bin/sh\nfor argument; do\n case \"$argument\" in\n  box-a) exec '{}/ssh' \"$@\" ;;\n  \
                 box-b) exec '{}/ssh' \"$@\" ;;\n esac\ndone\necho \"no such host: $*\" >&2\nexit 255\n",
                host_a.root().display(),
                host_b.root().display(),
            ),
        );
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let local = Machine::new("local", &format!("{bindings}env {{ PATH {path:?}; }}\n"));
        for host in ["box-a", "box-b"] {
            yinz_runtime::remote_hosts::remember(&local.cache(), host).unwrap();
        }
        b.start(WORK);
        Self {
            window: None,
            local,
            a,
            b,
            host_a,
            _host_b: host_b,
        }
    }

    /// Open the window on [`WORK`] of its own machine, or of `host`.
    fn open(&mut self, host: Option<&str>) {
        let mut command = self.local.fixture.isolated_command(&shim_binary());
        command
            .env("YINZ_TEST_CACHE_DIR", self.local.cache())
            .env(YINZ_ENV, &self.local.fixture.binary)
            .env(SURFACE_ENV, "headless")
            .env(HOLDS_ENV, "")
            .args(["source", "--session", WORK]);
        if let Some(host) = host {
            let path = std::env::var("PATH").unwrap_or_default();
            let bin = self.host_a.root().join("bin");
            command
                .env("PATH", format!("{}:{path}", bin.display()))
                .args(["--remote", host]);
        }
        let log = self.local.fixture.root.path().join("window.log");
        let window = Proc::spawn("window", command, log);
        window.event("attached");
        let on = host.unwrap_or("local");
        window.screen_until("its first session", |screen| {
            screen.contains(&format!("READY {on} {WORK}"))
        });
        self.window = Some(window);
    }

    fn window(&mut self) -> &mut Proc {
        self.window.as_mut().expect("an open window")
    }

    /// Open the list of sessions from `machine`, which the window shows.
    fn list(&self, machine: &Machine) {
        machine.yinz(&["--session", WORK, "action", "open-sessions"]);
    }
}

impl Drop for Machines {
    fn drop(&mut self) {
        // The window is killed, which leaves the stub's end of a forward running with the lease of
        // `local`.
        self.window.take();
        for forward in StubHost::local_ends(&self.local.fixture.root.socket_dir().join("client")) {
            let _ = nix::sys::signal::kill(forward, nix::sys::signal::Signal::SIGKILL);
        }
    }
}

/// Wait until the list has every one of `rows`, then filter it by the label of the first, which no
/// other row matches.
pub(super) fn pick(window: &mut Proc, rows: &[&str]) {
    window.screen_until(&format!("{rows:?}"), |screen| {
        rows.iter().all(|row| screen.contains(row))
    });
    let (row, others) = rows.split_first().expect("a row to choose");
    window.type_text(row);
    window.screen_until(&format!("only {row:?}"), |screen| {
        // The query repeats the label. A list that is still loading takes no choice.
        screen.matches(row).count() > 1
            && !others.iter().any(|other| screen.contains(other))
            && !screen.contains("Loading…")
    });
}

/// [`pick`], then choose that row.
pub(super) fn choose(window: &mut Proc, rows: &[&str]) {
    pick(window, rows);
    window.press("enter");
}

/// Wait until the window shows `text` and no list over it.
pub(super) fn shows(window: &Proc, text: &str) {
    window.screen_until(&format!("{text:?} alone"), |screen| {
        screen.contains(text) && !screen.contains("Switch session")
    });
}

/// Stop waiting for a switch that the list is still opening, then close the list.
pub(super) fn cancel(window: &mut Proc) {
    window.screen_until("a switch in progress", |screen| {
        screen.contains("Esc stops")
    });
    window.press("escape");
    close(window);
}

/// Close the list, which waits for nothing.
pub(super) fn close(window: &mut Proc) {
    window.screen_until("an idle list", |screen| screen.contains("Esc Close"));
    window.press("escape");
}

/// Type `line` into `session` of the machine `name`, and wait for that session's answer.
fn heard(window: &mut Proc, name: &str, session: &str, line: &str) {
    window.type_text(line);
    shows(window, &format!("{name} {session} heard {line}"));
}

#[test]
fn native_bookmark_one_opens_the_clients_local_session_from_ssh() {
    use yinz_types::session_destination::{Bookmark, Destination};
    for (name, running, bookmarked) in [
        (WORK, true, false),
        ("local", false, false),
        ("home", false, true),
    ] {
        let mut machines = Machines::without_local_session("");
        let local = &machines.local;
        let file = local.fixture.data.join("session-bookmarks.json");
        let expected = [Bookmark {
            slot: 1,
            name: name.into(),
            destination: Destination::Local,
        }];
        if bookmarked {
            fs::write(&file, serde_json::to_vec(&expected).unwrap()).unwrap();
        }
        if running {
            local.start(name);
        } else {
            let layout = local.fixture.root.path().join("local.kdl");
            fs::write(&layout, local.layout(name, "")).unwrap();
            for config in ["config.kdl", "home/.config/yinz/config.kdl"] {
                let file = local.fixture.root.path().join(config);
                let mut settings = fs::read_to_string(&file).unwrap();
                settings.push_str(&format!("default_layout {layout:?}\n"));
                fs::write(file, settings).unwrap();
            }
        }
        machines.open(Some("box-b"));
        if !running {
            assert!(!machines.local.socket(name).exists());
        }
        machines.window().press("1");
        shows(machines.window(), &format!("READY local {name}"));
        heard(machines.window(), "local", name, "home");
        assert_eq!(machines.local.clients(name).len(), 1);
        machines.b.clients_until(WORK, 0);
        let saved: Vec<Bookmark> = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(saved, expected);
    }
}

/// The window starts on another machine, so nothing local has asked for apps yet.
#[cfg(target_os = "linux")]
#[test]
fn pane_app_shows_in_a_window_that_was_remote_first() {
    use super::pane_apps::{support, OpenApp};
    let mut machines = Machines::without_local_session("");
    // Only a detachable pane has a reference, by which a window finds its app.
    let config = machines.local.fixture.root.path().join("config.kdl");
    let settings = fs::read_to_string(&config).unwrap();
    let detachable = settings.replace("detachable_panes false", "detachable_panes true");
    fs::write(&config, detachable).unwrap();
    machines.local.start(WORK);
    machines.open(Some("box-b"));
    assert_eq!(support(machines.window(), 0), None);
    machines.window().press("1");
    shows(machines.window(), "READY local work");
    let local = &machines.local;
    let app = OpenApp::start(&local.fixture, local.command(), WORK, "app");
    let window = machines.window();
    let shown = app.picture(window, None, |_| true);
    app.goes_on(window, shown);
}

/// Both machines have a session with the same name, and the app belongs to only one of them. It is
/// there again when the window comes back.
#[cfg(target_os = "linux")]
#[test]
fn app_pane_comes_back_after_a_switch_between_machines() {
    use super::detached_apps::{placeholders, DetachedApp};
    let mut machines = Machines::start();
    machines.open(Some("box-a"));
    let mut window = machines.window.take().unwrap();
    let app = DetachedApp::open(&machines.local.fixture, &mut window);
    let remote = &machines.a.fixture;
    let shown = app.shown_in(remote, WORK);
    let last = shown.goes_on(&window, shown.picture(&window, None, |_| true));

    machines.list(&machines.a);
    choose(&mut window, &[ON_LOCAL, ON_A, ON_B]);
    shows(&window, "READY local work");
    shown.leaves(&window);
    app.assert_runs();
    assert_eq!(app.shown_in(remote, WORK).pane(), shown.pane());
    assert_eq!(
        placeholders(&machines.local.fixture, WORK),
        [] as [String; 0]
    );

    machines.list(&machines.local);
    choose(&mut window, &[ON_A, ON_B, ON_LOCAL]);
    shown.goes_on(&window, last);
    assert_eq!(app.shown_in(remote, WORK).pane(), shown.pane());
    app.close(remote, WORK, &window);
}

/// The list has the sessions of this machine and of both remembered hosts, which share one name.
/// The window moves from this machine to a host, to the other host and back, and what is typed
/// reaches only the session on screen.
#[test]
fn native_switch_lists_other_machines_and_moves_between_them() {
    let mut machines = Machines::start();
    machines.open(None);
    heard(machines.window(), "local", WORK, "first");

    machines.list(&machines.local);
    choose(machines.window(), &[ON_A, ON_B, ON_LOCAL]);
    shows(machines.window(), "READY box-a work");
    heard(machines.window(), "box-a", WORK, "second");
    machines.local.clients_until(WORK, 1);
    assert_eq!(machines.a.clients(WORK).len(), 1);

    machines.list(&machines.a);
    choose(machines.window(), &[ON_B, ON_A, ON_LOCAL]);
    shows(machines.window(), "READY box-b work");
    heard(machines.window(), "box-b", WORK, "third");
    machines.a.clients_until(WORK, 0);

    machines.list(&machines.b);
    choose(machines.window(), &[ON_LOCAL, ON_A, ON_B]);
    shows(machines.window(), "READY local work");
    heard(machines.window(), "local", WORK, "fourth");
    machines.b.clients_until(WORK, 0);

    assert_eq!(machines.local.typed(WORK), ["first", "fourth"]);
    assert_eq!(machines.a.typed(WORK), ["second"]);
    assert_eq!(machines.b.typed(WORK), ["third"]);
}

#[test]
fn native_bookmark_manager_checks_remote_saved_and_deleted_names_and_assigns_without_switching() {
    use yinz_types::session_destination::{Bookmark, Destination};
    let mut machines =
        Machines::configured("keybinds { locked { bind \"Esc\" { ToggleCommandPalette; }; }; }\n");
    machines.a.seed_saved(KEPT);
    let file = machines.local.fixture.data.join("session-bookmarks.json");
    let remote = |slot, host: &str, name: &str| Bookmark {
        destination: Destination::Remote(host.into()),
        name: name.into(),
        slot,
    };
    fs::write(
        &file,
        serde_json::to_vec(&[remote(2, "box-a", KEPT), remote(3, "box-a", "deleted")]).unwrap(),
    )
    .unwrap();
    machines.open(None);
    let window = machines.window();
    window.press("escape");
    window.screen_until("the command palette", |screen| {
        screen.contains("Do · Project")
    });
    window.type_field("Manage session bookmarks");
    window.screen_until("the manager action", |screen| {
        screen.contains("Manage session bookmarks…")
    });
    window.press("enter");
    window.screen_until("remote saved session and confirmed deletion", |screen| {
        screen.contains("box-a / kept") && screen.contains("Saved") && screen.contains("3 · Empty")
    });
    window.type_field("3 · Empty");
    window.press("enter");
    window.screen_until("an empty slot", |screen| screen.contains("Assign session…"));
    window.press("enter");
    choose(window, &[ON_B]);
    window.screen_until("the refreshed manager", |screen| {
        screen.contains("3 · box-b / work")
            && screen.contains("Running")
            && screen.contains("box-a / kept")
    });
    let mut list: Vec<Bookmark> = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    list.sort_by_key(|b| b.slot);
    assert_eq!(
        list,
        [
            Bookmark {
                slot: 1,
                destination: Destination::Local,
                name: WORK.into()
            },
            remote(2, "box-a", KEPT),
            remote(3, "box-b", WORK),
        ]
    );
    assert_eq!(machines.local.clients(WORK).len(), 1);
    assert!(machines.b.clients(WORK).is_empty());
}

#[test]
fn native_switch_creates_a_session_on_an_empty_remote_machine() {
    let mut machines = Machines::with_empty_a();
    machines.open(None);
    machines.list(&machines.local);
    let window = machines.window();
    window.screen_until("a host without a running session", |screen| {
        screen.contains("box-a") && screen.contains("no live sessions")
    });
    choose(window, &["box-a", ON_LOCAL, ON_B]);
    window.screen_until("the remote name form", |screen| {
        screen.contains("New session on box-a") && screen.contains("Name (optional)")
    });
    // The name is already taken on the source machine.
    window.type_field(WORK);
    window.press("enter");
    window.press("enter");
    window.screen_until("the new session", |screen| {
        screen.contains(WORK)
            && !screen.contains("New session on box-a")
            && !screen.contains("READY local work")
    });
    machines.local.clients_until(WORK, 1);
    assert_eq!(machines.a.clients(WORK).len(), 1);
    assert!(machines.b.clients(WORK).is_empty());
    machines.list(&machines.a);
    choose(machines.window(), &[ON_LOCAL, ON_A, ON_B]);
    shows(machines.window(), "READY local work");
}

/// Choose the saved session of `row` in **Switch session** and run the command it holds back.
fn restore(window: &mut Proc, row: &str, on: &str) {
    choose(window, &[row]);
    shows(window, "Waiting to run");
    window.press("enter");
    shows(window, &format!("READY {on} {KEPT}"));
    heard(window, on, KEPT, "restored");
}

#[test]
fn native_switch_restores_a_saved_session_from_a_local_window() {
    let mut machines = Machines::start();
    machines.local.seed_saved(KEPT);
    machines.open(None);

    machines.list(&machines.local);
    restore(machines.window(), "Local / kept", "local");
    machines.local.clients_until(WORK, 1);
    assert_eq!(machines.local.clients(KEPT).len(), 1);
    assert_eq!(machines.local.typed(KEPT), ["restored"]);
}

/// The saved session is one of the window's host, which restores it. Nothing of that name starts
/// on the window's own machine.
#[test]
fn native_switch_restores_a_saved_session_from_a_remote_window() {
    let mut machines = Machines::start();
    machines.a.seed_saved(KEPT);
    machines.open(Some("box-a"));

    machines.list(&machines.a);
    restore(machines.window(), "box-a / kept", "box-a");
    machines.a.clients_until(WORK, 0);
    assert_eq!(machines.a.clients(KEPT).len(), 1);
    assert_eq!(machines.a.typed(KEPT), ["restored"]);
    assert!(!machines.local.socket(KEPT).exists());
    assert!(machines.local.clients(WORK).is_empty());
}

/// Neither a switch that the user cancels while the host is being reached nor one that fails moves
/// the window, and neither is in the way of the next.
#[test]
fn native_switch_cancelled_or_failed_keeps_the_current_session() {
    let mut machines = Machines::start();
    machines.open(None);
    let host = machines.host_a.root();
    // The stub runs this file before the command that opens a session.
    let hook = host.join("bootstrap");
    fs::write(
        &hook,
        ": > \"$dir/held\"\nwhile [ ! -e \"$dir/go\" ]; do sleep 0.05; done\n",
    )
    .unwrap();

    machines.list(&machines.local);
    choose(machines.window(), &[ON_A, ON_B, ON_LOCAL]);
    let deadline = Instant::now() + TIMEOUT;
    while !host.join("held").exists() {
        assert!(Instant::now() < deadline, "the switch never reached box-a");
        std::thread::park_timeout(Duration::from_millis(10));
    }
    cancel(machines.window());
    shows(machines.window(), "READY local work");
    heard(machines.window(), "local", WORK, "after-the-cancel");

    fs::write(
        &hook,
        "echo 'test@box-a: Permission denied (publickey).' >&2\nexit 255\n",
    )
    .unwrap();
    machines.list(&machines.local);
    choose(machines.window(), &[ON_A, ON_B, ON_LOCAL]);
    machines
        .window()
        .screen_until("why the switch failed", |screen| {
            screen.contains("SSH bootstrap on box-a") && screen.contains("Permission denied")
        });
    close(machines.window());
    shows(machines.window(), "READY local work");
    heard(machines.window(), "local", WORK, "after-the-failure");
    assert!(machines.a.clients(WORK).is_empty());

    fs::remove_file(&hook).unwrap();
    machines.list(&machines.local);
    choose(machines.window(), &[ON_A, ON_B, ON_LOCAL]);
    shows(machines.window(), "READY box-a work");
    heard(machines.window(), "box-a", WORK, "after-the-switch");
    assert_eq!(
        machines.local.typed(WORK),
        ["after-the-cancel", "after-the-failure"]
    );
    assert_eq!(machines.a.typed(WORK), ["after-the-switch"]);
}

fn submit_host(window: &mut Proc, host: &str) {
    choose(window, &["Connect to host…", ON_LOCAL, ON_B]);
    window.screen_until("the host form", |screen| {
        screen.contains("SSH host:") && screen.contains("List sessions")
    });
    window.type_field(host);
    window.press("enter");
    window.press("enter");
}

#[test]
fn native_switch_lists_a_new_host_only_after_local_confirmation() {
    let mut machines = Machines::start();
    let cache = machines.local.cache();
    fs::write(cache.join("remote-hosts.json"), r#"["box-b"]"#).unwrap();
    let failure = machines.host_a.root().join("other");
    fs::write(&failure, "echo 'Host unreachable' >&2\nexit 255\n").unwrap();
    machines.open(None);
    machines.list(&machines.local);
    submit_host(machines.window(), "box-a");
    let prompt = |window: &Proc| {
        window.screen_until("the local prompt", |screen| {
            screen.contains("SSH confirmation for box-a")
        })
    };
    prompt(machines.window());
    assert!(machines.host_a.calls().is_empty());
    machines.window().press("escape");
    machines.window().screen_until("refusal", |screen| {
        screen.contains("SSH connection refused")
    });
    assert!(machines.host_a.calls().is_empty());

    machines.window().press("enter");
    prompt(machines.window());
    assert!(machines.host_a.calls().is_empty());
    machines.window().press("ctrl shift enter");
    machines
        .window()
        .screen_until("a failed listing", |screen| {
            screen.contains("Host unreachable")
        });
    assert!(!machines.host_a.calls().is_empty());
    fs::remove_file(failure).unwrap();
    machines.window().press("enter");
    prompt(machines.window());
    machines.window().press("ctrl shift enter");
    let result = "work — box-a";
    machines
        .window()
        .screen_until("only the requested host", |screen| {
            screen.contains(result) && !screen.contains(ON_B) && !screen.contains(ON_LOCAL)
        });
    assert_eq!(yinz_runtime::remote_hosts::load(&cache).unwrap(), ["box-b"]);
    machines.window().type_field(ON_A);
    machines
        .window()
        .screen_until("the filtered remote session", |screen| {
            screen.contains(ON_A) && screen.contains(result) && screen.contains("Enter Choose")
        });
    machines.window().press("enter");
    shows(machines.window(), "READY box-a work");
    heard(machines.window(), "box-a", WORK, "connected");

    // Bookmark 1 keeps the local session attached while the new host has focus.
    machines.local.clients_until(WORK, 1);
    machines.window().press("1");
    shows(machines.window(), "READY local work");
    heard(machines.window(), "local", WORK, "back");
    machines.a.clients_until(WORK, 0);
}

#[test]
fn native_switch_can_back_out_after_an_invalid_host() {
    let mut machines = Machines::start();
    machines.open(None);
    machines.list(&machines.local);
    submit_host(machines.window(), "-invalid");
    machines.window().screen_until("invalid host", |screen| {
        screen.contains("refusing remote host")
    });
    machines.window().press("escape");
    machines
        .window()
        .screen_until("the filtered switcher", |screen| {
            screen.contains("Connect to host…") && screen.contains("Switch session")
        });
    assert_eq!(machines.local.clients(WORK).len(), 1);
}
