use super::*;

#[test]
fn reserved_fake_ptys_backpressure_input_until_the_command_starts() {
    use yinz_server::os_input_output::{TerminalIo, TerminalProcesses};
    use yinz_types::input::command::TerminalAction;

    let server = FakeServerOsApi::default();
    let id = server.reserve_terminal_id().unwrap();
    let input = b"startup input";
    // The screen can place the pane and let input through before the worker
    // registers its command. The PTY writer retries only unaccepted bytes.
    assert_eq!(server.write_to_tty_stdin(id, input).unwrap(), 0);
    let _reader = server.shared_ptys.register(
        id,
        Some(TerminalAction::RunCommand(Default::default())),
        None,
    );
    assert_eq!(server.write_to_tty_stdin(id, input).unwrap(), input.len());
    let handle = FakePtyHandle {
        terminal_id: id,
        shared_ptys: server.shared_ptys.clone(),
    };
    assert_eq!(handle.stdin_bytes(), input);
    server.clear_terminal_id(id).unwrap();
    assert!(server.write_to_tty_stdin(id, input).is_err());
}

#[test]
fn a_session_dropped_during_startup_joins_the_server() {
    let session = TestRunner::new(crate::TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start();
    let server = session.server_thread.clone();
    drop(session);
    assert!(server.lock().unwrap().is_none());
}

#[test]
fn plugin_server_survives_group_cancellation_to_shut_down_its_panes() {
    use nix::unistd::{getpgid, Pid};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::session_update::{Command, Request, ServerIdentity};

    let session = TestRunner::new(crate::TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
        .start_with_plugin_server("printf 'shell ready'; exec cat");
    session.wait_until("real shell running", |grid| grid.contains("shell ready"));

    // Check the actual group without killing the runner or risking an orphan
    // if this regresses. Only the server can shut down the detached PTY hosts.
    let socket = test_env::paths().socket_dir().join(session.session_name());
    let stream = yinz_ipc::consts::ipc_connect(&socket).unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    sender
        .send_client_msg(ClientToServerMsg::SessionUpdate(Request {
            token: "group".into(),
            operation: "00000000-0000-4000-8000-000000000001".into(),
            command: Command::Identity,
        }))
        .unwrap();
    let deadline = Instant::now() + crate::default_timeout();
    let identity: ServerIdentity = loop {
        let (message, _) = receiver
            .recv_server_msg_until(deadline)
            .msg()
            .expect("server identity");
        if let ServerToClientMsg::SessionUpdateReply(reply) = message {
            break serde_json::from_value(reply.result.unwrap()).unwrap();
        }
    };
    let pid = Pid::from_raw(identity.server_pid.try_into().unwrap());
    let group = getpgid(Some(pid)).unwrap();
    drop((sender, receiver));
    // EOF on the owner pipe and the normal descendant reaper must suffice.
    drop(session);
    assert_eq!(group, pid, "plugin server must lead its own process group");
}

#[test]
fn background_thread_panics_fail_session_shutdown() {
    const PROBE_ENV: &str = "YINZ_TEST_BACKGROUND_PANIC_PROBE";
    if let Ok(mode) = std::env::var(PROBE_ENV) {
        let mut session = TestRunner::new(crate::TERMINAL_SIZE)
            .with_config("load_plugins clear-defaults=true {}")
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            .start();
        session.expect_pty_spawn().output(b"ready");
        session.wait_until("probe session loaded", |grid| grid.contains("ready"));
        // Server teardown discards worker join errors. This must still fail the test
        // even when its visible behavior and outer server shutdown both succeed.
        let _ = std::thread::Builder::new()
            .name("fault_injected_worker".into())
            .spawn(|| panic!("injected worker invariant failure"))
            .unwrap()
            .join();
        match mode.as_str() {
            "quit" => session.quit(),
            "drop" => drop(session),
            "detached" => {
                session.detach_main_client();
                drop(session);
            },
            _ => unreachable!(),
        }
        return;
    }

    // Isolate the intentional panic from this process's panic recorder, including when
    // bare cargo test runs other tests alongside this one.
    for mode in ["quit", "drop", "detached"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runner::tests::background_thread_panics_fail_session_shutdown",
                "--nocapture",
            ])
            .env(PROBE_ENV, mode)
            .output()
            .unwrap();
        let diagnostic = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "worker panic passed on {mode}:\n{diagnostic}"
        );
        assert!(diagnostic.contains("fault_injected_worker"), "{diagnostic}");
        assert!(
            diagnostic.contains("injected worker invariant failure"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("background thread panicked during integration test"),
            "{diagnostic}"
        );
    }
}

/// A compact bar is drawn on the terminal's last row, which has no newline after it. An
/// end-anchored strip has to reach it there too, or the indicator only ever survives into
/// the snapshots of the one layout that puts the bar last.
#[test]
fn the_swap_layout_indicator_is_stripped_on_the_last_row_too() {
    let bar = " Yinz (test) NORMAL  [0] Tab #1";
    let indicator = format!("{bar}{}BASE ", " ".repeat(20));
    assert_eq!(
        strip_trailing_whitespace(&strip_swap_layout_indication(&format!("$ \n{indicator}\n"))),
        format!("$\n{bar}\n"),
    );
    assert_eq!(
        strip_trailing_whitespace(&strip_swap_layout_indication(&indicator)),
        bar,
        "the last row carries no newline to anchor against",
    );
}

