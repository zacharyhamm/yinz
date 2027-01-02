//! Real reporter processes and fake peers. No sleeps: sockets and gates synchronize the tests.

#![forbid(unsafe_code)]

use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
use interprocess::TryClone;
use std::{
    io::Write,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::IpcRecv, yinz_ipc::ipc::ServerToClientMsg,
    yinz_types::agent::report::AgentReportState,
};

#[path = "../unit/real_fixture.rs"]
mod real_fixture;

fn command(dir: &std::path::Path) -> Command {
    reporter(dir, &[])
}

/// `global` holds options that precede the subcommand.
fn reporter(dir: &std::path::Path, global: &[&std::ffi::OsStr]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_yinz"));
    cmd.args(global)
        .args([
            "--session",
            "report-test",
            "action",
            "agent-report",
            "--pane-id",
            "7",
        ])
        .env("YINZ_SOCKET_DIR", dir)
        .env("TMPDIR", dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("YINZ_HOOK_TRACE", "1")
        .env_remove("YINZ_PANE_REF")
        // A test run inside a yinz pane must not consult that session's update journal.
        .env_remove(yinz_runtime::envs::SESSION_DATA_DIR_ENV_KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Pay macOS's first-exec cost before a test arms its clock.
///
/// macOS validates a freshly built binary's code signature on its first exec and caches it per
/// file: measured here at 5.4s for the 138MB debug `yinz`, against 50ms for every later exec.
/// A test whose subject is a deadline must not be timing that. Same trap, and same remedy, as
/// `yinz_test_support::write_warm_script`.
fn warm_binary() {
    static WARM: std::sync::Once = std::sync::Once::new();
    WARM.call_once(|| {
        Command::new(env!("CARGO_BIN_EXE_yinz"))
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("failed to warm the yinz binary");
    });
}

fn listener(dir: &std::path::Path) -> interprocess::local_socket::Listener {
    let socket_dir = dir.join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir_all(&socket_dir).unwrap();
    ListenerOptions::new()
        .name(
            socket_dir
                .join("report-test")
                .to_fs_name::<GenericFilePath>()
                .unwrap(),
        )
        .create_sync()
        .unwrap()
}

/// How many reporters in a row may miss their deadline before the test fails.
const REPORTER_ATTEMPTS: usize = 5;

/// Run a reporter until one finishes within its deadline.
///
/// A local reporter exits one second after it starts, wherever it is. On a loaded machine that
/// can be before it connects, before it reads its acceptance or before it writes evidence, and
/// nothing sends its report again. Such a run says nothing about the behavior under test, so
/// `attempt` returns what was missing and runs again. A reporter that stopped earlier failed for
/// another reason, which fails the test at once.
fn within_deadline(mut attempt: impl FnMut(usize) -> Result<(), String>) {
    retry_late_reporters(|number| {
        let started = Instant::now();
        attempt(number).map_err(|missing| (missing, started.elapsed()))
    })
}

fn retry_late_reporters(mut attempt: impl FnMut(usize) -> Result<(), (String, Duration)>) {
    let mut missed = Vec::new();
    for number in 0..REPORTER_ATTEMPTS {
        let Err((missing, elapsed)) = attempt(number) else {
            return;
        };
        assert!(
            elapsed >= yinz_agent_runtime::report::REPORT_DEADLINE,
            "reporter stopped after {elapsed:?}, before its deadline: {missing}"
        );
        missed.push(missing);
    }
    panic!(
        "{REPORTER_ATTEMPTS} reporters missed their deadline:\n{}",
        missed.join("\n")
    );
}

/// The report `child` sends, or None when it exits without sending one. `child` needs a piped
/// stdout, whose end shows that it exited.
fn receive_report(
    listener: &interprocess::local_socket::Listener,
    child: &mut Child,
) -> Option<(
    IpcReceiverWithContext<ClientToServerMsg>,
    yinz_types::agent::report::AgentReport,
)> {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::fd::AsFd;

    let interprocess::local_socket::Listener::UdSocket(socket) = listener;
    let connection = PollFd::new(socket.as_fd(), PollFlags::POLLIN);
    let stdout = child.stdout.as_ref().expect("reporter stdout is piped");
    let exit = PollFd::new(stdout.as_fd(), PollFlags::POLLIN);
    if poll(&mut [connection.clone(), exit], 30_000u16).unwrap() == 0 {
        let _ = child.kill();
        child.wait().unwrap();
        panic!("reporter outlived its deadline without reaching the session");
    }
    // A reporter that connected and then exited left its connection in the backlog.
    if poll(&mut [connection], 0u16).unwrap() == 0 {
        return None;
    }
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
    receiver
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    match receiver.recv_client_msg() {
        IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) => Some((receiver, report)),
        // It exited between connecting and reporting.
        IpcRecv::Eof => None,
        _ => panic!("expected agent report"),
    }
}

/// Accept a report, or return false when its reporter has already given up.
///
/// A local reporter exits one second after it starts, whether or not the session answered.
/// Only an observer sends such a report again, so for any other report false means it is lost.
fn accept_report(receiver: &IpcReceiverWithContext<ClientToServerMsg>, report_id: String) -> bool {
    let result = receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::AgentReportAccepted { report_id });
    match result {
        Ok(()) => true,
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                )
            }) =>
        {
            false
        },
        Err(error) => panic!("accept report: {error:?}"),
    }
}

/// A session that takes reports as they arrive, whatever the test thread is waiting for.
///
/// Observers report while the test waits on the provider's output. Left in the listener's
/// backlog, such a report outlives its reporter's one-second deadline. Observers also send a
/// confirmation again until a reporter has read its acceptance, so someone must accept reports
/// until the observer exits.
struct ReportPeer {
    reports: std::sync::mpsc::Receiver<PeerReport>,
    /// Whether the last permission report's reporter gave up before it was accepted.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only the Linux native hook test reads it")
    )]
    permission_refused: yinz_test_support::Watched<bool>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    socket: std::path::PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct PeerReport {
    hook: yinz_types::agent::AgentHook,
    /// A native hook's report, which its hook waits on until the test accepts it.
    held: Option<(IpcReceiverWithContext<ClientToServerMsg>, String)>,
}

impl PeerReport {
    /// Nothing sends a native hook's report again, so its reporter must still be there.
    fn accept(self) {
        let (receiver, id) = self.held.expect("only native hooks await the test");
        assert!(
            accept_report(&receiver, id),
            "a native hook lost its report"
        );
    }
}

impl ReportPeer {
    fn new(dir: &std::path::Path) -> Self {
        Self::serve(listener(dir), dir)
    }

    /// Take over a listener whose earlier reports the test received itself.
    fn serve(listener: interprocess::local_socket::Listener, dir: &std::path::Path) -> Self {
        use std::sync::atomic::Ordering;
        let (tx, reports) = std::sync::mpsc::channel();
        let permission_refused = yinz_test_support::Watched::new(false);
        let refused = permission_refused.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        // Each connection has its own thread: a stalled reporter that has connected and not yet
        // reported must not hold up a native hook, whose report is never sent again.
        let thread = std::thread::spawn(move || {
            let accepted = std::sync::Mutex::new(None);
            std::thread::scope(|scope| loop {
                let socket = listener.accept().unwrap();
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                scope.spawn(|| {
                    let receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(socket);
                    if let Some(report) = Self::take(receiver, &refused, &accepted) {
                        // The test thread stops listening only when it is done or has failed.
                        let _ = tx.send(report);
                    }
                });
            });
        });
        Self {
            reports,
            permission_refused,
            stop,
            socket: dir
                .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
                .join("report-test"),
            thread: Some(thread),
        }
    }

