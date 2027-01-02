const AMPLE_TIMEOUT: Duration = Duration::from_secs(30);

use super::*;
use yinz_types::command::PaneTarget;
use yinz_types::input::command::RunCommand;
use yinz_types::internal_ids::ProcessId;

/// A real backend with the runtime context a session attaches at init: the process's paths,
/// as the test environment isolates them, and a fixed host id.
fn make_server() -> ServerOsInputOutput {
    let server = get_server_os_input().expect("failed to create server os input");
    server.set_runtime_context(Arc::new(yinz_runtime::RuntimeContext::new(
        Arc::new(yinz_runtime::RuntimePaths::from_process().expect("resolve test paths")),
        yinz_types::internal_ids::HostId::new("test-host"),
    )));
    server
}

/// The real backend must not inherit the trait's capturing default: a scrollback dump is
/// created fresh, owner-only, in a private folder, and never replaces an existing file.
#[cfg(unix)]
#[test]
fn private_files_are_written_owner_only_and_never_replace_one() {
    use std::os::unix::fs::PermissionsExt;
    use yinz_bus::os_input_output::ServerEnvironment;

    let mut server = make_server();
    let root = tempfile::tempdir().expect("create test folder");
    let folder = root.path().join("dumps");
    let path = folder.join("one.dump");
    server
        .write_private_file("scrollback".into(), &path)
        .expect("write private file");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "scrollback");

    server
        .write_private_file("replacement".into(), &path)
        .expect_err("an existing file is not overwritten");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "scrollback");
}

#[test]
fn command_discovery_hook_receives_current_session_identity() {
    let original = std::env::var_os("YINZ_SESSION_NAME");
    let result = run_command_hook(
        "original command",
        "printf '%s|%s|%s' \"$YINZ\" \"$YINZ_SESSION_NAME\" \"$RESURRECT_COMMAND\"",
        &"renamed-session".into(),
        Instant::now() + AMPLE_TIMEOUT,
    )
    .unwrap();
    assert_eq!(
        result.as_deref(),
        Some("0|renamed-session|original command")
    );
    assert_eq!(std::env::var_os("YINZ_SESSION_NAME"), original);
}

/// The hook reads and prints one line of text, so only a command it rewrites is split into words.
#[test]
fn command_discovery_hook_keeps_the_arguments_of_a_command_it_leaves_alone() {
    let command = ["wrap", "vim", "release  notes.md"].map(str::to_owned);
    let filtered = |script| {
        let mut hook = Some(script);
        let filtered = apply_post_command_hook(
            command.to_vec(),
            &mut hook,
            &"session".into(),
            Instant::now() + AMPLE_TIMEOUT,
        );
        assert_eq!(hook, Some(script), "the hook still filters the next pane");
        filtered
    };
    assert_eq!(filtered("echo $RESURRECT_COMMAND"), command);
    assert_eq!(filtered("echo ignored; echo broken >&2; exit 1"), command);
    assert_eq!(
        filtered("echo $RESURRECT_COMMAND | sed 's/^wrap //'"),
        ["vim", "release", "notes.md"]
    );
}

#[test]
fn a_command_discovery_hook_that_hangs_is_killed_with_its_children_and_not_run_again() {
    use nix::{sys::stat::Mode, unistd::mkfifo};
    use std::io::Read;

    let folder = tempfile::tempdir().unwrap();
    let fifo = folder.path().join("held");
    mkfifo(&fifo, Mode::S_IRWXU).unwrap();
    // A fifo's reader and writer wait for each other to open it. This handle is both.
    let own_writer = File::options().read(true).write(true).open(&fifo).unwrap();
    let mut held = File::open(&fifo).unwrap();
    // The shell and `sleep` both inherit the fifo.
    let script = format!("exec 3>'{}'; sleep 120 & wait", fifo.display());
    let mut hook = Some(script.as_str());
    let command = ["vim", "release notes.md"].map(str::to_owned).to_vec();

    let filtered = apply_post_command_hook(
        command.clone(),
        &mut hook,
        &"session".into(),
        Instant::now() + Duration::from_secs(1),
    );

    assert_eq!(filtered, command);
    assert_eq!(hook, None, "the other panes do not wait for it again");
    drop(own_writer);
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || closed_tx.send(held.read_to_end(&mut Vec::new())));
    closed_rx
        .recv_timeout(yinz_test_support::default_timeout())
        .expect("the hook or its child is still running")
        .unwrap();
}

/// One save has one limit, however many panes there are.
#[test]
fn the_command_discovery_hook_does_not_start_for_the_panes_left_at_the_deadline() {
    let server = make_server();
    let folder = tempfile::tempdir().unwrap();
    let started = folder.path().join("started");
    let hook = format!("echo run >> '{}'; echo filtered", started.display());
    let commands: HashMap<_, _> = (1..=3)
        .map(|id| {
            let command = vec!["run".to_owned(), format!("pane {id}")];
            (TerminalId::new(id), command)
        })
        .collect();

    let unfiltered = server.filter_saved_commands(commands.clone(), &hook, Instant::now());
    assert_eq!(unfiltered, commands);
    assert!(!started.exists());

    let deadline = Instant::now() + AMPLE_TIMEOUT;
    let filtered = server.filter_saved_commands(commands.clone(), &hook, deadline);
    assert_eq!(filtered.len(), commands.len());
    assert!(filtered.values().all(|command| command == &["filtered"]));
    assert_eq!(
        std::fs::read_to_string(&started).unwrap(),
        "run\n".repeat(3)
    );
}

fn codex_command(with_env: bool) -> RunCommand {
    let (command, _) = yinz_agent_runtime::launch::plan(&yinz_agent_runtime::launch::Spec {
        kind: Some("codex".into()),
        env: if with_env {
            BTreeMap::from([("SETTING".into(), "value".into())])
        } else {
            BTreeMap::new()
        },
        ..Default::default()
    })
    .unwrap();
    RunCommand {
        command: command.path,
        args: command.args,
        ..Default::default()
    }
}

#[test]
fn local_codex_wrappers_use_current_binary_and_keep_portable_reruns() {
    const CHILD_ENV: &str = "YINZ_TEST_CODEX_PATH";
    if env::var_os(CHILD_ENV).is_none() {
        let bin = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/usr/bin/env", bin.path().join("env")).unwrap();
        for (incompatible, replace) in [(false, false), (true, false), (true, true)] {
            if incompatible {
                yinz_test_support::write_warm_script(&bin.path().join("yinz"), "exit 42\n");
            }
            let mut binary = env::current_exe().unwrap();
            if replace {
                let copy = bin.path().join("server");
                std::fs::copy(&binary, &copy).unwrap();
                yinz_test_support::write_warm_script(
                    &copy.with_extension("new"),
                    "[ \"$*\" = 'agent codex --command codex --' ] || exit 1\nprintf '%s\\n' \"${SETTING-}\" >> \"$0.runs\"\n",
                );
                binary = copy;
            }
            let output = Command::new(binary)
                .args(["--exact", "os_input_output::os_input_output_tests::local_codex_wrappers_use_current_binary_and_keep_portable_reruns"])
                .env(CHILD_ENV, if replace { "replace" } else { "1" })
                .env("PATH", bin.path())
                .env_remove("SETTING")
                .env("YINZ_DISABLE_PTY_HOST", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "incompatible={incompatible}, replace={replace}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        return;
    }
    let drain = |mut reader: Box<dyn AsyncReader>| {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let mut buffer = [0u8; 4096];
                    while matches!(
                        tokio::time::timeout(AMPLE_TIMEOUT, reader.read(&mut buffer)).await,
                        Ok(Ok(count)) if count > 0
                    ) {}
                });
        })
    };
    let server = make_server();
    server.set_pty_host_enabled(false);
    let current_exe = env::current_exe().unwrap();
    let replaced = env::var(CHILD_ENV).unwrap() == "replace";
    if replaced {
        // Match installation: replace the inode after server initialization cached its path.
        std::fs::rename(current_exe.with_extension("new"), &current_exe).unwrap();
    }
    for with_env in [false, true] {
        let requested = codex_command(with_env);
        let (resolved, rerun, endpoint) = server.resolve_target(requested.clone(), None).unwrap();
        let mut expected = requested.clone();
        if with_env {
            expected.args[1] = current_exe.to_str().unwrap().into();
        } else {
            expected.command = current_exe.clone();
        }
        assert_eq!(resolved, expected);
        assert!(command_exists(&resolved));
        assert_eq!(rerun, requested);
        assert!(endpoint.is_none());
        assert_eq!(server.resolve_target(rerun, None).unwrap().0, resolved);

        // Before replacement the test executable rejects the wrapper's arguments;
        // after replacement the stub must succeed, including on a held pane's rerun.
        let (tx, rx) = std::sync::mpsc::channel();
        let (terminal_id, reader, _) = server
            .spawn_terminal(
                TerminalAction::RunCommand(requested.clone()),
                Box::new(move |_, status, command| tx.send((status, command)).unwrap()),
                None,
            )
            .unwrap();
        let draining = drain(reader);
        let (status, held) = rx.recv_timeout(AMPLE_TIMEOUT).unwrap();
        draining.join().unwrap();
        if replaced {
            assert_eq!(status, Some(0));
        }
        assert_eq!(held, requested);
        let (tx, rx) = std::sync::mpsc::channel();
        let (reader, _) = server
            .re_run_command_in_terminal(
                terminal_id,
                held,
                Box::new(move |_, status, command| tx.send((status, command)).unwrap()),
            )
            .unwrap();
        let draining = drain(reader);
        let (status, held) = rx.recv_timeout(AMPLE_TIMEOUT).unwrap();
        draining.join().unwrap();
        if replaced {
            assert_eq!(status, Some(0));
        }
        assert_eq!(held, requested);
        server.clear_terminal_id(terminal_id).unwrap();
    }
    if replaced {
        assert_eq!(
            std::fs::read_to_string(current_exe.with_extension("runs")).unwrap(),
            "\n\nvalue\nvalue\n"
        );
    }
    for (program, args) in [
        ("codex", vec![]),
        ("yinz", vec!["action", "new-pane"]),
        ("env", vec!["SETTING=value", "codex"]),
        ("env", vec!["SETTING=value", "yinz", "action", "new-pane"]),
        ("/other/yinz", vec!["agent", "codex", "--"]),
    ] {
        let requested = RunCommand {
            command: program.into(),
            args: args.into_iter().map(String::from).collect(),
            ..Default::default()
        };
        let (resolved, rerun, endpoint) = server.resolve_target(requested.clone(), None).unwrap();
        assert_eq!(resolved, requested);
        assert_eq!(rerun, requested);
        assert!(endpoint.is_none());
    }
}

fn long_running_child() -> std::process::Child {
    Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("failed to spawn long-running process")
}

/// Wait, bounded, for a signalled child to die; the signal it died of, or a panic if it
/// is still alive at the deadline (it is killed then, so the test cannot hang on it).
fn signal_that_killed(child: &mut std::process::Child, deadline: Duration) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait failed") {
            return status.signal();
        }
        if started.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process survived the signal for {deadline:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn pane_lookups_only_query_the_requested_processes() {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let fields = ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always);
    let snapshot = pane_processes(&[pid], fields);
    assert!(snapshot.process(pid).is_some());
    assert_eq!(snapshot.processes().len(), 1);
}

#[test]
fn session_saves_skip_unrelated_processes_and_exited_panes() {
    let fields = ProcessRefreshKind::nothing()
        .with_cwd(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    assert!(pane_processes(&[], fields).processes().is_empty());
    let missing = sysinfo::Pid::from_u32(i32::MAX as u32);
    // The fixture itself is alive. A refresh of every process would see it.
    assert!(pane_processes(&[missing], fields).processes().is_empty());

    let pid = ProcessId::new(std::process::id());
    let (cwds, commands) = make_server().get_cwds(vec![pid, ProcessId::new(i32::MAX as u32)]);
    assert_eq!(cwds.len(), 1);
    assert_eq!(
        cwds[&pid].canonicalize().unwrap(),
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
    assert_eq!(commands.len(), 1);
    assert!(!commands[&pid].is_empty());
}

#[test]
fn get_cwd() {
    let server = make_server();

    let pid = std::process::id();
    let expected = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(
        server
            .get_cwd(ProcessId::new(pid))
            .map(|cwd| cwd.canonicalize().unwrap()),
        Some(expected),
        "the cwd of PID {pid} is this process's cwd"
    );
    // Above any `pid_max` the kernel allows, so the process cannot exist; the fallthrough
    // is what a caller reads for a pane whose process has already gone.
    assert_eq!(server.get_cwd(ProcessId::new(i32::MAX as u32)), None);
}

// --- Signal delivery tests ---

#[test]
fn kill_sends_sighup_to_process() {
    let mut child = long_running_child();
    let pid = child.id();

    let server = make_server();

    // `kill` discards the errno, so its `Ok` says nothing; what the child died of does.
    server
        .kill(ProcessId::new(pid))
        .expect("kill should succeed");

    assert_eq!(
        signal_that_killed(&mut child, Duration::from_secs(5)),
        Some(libc::SIGHUP)
    );
}

#[test]
fn force_kill_sends_sigkill_to_process() {
    let mut child = long_running_child();
    let pid = child.id();

    let server = make_server();

    server
        .force_kill(ProcessId::new(pid))
        .expect("force_kill should succeed");

    assert_eq!(
        signal_that_killed(&mut child, Duration::from_secs(5)),
        Some(libc::SIGKILL)
    );
}

#[test]
fn send_sigint_to_process() {
    // `sleep` keeps SIGINT's default disposition, so it dies of it rather than ignoring it.
    let mut child = long_running_child();
    let pid = child.id();

    let server = make_server();

    server
        .send_sigint(ProcessId::new(pid))
        .expect("send_sigint should succeed");

    assert_eq!(
        signal_that_killed(&mut child, Duration::from_secs(5)),
        Some(libc::SIGINT)
    );
}

#[test]
fn spawn_and_read_output() {
    use crate::PaneId;
    use yinz_types::input::command::TerminalAction;

    let token = crate::pty_host::remote::broker::PANE_TOKEN_ENV;
    if yinz_test_support::reexec_test_with(|test| {
        test.env(
            crate::pty_host::PANE_REF_ENV_KEY,
            "an-outer-panes-reference",
        )
        .env(token, "an-outer-panes-token");
    }) {
        return;
    }
    let server = make_server();
    let test_message = "hello_yinz_test";

    let cmd = RunCommand {
        command: PathBuf::from("sh"),
        args: vec![
            "-c".to_owned(),
            // Both before the message the read loop waits for, so seeing it is proof
            // the whole line arrived.
            format!("echo ref=[$YINZ_PANE_REF] token=[${token}] {test_message}"),
        ],
        ..Default::default()
    };
    let action = TerminalAction::RunCommand(cmd);
    let quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send> =
        Box::new(|_pane_id, _exit_status, _run_command| {});

    let (_terminal_id, mut reader, _child_pid) = server
        .spawn_terminal(action, quit_cb, None)
        .expect("spawn_terminal should succeed");

    // Read output from the spawned terminal
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        loop {
            if std::time::Instant::now() > deadline {
                break;
            }
            match tokio::time::timeout(std::time::Duration::from_millis(500), reader.read(&mut buf))
                .await
            {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => {
                    output.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&output);
                    if s.contains(test_message) {
                        break;
                    }
                },
                Ok(Err(_)) => break,
                Err(_) => {
                    // timeout — check if we already have enough
                    let s = String::from_utf8_lossy(&output);
                    if s.contains(test_message) {
                        break;
                    }
                },
            }
        }
    });

    let output_str = String::from_utf8_lossy(&output);
    assert!(
        output_str.contains(test_message),
        "expected output to contain '{}', got: '{}'",
        test_message,
        output_str
    );
    assert!(
        output_str.contains("ref=[]"),
        "an in-process pane reused an outer pane's supervisor: {output_str:?}"
    );
    // A server running inside a remote pane would otherwise hand every pane the outer
    // pane's token, which a coding agent's hook reads before the pane id.
    assert!(
        output_str.contains("token=[]"),
        "an in-process pane reused an outer pane's broker token: {output_str:?}"
    );
}

