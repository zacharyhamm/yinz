//! `yinz terminal --remote` through a stub `ssh` on `PATH`, launched without a controlling
//! terminal as from a desktop. The loopback stub runs each bootstrap with this worktree's
//! `yinz` and serves the forward with `forward_relay.py`, so the far side is the fixture's own
//! sessions. Graphical cases need the host's display and are ignored by default.
use super::*;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use std::process::ExitStatus;

/// What the stub `ssh` does with a bootstrap or discovery command.
#[derive(Clone, Copy)]
enum Stub {
    /// Run it here with this worktree's `yinz`, as the far machine would.
    Loopback,
    /// Never answer, until killed.
    Hang,
    /// Fail as OpenSSH does under BatchMode without a usable key.
    Auth,
    /// Fail as OpenSSH does for an unknown or changed host key.
    HostKey,
    /// Refuse as an incompatible remote Yinz does.
    Compat,
}

impl Stub {
    fn as_str(self) -> &'static str {
        match self {
            Stub::Loopback => "loopback",
            Stub::Hang => "hang",
            Stub::Auth => "auth",
            Stub::HostKey => "hostkey",
            Stub::Compat => "compat",
        }
    }
}

struct RemoteFixture {
    native: NativeFixture,
    stub: PathBuf,
}

impl RemoteFixture {
    fn new() -> Self {
        let native = NativeFixture::new();
        let stub = native.fixture.path().join("stub");
        fs::create_dir(&stub).unwrap();
        let relay =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/unit/native_terminal/forward_relay.py");
        let bin = Path::new(env!("CARGO_BIN_EXE_yinz")).parent().unwrap();
        yinz_test_support::write_warm_script(
            &stub.join("ssh"),
            &format!(
                r#"STUB='{stub}'
spec=''; prev=''; last=''
for arg in "$@"; do
  [ "$prev" = -L ] && spec=$arg
  prev=$arg; last=$arg
done
if [ -n "$spec" ]; then
  echo $$ > "$STUB/forward.pid"
  exec "$YINZ_TEST_PYTHON" '{relay}' "$spec"
fi
echo $$ > "$STUB/bootstrap.pid"
case "$(cat "$STUB/mode")" in
  hang) exec sleep 600 ;;
  auth) echo 'Permission denied (publickey).' >&2; exit 255 ;;
  hostkey) echo 'Host key verification failed.' >&2; exit 255 ;;
  compat) echo 'Error: Yinz compatibility mismatch: incompatible wire contracts' >&2; exit 1 ;;
  *) PATH='{bin}':"$PATH" exec /bin/sh -c "$last" ;;