    /// Read one connection's report and return it if the test should see it.
    fn take(
        mut receiver: IpcReceiverWithContext<ClientToServerMsg>,
        permission_refused: &yinz_test_support::Watched<bool>,
        accepted: &std::sync::Mutex<Option<yinz_types::agent::AgentHook>>,
    ) -> Option<PeerReport> {
        receiver
            .set_recv_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let report = match receiver.recv_client_msg() {
            IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) => report,
            // Its reporter gave up between connecting and reporting. An observer tries again;
            // a native hook does not, and the test misses its report.
            IpcRecv::Eof => return None,
            _ => panic!("expected hook report"),
        };
        let hook: yinz_types::agent::AgentHook =
            serde_json::from_str(&report.event.unwrap().raw).unwrap();
        match hook.hook_event_name() {
            yinz_types::agent::claude_permissions::EVENT => {
                *permission_refused.lock() = !accept_report(&receiver, report.report_id);
                None
            },
            "Stop" | "NotificationAccepted" => {
                // The observer sends a refused confirmation again. The test waits for the one
                // that was accepted, so one that never is fails it.
                if !accept_report(&receiver, report.report_id) {
                    return None;
                }
                // A reporter can also give up after the acceptance was written and before
                // reading it. The observer then repeats what the test already has.
                let mut accepted = accepted.lock().unwrap();
                if accepted.as_ref() == Some(&hook) {
                    return None;
                }
                *accepted = Some(hook.clone());
                Some(PeerReport { hook, held: None })
            },
            _ => Some(PeerReport {
                hook,
                held: Some((receiver, report.report_id)),
            }),
        }
    }

    fn receive(&self) -> PeerReport {
        self.reports
            .recv_timeout(Duration::from_secs(30))
            .expect("expected hook report")
    }
}

impl Drop for ReportPeer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Wake accept().
        let _ = std::os::unix::net::UnixStream::connect(&self.socket);
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.expect("report peer failed");
        }
    }
}

fn agent_command(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    command
        .args(["--session", "report-test", "agent"])
        .args(args)
        .env("YINZ_SOCKET_DIR", dir)
        .env("TMPDIR", dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_PANE_ID")
        .env_remove("YINZ_SESSION_NAME")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// The directories a reporter running with `dir` as its socket and temp root hands its
/// detached turn observer: the observer resolves no paths of its own.
fn observer_paths(dir: &std::path::Path) -> serde_json::Value {
    let inputs = yinz_runtime::PathInputs {
        socket_dir: Some(dir.to_path_buf()),
        temp_dir: dir.to_path_buf(),
        ..yinz_runtime::PathInputs::for_root(dir)
    };
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    serde_json::to_value(yinz_process::claude_turn::ObserverPaths::new(&paths)).unwrap()
}

fn write_event(child: &mut Child, json: &str) {
    child
        .stdin
        .take()
        .unwrap()
        .write_all(json.as_bytes())
        .unwrap();
}

/// Like [`write_event`], for a reporter whose missed deadline [`receive_report`] will notice.
fn write_event_within_deadline(child: &mut Child, json: &str) {
    let mut stdin = child.stdin.take().unwrap();
    if let Err(error) = stdin.write_all(json.as_bytes()) {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
    }
}

#[test]
fn daemon_hooks_use_the_registered_conversation_and_ignore_inherited_targets() {
    warm_binary();
    for (daemon_runtime, hook) in [
        (false, "UserPromptSubmit"),
        (true, "UserPromptSubmit"),
        (false, "StopFailure"),
        (true, "StopFailure"),
    ] {
        within_deadline(|_| daemon_hook_reaches_its_conversation(daemon_runtime, hook));
    }
}

fn daemon_hook_reaches_its_conversation(daemon_runtime: bool, hook: &str) -> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let launcher_sockets = dir.path().join("launcher");
    let listener = listener(&launcher_sockets);
    let _supervisor = pane_routing::Supervisor::new(&launcher_sockets, "report-test", 15);
    let registry = std::path::Path::new("/tmp")
        .join(format!("yinz-{}", nix::unistd::Uid::current()))
        .join("codex");
    std::fs::create_dir_all(&registry).unwrap();
    let registration = tempfile::tempdir_in(registry).unwrap();
    let lease = std::fs::File::create(registration.path().join("lease")).unwrap();
    lease.lock().unwrap();
    let thread = uuid::Uuid::new_v4().to_string();
    let binding = serde_json::json!({
            "thread_id": thread,
            "env": {
                "YINZ_PANE_REF":"abcdef012345",
                "YINZ_SOCKET_DIR": launcher_sockets
            }
    });
    std::fs::write(
        registration.path().join("binding.json"),
        binding.to_string(),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    command
        .args(["agent", "codex-report"])
        .env("YINZ_SOCKET_DIR", dir.path().join("daemon"))
        .env("TMPDIR", dir.path())
        .env_remove("XDG_RUNTIME_DIR")
        .env("YINZ_PANE_REF", "aaaaaaaaaaaa")
        .env("YINZ_SESSION_NAME", "old-session")
        .env("YINZ_PANE_ID", "20")
        .env("YINZ_REMOTE_PANE_TOKEN", "old-remote-pane")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if daemon_runtime {
        command.env("XDG_RUNTIME_DIR", dir.path().join("daemon-runtime"));
    }
    let mut child = command.spawn().unwrap();
    write_event_within_deadline(
        &mut child,
        &serde_json::json!({
            "hook_event_name":hook, "session_id": thread, "turn_id":"turn",
            "prompt":"PRIVATE PROMPT", "last_assistant_message":"HTTP 400: unsupported model"
        })
        .to_string(),
    );
    let Some((receiver, report)) = receive_report(&listener, &mut child) else {
        let output = child.wait_with_output().unwrap();
        return Err(format!(
            "no report: {output:?}\n{}",
            diagnostics(dir.path())
        ));
    };
    assert_eq!(
        report.pane_id,
        yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(15))
    );
    if hook == "StopFailure" {
        assert!(matches!(report.state, AgentReportState::Set(ref agent)
            if agent.state == yinz_types::agent::AgentState::Idle));
    }
    let event = report.event.unwrap();
    assert_eq!(event.session_id.as_deref(), Some(thread.as_str()));
    assert_eq!(event.kind, "codex");
    assert_eq!(event.hook, hook);
    let raw: yinz_types::agent::AgentHook = serde_json::from_str(&event.raw).unwrap();
    assert_eq!(raw.turn_id(), Some("turn"));
    assert_eq!(
        event.last_message.as_deref(),
        Some("HTTP 400: unsupported model")
    );
    let accepted = accept_report(&receiver, report.report_id);
    let output = child.wait_with_output().unwrap();
    if !accepted || !output.status.success() {
        return Err(format!(
            "accepted={accepted}: {output:?}\n{}",
            diagnostics(dir.path())
        ));
    }
    assert!(output.stdout.is_empty());
    assert!(!diagnostics(dir.path()).contains("PRIVATE PROMPT"));
    Ok(())
}

#[test]
fn bypassed_codex_launches_preserve_arguments_and_socket_config_is_not_pane_identity() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("codex");
    yinz_test_support::write_warm_script(&program, "printf '%s\\n' \"$@\"\nexit 23\n");
    let cases: &[(&[&str], bool)] = &[
        (&["prompt without a pane"], false),
        (&["-c", "model=example", "exec", "prompt with spaces"], true),
        (&["--profile=work", "a", "task"], true),
        (&["--add-dir", "a directory", "prompt"], true),
        (
            &[
                "-c",
                "sandbox_workspace_write.writable_roots=['/work']",
                "prompt",
            ],
            true,
        ),
        (
            &[
                "--config",
                " sandbox_workspace_write.writable_roots = []",
                "prompt",
            ],
            true,
        ),
        (
            &["-csandbox_workspace_write.writable_roots=['/work with spaces']"],
            true,
        ),
        (&["-c=sandbox_workspace_write.writable_roots=[]"], true),
        (
            &["--config=sandbox_workspace_write.writable_roots=[]"],
            true,
        ),
        (&["--remote=unix:///custom", "resume", "--last"], true),
        (&["--new-option", "value"], true),
    ];
    for (args, pane) in cases {
        let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
        command
            .args(["agent", "codex", "--command"])
            .arg(&program)
            .arg("--")
            .args(*args)
            .env("YINZ_SOCKET_DIR", dir.path())
            .env("TMPDIR", dir.path())
            .env("YINZ_SESSION_NAME", "session-without-a-pane")
            .env_remove("YINZ_PANE_REF")
            .env_remove("YINZ_PANE_ID")
            .env_remove("YINZ_REMOTE_PANE_TOKEN");
        if *pane {
            command.env("YINZ_PANE_ID", "15");
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(23),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout, format!("{}\n", args.join("\n")));
    }
}

fn check_standalone_hook(case: &str, output: std::process::Output) -> Result<(), String> {
    if !output.status.success() {
        return Err(format!("{case}: {output:?}"));
    }
    assert!(output.stdout.is_empty());
    Ok(())
}

