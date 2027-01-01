//! Executable routing checks with supervisor and session peers.
use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv, ServerToClientMsg};
use yinz_process::pty_host::protocol::{
    read_msg, write_msg, HostStatus, HostToServerMsg, ServerToHostMsg,
};
use yinz_types::{
    data::PaneId,
    input::actions::Action,
    internal_ids::{ProcessId, SupervisorId, TerminalId},
};

// The hook watchdog can exit at any point during the query. Only ignore
// transport errors, so a complete but malformed frame still fails the test.
fn reporter_disconnected(error: &anyhow::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some_and(|e| {
        matches!(
            e.kind(),
            ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
        )
    })
}

pub(super) struct Supervisor {
    pub status: Arc<Mutex<HostStatus>>,
    stop: Arc<AtomicBool>,
    path: PathBuf,
    thread: Option<JoinHandle<()>>,
}
impl Supervisor {
    pub fn new(root: &Path, session: &str, terminal: u32) -> Self {
        let path = root
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join("pty/abcdef012345.sock");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let status = Arc::new(Mutex::new(HostStatus {
            broker_pane: None,
            host_id: SupervisorId::new("abcdef012345"),
            session_name: Some(session.into()),
            terminal_id: terminal,
            command: "shell".into(),
            cwd: None,
            child_pid: None,
            host_pid: ProcessId::new(1),
            started_at_unix: yinz_types::units::UnixSeconds::new(0),
            attached: true,
            supports_relabel: true,
            previous_sessions: Some(vec![]),
            child_exit_status: None,
            child_group_terminated: false,
            buffered_bytes: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (state, done) = (status.clone(), stop.clone());
        let thread = std::thread::spawn(move || loop {
            let (mut stream, _) = listener.accept().unwrap();
            if done.load(Ordering::SeqCst) {
                break;
            }
            match read_msg(&mut stream) {
                Ok(Some(ServerToHostMsg::Query)) => {},
                Ok(None) => continue,
                Err(error) if reporter_disconnected(&error) => continue,
                Err(error) => panic!("{error:#}"),
                Ok(Some(_)) => panic!("expected a supervisor query"),
            }
            let status = HostToServerMsg::Status(state.lock().unwrap().clone());
            if let Err(error) = write_msg(&mut stream, &status) {
                assert!(reporter_disconnected(&error), "{error:#}");
            }
        });
        Self {
            status,
            stop,
            path,
            thread: Some(thread),
        }
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::os::unix::net::UnixStream::connect(&self.path);
        if let Err(panic) = self.thread.take().unwrap().join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(panic);
        }
    }
}
#[test]
fn supervisor_rejects_invalid_json_in_a_complete_frame() {
    // JSON EOF inside a fully received body is a protocol error.
    let mut frame = Vec::new();
    frame.extend_from_slice(&3u32.to_le_bytes());
    frame.extend_from_slice(b"\"Qu");
    let error = read_msg::<ServerToHostMsg, _>(&mut frame.as_slice()).unwrap_err();
    assert!(!reporter_disconnected(&error));
}

#[test]
fn supervisor_answers_after_a_reporter_abandons_its_query() {
    use std::{io::Write, os::unix::net::UnixStream};

    let dir = tempfile::tempdir().unwrap();
    let supervisor = Supervisor::new(dir.path(), "owner", 42);
    // The watchdog can exit before the header or partway through the body.
    drop(UnixStream::connect(&supervisor.path).unwrap());
    let mut truncated = UnixStream::connect(&supervisor.path).unwrap();
    truncated.write_all(&7u32.to_le_bytes()).unwrap();
    truncated.write_all(b"\"Qu").unwrap();
    drop(truncated);

    let mut abandoned = UnixStream::connect(&supervisor.path).unwrap();
    // Close the reply direction before sending so the supervisor cannot win the race.
    abandoned.shutdown(std::net::Shutdown::Read).unwrap();
    write_msg(&mut abandoned, &ServerToHostMsg::Query).unwrap();
    let reply = yinz_process::pty_host::client::query(&supervisor.path);
    drop(supervisor);
    assert_eq!(reply.unwrap().terminal_id, 42);
}

struct Session {
    probes: Arc<AtomicUsize>,
    messages: mpsc::Receiver<ClientToServerMsg>,
    stop: Arc<AtomicBool>,
    path: PathBuf,
    thread: Option<JoinHandle<()>>,
}
impl Session {
    fn new(root: &Path, name: &str) -> Self {
        Self::with_unresponsive_probes(root, name, 0)
    }
    fn with_unresponsive_probes(root: &Path, name: &str, unresponsive: usize) -> Self {
        let path = root
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let (tx, messages) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let probes = Arc::new(AtomicUsize::new(0));
        let observed = probes.clone();
        let thread = std::thread::spawn(move || loop {
            let socket = listener.accept().unwrap();
            if done.load(Ordering::SeqCst) {
                break;
            }
            let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(socket);
            let mut sender = receiver.get_sender::<ServerToClientMsg>().unwrap();
            let IpcRecv::Msg(message, _) = receiver.recv_client_msg() else {
                continue;
            };
            if matches!(message, ClientToServerMsg::ConnStatus)
                && observed.fetch_add(1, Ordering::SeqCst) < unresponsive
            {
                // Withhold the reply until the CLI's liveness deadline closes the probe.
                assert!(matches!(receiver.recv_client_msg(), IpcRecv::Eof));
                continue;
            }
            let reply = match &message {
                ClientToServerMsg::ConnStatus => ServerToClientMsg::Connected {
                    native_render_revision: None,
                    warp_companions: true,
                    warp_held_terminals: true,
                    warp_agent_tracking: true,
                    warp_pane_metadata: true,
                    warp_terminal_state: 2,
                    signal_quit: false,
                    window_visibility: false,
                    update_protocol: 0,
                    server_version: String::new(),
                    server_host: String::new(),
                },
                ClientToServerMsg::AgentControl(_) => {
                    ServerToClientMsg::AgentControl(yinz_types::agent::control::AgentResponse::new(
                        yinz_types::agent::control::AgentOutcome::Ok,
                    ))
                },
                ClientToServerMsg::AgentReport(report) => ServerToClientMsg::AgentReportAccepted {
                    report_id: report.report_id.clone(),
                },
                ClientToServerMsg::Action {
                    action: Action::CliPipe { pipe_id, .. },
                    ..
                } => ServerToClientMsg::CliPipeOutput {
                    pipe_name: pipe_id.clone(),
                    output: r#"{"ok":true,"data":{}}"#.into(),
                },
                _ => ServerToClientMsg::UnblockInputThread,
            };
            if !matches!(message, ClientToServerMsg::ConnStatus) {
                tx.send(message).unwrap();
            }
            sender.send_server_msg(reply).unwrap();
        });
        Self {
            probes,
            messages,
            stop,
            path,
            thread: Some(thread),
        }
    }
    fn receive(&self) -> ClientToServerMsg {
        self.messages.recv_timeout(Duration::from_secs(10)).unwrap()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = yinz_ipc::consts::ipc_connect(&self.path);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "YINZ_SOCKET_DIR",
        "TMPDIR",
    ] {
        command.env(key, root);
    }
    command
        .env("YINZ_SESSION_NAME", "old")
        .env("YINZ_PANE_ID", "999")
        .env("YINZ_PANE_REF", "abcdef012345")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .stdin(Stdio::null());
    command
}

fn outside_command(root: &Path) -> Command {
    let mut command = command(root);
    for key in ["YINZ", "YINZ_PANE_REF", "YINZ_PANE_ID", "YINZ_SESSION_NAME"] {
        command.env_remove(key);
    }
    command
}

#[test]
fn ordinary_actions_reject_ambiguous_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let one = Session::new(dir.path(), "one");
    let two = Session::new(dir.path(), "two");
    let output = outside_command(dir.path())
        .args(["action", "write-chars", "hello"])
        .output()
        .unwrap();
    assert!(one.messages.try_recv().is_err());
    assert!(two.messages.try_recv().is_err());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Please specify the session name to send actions to. The following sessions are active:\n"
    );
    let sessions = String::from_utf8_lossy(&output.stdout);
    assert!(
        sessions.contains("one") && sessions.contains("two"),
        "{sessions}"
    );
    assert!(sessions.contains("Created"), "{sessions}");
}

