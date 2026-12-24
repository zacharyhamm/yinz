//! A native window that moves between machines from the command palette, over real SSH (#1130).
//! Run with:
//! cargo build --example native_restart
//! cargo x remote-test --build --update-fixtures
//! cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_switch::<case>
//!
//! The window is the production window without a surface, from the `native_restart` shim. The
//! fixture has one container. A second host is therefore a second alias of the window's `ssh`,
//! which leads to the same `sshd` and gives each remote command a home, cache and sockets of its
//! own, so it is another machine as far as Yinz can tell. `native_switch.rs` has the cases that need
//! no container.
use super::super::native_restart::{shim_binary, Proc, HOLDS_ENV, SURFACE_ENV, YINZ_ENV};
use super::super::native_switch::{cancel, choose, close, pick, shows};
use super::native_window::{restarts_in_place, RemoteWindow};
use super::*;
use crate::tests::native_terminal_remote_ssh::sequential_ssh::{proxy_set_enabled, with_link_down};

const PALETTE: &str =
    "load_plugins clear-defaults=true { \"yinz:session-palette\" { shared true; }; }";
/// The alias of the second host, which only the window's `ssh` knows.
const SECOND: &str = "second-remote";

/// The rows of the session list, as the palette labels them.
const ON_LOCAL: &str = "Local / client-update";
const ON_REMOTE: &str = "yinz-remote-pane / client-update";
const ON_SECOND: &str = "second-remote / client-update";

/// The directory of the window's own `ssh`.
fn window_bin(sessions: &Sessions) -> PathBuf {
    sessions.local.root.path().join("window-bin")
}

/// Prepare this host for a window that switches: it remembers `hosts`, and its `ssh` waits before
/// it opens a session for as long as `window-bin/hold` exists. The commands for [`SECOND`] run on
/// the machine at `second` in the container.
fn configure(sessions: &Sessions, hosts: &[&str], second: Option<&Path>) {
    // An earlier test may have been killed while it held the proxy off.
    proxy_set_enabled(true);
    let bin = window_bin(sessions);
    fs::create_dir(&bin).unwrap();
    let environment = second.map_or(String::new(), |second| {
        format!(
            "env {} PATH={}/bin:/usr/local/bin:/usr/bin:/bin ",
            far_environment(second),
            second.display()
        )
    });
    yinz_test_support::write_warm_script(
        &bin.join("ssh"),
        &format!(
            r#"#!/bin/sh
second=
for argument do
 shift
 case "$argument" in
  {SECOND}) second=1 argument={HOST} ;;
  *"'remote-session'"*)
   if [ -e {bin}/hold ]; then
    : > {bin}/held
    while [ -e {bin}/hold ]; do sleep 0.05; done
   fi ;;
 esac
 case "$second$argument" in
  "1'yinz' "*|"1yinz "*) argument={environment}"$argument" ;;
 esac
 set -- "$@" "$argument"
done
[ -z "$second" ] || exec /usr/bin/ssh -F {config} "$@"
exec {first} "$@"
"#,
            bin = quote(bin.to_str().unwrap()),
            environment = quote(&environment),
            config = quote(
                repo()
                    .join("target/remote-test/ssh_config")
                    .to_str()
                    .unwrap()
            ),
            first = quote(
                sessions
                    .local
                    .root
                    .path()
                    .join("ssh-bin/ssh")
                    .to_str()
                    .unwrap()
            ),
        ),
    );
    let root = sessions.local.root.path();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // The window has no `--config`, so it reads the one below its home.
    let home = root.join("home/.config/yinz");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.kdl"),
        format!("default_mode \"locked\"\nenv {{ PATH {path:?}; }}\n"),
    )
    .unwrap();
    for host in hosts {
        yinz_runtime::remote_hosts::remember(&root.join("cache"), host).unwrap();
    }
}

/// The window on the local session, as `executable`.
pub(super) fn window(sessions: &Sessions, executable: &Path) -> Command {
    let mut command = sessions.local.isolated_command(executable);
    command
        .env(
            "YINZ_TEST_CACHE_DIR",
            sessions.local.root.path().join("cache"),
        )
        .env("XDG_DATA_HOME", sessions.local.data.parent().unwrap())
        .env(YINZ_ENV, &sessions.local.binary)
        .env(SURFACE_ENV, "headless")
        .env(HOLDS_ENV, "")
        .args(["source", "--session", SESSION]);
    command
}

/// The second host, which has a session of the same name.
struct SecondHost(PathBuf);