#[test]
fn fallback_panes_clear_inherited_inline_hooks_but_keep_launch_assignments() {
    let marker = "YINZ_CLAUDE_INLINE_HOOKS";
    if yinz_test_support::reexec_test_with(|test| {
        test.env(marker, "1");
    }) {
        return;
    }
    let server = make_server();
    for inline in [false, true] {
        let expected = if inline { "1" } else { "unset" };
        let mut cmd = RunCommand {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!("[ \"${{{marker}-unset}}\" = {expected} ]"),
            ],
            ..Default::default()
        };
        if inline {
            cmd.args
                .splice(0..0, [format!("{marker}=1"), "/bin/sh".into()]);
            cmd.command = "/usr/bin/env".into();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (terminal_id, _reader, _) = server
            .spawn_terminal(
                TerminalAction::RunCommand(cmd),
                Box::new(move |_, status, _| tx.send(status).unwrap()),
                None,
            )
            .unwrap();
        assert_eq!(rx.recv_timeout(AMPLE_TIMEOUT).unwrap(), Some(0));
        server.clear_terminal_id(terminal_id).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_local_rerun_terminates_the_previous_remote_transport() {
    use crate::pty_host::remote::{
        protocol::{read_frame, write_control, BrokerToServerMsg, ServerToBrokerMsg},
        RemoteConn,
    };
    use std::os::unix::net::UnixStream;

    let server = make_server();
    let (write_socket, mut broker_peer) = UnixStream::pair().unwrap();
    let (frame_tx, frame_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let frame = read_frame(&mut broker_peer);
        write_control(
            &mut broker_peer,
            &BrokerToServerMsg::ChildExited { status: Some(0) },
        )
        .unwrap();
        let _ = frame_tx.send(frame);
    });
    let (read_socket, _reader_peer) = UnixStream::pair().unwrap();
    let remote_command = RunCommand {
        command: PathBuf::from("remote-step"),
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    };
    let connection = Arc::new(
        RemoteConn::new(
            write_socket,
            "build-box".to_owned(),
            "token".to_owned(),
            remote_command.clone(),
            None,
        )
        .unwrap(),
    );
    let _remote_reader = server
        .pty_backend
        .register_remote_terminal(
            crate::TerminalId::new(7),
            connection,
            read_socket,
            Box::new(|_, _, _| {}),
            remote_command,
        )
        .unwrap();

    let (_local_reader, child_pid) = server
        .re_run_command_in_terminal(
            crate::TerminalId::new(7),
            RunCommand {
                command: PathBuf::from("sleep"),
                args: vec!["60".to_owned()],
                ..Default::default()
            },
            Box::new(|_, _, _| {}),
        )
        .unwrap();

    let frame = frame_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the old broker did not receive a termination frame")
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.decode_control::<ServerToBrokerMsg>().unwrap(),
        ServerToBrokerMsg::Terminate
    );
    let child_pid = child_pid.expect("the rerun should have started a local child");
    server.force_kill(child_pid).unwrap();
    server.clear_terminal_id(crate::TerminalId::new(7)).unwrap();
}

/// Rerunning locally tears the old remote transport down first, and that teardown can fail:
/// a broker whose connection is already known to be lost refuses the `Terminate`. The failure
/// must not abort the rerun, or the pane would be left dead for the sake of a transport that
/// was gone anyway.
#[cfg(unix)]
#[test]
fn a_dead_remote_transport_does_not_prevent_a_local_rerun() {
    use crate::pty_host::remote::RemoteConn;
    use std::os::unix::net::UnixStream;

    let server = make_server();
    let (write_socket, broker_peer) = UnixStream::pair().unwrap();
    drop(broker_peer);
    let (read_socket, _reader_peer) = UnixStream::pair().unwrap();
    let remote_command = RunCommand {
        command: PathBuf::from("remote-step"),
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    };
    let connection = Arc::new(
        RemoteConn::new(
            write_socket,
            "build-box".to_owned(),
            "token".to_owned(),
            remote_command.clone(),
            None,
        )
        .unwrap(),
    );
    let _remote_reader = server
        .pty_backend
        .register_remote_terminal(
            crate::TerminalId::new(7),
            connection.clone(),
            read_socket,
            Box::new(|_, _, _| {}),
            remote_command,
        )
        .unwrap();
    // A dropped peer alone is not enough: the first failed write only *marks* the connection
    // broken and reports success. Marking it lost up front is what the reader does on a
    // hangup, and it makes the teardown's `Terminate` genuinely fail.
    connection.mark_transport_lost();
    assert!(
        connection.terminate().is_err(),
        "precondition: tearing down the lost transport must fail"
    );

    let (_reader, child_pid) = server
        .re_run_command_in_terminal(
            crate::TerminalId::new(7),
            RunCommand {
                command: PathBuf::from("sleep"),
                args: vec!["60".to_owned()],
                ..Default::default()
            },
            Box::new(|_, _, _| {}),
        )
        .expect("a failed transport teardown must not abort the local rerun");

    let child_pid = child_pid.expect("the rerun should have started a local child");
    server.force_kill(child_pid).unwrap();
    server.clear_terminal_id(crate::TerminalId::new(7)).unwrap();
}

/// A pane that has stopped reconnecting waits for a key, which nobody thinks of while they update
/// the session or move another part of a tab. Being asked for has to count as well.
#[cfg(unix)]
#[tokio::test]
async fn asking_to_move_a_pane_that_stopped_reconnecting_starts_it_again() {
    use crate::pty_host::remote::{
        conn::{Reconnected, Reconnector},
        protocol::write_control,
        RemoteConn,
    };
    use std::os::unix::net::UnixStream;

    struct LinkIsUp(std::sync::Mutex<Vec<UnixStream>>);
    impl Reconnector for LinkIsUp {
        fn reconnect(&self, _: &str, _: &str, _: u64) -> Result<Reconnected> {
            let (ours, theirs) = UnixStream::pair()?;
            self.0.lock().unwrap().push(theirs);
            Ok(Reconnected {
                at_least: false,
                windows_input: false,
                write_socket: ours.try_clone()?,
                read_socket: ours,
                dropped: 0,
            })
        }
    }

    async fn read_until(reader: &mut Box<dyn crate::os_input_output::AsyncReader>, needle: &str) {
        let mut shown = String::new();
        while !shown.contains(needle) {
            let mut buf = [0; 1024];
            let read =
                tokio::time::timeout(yinz_test_support::default_timeout(), reader.read(&mut buf))
                    .await
                    .unwrap_or_else(|_| panic!("the pane never showed {needle:?}, only: {shown}"))
                    .unwrap();
            shown.push_str(&String::from_utf8_lossy(&buf[..read]));
        }
    }

    let server = make_server();
    let id = crate::TerminalId::new(7);
    let (socket, mut broker) = UnixStream::pair().unwrap();
    let connection = RemoteConn::new(
        socket.try_clone().unwrap(),
        "build-box".to_owned(),
        "token".to_owned(),
        RunCommand::default(),
        Some(Arc::new(LinkIsUp(Default::default()))),
    )
    .unwrap();
    let mut reader = server
        .pty_backend
        .register_remote_terminal(
            id,
            Arc::new(connection),
            socket,
            Box::new(|_, _, _| {}),
            RunCommand::default(),
        )
        .unwrap();
    server.check_terminal_can_be_warped(id).unwrap();

    // The one thing after which a pane waits for a key at once, rather than in half an hour.
    write_control(&mut broker, &"NotAMessage").unwrap();
    read_until(&mut reader, "Press Enter").await;

    // A session update asks for the address, and a move whether the pane can go.
    let error = server.terminal_migration_address(id).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("trying again now"), "{error}");
    assert!(error.contains("build-box"), "{error}");
    let error = server.check_terminal_can_be_warped(id).unwrap_err();
    assert!(
        error.to_string().contains("is reconnecting"),
        "one request is enough: {error}"
    );
    read_until(&mut reader, "── reconnected").await;
    server.check_terminal_can_be_warped(id).unwrap();
    server.terminal_migration_address(id).unwrap();
}