#[test]
fn actions_and_streams_require_an_active_session() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["action", "write-chars", "hello"],
        vec!["action", "project-list"],
        vec!["action", "context"],
        vec!["action", "pane-wait", "1", "--closed"],
        vec!["events"],
        vec!["subscribe", "--pane-id", "1"],
    ] {
        let output = outside_command(dir.path()).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "There is no active session!\n",
            "{args:?}"
        );
    }
}

#[test]
fn actions_and_streams_use_the_only_active_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::new(dir.path(), "one");
    for args in [
        vec!["action", "write-chars", "hello"],
        vec!["action", "project-list"],
        vec!["action", "context"],
        vec!["events"],
        vec!["subscribe", "--pane-id", "1"],
    ] {
        let output = outside_command(dir.path()).args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        match (args.as_slice(), session.receive()) {
            (
                ["action", "write-chars", "hello"],
                ClientToServerMsg::Action {
                    action: Action::WriteChars { chars, .. },
                    terminal_id: None,
                    ..
                },
            ) => assert_eq!(chars, "hello"),
            (
                ["action", "project-list" | "context"],
                ClientToServerMsg::Action {
                    action: Action::CliPipe { .. },
                    terminal_id: None,
                    ..
                },
            ) => assert_eq!(output.stdout, b"{}\n"),
            (["events"], ClientToServerMsg::SubscribeToEvents { .. })
            | (["subscribe", ..], ClientToServerMsg::SubscribeToPaneRenders { .. }) => {},
            (_, message) => panic!("{args:?}: {message:?}"),
        }
        assert!(
            session.messages.try_recv().is_err(),
            "dispatched more than once"
        );
    }
}