/// Rows arrive here padded to the terminal width, so a clock shape in the middle of a
/// pane's line is followed by the rest of that row. Only the bar's own clock is flush
/// against the right edge, and only that one is the wall clock a snapshot cannot pin.
#[test]
fn only_a_flush_right_clock_is_stripped() {
    let width = 40;
    let pane_line = format!("{:width$}", "$ make -j 12:34");
    let bar_line = format!("{:>width$}", "<q> QUIT      14:32 ");
    let grid = format!("{pane_line}\n{bar_line}\n");

    let stripped = strip_status_bar_clock(&grid);
    assert!(
        stripped.contains("$ make -j 12:34"),
        "a pane's own line was rewritten: {stripped:?}"
    );
    assert!(
        !stripped.contains("14:32"),
        "the bar's clock survived: {stripped:?}"
    );
}

/// A nested session draws a second bar inside a pane, so its clock ends against the pane
/// border and the host's own row runs on past it. The border and what follows are put back.
#[test]
fn a_nested_bars_clock_is_stripped_and_the_border_kept() {
    let stripped = strip_status_bar_clock(" <q> QUIT      14:32 │        \n");
    assert!(!stripped.contains("14:32"), "{stripped:?}");
    assert!(stripped.contains('│'), "{stripped:?}");
}

/// The date half is what a narrow terminal sheds first, so both shapes have to go.
#[test]
fn the_date_half_goes_with_the_time() {
    let stripped = strip_status_bar_clock(" <q> QUIT   14:32  Fri 5 Sep \n");
    assert_eq!(stripped, " <q> QUIT    \n");
}

/// A longer number that happens to end in a clock shape - a byte count, a duration - is
/// not a clock.
#[test]
fn a_longer_number_ending_in_a_clock_shape_is_left_alone() {
    let line = " downloaded 112:34 \n";
    assert_eq!(strip_status_bar_clock(line), line);
}

#[test]
fn selecting_a_pty_spawn_by_identity_preserves_other_registrations() {
    use yinz_types::internal_ids::TerminalId;
    let mut session = TestRunner::new(crate::TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified("layout { pane; pane; }".into()))
        .start();
    let shared = &session.fake_server_os_api.shared_ptys;
    shared.wait_for("both commands registered", |registry| {
        (registry.spawn_queue.len() == 2).then_some(())
    });
    shared.mutate(|registry| {
        // Model the second worker winning the race, regardless of this run's scheduling.
        registry
            .spawn_queue
            .make_contiguous()
            .sort_by(|a, b| b.cmp(a));
    });
    let first = session.expect_pty_spawn_for(TerminalId::new(0));
    let second = session.expect_pty_spawn();
    assert_eq!(first.terminal_id(), TerminalId::new(0));
    assert_eq!(second.terminal_id(), TerminalId::new(1));
    assert!(shared.read(|registry| registry.spawn_queue.is_empty()));
    session.quit();
}

/// Nextest ends a test that takes too long with these signals to its process group.
#[test]
fn killed_test_leaves_no_pane_of_its_plugin_server() {
    use nix::{
        errno::Errno,
        sys::signal::{kill, killpg, Signal},
        unistd::Pid,
    };
    use std::os::unix::process::CommandExt;
    const PROBE_ENV: &str = "YINZ_TEST_KILLED_PLUGIN_SERVER_PROBE";
    if let Some(report) = std::env::var_os(PROBE_ENV) {
        let report = PathBuf::from(report);
        let session = TestRunner::new(crate::TERMINAL_SIZE)
            .with_config("detachable_panes true\nload_plugins clear-defaults=true {}")
            .with_layout(LayoutInfo::Stringified("layout { pane; }".into()))
            // The parent of the shell is the pane's supervisor.
            .start_with_plugin_server(&format!(
                "#!/bin/sh\necho $PPID > '{0}.new'\nmv '{0}.new' '{0}'\necho ready\nexec cat\n",
                report.display()
            ));
        session.wait_until("probe session loaded", |grid| grid.contains("ready"));
        loop {
            std::thread::park();
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let report = directory.path().join("supervisor");
    let mut owner = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runner::tests::killed_test_leaves_no_pane_of_its_plugin_server",
            "--nocapture",
        ])
        .env(PROBE_ENV, &report)
        .process_group(0)
        .spawn()
        .unwrap();
    let group = Pid::from_raw(owner.id().try_into().unwrap());
    let started = observed("the probe's pane", || {
        assert!(owner.try_wait().unwrap().is_none(), "the probe ended");
        std::fs::read_to_string(&report).ok()
    });
    let supervisor = Pid::from_raw(started.trim().parse().unwrap());
    kill(supervisor, None).unwrap();
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        // The first one can already have ended the whole group.
        let _ = killpg(group, signal);
    }
    owner.wait().unwrap();
    observed("the pane's supervisor to exit", || {
        (kill(supervisor, None) == Err(Errno::ESRCH)).then_some(())
    });
}

/// Another process's progress, which nothing announces to this one.
fn observed<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    loop {
        if let Some(seen) = probe() {
            return seen;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}
