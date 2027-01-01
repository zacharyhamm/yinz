//! Shared by the in-process broker tests and the real-binary integration tests.
use super::client;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Fixture {
    guard: Child,
    replies: BufReader<ChildStdout>,
    root: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let worker = format!("{}::guard", module_path!().split_once("::").unwrap().1);
        let mut guard = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &worker, "--ignored", "--nocapture"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut fixture = Self {
            replies: BufReader::new(guard.stdout.take().unwrap()),
            guard,
            root: PathBuf::new(),
        };
        fixture.root = fixture.request("root").into();
        fixture
    }

    pub(super) fn path(&self) -> &Path {
        &self.root
    }

    pub(super) fn request(&mut self, command: &str) -> String {
        writeln!(self.guard.stdin.as_mut().unwrap(), "{command}").unwrap();
        for line in (&mut self.replies).lines() {
            if let Some(value) = line.unwrap().strip_prefix("fixture ") {
                return value.to_owned();
            }
        }
        panic!("broker fixture guard exited during {command}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.guard.stdin.take());
        let status = self.guard.wait().unwrap();
        assert!(
            status.success() || std::thread::panicking(),
            "broker cleanup failed in {:?}: {status}",
            self.root
        );
    }
}

#[test]
#[ignore = "owns the broker fixture until the test's stdin lifeline closes"]
fn guard() {
    let root = tempfile::Builder::new()
        .prefix("rb")
        .tempdir_in("/tmp")
        .unwrap();
    let home = root.path();
    let mut broker: Option<Child> = None;
    // EOF also follows SIGKILL. Only this process owns the broker and removes the sockets.
    for line in std::io::stdin().lines().map_while(Result::ok) {
        match line.as_str() {
            "root" => {},
            "stop" => stop(broker.take().unwrap()),
            timeout => {
                assert!(broker.is_none());
                let (timeout, tmpdir) = timeout
                    .split_once(' ')
                    .map_or((timeout, home), |(secs, dir)| (secs, Path::new(dir)));
                broker = Some(
                    Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
                        .args(["--pty-broker", "serve"])
                        .env_clear()
                        .env("PATH", std::env::var_os("PATH").unwrap())
                        .env("SHELL", "/bin/sh")
                        .env("HOME", home)
                        .env("TMPDIR", tmpdir)
                        .env("YINZ_SOCKET_DIR", home)
                        .env(super::ORPHAN_TIMEOUT_ENV, timeout)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .spawn()
                        .unwrap(),
                );
            },
        }
        if writeln!(std::io::stdout(), "\nfixture {}", home.display()).is_err() {
            break;
        }
    }
    if let Some(child) = broker {
        stop(child);
    }
    let dir = home
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("pty");
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    for entry in std::fs::read_dir(dir).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "sock") {
            if let Err(error) = client::terminate_via_socket(&path) {
                assert!(client::socket_is_dead(&path), "{error:#}");
            } else {
                // Terminate replies before reaping the child and unlinking the socket.
                while path.exists() {
                    assert!(
                        Instant::now() < deadline,
                        "supervisor still running at {path:?}"
                    );
                    std::thread::park_timeout(Duration::from_millis(10));
                }
            }
        }
    }
}

fn stop(mut broker: Child) {
    let _ = broker.kill();
    broker.wait().unwrap();
}

/// Re-execute the calling test in its own group, then kill it once its pane is ready.
pub(super) fn assert_cleanup<T>(launch: impl FnOnce() -> (T, PathBuf)) {
    use nix::sys::signal::{kill, killpg, Signal};
    use nix::unistd::Pid;
    const PROBE: &str = "YINZ_BROKER_CANCELLATION_PROBE";
    if std::env::var_os(PROBE).is_some() {
        let (_fixture, socket) = launch();
        let status = client::query(&socket).unwrap();
        println!("\npane {} {}", status.host_pid, status.child_pid.unwrap());
        // The probe itself must also exit if the outer test dies.
        std::io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }

    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(PROBE, "1")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let report = BufReader::new(owner.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find(|line| line.starts_with("pane "))
        .unwrap();
    let pids: Vec<_> = report
        .split_whitespace()
        .skip(1)
        .map(|id| Pid::from_raw(id.parse().unwrap()))
        .collect();
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|pid| kill(*pid, None).is_ok()));
    killpg(
        Pid::from_raw(owner.id().try_into().unwrap()),
        Signal::SIGKILL,
    )
    .unwrap();
    owner.wait().unwrap();
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    for pid in pids {
        while kill(pid, None) != Err(nix::errno::Errno::ESRCH) {
            assert!(
                Instant::now() < deadline,
                "process {pid} outlived the fixture"
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }
}
