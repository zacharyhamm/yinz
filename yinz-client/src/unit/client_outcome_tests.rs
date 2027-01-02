use crate::test_support::FakeClientOsApi;
use crate::{start_client, ClientInfo};
use std::io::ErrorKind;
use yinz_ipc::ipc::{ClientToServerMsg, ExitReason, ServerToClientMsg};
use yinz_types::data::SessionConnection;
use yinz_types::pane_size::Size;

#[test]
fn start_client_returns_terminal_failure_after_cleanup() {
    check_outcome(Some(ErrorKind::BrokenPipe), None);
}

#[test]
fn start_client_resets_output_abandonment_after_teardown() {
    use crate::terminal_escapes::{stalled_output_abandoned, ClientTeardown};

    const CHILD: &str = "YINZ_TEST_RESET_OUTPUT_ABANDONMENT";
    if std::env::var_os(CHILD).is_some() {
        let os_input = FakeClientOsApi::new().capturing_stdout();
        ClientTeardown::new(24, false).restore(&os_input, "switching sessions");
        assert!(stalled_output_abandoned());
        check_outcome(Some(ErrorKind::TimedOut), None);
        assert!(
            stalled_output_abandoned(),
            "teardown must enable abandonment again"
        );
        return;
    }
    // Cancellation is process-global; isolate it from other tests under libtest too.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "unit::client_outcome_tests::start_client_resets_output_abandonment_after_teardown",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn start_client_returns_normal_shutdown_after_cleanup() {
    check_outcome(None, None);
}

#[test]
fn start_client_returns_reconnection_without_restoring_the_terminal() {
    check_outcome(
        None,
        Some(SessionConnection {
            name: Some("next-session".into()),
            ..Default::default()
        }),
    );
}

#[test]
fn legacy_reconnect_retains_options_when_configuration_on_disk_is_invalid() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.kdl");
    std::fs::write(&config_path, "scroll_buffer_size 1000\nmouse_mode false\n").unwrap();
    let args = yinz_cli::args::CliArgs {
        config: Some(config_path.clone()),
        config_dir: Some(dir.path().into()),
        ..Default::default()
    };
    let (config, mut options) =
        yinz_cli::setup::Setup::config_without_layout(&args, &crate::test_support::test_paths())
            .unwrap();
    options.scroll_buffer_size = Some(42);
    std::fs::write(&config_path, "{").unwrap();
    let os = FakeClientOsApi::new().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::Render {
        content: "retained config attached".into(),
    });
    os.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let outcome = start_client(
        crate::test_support::test_paths(),
        Box::new(os.clone()),
        args,
        config,
        options.clone(),
        ClientInfo::Attach("legacy-reconnect".into(), options.clone()),
        None,
        None,
        true,
        false,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 0, "{}", outcome.exit_msg);
    assert!(os.sent_messages().iter().any(|msg| matches!(msg,
        ClientToServerMsg::AttachClient { cli_assets, .. }
        if cli_assets.configuration_options.as_ref() == Some(&options)
    )));
    assert!(String::from_utf8(os.stdout_bytes())
        .unwrap()
        .contains("retained config attached"));
}