impl SecondHost {
    fn start() -> Self {
        let host = Self(PathBuf::from(format!(
            "/tmp/ys-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        )));
        install_far(&host.0, PALETTE);
        far_yinz(
            &host.0,
            &[
                "--layout-string",
                &session_layout(&host.0, "SECOND"),
                "attach",
                "--create-background",
                SESSION,
            ],
        );
        host
    }
}

impl Drop for SecondHost {
    fn drop(&mut self) {
        remove_far(&self.0);
    }
}

/// A window and the machines it moves between. It ends before their sessions do.
struct Switching {
    window: Proc,
    second: Option<SecondHost>,
    sessions: Sessions,
}

impl Switching {
    /// Open the window on the local session.
    fn start(second: Option<SecondHost>) -> Self {
        let sessions = Sessions::with_plugins(PALETTE);
        let hosts: &[&str] = match &second {
            Some(_) => &[HOST, SECOND],
            None => &[HOST],
        };
        configure(&sessions, hosts, second.as_ref().map(|host| &*host.0));
        let window = Proc::spawn(
            "window",
            window(&sessions, &shim_binary()),
            sessions.local.root.path().join("window.log"),
        );
        window.event("attached");
        shows(&window, "READY-LOCAL");
        Self {
            window,
            second,
            sessions,
        }
    }

    /// Open the list from the local or remote session, which the window shows.
    fn list(&self, far: bool) {
        list(&self.sessions, far);
    }

    /// Type `line` into the session on screen, whose pane echoes with `marker`.
    fn heard(&mut self, marker: &str, line: &str) {
        self.window.type_text(line);
        shows(&self.window, &format!("ECHO-{marker}:{line}"));
    }

    /// Wait until the local or remote session has this many clients.
    fn clients(&self, far: bool, count: usize) {
        let operation = uuid::Uuid::new_v4().to_string();
        observe("the clients of a session", || {
            let clients = self.sessions.peer(far).0.inventory(&operation).clients;
            (clients.len() == count).then_some(())
        });
    }

    /// The lines typed into the local or remote session.
    fn typed(&self, far: bool) -> Vec<String> {
        let input = self.sessions.root(far).join("input");
        lines(&self.sessions.read(far, &input))
    }
}

fn list(sessions: &Sessions, far: bool) {
    sessions.command(far, &["--session", SESSION, "action", "open-sessions"]);
}

fn lines(input: &str) -> Vec<String> {
    input.lines().map(str::to_owned).collect()
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn switches_from_local_to_remote_and_back() {
    let mut switching = Switching::start(None);
    switching.heard("LOCAL", "first");

    switching.list(false);
    choose(&mut switching.window, &[ON_REMOTE, ON_LOCAL]);
    shows(&switching.window, "READY-REMOTE");
    switching.heard("REMOTE", "second");
    switching.clients(false, 0);
    switching.clients(true, 1);

    switching.list(true);
    choose(&mut switching.window, &[ON_LOCAL, ON_REMOTE]);
    shows(&switching.window, "READY-LOCAL");
    switching.heard("LOCAL", "third");
    switching.clients(true, 0);
    switching.clients(false, 1);

    assert_eq!(switching.typed(false), ["first", "third"]);
    assert_eq!(switching.typed(true), ["second"]);
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn switches_between_hosts_with_one_session_name() {
    let mut switching = Switching::start(Some(SecondHost::start()));
    switching.list(false);
    choose(&mut switching.window, &[ON_REMOTE, ON_SECOND, ON_LOCAL]);
    shows(&switching.window, "READY-REMOTE");
    switching.heard("REMOTE", "first");

    switching.list(true);
    choose(&mut switching.window, &[ON_SECOND, ON_REMOTE, ON_LOCAL]);
    shows(&switching.window, "READY-SECOND");
    switching.heard("SECOND", "second");
    switching.clients(true, 0);

    let second = &switching.second.as_ref().unwrap().0;
    far_yinz(second, &["--session", SESSION, "action", "open-sessions"]);
    choose(&mut switching.window, &[ON_REMOTE, ON_SECOND, ON_LOCAL]);
    shows(&switching.window, "READY-REMOTE");
    switching.heard("REMOTE", "third");
    switching.clients(true, 1);

    assert_eq!(switching.typed(true), ["first", "third"]);
    let second = &switching.second.as_ref().unwrap().0;
    let typed = remote(&format!("cat {}/input", second.display()));
    assert_eq!(lines(&typed), ["second"]);
    let local = switching.sessions.local.root.path().join("input");
    assert!(!local.exists(), "input reached the local session");
}

/// The window stays on its session, which hears it, both when the user cancels while the host is
/// being opened and when the link to that host is down. The next switch succeeds.
#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn cancelled_and_failed_switches_keep_the_current_session() {
    let mut switching = Switching::start(None);
    let bin = window_bin(&switching.sessions);
    fs::write(bin.join("hold"), "").unwrap();
    switching.list(false);
    choose(&mut switching.window, &[ON_REMOTE, ON_LOCAL]);
    observe("the opening to be held", || {
        bin.join("held").exists().then_some(())
    });
    cancel(&mut switching.window);
    shows(&switching.window, "READY-LOCAL");
    switching.heard("LOCAL", "after-the-cancel");
    fs::remove_file(bin.join("hold")).unwrap();

    switching.list(false);
    pick(&mut switching.window, &[ON_REMOTE, ON_LOCAL]);
    with_link_down(|| {
        switching.window.press("enter");
        switching
            .window
            .screen_until("why the switch failed", |screen| {
                screen.contains("SSH bootstrap on")
            });
        close(&mut switching.window);
        shows(&switching.window, "READY-LOCAL");
        switching.heard("LOCAL", "after-the-failure");
    });
    switching.clients(true, 0);

    switching.list(false);
    choose(&mut switching.window, &[ON_REMOTE, ON_LOCAL]);
    shows(&switching.window, "READY-REMOTE");
    switching.heard("REMOTE", "after-the-switch");
    assert_eq!(
        switching.typed(false),
        ["after-the-cancel", "after-the-failure"]
    );
    assert_eq!(switching.typed(true), ["after-the-switch"]);
}

/// The window takes part in the update of the host that it moved to. It restarts in place and
/// returns to that host's session, and the local session of the same name stays as it was.
#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn update_after_a_switch_restarts_in_place_on_the_new_host() {
    let sessions = Sessions::with_plugins(PALETTE);
    configure(&sessions, &[HOST], None);
    let window =
        RemoteWindow::switched(sessions, ReleaseChannel::Prerelease, |sessions, window| {
            window.event("attached");
            shows(window, "READY-LOCAL");
            list(sessions, false);
            choose(window, &[ON_REMOTE, ON_LOCAL]);
            shows(window, "READY-REMOTE");
        });
    restarts_in_place(window);
}
