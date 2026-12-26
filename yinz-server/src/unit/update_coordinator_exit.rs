use super::*;
use std::io::Write;
use yinz_bus::{channels::SenderWithContext, migration::ScreenRequest};
use yinz_types::input::cli_assets::CliAssets;

/// Starts an update whose coordinator records `phase` and exits without another word to the
/// session. Returns what the session's screen then receives.
fn screen_after_coordinator_exit(phase: &str) -> (String, Vec<ScreenInstruction>) {
    let root = tempfile::tempdir().unwrap();
    let data_dir = root.path().join("data");
    let mut session = crate::session_shutdown_tests::empty_session();
    let (to_screen, screen) = yinz_bus::channels::unbounded();
    session.senders.to_screen = Some(SenderWithContext::new(to_screen));
    session.senders.context = Some(crate::test_context());
    let context = session.senders.context().unwrap();
    std::fs::create_dir_all(context.paths.socket_dir()).unwrap();
    let socket = context
        .paths
        .socket_dir()
        .join(session.senders.session.current().as_str());
    let record = yinz_runtime::session_update::record(&data_dir, &socket).unwrap();
    // The coordinator lives until the test closes this pipe, so `start` always finds its journal.
    let held = root.path().join("held");
    nix::unistd::mkfifo(&held, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let coordinator = root.path().join("coordinator");
    yinz_test_support::write_warm_script(
        &coordinator,
        &format!(
            "#!/bin/sh\n[ \"$1\" = {} ] || exit 0\nmkdir -p \"$3/updates/$4\"\n\
             printf '{{\"operation\":\"%s\",\"phase\":\"{phase}\"}}' \"$4\" > \"$3/updates/$4/journal.json\"\n\
             printf '\"%s\"' \"$4\" > '{}.new'\nmv '{}.new' '{}'\nread -r _ < '{}'\n",
            session_update::COORDINATOR_ARG,
            record.display(),
            record.display(),
            record.display(),
            held.display(),
        ),
    );
    let mut state = SessionState::new();
    state.update_startup_assets = Some(CliAssets {
        data_dir: Some(data_dir),
        ..Default::default()
    });
    state.update_executable = Some(coordinator);
    let operation = uuid::Uuid::new_v4().to_string();
    let reply = handle(
        session_update::Request {
            token: "token".into(),
            operation: operation.clone(),
            command: session_update::Command::Start,
        },
        ClientId::new(1),
        &Arc::new(RwLock::new(state)),
        &Arc::new(RwLock::new(Some(session))),
    );
    assert_eq!(reply.result.unwrap()["phase"], phase);
    let mut held = std::fs::OpenOptions::new().write(true).open(held).unwrap();
    held.write_all(b"exit\n").unwrap();
    drop(held);
    // Every sender is gone once the thread that waited for the coordinator has finished.
    let mut received = Vec::new();
    loop {
        match screen.recv_timeout(yinz_test_support::default_timeout()) {
            // The session itself was dropped with `handle`'s arguments.
            Ok((ScreenInstruction::Exit, _)) => {},
            Ok((instruction, _)) => {
                if let ScreenInstruction::SessionMigration(ScreenRequest::Abort { reply, .. }) =
                    &instruction
                {
                    reply.send(Ok(())).unwrap();
                }
                received.push(instruction);
            },
            Err(yinz_bus::channels::RecvTimeoutError::Disconnected) => break,
            Err(error) => panic!("the coordinator's exit was not handled: {error}"),
        }
    }
    (operation, received)
}

#[test]
fn coordinator_that_dies_before_the_transfer_leaves_the_session_usable() {
    for phase in ["Prepare", "Quiesce"] {
        let (operation, received) = screen_after_coordinator_exit(phase);
        assert!(
            matches!(received.first(), Some(ScreenInstruction::SessionMigration(
                ScreenRequest::Abort { operation: aborted, .. }
            )) if *aborted == operation),
            "{phase}: {received:?}"
        );
        assert!(
            matches!(received.last(), Some(ScreenInstruction::Notify(text, ..))
                if text.contains("--recover")),
            "{phase}: {received:?}"
        );
    }
}

#[test]
fn coordinator_exit_leaves_terminals_that_may_have_moved_to_recovery() {
    // An update that ended reopened the session itself, or handed it over.
    for phase in [
        "Transfer",
        "Recovering",
        "RecoveryRequired",
        "Failed",
        "Complete",
    ] {
        let (_, received) = screen_after_coordinator_exit(phase);
        assert!(received.is_empty(), "{phase}: {received:?}");
    }
}

/// The update stays filed under the name that the session had when it started, also once it has
/// ended and the session starts its next one under its own name.
#[test]
fn renamed_session_reports_its_finished_update() {
    let root = tempfile::tempdir().unwrap();
    let session = crate::session_shutdown_tests::empty_session();
    let name = session.senders.session.current().to_string();
    let data = Arc::new(RwLock::new(Some(session)));
    let sockets = session_paths(&data).unwrap().socket_dir().to_path_buf();
    std::fs::create_dir_all(&sockets).unwrap();
    let started = sockets.join("started");
    let mut state = SessionState::new();
    state.update_startup_assets = Some(CliAssets {
        data_dir: Some(root.path().to_path_buf()),
        ..Default::default()
    });
    state.update_executable = Some("/installed/yinz".into());
    let state = Arc::new(RwLock::new(state));
    let status = || active_status(ClientId::new(1), &state, &data).unwrap();
    assert!(status().contains("No Yinz update"), "{}", status());

    let operation = uuid::Uuid::new_v4().to_string();
    let directory = root.path().join("updates").join(&operation);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        yinz_runtime::session_update::record(root.path(), &started).unwrap(),
        serde_json::to_vec(&operation).unwrap(),
    )
    .unwrap();
    for phase in ["Transfer", "Complete", "Failed"] {
        std::fs::write(
            directory.join("journal.json"),
            serde_json::to_vec(&serde_json::json!({
                "operation": operation, "phase": phase, "source_socket": started,
                "source": {"session": name}, "release": {"tag_name": "v9.9.9"},
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(
            status().contains(&format!("Yinz update {operation}: {phase}")),
            "{phase}: {}",
            status()
        );
    }
}

#[test]
fn renamed_session_keeps_the_update_it_started() {
    let root = tempfile::tempdir().unwrap();
    let data = Arc::new(RwLock::new(Some(
        crate::session_shutdown_tests::empty_session(),
    )));
    let sockets = session_paths(&data).unwrap().socket_dir().to_path_buf();
    std::fs::create_dir_all(&sockets).unwrap();
    let started = sockets.join("started");
    let mut state = SessionState::new();
    state.update_control_socket = Some(started.clone());
    let state = Arc::new(RwLock::new(state));
    let current = || control_socket("renamed", root.path(), &state, &data).unwrap();

    let operation = uuid::Uuid::new_v4().to_string();
    let directory = root.path().join("updates").join(&operation);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        yinz_runtime::session_update::record(root.path(), &started).unwrap(),
        serde_json::to_vec(&operation).unwrap(),
    )
    .unwrap();
    for (phase, expected) in [
        ("Prepare", &started),
        ("Complete", &sockets.join("renamed")),
        ("Failed", &sockets.join("renamed")),
    ] {
        std::fs::write(
            directory.join("journal.json"),
            serde_json::to_vec(&serde_json::json!({"operation": operation, "phase": phase}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(&current(), expected, "{phase}");
    }
    // An update whose journal is gone cannot be continued, so it hides nothing.
    std::fs::remove_file(directory.join("journal.json")).unwrap();
    assert_eq!(current(), sockets.join("renamed"));

    // The replacement of a renamed session did not start the update, but has to show it, and
    // finish it when asked to update again.
    let journal = |phase: &str| {
        serde_json::json!({
            "operation": operation, "phase": phase, "source_socket": started,
            "source": {"session": "renamed"},
        })
    };
    state.write().unwrap().update_control_socket = None;
    for (phase, expected) in [
        ("RecoveryRequired", &started),
        ("Complete", &sockets.join("renamed")),
    ] {
        std::fs::write(
            directory.join("journal.json"),
            serde_json::to_vec(&journal(phase)).unwrap(),
        )
        .unwrap();
        assert_eq!(&current(), expected, "{phase}");
    }
}

const STILL_RUNNING: &str = "the source build is still running as process 7; its log is at /log";

/// A build of a source update, recorded by the server `source`, and a session that asks for
/// `command`. A coordinator that is asked to settle the first does it with `phase`, or fails with
/// [`STILL_RUNNING`] if that is `None`. `coordinated` if one already runs. Returns the operation
/// that the session asked for, the answer, and the operation on record afterwards.
fn start_after_build(
    command: session_update::Command,
    phase: Option<&str>,
    source: &str,
    coordinated: bool,
) -> (String, Result<serde_json::Value, String>, String) {
    let root = tempfile::tempdir().unwrap();
    let data_dir = root.path().join("data");
    let mut session = crate::session_shutdown_tests::empty_session();
    session.senders.context = Some(crate::test_context());
    let context = session.senders.context().unwrap();
    std::fs::create_dir_all(context.paths.socket_dir()).unwrap();
    let socket = context
        .paths
        .socket_dir()
        .join(session.senders.session.current().as_str());
    let record = yinz_runtime::session_update::record(&data_dir, &socket).unwrap();
    let abandoned = uuid::Uuid::new_v4().to_string();
    let directory = data_dir.join("updates").join(&abandoned);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(&record, serde_json::to_vec(&abandoned).unwrap()).unwrap();
    std::fs::write(
        directory.join("journal.json"),
        serde_json::to_vec(&serde_json::json!({
            "operation": abandoned, "phase": "Discover", "source_build": true,
            "source": {"server_instance": source},
        }))
        .unwrap(),
    )
    .unwrap();
    let running = coordinator_lock(&record).unwrap();
    if coordinated {
        running.try_lock().unwrap();
    }
    let coordinator = root.path().join("coordinator");
    yinz_test_support::write_warm_script(
        &coordinator,
        &format!(
            "#!/bin/sh\n[ \"$1\" = {} ] || exit 0\n\
             if [ \"$5\" = {} ]; then phase={}; else phase=Failed; fi\n\
             if [ -z \"$phase\" ]; then echo 'Error: {STILL_RUNNING}' >&2; exit 1; fi\n\
             mkdir -p \"$3/updates/$4\"\ncd \"$3/updates/$4\"\n\
             printf '{{\"operation\":\"%s\",\"phase\":\"%s\",\"source_build\":%s}}' \\\n\
             \"$4\" \"$phase\" \"$([ \"$5\" = {} ] && echo true || echo false)\" > journal.new\n\
             mv journal.new journal.json\n\
             printf '\"%s\"' \"$4\" > '{}.new'\nmv '{}.new' '{}'\n",
            session_update::COORDINATOR_ARG,
            session_update::SETTLE_ARG,
            phase.unwrap_or_default(),
            session_update::SETTLE_ARG,
            record.display(),
            record.display(),
            record.display(),
        ),
    );
    let mut state = SessionState::new();
    state.update_startup_assets = Some(CliAssets {
        data_dir: Some(data_dir),
        ..Default::default()
    });
    state.update_executable = Some(coordinator);
    let requested = uuid::Uuid::new_v4().to_string();
    let reply = handle(
        session_update::Request {
            token: "token".into(),
            operation: requested.clone(),
            command,
        },
        ClientId::new(1),
        &Arc::new(RwLock::new(state)),
        &Arc::new(RwLock::new(Some(session))),
    );
    let recorded = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    (requested, reply.result, recorded)
}

#[test]
fn an_abandoned_source_build_is_settled_before_a_release_update_is_refused() {
    use session_update::Command::Start;
    let (requested, started, _) = start_after_build(Start, Some("Failed"), "gone", false);
    assert_eq!(started.unwrap()["operation"], requested);

    let own = identity().server_instance;
    for (phase, source, coordinated) in [
        // Its session turns out to be alive.
        ("Discover", "gone", false),
        // Nobody is asked to settle what is not abandoned.
        ("Failed", own.as_str(), false),
        ("Failed", "gone", true),
    ] {
        let (_, refused, _) = start_after_build(Start, Some(phase), source, coordinated);
        let error = refused.unwrap_err();
        assert!(error.contains("already in progress"), "{error}");
    }
}

/// There is nothing to cancel, and nothing starts. The session has to say what it waits for.
#[test]
fn a_request_to_update_says_why_an_abandoned_source_build_cannot_be_settled() {
    use session_update::Command;
    for command in [
        Command::Start,
        Command::StartPrerelease,
        Command::StartSource,
    ] {
        let (requested, refused, recorded) = start_after_build(command, None, "gone", false);
        assert_eq!(refused.unwrap_err(), STILL_RUNNING);
        assert_ne!(recorded, requested);
    }
}