#[test]
fn store_and_stream_commands_report_ambiguity_on_the_expected_output() {
    let dir = tempfile::tempdir().unwrap();
    let one = Session::new(dir.path(), "one");
    let two = Session::new(dir.path(), "two");
    for (args, purpose, names_only) in [
        (vec!["action", "project-list"], "send actions to", true),
        (vec!["action", "context"], "send actions to", true),
        (
            vec!["action", "pane-wait", "1", "--closed"],
            "send actions to",
            true,
        ),
        (vec!["events"], "stream events from", false),
        (vec!["subscribe", "--pane-id", "1"], "subscribe to", false),
    ] {
        let output = outside_command(dir.path()).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        let diagnostic = format!(
            "Please specify the session name to {purpose}. The following sessions are active:\n"
        );
        if names_only {
            assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
            let mut names: Vec<_> = error.strip_prefix(&diagnostic).unwrap().lines().collect();
            names.sort_unstable();
            assert_eq!(names, ["one", "two"], "{args:?}");
        } else {
            assert_eq!(error, diagnostic, "{args:?}");
            let sessions = String::from_utf8_lossy(&output.stdout);
            assert!(
                sessions.contains("one") && sessions.contains("two"),
                "{args:?}: {sessions}"
            );
            assert!(sessions.contains("Created"), "{args:?}: {sessions}");
        }
        assert!(one.messages.try_recv().is_err(), "{args:?}");
        assert!(two.messages.try_recv().is_err(), "{args:?}");
    }
}

#[test]
fn listing_multiple_sessions_still_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let _one = Session::new(dir.path(), "one");
    let _two = Session::new(dir.path(), "two");
    let output = outside_command(dir.path())
        .arg("list-sessions")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let sessions = String::from_utf8_lossy(&output.stdout);
    assert!(
        sessions.contains("one") && sessions.contains("two"),
        "{sessions}"
    );
    assert!(sessions.contains("Created"), "{sessions}");
}