#[test]
fn standalone_codex_hooks_reject_reference_less_panes() {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::net::UnixStream;
    use yinz_sys::child::{ChildSetup, Step};

    const CHILD_ENV: &str = "YINZ_TEST_CODEX_PANE";
    if let Some(root) = std::env::var_os(CHILD_ENV) {
        let root = std::path::Path::new(&root);
        let mut peer = UnixStream::connect(root.join("test.sock")).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut replies = BufReader::new(peer.try_clone().unwrap());
        // The pane's output goes with its session, so the test that owns it reports a failure here.
        let failures = peer.try_clone().unwrap();
        std::panic::set_hook(Box::new(move |panic| {
            let _ = writeln!(&failures, "failed {panic}");
        }));
        assert!(std::env::var_os("YINZ_PANE_REF").is_none());
        let pane = std::env::var("YINZ_PANE_ID").unwrap();
        for case in [
            "accepted",
            "missing-pane",
            "invalid-pane",
            "missing-session",
            "invalid-session",
            "mismatched-session",
            "invalid-reference",
            "empty-reference",
            "remote-token",
            "empty-remote-token",
            "detached-daemon",
        ] {
            within_deadline(|_| {
                let mut reporter = Command::new(root.join("bin/yinz"));
                reporter
                    .args(["agent", "codex-report"])
                    .env("YINZ_SOCKET_DIR", root.join("socket-alias"))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                match case {
                    "missing-pane" => {
                        reporter.env_remove("YINZ_PANE_ID");
                    },
                    "invalid-pane" => {
                        reporter.env("YINZ_PANE_ID", "invalid");
                    },
                    "missing-session" => {
                        reporter.env_remove("YINZ_SESSION_NAME");
                    },
                    "invalid-session" => {
                        reporter.env("YINZ_SESSION_NAME", "..");
                    },
                    "mismatched-session" => {
                        reporter.env("YINZ_SESSION_NAME", "other-session");
                    },
                    "invalid-reference" => {
                        reporter.env("YINZ_PANE_REF", "invalid");
                    },
                    "empty-reference" => {
                        reporter.env("YINZ_PANE_REF", "");
                    },
                    "remote-token" => {
                        reporter.env("YINZ_REMOTE_PANE_TOKEN", "stale-token");
                    },
                    "empty-remote-token" => {
                        reporter.env("YINZ_REMOTE_PANE_TOKEN", "");
                    },
                    "detached-daemon" => {
                        // Keep the live pane and its environment, but leave its Unix session.
                        reporter.child_setup([Step::NewSession]);
                    },
                    _ => {},
                }
                let mut child = reporter.spawn().unwrap();
                write_event_within_deadline(
                    &mut child,
                    &serde_json::json!({
                        "hook_event_name": "UserPromptSubmit", "session_id": case,
                        "cwd": "/work/repo", "prompt": "private prompt"
                    })
                    .to_string(),
                );
                check_standalone_hook(case, child.wait_with_output().unwrap())
            });
            writeln!(peer, "{pane} {case}").unwrap();
            let mut ack = String::new();
            assert!(replies.read_line(&mut ack).unwrap() > 0);
        }
        return;
    }

    // The real server owns the PTY. Re-exec this test inside it so the hook and the
    // detached process start with exactly the environment an ordinary pane inherits.
    struct Session(real_fixture::RealFixture);
    impl Session {
        fn command(&self) -> Command {
            let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
            for key in [
                "HOME",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "TMPDIR",
            ] {
                command.env(key, self.0.path());
            }
            self.0.inherit(&mut command);
            command.env("YINZ_SOCKET_DIR", self.0.socket_dir());
            for key in [
                "YINZ",
                "YINZ_PANE_ID",
                "YINZ_PANE_REF",
                "YINZ_SESSION_NAME",
                "YINZ_REMOTE_PANE_TOKEN",
            ] {
                command.env_remove(key);
            }
            command
                .arg("--config-dir")
                .arg(self.0.path())
                .env(CHILD_ENV, self.0.path())
                .env("SHELL", "/bin/sh")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            command
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            let _ = self
                .command()
                .args(["kill-session", "report-test"])
                .output();
        }
    }
    warm_binary();
    let session = Session(real_fixture::RealFixture::new("yar-"));
    let root = session.0.path();
    let sockets = session.0.socket_dir();
    std::os::unix::fs::symlink(sockets, root.join("socket-alias")).unwrap();
    // XDG_DATA_HOME, XDG_CONFIG_HOME and XDG_CACHE_HOME each append `yinz`.
    // Keep the executable alias out of that directory so plugin-host startup can
    // create its generation lock even when no builtin plugins are loaded.
    std::fs::create_dir(root.join("bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_yinz"), root.join("bin/yinz")).unwrap();
    let socket_dir = sockets.join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir_all(&socket_dir).unwrap();
    let _other_session =
        std::os::unix::net::UnixListener::bind(socket_dir.join("other-session")).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(root.join("test.sock")).unwrap();
    let (connected, connection) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = connected.send(listener.accept());
    });
    let config = root.join("config.kdl");
    std::fs::write(
        &config,
        "detachable_panes false\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    let layout = root.join("layout.kdl");
    std::fs::write(&layout, format!(
        "layout {{\n pane command={:?} {{\n args \"--exact\" \"standalone_codex_hooks_reject_reference_less_panes\"\n }}\n}}\n",
        std::env::current_exe().unwrap().to_str().unwrap()
    )).unwrap();
    let output = session
        .command()
        .arg("--config")
        .arg(&config)
        .arg("--layout")
        .arg(&layout)
        .args(["attach", "--create-background", "report-test"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (mut peer, _) = connection
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|error| {
            let panes = session
                .command()
                .args(["--session", "report-test", "action", "list-panes", "--json"])
                .output();
            let mut screens = String::new();
            if let Ok(panes) = &panes
                && let Ok(serde_json::Value::Array(panes)) = serde_json::from_slice(&panes.stdout)
            {
                for pane in panes.iter().filter(|pane| pane["is_plugin"] == false) {
                    let id = pane["id"].to_string();
                    let screen = session.command().args([
                        "--session", "report-test", "action", "dump-screen", "--full", "--pane-id", &id,
                    ]).output();
                    screens.push_str(&format!("\npane {id}: {screen:?}"));
                }
            }
            let log = root.join(format!("yinz-{}", nix::unistd::Uid::current()))
                .join("yinz-log/yinz.log");
            panic!(
                "child startup handshake failed: {error}; startup: {output:?}; panes: {panes:?}; screens: {screens}; log: {}",
                std::fs::read_to_string(log).unwrap_or_default()
            );
        })
        .unwrap();
    assert!(root.join("yinz/plugins").is_dir());
    peer.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut reports = BufReader::new(peer.try_clone().unwrap());
    let mut count = 0;
    loop {
        let mut line = String::new();
        if reports.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let (pane, case) = line.trim().split_once(' ').unwrap();
        if pane == "failed" {
            let mut rest = String::new();
            reports.read_to_string(&mut rest).unwrap();
            panic!("the pane failed after {count} cases: {case}\n{rest}");
        }
        let output = session
            .command()
            .args(["--session", "report-test", "action", "list-panes", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let panes: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let pane = panes
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| {
                entry["id"] == pane.parse::<u32>().unwrap() && entry["is_plugin"] == false
            })
            .unwrap();
        assert!(pane["agent"].is_null(), "{case}: {pane}");
        count += 1;
        writeln!(peer, "ok").unwrap();
    }
    assert_eq!(count, 11, "the pane must complete every ownership case");
}

fn diagnostics(dir: &std::path::Path) -> String {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.ok()?.path().join("yinz-log/yinz.log");
            std::fs::read_to_string(path).ok()
        })
        .collect()
}