esac"#,
                stub = stub.display(),
                relay = relay.display(),
                bin = bin.display(),
            ),
        );
        let fixture = Self { native, stub };
        fixture.set(Stub::Loopback);
        fixture
    }

    fn set(&self, stub: Stub) {
        fs::write(self.stub.join("mode"), stub.as_str()).unwrap();
        for pid in ["bootstrap.pid", "forward.pid"] {
            let _ = fs::remove_file(self.stub.join(pid));
        }
    }

    /// `yinz terminal --remote loopback ARGS`, without a terminal, stdio in files under `label`.
    fn terminal(&self, args: &[&str], label: &str) -> (Command, PathBuf) {
        let mut command = self.native.command_without_data_dir();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.stub.clone()];
        paths.extend(std::env::split_paths(&path));
        command
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("YINZ_TEST_PYTHON", yinz_test_support::python_executable())
            .args(["terminal", "--remote", "loopback"])
            .args(args);
        let stderr = without_tty(&mut command, &self.native.fixture.path().join(label));
        (command, stderr)
    }

    fn pid(&self, name: &str) -> Option<i32> {
        fs::read_to_string(self.stub.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Sockets left in the client tunnel directory, where every forward listens.
    fn tunnels(&self) -> Vec<PathBuf> {
        match fs::read_dir(self.native.fixture.socket_dir().join("client")) {
            Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => panic!("read the client tunnel directory: {error}"),
        }
    }

    /// The stub process `name` recorded is gone and nothing is left in the tunnel directory.
    fn assert_released(&self, name: &str) {
        let pid = self
            .pid(name)
            .unwrap_or_else(|| panic!("{name} was never recorded"));
        wait_until(&format!("{name} {pid} to be gone"), || gone(pid));
        assert_eq!(self.tunnels(), Vec::<PathBuf>::new());
    }

    fn sessions(&self) -> String {
        let output = self.native.command().arg("list-sessions").output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

fn gone(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None) == Err(nix::errno::Errno::ESRCH)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn wait_exit(child: &mut Child, what: &str) -> ExitStatus {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("timed out waiting for {what}");
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn signal(child: &Child, signal: Signal) {
    kill(Pid::from_raw(child.id() as i32), signal).unwrap();
}

fn assert_graphical() {
    assert!(
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some(),
        "graphical cases need DISPLAY or WAYLAND_DISPLAY"
    );
}

/// A signal during preparation stops the ssh it started and exits 128+N.
fn signal_during_preparation(fixture: &RemoteFixture, args: &[&str], sig: Signal, label: &str) {
    fixture.set(Stub::Hang);
    let (mut command, stderr) = fixture.terminal(args, label);
    let mut child = command.spawn().unwrap();
    while_running(
        &mut child,
        "the bootstrap ssh to start",
        yinz_test_support::default_timeout(),
        || fixture.pid("bootstrap.pid"),
    );
    signal(&child, sig);
    let status = wait_exit(&mut child, &format!("{label} to exit"));
    let stderr = fs::read_to_string(stderr).unwrap();
    assert_eq!(status.code(), Some(128 + sig as i32), "{label}: {stderr}");
    assert!(!stderr.contains("Error:"), "{label}: {stderr}");
    fixture.assert_released("bootstrap.pid");
}

#[test]
fn headless_signal_during_preparation_stops_ssh() {
    let fixture = RemoteFixture::new();
    for sig in [Signal::SIGTERM, Signal::SIGHUP, Signal::SIGINT] {
        signal_during_preparation(
            &fixture,
            &["work", "--headless"],
            sig,
            &format!("headless-{sig}"),
        );
    }
}

#[test]
#[ignore = "requires a graphical desktop"]
fn graphical_signal_while_connecting_stops_ssh() {
    assert_graphical();
    let fixture = RemoteFixture::new();
    signal_during_preparation(&fixture, &["work"], Signal::SIGTERM, "graphical-connecting");
}

/// A bounded headless run that fails exits 1 with `expected` on stderr and in the log.
fn bounded_failure(fixture: &RemoteFixture, args: &[&str], label: &str, expected: &[&str]) {
    let (mut command, stderr) = fixture.terminal(args, label);
    command.args(["--headless", "--duration-secs", "60"]);
    let status = command.status().unwrap();
    let stderr = fs::read_to_string(stderr).unwrap();
    assert_failed(fixture, status, &stderr, label, expected);
}

fn assert_failed(
    fixture: &RemoteFixture,
    status: ExitStatus,
    stderr: &str,
    label: &str,
    expected: &[&str],
) {
    assert_eq!(status.code(), Some(1), "{label}: {stderr}");
    for expected in expected {
        assert!(stderr.contains(expected), "{label}: {stderr}");
    }
    let log = fixture.native.log_text();
    assert!(
        log.lines()
            .any(|line| line.contains("yinz terminal failed:") && line.contains(expected[0])),
        "{label}: {log}"
    );
    assert_eq!(fixture.tunnels(), Vec::<PathBuf>::new(), "{label}");
}

#[test]
fn unnamed_remote_creates_once_then_attaches() {
    let fixture = RemoteFixture::new();
    let mut previous = None;
    for label in ["new", "attach"] {
        let path = fixture
            .native
            .fixture
            .path()
            .join(format!("{label}.frames"));
        let (mut command, _) =
            fixture.terminal(&["--headless", "--record", path.to_str().unwrap()], label);
        let mut child = attach(&mut command, &path);
        let mut recording = Recording::default();
        while_running(
            child.child(),
            "remote session repaint",
            yinz_test_support::default_timeout(),
            || {
                recording.read(&path);
                recording.state.as_ref().map(|state| state.size())
            },
        );
        let sessions = super::index::inventory(&fixture.native);
        assert_eq!(sessions.len(), 1);
        fixture.native.action(&sessions[0], &["detach"]);
        assert_success(child.wait_with_output().unwrap());
        fixture.assert_released("forward.pid");
        if let Some(expected) = previous {
            assert_eq!(sessions, expected);
        }
        previous = Some(sessions);
    }
}

#[test]
fn headless_failures_keep_their_messages() {
    let fixture = RemoteFixture::new();
    // With a SESSION the bootstrap fails; without one, discovery does. Both keep OpenSSH's text.
    for (args, step) in [(&["work"][..], "bootstrap"), (&[][..], "discovery")] {
        fixture.set(Stub::Auth);
        bounded_failure(
            &fixture,
            args,
            &format!("auth-{step}"),
            &[
                &format!("SSH {step} on loopback failed (exit status: 255)"),
                "Check key/agent authentication",
                "Permission denied (publickey).",
            ],
        );
        fixture.set(Stub::HostKey);
        bounded_failure(
            &fixture,
            args,
            &format!("hostkey-{step}"),
            &[
                &format!("SSH {step} on loopback failed (exit status: 255)"),
                "Host key verification failed.",
                "Verify loopback's host key by connecting once with `ssh loopback` in a terminal, then retry.",
            ],
        );
    }
    fixture.set(Stub::Compat);
    bounded_failure(
        &fixture,
        &["work"],
        "compat",
        &["loopback reported: Yinz compatibility mismatch: incompatible wire contracts"],
    );
    fixture.set(Stub::Loopback);
    bounded_failure(
        &fixture,
        &["absent"],
        "missing",
        &["loopback reported:", "absent"],
    );
    fixture.native.capture_without_tty("alpha", true, "alpha");
    fixture.native.capture_without_tty("beta", true, "beta");
    // Discovery that misses one server attaches to the other, the only one it found running.
    let capture = fixture.native.fixture.path().join("choose.frames");
    let deadline = wait_deadline();
    let (status, stderr) = with_every_server_responding(deadline, || {
        let (mut command, stderr) = fixture.terminal(
            &[
                "--headless",
                "--duration-secs",
                "60",
                "--record",
                capture.to_str().unwrap(),
            ],
            "choose",
        );
        let mut child = GuardedChild::spawn(&mut command);
        let attached = try_while_running(
            child.child(),
            "a choice of sessions",
            deadline.saturating_duration_since(Instant::now()),
            || capture.try_exists().unwrap().then_some(()),
        );
        let stderr = fs::read_to_string(stderr).unwrap();
        match attached {
            Ok(()) => {
                signal(child.child(), Signal::SIGTERM);
                wait_exit(child.child(), "the attached client to exit");
                fixture.assert_released("forward.pid");
                fs::remove_file(&capture).unwrap();
                Err("attached to the only session that responded".to_owned())
            },
            // The one it found then missed the deadline itself.
            Err(_) if stderr.contains("is unresponsive; refusing to replace it") => Err(stderr),
            Err(status) => Ok((status, stderr)),
        }
    });
    assert_failed(
        &fixture,
        status,
        &stderr,
        "choose",
        &["Choose a session on loopback with `yinz terminal --remote loopback SESSION`. Sessions on loopback: "],
    );
}

#[test]
fn remote_terminal_index_is_rejected_before_ssh() {
    let fixture = RemoteFixture::new();
    fixture.set(Stub::Auth);
    for args in [
        [
            "terminal",
            "--remote",
            "loopback",
            "--index",
            "0",
            "--headless",
        ],
        [
            "--remote",
            "loopback",
            "terminal",
            "--index",
            "0",
            "--headless",
        ],
    ] {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(fixture.stub.clone()).chain(std::env::split_paths(&path));
        let output = fixture
            .native
            .command_without_data_dir()
            .env("PATH", std::env::join_paths(paths).unwrap())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("--index selects local sessions and cannot be used with --remote"),
            "{stderr}"
        );
        for marker in ["bootstrap.pid", "forward.pid"] {
            assert!(
                !fixture.stub.join(marker).exists(),
                "invoked fixture ssh ({marker})"
            );
        }
    }
}

#[test]
fn local_overrides_are_refused_before_ssh() {
    let fixture = RemoteFixture::new();
    for (args, expected) in [
        (
            &["work", "--working-directory", "/tmp"][..],
            "does not support local session, layout, working-directory or data-directory overrides",
        ),
        (
            &["--create"][..],
            "yinz terminal --remote with --create requires a session name",
        ),
    ] {
        let (mut command, stderr) = fixture.terminal(args, "refused");
        let status = command.arg("--headless").status().unwrap();
        let stderr = fs::read_to_string(stderr).unwrap();
        assert_eq!(status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
    for global in [["--data-dir", "/tmp/data"], ["--layout", "compact"]] {
        let mut command = fixture.native.command_without_data_dir();
        command
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    fixture.stub.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .args(global)
            .args(["terminal", "--remote", "loopback", "work", "--headless"]);
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{global:?}: {stderr}");
        assert!(
            stderr.contains("data-directory overrides"),
            "{global:?}: {stderr}"
        );
    }
    assert_eq!(
        fixture.pid("bootstrap.pid"),
        None,
        "a refused run started ssh"
    );
}

/// Attach through the loopback forward, wait for the session's content, signal, and check that
/// the forward is released while the session keeps running.
fn post_attach_signal(fixture: &RemoteFixture, headless: bool, sig: Signal, label: &str) {
    fixture.set(Stub::Loopback);
    let recording = fixture
        .native
        .fixture
        .path()
        .join(format!("{label}.frames"));
    let mut args = vec!["work", "--record", recording.to_str().unwrap()];
    if headless {
        args.push("--headless");
    }
    let (mut command, _) = fixture.terminal(&args, label);
    let mut child = attach(&mut command, &recording);
    let mut seen = Recording::default();
    while_running(
        child.child(),
        &format!("{label} to show the session"),
        yinz_test_support::default_timeout(),
        || {
            seen.read(&recording);
            seen.grid_and_marker(CONTENT)
        },
    );
    assert!(fixture.pid("forward.pid").is_some());
    signal(child.child(), sig);
    let status = wait_exit(child.child(), &format!("{label} to exit"));
    let stderr = fs::read_to_string(stderr_beside(&recording)).unwrap();
    assert_eq!(status.code(), Some(128 + sig as i32), "{label}: {stderr}");
    assert!(
        !stderr.contains("Error:") && !stderr.contains("Lost the connection"),
        "{label}: {stderr}"
    );
    fixture.assert_released("forward.pid");
    assert!(
        fixture.sessions().contains("work"),
        "{label}: the session ended"
    );
}

#[test]
fn headless_post_attach_signal_releases_the_forward() {
    let fixture = RemoteFixture::new();
    fixture.native.capture_without_tty("work", true, "created");
    post_attach_signal(&fixture, true, Signal::SIGTERM, "headless-sigterm");
    post_attach_signal(&fixture, true, Signal::SIGHUP, "headless-sighup");
}

#[test]
#[ignore = "requires a graphical desktop"]
fn graphical_post_attach_signal_releases_the_forward() {
    assert_graphical();
    let fixture = RemoteFixture::new();
    fixture.native.capture_without_tty("work", true, "created");
    post_attach_signal(&fixture, false, Signal::SIGTERM, "graphical-sigterm");
    post_attach_signal(&fixture, false, Signal::SIGHUP, "graphical-sighup");
}

/// A desktop launch shows an authentication failure in its window and keeps running until
/// closed; a signal then ends it with nothing left behind.
#[test]
#[ignore = "requires a graphical desktop"]
fn graphical_auth_failure_stays_on_screen_until_signalled() {
    assert_graphical();
    let fixture = RemoteFixture::new();
    fixture.set(Stub::Auth);
    let (mut command, stderr) = fixture.terminal(&["work"], "graphical-auth");
    let mut child = command.spawn().unwrap();
    while_running(
        &mut child,
        "the startup error window to show the authentication failure",
        yinz_test_support::default_timeout(),
        || {
            fixture
                .native
                .log_text()
                .lines()
                .any(|line| {
                    line.contains("yinz terminal startup failed:")
                        && line.contains("Permission denied (publickey).")
                })
                .then_some(())
        },
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "the error window closed"
    );
    signal(&child, Signal::SIGTERM);
    let status = wait_exit(&mut child, "the error window to end on SIGTERM");
    let stderr = fs::read_to_string(stderr).unwrap();
    assert_eq!(status.code(), Some(143), "{stderr}");
    fixture.assert_released("bootstrap.pid");
}