#[cfg(unix)]
#[test]
fn tcgetpgrp_returns_foreground_group() {
    use crate::PaneId;
    use yinz_types::input::command::TerminalAction;

    let server = make_server();

    // `login_tty` in the child makes the spawned command the controlling terminal's
    // foreground process group, so tcgetpgrp(master) should return its pid
    let cmd = RunCommand {
        command: PathBuf::from("sleep"),
        args: vec!["60".to_string()],
        ..Default::default()
    };
    let quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send> = Box::new(|_, _, _| {});
    let (terminal_id, _reader, child_pid) = server
        .spawn_terminal(TerminalAction::RunCommand(cmd), quit_cb, None)
        .expect("spawn_terminal should succeed");

    // Without the pid the equality below has nothing to compare against, and "some positive
    // pgid" is not the assertion.
    let child_pid = child_pid.expect("spawn_terminal should report the child's pid");

    // poll (bounded to ~2s) for the child to finish setting up its controlling terminal
    let mut fpgid = None;
    for _ in 0..100 {
        fpgid = server.pty_backend.tcgetpgrp(terminal_id);
        if fpgid.and_then(|p| ProcessId::try_from(p).ok()) == Some(child_pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        fpgid.and_then(|p| ProcessId::try_from(p).ok()),
        Some(child_pid),
        "the spawned command leads its own foreground group, tcgetpgrp gave {fpgid:?}"
    );

    // Restored-state publication follows the live terminal group, rather than
    // the pane's launch command. A different group must retire the observer.
    let publish = restored_claude_publisher(
        server.pty_backend.clone(),
        terminal_id,
        child_pid.get(),
        Box::new(|_| true),
    );
    assert!(publish(None));
    let stale = restored_claude_publisher(
        server.pty_backend.clone(),
        terminal_id,
        child_pid.get().wrapping_add(1),
        Box::new(|_| panic!("a replaced foreground group must not publish")),
    );
    assert!(!stale(None));

    // An unknown terminal id has no fd and must not panic.
    assert_eq!(
        server
            .pty_backend
            .tcgetpgrp(crate::TerminalId::new(u32::MAX)),
        None
    );

    server.clear_terminal_id(terminal_id).unwrap();
    assert!(
        !publish(None),
        "a removed terminal must retire its observer"
    );
    let _ = server.force_kill(child_pid);
}

mod coalescing_send_queue {
    use super::*;
    use yinz_types::data::PaneId as DataPaneId;

    fn render(content: &str) -> ServerToClientMsg {
        ServerToClientMsg::Render {
            content: content.to_owned(),
        }
    }

    fn control(line: &str) -> ServerToClientMsg {
        ServerToClientMsg::Log {
            lines: vec![line.to_owned()],
        }
    }

    fn pane_render(pane_id: DataPaneId, content: &str) -> ServerToClientMsg {
        ServerToClientMsg::PaneRenderUpdate {
            pane_id,
            viewport: vec![content.to_owned()],
            scrollback: None,
            is_initial: false,
        }
    }

    fn overflow(queue: &CoalescingSendQueue, msg: ServerToClientMsg) -> QueueOverflow {
        match queue.push(msg) {
            SendQueuePush::ControlQueueFull(details) => details,
            _ => panic!("expected queue overflow"),
        }
    }

    #[test]
    fn lifecycle_records_use_bounded_fifo_without_coalescing() {
        let queue = CoalescingSendQueue::new();
        let event = |sequence| ServerToClientMsg::EventUpdate {
            event_type: "agent_lifecycle".into(),
            event_json: format!("{{\"sequence\":{sequence}}}"),
        };
        for sequence in 0..SEND_QUEUE_CONTROL_CAPACITY {
            queue.push(event(sequence));
        }
        assert_eq!(
            overflow(&queue, event(SEND_QUEUE_CONTROL_CAPACITY)).reason,
            "message_count"
        );
        queue.close();
        for sequence in 0..SEND_QUEUE_CONTROL_CAPACITY {
            assert_eq!(queue.pop(), Some(event(sequence)));
        }
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn simultaneous_registration_and_drain_leave_no_unnotified_backlog() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Barrier,
        };
        for _ in 0..32 {
            let queue = CoalescingSendQueue::new();
            queue.push(render("frame"));
            let ready = Arc::new(AtomicBool::new(false));
            let barrier = Barrier::new(2);
            let backlog = std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    queue.pop();
                });
                barrier.wait();
                let ready = ready.clone();
                let notify: RenderReady = Arc::new(move || {
                    ready.store(true, Ordering::SeqCst);
                });
                queue.render_backlog_and_notify(1, Some(&notify))
            });
            assert!(backlog.queued_renders == 0 || ready.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn render_readiness_registration_cannot_lose_a_drain_or_close() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for close in [false, true] {
            for register_first in [false, true] {
                let queue = Arc::new(CoalescingSendQueue::new());
                queue.push(render("frame"));
                let calls = Arc::new(AtomicUsize::new(0));
                let callback: RenderReady = {
                    let queue = queue.clone();
                    let calls = calls.clone();
                    Arc::new(move || {
                        // Reentering proves the callback does not own the queue lock.
                        assert_eq!(queue.render_backlog().queued_renders, 0);
                        calls.fetch_add(1, Ordering::SeqCst);
                    })
                };
                let drain = || {
                    if close {
                        queue.close();
                    } else {
                        queue.pop();
                    }
                };
                if !register_first {
                    drain();
                }
                let backlog = queue.render_backlog_and_notify(1, Some(&callback));
                assert_eq!(backlog.queued_renders, usize::from(register_first));
                if register_first {
                    drain();
                }
                queue.close();
                queue.finish_send();
                assert_eq!(calls.load(Ordering::SeqCst), usize::from(register_first));
            }
        }
    }

    #[test]
    fn enqueue_holds_the_registry_until_the_message_is_stored() {
        use std::os::unix::net::UnixStream;
        use std::sync::TryLockError;

        let server = make_server();
        let client = ClientId::new(1);
        let queue = Arc::new(CoalescingSendQueue::new());
        let (socket, _peer) = UnixStream::pair().unwrap();
        server.write_client_senders().insert(
            client,
            ClientSender {
                drain_registration: Arc::default(),
                queue: queue.clone(),
                stream_fd: socket.into(),
            },
        );
        // Stop the send inside enqueue. Replacement must not acquire the registry
        // until this queue lock is released and the message has been stored.
        let state = queue.state.lock().unwrap();
        let sending = {
            let server = server.clone();
            std::thread::spawn(move || server.send_to_client(client, control("before replacement")))
        };
        let started = Instant::now();
        loop {
            match server.client_senders.try_write() {
                Err(TryLockError::WouldBlock) => break,
                Err(TryLockError::Poisoned(_)) => panic!("registry poisoned"),
                Ok(_) => {},
            }
            assert!(
                started.elapsed() < AMPLE_TIMEOUT,
                "enqueue released the registry before storing the message"
            );
            std::thread::yield_now();
        }
        assert!(
            server.client_senders.try_read().is_ok(),
            "a blocked enqueue must allow other senders to look up their queues"
        );
        let replacement = Arc::new(CoalescingSendQueue::new());
        let (checked, was_checked) = std::sync::mpsc::channel();
        let replacing = {
            let server = server.clone();
            let replacement = replacement.clone();
            let (socket, _peer) = UnixStream::pair().unwrap();
            std::thread::spawn(move || {
                checked
                    .send(matches!(
                        server.client_senders.try_write(),
                        Err(TryLockError::WouldBlock)
                    ))
                    .unwrap();
                let old = server.write_client_senders().insert(
                    client,
                    ClientSender {
                        drain_registration: Arc::default(),
                        queue: replacement,
                        stream_fd: socket.into(),
                    },
                );
                drop(old);
            })
        };
        assert!(
            was_checked.recv_timeout(AMPLE_TIMEOUT).unwrap(),
            "replacement acquired the registry before enqueue completed"
        );
        drop(state);
        sending.join().unwrap().unwrap();
        replacing.join().unwrap();
        assert_eq!(queue.pop(), Some(control("before replacement")));
        assert_eq!(queue.pop(), None);
        assert_eq!(replacement.len(), 0);
        server
            .send_to_client(client, control("after replacement"))
            .unwrap();
        assert_eq!(replacement.pop(), Some(control("after replacement")));
    }

    #[test]
    fn enqueue_runs_poison_recovery_callback_outside_the_registry() {
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;

        let server = make_server();
        let client = ClientId::new(1);
        let queue = Arc::new(CoalescingSendQueue::new());
        let (socket, _peer) = UnixStream::pair().unwrap();
        server.write_client_senders().insert(
            client,
            ClientSender {
                drain_registration: Arc::default(),
                queue: queue.clone(),
                stream_fd: socket.into(),
            },
        );
        queue.push(render("frame"));
        let (called, was_called) = mpsc::channel();
        let ready: RenderReady = {
            let server = server.clone();
            Arc::new(move || {
                called
                    .send(server.client_senders.try_write().is_ok())
                    .unwrap();
            })
        };
        server.client_render_backlog_and_notify(client, 1, &ready);
        let poisoned = queue.clone();
        assert!(std::thread::spawn(move || {
            let _state = poisoned.state.lock().unwrap();
            panic!("poison writer queue with an armed callback");
        })
        .join()
        .is_err());
        server.send_to_client(client, render("late")).unwrap();
        assert!(
            was_called.try_recv().unwrap(),
            "enqueue callback ran while the registry was locked"
        );
        assert!(queue.state.lock().unwrap().closed);
        assert_eq!(queue.len(), 0);
    }

    /// A render-ready callback consults the sender registry again (the screen's next pass
    /// does), so the paths that close a queue must not run it while holding the registry.
    #[test]
    fn render_ready_callbacks_run_outside_the_sender_registry() {
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;

        for flush in [false, true] {
            let mut server = make_server();
            let client = ClientId::new(1);
            let queue = Arc::new(CoalescingSendQueue::new());
            queue.push(render("frame"));
            let (socket, _peer) = UnixStream::pair().unwrap();
            server.write_client_senders().insert(
                client,
                ClientSender {
                    drain_registration: Arc::default(),
                    queue: queue.clone(),
                    stream_fd: socket.into(),
                },
            );
            let (called, was_called) = mpsc::channel();
            let ready: RenderReady = {
                let server = server.clone();
                Arc::new(move || {
                    called
                        .send(server.client_senders.try_write().is_ok())
                        .unwrap();
                })
            };
            assert_eq!(
                server
                    .client_render_backlog_and_notify(client, 1, &ready)
                    .map(|backlog| backlog.queued_renders),
                Some(1)
            );
            if flush {
                server.flush_client_writers(Duration::ZERO);
            } else {
                server.remove_client(client).unwrap();
            }
            assert!(
                was_called.try_recv().unwrap(),
                "callback ran while the registry was locked, flush={flush}"
            );
        }
    }

    #[test]
    fn poisoned_sender_locks_recover_once_and_allow_teardown() {
        use std::os::unix::net::UnixStream;

        let server = make_server();
        let client = ClientId::new(1);
        let queue = Arc::new(CoalescingSendQueue::new());
        let (socket, _peer) = UnixStream::pair().unwrap();
        server.write_client_senders().insert(
            client,
            ClientSender {
                drain_registration: Arc::default(),
                queue: queue.clone(),
                stream_fd: socket.into(),
            },
        );
        let poisoned_queue = queue.clone();
        assert!(std::thread::spawn(move || {
            let _guard = poisoned_queue.state.lock().unwrap();
            panic!("poison writer queue");
        })
        .join()
        .is_err());

        assert_eq!(
            server
                .client_queue(client)
                .map(|queue| queue.render_backlog()),
            Some(RenderBacklog::default())
        );
        assert!(!queue.state.is_poisoned());
        assert!(queue.state.lock().unwrap().closed);

        let poison_registry = || {
            let senders = server.client_senders.clone();
            assert!(std::thread::spawn(move || {
                let _guard = senders.write().unwrap();
                panic!("poison client sender registry");
            })
            .join()
            .is_err());
        };
        poison_registry();
        assert_eq!(
            server
                .client_queue(client)
                .map(|queue| queue.render_backlog()),
            Some(RenderBacklog::default())
        );
        assert!(!server.client_senders.is_poisoned());
        server.send_to_client(client, render("late")).unwrap();
        // Teardown takes the write lock, through a helper of its own.
        poison_registry();
        server.flush_client_writers(Duration::ZERO);
        assert!(!server.client_senders.is_poisoned());
        let mut server = server;
        server.remove_client(client).unwrap();
        assert!(server.client_queue(client).is_none());
    }

    #[test]
    fn every_queue_operation_closes_poisoned_state() {
        let operations: [fn(&CoalescingSendQueue); 5] = [
            |queue| {
                queue.push(render("late"));
            },
            |queue| {
                assert!(queue.pop().is_none());
            },
            CoalescingSendQueue::finish_send,
            CoalescingSendQueue::close,
            |queue| {
                assert_eq!(queue.render_backlog(), RenderBacklog::default());
            },
        ];
        for operation in operations {
            let queue = CoalescingSendQueue::new();
            queue.push(render("queued"));
            assert!(std::panic::catch_unwind(|| {
                let mut state = queue.state.lock().unwrap();
                state.render_bytes = usize::MAX;
                panic!("interrupt queue accounting");
            })
            .is_err());

            operation(&queue);

            assert!(!queue.state.is_poisoned());
            assert!(queue.state.lock().unwrap().closed);
            assert_eq!(queue.len(), 0);
            assert!(matches!(queue.push(render("later")), SendQueuePush::Queued));
            assert!(queue.pop().is_none());
            queue.finish_send();
            assert_eq!(queue.render_backlog(), RenderBacklog::default());
            queue.close();
        }
    }

    #[test]
    fn incremental_renders_survive_backlog_and_precede_exit() {
        let queue = CoalescingSendQueue::new();
        // Independent cell changes and an OSC side effect all have to arrive.
        let messages = [
            render("\x1b[1;1Hfirst"),
            render("\x1b[2;1Hsecond"),
            control("notice"),
            render("\x1b]0;title\x07"),
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            },
        ];
        for message in &messages {
            assert!(matches!(queue.push(message.clone()), SendQueuePush::Queued));
        }
        queue.close();
        for message in messages {
            assert_eq!(queue.pop(), Some(message));
        }
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_full_ordered_queue_refuses_render_deltas_without_losing_accepted_frames() {
        let queue = CoalescingSendQueue::new();
        for i in 0..SEND_QUEUE_CONTROL_CAPACITY {
            assert!(matches!(
                queue.push(render(&i.to_string())),
                SendQueuePush::Queued
            ));
        }
        let details = overflow(&queue, render("overflow"));
        assert_eq!(details.reason, "message_count");
        assert_eq!(details.ordered, SEND_QUEUE_CONTROL_CAPACITY);
        assert_eq!(details.render_bytes, SEND_QUEUE_CONTROL_CAPACITY);
        assert_eq!(details.rejected_render_len, 8);
        assert_eq!(details.rejected_render_capacity, 8);
        assert_eq!(
            overflow(&queue, control("overflow")).reason,
            "message_count"
        );
        queue.close();
        for i in 0..SEND_QUEUE_CONTROL_CAPACITY {
            assert_eq!(queue.pop(), Some(render(&i.to_string())));
        }
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
    }

    #[test]
    fn render_compression_keeps_queue_charge_and_sequence() {
        let queue = CoalescingSendQueue::new();
        let mut frame = vec![4; SEND_QUEUE_RENDER_BYTE_CAPACITY];
        frame[6..14].copy_from_slice(&42u64.to_le_bytes());
        yinz_runtime::render_compression::encode(&mut frame);
        assert!(frame.len() < SEND_QUEUE_RENDER_BYTE_CAPACITY);
        assert!(matches!(
            queue.push(ServerToClientMsg::RenderFrame { frame }),
            SendQueuePush::Queued
        ));
        assert_eq!(queue.state.lock().unwrap().last_native, 42);
        assert_eq!(
            overflow(&queue, render("x")).render_bytes,
            SEND_QUEUE_RENDER_BYTE_CAPACITY
        );
        assert!(matches!(
            queue.pop(),
            Some(ServerToClientMsg::RenderFrame { .. })
        ));
        assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
    }

    #[test]
    fn render_byte_budget_preserves_fifo_and_recovers_after_pop() {
        let queue = CoalescingSendQueue::new();
        let first = "a".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY / 2);
        let second = "b".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY / 2);
        let third = "c".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY / 2);
        for message in [render(&first), control("notice"), render(&second)] {
            assert!(matches!(queue.push(message), SendQueuePush::Queued));
        }
        assert!(queue.len() < SEND_QUEUE_CONTROL_CAPACITY);
        let details = overflow(&queue, render("overflow"));
        assert_eq!(details.reason, "render_allocation_bytes");
        assert_eq!(details.ordered, 3);
        assert_eq!(details.render_bytes, SEND_QUEUE_RENDER_BYTE_CAPACITY);
        assert_eq!(queue.pop(), Some(render(&first)));
        assert_eq!(
            queue.state.lock().unwrap().render_bytes,
            SEND_QUEUE_RENDER_BYTE_CAPACITY / 2
        );
        queue.finish_send();
        assert!(matches!(queue.push(render(&third)), SendQueuePush::Queued));
        assert_eq!(queue.pop(), Some(control("notice")));
        assert!(matches!(
            queue.push(render("still full")),
            SendQueuePush::ControlQueueFull(_)
        ));
        let exit = ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        };
        assert!(matches!(queue.push(exit.clone()), SendQueuePush::Queued));
        queue.close();
        assert_eq!(queue.pop(), Some(render(&second)));
        assert_eq!(queue.pop(), Some(render(&third)));
        assert_eq!(queue.pop(), Some(exit));
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
    }

    #[test]
    fn render_backlog_counts_frames_and_coalesced_pane_snapshots() {
        let queue = CoalescingSendQueue::new();
        assert_eq!(queue.render_backlog(), RenderBacklog::default());
        for message in [
            render("first"),
            control("notice"),
            pane_render(DataPaneId::Terminal(TerminalId::new(1)), "pane"),
            render("second"),
        ] {
            assert!(matches!(queue.push(message), SendQueuePush::Queued));
        }
        assert_eq!(queue.render_backlog().queued_renders, 3);
        assert!(matches!(
            queue.push(pane_render(
                DataPaneId::Terminal(TerminalId::new(1)),
                "newer pane"
            )),
            SendQueuePush::CoalescedRender
        ));
        assert_eq!(queue.render_backlog().queued_renders, 3);
        assert_eq!(queue.pop(), Some(render("first")));
        assert_eq!(queue.render_backlog().queued_renders, 2);
        queue.finish_send();
        assert_eq!(queue.pop(), Some(control("notice")));
        assert_eq!(queue.render_backlog().queued_renders, 2);
        assert_eq!(queue.pop(), Some(render("second")));
        assert_eq!(queue.render_backlog().queued_renders, 1);
        assert_eq!(
            queue.pop(),
            Some(pane_render(
                DataPaneId::Terminal(TerminalId::new(1)),
                "newer pane"
            ))
        );
        queue.finish_send();
        assert_eq!(queue.render_backlog(), RenderBacklog::default());
    }

    #[test]
    fn overflow_snapshot_reflects_a_drained_queue() {
        let queue = CoalescingSendQueue::new();
        assert!(matches!(queue.push(render("x")), SendQueuePush::Queued));
        assert_eq!(queue.pop(), Some(render("x")));
        queue.finish_send();
        let details = overflow(
            &queue,
            render(&"z".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY + 1)),
        );
        assert_eq!(details.ordered, 0);
        assert_eq!(details.render_bytes, 0);
        assert!(details.in_flight.is_none());
    }

    #[test]
    fn an_oversized_render_leaves_the_byte_budget_untouched() {
        let queue = CoalescingSendQueue::new();
        let details = overflow(
            &queue,
            render(&"x".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY + 1)),
        );
        assert_eq!(details.reason, "single_oversized_render");
        assert_eq!(
            details.rejected_render_len,
            SEND_QUEUE_RENDER_BYTE_CAPACITY + 1
        );
        assert_eq!(
            details.rejected_render_capacity,
            SEND_QUEUE_RENDER_BYTE_CAPACITY + 1
        );
        assert_eq!(details.render_bytes, 0);
        assert_eq!(queue.len(), 0);
        let content = "y".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY);
        assert!(matches!(
            queue.push(render(&content)),
            SendQueuePush::Queued
        ));
        queue.close();
        assert!(matches!(queue.push(render("late")), SendQueuePush::Queued));
        assert_eq!(queue.pop(), Some(render(&content)));
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
    }

    #[test]
    fn render_byte_budget_counts_and_releases_spare_string_capacity() {
        let queue = CoalescingSendQueue::new();
        let mut content = String::with_capacity(SEND_QUEUE_RENDER_BYTE_CAPACITY);
        content.push('x');
        assert!(matches!(
            queue.push(ServerToClientMsg::Render { content }),
            SendQueuePush::Queued
        ));
        let details = overflow(&queue, render("overflow"));
        assert_eq!(details.reason, "render_allocation_bytes");
        assert_eq!(details.ordered, 1);
        assert_eq!(details.render_bytes, SEND_QUEUE_RENDER_BYTE_CAPACITY);
        assert_eq!(details.rejected_render_len, 8);
        assert_eq!(details.rejected_render_capacity, 8);
        assert_eq!(queue.pop(), Some(render("x")));
        assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
        queue.finish_send();
        let content = "y".repeat(SEND_QUEUE_RENDER_BYTE_CAPACITY);
        assert!(matches!(
            queue.push(render(&content)),
            SendQueuePush::Queued
        ));
        queue.close();
        assert_eq!(queue.pop(), Some(render(&content)));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn overflow_reports_an_active_send_and_clears_it_on_finish() {
        let queue = CoalescingSendQueue::new();
        assert!(matches!(
            queue.push(render("sending")),
            SendQueuePush::Queued
        ));
        let before_pop = Instant::now();
        assert_eq!(queue.pop(), Some(render("sending")));
        let after_pop = Instant::now();
        for _ in 0..SEND_QUEUE_CONTROL_CAPACITY {
            assert!(matches!(queue.push(render("x")), SendQueuePush::Queued));
        }
        let details = overflow(&queue, render("rejected"));
        let active = details.in_flight.unwrap();
        assert_eq!(active.kind, "Render");
        assert_eq!(active.render_bytes, 7);
        assert!((before_pop..=after_pop).contains(&active.started));
        queue.finish_send();
        assert!(overflow(&queue, render("rejected")).in_flight.is_none());
    }

    #[test]
    fn slow_ipc_warnings_keep_suppressed_count_and_maximum() {
        let start = Instant::now();
        let mut warnings = SlowWarnings::default();
        assert_eq!(warnings.record(start, Duration::from_millis(99)), None);
        assert_eq!(
            warnings.record(start, Duration::from_millis(100)),
            Some((0, Duration::ZERO))
        );
        assert_eq!(
            warnings.record(
                start + Duration::from_millis(50),
                Duration::from_millis(250)
            ),
            None
        );
        assert_eq!(warnings.finish(), Some((1, Duration::from_millis(250))));
        assert_eq!(
            warnings.record(start + Duration::from_secs(1), Duration::from_millis(120)),
            Some((1, Duration::from_millis(250)))
        );
        assert_eq!(warnings.finish(), None);
    }

    /// The shutdown shape: the writer is popping while the router closes the queue under
    /// it. `pop` checks for queued messages before it checks `closed`, which is the only
    /// reason a message queued before the close cannot be lost to it.
    #[test]
    fn a_close_racing_a_pop_still_drains_everything_queued() {
        const QUEUED: usize = SEND_QUEUE_CONTROL_CAPACITY;
        let queue = Arc::new(CoalescingSendQueue::new());
        for i in 0..QUEUED {
            assert!(matches!(
                queue.push(control(&i.to_string())),
                SendQueuePush::Queued
            ));
        }
        let popper = {
            let queue = queue.clone();
            std::thread::spawn(move || {
                let mut got = Vec::new();
                while let Some(msg) = queue.pop() {
                    got.push(msg);
                }
                got
            })
        };
        queue.close();
        let expected: Vec<ServerToClientMsg> =
            (0..QUEUED).map(|i| control(&i.to_string())).collect();
        assert_eq!(popper.join().unwrap(), expected);
    }

    fn wake_blocked_pop(wake: impl FnOnce(&CoalescingSendQueue)) -> Option<ServerToClientMsg> {
        let queue = Arc::new(CoalescingSendQueue::new());
        let (waiting, entered) = std::sync::mpsc::channel();
        let (sent, result) = std::sync::mpsc::channel();
        queue.state.lock().unwrap().before_wait = Some(waiting);
        let popper = {
            let queue = queue.clone();
            std::thread::spawn(move || sent.send(queue.pop()).unwrap())
        };
        // The popper signals under the queue lock. Push and close can only
        // take that lock once the condition variable has begun waiting.
        entered
            .recv_timeout(AMPLE_TIMEOUT)
            .expect("pop never waited");
        wake(&queue);
        let message = result.recv_timeout(AMPLE_TIMEOUT).expect("pop never woke");
        popper.join().unwrap();
        message
    }

    #[test]
    fn blocking_pop_wakes_on_push() {
        let popped = wake_blocked_pop(|queue| {
            queue.push(render("wake up"));
        });
        assert_eq!(popped, Some(render("wake up")));
    }

    #[test]
    fn closing_an_empty_queue_ends_a_pop_that_was_already_waiting() {
        assert_eq!(wake_blocked_pop(CoalescingSendQueue::close), None);
    }

    #[test]
    fn push_after_close_is_dropped() {
        // late sends after the writer is gone pretend to succeed so senders
        // don't error, but nothing is queued
        let queue = CoalescingSendQueue::new();
        queue.close();
        assert!(matches!(queue.push(control("late")), SendQueuePush::Queued));
        assert!(matches!(queue.push(render("late")), SendQueuePush::Queued));
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn pane_renders_coalesce_per_pane() {
        let queue = CoalescingSendQueue::new();
        let pane_a = DataPaneId::Terminal(TerminalId::new(1));
        let pane_b = DataPaneId::Terminal(TerminalId::new(2));
        assert!(matches!(
            queue.push(pane_render(pane_a, "a1")),
            SendQueuePush::Queued
        ));
        assert!(matches!(
            queue.push(pane_render(pane_b, "b1")),
            SendQueuePush::Queued
        ));
        assert!(matches!(
            queue.push(pane_render(pane_a, "a2")),
            SendQueuePush::CoalescedRender
        ));
        assert_eq!(queue.len(), 2);
        queue.close();
        assert_eq!(queue.pop(), Some(pane_render(pane_a, "a2")));
        assert_eq!(queue.pop(), Some(pane_render(pane_b, "b1")));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn initial_and_scrollback_pane_renders_replace_older_pending_viewports() {
        // initial snapshots and scrollback responses are one-offs, not a stream
        // of repaints - they take the FIFO path, so they precede coalesced
        // updates for the same pane
        let queue = CoalescingSendQueue::new();
        let pane = DataPaneId::Terminal(TerminalId::new(1));
        let initial = ServerToClientMsg::PaneRenderUpdate {
            pane_id: pane,
            viewport: vec!["initial".to_owned()],
            scrollback: None,
            is_initial: true,
        };
        let with_scrollback = ServerToClientMsg::PaneRenderUpdate {
            pane_id: pane,
            viewport: vec!["current".to_owned()],
            scrollback: Some(vec!["older".to_owned()]),
            is_initial: false,
        };
        assert!(matches!(
            queue.push(pane_render(pane, "coalesced")),
            SendQueuePush::Queued
        ));
        assert!(matches!(queue.push(initial.clone()), SendQueuePush::Queued));
        assert_eq!(queue.len(), 1);
        assert!(matches!(
            queue.push(pane_render(pane, "before scrollback")),
            SendQueuePush::Queued
        ));
        assert!(matches!(
            queue.push(with_scrollback.clone()),
            SendQueuePush::Queued
        ));
        assert_eq!(queue.len(), 2);
        assert!(matches!(
            queue.push(pane_render(pane, "latest")),
            SendQueuePush::Queued
        ));
        queue.close();
        assert_eq!(queue.pop(), Some(initial));
        assert_eq!(queue.pop(), Some(with_scrollback));
        assert_eq!(queue.pop(), Some(pane_render(pane, "latest")));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn ordered_messages_precede_replaceable_pane_snapshots() {
        let queue = CoalescingSendQueue::new();
        let pane = DataPaneId::Plugin(yinz_types::internal_ids::PluginId::new(7));
        assert!(matches!(queue.push(render("full")), SendQueuePush::Queued));
        assert!(matches!(
            queue.push(pane_render(pane, "pane")),
            SendQueuePush::Queued
        ));
        assert!(matches!(queue.push(control("ctl")), SendQueuePush::Queued));
        queue.close();
        assert_eq!(queue.pop(), Some(render("full")));
        assert_eq!(queue.pop(), Some(control("ctl")));
        assert_eq!(queue.pop(), Some(pane_render(pane, "pane")));
        assert_eq!(queue.pop(), None);
    }

    // ---- property-based tests (hegel) ----

    use hegel::generators;

    /// Small pane pool on purpose: coalescing only shows up when the same pane
    /// keeps rendering.
    #[hegel::composite]
    fn any_data_pane_id(tc: &hegel::TestCase) -> DataPaneId {
        let n = tc.draw(generators::integers::<u32>().max_value(2));
        if tc.draw(generators::booleans()) {
            DataPaneId::Terminal(yinz_types::internal_ids::TerminalId::new(n))
        } else {
            DataPaneId::Plugin(yinz_types::internal_ids::PluginId::new(n))
        }
    }

    struct QueueModel {
        real: CoalescingSendQueue,
        control: VecDeque<ServerToClientMsg>,
        pane_renders: BTreeMap<DataPaneId, ServerToClientMsg>,
        closed: bool,
        seq: u32,
    }

    impl QueueModel {
        fn new() -> Self {
            QueueModel {
                real: CoalescingSendQueue::new(),
                control: VecDeque::new(),
                pane_renders: BTreeMap::new(),
                closed: false,
                seq: 0,
            }
        }
        fn next_seq(&mut self) -> String {
            self.seq += 1;
            self.seq.to_string()
        }
        fn render_bytes(&self) -> usize {
            self.control
                .iter()
                .map(|msg| match msg {
                    ServerToClientMsg::Render { content } => content.capacity(),
                    _ => 0,
                })
                .sum()
        }
    }

    #[hegel::state_machine]
    impl QueueModel {
        /// What the model says the control FIFO does with `msg`, and the check against the
        /// real queue. Shared by every message that takes the FIFO path.
        fn push_fifo(&mut self, msg: ServerToClientMsg) {
            let render_bytes = match &msg {
                ServerToClientMsg::Render { content } => content.capacity(),
                _ => 0,
            };
            let outcome = self.real.push(msg.clone());
            if self.closed {
                assert!(matches!(outcome, SendQueuePush::Queued));
            } else if self.control.len() >= SEND_QUEUE_CONTROL_CAPACITY
                || self.render_bytes() + render_bytes > SEND_QUEUE_RENDER_BYTE_CAPACITY
            {
                assert!(matches!(outcome, SendQueuePush::ControlQueueFull(_)));
            } else {
                assert!(matches!(outcome, SendQueuePush::Queued));
                if let ServerToClientMsg::PaneRenderUpdate { pane_id, .. } = &msg {
                    self.pane_renders.remove(pane_id);
                }
                self.control.push_back(msg);
            }
        }

        #[rule]
        fn push_control(&mut self, _tc: hegel::TestCase) {
            let msg = control(&self.next_seq());
            self.push_fifo(msg);
        }

        #[rule]
        fn push_full_render(&mut self, tc: hegel::TestCase) {
            let repeats = tc.draw(
                generators::integers::<usize>().max_value(SEND_QUEUE_RENDER_BYTE_CAPACITY + 1),
            );
            let msg = render(&self.next_seq().repeat(repeats));
            self.push_fifo(msg);
        }

        #[rule]
        fn push_pane_render(&mut self, tc: hegel::TestCase) {
            let pane_id = tc.draw(any_data_pane_id());
            let msg = pane_render(pane_id, &self.next_seq());
            let outcome = self.real.push(msg.clone());
            if self.closed {
                assert!(matches!(outcome, SendQueuePush::Queued));
            } else {
                assert_eq!(
                    matches!(outcome, SendQueuePush::CoalescedRender),
                    self.pane_renders.contains_key(&pane_id),
                );
                self.pane_renders.insert(pane_id, msg);
            }
        }

        #[rule]
        fn push_initial_pane_render(&mut self, tc: hegel::TestCase) {
            // initial snapshots take the FIFO path like any control message
            let pane_id = tc.draw(any_data_pane_id());
            let msg = ServerToClientMsg::PaneRenderUpdate {
                pane_id,
                viewport: vec![self.next_seq()],
                scrollback: None,
                is_initial: true,
            };
            self.push_fifo(msg);
        }

        #[rule]
        fn push_scrollback_pane_render(&mut self, tc: hegel::TestCase) {
            // the other of `slot_for`'s two negative conditions: an update carrying
            // scrollback is never coalesced away, so it takes the FIFO path too
            let pane_id = tc.draw(any_data_pane_id());
            let seq = self.next_seq();
            let msg = ServerToClientMsg::PaneRenderUpdate {
                pane_id,
                viewport: vec![seq.clone()],
                scrollback: Some(vec![seq]),
                is_initial: false,
            };
            self.push_fifo(msg);
        }

        #[rule]
        fn pop(&mut self, tc: hegel::TestCase) {
            let model_has_message = !self.control.is_empty() || !self.pane_renders.is_empty();
            // pop blocks on an open empty queue; only pop when it can't block
            tc.assume(model_has_message || self.closed);
            let expected = if let Some(msg) = self.control.pop_front() {
                Some(msg)
            } else if let Some((_, msg)) = self.pane_renders.pop_first() {
                Some(msg)
            } else {
                None
            };
            assert_eq!(self.real.pop(), expected);
        }

        #[rule]
        fn close(&mut self, _tc: hegel::TestCase) {
            self.real.close();
            self.closed = true;
        }

        #[invariant]
        fn depth_agrees_with_the_model(&self, _: hegel::TestCase) {
            assert_eq!(
                self.real.render_backlog().queued_renders,
                if self.closed {
                    0
                } else {
                    self.control
                        .iter()
                        .filter(|message| matches!(message, ServerToClientMsg::Render { .. }))
                        .count()
                        + self.pane_renders.len()
                },
            );
            assert_eq!(
                self.real.len(),
                self.control.len() + self.pane_renders.len(),
            );
            assert_eq!(
                self.real.state.lock().unwrap().render_bytes,
                self.render_bytes(),
            );
        }
    }

    #[hegel::test]
    fn queue_agrees_with_a_sequential_model(tc: hegel::TestCase) {
        hegel::stateful::run(QueueModel::new(), tc);
    }
}

/// The wait that keeps a queued `Exit` from dying with the process.
///
/// `send_to_client` only queues; a detached writer thread does the write. Every
/// server shutdown path sends clients an `Exit` and then returns from `main`, so
/// without a wait in between the client can see a bare hangup instead of being
/// told why the session ended — which is exactly what "Received empty unknown
/// from server" was.
mod client_writer_flush {
    use super::super::{ClientSender, LiveWriters};
    use interprocess::local_socket::{prelude::*, ListenerOptions};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use {
        yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason,
        yinz_ipc::ipc::IpcReceiverWithContext, yinz_ipc::ipc::IpcRecv,
        yinz_ipc::ipc::IpcSenderWithContext, yinz_ipc::ipc::ServerToClientMsg,
    };

    pub(super) fn socket_pair() -> (
        tempfile::TempDir,
        interprocess::local_socket::Stream,
        interprocess::local_socket::Stream,
    ) {
        use interprocess::local_socket::{GenericFilePath, Stream as LocalSocketStream};
        let dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let path = dir.path().join("flush-test.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .expect("bind failed");
        let client =
            LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .expect("connect failed");
        let server = listener.incoming().next().unwrap().expect("accept failed");
        (dir, server, client)
    }

    /// The largest frame a chunked viewer can be sent, in its generation-tagged envelope,
    /// passes the production IPC bound. The queue's test cap is bypassed: only the
    /// envelope limit is under test here.
    #[test]
    fn native_render_frame_envelope_with_max_portable_media_fits_ipc_limit() {
        use yinz_runtime::native_media::PORTABLE_FRAME_MEDIA_BYTES;
        use yinz_types::render_negotiation::{AttachmentGeneration, Decision, Offer, Request};
        use yinz_types::structured_render::{decode, FrameBuilder, GraphicsRecord, WireCell};
        let owner = AttachmentGeneration([7; 16]);
        let (_dir, server, peer) = socket_pair();
        let mut incoming = IpcReceiverWithContext::<ClientToServerMsg>::new(server);
        incoming.bind_server_attachment(owner).unwrap();
        incoming
            .set_recv_timeout(Some(super::AMPLE_TIMEOUT))
            .unwrap();
        let mut tx = incoming.get_sender::<ServerToClientMsg>().unwrap();
        let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
        rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
        let mut reverse = rx.get_sender::<ClientToServerMsg>().unwrap();
        tx.send_server_msg(ServerToClientMsg::Connected {
            native_render_revision: Some(1),
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            signal_quit: false,
            window_visibility: false,
            update_protocol: 0,
            server_version: String::new(),
            server_host: String::new(),
        })
        .unwrap();
        assert!(matches!(
            rx.recv_native_server_msg(None),
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _)
        ));
        let offer = Offer::reader(None);
        reverse
            .send_client_msg(ClientToServerMsg::NativeRenderRequest(Request::Offer(
                offer.clone(),
            )))
            .unwrap();
        assert!(matches!(
            incoming.recv_attachment_request(None).unwrap(),
            IpcRecv::Msg(ClientToServerMsg::NativeRenderRequest(Request::Offer(_)), _)
        ));
        let agreement = offer.select(None).unwrap();
        tx.send_server_msg(ServerToClientMsg::NativeRenderResult(Decision::Selected(
            agreement,
        )))
        .unwrap();
        assert!(matches!(
            rx.recv_native_server_msg(None),
            IpcRecv::Msg(ServerToClientMsg::NativeRenderResult(_), _)
        ));
        // A full 120x40 repaint of wide-styled cells plus the whole media allowance.
        let (cols, rows) = (120u16, 40u16);
        let mut builder = FrameBuilder::new(cols, rows, 1);
        builder.set_full_repaint(true);
        let cell = WireCell {
            ch: 'x' as u32,
            ..WireCell::default()
        };
        for y in 0..rows {
            builder.push_row(y, 0, &vec![cell; cols as usize]);
        }
        builder.extend_graphics(&[GraphicsRecord::TransferChunk {
            transfer_id: u64::MAX,
            total: u32::MAX,
            offset: 0,
            data: vec![0xa5; PORTABLE_FRAME_MEDIA_BYTES],
        }]);
        let frame = builder.finish();
        let reader = std::thread::spawn(move || match rx.recv_native_server_msg(None) {
            IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => frame,
            IpcRecv::Msg(other, _) => panic!("expected the tagged frame, got {other:?}"),
            _ => panic!("the tagged frame did not arrive"),
        });
        tx.send_server_msg_observing(
            ServerToClientMsg::RenderFrame {
                frame: frame.clone(),
            },
            yinz_ipc::MAX_IPC_FRAME_LEN,
            || {},
            || {},
        )
        .unwrap();
        // The native receiver drops untagged frames once tags are required, so receiving
        // it proves the envelope carried this attachment's generation.
        let received = reader.join().unwrap();
        assert_eq!(received, frame);
        let view = decode(&received).unwrap();
        assert!(matches!(
            view.graphics().as_slice(),
            [GraphicsRecord::TransferChunk { data, .. }] if data.len() == PORTABLE_FRAME_MEDIA_BYTES
        ));
        // The envelope adds a few dozen bytes; the frame itself leaves wide headroom.
        assert!(
            frame.len() + 1024 <= yinz_ipc::MAX_IPC_FRAME_LEN / 4,
            "{} bytes",
            frame.len()
        );
    }

    #[test]
    fn ordinary_envelope_refusal_preserves_the_socket() {
        use super::super::CoalescingSendQueue;
        use std::os::fd::AsFd;
        let (_dir, server, peer) = socket_pair();
        let interprocess::local_socket::Stream::UdSocket(uds) = &server;
        let fd = uds.as_fd().try_clone_to_owned().unwrap();
        let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
        rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
        let mut reverse = rx.get_sender::<ClientToServerMsg>().unwrap();
        let tx = IpcSenderWithContext::new(server);
        let mut incoming = tx.get_receiver::<ClientToServerMsg>().unwrap();
        incoming
            .set_recv_timeout(Some(super::AMPLE_TIMEOUT))
            .unwrap();
        let queue = Arc::new(CoalescingSendQueue::new());
        let limit = 64;
        queue.push(ServerToClientMsg::Log {
            lines: vec!["x".repeat(limit)],
        });
        let next = ServerToClientMsg::Render {
            content: "still connected".into(),
        };
        queue.push(next.clone());
        let _writer = ClientSender::with_queue(
            crate::ClientId::new(1),
            tx,
            Arc::default(),
            fd,
            queue,
            limit,
        )
        .unwrap();
        assert_eq!(rx.recv_server_msg().msg().unwrap().0, next);
        reverse
            .send_client_msg(ClientToServerMsg::ConnStatus)
            .unwrap();
        assert_eq!(
            incoming.recv_client_msg().msg().unwrap().0,
            ClientToServerMsg::ConnStatus
        );
    }

    #[test]
    fn render_negotiation_undeliverable_result_closes_the_attachment() {
        use super::super::CoalescingSendQueue;
        use std::os::fd::AsFd;
        use yinz_types::render_negotiation::Decision;
        let (_dir, server, peer) = socket_pair();
        let interprocess::local_socket::Stream::UdSocket(uds) = &server;
        let fd = uds.as_fd().try_clone_to_owned().unwrap();
        let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
        rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
        let queue = Arc::new(CoalescingSendQueue::new());
        let limit = 64;
        queue.push(ServerToClientMsg::NativeRenderResult(Decision::Rejected(
            "x".repeat(limit),
        )));
        queue.push(ServerToClientMsg::Render {
            content: "after decision".into(),
        });
        let _writer = ClientSender::with_queue(
            crate::ClientId::new(1),
            IpcSenderWithContext::new(server),
            Arc::default(),
            fd,
            queue,
            limit,
        )
        .unwrap();
        assert!(matches!(rx.recv_server_msg(), IpcRecv::Eof));
    }

    #[test]
    fn native_refusal_prefix_writer() {
        use super::super::{
            CoalescingSendQueue, SendQueuePush, SEND_QUEUE_RENDER_BYTE_CAPACITY as LIMIT,
        };
        use std::os::fd::AsFd;
        use yinz_types::structured_render::FrameBuilder;
        for (prefix, excess_capacity, envelope) in [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let (_dir, server, peer) = socket_pair();
            let interprocess::local_socket::Stream::UdSocket(uds) = &server;
            let fd = uds.as_fd().try_clone_to_owned().unwrap();
            let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
            rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
            let mut reverse = rx.get_sender::<ClientToServerMsg>().unwrap();
            let tx = IpcSenderWithContext::new(server);
            let mut incoming = tx.get_receiver::<ClientToServerMsg>().unwrap();
            incoming
                .set_recv_timeout(Some(super::AMPLE_TIMEOUT))
                .unwrap();
            let q = Arc::new(CoalescingSendQueue::new());
            let live = Arc::new(LiveWriters::default());
            let first = FrameBuilder::new(2, 1, 7).finish();
            let wire_limit = if envelope {
                first.len() + 5
            } else {
                yinz_ipc::MAX_IPC_FRAME_LEN
            };
            if prefix {
                // The payload's capacity can hit the queue limit while its encoded length is small.
                let mut at_limit = Vec::with_capacity(if envelope { first.len() } else { LIMIT });
                at_limit.extend_from_slice(&first);
                assert!(matches!(
                    q.push(ServerToClientMsg::RenderFrame { frame: at_limit }),
                    SendQueuePush::Queued
                ));
                // The envelope case queues its successor before the writer starts.
            }
            if envelope {
                let mut next = FrameBuilder::new(2, 1, 8).finish();
                next.push(0);
                assert!(matches!(
                    q.push(ServerToClientMsg::RenderFrame { frame: next }),
                    SendQueuePush::Queued
                ));

                assert!(matches!(
                    q.push(ServerToClientMsg::RenderFrame {
                        frame: FrameBuilder::new(2, 1, 9).finish()
                    }),
                    SendQueuePush::Queued
                ));
                assert!(matches!(
                    q.push(ServerToClientMsg::RenderFrame {
                        frame: Vec::with_capacity(LIMIT + 1)
                    }),
                    SendQueuePush::NativeSealed
                ));
                assert_eq!(q.state.lock().unwrap().drain.unwrap().0, 9);
            }
            let _writer = ClientSender::with_queue(
                crate::ClientId::new(1),
                tx,
                live.clone(),
                fd,
                q.clone(),
                wire_limit,
            )
            .unwrap();
            if prefix {
                assert!(
                    matches!(rx.recv_server_msg().msg(),Some((ServerToClientMsg::RenderFrame {frame},_)) if frame == first)
                );
            }
            if !envelope {
                let mut oversized = Vec::with_capacity(LIMIT + 1);
                oversized.resize(if excess_capacity { 1 } else { LIMIT + 1 }, 0);
                assert!(matches!(
                    q.push(ServerToClientMsg::RenderFrame { frame: oversized }),
                    SendQueuePush::NativeSealed
                ));
            }
            let Some((
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(reason),
                },
                _,
            )) = rx.recv_server_msg().msg()
            else {
                panic!("expected size refusal")
            };
            assert!(
                reason.contains(if envelope {
                    "protobuf envelope"
                } else {
                    "send queue limit"
                }),
                "{reason}"
            );
            assert!(matches!(rx.recv_server_msg(), IpcRecv::Eof));
            assert!(live.wait_until_drained(super::AMPLE_TIMEOUT));
            assert!(matches!(
                q.push(ServerToClientMsg::Render {
                    content: "late".into()
                }),
                SendQueuePush::NativeSealed
            ));
            assert_eq!(
                q.state.lock().unwrap().drain.unwrap().0,
                if prefix { 7 } else { 0 }
            );
            for message in [
                ClientToServerMsg::RenderFrameAck { seq: 7 },
                ClientToServerMsg::HostTerminalFocusChanged { focused: true },
                ClientToServerMsg::ClientExited,
            ] {
                reverse.send_client_msg(message.clone()).unwrap();
                assert_eq!(incoming.recv_client_msg().msg().unwrap().0, message);
            }
        }
    }

    #[test]
    fn render_negotiation_refusal_while_the_prefix_is_in_flight() {
        use super::super::{CoalescingSendQueue, RenderReady, SEND_QUEUE_RENDER_BYTE_CAPACITY};
        use std::os::fd::AsFd;
        use yinz_bus::os_input_output::ClientTransport;
        let (_dir, server, peer) = socket_pair();
        let interprocess::local_socket::Stream::UdSocket(uds) = &server;
        let fd = uds.as_fd().try_clone_to_owned().unwrap();
        let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
        rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
        let queue = Arc::new(CoalescingSendQueue::new());
        let mut os = super::make_server();
        let id = crate::ClientId::new(1);
        let first = yinz_types::structured_render::FrameBuilder::new(2, 1, 4).finish();
        queue.push(ServerToClientMsg::RenderFrame {
            frame: first.clone(),
        });
        let (popped, wait_pop) = std::sync::mpsc::channel();
        let (unblock, resume) = std::sync::mpsc::channel();
        let resume = std::sync::Mutex::new(resume);
        let gate: RenderReady = Arc::new(move || {
            popped.send(()).unwrap();
            resume
                .lock()
                .unwrap()
                .recv_timeout(super::AMPLE_TIMEOUT)
                .unwrap();
        });
        // pop() runs readiness work after publishing in_flight and before writing any bytes.
        queue.render_backlog_and_notify(1, Some(&gate));
        let writer = ClientSender::with_queue(
            id,
            IpcSenderWithContext::new(server),
            os.live_writers.clone(),
            fd,
            queue,
            yinz_ipc::MAX_IPC_FRAME_LEN,
        )
        .unwrap();
        os.write_client_senders().insert(id, writer);
        wait_pop.recv_timeout(super::AMPLE_TIMEOUT).unwrap();
        assert!(os
            .send_to_client(
                id,
                ServerToClientMsg::RenderFrame {
                    frame: Vec::with_capacity(SEND_QUEUE_RENDER_BYTE_CAPACITY + 1)
                }
            )
            .is_err());
        let (h, start) = os.native_drain(id).unwrap();
        assert_eq!(h, 4);
        assert!(!os.accept_native_ack(id, 4));
        unblock.send(()).unwrap();
        assert!(
            matches!(rx.recv_server_msg().msg(),Some((ServerToClientMsg::RenderFrame {frame},_)) if frame==first)
        );
        assert!(matches!(
            rx.recv_server_msg().msg(),
            Some((
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(_)
                },
                _
            ))
        ));
        assert!(matches!(rx.recv_server_msg(), IpcRecv::Eof));
        assert!(os.live_writers.wait_until_drained(super::AMPLE_TIMEOUT));
        assert!(!os.accept_native_ack(id, 5));
        assert!(os.accept_native_ack(id, h));
        let progress = os.native_drain(id).unwrap().1;
        assert!(progress > start);
        // An exact duplicate is accepted without refreshing drain progress.
        assert!(os.accept_native_ack(id, h));
        assert_eq!(os.native_drain(id).unwrap().1, progress);
        assert!(!os.abort_native_drain(id, Some(start)));
        assert!(os.accept_native_ack(id, 3));
        assert_eq!(os.native_drain(id).unwrap().1, progress);
        assert!(os.abort_native_drain(id, Some(progress)));
        os.remove_client(id).unwrap();
        assert!(os.native_drain(id).is_none());
    }

    #[test]
    fn render_negotiation_native_ack_gate_bounds_live_acks() {
        use std::os::fd::AsFd;
        use yinz_bus::os_input_output::ClientTransport;
        let (_dir, server, peer) = socket_pair();
        let interprocess::local_socket::Stream::UdSocket(uds) = &server;
        let fd = uds.as_fd().try_clone_to_owned().unwrap();
        let mut rx = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
        rx.set_recv_timeout(Some(super::AMPLE_TIMEOUT)).unwrap();
        let mut os = super::make_server();
        let id = crate::ClientId::new(1);
        let writer = ClientSender::new(
            id,
            IpcSenderWithContext::new(server),
            os.live_writers.clone(),
            fd,
        )
        .unwrap();
        os.write_client_senders().insert(id, writer);
        for seq in [1, 2] {
            let frame = yinz_types::structured_render::FrameBuilder::new(2, 1, seq).finish();
            os.send_to_client(
                id,
                ServerToClientMsg::RenderFrame {
                    frame: frame.clone(),
                },
            )
            .unwrap();
            assert!(matches!(
                rx.recv_server_msg().msg(),
                Some((ServerToClientMsg::RenderFrame { frame: written }, _)) if written == frame
            ));
        }
        // Both frames reached the peer, so the writable prefix covers them.
        assert!(os.native_drain(id).is_none());
        // Above the last emitted frame: rejected before it can reach the screen.
        assert!(!os.accept_native_ack(id, 3));
        // Advancing, duplicate and stale ACKs are accepted; the screen ignores the latter two.
        for seq in [2, 2, 1] {
            assert!(os.accept_native_ack(id, seq));
        }
        assert!(!os.accept_native_ack(crate::ClientId::new(2), 1));
        os.remove_client(id).unwrap();
        assert!(!os.accept_native_ack(id, 1));
    }

    #[test]
    fn a_queued_exit_reaches_the_socket_before_the_wait_returns() {
        let (_guard, server_end, client_end) = socket_pair();
        let live_writers = Arc::new(LiveWriters::default());
        let server_fd = {
            use std::os::fd::AsFd;
            match &server_end {
                interprocess::local_socket::Stream::UdSocket(uds) => {
                    uds.as_fd().try_clone_to_owned().expect("dup failed")
                },
            }
        };
        let sender = ClientSender::new(
            crate::ClientId::new(1),
            IpcSenderWithContext::<ServerToClientMsg>::new(server_end),
            live_writers.clone(),
            server_fd,
        )
        .unwrap();

        // What every break in the server main loop does on its way out.
        crate::os_input_output::finish_enqueue(
            crate::ClientId::new(1),
            sender.queue.push_deferred(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }),
        )
        .expect("queueing the exit failed");
        sender.close();

        assert!(
            live_writers.wait_until_drained(Duration::from_secs(5)),
            "the writer should finish draining well inside the deadline"
        );

        // Only now would the process exit. The bytes must already be there: the read is
        // given almost no time, so a writer that was still flushing would show up as Idle
        // rather than being quietly waited for.
        let mut receiver: IpcReceiverWithContext<ServerToClientMsg> =
            IpcReceiverWithContext::new(client_end);
        receiver
            .set_recv_timeout(Some(Duration::from_millis(1)))
            .expect("setting a receive timeout failed");
        match receiver.recv_server_msg() {
            IpcRecv::Msg(
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                },
                _,
            ) => {},
            other => panic!(
                "the client should have been told why the session ended, got {:?}",
                match other {
                    IpcRecv::Msg(msg, _) => format!("{msg:?}"),
                    IpcRecv::Eof => "a hangup".to_string(),
                    IpcRecv::Malformed => "a malformed message".to_string(),
                    IpcRecv::Idle => "nothing".to_string(),
                }
            ),
        }
    }

    #[test]
    fn failed_send_clears_in_flight_state() {
        use std::os::fd::AsFd;
        let (_guard, server_end, client_end) = socket_pair();
        let server_fd = match &server_end {
            interprocess::local_socket::Stream::UdSocket(uds) => {
                uds.as_fd().try_clone_to_owned().expect("dup failed")
            },
        };
        let live_writers = Arc::new(LiveWriters::default());
        let sender = ClientSender::new(
            crate::ClientId::new(1),
            IpcSenderWithContext::<ServerToClientMsg>::new(server_end),
            live_writers.clone(),
            server_fd,
        )
        .unwrap();
        let queue = sender.queue.clone();
        drop(client_end);
        crate::os_input_output::finish_enqueue(
            crate::ClientId::new(1),
            sender.queue.push_deferred(ServerToClientMsg::Render {
                content: "x".to_owned(),
            }),
        )
        .unwrap();
        sender.close();
        assert!(live_writers.wait_until_drained(Duration::from_secs(5)));
        assert!(queue.state.lock().unwrap().in_flight.is_none());
    }

    /// The other half of the ordering: the wait does not report drained while a writer still
    /// has bytes it could not put on the socket. The client here has stopped reading with its
    /// receive buffer full, so the writer blocks on the `Exit`; only once the client drains
    /// its side does the writer finish, and only then does the wait return.
    #[test]
    fn the_wait_does_not_return_while_a_writer_is_still_blocked_on_the_socket() {
        use std::io::{Read, Write};
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;

        let (_guard, server_end, client_end) = socket_pair();
        let dup = |stream: &interprocess::local_socket::Stream| match stream {
            interprocess::local_socket::Stream::UdSocket(uds) => {
                uds.as_fd().try_clone_to_owned().expect("dup failed")
            },
        };
        let server_fd = dup(&server_end);
        let client_fd = dup(&client_end);

        // Fill the socket from the server side until it will take no more. Non-blocking
        // mode is a property of the open file, so it is put back before the writer thread
        // shares it.
        let mut filler = UnixStream::from(server_fd.try_clone().expect("dup failed"));
        filler
            .set_nonblocking(true)
            .expect("set_nonblocking failed");
        let junk = [0u8; 4096];
        let mut junk_len = 0usize;
        loop {
            match filler.write(&junk) {
                Ok(n) => junk_len += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("filling the socket failed: {e}"),
            }
        }
        filler
            .set_nonblocking(false)
            .expect("set_nonblocking failed");
        assert!(junk_len > 0, "precondition: the socket took some bytes");

        let live_writers = Arc::new(LiveWriters::default());
        let sender = ClientSender::new(
            crate::ClientId::new(1),
            IpcSenderWithContext::<ServerToClientMsg>::new(server_end),
            live_writers.clone(),
            server_fd,
        )
        .unwrap();
        crate::os_input_output::finish_enqueue(
            crate::ClientId::new(1),
            sender.queue.push_deferred(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            }),
        )
        .expect("queueing the exit failed");
        sender.close();

        assert!(
            !live_writers.wait_until_drained(Duration::from_millis(200)),
            "the wait returned while the writer was still blocked behind a full socket"
        );

        // The client catches up, which unblocks the writer.
        let mut drainer = UnixStream::from(client_fd);
        let mut sink = vec![0u8; junk_len];
        drainer
            .read_exact(&mut sink)
            .expect("draining the junk failed");
        assert!(
            live_writers.wait_until_drained(Duration::from_secs(5)),
            "the writer should finish once the client reads"
        );

        let mut receiver: IpcReceiverWithContext<ServerToClientMsg> =
            IpcReceiverWithContext::new(client_end);
        receiver
            .set_recv_timeout(Some(Duration::from_millis(1)))
            .expect("setting a receive timeout failed");
        assert!(
            matches!(
                receiver.recv_server_msg(),
                IpcRecv::Msg(
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Normal,
                    },
                    _,
                )
            ),
            "the exit should be on the socket once the wait returns"
        );
    }

    #[test]
    fn waiting_gives_up_rather_than_holding_the_process_open() {
        let live_writers = LiveWriters::default();
        // A writer that never finishes - a client whose socket buffer is full
        // and which has stopped reading looks exactly like this.
        live_writers.register();
        let started = std::time::Instant::now();
        assert!(
            !live_writers.wait_until_drained(Duration::from_millis(50)),
            "an undrained writer should be reported as such"
        );
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(50),
            "the wait returned after {waited:?}, before its 50ms deadline"
        );
        // Generous: the assertion is "bounded at all".
        assert!(
            waited < Duration::from_secs(2),
            "the wait must be bounded, it took {waited:?}"
        );
    }

    #[test]
    fn draining_is_reported_once_every_writer_is_done() {
        let live_writers = LiveWriters::default();
        assert!(
            live_writers.wait_until_drained(Duration::from_millis(50)),
            "no writers means nothing to wait for"
        );
        live_writers.register();
        live_writers.register();
        live_writers.deregister();
        assert!(
            !live_writers.wait_until_drained(Duration::from_millis(50)),
            "one writer is still going"
        );
        live_writers.deregister();
        assert!(
            live_writers.wait_until_drained(Duration::from_millis(50)),
            "both writers are done"
        );
    }

    /// The router thread must not outlive the client the server has removed.
    ///
    /// `remove_client` drops the `ClientSender`, which retires the write half.
    /// The read half is a `dup` of the same socket held by the router thread,
    /// blocked in `recv_client_msg` with no deadline and leaving only on EOF —
    /// and nothing produced that EOF for a peer that connected and then kept
    /// its descriptor open. Each one stranded a router thread and an open
    /// socket for the life of the process; one server here reached 65,538 of
    /// them, at which point its listen backlog was permanently full and a
    /// `connect` to it never returned, hanging every yinz command on the
    /// machine.
    ///
    /// `shutdown(2)` acts on the socket rather than the descriptor, so this
    /// reaches the router's `dup` — which is the whole point, since the server
    /// has no handle on that thread to interrupt any other way.
    #[test]
    fn shutting_a_client_down_unblocks_the_router_reading_it() {
        let (_guard, server_end, client_end) = socket_pair();
        let live_writers = Arc::new(LiveWriters::default());
        let server_fd = {
            use std::os::fd::AsFd;
            match &server_end {
                interprocess::local_socket::Stream::UdSocket(uds) => {
                    uds.as_fd().try_clone_to_owned().expect("dup failed")
                },
            }
        };
        // Exactly how `new_client` wires a connection up: the receiver owns the
        // stream and the sender is a clone of it.
        let mut receiver: IpcReceiverWithContext<ClientToServerMsg> =
            IpcReceiverWithContext::new(server_end);
        let sender = ClientSender::new(
            crate::ClientId::new(1),
            receiver.get_sender().unwrap(),
            live_writers.clone(),
            server_fd,
        )
        .unwrap();

        // The client is deliberately kept alive for the whole test: a peer that
        // hangs up would produce the EOF on its own, which is the case that
        // already worked.
        let (blocked, is_blocked) = std::sync::mpsc::channel();
        let (read_ended, read_outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            blocked.send(()).expect("nobody waiting for the router");
            let _ = read_ended.send(receiver.recv_client_msg());
        });
        is_blocked.recv().expect("the router thread never started");

        sender.shutdown_reads();

        // Bounded here rather than by nextest's kill: a router that never woke is the
        // regression this test exists for, and it must fail by name rather than read as
        // contention.
        let outcome = read_outcome
            .recv_timeout(Duration::from_secs(5))
            .expect("the router's read never ended after the shutdown");
        let described = match outcome {
            IpcRecv::Eof => "Eof",
            IpcRecv::Idle => "Idle",
            IpcRecv::Malformed => "Malformed",
            IpcRecv::Msg(..) => "Msg",
        };
        assert_eq!(
            described, "Eof",
            "shutting the read half down should end the router's read as a hangup"
        );
        drop(client_end);
    }

    /// The other way a router can be freed of a peer that will never hang up:
    /// a read deadline, applied by the router until the first message arrives,
    /// so that a connection which never speaks does not hold its slot forever.
    #[test]
    fn a_silent_peer_reads_as_idle_once_the_deadline_passes() {
        let (_guard, server_end, client_end) = socket_pair();
        let mut receiver: IpcReceiverWithContext<ClientToServerMsg> =
            IpcReceiverWithContext::new(server_end);
        let deadline = Duration::from_millis(50);
        receiver
            .set_recv_timeout(Some(deadline))
            .expect("setting a receive timeout failed");

        // The client is kept alive and silent for the whole read: a hangup
        // would be EOF, which is the case that already worked.
        let started_at = Instant::now();
        let outcome = receiver.recv_client_msg();
        let waited = started_at.elapsed();

        assert!(
            matches!(outcome, IpcRecv::Idle),
            "a read that ran out of time should be Idle, not a hangup or a bad frame"
        );
        assert!(
            waited >= deadline,
            "the read returned after {waited:?}, before its {deadline:?} deadline"
        );
        // Generous: the assertion is "bounded at all".
        assert!(
            waited < deadline * 40,
            "the read should have given up near its {deadline:?} deadline, but took {waited:?}"
        );
        drop(client_end);
    }

    /// Lifting the deadline is what keeps it from ever cutting a real client's
    /// frame short: once it is cleared, a message sent later than the old
    /// deadline still arrives whole.
    #[test]
    fn a_lifted_deadline_no_longer_bounds_the_read() {
        let (_guard, server_end, client_end) = socket_pair();
        let mut receiver: IpcReceiverWithContext<ClientToServerMsg> =
            IpcReceiverWithContext::new(server_end);
        let deadline = Duration::from_millis(20);
        receiver
            .set_recv_timeout(Some(deadline))
            .expect("setting a receive timeout failed");
        receiver
            .set_recv_timeout(None)
            .expect("clearing the receive timeout failed");

        let writer = std::thread::spawn(move || {
            std::thread::sleep(deadline * 5);
            let mut sender: IpcSenderWithContext<ClientToServerMsg> =
                IpcSenderWithContext::new(client_end);
            sender
                .send_client_msg(ClientToServerMsg::ConnStatus)
                .expect("send failed");
            sender
        });

        let outcome = receiver.recv_client_msg();
        assert!(
            matches!(outcome, IpcRecv::Msg(ClientToServerMsg::ConnStatus, _)),
            "a message sent after the lifted deadline should still arrive"
        );
        drop(writer.join().expect("the writer thread panicked"));
    }
}