fn check_outcome(error: Option<ErrorKind>, reconnect: Option<SessionConnection>) {
    let mut os_input = FakeClientOsApi::new().capturing_stdout();
    if let Some(error) = error {
        os_input = os_input.with_stdout_error_on(error, b"frame".to_vec());
    }
    os_input.queue_from_server(ServerToClientMsg::Render {
        content: "frame".into(),
    });
    if let Some(connect_to_session) = reconnect.clone() {
        os_input.queue_from_server(ServerToClientMsg::SwitchSession { connect_to_session });
    }
    // The server finishes the stream after the client leaves, including a session switch.
    os_input.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let observed = os_input.clone();
    let (done, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let outcome = start_client(
            crate::test_support::test_paths(),
            Box::new(os_input),
            Default::default(),
            Default::default(),
            Default::default(),
            ClientInfo::Attach("client-outcome-test".into(), Default::default()),
            None,
            None,
            true, // Reconnects write immediately, so the queued exit cannot bypass the frame.
            false,
            None, // startup cancellation
        );
        done.send(outcome).unwrap();
    });
    let outcome = completion
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("start_client must finish cleanup and return");
    worker.join().unwrap();
    assert!(!String::from_utf8(observed.stdout_bytes())
        .unwrap()
        .chars()
        .any(|c| ('⠁'..='⣿').contains(&c)));
    assert_eq!(outcome.exit_status, i32::from(error.is_some()));
    assert_eq!(outcome.reconnect_to_session, reconnect);
    assert_eq!(observed.raw_mode(), reconnect.is_some());
    assert!(observed
        .sent_messages()
        .iter()
        .any(|msg| matches!(msg, ClientToServerMsg::ClientExited)));
    if error.is_some() {
        // A broken client terminal must leave the session running for its other clients.
        assert!(!observed.sent_messages().iter().any(|message| matches!(
            message,
            ClientToServerMsg::SignalQuit
                | ClientToServerMsg::Action {
                    action: yinz_types::input::actions::Action::Quit,
                    ..
                }
        )));
        assert!(
            outcome.exit_msg.contains("Could not write to the terminal"),
            "{}",
            outcome.exit_msg
        );
    } else if reconnect.is_none() {
        assert_eq!(outcome.exit_msg, ExitReason::Normal.to_string());
        assert!(String::from_utf8(observed.stdout_bytes())
            .unwrap()
            .contains(&outcome.exit_msg));
    }
}

fn isolated_paths() -> (
    tempfile::TempDir,
    std::sync::Arc<yinz_runtime::RuntimePaths>,
) {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    (root, paths.into())
}

#[test]
fn interactive_startup_respects_splash_option_and_detached_startup_stays_quiet() {
    let (_root, paths) = isolated_paths();
    for disabled in [None, Some(false), Some(true)] {
        for info in [
            ClientInfo::New("splash-new".into(), None, None),
            ClientInfo::Resurrect("splash-resurrect".into(), Default::default(), false, None),
            ClientInfo::Attach("splash-attach".into(), Default::default()),
            ClientInfo::Watch("splash-watch".into(), Default::default()),
        ] {
            let os = FakeClientOsApi::new().capturing_stdout();
            os.queue_from_server(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal,
            });
            let outcome = start_client(
                paths.clone(),
                Box::new(os.clone()),
                Default::default(),
                Default::default(),
                yinz_types::input::options::Options {
                    disable_splash_screen: disabled,
                    ..Default::default()
                },
                info,
                None,
                None,
                false,
                false,
                None, // startup cancellation
            );
            assert_eq!(outcome.exit_status, 0);
            assert_eq!(
                String::from_utf8(os.stdout_bytes())
                    .unwrap()
                    .chars()
                    .any(|c| ('⠁'..='⣿').contains(&c)),
                disabled != Some(true)
            );
            assert!(!os.raw_mode());
        }
    }
    let os = FakeClientOsApi::new().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::Connected {
        native_render_revision: None,
        warp_companions: false,
        warp_held_terminals: false,
        warp_agent_tracking: false,
        warp_pane_metadata: false,
        warp_terminal_state: 0,
        signal_quit: true,
        window_visibility: false,
        update_protocol: 0,
        server_version: String::new(),
        server_host: String::new(),
    });
    let outcome = start_client(
        paths.clone(),
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::New("splash-detached".into(), None, None),
        None,
        None,
        false,
        true,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 0);
    assert!(os.stdout_bytes().is_empty());
    assert!(!os.raw_mode());
    assert!(os.sent_messages().iter().any(|msg| matches!(
        msg,
        ClientToServerMsg::FirstClientConnected { cli_assets } if cli_assets.creates_detached
    )));
}

#[test]
fn detached_startup_timeout_reports_that_creation_may_continue() {
    let os = FakeClientOsApi::new();
    let opening = ClientToServerMsg::FirstClientConnected {
        cli_assets: Default::default(),
    };
    let error = crate::await_detached_start(
        &os,
        std::path::Path::new("detached-test"),
        opening,
        std::time::Duration::ZERO,
    )
    .unwrap_err();
    assert!(matches!(
        os.sent_messages().as_slice(),
        [ClientToServerMsg::FirstClientConnected { .. }]
    ));
    let message = error.to_string();
    assert!(message.contains("The session may still start"), "{message}");
    assert!(
        message.contains("`yinz list-sessions` before retrying"),
        "{message}"
    );
}