#[test]
fn reporter_requires_its_exact_acceptance_and_bounds_stalled_peers() {
    warm_binary();
    for response in [
        "accepted",
        "mismatch",
        "generic",
        "rejected",
        "malformed",
        "eof",
        "stalled",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let listener = listener(dir.path());
        let started = Instant::now();
        let mut child = command(dir.path()).arg("--hook-json").spawn().unwrap();
        write_event(
            &mut child,
            r#"{"hook_event_name":"Stop","prompt":"PRIVATE PROMPT"}"#,
        );
        let peer = listener.accept().unwrap();
        let mut raw = if response == "malformed" {
            Some(peer.try_clone().unwrap())
        } else {
            None
        };
        let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(peer);
        let report = match receiver.recv_client_msg() {
            IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) => report,
            _ => panic!("expected a dedicated report"),
        };
        assert!(matches!(report.state, AgentReportState::Set(_)));
        let mut sender = receiver.get_sender::<ServerToClientMsg>().unwrap();
        match response {
            "accepted" => sender
                .send_server_msg(ServerToClientMsg::AgentReportAccepted {
                    report_id: report.report_id,
                })
                .unwrap(),
            "mismatch" => sender
                .send_server_msg(ServerToClientMsg::AgentReportAccepted {
                    report_id: "another-report".into(),
                })
                .unwrap(),
            "generic" => sender
                .send_server_msg(ServerToClientMsg::UnblockInputThread)
                .unwrap(),
            "rejected" => sender
                .send_server_msg(ServerToClientMsg::LogError {
                    lines: vec!["rejected".into()],
                })
                .unwrap(),
            "malformed" => {
                let raw = raw.as_mut().unwrap();
                raw.write_all(&1u32.to_le_bytes()).unwrap();
                raw.write_all(&[0xff]).unwrap();
            },
            "eof" => {
                drop(sender);
                drop(receiver);
            },
            "stalled" => {},
            _ => unreachable!(),
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.success(),
            response == "accepted",
            "{response}"
        );
        assert!(output.stdout.is_empty());
        assert!(
            started.elapsed() < Duration::from_millis(1600),
            "{response}: {:?}",
            started.elapsed()
        );
        let log = diagnostics(dir.path());
        assert!(log.contains("stage=acknowledgement"), "{response}: {log}");
        assert!(!log.contains("PRIVATE PROMPT"));
    }
}

#[test]
fn reporter_bounds_unclosed_stdin_even_when_diagnostics_cannot_be_written() {
    warm_binary();
    for broken_log in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = command(dir.path());
        cmd.arg("--hook-json");
        if broken_log {
            cmd.env("TMPDIR", "/dev/null");
        }
        let started = Instant::now();
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap(); // Kept open: read_to_string must be killed.
        let output = child.wait_with_output().unwrap();
        drop(stdin);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(started.elapsed() < Duration::from_millis(1600));
        if !broken_log {
            assert!(diagnostics(dir.path()).contains("stage=stdin_parse"));
        }
    }
}

#[test]
fn codex_router_bounds_unclosed_stdin_without_configuration_or_logging() {
    warm_binary();
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .args(["agent", "codex-report"])
        .env("TMPDIR", "/dev/null")
        .env("XDG_CONFIG_HOME", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let output = child.wait_with_output().unwrap();
    drop(stdin);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert!(started.elapsed() < Duration::from_millis(1600));
}

#[test]
fn oversized_reports_use_the_existing_bounded_payload() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let mut child = command(dir.path()).arg("--hook-json").spawn().unwrap();
    let json =
        serde_json::json!({"hook_event_name":"PostToolUse", "tool_response":"x".repeat(150_000)})
            .to_string();
    write_event(&mut child, &json);
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
    let report = match receiver.recv_client_msg() {
        IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) => report,
        _ => panic!("expected a report"),
    };
    assert!(report.event.unwrap().raw.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
    receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::AgentReportAccepted {
            report_id: report.report_id,
        })
        .unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn installed_scripts_keep_neutral_output_after_reporter_failure() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    yinz_runtime::builtin_generation::install(&data).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .arg("--data-dir")
        .arg(&data)
        .args(["hooks", "install"])
        .env("HOME", dir.path())
        .env("CODEX_HOME", dir.path().join(".codex"))
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .env("TMPDIR", dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let input = dir.path().join("hook-input");
    std::fs::write(&input, "not valid JSON").unwrap();
    for (agent, expected) in [(".claude", ""), (".codex", "{}\n")] {
        let started = Instant::now();
        let output = Command::new("sh")
            .arg(dir.path().join(agent).join("yinz/yinz-hook.sh"))
            .env("YINZ_SESSION_NAME", "missing")
            .env("YINZ_PANE_ID", "7")
            .env("YINZ_SOCKET_DIR", dir.path())
            .env("TMPDIR", dir.path())
            // The installed hook only invokes the reporter for a stable pane reference.
            .env("YINZ_PANE_REF", "abcdef012345")
            .env_remove("YINZ_CLAUDE_INLINE_HOOKS")
            .env_remove("YINZ_REMOTE_PANE_TOKEN")
            .stdin(std::fs::File::open(&input).unwrap())
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(started.elapsed() < Duration::from_millis(1600));
    }
}

#[test]
fn manual_reports_preserve_explicit_targets_and_do_not_read_stdin() {
    for clear in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let listener = listener(dir.path());
        let mut cmd = command(dir.path());
        if clear {
            cmd.arg("--clear");
        } else {
            cmd.args(["--state", "busy", "--kind", "codex"]);
        }
        cmd.env(
            "YINZ_PANE_REF",
            "invalid-reference-that-must-not-be-resolved",
        )
        .env("YINZ_SESSION_NAME", "stale-session")
        .env("YINZ_PANE_ID", "999");
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut receiver =
            IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
        let report = match receiver.recv_client_msg() {
            IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) => report,
            _ => panic!("expected a manual report"),
        };
        assert_eq!(
            report.pane_id,
            yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7))
        );
        assert!(report.event.is_none());
        assert_eq!(matches!(report.state, AgentReportState::Clear), clear);
        receiver
            .get_sender::<ServerToClientMsg>()
            .unwrap()
            .send_server_msg(ServerToClientMsg::AgentReportAccepted {
                report_id: report.report_id,
            })
            .unwrap();
        assert!(child.wait().unwrap().success());
        drop(stdin);
    }
}

#[test]
fn claude_observer_outlives_the_hook_and_reports_missing_evidence() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let peer = ReportPeer::new(dir.path());
    let mut child = command(dir.path()).arg("--hook-json").spawn().unwrap();
    write_event(
        &mut child,
        &serde_json::json!({
            "hook_event_name":"UserPromptSubmit", "session_id":"conversation", "prompt_id":"prompt",
            "prompt":"review", "transcript_path":dir.path().join("missing.jsonl")
        })
        .to_string(),
    );
    let submit = peer.receive();
    assert_eq!(submit.hook.hook_event_name(), "UserPromptSubmit");
    submit.accept();
    // EOF on both hook output pipes proves the observer did not retain them.
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hook = peer.receive().hook;
    assert_eq!(
        hook.claude()
            .and_then(|claude| claude.turn_complete.value()),
        Some(false)
    );
    assert_eq!(hook.prompt_id(), Some("prompt"));
    assert_eq!(hook.last_assistant_message(), None);
}