#[test]
fn server_termios_argument_distinguishes_defaults_and_invalid_json() {
    use nix::sys::termios::{self, InputFlags, LocalFlags, SetArg};
    use yinz_runtime::termios::WireTermios;

    assert!(get_server_os_input_from_termios_arg(None).is_ok());
    assert!(get_server_os_input_from_termios_arg(Some("null"))
        .unwrap()
        .pty_backend
        .configured_termios()
        .is_none());

    // A real snapshot, with flags no default pty has, and the backend must carry it: this
    // is the client's terminal settings reaching every local pane.
    let reference = nix::pty::openpty(None, None).unwrap();
    let mut distinctive = termios::tcgetattr(&reference.slave).unwrap();
    distinctive.input_flags.insert(InputFlags::ICRNL);
    distinctive.local_flags.remove(LocalFlags::ECHO);
    distinctive.local_flags.insert(LocalFlags::ICANON);
    termios::tcsetattr(&reference.slave, SetArg::TCSANOW, &distinctive).unwrap();
    let snapshot = WireTermios::from_termios(&termios::tcgetattr(&reference.slave).unwrap());
    let json = serde_json::to_string(&Some(snapshot.clone())).unwrap();
    assert_eq!(
        get_server_os_input_from_termios_arg(Some(&json))
            .unwrap()
            .pty_backend
            .configured_termios(),
        Some(snapshot)
    );

    for json in ["broken", "{}", "42"] {
        let error = get_server_os_input_from_termios_arg(Some(json))
            .err()
            .unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("invalid --server-termios"));
    }
}