#[test]
fn remote_attach_sends_only_terminal_assets_and_restores_before_switching() {
    let local_config = tempfile::tempdir().unwrap();
    let config_path = local_config.path().join("config.kdl");
    std::fs::write(&config_path, "").unwrap();
    let os = FakeClientOsApi::new().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("next-remote".into()),
            ..Default::default()
        },
    });
    os.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let opts = yinz_cli::args::CliArgs {
        config: Some(config_path),
        config_dir: Some(local_config.path().into()),
        data_dir: Some("/local/data".into()),
        layout: Some("/local/layout.kdl".into()),
        ..Default::default()
    };
    let outcome = start_client(
        crate::test_support::test_paths(),
        Box::new(os.clone()),
        opts,
        Default::default(),
        Default::default(),
        ClientInfo::Remote {
            host: "test-host".to_owned(),
            name: "same-name-as-local".into(),
            socket: "/forwarded/socket".into(),
            cancelled: Default::default(),
        },
        None,
        None,
        true,
        false,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 0);
    assert!(outcome.reconnect_to_session.is_some());
    assert!(!os.raw_mode());
    let messages = os.sent_messages();
    let assets = messages
        .iter()
        .find_map(|msg| match msg {
            ClientToServerMsg::AttachClient { cli_assets, .. } => Some(cli_assets),
            _ => None,
        })
        .unwrap();
    assert!(assets.config_file_path.is_none());
    assert!(assets.config_dir.is_none());
    assert!(assets.data_dir.is_none());
    assert!(assets.layout.is_none());
    assert!(assets.configuration_options.is_none());
    assert!(assets.cwd.is_none());
    assert_eq!(
        (assets.over_ssh, assets.over_quic),
        (Some(true), Some(false))
    );
    assert!(!messages
        .iter()
        .any(|msg| matches!(msg, ClientToServerMsg::FirstClientConnected { .. })));
}

#[test]
fn cancelled_remote_handoff_does_not_claim_the_terminal_or_connect() {
    let os = FakeClientOsApi::new().capturing_stdout();
    let (_root, paths) = isolated_paths();
    let outcome = start_client(
        paths,
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::Remote {
            host: "test-host".to_owned(),
            name: "cancelled-remote".into(),
            socket: "/forwarded/socket".into(),
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        },
        None,
        None,
        false,
        false,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 130);
    assert!(outcome.reconnect_to_session.is_none());
    assert!(!os.raw_mode());
    assert!(os.stdout_bytes().is_empty());
    assert!(os.sent_messages().is_empty());
}

#[test]
fn cancelled_remote_watch_handoff_does_not_claim_the_terminal_or_connect() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let cancellation = crate::remote_sessions::StartupCancellation::new().unwrap();
    signal_hook::low_level::raise(signal_hook::consts::SIGINT).unwrap();
    assert!(cancellation.is_cancelled());
    let os = FakeClientOsApi::new().capturing_stdout();
    let (_root, paths) = isolated_paths();
    let outcome = start_client(
        paths,
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::RemoteWatch(crate::session_target::SessionTarget {
            name: "cancelled-watch".into(),
            socket: "/forwarded/socket".into(),
        }),
        None,
        None,
        false,
        false,
        Some(cancellation),
    );
    assert_eq!(outcome.exit_status, 130);
    assert!(outcome.reconnect_to_session.is_none());
    assert!(!os.raw_mode());
    assert!(os.stdout_bytes().is_empty());
    assert!(os.sent_messages().is_empty());
}

#[test]
fn startup_cancellation_stays_armed_until_the_regular_signal_listener_registers() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let cancellation = crate::remote_sessions::StartupCancellation::new().unwrap();
    // The fake skips the terminal startup guard, exercising its registration-failure fallback.
    let os = FakeClientOsApi::new()
        .capturing_stdout()
        .with_before_signal_listener(|| {
            signal_hook::low_level::raise(signal_hook::consts::SIGINT).unwrap();
        });
    let (_root, paths) = isolated_paths();
    let outcome = start_client(
        paths,
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::RemoteWatch(crate::session_target::SessionTarget {
            name: "interrupted-watch".into(),
            socket: "/forwarded/socket".into(),
        }),
        None,
        None,
        false,
        false,
        Some(cancellation),
    );
    assert_eq!(outcome.exit_status, 130, "{}", outcome.exit_msg);
    assert!(outcome.reconnect_to_session.is_none());
    assert!(!os.raw_mode());
    assert!(os
        .sent_messages()
        .iter()
        .any(|msg| matches!(msg, ClientToServerMsg::ClientExited)));
}