#[cfg(target_os = "linux")]
#[test]
fn claude_observer_delivers_confirmation_after_its_binary_is_replaced() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let peer = ReportPeer::new(dir.path());
    // Debug images can exceed /tmp's capacity. Keep the replaceable copy on
    // this worktree's build filesystem, with the short socket path still in /tmp.
    let images = tempfile::tempdir_in(
        std::path::Path::new(env!("CARGO_BIN_EXE_yinz"))
            .parent()
            .unwrap(),
    )
    .unwrap();
    let binary = images.path().join("yinz");
    std::fs::copy(env!("CARGO_BIN_EXE_yinz"), &binary).unwrap();
    let mut child = Command::new(&binary)
        .arg("--claude-turn-observer")
        .env("YINZ_SOCKET_DIR", dir.path())
        .env("TMPDIR", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("YINZ_PANE_REF")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // spawn() has exec'd the observer, and stdin gates its observation. Replace
    // its image before releasing it, exactly as an install during a turn does.
    let replacement = images.path().join("replacement");
    yinz_test_support::write_warm_script(&replacement, "exit 97");
    std::fs::rename(&replacement, &binary).unwrap();
    write_event(
        &mut child,
        &serde_json::json!({
            "kind":"claude",
            "hook":{"hook_event_name":"UserPromptSubmit", "session_id":"conversation", "prompt_id":"prompt"},
            "route":{"Local":{"session":"report-test","pane":"terminal_7"}},
            // Missing process evidence makes the observer immediately send an
            // unavailable confirmation; its delivery must still survive install.
            "process":null,
            "paths":observer_paths(dir.path())
        })
        .to_string(),
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let hook = peer.receive().hook;
    assert_eq!(
        hook.claude()
            .and_then(|claude| claude.turn_complete.value()),
        Some(false)
    );
    assert_eq!(hook.session_id(), "conversation");
    assert_eq!(hook.prompt_id(), Some("prompt"));
}

#[test]
fn claude_observer_accepts_an_observation_from_a_build_without_observer_paths() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let peer = ReportPeer::new(dir.path());
    // Outside Linux the observer runs the binary installed at the reporter's
    // path, which an upgrade can make newer than the reporter. An older
    // reporter sends no `paths`; the observer resolves them from the
    // environment it inherited, as that reporter's own observer did.
    let mut child = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .arg("--claude-turn-observer")
        .env("YINZ_SOCKET_DIR", dir.path())
        .env("TMPDIR", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("YINZ_PANE_REF")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_event(
        &mut child,
        &serde_json::json!({
            "kind":"claude",
            "hook":{"hook_event_name":"UserPromptSubmit", "session_id":"conversation", "prompt_id":"prompt"},
            "route":{"Local":{"session":"report-test","pane":"terminal_7"}},
            // Missing process evidence makes the observer immediately send an
            // unavailable confirmation.
            "process":null
        })
        .to_string(),
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let hook = peer.receive().hook;
    assert_eq!(
        hook.claude()
            .and_then(|claude| claude.turn_complete.value()),
        Some(false)
    );
    assert_eq!(hook.session_id(), "conversation");
    assert_eq!(hook.prompt_id(), Some("prompt"));
}

#[test]
fn commands_in_an_adopted_pane_reach_the_adopting_session() {
    use yinz_server::pty_host::protocol::{
        read_msg, write_msg, HostStatus, HostToServerMsg, ServerToHostMsg,
    };
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let sessions = listener(dir.path());
    let supervisors = dir
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("pty");
    std::fs::create_dir_all(&supervisors).unwrap();
    let supervisor =
        std::os::unix::net::UnixListener::bind(supervisors.join("abcdef012345.sock")).unwrap();
    let answered = std::thread::spawn(move || {
        let (mut stream, _) = supervisor.accept().unwrap();
        let query: ServerToHostMsg = read_msg(&mut stream).unwrap().unwrap();
        assert!(matches!(query, ServerToHostMsg::Query), "{query:?}");
        write_msg(
            &mut stream,
            &HostToServerMsg::Status(HostStatus {
                broker_pane: None,
                host_id: yinz_types::internal_ids::SupervisorId::new("abcdef012345"),
                session_name: Some("report-test".to_owned().into()),
                terminal_id: 2,
                command: "claude".to_owned(),
                cwd: None,
                child_pid: None,
                host_pid: yinz_types::internal_ids::ProcessId::new(1),
                started_at_unix: yinz_types::units::UnixSeconds::new(0),
                attached: true,
                supports_relabel: true,
                previous_sessions: Some(vec![]),
                child_exit_status: None,
                child_group_terminated: false,
                buffered_bytes: 0,
            }),
        )
        .unwrap();
    });
    // The pane was born as pane 23 of a session that no longer exists.
    let child = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .args(["agent", "list", "--json"])
        .env("YINZ_SOCKET_DIR", dir.path())
        .env("TMPDIR", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("YINZ_SESSION_NAME", "chatty-orange")
        .env("YINZ_PANE_ID", "23")
        .env("YINZ_PANE_REF", "abcdef012345")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    answered.join().unwrap();
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(sessions.accept().unwrap());
    match receiver.recv_client_msg() {
        IpcRecv::Msg(ClientToServerMsg::AgentControl(request), _) => assert!(
            matches!(
                request,
                yinz_types::agent::control::AgentRequest::List { .. }
            ),
            "{request:?}"
        ),
        _ => panic!("expected an agent request"),
    }
    receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::AgentControl(
            yinz_types::agent::control::AgentResponse::new(
                yinz_types::agent::control::AgentOutcome::Ok,
            ),
        ))
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"outcome\":\"ok\""));
}

#[test]
fn agent_validation_errors_answer_in_json_when_asked() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let run = |session: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_yinz"))
            .args(["--session", session])
            .args(args)
            .env("YINZ_SOCKET_DIR", dir.path())
            .env("TMPDIR", dir.path())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("YINZ_PANE_REF")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for (session, args, message) in [
        ("../bad", &["agent", "list", "--json"][..], "cannot contain"),
        (
            "json-errors",
            &["agent", "prompt", "terminal_7", " ", "--json"][..],
            "prompt must not be empty",
        ),
        (
            "json-errors",
            &["agent", "prompt", "7", "text", "--file", "-", "--json"][..],
            "not both",
        ),
    ] {
        let output = run(session, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let response: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                panic!(
                    "{args:?}: {error}: {}",
                    String::from_utf8_lossy(&output.stdout)
                )
            });
        assert_eq!(response["outcome"], "rejected", "{args:?}");
        assert!(
            response["message"].as_str().unwrap().contains(message),
            "{response}"
        );
    }
    // Without --json the error stays on stderr.
    let watch = run("../bad", &["agent", "watch", "--json"]);
    assert_eq!(watch.status.code(), Some(2), "{watch:?}");
    assert!(watch.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&watch.stderr).contains("cannot contain"),
        "{watch:?}"
    );
    let output = run("json-errors", &["agent", "prompt", "terminal_7", " "]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("prompt must not be empty"));
}

#[test]
fn delivered_agent_prompts_keep_their_submission_id_after_transport_disconnect() {
    use yinz_types::agent::control::AgentRequest;

    warm_binary();
    for chosen_id in [None, Some("orchestrator-review-7")] {
        let dir = tempfile::tempdir().unwrap();
        let listener = listener(dir.path());
        let mut args = vec![
            "prompt",
            "terminal_7",
            "Review local changes",
            "--conversation",
            "conversation-a",
            "--timeout",
            "5s",
            "--json",
        ];
        if let Some(id) = chosen_id {
            args.extend(["--submission", id]);
        }
        let child = agent_command(dir.path(), &args).spawn().unwrap();
        let mut receiver =
            IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
        receiver
            .set_recv_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let IpcRecv::Msg(
            ClientToServerMsg::AgentControl(AgentRequest::Prompt {
                preserve_draft: false,
                pane_id,
                expected_session_id,
                submission_id,
                prompt,
                wait,
                timeout_ms,
                accept_steered: false,
            }),
            _,
        ) = receiver.recv_client_msg()
        else {
            panic!("expected a delivered agent prompt");
        };
        assert_eq!(pane_id.to_string(), "terminal_7");
        assert_eq!(expected_session_id.as_deref(), Some("conversation-a"));
        assert_eq!(prompt, "Review local changes");
        assert!(!wait);
        assert_eq!(timeout_ms, 5000);
        let delivered_id = submission_id.expect("the CLI must assign an ID before sending");
        if let Some(chosen_id) = chosen_id {
            assert_eq!(delivered_id, chosen_id);
        } else {
            assert!(uuid::Uuid::parse_str(&delivered_id).is_ok());
        }
        // The server received the mutation, but its acceptance/result was lost.
        drop(receiver);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["outcome"], "failed");
        assert_eq!(response["submission_id"], delivered_id);
        assert!(
            response["message"]
                .as_str()
                .unwrap()
                .contains("disconnected"),
            "{response}"
        );
    }
}

