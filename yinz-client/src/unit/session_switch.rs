use super::*;
use crate::test_support::FakeClientOsApi;
use interprocess::local_socket::{GenericFilePath, ListenerOptions};
use yinz_types::data::{LayoutInfo, SessionConnection};

#[test]
fn enclosing_local_session_is_rejected_before_preparation_even_from_a_remote_session() {
    use yinz_process::pty_host::{protocol, PANE_REF_ENV_KEY};
    let Some(_dir) = crate::test_support::isolated_test(|dir, command| {
        command
            .env("YINZ_SOCKET_DIR", dir)
            .env("YINZ_TEST_CACHE_DIR", dir.join("cache"))
            .env(PANE_REF_ENV_KEY, "abcdef012345")
            .env("YINZ_SESSION_NAME", "stale-owner")
            // Accepted remote requests must not contact a real SSH host.
            .env("PATH", dir);
    }) else {
        return;
    };
    std::fs::create_dir_all(protocol::socket_dir(
        crate::test_support::test_paths().socket_dir(),
    ))
    .unwrap();
    let supervisor = protocol::socket_path(
        crate::test_support::test_paths().socket_dir(),
        &yinz_types::internal_ids::SupervisorId::new("abcdef012345"),
    );
    let listener = std::os::unix::net::UnixListener::bind(&supervisor).unwrap();
    let peer = std::thread::spawn(move || {
        for _ in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            assert!(matches!(
                protocol::read_msg::<protocol::ServerToHostMsg, _>(&mut stream).unwrap(),
                Some(protocol::ServerToHostMsg::Query)
            ));
            let status = serde_json::from_value(serde_json::json!({
                "host_id": "abcdef012345", "session_name": "enclosing", "terminal_id": 0,
                "command": "yinz", "cwd": null, "child_pid": null, "host_pid": 1,
                "started_at_unix": 0, "attached": true, "child_exit_status": null, "buffered_bytes": 0
            }))
            .unwrap();
            protocol::write_msg(&mut stream, &protocol::HostToServerMsg::Status(status)).unwrap();
        }
    });
    let os = FakeClientOsApi::new();
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut remote = Sessions::new(
        crate::test_support::test_paths(),
        Some("host-a".into()),
        "source".into(),
        &args,
        &mut local_config,
    );
    assert_eq!(
        remote
            .handle(
                prepare_request(Destination::CurrentServer, "enclosing"),
                &os
            )
            .0
            .unwrap(),
        ClientReply::Pending
    );
    remote.cancel();
    for (host, destination) in [
        (None, Destination::Local),
        (None, Destination::CurrentServer),
        (Some("host-a".into()), Destination::Local),
    ] {
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            host,
            "source".into(),
            &args,
            &mut local_config,
        );
        let (result, prepared) = sessions.handle(prepare_request(destination, "enclosing"), &os);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("nesting a session in itself"));
        assert!(prepared.is_none());
        assert!(sessions.preparation.is_none());
    }
    let target = |name: &str| yinz_types::data::SessionConnection {
        name: Some(name.into()),
        ..Default::default()
    };
    let error = legacy_target(
        &crate::test_support::test_paths(),
        target("enclosing"),
        None,
        &Default::default(),
        Default::default(),
        &Default::default(),
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("nesting a session in itself"));
    assert!(!crate::test_support::test_paths()
        .socket_dir()
        .join("enclosing")
        .exists());
    assert!(matches!(
        legacy_target(
            &crate::test_support::test_paths(),
            target("stale-owner"),
            None,
            &Default::default(),
            Default::default(),
            &Default::default(),
        )
        .unwrap(),
        crate::ClientInfo::New(..)
    ));
    let error = legacy_target(
        &crate::test_support::test_paths(),
        target("enclosing"),
        Some("host-a".into()),
        &Default::default(),
        Default::default(),
        &Default::default(),
    )
    .err()
    .unwrap();
    assert!(!format!("{error:#}").contains("nesting a session in itself"));
    assert!(format!("{error:#}").contains("bootstrap"));
    peer.join().unwrap();

    // Without its supervisor, the pane reference no longer says which session encloses this one.
    std::fs::remove_file(supervisor).unwrap();
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut local = Sessions::new(
        crate::test_support::test_paths(),
        None,
        "source".into(),
        &args,
        &mut local_config,
    );
    assert_eq!(
        local
            .handle(prepare_request(Destination::Local, "enclosing"), &os)
            .0
            .unwrap(),
        ClientReply::Pending
    );
    local.cancel();
}

fn prepare_request(destination: Destination, name: &str) -> ClientRequest {
    ClientRequest::Switch(SwitchRequest::Prepare {
        id: "switch".into(),
        target: SwitchTarget {
            destination,
            name: name.into(),
            saved: false,
        },
    })
}

#[test]
fn resurrection_forwards_retained_paths_and_options_as_separate_arguments() {
    let assets = CliAssets {
        config_file_path: Some("/local config/custom config.kdl".into()),
        config_dir: Some("/local config".into()),
        data_dir: Some("/local data".into()),
        configuration_options: Some(yinz_types::input::options::Options {
            scroll_buffer_size: Some(42),
            default_shell: Some("/local shell".into()),
            ..Default::default()
        }),
        command_line_options: Some(Box::new(yinz_types::input::options::Options {
            scroll_buffer_size: Some(42),
            ..Default::default()
        })),
        terminal_window_size: yinz_types::pane_size::Size {
            rows: 60,
            cols: 120,
        },
        max_panes: Some(3),
        is_debug: true,
        ..Default::default()
    };
    let pty = nix::pty::openpty(None, None).unwrap();
    let termios = Some(WireTermios::from_termios(
        &nix::sys::termios::tcgetattr(&pty.slave).unwrap(),
    ));
    let command = resurrection_command(
        "saved session",
        &assets,
        assets.config_file_path.as_deref(),
        &termios,
    )
    .unwrap();
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(
        &args[..10],
        [
            "--config",
            "/local config/custom config.kdl",
            "--config-dir",
            "/local config",
            "--data-dir",
            "/local data",
            "--max-panes",
            "3",
            "--debug",
            "remote-session"
        ]
    );
    for (flag, expected) in [
        ("--configuration-options", assets.configuration_options),
        (
            "--command-line-options",
            assets.command_line_options.map(|options| *options),
        ),
    ] {
        let options = args.windows(2).find(|pair| pair[0] == flag).unwrap()[1];
        assert_eq!(
            serde_json::from_str::<yinz_types::input::options::Options>(options.to_str().unwrap())
                .unwrap(),
            expected.unwrap()
        );
    }
    assert_eq!(&args[args.len() - 2..], ["--", "saved session"]);
    let snapshot = args
        .windows(2)
        .find(|pair| pair[0] == "--client-termios")
        .unwrap()[1];
    assert_eq!(
        serde_json::from_str::<Option<WireTermios>>(snapshot.to_str().unwrap()).unwrap(),
        termios
    );
    let size = args
        .windows(2)
        .find(|pair| pair[0] == "--terminal-window-size")
        .unwrap()[1];
    assert_eq!(
        serde_json::from_str::<yinz_types::pane_size::Size>(size.to_str().unwrap()).unwrap(),
        assets.terminal_window_size
    );
    let defaults = resurrection_command("saved", &CliAssets::default(), None, &None).unwrap();
    assert_eq!(defaults.get_args().next().unwrap(), "remote-session");
    assert!(!defaults
        .get_args()
        .any(|arg| arg == "--configuration-options" || arg == "--max-panes" || arg == "--debug"));
    assert!(defaults
        .get_args()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair == ["--client-termios", "null"]));
}

#[test]
fn resurrection_preserves_optional_and_explicit_missing_config() {
    use yinz_cli::{args::CliArgs, setup::Setup};

    let directory = tempfile::tempdir().unwrap();
    let config_path = directory.path().join("config.kdl");
    assert!(!config_path.exists());
    for explicit in [false, true] {
        let cli_args = CliArgs {
            config: explicit.then(|| config_path.clone()),
            config_dir: Some(directory.path().to_owned()),
            ..Default::default()
        };
        let options = Default::default();
        let assets = crate::startup::StartupContext::detached(
            &crate::test_support::test_paths(),
            &cli_args,
            &options,
            &Default::default(),
        )
        .build_cli_assets(&options, None, false, None);
        assert_eq!(assets.config_file_path.as_ref(), Some(&config_path));
        let command =
            resurrection_command("saved", &assets, cli_args.config.as_deref(), &None).unwrap();
        let args: Vec<_> = command.get_args().collect();
        let bootstrap_args = CliArgs {
            config: args
                .windows(2)
                .find(|pair| pair[0] == "--config")
                .map(|pair| pair[1].into()),
            config_dir: args
                .windows(2)
                .find(|pair| pair[0] == "--config-dir")
                .map(|pair| pair[1].into()),
            ..Default::default()
        };
        assert_eq!(bootstrap_args.config, cli_args.config);
        assert_eq!(bootstrap_args.config_dir, cli_args.config_dir);
        assert_eq!(
            Setup::config_without_layout(&bootstrap_args, &crate::test_support::test_paths())
                .is_ok(),
            !explicit
        );
    }
}

/// A session must be able to tell a theme of the command line from one of the files.
#[test]
fn an_opening_sends_the_command_line_options_apart_from_the_merged_ones() {
    // Debug builds of the command-line parser need more stack than a test thread has.
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(check_the_command_line_options_of_an_opening)
        .unwrap()
        .join()
        .unwrap();
}

fn check_the_command_line_options_of_an_opening() {
    use yinz_types::input::options::Options;
    let merged = Options {
        theme: Some("from-the-files".into()),
        ..Default::default()
    };
    let open = |argv: &[&str]| {
        let args = yinz_cli::args::CliArgs::try_parse_invocation(argv.iter().copied()).unwrap();
        crate::startup::StartupContext::detached(
            &crate::test_support::test_paths(),
            &args,
            &merged,
            &Default::default(),
        )
        .build_cli_assets(&merged, None, false, None)
    };
    let assets = open(&["yinz", "attach", "--create-background", "s"]);
    assert_eq!(assets.configuration_options, Some(merged.clone()));
    assert_eq!(assets.command_line_options, None);
    for argv in [
        &["yinz", "options", "--theme", "nord"][..],
        &[
            "yinz", "attach", "--create", "s", "options", "--theme", "nord",
        ],
        &["yinz", "terminal", "options", "--theme", "nord"],
    ] {
        let options = open(argv).command_line_options.unwrap();
        assert_eq!(options.theme.as_deref(), Some("nord"), "{argv:?}");
    }
}