#[test]
fn remote_hosts_are_remembered_only_after_a_successful_render() {
    let Some(_cache) = crate::test_support::isolated_test(|cache, command| {
        command.env("YINZ_TEST_CACHE_ROOT", cache);
    }) else {
        return;
    };
    for (host, render, fail) in [
        ("no-render", false, false),
        ("failed-render", true, true),
        ("user@alias", true, false),
    ] {
        let mut os = FakeClientOsApi::new().capturing_stdout();
        if fail {
            os = os.with_stdout_error_on(ErrorKind::BrokenPipe, b"frame".to_vec());
        }
        if render {
            os.queue_from_server(ServerToClientMsg::Render {
                content: "frame".into(),
            });
        }
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let outcome = start_client(
            crate::test_support::test_paths(),
            Box::new(os),
            Default::default(),
            Default::default(),
            Default::default(),
            ClientInfo::Remote {
                host: host.into(),
                name: "remote".into(),
                socket: "/forwarded/socket".into(),
                cancelled: Default::default(),
            },
            None,
            None,
            true,
            false,
            None, // startup cancellation
        );
        assert_eq!(outcome.exit_status, i32::from(fail));
    }
    assert_eq!(
        yinz_runtime::remote_hosts::load(crate::test_support::test_paths().cache_dir()).unwrap(),
        ["user@alias"]
    );
}

#[test]
fn refused_destination_keeps_rendering_the_source_until_it_exits() {
    use yinz_types::session_destination::*;
    let os = FakeClientOsApi::new().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::SessionRequest(Request {
        token: "refused".into(),
        request: ClientRequest::Switch(SwitchRequest::Prepare {
            id: "switch".into(),
            target: SwitchTarget {
                destination: Destination::Remote("-invalid-host".into()),
                name: "same".into(),
                saved: false,
            },
        }),
    }));
    os.queue_from_server(ServerToClientMsg::Render {
        content: "SOURCE STILL USABLE".into(),
    });
    os.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let outcome = start_client(
        crate::test_support::test_paths(),
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::Attach("source".into(), Default::default()),
        None,
        None,
        true,
        false,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 0);
    assert!(outcome.reconnect_to_session.is_none());
    assert!(String::from_utf8(os.stdout_bytes())
        .unwrap()
        .contains("SOURCE STILL USABLE"));
    let sent = os.sent_messages();
    let refusal = sent.iter().position(|message| matches!(message, ClientToServerMsg::SessionReply(Reply { token, result: Err(_) }) if token == "refused")).unwrap();
    let exits = sent
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            matches!(message, ClientToServerMsg::ClientExited).then_some(index)
        })
        .collect::<Vec<_>>();
    assert_eq!(exits.len(), 1);
    assert!(exits[0] > refusal);
}

#[test]
fn reconnect_clear_output_failure_preserves_the_session_switch() {
    if yinz_test_support::reexec_test() {
        return;
    }
    use crate::terminal_escapes::{CLEAR_SCREEN, DISABLE_VISIBILITY_REPORTS};
    use yinz_test_support::default_timeout;

    for error in [
        ErrorKind::WouldBlock,
        ErrorKind::TimedOut,
        ErrorKind::BrokenPipe,
    ] {
        let os = FakeClientOsApi::new()
            .capturing_stdout()
            .with_stdout_error_on(error, CLEAR_SCREEN.as_bytes().to_vec());
        let destination = SessionConnection {
            name: Some("next-session".into()),
            ..Default::default()
        };
        os.queue_from_server(ServerToClientMsg::SwitchSession {
            connect_to_session: destination.clone(),
        });
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let (done, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let os = os.clone();
            move || done.send(run_client(os, Default::default())).unwrap()
        });
        let outcome = completion
            .recv_timeout(default_timeout())
            .expect("a failed screen clear must not prevent reconnecting");
        worker.join().unwrap();
        assert_eq!(outcome.exit_status, 0);
        assert_eq!(outcome.reconnect_to_session, Some(destination));
        assert!(os.raw_mode());
        let attempts = os.stdout_attempts.get();
        let written = |sequence: &str| {
            attempts
                .iter()
                .position(|bytes| bytes == sequence.as_bytes())
                .unwrap_or_else(|| panic!("{sequence:?} was not written"))
        };
        assert!(written(DISABLE_VISIBILITY_REPORTS) < written(CLEAR_SCREEN));
    }
}