#[test]
fn agent_submission_wait_forwards_its_receipt_and_preserves_failed_outcome() {
    use yinz_types::agent::control::{AgentOutcome, AgentRequest, AgentResponse};

    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let child = agent_command(
        dir.path(),
        &[
            "wait",
            "7",
            "--submission",
            "saved-submission-7",
            "--conversation",
            "conversation-a",
            "--timeout",
            "17s",
            "--json",
        ],
    )
    .spawn()
    .unwrap();
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
    receiver
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let IpcRecv::Msg(
        ClientToServerMsg::AgentControl(AgentRequest::WaitTurn {
            pane_id,
            expected_session_id,
            submission_id,
            timeout_ms,
        }),
        _,
    ) = receiver.recv_client_msg()
    else {
        panic!("expected an exact submission wait, not a state wait");
    };
    assert_eq!(pane_id.to_string(), "terminal_7");
    assert_eq!(expected_session_id.as_deref(), Some("conversation-a"));
    assert_eq!(submission_id, "saved-submission-7");
    assert_eq!(timeout_ms, 17_000);
    let mut response = AgentResponse::new(AgentOutcome::Failed);
    response.submission_id = Some(submission_id.clone());
    response.turn_id = Some("provider-turn-7".into());
    response.acknowledged = true;
    response.message = Some("provider rejected the selected model".into());
    receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::AgentControl(response))
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["outcome"], "failed");
    assert_eq!(response["submission_id"], submission_id);
    assert_eq!(response["turn_id"], "provider-turn-7");
    assert_eq!(response["acknowledged"], true);
    assert_eq!(response["message"], "provider rejected the selected model");
}

#[test]
fn agy_observer_reports_only_after_api_idle() {
    check_agy_observer(false);
}

#[test]
fn agy_observer_handles_opening_prompt_before_startup_idle() {
    check_agy_observer(true);
}

fn check_agy_observer(status_line: bool) {
    use std::io::{BufRead, BufReader};
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let (tx, rx) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        for _ in 0..5 {
            let mut receiver =
                IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
            let IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) =
                receiver.recv_client_msg()
            else {
                panic!("expected AGY report");
            };
            let hook: yinz_types::agent::AgentHook =
                serde_json::from_str(&report.event.unwrap().raw).unwrap();
            receiver
                .get_sender::<ServerToClientMsg>()
                .unwrap()
                .send_server_msg(ServerToClientMsg::AgentReportAccepted {
                    report_id: report.report_id,
                })
                .unwrap();
            tx.send((report.state, hook)).unwrap();
        }
    });
    let script = dir.path().join("agy.py");
    std::fs::write(
        &script,
        include_str!("../../yinz-test-support/fixtures/agy.py"),
    )
    .unwrap();
    let mut command = Command::new("bash");
    command
        .args([
            "-c",
            "exec -a agy bash -c 'python3 \"$@\"; exit $?' -- \"$@\"",
            "--",
        ])
        .arg(script);
    if status_line {
        command
            .arg("--settings")
            .arg(yinz_agent_runtime::launch::agy_status_settings().to_string());
    }
    let mut child = command
        .arg(dir.path().join("transcript.jsonl"))
        .arg(env!("CARGO_BIN_EXE_yinz"))
        .args([
            "--session",
            "report-test",
            "action",
            "agent-report",
            "--pane-id",
            "7",
            "--kind",
            "agy",
            "--hook-json",
        ])
        .env("YINZ_SOCKET_DIR", dir.path())
        .env("TMPDIR", dir.path())
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .env_remove("ANTIGRAVITY_LS_ADDRESS")
        .env_remove("ANTIGRAVITY_CSRF_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    for (gate, count) in [("first-stop", 2), ("continued-stop", 2)] {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), gate);
        for _ in 0..count {
            let (state, hook) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(hook.agy().and_then(|agy| agy.turn_complete.value()), None);
            if hook.hook_event_name() == "UserPromptSubmit" {
                assert_eq!(hook.prompt_id(), Some("fixture-conversation:1"));
                assert!(
                    matches!(state, AgentReportState::Set(agent) if agent.state == yinz_types::agent::AgentState::Busy)
                );
            }
        }
        // A finished model response and a continued Stop must not produce confirmation.
        assert!(rx.recv_timeout(Duration::from_millis(250)).is_err());
        writeln!(child.stdin.as_mut().unwrap(), "continue").unwrap();
    }
    let (_, confirmed) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        confirmed.agy().and_then(|agy| agy.turn_complete.value()),
        Some(true)
    );
    assert_eq!(confirmed.session_id(), "fixture-conversation");
    assert_eq!(confirmed.prompt_id(), Some("fixture-conversation:1"));
    assert_eq!(confirmed.turn_id(), Some("1"));
    assert_eq!(confirmed.last_assistant_message(), Some("SECOND"));
    writeln!(child.stdin.as_mut().unwrap(), "exit").unwrap();
    assert!(child.wait().unwrap().success());
    peer.join().unwrap();
}

#[path = "../unit/report_peer.rs"]
mod report_peer;

#[path = "../unit/pane_routing.rs"]
mod pane_routing;

#[path = "../unit/claude_tool_report.rs"]
mod claude_tool_report;

#[path = "../unit/hooks_status.rs"]
mod hooks_status;

#[path = "../unit/hooks_provider.rs"]
mod hooks_provider;

#[path = "../unit/muse_launch.rs"]
mod muse_launch;