#[test]
fn quality_pass_editor_executable_path_preserves_spaces() {
    let directory = tempfile::tempdir().unwrap();
    let editor = directory.path().join("my editor");
    yinz_test_support::write_warm_script(&editor, "printf '%s\\n' \"$@\"\n");
    let file = directory.path().join("my note.md");
    let payload = yinz_types::input::command::OpenFilePayload::new(file.clone(), None, None);

    let command = build_command(TerminalAction::OpenFile(payload), Some(editor.clone())).unwrap();

    assert_eq!(command.command, editor);
    assert_eq!(command.args, vec![file.to_str().unwrap()]);
    let output = Command::new(&command.command)
        .args(&command.args)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\n", file.display())
    );
}

#[test]
fn note_file_editor_precedence_and_arguments_use_executable_stubs() {
    const CHILD: &str = "YINZ_TEST_NOTE_EDITOR_PRECEDENCE";
    const NAME: &str = "os_input_output::os_input_output_tests::note_file_editor_precedence_and_arguments_use_executable_stubs";
    if env::var_os(CHILD).is_none() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["configured", "editor", "visual", "vi"] {
            yinz_test_support::write_warm_script(
                &directory.path().join(name),
                "printf '%s\\n' \"$0\" \"$@\"\n",
            );
        }
        for level in ["configured", "editor", "visual", "vi"] {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args(["--exact", NAME])
                .env(CHILD, level)
                .env("PATH", directory.path())
                .env("YINZ_DISABLE_PTY_HOST", "1")
                .env_remove("EDITOR")
                .env_remove("VISUAL");
            if level != "vi" {
                command.env("VISUAL", "visual --visual-arg");
            }
            if matches!(level, "configured" | "editor") {
                command.env("EDITOR", "editor --editor-arg");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{level}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        return;
    }
    let level = env::var(CHILD).unwrap();
    let payload =
        yinz_types::input::command::OpenFilePayload::new("/tmp/note.md".into(), None, None);
    let configured = (level == "configured").then(|| PathBuf::from("configured --configured-arg"));
    let mut saved = yinz_bus::session_layout_metadata::SessionLayoutMetadata::default();
    saved.update_default_editor(&configured);
    let (program, args) = editor_program_and_args(saved.default_editor.unwrap());
    let command = build_command(TerminalAction::OpenFile(payload), configured).unwrap();
    assert_eq!(program, command.command);
    let (file, editor_args) = command.args.split_last().expect("file argument");
    assert_eq!(args, editor_args);
    assert_eq!(command.command, PathBuf::from(&level));
    assert_eq!(file, "/tmp/note.md");
    assert_eq!(command.args.len(), if level == "vi" { 1 } else { 2 });
    if level != "vi" {
        assert_eq!(command.args[0], format!("--{level}-arg"));
    }
    let output = Command::new(&command.command)
        .args(&command.args)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("/tmp/note.md"));
}