#[test]
fn signal_setup_failure_restores_the_terminal() {
    let os = FakeClientOsApi::new()
        .capturing_stdout()
        .with_signal_setup_error();
    let outcome = run_client(os.clone(), Default::default());
    assert_eq!(outcome.exit_status, 1);
    assert!(outcome.reconnect_to_session.is_none());
    assert!(outcome.exit_msg.contains("signal registration failed"));
    assert!(!os.raw_mode());
    assert!(os
        .sent_messages()
        .iter()
        .any(|msg| matches!(msg, ClientToServerMsg::ClientExited)));
}

/// Runs `client` as the calling test's child process, and returns what it printed and its status.
/// `None` in the child, where `client` must end the process.
fn run_in_child(client: impl FnOnce()) -> Option<(String, Option<i32>)> {
    const CHILD: &str = "YINZ_TEST_CLIENT_OWNS_PROCESS";
    if std::env::var_os(CHILD).is_some() {
        client();
        return None;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    Some((
        String::from_utf8(output.stdout).unwrap(),
        output.status.code(),
    ))
}

fn assert_restored_before(stdout: &str, message: &str) {
    use crate::terminal_escapes::*;
    let message = stdout
        .rfind(message)
        .unwrap_or_else(|| panic!("no {message:?} in {stdout:?}"));
    for reset in [
        DISABLE_VISIBILITY_REPORTS,
        END_SYNCHRONIZED_OUTPUT,
        crate::os_input_output::DISABLE_MOUSE_SUPPORT,
        EXIT_KITTY_KEYBOARD_MODE,
        DISABLE_HOST_THEME_NOTIFY,
        DISABLE_BRACKETED_PASTE,
        DISABLE_FOCUS_REPORTING,
        EXIT_ALTERNATE_SCREEN,
        SHOW_CURSOR,
    ] {
        assert!(
            stdout.rfind(reset).is_some_and(|at| at < message),
            "{reset:?} must come before the message in {stdout:?}"
        );
    }
}

#[test]
fn a_panic_on_the_main_thread_restores_the_whole_terminal_before_its_report() {
    let Some((stdout, status)) = run_in_child(|| {
        // The name the process gives its first thread, where the real client runs.
        std::thread::Builder::new()
            .name("main".into())
            .spawn(|| {
                run_client(
                    FakeClientOsApi::new()
                        .owning_the_process()
                        .with_before_signal_listener(|| panic!("client loop failed")),
                    Default::default(),
                )
            })
            .unwrap()
            .join()
            .map(drop)
            .unwrap()
    }) else {
        return;
    };
    assert_eq!(status, Some(1), "{stdout:?}");
    assert_restored_before(&stdout, "client loop failed");
    let left = stdout
        .rfind(crate::terminal_escapes::EXIT_ALTERNATE_SCREEN)
        .unwrap();
    assert!(
        !stdout[left..].contains(crate::terminal_escapes::CLEAR_SCREEN),
        "the report must not wipe the user's own screen: {stdout:?}"
    );
}

#[test]
fn repeated_quit_signals_end_a_client_whose_server_never_answers() {
    use crate::os_input_output::SignalEvent;

    const IGNORED: i32 = 99;
    let Some((stdout, status)) = run_in_child(|| {
        let (signals, rx) = yinz_runtime::channels::bounded(0);
        std::thread::spawn(move || {
            let stop = std::time::Instant::now() + yinz_test_support::default_timeout();
            let (_keep, pause) = std::sync::mpsc::channel::<()>();
            while std::time::Instant::now() < stop {
                let _ = signals.send_timeout(SignalEvent::Quit, std::time::Duration::from_secs(1));
                // Somebody running `kill` again and again.
                let _ = pause.recv_timeout(std::time::Duration::from_millis(50));
            }
            std::process::exit(IGNORED);
        });
        run_client(
            FakeClientOsApi::new().owning_the_process().with_signals(rx),
            Default::default(),
        );
    }) else {
        return;
    };
    assert_ne!(
        status,
        Some(IGNORED),
        "the client ignored every later signal"
    );
    assert_eq!(status, Some(crate::INTERRUPTED_EXIT_STATUS), "{stdout:?}");
    assert_restored_before(&stdout, "did not close in time");
}

fn run_client(
    os: FakeClientOsApi,
    options: yinz_types::input::options::Options,
) -> crate::ClientOutcome {
    start_client(
        crate::test_support::test_paths(),
        Box::new(os),
        Default::default(),
        Default::default(),
        options,
        ClientInfo::Attach("worker-cleanup-test".into(), Default::default()),
        None,
        None,
        true,
        false,
        None, // startup cancellation
    )
}

#[test]
fn repeated_reconnects_only_query_from_the_current_listener() {
    if yinz_test_support::reexec_test() {
        return;
    }
    use crate::os_input_output::SignalEvent;
    use crate::stdin_handler::PIXEL_SIZE_QUERY;
    use yinz_test_support::default_timeout;

    let mut previous: Vec<(FakeClientOsApi, yinz_runtime::channels::Sender<SignalEvent>)> =
        Vec::new();
    for _ in 0..4 {
        let (signals, rx) = yinz_runtime::channels::bounded(8);
        let os = FakeClientOsApi::new().capturing_stdout().with_signals(rx);
        let (done, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let os = os.clone();
            move || done.send(run_client(os, Default::default())).unwrap()
        });
        for (_, old_signals) in &previous {
            old_signals.send(SignalEvent::Resize).unwrap();
        }
        signals.send(SignalEvent::Resize).unwrap();
        os.stdout_attempts.wait_until(
            "current connection's pixel query",
            default_timeout(),
            |writes| {
                writes
                    .iter()
                    .any(|bytes| bytes == PIXEL_SIZE_QUERY.as_bytes())
                    .then_some(())
            },
        );
        os.queue_from_server(ServerToClientMsg::SwitchSession {
            connect_to_session: SessionConnection {
                name: Some("next-session".into()),
                ..Default::default()
            },
        });
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let outcome = completion.recv_timeout(default_timeout()).unwrap();
        worker.join().unwrap();
        assert_eq!(outcome.exit_status, 0);
        assert!(outcome.reconnect_to_session.is_some());
        previous.push((os, signals));
        for (old, _) in &previous {
            assert_eq!(
                old.sent_messages()
                    .iter()
                    .filter(|msg| matches!(msg, ClientToServerMsg::TerminalResize { .. }))
                    .count(),
                1
            );
            assert_eq!(
                old.stdout_attempts
                    .get()
                    .iter()
                    .filter(|bytes| bytes.as_slice() == PIXEL_SIZE_QUERY.as_bytes())
                    .count(),
                1
            );
        }
    }
}