#[test]
fn client_loop_rename_updates_current_identity_without_cancelling_preparation() {
    use crate::{
        client_loop::ClientLoop, command_is_executing::CommandIsExecuting,
        nested_reannounce::NestedReannounce, render_budget::RenderBudget,
        stdin_ansi_parser::StdinAnsiParser, terminal_escapes::ClientTeardown, ClientInstruction,
    };
    use yinz_runtime::channels::{self, SenderWithContext};
    let Some(_dir) = crate::test_support::isolated_test(|dir, command| {
        command
            .env("PATH", dir)
            .env(yinz_process::pty_host::PANE_REF_ENV_KEY, "unavailable");
    }) else {
        return;
    };
    for host in [None, Some("host-a".into())] {
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            host.clone(),
            "alpha".into(),
            &args,
            &mut local_config,
        );
        let machine = sessions.machine.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        sessions.preparation = Some(Preparation {
            id: "pending".into(),
            cancelled: cancelled.clone(),
            receiver: mpsc::channel().1,
            result: None,
        });
        let os = FakeClientOsApi::new();
        let (tx, rx) = channels::unbounded();
        let tx = SenderWithContext::new(tx);
        tx.send(ClientInstruction::RenamedSession("beta".into()))
            .unwrap();
        tx.send(ClientInstruction::Exit(
            yinz_ipc::ipc::ExitReason::Disconnect,
        ))
        .unwrap();
        let (input_tx, _input_rx) = crate::input_handler::input_control_channel();
        let nested = NestedReannounce::spawn(Box::new(os.clone()), "rename-test".into());
        nested.stop();
        let outcome = ClientLoop {
            signal_quit_supported: Default::default(),
            window_visibility: Default::default(),
            recovery: &mut None,
            send_client_instructions: None,
            sessions: &mut sessions,
            remote_host: host.as_deref(),
            os_input: &os,
            command_is_executing: &mut CommandIsExecuting::new(),
            stdin_ansi_parser: &Arc::new(std::sync::Mutex::new(StdinAnsiParser::new())),
            send_input_control: &input_tx,
            nested_reannounce: &nested,
            teardown: ClientTeardown::new(24, false),
            synchronised_output: None,
            render_budget: &Arc::new(RenderBudget::new(100)),
            startup_started: Instant::now(),
            splash: None,
            screensaver: None,
        }
        .run(&rx);
        assert_eq!(outcome.exit_status, 0);
        assert!(
            outcome.exit_msg.contains("`yinz attach beta`"),
            "{}",
            outcome.exit_msg
        );
        assert!(!outcome.exit_msg.contains("`yinz attach alpha`"));
        assert_eq!(sessions.machine, machine);
        assert_eq!(sessions.preparation.as_ref().unwrap().id, "pending");
        assert!(!cancelled.load(Ordering::Acquire));
        sessions.cancel();
        let rejected = sessions
            .handle(prepare_request(Destination::CurrentServer, "beta"), &os)
            .0;
        assert_eq!(
            rejected.unwrap_err().to_string(),
            "Already attached to this session"
        );
        assert!(sessions.preparation.is_none());
        assert_eq!(
            sessions
                .handle(prepare_request(Destination::CurrentServer, "alpha"), &os)
                .0
                .unwrap(),
            ClientReply::Pending
        );
        sessions.cancel();
    }
}

fn peer(
    mode: &'static str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::thread::JoinHandle<()>,
    Arc<AtomicBool>,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("destination");
    let listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
        .create_sync()
        .unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = cancelled.clone();
    let worker = std::thread::spawn(move || {
        let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
        let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
        receiver
            .set_recv_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        assert!(matches!(
            receiver.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
        ));
        match mode {
            "ready" | "close-after-ready" | "close-after-large" | "reject-after-large" => {
                sender
                    .send_server_msg(ServerToClientMsg::Render {
                        content: if mode.ends_with("large") {
                            "x".repeat(5 * 1024 * 1024)
                        } else {
                            "DESTINATION FRAME".into()
                        },
                    })
                    .unwrap();
                if mode.starts_with("close-after-") {
                    return;
                }
                if mode == "reject-after-large" {
                    sender
                        .send_server_msg(ServerToClientMsg::Exit {
                            exit_reason: yinz_ipc::ipc::ExitReason::Error(
                                "destination rejected".into(),
                            ),
                        })
                        .unwrap();
                    return;
                }
            },
            "startup-overflow" => sender
                .send_server_msg(ServerToClientMsg::Log {
                    lines: vec!["x".repeat(STARTUP_OUTPUT_BUDGET + 1)],
                })
                .unwrap(),
            "reject" => sender
                .send_server_msg(ServerToClientMsg::Exit {
                    exit_reason: yinz_ipc::ipc::ExitReason::Error("attachment rejected".into()),
                })
                .unwrap(),
            "cancel" => stop.store(true, Ordering::Release),
            "hangup" => return,
            _ => unreachable!(),
        }
        assert!(matches!(
            receiver.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
        ));
    });
    (dir, path, worker, cancelled)
}

#[test]
fn cancellation_does_not_wait_for_a_blocked_worker_and_releases_its_late_result() {
    let (_dir, path, server, stop) = peer("ready");
    let prepared = attach_socket(
        Destination::Local,
        "destination".into(),
        None,
        &path,
        Default::default(),
        &stop,
        Instant::now() + Duration::from_secs(25),
    )
    .unwrap();
    let (release, blocked) = std::sync::mpsc::channel();
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        blocked.recv().unwrap();
        let _ = sender.send(Ok(prepared));
    });
    let (completed, completion) = std::sync::mpsc::channel();
    let (finish, finishing) = std::sync::mpsc::channel();
    let cancelled = stop.clone();
    let client = std::thread::spawn(move || {
        let args = Default::default();
        let mut config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            None,
            "source".into(),
            &args,
            &mut config,
        );
        sessions.preparation = Some(Preparation {
            id: "switch".into(),
            cancelled,
            receiver,
            result: None,
        });
        sessions.workers.push(worker);
        let (result, prepared) = sessions.handle(
            ClientRequest::Switch(SwitchRequest::Cancel("switch".into())),
            &FakeClientOsApi::new(),
        );
        assert!(prepared.is_none());
        assert!(sessions.preparation.is_none());
        assert_eq!(sessions.workers.len(), 1);
        completed.send(result.unwrap()).unwrap();
        finishing.recv_timeout(Duration::from_secs(10)).unwrap();
    });
    // Cancellation must finish inside the plugin's three-second request timeout.
    let result = completion.recv_timeout(Duration::from_secs(2));
    let was_cancelled = stop.load(Ordering::Acquire);
    release.send(()).unwrap();
    // The peer requires ClientExited, proving the cancelled worker's result was dropped.
    server.join().unwrap();
    finish.send(()).unwrap();
    client.join().unwrap();
    assert_eq!(result.unwrap(), ClientReply::Complete);
    assert!(was_cancelled);
}

/// An SSH stub that blocks in `phase`, and the configuration and paths to run it with.
fn blocked_ssh(
    root: &std::path::Path,
    phase: &str,
) -> (std::fs::File, LocalConfig, Arc<RuntimePaths>) {
    use std::os::unix::fs::OpenOptionsExt;
    let ready = root.join("ready");
    nix::unistd::mkfifo(&ready, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let fifo = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(ready)
        .unwrap();
    let endpoint = serde_json::to_string(&remote_sessions::Endpoint {
        session_name: "target".into(),
        socket: "/remote/socket".into(),
        yinz_version: yinz_runtime::consts::VERSION.into(),
        build_version: Some(yinz_runtime::consts::VERSION.into()),
        contract_version: yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap_version: yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,
        supports_quic_keep_alive: true,
    })
    .unwrap();
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        &format!(
            r#"
# Only the forward passes -L; it runs a remote command rather than -N.
case " $* " in
    *" -L "*) ;;
    *) if [ "$YINZ_TEST_PREPARATION_PHASE" = forward ]; then
        printf '%s\n' '{endpoint}'
        exit 0
    fi ;;
esac
printf '%s\n' "$$" > "$YINZ_TEST_PREPARATION_ROOT/ready"
exec sleep 60
"#
        ),
    );
    let mut path = vec![root.to_owned()];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut config = LocalConfig::default();
    config.config.env = EnvironmentVariables::from_data(
        [
            (
                "PATH".to_owned(),
                std::env::join_paths(path).unwrap().into_string().unwrap(),
            ),
            (
                "YINZ_TEST_PREPARATION_ROOT".to_owned(),
                root.display().to_string(),
            ),
            ("YINZ_TEST_PREPARATION_PHASE".to_owned(), phase.to_owned()),
        ]
        .into(),
    );
    let paths = RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root)).unwrap();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    (fifo, config, Arc::new(paths))
}

fn prepare_blocked_ssh(sessions: &mut Sessions<'_>, fifo: &std::fs::File) -> nix::unistd::Pid {
    use std::{io::BufRead, os::fd::AsFd};
    assert_eq!(
        sessions
            .handle(
                prepare_request(Destination::CurrentServer, "target"),
                &FakeClientOsApi::new(),
            )
            .0
            .unwrap(),
        ClientReply::Pending
    );
    let mut fds = [nix::poll::PollFd::new(
        fifo.as_fd(),
        nix::poll::PollFlags::POLLIN,
    )];
    assert_eq!(
        nix::poll::poll(&mut fds, 30000u16).unwrap(),
        1,
        "SSH preparation never started"
    );
    let mut pid = String::new();
    std::io::BufReader::new(fifo).read_line(&mut pid).unwrap();
    nix::unistd::Pid::from_raw(pid.trim().parse().unwrap())
}

fn ssh_child_is_reaped(pid: nix::unistd::Pid) -> bool {
    nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG))
        == Err(nix::errno::Errno::ECHILD)
}