#[test]
fn editor_paths_resolve_relative_cwd_once_against_the_server_directory() {
    use yinz_types::input::command::OpenFilePayload;

    let server_cwd = env::current_dir().unwrap();
    for cwd in [
        None,
        Some(PathBuf::from("work")),
        Some(server_cwd.join("work")),
    ] {
        for file in [
            PathBuf::from("note.md"),
            server_cwd.join("elsewhere/note.md"),
        ] {
            let expected_cwd = cwd.as_ref().map(|cwd| server_cwd.join(cwd));
            let expected_file = expected_cwd
                .as_ref()
                .map_or_else(|| file.clone(), |cwd| cwd.join(&file));
            let command = build_command(
                TerminalAction::OpenFile(OpenFilePayload::new(file, None, cwd.clone())),
                Some("/usr/bin/vi".into()),
            )
            .unwrap();

            assert_eq!(command.args, [expected_file.to_str().unwrap()]);
            assert_eq!(command.cwd, expected_cwd);
        }
    }
}

#[test]
fn editor_commands_preserve_configured_arguments_and_line_syntax() {
    use yinz_types::input::command::OpenFilePayload;

    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("my note.md");
    let file = file.to_str().unwrap();
    let helix_file = format!("{file}:42");
    for (editor, at_line) in [
        ("vim", vec!["+42", file]),
        ("nvim", vec!["+42", file]),
        ("emacs", vec!["+42", file]),
        ("nano", vec!["+42", file]),
        ("kak", vec!["+42", file]),
        ("hx", vec![helix_file.as_str()]),
        ("helix", vec![helix_file.as_str()]),
        ("unknown-editor", vec![file]),
    ] {
        for (line, file_args) in [(Some(42), at_line), (None, vec![file])] {
            let command = build_command(
                TerminalAction::OpenFile(OpenFilePayload::new(
                    "my note.md".into(),
                    line,
                    Some(directory.path().to_owned()),
                )),
                Some(format!("/usr/bin/{editor} --configured-arg another-arg").into()),
            )
            .unwrap();
            let mut expected = vec!["--configured-arg", "another-arg"];
            expected.extend(file_args);
            assert_eq!(command.command, PathBuf::from(format!("/usr/bin/{editor}")));
            assert_eq!(command.args, expected, "{editor}, line {line:?}");
            assert_eq!(command.cwd.as_deref(), Some(directory.path()));
            assert!(!command.hold_on_close);
            assert!(!command.hold_on_start);
        }
    }
}