#[test]
fn ansi_unnamed_attach_keeps_age_order() {
    use std::time::{Instant, SystemTime};
    let dir = tempfile::tempdir().unwrap();
    let stalled = Session::with_unresponsive_probes(dir.path(), "oldest", 2);
    let display_timestamp = |metadata: &std::fs::Metadata| {
        metadata
            .created()
            .unwrap_or_else(|_| metadata.modified().unwrap())
    };
    let bind_newer = |previous: &Session, name| {
        let earlier = std::fs::metadata(&previous.path).unwrap();
        let after = display_timestamp(&earlier).max(earlier.modified().unwrap())
            + Duration::from_millis(1250);
        let deadline = Instant::now() + Duration::from_secs(5);
        while SystemTime::now() < after {
            assert!(
                Instant::now() < deadline,
                "clock did not separate the session ages"
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
        let session = Session::new(dir.path(), name);
        let later = std::fs::metadata(&session.path).unwrap();
        assert!(
            display_timestamp(&later)
                .duration_since(display_timestamp(&earlier))
                .unwrap()
                > Duration::from_secs(1)
        );
        assert!(earlier.modified().unwrap() < later.modified().unwrap());
        session
    };
    // Newest-first display order now opposes oldest-first index order.
    let one = bind_newer(&stalled, "one");
    let _two = bind_newer(&one, "two");
    let output = outside_command(dir.path()).arg("attach").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with("Please specify the session to attach to"),
        "{text}"
    );
    let rows: Vec<_> = text.lines().skip(2).collect();
    assert_eq!(rows.len(), 3, "{text}");
    for (row, name) in rows.iter().zip(["two", "one", "oldest"]) {
        assert!(
            row.starts_with(&format!("\x1b[32;1m{name}\x1b[m [Created ")),
            "{text}"
        );
    }
    assert!(rows[2].contains("UNRESPONSIVE"), "{text}");
}

#[test]
fn actions_reports_and_store_requests_use_the_current_owner() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Session::new(dir.path(), "owner");
    let old = Session::new(dir.path(), "old");
    let _supervisor = Supervisor::new(dir.path(), "owner", 42);
    for args in [
        vec!["action", "write-chars", "hello"],
        vec!["action", "notify", "task finished"],
        vec!["action", "agent-report", "--state", "busy"],
        vec!["agent", "register", "terminal_42", "codex"],
    ] {
        let output = command(dir.path()).args(&args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        match owner.receive() {
            ClientToServerMsg::Action { terminal_id, .. } => {
                assert_eq!(terminal_id, Some(TerminalId::new(42)))
            },
            ClientToServerMsg::AgentReport(report) => {
                assert_eq!(report.pane_id, PaneId::Terminal(TerminalId::new(42)))
            },
            other => panic!("{other:?}"),
        }
        assert!(old.messages.try_recv().is_err());
    }
    // An explicit pane changes only the pane, never implicit session selection.
    assert!(command(dir.path())
        .args(["action", "agent-report", "--pane-id", "7", "--clear"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(
        matches!(owner.receive(), ClientToServerMsg::AgentReport(report) if report.pane_id == PaneId::Terminal(TerminalId::new(7)))
    );
    for reference in [Some("abcdef012345"), Some("invalid"), None] {
        for args in [
            vec!["action", "write-chars", "hello"],
            vec!["agent", "register", "7", "codex"],
        ] {
            let mut explicit = command(dir.path());
            match reference {
                Some(reference) => {
                    explicit.env("YINZ_PANE_REF", reference);
                },
                None => {
                    explicit.env_remove("YINZ_PANE_REF");
                },
            }
            let output = explicit
                .args(["--session", "old"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(matches!(
                old.receive(),
                ClientToServerMsg::Action {
                    terminal_id: None,
                    ..
                }
            ));
        }
    }
}

#[test]
fn notification_activation_target_overrides_the_calling_pane() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Session::new(dir.path(), "owner");
    let control = Session::new(dir.path(), "control");
    let _supervisor = Supervisor::new(dir.path(), "owner", 42);
    for outside in [false, true] {
        for (destination, target, expected) in [
            ("owner", None, (!outside).then_some(42)),
            ("owner", Some("7"), Some(7)),
            ("control", Some("terminal_9"), Some(9)),
        ] {
            let mut cli = if outside {
                outside_command(dir.path())
            } else {
                command(dir.path())
            };
            cli.args(["--session", destination, "action", "notify"]);
            if let Some(target) = target {
                cli.args(["--pane-id", target]);
            }
            let output = cli.args(["--", "Plan approval needed"]).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            let session = if destination == "control" {
                &control
            } else {
                &owner
            };
            assert!(matches!(session.receive(), ClientToServerMsg::Action {
                action: Action::Notify(text), terminal_id, ..
            } if text == "Plan approval needed" && terminal_id == expected.map(TerminalId::new)));
        }
    }
}

#[test]
fn invalid_or_missing_owner_never_reaches_the_only_available_session() {
    let dir = tempfile::tempdir().unwrap();
    let fallback = Session::new(dir.path(), "old");
    let supervisor = Supervisor::new(dir.path(), "missing", 42);
    for case in [
        "missing-session",
        "detached",
        "missing-owner",
        "mismatch",
        "malformed",
        "absent",
        "no-reference",
    ] {
        let mut command = command(dir.path());
        match case {
            "detached" => supervisor.status.lock().unwrap().attached = false,
            "missing-owner" => {
                let mut status = supervisor.status.lock().unwrap();
                status.attached = true;
                status.session_name = None;
            },
            "mismatch" => {
                supervisor.status.lock().unwrap().host_id = SupervisorId::new("000000000000")
            },
            "malformed" => {
                command.env("YINZ_PANE_REF", "invalid");
            },
            "absent" => {
                command.env("YINZ_PANE_REF", "111111111111");
            },
            "no-reference" => {
                command.env_remove("YINZ_PANE_REF");
            },
            _ => {},
        }
        let output = command
            .args(["action", "write-chars", "hello"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{case}");
        assert!(fallback.messages.try_recv().is_err(), "{case}");
    }
    assert!(outside_command(dir.path())
        .args(["action", "write-chars", "hello"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(matches!(
        fallback.receive(),
        ClientToServerMsg::Action {
            terminal_id: None,
            ..
        }
    ));
}

#[test]
fn delayed_observer_resolves_the_pane_again_after_it_moves() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let initial = Session::new(dir.path(), "owner");
    let destination = Session::new(dir.path(), "destination");
    let supervisor = Supervisor::new(dir.path(), "owner", 42);
    let transcript = dir.path().join("transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let hook = dir.path().join("hook.json");
    std::fs::write(&hook, serde_json::json!({
        "hook_event_name":"UserPromptSubmit", "session_id":"conversation", "prompt_id":"prompt", "transcript_path":transcript,
        "prompt":"review"
    }).to_string()).unwrap();
    let env = command(dir.path());
    let mut claude = Command::new("bash")
        .args(["-c", r#"exec -a claude bash -c '"$1" action agent-report --hook-json < "$2"; echo ready; read -r hold' -- "$@""#, "--"])
        .arg(env!("CARGO_BIN_EXE_yinz")).arg(&hook)
        .envs(env.get_envs().filter_map(|(key, value)| value.map(|value| (key, value))))
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut ready = String::new();
    BufReader::new(claude.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "ready");
    assert!(
        matches!(initial.receive(), ClientToServerMsg::AgentReport(report) if report.pane_id == PaneId::Terminal(TerminalId::new(42)))
    );
    {
        let mut status = supervisor.status.lock().unwrap();
        status.session_name = Some("destination".into());
        status.terminal_id = 8;
    }
    std::fs::write(&transcript, concat!(
        r#"{"type":"user","sessionId":"conversation","promptId":"prompt","uuid":"user"}"#, "\n",
        r#"{"type":"system","subtype":"turn_duration","sessionId":"conversation","parentUuid":"user"}"#, "\n"
    )).unwrap();
    let ClientToServerMsg::AgentReport(report) = destination.receive() else {
        panic!("expected completion");
    };
    assert_eq!(report.pane_id, PaneId::Terminal(TerminalId::new(8)));
    let hook: yinz_types::agent::AgentHook =
        serde_json::from_str(&report.event.unwrap().raw).unwrap();
    assert_eq!(
        hook.claude()
            .and_then(|claude| claude.turn_complete.value()),
        Some(true)
    );
    writeln!(claude.stdin.take().unwrap(), "exit").unwrap();
    assert!(claude.wait().unwrap().success());
    assert!(initial.messages.try_recv().is_err());
}

#[test]
fn implicit_streams_and_layouts_require_a_pane_reference() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["events"],
        vec!["subscribe", "--pane-id", "1"],
        vec!["watch"],
        vec!["--layout-string", "layout { pane; }"],
        vec!["pty-host", "adopt", "abcdef012345"],
    ] {
        let output = command(dir.path())
            .env_remove("YINZ_PANE_REF")
            .args(&args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("YINZ_PANE_REF"),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn named_actions_and_commands_wait_for_readiness_without_probing_other_sessions() {
    for explicit in [false, true] {
        for args in [vec!["action", "write-chars", "hello"], vec!["events"]] {
            let dir = tempfile::tempdir().unwrap();
            let owner = Session::with_unresponsive_probes(dir.path(), "owner", 2);
            let unrelated = Session::new(dir.path(), "other");
            let _supervisor = Supervisor::new(dir.path(), "owner", 42);
            let mut cmd = command(dir.path());
            if explicit {
                cmd.args(["--session", "owner"]);
            }
            let output = cmd.args(&args).output().unwrap();
            // The fake peer closes event streams after acknowledging the request.
            if args[0] == "action" {
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(matches!(owner.receive(), ClientToServerMsg::Action { .. }));
            } else {
                assert!(matches!(
                    owner.receive(),
                    ClientToServerMsg::SubscribeToEvents { .. }
                ));
            }
            assert_eq!(owner.probes.load(Ordering::SeqCst), 3);
            assert!(
                owner.messages.try_recv().is_err(),
                "dispatched more than once"
            );
            assert_eq!(unrelated.probes.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn attach_and_watch_wait_for_a_busy_named_session() {
    for command in ["attach", "watch"] {
        let dir = tempfile::tempdir().unwrap();
        // `attach` checks the name before listing sessions; `watch` finds it busy in both.
        let owner = Session::with_unresponsive_probes(dir.path(), "owner", 2);
        // A longer name must not stand in for the busy session.
        let longer = Session::new(dir.path(), "owner-old");
        let output = outside_command(dir.path())
            .args([command, "owner"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("No session with the name"), "{stderr}");
        assert!(!stderr.contains("not responding"), "{stderr}");
        assert!(owner.probes.load(Ordering::SeqCst) >= 3, "{output:?}");
        assert!(longer.messages.try_recv().is_err(), "{output:?}");
    }
}

#[test]
fn commands_without_a_name_wait_for_the_only_session_when_it_is_busy() {
    for args in [
        &["action", "write-chars", "hello"][..],
        &["attach"],
        &["attach", "--create"],
        &["watch"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        // The sweep of all sessions, then the first probe of the one it found.
        let owner = Session::with_unresponsive_probes(dir.path(), "owner", 2);
        let output = outside_command(dir.path()).args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("o active"), "{args:?}: {stderr}");
        assert!(!stderr.contains("not responding"), "{args:?}: {stderr}");
        assert!(owner.probes.load(Ordering::SeqCst) >= 3, "{output:?}");
        if args[0] == "action" {
            assert!(output.status.success(), "{output:?}");
            assert!(matches!(owner.receive(), ClientToServerMsg::Action { .. }));
        }
    }
}

#[test]
fn attach_create_prefers_a_session_that_recovers_to_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let _wedged = Session::with_unresponsive_probes(dir.path(), "wedged", usize::MAX);
    // Neither answers the first two sweeps, so only waiting for both finds this one.
    let owner = Session::with_unresponsive_probes(dir.path(), "owner", 2);
    let output = outside_command(dir.path())
        .args(["attach", "--create"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stderr.contains("new session"), "{stderr}");
    assert!(!stdout.contains("Please specify"), "{stdout}");
    assert!(owner.probes.load(Ordering::SeqCst) >= 3, "{output:?}");
    let sockets = std::fs::read_dir(owner.path.parent().unwrap())
        .unwrap()
        .filter(|entry| {
            use std::os::unix::fs::FileTypeExt;
            entry.as_ref().unwrap().file_type().unwrap().is_socket()
        })
        .count();
    assert_eq!(sockets, 2, "{output:?}");
}

#[cfg(target_os = "linux")]
#[path = "bubblewrap_cli.rs"]
mod bubblewrap_cli;

#[test]
fn bulk_session_commands_fail_cleanly_when_confirmation_has_no_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::new(dir.path(), "one");
    for (action, message) in [
        ("kill-all-sessions", "Could not confirm session termination"),
        ("delete-all-sessions", "Could not confirm session deletion"),
    ] {
        let output = outside_command(dir.path()).arg(action).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(stderr.contains(message), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(session.messages.try_recv().is_err());
    }
}

#[test]
fn attaching_to_the_current_session_reports_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let _supervisor = Supervisor::new(dir.path(), "old", 7);
    let session = Session::new(dir.path(), "old");
    let layout = dir.path().join("recursive.kdl");
    std::fs::write(&layout, "session_name \"old\"\nlayout { pane; }").unwrap();
    // Inside a pane, --layout alone opens a tab. This flag starts a session.
    for args in [
        ["attach", "old"],
        ["--new-session-with-layout", layout.to_str().unwrap()],
    ] {
        let output = command(dir.path()).args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(
            stderr.contains("does not support nesting a session in itself"),
            "{stderr}"
        );
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(session.messages.try_recv().is_err());
    }
}

#[test]
fn watching_a_session_reports_discovery_errors() {
    let dir = tempfile::tempdir().unwrap();
    let sockets = dir
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::write(&sockets, b"not a directory").unwrap();
    let output = outside_command(dir.path())
        .args(["watch", "missing"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stderr.contains("Failed to list existing Yinz sessions"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}