#[test]
fn shutdown_and_drop_reap_active_and_cancelled_preparation_children() {
    for phase in ["bootstrap", "forward"] {
        let dir = tempfile::tempdir().unwrap();
        let (fifo, mut local_config, paths) = blocked_ssh(dir.path(), phase);
        for drop_sessions in [false, true] {
            let args = Default::default();
            let mut sessions = Sessions::new(
                paths.clone(),
                Some("host".into()),
                "source".into(),
                &args,
                &mut local_config,
            );
            let mut children = Vec::new();
            // Both cancellation requests must leave their workers owned until cleanup finishes.
            for request in [
                ClientRequest::CancelAll,
                ClientRequest::Switch(SwitchRequest::Cancel("switch".into())),
            ] {
                children.push(prepare_blocked_ssh(&mut sessions, &fifo));
                sessions.handle(request, &FakeClientOsApi::new()).0.unwrap();
                assert!(sessions.preparation.is_none());
            }
            children.push(prepare_blocked_ssh(&mut sessions, &fifo));
            if drop_sessions {
                drop(sessions);
            } else {
                sessions.shutdown();
                assert!(sessions.preparation.is_none());
                assert!(sessions.workers.is_empty());
                sessions.shutdown();
            }
            for pid in children {
                assert!(
                    ssh_child_is_reaped(pid),
                    "{phase}: SSH child {pid} was not reaped"
                );
            }
        }
    }
}

#[test]
fn preparation_worker_panic_is_reported_and_shutdown_is_idempotent() {
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut sessions = Sessions::new(
        crate::test_support::test_paths(),
        None,
        "source".into(),
        &args,
        &mut local_config,
    );
    let (sender, receiver) = mpsc::channel();
    sessions.workers.push(std::thread::spawn(move || {
        let _sender = sender;
        panic!("preparation failed");
    }));
    assert!(matches!(
        receiver.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    sessions.preparation = Some(Preparation {
        id: "switch".into(),
        cancelled: Default::default(),
        receiver,
        result: None,
    });
    let error = sessions
        .handle(
            ClientRequest::Switch(SwitchRequest::Status("switch".into())),
            &FakeClientOsApi::new(),
        )
        .0
        .unwrap_err();
    assert_eq!(error.to_string(), "Session preparation worker failed");
    sessions.shutdown();
    sessions.shutdown();
    assert!(sessions.workers.is_empty());
}

#[test]
fn fatal_client_exit_reaps_preparation_children() {
    use crate::{
        client_loop::ClientLoop, command_is_executing::CommandIsExecuting,
        nested_reannounce::NestedReannounce, render_budget::RenderBudget,
        stdin_ansi_parser::StdinAnsiParser, terminal_escapes::ClientTeardown, ClientInstruction,
    };
    use yinz_runtime::channels::{self, SenderWithContext};
    const CHILD: &str = "YINZ_TEST_FATAL_PREPARATION";
    if let Ok(phase) = std::env::var(CHILD) {
        static CHILDREN: std::sync::Mutex<Vec<nix::unistd::Pid>> =
            std::sync::Mutex::new(Vec::new());
        extern "C" fn check_reaped() {
            if CHILDREN
                .lock()
                .unwrap()
                .iter()
                .copied()
                .all(ssh_child_is_reaped)
            {
                println!("preparation children reaped");
            }
        }
        let root =
            std::path::PathBuf::from(std::env::var_os("YINZ_TEST_PREPARATION_ROOT").unwrap());
        let (fifo, mut local_config, paths) = blocked_ssh(&root, &phase);
        let args = Default::default();
        let mut sessions = Sessions::new(
            paths,
            Some("host".into()),
            "source".into(),
            &args,
            &mut local_config,
        );
        CHILDREN
            .lock()
            .unwrap()
            .push(prepare_blocked_ssh(&mut sessions, &fifo));
        sessions.cancel();
        CHILDREN
            .lock()
            .unwrap()
            .push(prepare_blocked_ssh(&mut sessions, &fifo));
        yinz_sys::process::at_exit(check_reaped).unwrap();
        let os = FakeClientOsApi::new().capturing_stdout();
        let (tx, rx) = channels::unbounded();
        let instruction = if std::env::var_os("YINZ_TEST_FATAL_EXIT_REASON").is_some() {
            ClientInstruction::Exit(yinz_ipc::ipc::ExitReason::Error(
                "fatal preparation test".into(),
            ))
        } else {
            ClientInstruction::Error("fatal preparation test".into())
        };
        SenderWithContext::new(tx).send(instruction).unwrap();
        let (input_tx, _input_rx) = crate::input_handler::input_control_channel();
        let nested = NestedReannounce::spawn(Box::new(os.clone()), "shutdown-test".into());
        nested.stop();
        ClientLoop {
            signal_quit_supported: Default::default(),
            window_visibility: Default::default(),
            recovery: &mut None,
            send_client_instructions: None,
            sessions: &mut sessions,
            remote_host: Some("host"),
            os_input: &os,
            command_is_executing: &mut CommandIsExecuting::new(),
            stdin_ansi_parser: &Arc::new(std::sync::Mutex::new(StdinAnsiParser::new())),
            send_input_control: &input_tx,
            nested_reannounce: &nested,
            teardown: ClientTeardown::new(24, false),
            synchronised_output: None,
            render_budget: &Arc::new(RenderBudget::new(100)),
            startup_started: Instant::now(),
            splash: None,
            screensaver: None,
        }
        .run(&rx);
        panic!("fatal instruction returned");
    }
    for phase in ["bootstrap", "forward"] {
        for exit_reason in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "session_switch::tests::fatal_client_exit_reaps_preparation_children",
                    "--nocapture",
                ])
                .env(CHILD, phase)
                .env("YINZ_TEST_PREPARATION_ROOT", dir.path());
            if exit_reason {
                command.env("YINZ_TEST_FATAL_EXIT_REASON", "1");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("preparation children reaped"),
                "{output:?}"
            );
        }
    }
}

#[test]
fn prepared_output_is_inactive_and_unused_attachments_are_detached() {
    let (_dir, path, worker, stop) = peer("ready");
    let prepared = attach_socket(
        Destination::Local,
        "same".into(),
        None,
        &path,
        Default::default(),
        &stop,
        Instant::now() + Duration::from_secs(25),
    )
    .unwrap();
    assert!(
        matches!(&prepared.buffered[0].0, ServerToClientMsg::Render { content } if content == "DESTINATION FRAME")
    );
    drop(prepared);
    worker.join().unwrap();
}

#[test]
fn rejected_disconnected_and_cancelled_attachments_preserve_source() {
    let source = FakeClientOsApi::new().capturing_stdout();
    for mode in ["reject", "cancel", "hangup", "startup-overflow"] {
        let (_dir, path, worker, stop) = peer(mode);
        assert!(attach_socket(
            Destination::Local,
            "same".into(),
            None,
            &path,
            Default::default(),
            &stop,
            Instant::now() + Duration::from_secs(25),
        )
        .is_err());
        assert!(source.stdout_bytes().is_empty());
        worker.join().unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    assert!(attach_socket(
        Destination::Local,
        "vanished".into(),
        None,
        &dir.path().join("absent"),
        Default::default(),
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(25),
    )
    .is_err());
    assert!(!dir.path().join("absent").exists());
}

#[test]
fn destination_identity_and_stale_commits_are_client_scoped() {
    for source in [None, Some("host-a".into()), Some("host-b".into())] {
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            source,
            "same".into(),
            &args,
            &mut local_config,
        );
        let os = FakeClientOsApi::new();
        for destination in [
            Destination::CurrentServer,
            Destination::Remote("-oProxyCommand=bad".into()),
        ] {
            let (result, prepared) = sessions.handle(
                ClientRequest::Switch(SwitchRequest::Prepare {
                    id: "invalid".into(),
                    target: SwitchTarget {
                        destination,
                        name: "same".into(),
                        saved: false,
                    },
                }),
                &os,
            );
            assert!(result.is_err());
            assert!(prepared.is_none());
        }
        assert!(sessions.commit("other-client").is_err());
    }
    let (_dir, path, worker, stop) = peer("ready");
    let ready = attach_socket(
        Destination::Local,
        "same".into(),
        None,
        &path,
        Default::default(),
        &stop,
        Instant::now() + Duration::from_secs(25),
    )
    .unwrap();
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut remote = Sessions::new(
        crate::test_support::test_paths(),
        Some("host-a".into()),
        "same".into(),
        &args,
        &mut local_config,
    );
    remote.preparation = Some(Preparation {
        id: "wanted".into(),
        cancelled: stop,
        receiver: mpsc::channel().1,
        result: Some(Ok(ready)),
    });
    assert!(remote.commit("stale").is_err());
    let prepared = remote.commit("wanted").unwrap();
    assert_eq!(prepared.machine, Destination::Local);
    assert_eq!(prepared.name, "same");
    assert!(remote.commit("wanted").is_err());
    drop(prepared);
    worker.join().unwrap();
}

#[test]
fn disconnect_between_preparation_and_commit_keeps_source_attached() {
    for mode in [
        "close-after-ready",
        "close-after-large",
        "reject-after-large",
    ] {
        let (_dir, path, worker, stop) = peer(mode);
        let ready = attach_socket(
            Destination::Local,
            "target".into(),
            None,
            &path,
            Default::default(),
            &stop,
            Instant::now() + Duration::from_secs(25),
        )
        .unwrap();
        worker.join().unwrap();
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            None,
            "source".into(),
            &args,
            &mut local_config,
        );
        sessions.preparation = Some(Preparation {
            id: "pending".into(),
            cancelled: stop,
            receiver: mpsc::channel().1,
            result: Some(Ok(ready)),
        });
        assert!(sessions.commit("pending").is_err());
        assert_eq!(sessions.name, "source");
        assert!(sessions.preparation.is_none());
    }
}