/// A Bubblewrap launch that cannot be checked is refused, never run on the host, and the
/// refusal names the pane it belongs in.
#[test]
fn a_bubblewrap_launch_that_cannot_resolve_is_a_pane_start_failure() {
    let target = PaneTarget::Bubblewrap {
        root: "/repo".into(),
    };
    let no_directory = RunCommand {
        command: "claude".into(),
        target: target.clone(),
        ..Default::default()
    };
    let refused = make_server()
        .resolve_target(no_directory, None)
        .unwrap_err();
    let failed = resolve_failed(TerminalId::new(7), &target, refused);
    match failed.downcast_ref::<YinzError>() {
        Some(YinzError::PaneStartFailed {
            terminal_id,
            message,
        }) => {
            assert_eq!(*terminal_id, TerminalId::new(7));
            assert!(message.contains("Bubblewrap environment"), "{message}");
            assert!(message.contains("working directory"), "{message}");
        },
        other => panic!("expected a pane start failure, got {other:?}"),
    }

    // A program missing from the sandbox's PATH reads as any missing command does.
    let missing = resolve_failed(
        TerminalId::new(7),
        &target,
        YinzError::CommandNotFound {
            terminal_id: TerminalId::new(0),
            command: "claude".into(),
        }
        .into(),
    );
    assert!(matches!(
        missing.downcast_ref::<YinzError>(),
        Some(YinzError::CommandNotFound { terminal_id, command })
            if *terminal_id == TerminalId::new(7) && command == "claude"
    ));
}

#[test]
fn remote_codex_wrappers_keep_the_remote_executable() {
    let server = make_server();
    for with_env in [false, true] {
        let requested = RunCommand {
            target: PaneTarget::ssh("build-box").unwrap(),
            ..codex_command(with_env)
        };
        let (resolved, rerun, endpoint) = server.resolve_target(requested.clone(), None).unwrap();
        assert_eq!(resolved, requested);
        assert_eq!(rerun, requested);
        assert_eq!(endpoint.unwrap().host, "build-box");
    }
}

#[test]
fn opening_a_non_utf8_file_reports_an_error() {
    use std::os::unix::ffi::OsStringExt;
    use yinz_types::input::command::OpenFilePayload;

    let path = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/note-\xff".to_vec()));
    let payload = OpenFilePayload::new(path, None, None);
    let error = build_command(
        TerminalAction::OpenFile(payload),
        Some("/usr/bin/vi".into()),
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("editor file path is not valid UTF-8"));
}

#[test]
fn invalid_editor_paths_are_recoverable_pane_start_failures() {
    use std::os::unix::ffi::OsStringExt;
    use yinz_types::input::command::OpenFilePayload;

    let server = make_server();
    let action = TerminalAction::OpenFile(OpenFilePayload::new(
        std::ffi::OsString::from_vec(b"/tmp/note-\xff".to_vec()).into(),
        None,
        None,
    ));
    let error = server
        .spawn_terminal(
            action.clone(),
            Box::new(|_, _, _| panic!("invalid command must not start")),
            Some("/usr/bin/vi".into()),
        )
        .err()
        .unwrap();
    let Some(YinzError::PaneStartFailed {
        terminal_id,
        message,
    }) = error.downcast_ref()
    else {
        panic!("expected recoverable pane error, got {error:#}");
    };
    assert!(message.contains("not valid UTF-8"), "{message}");
    server.clear_terminal_id(*terminal_id).unwrap();

    let terminal_id = server.reserve_terminal_id().unwrap();
    let error = server
        .resolve_spawn(terminal_id, action, Some("/usr/bin/vi".into()), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.downcast_ref::<YinzError>(),
        Some(YinzError::PaneStartFailed { terminal_id: failed, .. }) if *failed == terminal_id));
    server.clear_terminal_id(terminal_id).unwrap();
}

#[test]
fn missing_agent_directory_is_a_recoverable_pane_start_failure() {
    let command = RunCommand {
        command: "claude".into(),
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind": "claude", "state": "Exited", "session_id": "saved",
                "cwd": "/nonexistent-yinz-resurrection-test"
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    let target = command.target.clone();
    let error = make_server().resolve_target(command, None).unwrap_err();
    let error = resolve_failed(TerminalId::new(7), &target, error);
    assert!(matches!(error.downcast_ref::<YinzError>(),
        Some(YinzError::PaneStartFailed { terminal_id, message })
        if *terminal_id == TerminalId::new(7)
            && message.contains("Cannot resume claude session saved")
            && message.contains("working directory does not exist")));
}

#[cfg(target_os = "linux")]
#[test]
fn detected_agent_theme_observes_an_agent_started_inside_a_shell() {
    let root = tempfile::tempdir().unwrap();
    let interpreter = root.path().join("python3");
    std::os::unix::fs::symlink("/bin/sh", &interpreter).unwrap();
    let script = root.path().join("claude");
    yinz_test_support::write_warm_script(&script, "if [ \"$1\" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi\nprintf READY\nread -r hold");
    let server = make_server();
    let command = RunCommand {
        command: "/bin/sh".into(),
        args: vec![
            "-mc".into(),
            "\"$1\" \"$2\"; :".into(),
            "--".into(),
            interpreter.to_string_lossy().into_owned(),
            script.to_string_lossy().into_owned(),
        ],
        cwd: Some(root.path().to_owned()),
        ..Default::default()
    };
    let (id, mut reader, child_pid) = server
        .spawn_terminal(
            TerminalAction::RunCommand(command),
            Box::new(|_, _, _| {}),
            None,
        )
        .unwrap();
    let ready = yinz_test_support::Watched::new(false);
    let observed = ready.clone();
    let reading = std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let mut received = Vec::new();
                let mut bytes = [0; 1024];
                loop {
                    let count = reader.read(&mut bytes).await.unwrap();
                    if count == 0 {
                        return;
                    }
                    received.extend_from_slice(&bytes[..count]);
                    if received.windows(5).any(|w| w == b"READY") {
                        *observed.lock() = true;
                        return;
                    }
                }
            });
    });
    ready.wait_until(
        "agent child owns the shell terminal",
        AMPLE_TIMEOUT,
        |ready| ready.then_some(()),
    );
    let child_pid = child_pid.unwrap();
    let foreground = ProcessId::try_from(server.pty_backend.tcgetpgrp(id).unwrap()).unwrap();
    assert_ne!(
        foreground, child_pid,
        "the detected agent must be a foreground child, not the shell"
    );
    let state = server.detected_agent_theme(id, child_pid).unwrap();
    assert_eq!(state.provider, "claude");
    assert!(state
        .launch_id
        .starts_with(yinz_types::agent::theme::DETECTED_LAUNCH_PREFIX));
    server.force_kill(foreground).unwrap();
    server.clear_terminal_id(id).unwrap();
    reading.join().unwrap();
}

#[test]
fn launch_transaction_cleanup_confirms_real_process_exit_after_termination() {
    use yinz_bus::os_input_output::{SupervisorThemeHooks, TerminalProcesses};
    let server = make_server();
    let (terminal, reader, child) = server
        .spawn_terminal(
            yinz_types::input::command::TerminalAction::RunCommand(RunCommand {
                command: "/bin/cat".into(),
                ..Default::default()
            }),
            Box::new(|_, _, _| {}),
            None,
        )
        .unwrap();
    server.detected_agent_theme(terminal, child.unwrap());
    assert!(server
        .detected_themes
        .lock()
        .unwrap()
        .contains_key(&terminal));
    drop(reader);
    assert!(server.clear_terminal_id_confirmed(terminal, child).unwrap());
    assert!(!server
        .detected_themes
        .lock()
        .unwrap()
        .contains_key(&terminal));
    assert!(yinz_process::liveness::has_exited(child.unwrap().get()).unwrap());
}

#[test]
fn native_frames_are_counted_and_bounded_as_ordered_render_allocations() {
    let queue = CoalescingSendQueue::new();
    let first = ServerToClientMsg::RenderFrame {
        frame: vec![1, 2, 3],
    };
    let last = ServerToClientMsg::Exit {
        exit_reason: yinz_ipc::ipc::ExitReason::Normal,
    };
    assert!(matches!(queue.push(first.clone()), SendQueuePush::Queued));
    assert!(matches!(queue.push(last.clone()), SendQueuePush::Queued));
    assert_eq!(queue.render_backlog().queued_renders, 1);
    assert_eq!(queue.state.lock().unwrap().render_bytes, 3);
    assert_eq!(queue.pop(), Some(first));
    queue.finish_send();
    assert_eq!(queue.render_backlog().queued_renders, 0);
    assert_eq!(queue.state.lock().unwrap().render_bytes, 0);
    assert_eq!(queue.pop(), Some(last));
    let mut oversized = Vec::with_capacity(SEND_QUEUE_RENDER_BYTE_CAPACITY + 1);
    oversized.push(1);
    assert!(matches!(
        queue.push(ServerToClientMsg::RenderFrame { frame: oversized }),
        SendQueuePush::NativeSealed
    ));
}

#[cfg(unix)]
#[test]
fn supervisor_theme_forwards_remote_event() {
    use crate::pty_host::remote::{
        protocol::{read_frame, ServerToBrokerMsg},
        RemoteConn,
    };
    use std::os::unix::net::UnixStream;
    use yinz_types::agent::theme::{AgentThemeEvent, EVENT_VERSION};
    let server = make_server();
    let (write_socket, mut broker_peer) = UnixStream::pair().unwrap();
    broker_peer
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let (read_socket, _reader_peer) = UnixStream::pair().unwrap();
    let remote_command = RunCommand {
        command: PathBuf::from("remote-step"),
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    };
    let connection = Arc::new(
        RemoteConn::new(
            write_socket,
            "build-box".to_owned(),
            "token".to_owned(),
            remote_command.clone(),
            None,
        )
        .unwrap(),
    );
    let _remote_reader = server
        .pty_backend
        .register_remote_terminal(
            crate::TerminalId::new(7),
            connection.clone(),
            read_socket,
            Box::new(|_, _, _| {}),
            remote_command,
        )
        .unwrap();

    let id = crate::TerminalId::new(7);
    let event = AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: "remote-palette-observation".into(),
        snapshot: None,
    };
    server.retain_agent_theme(id, event.clone()).unwrap();
    let frame = read_frame(&mut broker_peer).unwrap().unwrap();
    assert_eq!(
        frame.decode_control::<ServerToBrokerMsg>().unwrap(),
        ServerToBrokerMsg::AgentTheme(event.clone())
    );
    connection.mark_transport_lost();
    assert!(server.retain_agent_theme(id, event).is_err());
}