#[test]
fn claude_observer_preserves_native_acquisition_until_acknowledged() {
    struct Provider(Option<Child>);
    impl Drop for Provider {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let peer = ReportPeer::new(dir.path());
    let provider = dir.path().join("claude");
    // The provider stays alive through both synchronous reporting and the notice observer.
    yinz_test_support::write_warm_script(&provider,
        "\"$@\" < \"$YINZ_TEST_LAUNCH\"\n\"$YINZ_TEST_BINARY\" --claude-turn-observer < \"$YINZ_TEST_OBSERVATION\"");
    let launch = dir.path().join("launch.json");
    std::fs::write(&launch,serde_json::json!({"hook_event_name":"PostToolUse","session_id":"conversation","prompt_id":"launch",
        "tool_name":"Bash","tool_use_id":"tool","tool_response":{"backgroundTaskId":"short-task"}}).to_string()).unwrap();
    let observation = dir.path().join("observation.json");
    let transcript = dir.path().join("root.jsonl");
    let base = command(dir.path());
    let mut cmd = Command::new(&provider);
    cmd.arg(base.get_program())
        .args(base.get_args())
        .arg("--hook-json");
    for (key, value) in base.get_envs() {
        if let Some(value) = value {
            cmd.env(key, value);
        } else {
            cmd.env_remove(key);
        }
    }
    let child = cmd
        .env("YINZ_TEST_BINARY", env!("CARGO_BIN_EXE_yinz"))
        .env("YINZ_TEST_LAUNCH", &launch)
        .env("YINZ_TEST_OBSERVATION", &observation)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut provider = Provider(Some(child));
    let acquisition = peer.receive();
    let facts = acquisition
        .hook
        .claude()
        .and_then(|claude| claude.notification_evidence())
        .unwrap();
    assert_eq!(facts.launches[0].task, "short-task");
    let source = facts.source.clone().unwrap();
    assert!(!facts.unavailable);
    assert!(
        provider.0.as_mut().unwrap().try_wait().unwrap().is_none(),
        "synchronous hook awaits acquisition acknowledgement"
    );
    let rows = [
        serde_json::json!({"type":"user","isSidechain":false,"sessionId":"conversation","promptId":"notice","uuid":"row",
        "origin":{"kind":"task-notification","producer":"session-task","runId":"run"},
        "message":{"content":"<task-notification><task-id>short-task</task-id><tool-use-id>tool</tool-use-id></task-notification>"}}),
        serde_json::json!({"type":"assistant","parentUuid":"row","uuid":"answer","message":{"content":[{"type":"text","text":"FINAL"}]}}),
        serde_json::json!({"type":"system","subtype":"turn_duration","parentUuid":"answer"}),
    ];
    std::fs::write(
        &transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    std::fs::write(&observation,serde_json::json!({"kind":"claude","hook":{"hook_event_name":"UserPromptSubmit","session_id":"conversation",
        "prompt_id":"notice","transcript_path":transcript,"_yinz_claude_notifications":{"source":source}},
        "route":{"Local":{"session":"report-test","pane":"terminal_7"}},"process":[source.pid,source.started],
        "paths":observer_paths(dir.path())}).to_string()).unwrap();
    acquisition.accept();
    for expected in ["NotificationAccepted", "Stop"] {
        let hook = peer.receive().hook;
        assert_eq!(hook.hook_event_name(), expected);
        let evidence = hook
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .unwrap();
        assert_eq!(evidence.source.as_ref(), Some(&source));
        assert_eq!(evidence.notice.as_ref().unwrap().run, "run");
        if expected == "Stop" {
            assert_eq!(
                hook.claude()
                    .and_then(|claude| claude.turn_complete.value()),
                Some(true)
            );
            assert_eq!(hook.last_assistant_message(), Some("FINAL"));
        }
    }
    let output = provider.0.take().unwrap().wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn claude_observer_native_hooks_start_both_confirmation_paths_and_notice_dispositions() {
    use std::io::{BufRead, BufReader};
    use yinz_types::agent::claude_notifications::Source;
    // Native reporters intentionally detach observers. Adopt their orphaned children
    // so the test can reap every observer on success and on assertion failure.
    struct Provider(Child);
    impl Drop for Provider {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            loop {
                match nix::sys::wait::waitpid(None, None) {
                    Ok(_) | Err(nix::errno::Errno::EINTR) => {},
                    Err(nix::errno::Errno::ECHILD) => break,
                    error => panic!("reap detached fixture observers: {error:?}"),
                }
            }
            nix::sys::prctl::set_child_subreaper(false).unwrap();
        }
    }
    warm_binary();
    for registry_only in [false, true] {
        nix::sys::prctl::set_child_subreaper(true).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let peer = ReportPeer::new(dir.path());
        let provider_path = dir.path().join("claude");
        yinz_test_support::write_warm_script(
            &provider_path,
            r#"
"$@" < "$YINZ_TEST_DIR/submit.json"
printf 'submitted\n'
read -r gate
"$@" < "$YINZ_TEST_DIR/launch.json"
touch "$YINZ_TEST_DIR/acquired"
printf 'acquired\n'
read -r gate
"$@" < "$YINZ_TEST_DIR/notice.json"
printf 'noticed\n'
read -r gate
"#,
        );
        let transcript = dir.path().join("root.jsonl");
        let launch_row = serde_json::json!({"type":"user","sessionId":"conversation","promptId":"launch","uuid":"launch-row"});
        std::fs::write(&transcript, format!("{launch_row}\n")).unwrap();
        for (file, hook) in [
            (
                "submit.json",
                serde_json::json!({"hook_event_name":"UserPromptSubmit","session_id":"conversation","prompt_id":"launch","prompt":"start","transcript_path":transcript}),
            ),
            (
                "launch.json",
                serde_json::json!({"hook_event_name":"PostToolUse","session_id":"conversation","prompt_id":"launch","tool_name":"Bash","tool_use_id":"tool","tool_response":{"backgroundTaskId":"short-task"}}),
            ),
            (
                "notice.json",
                serde_json::json!({"hook_event_name":"UserPromptSubmit","session_id":"conversation","prompt_id":"notice","prompt":"<task-notification><task-id>short-task</task-id></task-notification>","transcript_path":transcript}),
            ),
        ] {
            std::fs::write(dir.path().join(file), hook.to_string()).unwrap();
        }
        let base = command(dir.path());
        let mut cmd = Command::new(&provider_path);
        cmd.arg(base.get_program())
            .args(base.get_args())
            .arg("--hook-json");
        for (key, value) in base.get_envs() {
            if let Some(value) = value {
                cmd.env(key, value);
            } else {
                cmd.env_remove(key);
            }
        }
        let mut provider = Provider(
            cmd.env("YINZ_TEST_DIR", dir.path())
                .env("CLAUDE_CONFIG_DIR", dir.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut output = BufReader::new(provider.0.stdout.take().unwrap());
        let read_gate = |output: &mut BufReader<std::process::ChildStdout>, expected: &str| {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), expected);
        };
        let submit = peer.receive();
        assert_eq!(submit.hook.hook_event_name(), "UserPromptSubmit");
        let source: Source = submit
            .hook
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .unwrap()
            .source
            .clone()
            .unwrap();
        submit.accept();
        read_gate(&mut output, "submitted");
        writeln!(provider.0.stdin.as_mut().unwrap(), "launch").unwrap();
        let launch = peer.receive();
        let facts = launch
            .hook
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .unwrap();
        assert_eq!(facts.source.as_ref(), Some(&source));
        assert_eq!(facts.launches[0].task, "short-task");
        assert!(
            !dir.path().join("acquired").exists(),
            "native hook has not returned before acquisition acknowledgement"
        );
        launch.accept();
        read_gate(&mut output, "acquired");
        // Work is already idle before the first confirmation sample. Exercise each
        // real follow -> confirm caller after synchronous native acquisition.
        let answer = serde_json::json!({"type":"assistant","uuid":"launch-answer","parentUuid":"launch-row","message":{"content":[{"type":"text","text":"LAUNCH"}]}});
        let mut rows = format!("{launch_row}\n{answer}\n");
        if !registry_only {
            rows += &format!(
                "{}\n",
                serde_json::json!({"type":"system","subtype":"turn_duration","parentUuid":"launch-answer"})
            );
        }
        let status = dir
            .path()
            .join("sessions")
            .join(format!("{}.json", source.pid));
        std::fs::create_dir_all(status.parent().unwrap()).unwrap();
        let registry = |state: &str| {
            serde_json::json!({"pid":source.pid,"sessionId":"conversation","kind":"interactive","status":state,
            "statusUpdatedAt":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() + 1})
        };
        std::fs::write(&status, registry("busy").to_string()).unwrap();
        std::fs::write(&transcript, &rows).unwrap();
        std::fs::write(&status, registry("idle").to_string()).unwrap();
        let stop = peer.receive().hook;
        assert_eq!(stop.hook_event_name(), "Stop");
        assert_eq!(stop.prompt_id(), Some("launch"));
        assert_eq!(
            stop.claude()
                .and_then(|claude| claude.turn_complete.value()),
            Some(true)
        );
        assert_eq!(
            stop.claude().and_then(|claude| claude.background.value()),
            Some(false)
        );
        assert_eq!(stop.last_assistant_message(), Some("LAUNCH"));
        std::fs::write(&status, registry("busy").to_string()).unwrap();
        rows += &format!(
            "{}\n",
            serde_json::json!({"type":"user","isSidechain":false,"sessionId":"conversation","promptId":"notice","uuid":"notice-row",
            "origin":{"kind":"task-notification","producer":"session-task","runId":"run"},
            "message":{"content":"<task-notification><task-id>short-task</task-id><tool-use-id>tool</tool-use-id></task-notification>"}})
        );
        if !registry_only {
            rows += &format!(
                "{}\n{}\n",
                serde_json::json!({"type":"assistant","parentUuid":"notice-row","uuid":"notice-answer","message":{"content":[{"type":"text","text":"FINAL"}]}}),
                serde_json::json!({"type":"system","subtype":"turn_duration","parentUuid":"notice-answer"})
            );
        }
        std::fs::write(&transcript, &rows).unwrap();
        // This native submit, rather than a manually invoked observer, starts the
        // ordinary notification observer and its root ancestry/answer processing.
        writeln!(provider.0.stdin.as_mut().unwrap(), "notice").unwrap();
        let submit = peer.receive();
        assert_eq!(submit.hook.hook_event_name(), "UserPromptSubmit");
        assert_eq!(submit.hook.prompt_id(), Some("notice"));
        submit.accept();
        read_gate(&mut output, "noticed");
        let accept = peer.receive().hook;
        assert_eq!(accept.hook_event_name(), "NotificationAccepted");
        assert_eq!(
            accept
                .claude()
                .and_then(|claude| claude.notification_evidence())
                .unwrap()
                .source
                .as_ref(),
            Some(&source)
        );
        std::fs::write(&status, registry("idle").to_string()).unwrap();
        let stop = peer.receive().hook;
        assert_eq!(stop.hook_event_name(), "Stop");
        assert_eq!(
            stop.claude()
                .and_then(|claude| claude.turn_complete.value()),
            Some(!registry_only)
        );
        assert_eq!(
            stop.last_assistant_message(),
            (!registry_only).then_some("FINAL")
        );
        let facts = stop
            .claude()
            .and_then(|claude| claude.notification_evidence())
            .unwrap();
        assert_eq!(
            facts.notice,
            accept
                .claude()
                .and_then(|claude| claude.notification_evidence())
                .unwrap()
                .notice
        );
        assert_eq!(facts.unavailable, registry_only);
        peer.permission_refused.wait_until(
            "a refused permission report to be sent again",
            Duration::from_secs(10),
            |refused| (!*refused).then_some(()),
        );
        writeln!(provider.0.stdin.as_mut().unwrap(), "exit").unwrap();
        assert!(provider.0.wait().unwrap().success());
        // Drop kills the provider on error and reaps the detached descendants in
        // both cases; no observer/recovery job is left running by this test.
    }
}

#[cfg(target_os = "linux")]
#[path = "../unit/claude_permission_observer.rs"]
mod claude_permission_observer;

#[test]
fn issue85_claude_observer_retries_completion_after_report_ack_loss() {
    issue85_observer_ack_loss(false);
}

#[test]
fn issue85_claude_observer_retries_positive_interruption_after_report_ack_loss() {
    issue85_observer_ack_loss(true);
}

fn issue85_observer_ack_loss(interrupted: bool) {
    struct Observer(Child);
    impl Drop for Observer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let transcript = dir.path().join("root.jsonl");
    std::fs::write(&transcript, [
        serde_json::json!({"type":"user","promptId":"prompt","uuid":"accepted"}),
        serde_json::json!({"type":"assistant","parentUuid":"accepted","uuid":"answer","message":{"content":[{"type":"text","text":"DONE"}]}}),
        if interrupted {
            serde_json::json!({"type":"user","parentUuid":"answer","uuid":"interruption",
                "interruptedMessageId":"answer","message":{"content":"[Request interrupted by user]"}})
        } else {
            serde_json::json!({"type":"system","subtype":"turn_duration","parentUuid":"answer"})
        },
    ].iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    let started = yinz_process::process_start::start_token(system.process(pid).unwrap()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .arg("--claude-turn-observer")
        .env("YINZ_SOCKET_DIR", dir.path())
        .env("TMPDIR", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("YINZ_PANE_REF")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut observer = Observer(child);
    write_event(
        &mut observer.0,
        &serde_json::json!({
            "kind":"claude",
            "hook":{"hook_event_name":"UserPromptSubmit","session_id":"conversation",
                "prompt_id":"prompt","transcript_path":transcript},
            "process":[std::process::id(),started],
            "route":{"Local":{"session":"report-test","pane":"terminal_7"}},
            "paths":observer_paths(dir.path())
        })
        .to_string(),
    );
    // The first report is delivered, but its acknowledgement is lost with this socket.
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
    receiver
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) = receiver.recv_client_msg() else {
        panic!("expected correlated completion");
    };
    drop(receiver);
    let unacknowledged: yinz_types::agent::AgentHook =
        serde_json::from_str(&report.event.unwrap().raw).unwrap();
    let peer = ReportPeer::serve(listener, dir.path());
    let confirmed = peer.receive().hook;
    assert_eq!(unacknowledged, confirmed);
    assert_eq!(
        confirmed
            .claude()
            .and_then(|claude| claude.answered.value()),
        Some(!interrupted)
    );
    assert_eq!(
        confirmed
            .claude()
            .and_then(|claude| claude.interrupted.value()),
        Some(interrupted)
    );
    assert_eq!(
        confirmed
            .claude()
            .and_then(|claude| claude.turn_complete.value()),
        Some(!interrupted)
    );
    assert_eq!(confirmed.session_id(), "conversation");
    assert_eq!(confirmed.prompt_id(), Some("prompt"));
    assert_eq!(confirmed.last_assistant_message(), Some("DONE"));
    assert!(observer.0.wait().unwrap().success());
}

/// A reporter in an update's data directory: the coordinator's journal says whether the
/// session name is moving between servers. An installed hook has no `--data-dir` and learns
/// the directory from its pane's server instead.
fn update_command(dir: &std::path::Path, from_pane: bool) -> Command {
    let data_dir = dir.join("data");
    let mut command = if from_pane {
        let mut command = reporter(dir, &[]);
        command.env(yinz_runtime::envs::SESSION_DATA_DIR_ENV_KEY, &data_dir);
        command
    } else {
        reporter(dir, &["--data-dir".as_ref(), data_dir.as_os_str()])
    };
    command.arg("--hook-json");
    command
}

/// Record an active update that the session started under the name `started_as`, and return its
/// journal path.
fn active_update(dir: &std::path::Path, started_as: &str) -> std::path::PathBuf {
    let socket_dir = dir.join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir_all(&socket_dir).unwrap();
    let data_dir = dir.join("data");
    let record =
        yinz_runtime::session_update::record(&data_dir, &socket_dir.join(started_as)).unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(record.parent().unwrap().join(&operation)).unwrap();
    std::fs::write(&record, serde_json::to_vec(&operation).unwrap()).unwrap();
    record
        .parent()
        .unwrap()
        .join(operation)
        .join("journal.json")
}

#[test]
fn reporter_resends_a_report_that_a_sealed_source_refused() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let mut child = command(dir.path()).arg("--hook-json").spawn().unwrap();
    write_event(&mut child, r#"{"hook_event_name":"Stop"}"#);
    let mut ids = Vec::new();
    for accept in [false, true] {
        let mut receiver =
            IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
        let IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) = receiver.recv_client_msg()
        else {
            panic!("expected a dedicated report");
        };
        ids.push(report.report_id.clone());
        let mut sender = receiver.get_sender::<ServerToClientMsg>().unwrap();
        let report_id = report.report_id;
        sender
            .send_server_msg(if accept {
                ServerToClientMsg::AgentReportAccepted { report_id }
            } else {
                ServerToClientMsg::AgentReportRetry { report_id }
            })
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(ids[0], ids[1], "the same report is sent again");
    let log = diagnostics(dir.path());
    assert!(
        log.contains("stage=acknowledgement") && log.contains("outcome=retry"),
        "{log}"
    );
}

#[test]
fn reporter_waits_for_the_session_name_only_while_an_update_moves_it() {
    warm_binary();
    for from_pane in [false, true] {
        update_moves_the_session_name(from_pane, "report-test");
    }
}

#[test]
fn reporter_waits_for_a_session_that_was_renamed_while_its_update_was_staged() {
    warm_binary();
    for from_pane in [false, true] {
        update_moves_the_session_name(from_pane, "started");
    }
}

fn update_moves_the_session_name(from_pane: bool, started_as: &str) {
    // No update: a missing session fails at once, without retrying.
    let dir = tempfile::tempdir().unwrap();
    let mut child = update_command(dir.path(), from_pane).spawn().unwrap();
    write_event(&mut child, r#"{"hook_event_name":"Stop"}"#);
    assert!(!child.wait_with_output().unwrap().status.success());
    assert!(!diagnostics(dir.path()).contains("outcome=retry"));

    // The coordinator is moving the name. The journal is a FIFO, so opening it for writing
    // waits until the reporter has failed to connect and checks the update; the endpoint
    // then exists before the reporter can retry.
    let dir = tempfile::tempdir().unwrap();
    let journal = active_update(dir.path(), started_as);
    assert!(Command::new("mkfifo")
        .arg(&journal)
        .status()
        .unwrap()
        .success());
    let mut child = update_command(dir.path(), from_pane).spawn().unwrap();
    write_event(&mut child, r#"{"hook_event_name":"Stop"}"#);
    // A blocking open would hang if the reporter never looks at this journal. A non-blocking
    // one fails with ENXIO until the reporter opens it for reading. Poll, because the only
    // other signal is the reporter exiting, and nothing can wait on both.
    let mut writer = loop {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&journal)
        {
            Ok(writer) => break writer,
            Err(error) if error.raw_os_error() == Some(nix::libc::ENXIO) => {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "from_pane={from_pane}: the reporter failed without consulting the update journal"
                );
                std::thread::sleep(Duration::from_millis(5));
            },
            Err(error) => panic!("open the update journal: {error}"),
        }
    };
    let listener = listener(dir.path());
    let source_socket = dir
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join(started_as);
    writer
        .write_all(
            &serde_json::to_vec(&serde_json::json!({
                "phase": "Transfer",
                "source_socket": source_socket,
                "source": {"session": "report-test"},
            }))
            .unwrap(),
        )
        .unwrap();
    drop(writer);
    let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap());
    let IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) = receiver.recv_client_msg() else {
        panic!("expected a dedicated report");
    };
    receiver
        .get_sender::<ServerToClientMsg>()
        .unwrap()
        .send_server_msg(ServerToClientMsg::AgentReportAccepted {
            report_id: report.report_id,
        })
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let log = diagnostics(dir.path());
    assert!(
        log.contains("stage=connect") && log.contains("outcome=retry"),
        "from_pane={from_pane}: {log}"
    );
}