#[test]
fn large_renders_preserve_order_and_leave_output_beyond_the_commit_budget_on_the_transport() {
    for first_size in [5 * 1024 * 1024, STARTUP_OUTPUT_BUDGET - 1024] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("destination");
        let listener = yinz_ipc::consts::ipc_bind(&path).unwrap();
        let messages = vec![
            ServerToClientMsg::Log {
                lines: vec!["before first render".into()],
            },
            ServerToClientMsg::Render {
                content: "a".repeat(first_size),
            },
            ServerToClientMsg::Render {
                content: "b".repeat(2048),
            },
            ServerToClientMsg::Log {
                lines: vec!["after budget".into()],
            },
            ServerToClientMsg::Render {
                content: "final render".into(),
            },
        ];
        let output = messages.clone();
        let (sent, sent_all) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            stream
                .set_send_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            stream
                .set_recv_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(stream);
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
            ));
            for message in output {
                sender.send_server_msg(message).unwrap();
            }
            sent.send(()).unwrap();
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
            ));
        });
        let ready = attach_socket(
            Destination::Local,
            "target".into(),
            None,
            &path,
            Default::default(),
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(ready.buffered.len(), 2);
        sent_all.recv_timeout(Duration::from_secs(30)).unwrap();
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            None,
            "source".into(),
            &args,
            &mut local_config,
        );
        sessions.preparation = Some(Preparation {
            id: "pending".into(),
            cancelled: Default::default(),
            receiver: mpsc::channel().1,
            result: Some(Ok(ready)),
        });
        let mut prepared = sessions.commit("pending").unwrap();
        // All messages are already sent: only the frame crossing the budget may be drained.
        assert_eq!(prepared.buffered.len(), 3);
        for expected in messages {
            let actual = prepared
                .buffered
                .pop_front()
                .or_else(|| prepared.receiver.as_mut().unwrap().recv_server_msg().msg())
                .unwrap()
                .0;
            assert_eq!(actual, expected);
        }
        drop(prepared);
        worker.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn commit_deadline_preserves_a_frame_that_keeps_arriving() {
    use interprocess::local_socket::Stream;
    use std::io::Write;

    let (socket, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let sender = IpcSenderWithContext::<ClientToServerMsg>::new(Stream::UdSocket(
        socket.try_clone().unwrap().into(),
    ));
    let receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver
        .set_recv_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut sessions = Sessions::new(
        crate::test_support::test_paths(),
        None,
        "source".into(),
        &args,
        &mut local_config,
    );
    sessions.preparation = Some(Preparation {
        id: "pending".into(),
        cancelled: Default::default(),
        receiver: mpsc::channel().1,
        result: Some(Ok(PreparedConnection {
            sender: Some(sender),
            receiver: Some(receiver),
            buffered: Default::default(),
            forward: None,
            machine: Destination::Local,
            name: "destination".into(),
        })),
    });
    let frame = render_frame();
    peer.write_all(&frame[..2]).unwrap();
    let (finish, finished) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        let mut sent = 2;
        // Timing is under test: each chunk arrives within the old 100ms per-read timeout.
        while sent < frame.len() {
            if finished.recv_timeout(Duration::from_millis(20)).is_ok() {
                break;
            }
            peer.write_all(&frame[sent..sent + 1]).unwrap();
            sent += 1;
        }
        peer.write_all(&frame[sent..]).unwrap();
        peer
    });
    let started = Instant::now();
    let mut prepared = sessions.commit("pending").unwrap();
    let elapsed = started.elapsed();
    let _ = finish.send(());
    let _peer = writer.join().unwrap();
    assert!(elapsed < Duration::from_secs(2), "commit took {elapsed:?}");
    assert!(
        prepared.buffered.is_empty(),
        "commit waited for the whole frame"
    );
    assert_eq!(socket.read_timeout().unwrap(), None);
    assert!(
        matches!(prepared.receiver.as_mut().unwrap().recv_server_msg(), IpcRecv::Msg(
        ServerToClientMsg::Render { content }, _
    ) if content == "fragmented render")
    );
}

#[cfg(unix)]
#[test]
fn commit_clears_both_startup_timeouts_and_keeps_input_usable() {
    use crate::os_input_output::{get_client_os_input, ServerConnection};
    use interprocess::local_socket::Stream;
    use yinz_types::input::actions::Action;

    let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let sender = IpcSenderWithContext::<ClientToServerMsg>::new(Stream::UdSocket(
        socket.try_clone().unwrap().into(),
    ));
    sender
        .set_send_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver
        .set_recv_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    assert!(socket.read_timeout().unwrap().is_some());
    assert!(socket.write_timeout().unwrap().is_some());
    let args = Default::default();
    let mut local_config = LocalConfig::default();
    let mut sessions = Sessions::new(
        crate::test_support::test_paths(),
        None,
        "source".into(),
        &args,
        &mut local_config,
    );
    sessions.preparation = Some(Preparation {
        id: "pending".into(),
        cancelled: Default::default(),
        receiver: mpsc::channel().1,
        result: Some(Ok(PreparedConnection {
            sender: Some(sender),
            receiver: Some(receiver),
            buffered: Default::default(),
            forward: None,
            machine: Destination::Local,
            name: "destination".into(),
        })),
    });
    let mut prepared = sessions.commit("pending").unwrap();
    assert_eq!(socket.read_timeout().unwrap(), None);
    assert_eq!(socket.write_timeout().unwrap(), None);
    let os = get_client_os_input().unwrap();
    os.install_session_connection(
        prepared.sender.take().unwrap(),
        prepared.receiver.take().unwrap(),
    )
    .unwrap();
    os.send_to_server(ClientToServerMsg::Action {
        action: Action::WriteChars {
            chars: "input after handoff".into(),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    });
    let mut peer = IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::UdSocket(peer.into()));
    peer.set_recv_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    assert!(matches!(peer.recv_client_msg(), IpcRecv::Msg(
        ClientToServerMsg::Action { action: Action::WriteChars { chars }, .. }, _
    ) if chars == "input after handoff"));
}

fn render_frame() -> Vec<u8> {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encode");
    let listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
        .create_sync()
        .unwrap();
    let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(
        yinz_ipc::consts::ipc_connect(&path).unwrap(),
    );
    sender
        .send_server_msg(ServerToClientMsg::Render {
            content: "fragmented render".into(),
        })
        .unwrap();
    drop(sender);
    let mut bytes = Vec::new();
    listener.accept().unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn fragmented_attachment_and_commit_resume_on_the_active_connection() {
    use crate::os_input_output::{get_client_os_input, ServerConnection};
    use interprocess::TryClone;
    use std::io::Write;
    for split in [2, 5] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(attach_socket(
                Destination::Local,
                "destination".into(),
                None,
                &path,
                Default::default(),
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(25),
            ))
            .unwrap();
        });
        let mut socket = listener.accept().unwrap();
        let mut peer =
            IpcReceiverWithContext::<ClientToServerMsg>::new(socket.try_clone().unwrap());
        peer.set_recv_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        assert!(matches!(
            peer.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
        ));
        let frame = render_frame();
        let mut start = 0;
        for end in [1, 3, 5, frame.len() - 1] {
            socket.write_all(&frame[start..end]).unwrap();
            // Attachment stays pending across at least two 100ms receive timeouts.
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(250)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            start = end;
        }
        socket.write_all(&frame[start..]).unwrap();
        let prepared = result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        socket.write_all(&frame[..split]).unwrap();
        let args = Default::default();
        let mut local_config = LocalConfig::default();
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            None,
            "source".into(),
            &args,
            &mut local_config,
        );
        sessions.preparation = Some(Preparation {
            id: "pending".into(),
            cancelled: Default::default(),
            receiver: mpsc::channel().1,
            result: Some(Ok(prepared)),
        });
        let mut prepared = sessions.commit("pending").unwrap();
        assert_eq!(prepared.buffered.len(), 1);
        let os = get_client_os_input().unwrap();
        os.install_session_connection(
            prepared.sender.take().unwrap(),
            prepared.receiver.take().unwrap(),
        )
        .unwrap();
        socket.write_all(&frame[split..]).unwrap();
        assert!(
            matches!(os.recv_from_server(), IpcRecv::Msg(ServerToClientMsg::Render { content }, _) if content == "fragmented render")
        );
        os.send_to_server(ClientToServerMsg::ClientExited);
        assert!(matches!(
            peer.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
        ));
    }
}

#[test]
fn partial_attachment_obeys_cancellation_and_the_attachment_deadline() {
    use interprocess::TryClone;
    use std::io::Write;
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(attach_socket(
                Destination::Local,
                "destination".into(),
                None,
                &path,
                Default::default(),
                &cancelled,
                Instant::now() + Duration::from_secs(2),
            ))
            .unwrap();
        });
        let mut socket = listener.accept().unwrap();
        let mut peer =
            IpcReceiverWithContext::<ClientToServerMsg>::new(socket.try_clone().unwrap());
        peer.set_recv_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        assert!(matches!(
            peer.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
        ));
        socket.write_all(&4096u32.to_le_bytes()).unwrap();
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        stop.store(cancel, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = loop {
            // Timing is under test: keep the frame arriving inside each per-read timeout.
            // The destination may close between publishing its error and this write.
            let _ = socket.write_all(&[0]);
            match result.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => break result.err().unwrap(),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    assert!(
                        Instant::now() < deadline,
                        "attachment ignored cancellation/deadline"
                    );
                },
                Err(error) => panic!("attachment worker disconnected: {error}"),
            }
        };
        assert!(
            error.to_string().contains(if cancel {
                "Interrupted"
            } else {
                "did not finish attachment"
            }),
            "{error:#}"
        );
        assert!(matches!(
            peer.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
        ));
        worker.join().unwrap();
    }
}