#[test]
fn pixel_query_failure_is_reported_after_worker_cleanup() {
    check_query_cleanup(ErrorKind::BrokenPipe, false, false);
}

#[test]
fn switching_sessions_abandons_a_stalled_pixel_query_before_joining() {
    check_query_cleanup(ErrorKind::WouldBlock, true, false);
}

#[test]
fn exiting_abandons_a_stalled_pixel_query_before_joining() {
    check_query_cleanup(ErrorKind::WouldBlock, false, false);
}

#[test]
fn quit_signals_preserve_force_close_and_release_stalled_workers() {
    check_query_cleanup(ErrorKind::WouldBlock, false, true);
}

fn check_query_cleanup(error: ErrorKind, reconnect: bool, quit: bool) {
    if yinz_test_support::reexec_test() {
        return;
    }
    use crate::os_input_output::SignalEvent;
    use crate::stdin_handler::PIXEL_SIZE_QUERY;
    use yinz_test_support::default_timeout;
    use yinz_types::input::{actions::Action, options::OnForceClose};

    for (force_close, supported) in [OnForceClose::Detach, OnForceClose::Quit]
        .into_iter()
        .flat_map(|action| [false, true].map(|supported| (action, supported)))
    {
        let (signals, rx) = yinz_runtime::channels::bounded(2);
        let os = FakeClientOsApi::new()
            .capturing_stdout()
            .with_signals(rx)
            .with_stdout_error_on(error, PIXEL_SIZE_QUERY.as_bytes().to_vec());
        let (done, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let os = os.clone();
            move || {
                done.send(run_client(
                    os,
                    yinz_types::input::options::Options {
                        on_force_close: Some(force_close),
                        ..Default::default()
                    },
                ))
                .unwrap()
            }
        });
        signals.send(SignalEvent::Resize).unwrap();
        os.stdout_attempts
            .wait_until("pixel query write attempt", default_timeout(), |writes| {
                writes
                    .iter()
                    .any(|bytes| bytes == PIXEL_SIZE_QUERY.as_bytes())
                    .then_some(())
            });
        if quit {
            // A render after Connected proves that the event loop consumed the capability.
            // No Connected at all models older servers' attachment behavior.
            if supported {
                os.queue_from_server(ServerToClientMsg::Connected {
                    native_render_revision: None,
                    warp_companions: false,
                    warp_held_terminals: false,
                    warp_agent_tracking: false,
                    warp_pane_metadata: false,
                    warp_terminal_state: 0,
                    signal_quit: true,
                    window_visibility: false,
                    update_protocol: 0,
                    server_version: String::new(),
                    server_host: String::new(),
                });
            }
            os.queue_from_server(ServerToClientMsg::Render {
                content: "capability received".into(),
            });
            os.stdout_attempts
                .wait_until("attachment render", default_timeout(), |writes| {
                    writes
                        .iter()
                        .any(|bytes| bytes == b"capability received")
                        .then_some(())
                });
            let sent = os.sent_to_server.lock().len();
            signals.send(SignalEvent::Quit).unwrap();
            // There is no other input in this fixture. Wait for an action, then
            // report the one the signal produced even when it was incorrect.
            let received =
                os.sent_to_server
                    .wait_until("force-close action", default_timeout(), |messages| {
                        messages[sent..]
                            .iter()
                            .find(|msg| {
                                matches!(
                                    msg,
                                    ClientToServerMsg::Action { .. }
                                        | ClientToServerMsg::SignalQuit
                                )
                            })
                            .cloned()
                    });
            let expected: Action = force_close.into();
            match expected {
                Action::Quit if supported => assert!(
                    matches!(received, ClientToServerMsg::SignalQuit),
                    "{received:?}"
                ),
                _ => assert!(
                    matches!(&received, ClientToServerMsg::Action { action, .. } if action == &expected),
                    "expected {expected:?}, got {received:?}"
                ),
            }
        }
        if reconnect {
            os.queue_from_server(ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some("next-session".into()),
                    ..Default::default()
                },
            });
        }
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let outcome = completion
            .recv_timeout(default_timeout())
            .expect("cleanup must release stalled workers");
        worker.join().unwrap();
        let failed = error == ErrorKind::BrokenPipe;
        assert_eq!(outcome.exit_status, i32::from(failed));
        assert_eq!(outcome.reconnect_to_session.is_some(), reconnect && !failed);
        assert_eq!(os.raw_mode(), reconnect && !failed);
        if failed {
            assert!(
                outcome
                    .exit_msg
                    .contains("failed to query the host terminal's pixel size"),
                "{}",
                outcome.exit_msg
            );
        }
    }
}