#[test]
fn native_update_provisional_writer_completion() {
    use interprocess::local_socket::Stream;
    use std::{
        io::Read,
        os::fd::{AsFd, AsRawFd},
        time::{Duration, Instant},
    };
    use yinz_bus::native_update::{
        Completion, ReceiptEpoch, Transport, WritePermit, WriteResult, WriteWork,
    };
    use yinz_ipc::ipc::{IpcReceiverWithContext, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::{render_negotiation::AttachmentGeneration, update_client::*};

    for (expected, stalled) in [
        (WriteResult::Written, false),
        (WriteResult::Failed, false),
        (WriteResult::Failed, true),
        (WriteResult::SupersededBeforeWrite, false),
    ] {
        let (_dir, server, mut peer) = client_writer_flush::socket_pair();
        let Stream::UdSocket(socket) = &server;
        nix::sys::socket::setsockopt(socket, nix::sys::socket::sockopt::SndBuf, &4096).unwrap();
        let owner = crate::ClientId::for_attachment(19, AttachmentGeneration([5; 16]));
        let grant = NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: "8a2328e7-6ecc-4ecb-9534-31228ac5a5ad".to_owned(),
            source_client: crate::ClientId::new(3),
            claim: NativeClaim {
                attempt: "80b18ee3-2902-4134-98a2-80989dba2280".parse().unwrap(),
                generation: 3,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: std::process::id(),
                    server_instance: "writer-test".to_owned(),
                },
            },
        };
        let measurement = NativeMeasurement {
            revision: 1,
            cols: 80,
            rows: 24,
            window_pixels: None,
            cell_pixels: None,
        };
        let frame = vec![0x2a; 1024 * 1024];
        let message = ServerToClientMsg::NativeUpdateBaseline {
            frame,
            header: NativeBaselineHeader {
                grant: grant.clone(),
                measurement,
                sequence: 1,
                receipt: "7fd3af5d-e624-4b43-98ae-0f39c2f0d92c".parse().unwrap(),
                tab: yinz_types::internal_ids::TabId::new(9),
                pane: yinz_types::pane_id::PaneId::Terminal(
                    yinz_types::internal_ids::TerminalId::new(3),
                ),
            },
        };
        if expected == WriteResult::SupersededBeforeWrite {
            let queue = Arc::new(CoalescingSendQueue::new());
            queue.state.lock().unwrap().provisional = true;
            let epoch = ReceiptEpoch::new();
            let deadline = Instant::now() + Duration::from_secs(15);
            let fd = socket.as_fd().try_clone_to_owned().unwrap();
            let abort_fd = fd.try_clone().unwrap();
            let abort_queue = queue.clone();
            let permit = WritePermit::new(
                epoch.clone(),
                owner,
                deadline,
                Some(grant),
                Transport::new(move || {
                    let _ = nix::sys::socket::shutdown(
                        abort_fd.as_raw_fd(),
                        nix::sys::socket::Shutdown::Both,
                    );
                    abort_queue.close();
                }),
            )
            .unwrap();
            let (wake, notifications) = yinz_runtime::channels::bounded(1);
            let completion = Completion::new(&wake);
            assert!(permit.measure(1));
            assert!(queue.push_provisional(WriteWork {
                permit: permit.clone(),
                slot: (1, 1),
                message: message.clone(),
                completion: completion.clone(),
                close_after: false,
            }));
            // The queued envelope is still held when the same owner measures again.
            assert!(permit.measure(2));
            let _writer = ClientSender::with_queue(
                owner,
                IpcSenderWithContext::new(server),
                Arc::default(),
                fd,
                queue.clone(),
                yinz_ipc::MAX_IPC_FRAME_LEN,
            )
            .unwrap();
            notifications.recv_deadline(deadline).unwrap();
            assert_eq!(completion.take(), Some(WriteResult::SupersededBeforeWrite));
            permit.release((1, 1));

            let ServerToClientMsg::NativeUpdateBaseline { mut header, .. } = message else {
                panic!("expected envelope");
            };
            header.measurement.revision = 2;
            header.sequence = 2;
            let newest = ServerToClientMsg::NativeUpdateBaseline {
                header,
                frame: vec![42],
            };
            assert!(queue.push_provisional(WriteWork {
                permit: permit.clone(),
                slot: (2, 2),
                message: newest.clone(),
                completion: completion.clone(),
                close_after: false,
            }));
            let mut receiver = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
            assert_eq!(
                receiver.recv_server_msg_until(deadline).msg().unwrap().0,
                newest
            );
            notifications.recv_deadline(deadline).unwrap();
            assert_eq!(completion.take(), Some(WriteResult::Written));
            epoch.revoke();
            assert!(receiver.recv_server_msg_until(deadline).is_eof());
            continue;
        }
        let mut os = super::get_server_os_input().unwrap();
        let _incoming = os.new_client(owner, server).unwrap();
        let transport = os.classify_provisional(owner).unwrap();
        assert!(os.live_writers.wait_until_drained(Duration::ZERO));
        let deadline = Instant::now() + Duration::from_secs(if stalled { 4 } else { 15 });
        let epoch = ReceiptEpoch::new();
        let permit = WritePermit::new(epoch, owner, deadline, Some(grant), transport).unwrap();
        let (wake, notifications) = yinz_runtime::channels::bounded(1);
        let completion = Completion::new(&wake);
        assert!(permit.measure(1));
        let work = WriteWork {
            permit: permit.clone(),
            slot: (1, 1),
            message: message.clone(),
            completion: completion.clone(),
            close_after: false,
        };
        assert!(!os.write_provisional(WriteWork {
            permit: permit.clone(),
            slot: (0, 1),
            message: message.clone(),
            completion: completion.clone(),
            close_after: false,
        }));
        assert!(os.write_provisional(work));
        if expected == WriteResult::Written {
            let mut receiver = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
            assert_eq!(
                receiver.recv_server_msg_until(deadline).msg().unwrap().0,
                message
            );
            notifications.recv_deadline(deadline).unwrap();
            assert_eq!(completion.take(), Some(expected));
            permit.abort();
            assert!(matches!(
                receiver.recv_server_msg_until(deadline),
                IpcRecv::Eof
            ));
        } else {
            let mut prefix = [0; 4];
            let Stream::UdSocket(socket) = &peer;
            let fd = socket.as_fd().as_raw_fd();
            use yinz_ipc::ipc::IpcStream;
            peer.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            peer.read_exact(&mut prefix).unwrap();
            assert!(u32::from_le_bytes(prefix) > 1024 * 1024);
            assert!(completion.take().is_none());
            assert!(permit.measure(2));
            if !stalled {
                nix::sys::socket::shutdown(fd, nix::sys::socket::Shutdown::Both).unwrap();
            }
            notifications
                .recv_deadline(deadline + Duration::from_secs(2))
                .unwrap();
            assert_eq!(completion.take(), Some(expected));
            assert!(!permit.live());
        }

        os.remove_client(owner).unwrap();
        assert!(completion.take().is_none());
    }
    verify_projection_refusal_writer();
}

fn verify_projection_refusal_writer() {
    use interprocess::local_socket::Stream;
    use std::{
        io::Read,
        os::fd::{AsFd, AsRawFd},
    };
    use yinz_bus::native_update::{
        Completion, ReceiptEpoch, Transport, WritePermit, WriteResult, WriteWork,
    };
    use yinz_ipc::ipc::{IpcReceiverWithContext, IpcSenderWithContext, IpcStream};
    use yinz_types::{render_negotiation::AttachmentGeneration, update_client::*};

    #[derive(PartialEq, Eq)]
    enum Delivery {
        Complete,
        AbortAfterPrefix,
        RevokeBeforeStart,
        ExpireBeforeStart,
        BaselineExpiresBeforeStart,
    }
    let refusal = NativeProjectionRefusal {
        grant: NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: "8a2328e7-6ecc-4ecb-9534-31228ac5a5ad".to_owned(),
            source_client: ClientId::new(3),
            claim: NativeClaim {
                attempt: "80b18ee3-2902-4134-98a2-80989dba2280".parse().unwrap(),
                generation: 3,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: std::process::id(),
                    server_instance: "terminal-refusal-writer".into(),
                },
            },
        },
        measurement: 1,
        reason: NativeProjectionRefusalReason::PaneTextUnavailable,
    };
    for delivery in [
        Delivery::Complete,
        Delivery::AbortAfterPrefix,
        Delivery::RevokeBeforeStart,
        Delivery::ExpireBeforeStart,
        Delivery::BaselineExpiresBeforeStart,
    ] {
        let (_dir, socket, mut peer) = client_writer_flush::socket_pair();
        peer.set_read_timeout(Some(AMPLE_TIMEOUT)).unwrap();
        let Stream::UdSocket(stream) = &socket;
        let fd = stream.as_fd().try_clone_to_owned().unwrap();
        let abort_fd = fd.try_clone().unwrap();
        let owner = ClientId::for_attachment(19, AttachmentGeneration([5; 16]));
        let queue = Arc::new(CoalescingSendQueue::new());
        queue.state.lock().unwrap().provisional = true;
        let transport_queue = queue.clone();
        let epoch = ReceiptEpoch::new();
        let expires = matches!(
            delivery,
            Delivery::ExpireBeforeStart | Delivery::BaselineExpiresBeforeStart
        );
        let (wake, notifications) = yinz_runtime::channels::bounded(1);
        let completion = Completion::new(&wake);
        let deadline = Instant::now()
            + if expires {
                Duration::from_secs(1)
            } else {
                AMPLE_TIMEOUT
            };
        let permit = WritePermit::new(
            epoch.clone(),
            owner,
            deadline,
            Some(refusal.grant.clone()),
            Transport::new(move || {
                let _ = nix::sys::socket::shutdown(
                    abort_fd.as_raw_fd(),
                    nix::sys::socket::Shutdown::Both,
                );
                transport_queue.close();
            }),
        )
        .unwrap();
        assert!(permit.measure(1));
        let is_refusal = delivery != Delivery::BaselineExpiresBeforeStart;
        let message = if is_refusal {
            ServerToClientMsg::NativeUpdateProjectionRefused(refusal.clone())
        } else {
            ServerToClientMsg::NativeUpdateBaseline {
                header: NativeBaselineHeader {
                    grant: refusal.grant.clone(),
                    measurement: NativeMeasurement {
                        revision: 1,
                        cols: 3,
                        rows: 2,
                        window_pixels: None,
                        cell_pixels: None,
                    },
                    sequence: 1,
                    receipt: "7fd3af5d-e624-4b43-98ae-0f39c2f0d92c".parse().unwrap(),
                    tab: yinz_types::internal_ids::TabId::new(1),
                    pane: PaneId::Terminal(TerminalId::new(1)),
                },
                frame: vec![1, 2, 3],
            }
        };
        assert!(queue.push_provisional(WriteWork {
            permit: permit.clone(),
            slot: (1, 1),
            message: message.clone(),
            completion: completion.clone(),
            close_after: is_refusal,
        }));

        let mut os = get_server_os_input().unwrap();
        let (at_prefix, prefix) = yinz_runtime::channels::bounded(1);
        let (resume, release) = yinz_runtime::channels::bounded::<()>(1);
        if delivery == Delivery::AbortAfterPrefix {
            let expected = refusal.clone();
            assert!(os.observe_provisional_writer(move |event| {
                if let ProvisionalWriterEvent::RefusalPrefixWritten(actual) = event {
                    assert_eq!(actual, expected);
                    at_prefix.send(()).unwrap();
                    assert_ne!(
                        release.recv_timeout(AMPLE_TIMEOUT),
                        Err(yinz_runtime::channels::RecvTimeoutError::Timeout)
                    );
                }
            }));
        }
        if expires {
            assert_eq!(
                notifications.recv_deadline(deadline),
                Err(yinz_runtime::channels::RecvTimeoutError::Timeout),
                "work should be queued as its deadline lapses"
            );
        } else if delivery == Delivery::RevokeBeforeStart {
            epoch.revoke();
        }
        let _writer = ClientSender::with_queue(
            owner,
            IpcSenderWithContext::new(socket),
            os.live_writers.clone(),
            fd,
            queue,
            yinz_ipc::MAX_IPC_FRAME_LEN,
        )
        .unwrap();
        if delivery == Delivery::Complete {
            let mut receiver = IpcReceiverWithContext::<ServerToClientMsg>::new(peer);
            let until = Instant::now() + AMPLE_TIMEOUT;
            assert_eq!(
                receiver
                    .recv_native_server_msg(Some(until))
                    .msg()
                    .unwrap()
                    .0,
                message
            );
            assert!(receiver.recv_native_server_msg(Some(until)).is_eof());
        } else {
            if delivery == Delivery::AbortAfterPrefix {
                prefix.recv_timeout(AMPLE_TIMEOUT).unwrap();
                let mut length = [0; 4];
                peer.read_exact(&mut length).unwrap();
                assert!(u32::from_le_bytes(length) > 0);
                assert!(completion.take().is_none());
                // An exact transport abort leaves other socket owners usable.
                let (_dir, other_socket, other_peer) = client_writer_flush::socket_pair();
                let other = ClientId::for_attachment(owner.get(), AttachmentGeneration([6; 16]));
                let _incoming = os.new_client(other, other_socket).unwrap();
                permit.abort();
                let control = ServerToClientMsg::Exit {
                    exit_reason: yinz_ipc::ipc::ExitReason::Normal,
                };
                os.send_to_client(other, control.clone()).unwrap();
                let mut receiver = IpcReceiverWithContext::<ServerToClientMsg>::new(other_peer);
                assert_eq!(
                    receiver
                        .recv_server_msg_until(Instant::now() + AMPLE_TIMEOUT)
                        .msg()
                        .unwrap()
                        .0,
                    control
                );
                os.remove_client(other).unwrap();
            }
            assert_eq!(
                peer.read(&mut [0]).unwrap(),
                0,
                "terminal writer appended bytes"
            );
        }
        drop(resume);
        notifications.recv_timeout(AMPLE_TIMEOUT).unwrap();
        let expected = if delivery == Delivery::Complete {
            WriteResult::Written
        } else {
            WriteResult::Failed
        };
        assert_eq!(completion.take(), Some(expected));
        assert!(!permit.live());
        assert!(completion.take().is_none());
    }
}

/// An update gives up a pane only when this says that its supervisor is gone.
#[test]
fn released_supervisor_is_reported_exited_only_once_its_process_is_gone() {
    let server = make_server();
    let mut supervisor = std::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = ProcessId::new(supervisor.id());
    assert!(!server.released_supervisor_exited(pid).unwrap());
    let incarnation = server.process_incarnation(pid).unwrap();
    assert_eq!(server.process_incarnation(pid).unwrap(), incarnation);
    drop(supervisor.stdin.take());
    assert!(supervisor.wait().unwrap().success());
    assert!(server.released_supervisor_exited(pid).unwrap());
    server.process_incarnation(pid).unwrap_err();
    server
        .released_supervisor_exited(ProcessId::new(0))
        .unwrap_err();
}

#[test]
fn writer_teardown_and_pending_resizes_survive_an_interrupted_lock_holder() {
    fn interrupt<T>(mutex: &Mutex<T>) {
        assert!(std::panic::catch_unwind(|| {
            let _state = mutex.lock().unwrap();
            panic!("interrupt the lock holder");
        })
        .is_err());
        assert!(mutex.is_poisoned());
    }

    let writers = LiveWriters::default();
    writers.register();
    interrupt(&writers.count);
    writers.deregister();
    assert!(writers.wait_until_drained(Duration::ZERO));

    let mut server = make_server();
    let id = server.reserve_terminal_id().unwrap();
    server.cache_resizes();
    server
        .set_terminal_size_using_terminal_id(id, 90, 32, None, None)
        .unwrap();
    interrupt(&server.cached_resizes);
    assert_eq!(server.apply_cached_resizes(), [(id, 90, 32)]);
    assert!(!server.cached_resizes.is_poisoned());
    assert!(server.apply_cached_resizes().is_empty());
    server.clear_terminal_id(id).unwrap();
}