#[test]
fn local_switch_options_exclude_the_source_layout_and_reload_without_losing_cli_overrides() {
    use yinz_cli::args::{CliArgs, Command, SessionCommand, Sessions as CliSessions};
    use yinz_cli::options::CliOptions;
    use yinz_types::{
        data::{InputMode, SessionConnection},
        input::options::Options,
    };
    let Some(dir) = crate::test_support::isolated_test(|dir, command| {
        command
            .env("YINZ_SOCKET_DIR", dir)
            .env(yinz_process::pty_host::PANE_REF_ENV_KEY, "unavailable");
    }) else {
        return;
    };
    std::fs::create_dir_all(crate::test_support::test_paths().socket_dir()).unwrap();
    let config = dir.join("config.kdl");
    let theme_dir = dir.join("themes");
    std::fs::create_dir(&theme_dir).unwrap();
    std::fs::write(
        theme_dir.join("custom.kdl"),
        include_str!("../../../yinz-config/assets/themes/noctis-uva.kdl")
            .replace("noctis-uva", "switch-theme"),
    )
    .unwrap();
    for command in [
        None,
        Some(Command::Options(Box::new(CliOptions {
            default_mode: Some(InputMode::Normal),
            ..Default::default()
        }))),
        Some(Command::Sessions(CliSessions::Attach {
            session_name: Some("source".into()),
            create: false,
            index: None,
            create_background: false,
            force_run_commands: false,
            options: Some(Box::new(SessionCommand::Options(CliOptions {
                default_mode: Some(InputMode::Normal),
                ..Default::default()
            }))),
        })),
    ] {
        std::fs::write(&config, "").unwrap();
        let args = CliArgs {
            config: Some(config.clone()),
            config_dir: Some(dir.clone()),
            command,
            layout_string: Some("default_mode \"locked\"\nlayout { pane; }".into()),
            ..Default::default()
        };
        let mut local = LocalConfig::load(&args, &crate::test_support::test_paths()).unwrap();
        let explicit = args.command.is_some();
        let expected = if explicit {
            Some(InputMode::Normal)
        } else {
            local.options.default_mode
        };
        assert_ne!(expected, Some(InputMode::Locked));
        assert_eq!(
            yinz_cli::setup::Setup::from_cli_args(&args, &crate::test_support::test_paths())
                .unwrap()
                .2
                .default_mode,
            Some(if explicit {
                InputMode::Normal
            } else {
                InputMode::Locked
            })
        );
        assert!(local.config.themes.get_theme("switch-theme").is_some());
        std::fs::write(&config, "mouse_mode false\n").unwrap();
        let socket = crate::test_support::test_paths()
            .socket_dir()
            .join("target");
        let listener = ListenerOptions::new()
            .name(socket.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let server = std::thread::spawn(move || {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            receiver
                .set_recv_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let Some((ClientToServerMsg::AttachClient { cli_assets, .. }, _)) =
                receiver.recv_client_msg().msg()
            else {
                panic!("missing attachment")
            };
            assert!(cli_assets.layout.is_none());
            let options = cli_assets.configuration_options.unwrap();
            assert_eq!(options.default_mode, expected);
            assert_eq!(options.mouse_mode, Some(false));
            let destination = Options {
                default_mode: Some(InputMode::Pane),
                ..Default::default()
            }
            .merge(options);
            assert_eq!(destination.default_mode, expected.or(Some(InputMode::Pane)));
            sender
                .send_server_msg(ServerToClientMsg::Render {
                    content: "ready".into(),
                })
                .unwrap();
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
            ));
        });
        let mut sessions = Sessions::new(
            crate::test_support::test_paths(),
            None,
            "source".into(),
            &args,
            &mut local,
        );
        assert_eq!(
            sessions
                .handle(
                    prepare_request(Destination::Local, "target"),
                    &FakeClientOsApi::new()
                )
                .0
                .unwrap(),
            ClientReply::Pending
        );
        let ready = sessions
            .preparation
            .as_ref()
            .unwrap()
            .receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        drop(ready);
        drop(sessions);
        server.join().unwrap();
        let valid_options = local.options.clone();
        std::fs::write(&config, "invalid { config").unwrap();
        local.reload(&args, &crate::test_support::test_paths());
        assert_eq!(local.options, valid_options);
        assert!(local.config.themes.get_theme("switch-theme").is_some());
        let listener = ListenerOptions::new()
            .name(socket.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let server = std::thread::spawn(move || {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::ConnStatus, _)
            ));
            sender
                .send_server_msg(ServerToClientMsg::Connected {
                    native_render_revision: None,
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
        });
        let info = legacy_target(
            &crate::test_support::test_paths(),
            SessionConnection {
                name: Some("target".into()),
                ..Default::default()
            },
            None,
            &local.options,
            Default::default(),
            &Default::default(),
        )
        .unwrap();
        let mut os: Box<dyn ClientOsApi> = Box::new(FakeClientOsApi::new());
        let (message, _) = crate::startup::StartupContext::detached(
            &crate::test_support::test_paths(),
            &args,
            &local.options,
            &local.config.env,
        )
        .first_message(&mut os, info, Default::default());
        let ClientToServerMsg::AttachClient { cli_assets, .. } = message else {
            panic!("expected legacy attachment")
        };
        assert_eq!(cli_assets.configuration_options, Some(valid_options));
        server.join().unwrap();
    }
}

#[test]
fn legacy_remote_bootstrap_signals_restore_the_terminal_and_clean_up_children() {
    use crate::os_input_output::{get_client_os_input, TtyControl};
    use nix::sys::{
        signal::{kill, killpg, Signal},
        termios::{tcgetattr, LocalFlags},
        wait::{waitpid, WaitPidFlag},
    };
    use nix::unistd::Pid;
    use std::{
        fs::File,
        io::{BufRead, Read, Write},
        os::{fd::AsFd, unix::fs::OpenOptionsExt},
        process::{Command, Stdio},
    };
    use yinz_sys::child::{ChildSetup, Step};
    const PHASE: &str = "YINZ_TEST_RECONNECT_PHASE";
    const TEST: &str = "session_switch::tests::legacy_remote_bootstrap_signals_restore_the_terminal_and_clean_up_children";
    if let Ok(phase) = std::env::var(PHASE) {
        let root = std::path::PathBuf::from(std::env::var_os("YINZ_TEST_RECONNECT_ROOT").unwrap());
        let socket = root.join("forward.sock");
        if phase == "forward" {
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            // HostForward's readiness connection closes; the next accept waits until cleanup kills us.
            drop(listener.accept().unwrap());
            let _ = listener.accept();
            return;
        }
        let forward = yinz_process::ssh::HostForward::start(
            "host",
            &Default::default(),
            &socket,
            "/remote/socket",
            None,
        )
        .unwrap();
        remote_sessions::set_forward(Some(forward));
        let original = tcgetattr(std::io::stdin()).unwrap();
        let mut os = get_client_os_input().unwrap();
        os.set_raw_mode();
        assert!(!tcgetattr(std::io::stdin())
            .unwrap()
            .local_flags
            .contains(LocalFlags::ISIG));
        let outcome = legacy_reconnect(
            &crate::test_support::test_paths(),
            yinz_types::data::SessionConnection {
                name: Some("next".into()),
                ..Default::default()
            },
            Some("host".into()),
            &Default::default(),
            &os,
            &Default::default(),
        )
        .err()
        .unwrap();
        assert_eq!(outcome.exit_status, crate::INTERRUPTED_EXIT_STATUS);
        assert_eq!(tcgetattr(std::io::stdin()).unwrap(), original);
        assert!(!socket.exists(), "source forward socket leaked");
        // This isolated process starts only the forward and bootstrap. Check
        // for both live and zombie children without racing a PID-file write.
        assert_eq!(
            waitpid(None, Some(WaitPidFlag::WNOHANG)),
            Err(nix::errno::Errno::ECHILD),
            "SSH child was not reaped"
        );
        std::process::exit(outcome.exit_status);
    }
    struct Group(Pid);
    impl Drop for Group {
        fn drop(&mut self) {
            let _ = killpg(self.0, Signal::SIGKILL);
        }
    }
    for signal in [
        None,
        Some(Signal::SIGTERM),
        Some(Signal::SIGHUP),
        Some(Signal::SIGQUIT),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        nix::unistd::mkfifo(
            &ready,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
        let fifo = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&ready)
            .unwrap();
        yinz_test_support::write_warm_script(
            &dir.path().join("ssh"),
            &format!(
                r#"
# Only the forward passes -L; it runs a remote command rather than -N.
case " $* " in
    *" -L "*) export {PHASE}=forward; exec "$YINZ_TEST_RECONNECT_EXE" --exact {TEST} --nocapture ;;
esac
# Ctrl-C also reaches this process. Here the client waits for it off the main thread, where the
# signal handler runs, so it could see SSH end before the handler reports the interruption.
trap '' INT
# Exercise delivery to the stub first regardless of foreground group scheduling.
kill -s INT "$$"
printf 'ready\n' > "$YINZ_TEST_RECONNECT_ROOT/ready"
exec sleep 60
"#
            ),
        );
        let mut path = vec![dir.path().to_path_buf()];
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let pty = nix::pty::openpty(None, None).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(&exe);
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(PHASE, "client")
            .env("YINZ_TEST_RECONNECT_ROOT", dir.path())
            .env("YINZ_TEST_RECONNECT_EXE", &exe)
            .env("PATH", std::env::join_paths(path).unwrap())
            .stdin(Stdio::from(pty.slave.try_clone().unwrap()))
            .stdout(Stdio::from(pty.slave.try_clone().unwrap()))
            .stderr(Stdio::from(pty.slave.try_clone().unwrap()));
        command.child_setup([
            Step::NewSession,
            Step::ControllingTerminal(Arc::new(pty.slave.try_clone().unwrap())),
        ]);
        let mut child = command.spawn().unwrap();
        let pid = Pid::from_raw(child.id() as i32);
        let group = Group(pid);
        let mut fds = [nix::poll::PollFd::new(
            fifo.as_fd(),
            nix::poll::PollFlags::POLLIN,
        )];
        // The parent also holds the FIFO open. A bootstrap that dies before
        // readiness therefore produces no EOF, so check for an early exit too.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while nix::poll::poll(&mut fds, 100u16).unwrap() == 0 {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("client exited before SSH bootstrap was ready: {status}");
            }
            assert!(
                std::time::Instant::now() < deadline,
                "SSH bootstrap never started"
            );
        }
        let mut line = String::new();
        std::io::BufReader::new(fifo).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        assert!(tcgetattr(&pty.slave)
            .unwrap()
            .local_flags
            .contains(LocalFlags::ISIG));
        if let Some(signal) = signal {
            kill(pid, signal).unwrap();
        } else {
            // Exercise the terminal driver, not only a synthetic SIGINT.
            (&File::from(pty.master.try_clone().unwrap()))
                .write_all(b"\x03")
                .unwrap();
        }
        let (done, result) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || done.send(child.wait().unwrap()).unwrap());
        let status = result
            .recv_timeout(Duration::from_secs(10))
            .expect("cancellation did not stop SSH bootstrap");
        waiter.join().unwrap();
        nix::fcntl::fcntl(
            &pty.master,
            nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
        )
        .unwrap();
        let mut output = String::new();
        let _ = File::from(pty.master).read_to_string(&mut output);
        assert_eq!(
            status.code(),
            Some(crate::INTERRUPTED_EXIT_STATUS),
            "{signal:?}: {output}"
        );
        drop(group);
    }
}

#[test]
fn committed_ansi_switch_drains_source_clipboard_before_destination_reply() {
    exercise_switched_clipboard(false, false);
}

#[test]
fn ambiguous_legacy_clipboard_timeout_detaches_and_restores_terminal() {
    exercise_switched_clipboard(true, false);
}

#[test]
fn ambiguous_legacy_clipboard_timeout_detaches_while_a_frame_waits_on_a_full_terminal() {
    exercise_switched_clipboard(true, true);
}