#[test]
fn a_stopped_remote_supervisor_cannot_suppress_the_next_attachment() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let os = FakeClientOsApi::new().capturing_stdout();
    for _ in 0..2 {
        os.queue_from_server(ServerToClientMsg::Render {
            content: "ATTACHED".into(),
        });
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let outcome = start_client(
            crate::test_support::test_paths(),
            Box::new(os.clone()),
            Default::default(),
            Default::default(),
            Default::default(),
            ClientInfo::Remote {
                host: "example".into(),
                name: "work".into(),
                socket: "/unused".into(),
                cancelled: Default::default(),
            },
            None,
            None,
            true,
            false,
            None, // startup cancellation
        );
        assert_eq!(outcome.exit_status, 0, "{}", outcome.exit_msg);
    }
    assert_eq!(
        os.sent_messages()
            .iter()
            .filter(|message| matches!(message, ClientToServerMsg::AttachClient { .. }))
            .count(),
        2
    );
}

#[test]
fn render_negotiation_advertisements_preserve_ordinary_ansi() {
    if yinz_test_support::reexec_test() {
        return;
    }
    for advert in [Some(Some(1)), Some(None), None] {
        let os = FakeClientOsApi::new().capturing_stdout();
        if let Some(native_render_revision) = advert {
            os.queue_from_server(ServerToClientMsg::Connected {
                native_render_revision,
                warp_companions: false,
                warp_held_terminals: false,
                warp_agent_tracking: false,
                warp_pane_metadata: false,
                warp_terminal_state: 0,
                signal_quit: true,
                window_visibility: false,
                update_protocol: 0,
                server_version: String::new(),
                server_host: String::new(),
            });
        }
        os.queue_from_server(ServerToClientMsg::Render {
            content: "ordinary negotiation control".into(),
        });
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let result = run_client(os.clone(), Default::default());
        assert_eq!(result.exit_status, 0);
        assert!(os
            .stdout_attempts
            .lock()
            .iter()
            .any(|s| s == b"ordinary negotiation control"));
        assert!(!os.sent_to_server.lock().iter().any(|msg| matches!(
            msg,
            ClientToServerMsg::NativeRenderRequest(_)
                | ClientToServerMsg::StructuredRenderSupport { .. }
        )));
    }
}

/// The sizes a client reported after its first message, when `during_startup` runs before its
/// signal listener exists and so before any signal can report a resize.
fn sizes_reported_after_startup(
    during_startup: impl Fn(&FakeClientOsApi) + Send + Sync + 'static,
    reconnect: bool,
) -> Vec<Size> {
    let os = FakeClientOsApi::new().capturing_stdout();
    let terminal = os.clone();
    let os = os.with_before_signal_listener(move || during_startup(&terminal));
    os.queue_from_server(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    let outcome = start_client(
        crate::test_support::test_paths(),
        Box::new(os.clone()),
        Default::default(),
        Default::default(),
        Default::default(),
        ClientInfo::Attach("startup-resize".into(), Default::default()),
        None,
        None,
        reconnect,
        false,
        None, // startup cancellation
    );
    assert_eq!(outcome.exit_status, 0, "{}", outcome.exit_msg);
    let sent = os.sent_messages();
    assert!(matches!(
        &sent[0],
        ClientToServerMsg::AttachClient { cli_assets, .. }
            if cli_assets.terminal_window_size == Size { rows: 24, cols: 80 }
    ));
    sent.iter()
        .filter_map(|message| match message {
            ClientToServerMsg::TerminalResize { new_size } => Some(*new_size),
            _ => None,
        })
        .collect()
}

#[test]
fn a_resize_before_the_signal_listener_registers_is_reported_once() {
    let resized = Size {
        rows: 50,
        cols: 160,
    };
    for reconnect in [false, true] {
        assert_eq!(
            sizes_reported_after_startup(move |os| os.resize_terminal(resized), reconnect),
            [resized]
        );
        assert!(sizes_reported_after_startup(|_| {}, reconnect).is_empty());
    }
}

#[test]
fn leaving_a_session_turns_pixel_mouse_reports_off() {
    use crate::os_input_output::ENABLE_PIXEL_MOUSE;
    use yinz_test_support::default_timeout;

    if yinz_test_support::reexec_test() {
        return;
    }
    for switch in [true, false] {
        let os = FakeClientOsApi::new()
            .capturing_stdout()
            .with_terminal_input(b"\x1b[6;18;9t\x1b[?1016;2$y".to_vec());
        let (done, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let os = os.clone();
            move || done.send(run_client(os, Default::default())).unwrap()
        });
        os.stdout_attempts
            .wait_until("pixel mouse reports", default_timeout(), |writes| {
                let written = writes.concat();
                String::from_utf8_lossy(&written)
                    .contains(ENABLE_PIXEL_MOUSE)
                    .then_some(())
            });
        if switch {
            os.queue_from_server(ServerToClientMsg::SwitchSession {
                connect_to_session: SessionConnection {
                    name: Some("next-session".into()),
                    ..Default::default()
                },
            });
        }
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        let outcome = completion.recv_timeout(default_timeout()).unwrap();
        worker.join().unwrap();
        assert_eq!(outcome.reconnect_to_session.is_some(), switch);
        let written = String::from_utf8(os.stdout_bytes()).unwrap();
        let (on, off) = (
            written.rfind("\x1b[?1016h").unwrap(),
            written.rfind("\x1b[?1016l").unwrap(),
        );
        assert!(off > on, "switch: {switch}, {written:?}");
        // After a switch the mouse stays on, so it still needs its cell encoding.
        let cells = written.rfind("\x1b[?1006h").is_some_and(|at| at > off);
        assert_eq!(cells, switch, "{written:?}");
    }
}