/// `blocked_output` stops reading the terminal before the ambiguous key, so a large frame
/// is still waiting on a full terminal when the clipboard deadline expires.
fn exercise_switched_clipboard(ambiguous_key: bool, blocked_output: bool) {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    use std::io::{Read, Write};
    use std::os::{fd::AsFd, unix::net::UnixListener};
    use yinz_test_support::{default_timeout, Watched};

    const CHILD: &str = "YINZ_TEST_COMMITTED_CLIPBOARD";
    const DEST_QUERY: &[u8] = b"\x1b]52;p;?\x07";
    if let Some(root) = std::env::var_os(CHILD) {
        let os = crate::os_input_output::get_client_os_input().unwrap();
        let args = yinz_cli::args::CliArgs {
            config_dir: Some(root.into()),
            ..Default::default()
        };
        let outcome = crate::start_client(
            crate::test_support::test_paths(),
            Box::new(os),
            args,
            Default::default(),
            Default::default(),
            crate::ClientInfo::Attach("source".into(), Default::default()),
            None,
            None,
            true,
            false,
            None,
        );
        assert_eq!(
            outcome.exit_status,
            i32::from(ambiguous_key),
            "{}",
            outcome.exit_msg
        );
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let sockets = root
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir(&sockets).unwrap();
    let source = UnixListener::bind(sockets.join("source")).unwrap();
    let destination = UnixListener::bind(sockets.join("destination")).unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    for fd in [&pty.master, &pty.slave] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
    }
    let slave = std::fs::File::from(pty.slave);
    let original_termios = nix::sys::termios::tcgetattr(&slave).unwrap();
    let mut terminal = std::fs::File::from(pty.master);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, root.path())
        .env("YINZ_SOCKET_DIR", root.path())
        .env("YINZ_TEST_CACHE_DIR", root.path())
        .env_remove("YINZ_PANE_REF")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .spawn()
        .unwrap();
    let screen = Watched::new(Vec::new());
    let captured = screen.clone();
    let mut output = terminal.try_clone().unwrap();
    // Holding this stops the capture after its current read, so terminal output backs up.
    let output_gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let capture = std::thread::spawn({
        let output_gate = output_gate.clone();
        move || {
            let mut buf = [0; 4096];
            loop {
                drop(output_gate.lock().unwrap());
                match output.read(&mut buf) {
                    Ok(n @ 1..) => captured.lock().extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
        }
    });
    let wait_for = |needle: &[u8]| {
        screen.wait_until("terminal output", default_timeout(), |bytes| {
            bytes
                .windows(needle.len())
                .any(|w| w == needle)
                .then_some(())
        })
    };
    let accept = |listener: UnixListener| {
        let mut fds = [nix::poll::PollFd::new(
            listener.as_fd(),
            nix::poll::PollFlags::POLLIN,
        )];
        assert_eq!(
            nix::poll::poll(&mut fds, 30000u16).unwrap(),
            1,
            "attachment missing"
        );
        let stream =
            interprocess::local_socket::Stream::UdSocket(listener.accept().unwrap().0.into());
        let tx = IpcSenderWithContext::<ServerToClientMsg>::new(stream);
        let mut rx = tx.get_receiver::<ClientToServerMsg>().unwrap();
        rx.set_recv_timeout(Some(default_timeout())).unwrap();
        assert!(matches!(
            rx.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::AttachClient { .. }, _)
        ));
        (tx, rx)
    };
    let query = |token, bytes: &[u8]| ServerToClientMsg::ForwardQueryToHost {
        token,
        query_bytes: bytes.to_vec(),
        resolve_async: true,
    };
    let (mut a, mut from_a) = accept(source);
    a.send_server_msg(query(17, b"\x1b]52;c;?\x07")).unwrap();
    wait_for(b"\x1b]52;c;?\x07");
    if ambiguous_key {
        // Start the reply on the source and observe its leading key before switching.
        terminal.write_all(b"x\x1b]52;c;b2xk").unwrap();
        loop {
            match from_a.recv_client_msg() {
                IpcRecv::Msg(ClientToServerMsg::Key { raw_bytes, .. }, _) => {
                    assert_eq!(raw_bytes, b"x");
                    break;
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("source did not read terminal input"),
            }
        }
    }
    let mut request = |command| {
        a.send_server_msg(ServerToClientMsg::SessionRequest(Request {
            token: "test".into(),
            request: command,
        }))
        .unwrap();
        loop {
            match from_a.recv_client_msg() {
                IpcRecv::Msg(ClientToServerMsg::SessionReply(reply), _) => {
                    break reply.result.unwrap()
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("source stopped before answering session request"),
            }
        }
    };
    assert_eq!(
        request(prepare_request(Destination::CurrentServer, "destination")),
        ClientReply::Pending
    );
    let (mut b, mut from_b) = accept(destination);
    b.send_server_msg(ServerToClientMsg::Render {
        content: "destination ready".into(),
    })
    .unwrap();
    let until = Instant::now() + default_timeout();
    while request(ClientRequest::Switch(SwitchRequest::Status(
        "switch".into(),
    ))) == ClientReply::Pending
    {
        assert!(Instant::now() < until);
    }
    assert_eq!(
        request(ClientRequest::Switch(SwitchRequest::Commit(
            "switch".into()
        ))),
        ClientReply::Complete
    );
    drop(a);
    drop(from_a);
    b.send_server_msg(query(18, DEST_QUERY)).unwrap();
    b.send_server_msg(ServerToClientMsg::Render {
        content: "destination request received".into(),
    })
    .unwrap();
    wait_for(b"destination request received");
    assert!(!screen
        .lock()
        .windows(DEST_QUERY.len())
        .any(|w| w == DEST_QUERY));
    if ambiguous_key {
        use yinz_key_codec::vendored::termwiz::input::{
            KeyCode, KeyCodeEncodeModes, KeyboardEncoding, Modifiers,
        };
        let modes = KeyCodeEncodeModes {
            encoding: KeyboardEncoding::Xterm,
            application_cursor_keys: false,
            newline_mode: false,
            modify_other_keys: None,
        };
        let key = KeyCode::Char('p')
            .encode(Modifiers::ALT | Modifiers::SHIFT, modes, true)
            .unwrap();
        assert_eq!(key.as_bytes(), b"\x1bP");
        assert!(!nix::sys::termios::tcgetattr(&slave)
            .unwrap()
            .local_flags
            .contains(nix::sys::termios::LocalFlags::ICANON));
        let paused_output = blocked_output.then(|| {
            let paused = output_gate.lock().unwrap();
            // Far more than a pty buffers, so this frame's write cannot finish while the
            // capture is paused.
            b.send_server_msg(ServerToClientMsg::Render {
                content: "x".repeat(1 << 20),
            })
            .unwrap();
            paused
        });
        let started = Instant::now();
        terminal.write_all(key.as_bytes()).unwrap();
        terminal.write_all(b"\x07hello\r\x03").unwrap();
        // Keep the peer open. The client must close it on its own deadline,
        // without forwarding ambiguous input or requesting session shutdown.
        loop {
            match from_b.recv_client_msg() {
                IpcRecv::Eof => break,
                IpcRecv::Msg(
                    ClientToServerMsg::TerminalResize { .. }
                    | ClientToServerMsg::KittyGraphicsSupport { .. }
                    | ClientToServerMsg::KittyKeyboardSupport { .. }
                    | ClientToServerMsg::SynchronizedOutputSupport { .. },
                    _,
                ) => {},
                IpcRecv::Msg(message, _) => panic!("unexpected destination message: {message:?}"),
                _ => panic!("client did not close its attachment cleanly"),
            }
        }
        assert!(started.elapsed() >= crate::stdin_ansi_parser::AMBIGUOUS_CLIPBOARD_DRAIN_TIMEOUT);
        // The rest of the clipboard reply is still in transit after the detach. It must
        // not reach whatever reads this terminal next. A stopping stdin reader may take
        // one more read, so send the remainder only after the first part is consumed.
        terminal.write_all(b"c2Vj").unwrap();
        let until = Instant::now() + default_timeout();
        while rustix::io::ioctl_fionread(&slave).unwrap() != 0 {
            assert!(
                Instant::now() < until,
                "nothing consumed the clipboard tail"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        terminal.write_all(b"cmV0\x07").unwrap();
        // Restoration still waits for output, which is now released.
        drop(paused_output);
        if !blocked_output {
            wait_for(b"Reattach from a fresh terminal");
            wait_for(crate::terminal_escapes::EXIT_ALTERNATE_SCREEN.as_bytes());
        }
        assert!(child.wait().unwrap().success());
        assert!(!screen
            .lock()
            .windows(DEST_QUERY.len())
            .any(|w| w == DEST_QUERY));
        // Field by field: XNU sets PENDIN when canonical mode returns. It is kernel
        // status, not part of the restored settings.
        let restored = nix::sys::termios::tcgetattr(&slave).unwrap();
        assert_eq!(restored.input_flags, original_termios.input_flags);
        assert_eq!(restored.output_flags, original_termios.output_flags);
        assert_eq!(restored.control_flags, original_termios.control_flags);
        assert_eq!(
            restored.local_flags - nix::sys::termios::LocalFlags::PENDIN,
            original_termios.local_flags - nix::sys::termios::LocalFlags::PENDIN,
        );
        assert_eq!(restored.control_chars, original_termios.control_chars);
        // The next reader of the restored terminal sees only what is typed after it.
        terminal.write_all(b"after\n").unwrap();
        assert!(
            crate::os_input_output::wait_until_readable(&slave, default_timeout()).unwrap(),
            "restored terminal did not deliver the typed line"
        );
        let mut line = [0; 64];
        let n = (&slave).read(&mut line).unwrap();
        assert_eq!(&line[..n], b"after\n");
    } else {
        terminal.write_all(b"\x1b]52;c;b2xk\x07").unwrap();
        wait_for(DEST_QUERY);
        // Each attachment asked the terminal for its keyboard flags. The answer to the
        // destination's query belongs to the destination.
        const KEYBOARD_QUERY: &[u8] = b"\x1b[?u";
        let queries = screen
            .lock()
            .windows(KEYBOARD_QUERY.len())
            .filter(|bytes| *bytes == KEYBOARD_QUERY)
            .count();
        assert_eq!(queries, 2);
        terminal.write_all(b"\x1b[?1u").unwrap();
        terminal.write_all(b"\x1b]52;p;bmV3\x07").unwrap();
        let mut keyboard = None;
        loop {
            match from_b.recv_client_msg() {
                IpcRecv::Msg(
                    ClientToServerMsg::ForwardedReplyFromHost { token, reply_bytes },
                    _,
                ) => {
                    assert_eq!(token, 18);
                    assert_eq!(reply_bytes, b"\x1b]52;p;bmV3\x1b\\");
                    break;
                },
                IpcRecv::Msg(ClientToServerMsg::KittyKeyboardSupport { supported }, _) => {
                    keyboard = Some(supported);
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("destination did not receive its clipboard reply"),
            }
        }
        assert_eq!(keyboard, Some(true));
        b.send_server_msg(ServerToClientMsg::Exit {
            exit_reason: yinz_ipc::ipc::ExitReason::Normal,
        })
        .unwrap();
    }
    drop(slave);
    assert!(child.wait().unwrap().success());
    capture.join().unwrap();
}

fn inventory_fixture() -> (tempfile::TempDir, Arc<RuntimePaths>, LocalConfig) {
    let dir = tempfile::tempdir().unwrap();
    let paths =
        Arc::new(RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(dir.path())).unwrap());
    let mut config = LocalConfig::default();
    config.config.env = EnvironmentVariables::from_data(
        [
            ("PATH".to_owned(), dir.path().display().to_string()),
            ("FIXTURE".to_owned(), dir.path().display().to_string()),
        ]
        .into(),
    );
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        r#"
[ -n "$FIXTURE" ] || exit 0
for arg do
    if [ "$host_next" = yes ]; then host=$arg; break; fi
    if [ "$arg" = -- ]; then host_next=yes; fi
done
echo "$host" >> "$FIXTURE/launched"
exec /bin/cat "$FIXTURE/$host.json"
"#,
    );
    (dir, paths, config)
}

#[test]
fn ansi_session_inventory_polls_replaces_and_retires_scoped_ids() {
    let (dir, paths, mut config) = inventory_fixture();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    let _unresponsive =
        std::os::unix::net::UnixListener::bind(paths.socket_dir().join("wedged")).unwrap();
    let args = Default::default();
    let os = FakeClientOsApi::new();
    let mut sessions = Sessions::new(
        paths.clone(),
        Some("mixed".into()),
        "source".into(),
        &args,
        &mut config,
    );
    for host in ["empty", "unavailable", "failure"] {
        yinz_runtime::remote_hosts::remember(paths.cache_dir(), host).unwrap();
    }
    for (host, statuses) in [
        ("mixed", vec!["Denied"; 2100]),
        ("unavailable", vec!["Unresponsive"]),
        ("empty", vec![]),
    ] {
        let mut rows: Vec<_> = statuses
            .into_iter()
            .enumerate()
            .map(|(i, s)| serde_json::json!([format!("unavailable-{i}"), Duration::ZERO, s]))
            .collect();
        if host == "mixed" {
            rows.push(serde_json::json!(["same", Duration::ZERO, "Running"]));
        }
        let body = serde_json::json!({"yinz_version":"test", "contract_version":yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION, "bootstrap_version":yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION, "sessions":rows});
        std::fs::write(dir.path().join(format!("{host}.json")), body.to_string()).unwrap();
    }
    for id in ["first", "second"] {
        let request = ClientRequest::Inventory(id.into());
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let rows = loop {
            let ClientReply::Inventory(inventory) =
                sessions.dispatch(request.clone(), &os).0.unwrap()
            else {
                panic!("expected inventory")
            };
            assert_eq!(
                inventory.current_machine,
                Destination::Remote("mixed".into())
            );
            if inventory.entries.iter().all(|e| e.status != "loading…") {
                break inventory.entries;
            }
            assert!(Instant::now() < deadline, "{inventory:?}");
            std::thread::yield_now();
        };
        assert_eq!(rows.len(), 5);
        for row in rows {
            assert!(!row.current && !row.saved);
            match row.destination {
                Destination::Remote(host) if host == "mixed" => {
                    assert_eq!(row.name.as_deref(), Some("same"))
                },
                Destination::Remote(host) if host == "failure" => {
                    assert!(row.status.contains("check SSH"))
                },
                Destination::Remote(host) if host == "empty" => {
                    assert_eq!(row.name, None);
                    assert_eq!(row.status, "no live sessions");
                },
                destination => {
                    assert!(
                        destination == Destination::Local
                            || destination == Destination::Remote("unavailable".into())
                    );
                    assert_eq!(row.name, None);
                    assert_eq!(row.status, "sessions are unresponsive or inaccessible");
                },
            }
        }
        assert_eq!(
            sessions
                .dispatch(
                    ClientRequest::Switch(SwitchRequest::Cancel("stale".into())),
                    &os
                )
                .0
                .unwrap(),
            ClientReply::Complete
        );
        assert_eq!(sessions.inventory.as_ref().unwrap().0, id);
    }
    sessions
        .dispatch(
            ClientRequest::Switch(SwitchRequest::Cancel("second".into())),
            &os,
        )
        .0
        .unwrap();
    assert!(sessions.inventory.is_none());
    sessions
        .dispatch(ClientRequest::Inventory("again".into()), &os)
        .0
        .unwrap();
    sessions.dispatch(ClientRequest::CancelAll, &os).0.unwrap();
    assert!(sessions.inventory.is_none());
}

#[test]
fn ansi_prepare_rechecks_remembered_alias_at_action_time() {
    let (dir, paths, mut config) = inventory_fixture();
    let args = Default::default();
    let os = FakeClientOsApi::new();
    yinz_runtime::remote_hosts::remember(paths.cache_dir(), "removed").unwrap();
    let mut sessions = Sessions::new(
        paths.clone(),
        Some("current-host".into()),
        "source".into(),
        &args,
        &mut config,
    );
    let ClientReply::Inventory(inv) = sessions
        .dispatch(ClientRequest::Inventory("shown".into()), &os)
        .0
        .unwrap()
    else {
        panic!("inventory")
    };
    assert!(inv
        .entries
        .iter()
        .any(|entry| entry.destination == Destination::Remote("removed".into())));
    sessions.cancel();
    std::fs::write(paths.cache_dir().join("remote-hosts.json"), "[]").unwrap();
    std::fs::write(dir.path().join("launched"), "").unwrap();
    for host in ["removed", "never-remembered"] {
        for request in [
            prepare_request(Destination::Remote(host.into()), "other"),
            ClientRequest::Switch(SwitchRequest::NewRemote {
                id: "new".into(),
                host: host.into(),
                name: None,
            }),
        ] {
            let err = sessions.dispatch(request, &os).0.unwrap_err();
            assert!(err.to_string().contains("not remembered"));
            assert!(sessions.preparation.is_none());
        }
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("launched")).unwrap(),
        ""
    );
    assert_eq!(
        sessions
            .dispatch(
                prepare_request(Destination::Remote("current-host".into()), "other"),
                &os
            )
            .0
            .unwrap(),
        ClientReply::Pending
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !std::fs::read_to_string(dir.path().join("launched"))
        .unwrap()
        .contains("current-host")
    {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

/// A session that is reached over a stub `ssh`, whose forward leads to the test's own listener,
/// or through its local socket.
pub(crate) struct SwitchFixture {
    dir: tempfile::TempDir,
    pub paths: Arc<RuntimePaths>,
}

impl SwitchFixture {
    pub fn new() -> Self {
        // The canonical macOS TMPDIR can leave too little room for the client socket name.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let paths = Arc::new(
            RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(dir.path())).unwrap(),
        );
        std::fs::create_dir_all(paths.socket_dir()).unwrap();
        let endpoint = remote_sessions::Endpoint {
            session_name: "target".into(),
            socket: "/remote/target".into(),
            yinz_version: yinz_runtime::consts::VERSION.into(),
            build_version: None,
            contract_version: yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
            bootstrap_version: yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,
            supports_quic_keep_alive: true,
        };
        std::fs::write(
            dir.path().join("endpoint"),
            serde_json::to_vec(&endpoint).unwrap(),
        )
        .unwrap();
        yinz_test_support::write_warm_script(
            &dir.path().join("ssh"),
            r#"
[ -n "$FIXTURE" ] || exit 0
echo "$*" >> "$FIXTURE/commands"
while [ "$#" -gt 0 ]; do
    if [ "$1" = -L ]; then
        /bin/ln -s "$FIXTURE/remote" "${2%%:*}"
        exec /bin/sleep 60
    fi
    shift
done
exec /bin/cat "$FIXTURE/endpoint"
"#,
        );
        Self { dir, paths }
    }

    /// A configuration whose environment runs the stub.
    pub fn config(&self) -> LocalConfig {
        let root = self.dir.path().display().to_string();
        let mut config = LocalConfig::default();
        config.config.env = EnvironmentVariables::from_data(
            [
                ("PATH".to_owned(), root.clone()),
                ("FIXTURE".to_owned(), root),
            ]
            .into(),
        );
        config
    }

    /// Answer probes of the session `target`, over SSH or locally, until a client attaches.
    /// Returns what that client's opening says.
    pub fn serve(&self, remote: bool) -> std::thread::JoinHandle<CliAssets> {
        let socket = if remote {
            self.dir.path().join("remote")
        } else {
            self.paths.socket_dir().join("target")
        };
        let _ = std::fs::remove_file(&socket);
        let listener = ListenerOptions::new()
            .name(socket.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .reclaim_name(false)
            .create_sync()
            .unwrap();
        std::thread::spawn(move || loop {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            match receiver.recv_client_msg() {
                IpcRecv::Msg(ClientToServerMsg::ConnStatus, _) => sender
                    .send_server_msg(ServerToClientMsg::Connected {
                        native_render_revision: None,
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
                    .unwrap(),
                IpcRecv::Msg(ClientToServerMsg::AttachClient { cli_assets, .. }, _) => {
                    sender
                        .send_server_msg(ServerToClientMsg::Render {
                            content: "DESTINATION FRAME".into(),
                        })
                        .unwrap();
                    // Keep the attachment until the client leaves it.
                    let _ = receiver.recv_client_msg();
                    return cli_assets;
                },
                // The forward's readiness check only connects.
                _ => {},
            }
        })
    }
}

#[test]
fn new_remote_prepares_once_and_commits_the_name_returned_by_ssh() {
    let fixture = SwitchFixture::new();
    let args = Default::default();
    let os = FakeClientOsApi::new();
    let mut config = fixture.config();
    yinz_runtime::remote_hosts::remember(fixture.paths.cache_dir(), "box").unwrap();
    let mut sessions = Sessions::new(
        fixture.paths.clone(),
        None,
        "source".into(),
        &args,
        &mut config,
    );
    let server = fixture.serve(true);
    let start = ClientRequest::Switch(SwitchRequest::NewRemote {
        id: "new".into(),
        host: "box".into(),
        name: None,
    });
    assert_eq!(
        sessions.dispatch(start, &os).0.unwrap(),
        ClientReply::Pending
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    let status = ClientRequest::Switch(SwitchRequest::Status("new".into()));
    while sessions.dispatch(status.clone(), &os).0.unwrap() == ClientReply::Pending {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let prepared = sessions.commit("new").unwrap();
    assert_eq!(prepared.machine, Destination::Remote("box".into()));
    assert_eq!(prepared.name, "target");
    drop(prepared);
    assert!(server.join().unwrap().supports_session_management);
    let commands = std::fs::read_to_string(fixture.dir.path().join("commands")).unwrap();
    assert_eq!(commands.matches("--new").count(), 1, "{commands}");
    assert!(!commands.contains("--create"));
}

/// The value describes the connection that the switch opens, whichever session it leaves.
#[test]
fn over_ssh_follows_the_destination_of_a_switch() {
    let Some(_dir) = crate::test_support::isolated_test(|dir, command| {
        // Nothing here may contact a real SSH host.
        yinz_test_support::write_warm_script(&dir.join("ssh"), "exit 1");
        let mut path = vec![dir.to_path_buf()];
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        command
            .env(yinz_process::pty_host::PANE_REF_ENV_KEY, "unavailable")
            .env("PATH", std::env::join_paths(path).unwrap());
    }) else {
        return;
    };
    let fixture = SwitchFixture::new();
    let args = Default::default();
    let os = FakeClientOsApi::new();
    for host in ["host-a", "host-b"] {
        yinz_runtime::remote_hosts::remember(fixture.paths.cache_dir(), host).unwrap();
    }
    let remote = |host: &str| Destination::Remote(host.into());
    for (source, destination, over_ssh) in [
        (None, remote("host-b"), true),
        (Some("host-a"), Destination::Local, false),
        (Some("host-a"), remote("host-b"), true),
        (Some("host-a"), Destination::CurrentServer, true),
        (None, Destination::CurrentServer, false),
    ] {
        let case = format!("{source:?} to {destination:?}");
        let server = fixture.serve(over_ssh);
        // A switch to a local session reloads the configuration.
        let mut config = fixture.config();
        let mut sessions = Sessions::new(
            fixture.paths.clone(),
            source.map(str::to_owned),
            "source".into(),
            &args,
            &mut config,
        );
        assert_eq!(
            sessions
                .dispatch(prepare_request(destination, "target"), &os)
                .0
                .unwrap(),
            ClientReply::Pending
        );
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while sessions
            .dispatch(
                ClientRequest::Switch(SwitchRequest::Status("switch".into())),
                &os,
            )
            .0
            .unwrap()
            == ClientReply::Pending
        {
            assert!(Instant::now() < deadline, "{case}: never ready");
            std::thread::sleep(Duration::from_millis(5));
        }
        sessions.shutdown();
        let assets = server.join().unwrap();
        assert_eq!(assets.over_ssh, Some(over_ssh), "{case}");
        // This client has no QUIC tunnel.
        assert_eq!(assets.over_quic, over_ssh.then_some(false), "{case}");
    }
}

/// A configuration whose default layout is `dev` in its layout folder, and the layout that a
/// session created from it opens with.
fn default_layout_config(dir: &std::path::Path) -> (yinz_cli::args::CliArgs, LayoutInfo) {
    // The client names the layout by its real path.
    let dir = &dir.canonicalize().unwrap();
    let layout = dir.join("layouts/dev.kdl");
    std::fs::create_dir_all(layout.parent().unwrap()).unwrap();
    std::fs::write(&layout, "layout { pane; }\n").unwrap();
    std::fs::write(dir.join("config.kdl"), "default_layout \"dev\"\n").unwrap();
    let args = yinz_cli::args::CliArgs {
        config: Some(dir.join("config.kdl")),
        config_dir: Some(dir.clone()),
        ..Default::default()
    };
    let layout = LayoutInfo::File(layout.display().to_string(), Default::default());
    (args, layout)
}

/// The layouts that the client opened new sessions with.
fn opened_layouts(os: &FakeClientOsApi) -> Vec<Option<LayoutInfo>> {
    os.sent_messages()
        .into_iter()
        .filter_map(|message| match message {
            ClientToServerMsg::FirstClientConnected { cli_assets } => {
                Some(cli_assets.layout.map(|layout| match layout {
                    // The metadata describes the file, not which one it is.
                    LayoutInfo::File(path, _) => LayoutInfo::File(path, Default::default()),
                    layout => layout,
                }))
            },
            _ => None,
        })
        .collect()
}

/// Show a frame, then switch to a session that does not exist, which shows one and ends.
fn queue_switch_to_a_new_session(os: &FakeClientOsApi, layout: Option<LayoutInfo>) {
    let exit = || ServerToClientMsg::Exit {
        exit_reason: yinz_ipc::ipc::ExitReason::Normal,
    };
    let frame = || ServerToClientMsg::Render {
        content: "frame".into(),
    };
    for message in [
        frame(),
        ServerToClientMsg::SwitchSession {
            connect_to_session: SessionConnection {
                name: Some("next".into()),
                layout,
                ..Default::default()
            },
        },
        // The server ends the stream of a client that leaves.
        exit(),
        frame(),
        exit(),
    ] {
        os.queue_from_server(message);
    }
}

#[test]
fn a_default_layout_of_a_relative_config_dir_is_sent_by_its_absolute_path() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut args, default_layout) = default_layout_config(dir.path());
    std::env::set_current_dir(dir.path()).unwrap();
    args.config_dir = Some(".".into());
    let paths = crate::test_support::test_paths();
    let LocalConfig { config, options } = LocalConfig::load(&args, &paths).unwrap();
    assert_eq!(options.layout_dir, None);

    let mut os: Box<dyn ClientOsApi> = Box::new(FakeClientOsApi::new());
    let info = crate::ClientInfo::Attach("target".into(), options.clone());
    let (message, _) =
        crate::startup::StartupContext::detached(&paths, &args, &options, &config.env)
            .first_message(&mut os, info, Default::default());
    let ClientToServerMsg::AttachClient { cli_assets, .. } = message else {
        panic!("expected an attachment")
    };
    let Some(LayoutInfo::File(path, _)) = cli_assets.layout else {
        panic!("expected a layout file, got {:?}", cli_assets.layout)
    };
    assert_eq!(LayoutInfo::File(path, Default::default()), default_layout);
}

#[test]
fn a_session_created_after_a_client_update_does_not_get_the_start_layout() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let compact = LayoutInfo::BuiltIn("compact".into());
    // What the switch names, the configuration file as it is by then, and its default layout.
    for (named, edited, default_layout) in [
        (None, "default_layout \"other\"\n", "other"),
        // Unreadable, so the client keeps the configuration that it was updated with.
        (None, "default_layout {", "dev"),
        (Some(compact), "default_layout \"other\"\n", "other"),
    ] {
        let fixture = SwitchFixture::new();
        let (mut cli_args, _) = default_layout_config(fixture.dir.path());
        let LocalConfig { config, options } = LocalConfig::load(&cli_args, &fixture.paths).unwrap();
        cli_args.layout = Some("start.kdl".into());
        let layouts = fixture.dir.path().canonicalize().unwrap().join("layouts");
        std::fs::copy(layouts.join("dev.kdl"), layouts.join("other.kdl")).unwrap();
        std::fs::write(fixture.dir.path().join("config.kdl"), edited).unwrap();
        // Answers whether the updated session runs. The fake below is its connection.
        let _probes = fixture.serve(false);
        let os = FakeClientOsApi::new();
        queue_switch_to_a_new_session(&os, named.clone());
        let resume = crate::update::Resume {
            operation: "operation-1".into(),
            source_client: yinz_types::data::ClientId::new(1),
            cli_args,
            config,
            layout_dir: None,
            options,
            remote_host: None,
            target: SessionConnection {
                name: Some("target".into()),
                ..Default::default()
            },
        };
        let status = crate::update::run_resume_with_os(
            fixture.paths.clone(),
            resume,
            false,
            Box::new(os.clone()),
        )
        .unwrap();
        assert_eq!(status, 0, "{edited}");
        let default_layout = layouts.join(default_layout).with_extension("kdl");
        let default_layout =
            LayoutInfo::File(default_layout.display().to_string(), Default::default());
        assert_eq!(
            opened_layouts(&os),
            [Some(named.unwrap_or(default_layout))],
            "{edited}"
        );
    }
}

#[test]
fn a_session_created_after_a_prepared_switch_does_not_get_the_start_layout() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let fixture = SwitchFixture::new();
    let (mut cli_args, default_layout) = default_layout_config(fixture.dir.path());
    let LocalConfig { config, options } = LocalConfig::load(&cli_args, &fixture.paths).unwrap();
    cli_args.layout = Some("start.kdl".into());
    let destination = fixture.serve(false);
    let os = FakeClientOsApi::new();
    let (done, completion) = std::sync::mpsc::channel();
    let client = std::thread::spawn({
        let (paths, os) = (fixture.paths.clone(), os.clone());
        move || {
            let source = crate::ClientInfo::Attach("source".into(), options.clone());
            done.send(crate::start_client(
                paths,
                Box::new(os),
                cli_args,
                config,
                options,
                source,
                None,
                None,
                true,
                false,
                None, // startup cancellation
            ))
            .unwrap();
        }
    });
    let request = |token: String, request| {
        os.queue_from_server(ServerToClientMsg::SessionRequest(Request {
            token: token.clone(),
            request,
        }));
        os.sent_to_server.wait_until(
            "the client's answer",
            yinz_test_support::default_timeout(),
            |sent| {
                sent.iter().find_map(|message| match message {
                    ClientToServerMsg::SessionReply(reply) if reply.token == token => {
                        Some(reply.result.clone().unwrap())
                    },
                    _ => None,
                })
            },
        )
    };
    request(
        "prepare".into(),
        prepare_request(Destination::Local, "target"),
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    for attempt in 0.. {
        let status = ClientRequest::Switch(SwitchRequest::Status("switch".into()));
        if request(format!("status {attempt}"), status) == ClientReply::Ready {
            break;
        }
        assert!(Instant::now() < deadline, "the destination was never ready");
        std::thread::sleep(Duration::from_millis(5));
    }
    request(
        "commit".into(),
        ClientRequest::Switch(SwitchRequest::Commit("switch".into())),
    );
    os.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: yinz_ipc::ipc::ExitReason::Normal,
    });
    queue_switch_to_a_new_session(&os, None);
    let outcome = completion
        .recv_timeout(yinz_test_support::default_timeout())
        .expect("the client must end with its last session");
    client.join().unwrap();
    assert_eq!(outcome.exit_status, 0, "{}", outcome.exit_msg);
    drop(outcome);
    destination.join().unwrap();
    assert_eq!(opened_layouts(&os), [Some(default_layout)]);
}
