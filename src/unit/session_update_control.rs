use super::*;

fn record_interrupted_update(socket: &Path, source: &mut Peer, data: &Path, phase: &str) -> String {
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = data.join("updates").join(&operation);
    fs::create_dir_all(&directory).unwrap();
    let inventory = source
        .request(&operation, UpdateCommand::Inventory)
        .unwrap();
    let socket = yinz_runtime::session_update::canonical_socket(socket).unwrap();
    let journal = serde_json::json!({
        "format":1, "operation":operation, "phase":phase, "source_build":false, "channel":"Stable",
        "source_socket":socket, "replacement_socket":socket.with_file_name(format!(".update-{operation}")),
        "source":inventory, "migration":null, "release":{"tag_name":"v0.1.1", "assets":[]},
        "participants":[], "snapshot":directory.join("snapshot.json"), "mapping":null,
        "restarted_clients":[], "disconnected_clients":[], "restart_required":[],
        "errors":[]
    });
    fs::write(
        directory.join("journal.json"),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    fs::write(
        yinz_runtime::session_update::record(data, &socket).unwrap(),
        serde_json::to_vec(&operation).unwrap(),
    )
    .unwrap();
    operation
}

#[test]
fn external_recovery_reopens_input_before_installation_staging() {
    let (session, pids) = setup_with_data_dir(Some("custom-data"));
    let data = session.0.path().join("custom-data");
    let recover = [
        "--data-dir",
        data.to_str().unwrap(),
        "--session",
        NAME,
        "update",
        "--recover",
    ];
    let missing = session.run(&recover);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("no recorded update"));

    let mut source = Peer::connect(&session.socket());
    let default_data = session.0.path().join(if cfg!(target_os = "macos") {
        "home/Library/Application Support/org.Yinz-Contributors.Yinz"
    } else {
        "data/yinz"
    });
    let other =
        record_interrupted_update(&session.socket(), &mut source, &default_data, "Complete");
    let operation = record_interrupted_update(&session.socket(), &mut source, &data, "Prepare");
    source.prepare_update(&operation);
    drop(source); // The coordinator disappears with the source still gated.
    let write = [
        "action",
        "write-chars",
        "--pane-id",
        "terminal_0",
        "input-after-recovery\n",
    ];
    let gated = session.run(&write);
    assert!(!gated.status.success());
    assert!(String::from_utf8_lossy(&gated.stderr).contains("session is updating Yinz"));
    let default = session.success(&["update", "--recover", "--session", NAME]);
    assert!(String::from_utf8_lossy(&default.stdout).contains(&other));
    assert!(String::from_utf8_lossy(&default.stdout).contains("already up to date"));
    let conflict = session.run(&[
        "--data-dir",
        data.to_str().unwrap(),
        "--session",
        "other",
        "update",
        "--recover",
        "--session",
        NAME,
    ]);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("conflicting --session values"));
    let mut pending = yinz_runtime::session_update::read_active(&data, &session.socket())
        .unwrap()
        .unwrap();
    assert_eq!(pending["phase"], "Prepare");
    // The installation is temporarily unavailable during rollback. Its path and
    // the original preparation diagnostic both contain terminal controls.
    let executable = session.0.path().join("missing\tinstallation");
    let cause = "Preparation failed: refusing downgrade\r\nrelease\u{1b} unavailable";
    pending["errors"] = serde_json::json!([cause]);
    pending["participants"] = serde_json::json!([{
        "route": "Server", "state": "preparing", "installation": {
            "host": "local", "executable": executable, "data_dir": data,
            "running_version": "1.0.0", "installed_version": "1.0.0", "target": "test",
            "capabilities": {"build_version": "1.0.0", "client_server": 1, "ssh_bootstrap": 1,
                             "update": 1, "migration": 1}
        }
    }]);
    fs::write(
        data.join("updates").join(&operation).join("journal.json"),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    let failed = session.run(&recover);
    assert!(!failed.status.success());
    let progress = String::from_utf8(failed.stderr).unwrap();
    assert!(
        progress.contains(NAME) && progress.contains(&operation) && progress.contains("Prepare"),
        "{progress}"
    );
    let pending = yinz_runtime::session_update::read_active(&data, &session.socket())
        .unwrap()
        .unwrap();
    assert_eq!(pending["phase"], "RecoveryRequired");
    let retry_error = pending["errors"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    assert!(
        retry_error.contains("missing\tinstallation"),
        "{retry_error:?}"
    );
    assert!(
        progress.contains(&retry_error.escape_debug().to_string()),
        "{progress:?}"
    );
    assert!(!progress.contains('\t'), "{progress:?}");

    fs::copy("/usr/bin/true", &executable).unwrap();
    let result = session.success(&recover);
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(output.contains(&operation));
    assert!(output.contains("previous installation was restored"));
    let reason = output.find(&cause.escape_debug().to_string()).unwrap();
    assert!(reason < output.find("Start a new update").unwrap());
    assert!(
        !output.contains("missing") && !output.contains(['\r', '\u{1b}']),
        "{output:?}"
    );
    let repeat = session.success(&[
        "--data-dir",
        data.to_str().unwrap(),
        "--session",
        NAME,
        "update",
        "--recover",
        "--session",
        NAME,
    ]);
    assert_eq!(String::from_utf8(repeat.stdout).unwrap(), output);
    let journal = yinz_runtime::session_update::read_active(&data, &session.socket())
        .unwrap()
        .unwrap();
    assert_eq!(journal["operation"], operation);
    assert_eq!(journal["phase"], "Failed");
    assert_eq!(journal["source_restored"], true);
    assert_eq!(journal["errors"], pending["errors"]);
    assert_eq!(journal["errors"][0], cause);
    let default_journal =
        yinz_runtime::session_update::read_active(&default_data, &session.socket())
            .unwrap()
            .unwrap();
    assert_eq!(default_journal["operation"], other);
    assert_eq!(default_journal["phase"], "Complete");
    assert_alive(&pids);
    session.success(&write);
    assert_terminal_output(
        &session,
        yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
        "input-after-recovery",
    );
}

#[test]
fn named_recovery_reports_source_build_before_the_server_answers() {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::{fd::AsFd, unix::net::UnixListener};

    let (session, _) = setup();
    let data = session.0.path().join("source\tdata");
    let mut source = Peer::connect(&session.socket());
    let socket = session.socket().with_file_name("interrupted");
    let listener = UnixListener::bind(&socket).unwrap();
    let operation = record_interrupted_update(&socket, &mut source, &data, "Discover");
    let directory = data.join("updates").join(&operation);
    let mut journal = yinz_runtime::session_update::read_active(&data, &socket)
        .unwrap()
        .unwrap();
    journal["source_build"] = true.into();
    // The borrowed inventory identifies the running server, which recovery would find under any
    // name. The one that this update recorded is gone.
    journal["source"]["server_instance"] = "gone".into();
    fs::write(
        directory.join("journal.json"),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    let progress = session.0.path().join("progress");
    let child = session
        .command()
        .arg("--data-dir")
        .arg(&data)
        .args(["update", "--recover", "--session", "interrupted"])
        .stderr(fs::File::create(&progress).unwrap())
        .spawn()
        .unwrap();
    // An incoming connection fences the startup message. Hold the capability
    // reply until after sampling stderr, regardless of how quickly the CLI starts.
    let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    assert_eq!(poll(&mut fds, 30_000u16).unwrap(), 1);
    let output = fs::read_to_string(&progress).unwrap();
    drop(listener);
    assert!(!child.wait_with_output().unwrap().status.success());
    for expected in [
        "interrupted",
        &operation,
        "Discover",
        "Yinz source update pane",
        &directory
            .join("source/build.log")
            .to_string_lossy()
            .escape_debug()
            .to_string(),
    ] {
        assert!(output.contains(expected), "{output}");
    }
    assert!(!output.contains('\t'), "{output:?}");
    let repeat = session.success(&[
        "--data-dir",
        data.to_str().unwrap(),
        "update",
        "--recover",
        "--session",
        "interrupted",
    ]);
    let output = String::from_utf8(repeat.stdout).unwrap();
    assert!(
        output.contains("The update did not take effect"),
        "{output}"
    );
    let reason = output.find("the source server is unavailable").unwrap();
    assert!(
        reason < output.find("Start a new update").unwrap(),
        "{output}"
    );
}

#[test]
fn named_recovery_reports_committed_handoff_on_completion_and_repeat() {
    let (session, _) = setup();
    let data = session.0.path().join("data/yinz");
    let mut source = Peer::connect(&session.socket());
    let operation = record_interrupted_update(&session.socket(), &mut source, &data, "Commit");
    // Both recorded servers have exited. Recovery can finish the committed
    // handoff even if a different server now owns the original socket.
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    assert!(child.wait().unwrap().success());
    let mut journal = yinz_runtime::session_update::read_active(&data, &session.socket())
        .unwrap()
        .unwrap();
    journal["source"]["server_pid"] = pid.into();
    journal["replacement_identity"] = serde_json::json!({
        "server_pid":pid, "server_instance":"exited-replacement"
    });
    journal["handoff_committed"] = true.into();
    fs::write(
        data.join("updates").join(&operation).join("journal.json"),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    for _ in 0..2 {
        let result = session.success(&[
            "--data-dir",
            data.to_str().unwrap(),
            "update",
            "--recover",
            "--session",
            NAME,
        ]);
        let output = String::from_utf8(result.stdout).unwrap();
        assert!(output.contains(&operation));
        assert!(output.contains("updated installation was kept"));
        let journal = yinz_runtime::session_update::read_active(&data, &session.socket())
            .unwrap()
            .unwrap();
        assert_eq!(journal["phase"], "Complete");
    }
}

#[test]
fn active_stable_update_rejects_prerelease_and_source_starts_even_during_launch() {
    let (session, pids) = setup();
    let mut source = Peer::connect(&session.socket());
    let data = session.0.path().join("data/yinz");
    let operation = record_interrupted_update(&session.socket(), &mut source, &data, "Discover");
    let record = yinz_runtime::session_update::record(&data, &session.socket()).unwrap();
    // Both fast paths must enforce the same choice: launch in progress and an
    // already running coordinator, as well as an idle interrupted operation.
    for extension in [None, Some("launch"), Some("lock")] {
        let _lock = extension.map(|extension| {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(record.with_extension(extension))
                .unwrap();
            lock.lock().unwrap();
            lock
        });
        for command in [UpdateCommand::StartPrerelease, UpdateCommand::StartSource] {
            let error = source
                .request(&uuid::Uuid::new_v4().to_string(), command)
                .unwrap_err();
            assert!(
                error.contains("stable update is already in progress; cancel it first"),
                "{error}"
            );
        }
        let status = source.request(&operation, UpdateCommand::Status).unwrap();
        assert_eq!(status["operation"], operation);
        assert_eq!(status["phase"], "Discover");
        assert_eq!(status["channel"], "Stable");
    }
    assert_alive(&pids);
}

/// Record an update in Discover whose session is gone. Returns its operation and its journal.
fn record_abandoned_update(session: &Session, source: &mut Peer, data: &Path) -> (String, PathBuf) {
    let abandoned = record_interrupted_update(&session.socket(), source, data, "Discover");
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let path = data.join("updates").join(&abandoned).join("journal.json");
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["source"]["server_pid"] = pid.into();
    journal["source"]["server_instance"] = "gone".into();
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    (abandoned, path)
}

/// The session that started the update is gone, and one with the same name asks for another kind.
#[test]
fn update_of_a_dead_source_in_discovery_gives_way_to_one_of_another_kind() {
    let (session, pids) = setup();
    let mut source = Peer::connect(&session.socket());
    let data = session.0.path().join("data/yinz");
    let (_, path) = record_abandoned_update(&session, &mut source, &data);
    let operation = uuid::Uuid::new_v4().to_string();
    let started = source
        .request(&operation, UpdateCommand::StartSource)
        .unwrap();
    assert_eq!(started["operation"], operation);
    assert_eq!(started["source_build"], true);
    let settled: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(settled["phase"], "Failed");
    assert_alive(&pids);
}

/// The compiler of a source build can outlive the session that started it.
#[test]
fn a_build_that_outlives_its_session_is_named_to_whoever_asks_for_an_update() {
    let (session, pids) = setup();
    let mut source = Peer::connect(&session.socket());
    let data = session.0.path().join("data/yinz");
    let (abandoned, path) = record_abandoned_update(&session, &mut source, &data);
    let read =
        || -> serde_json::Value { serde_json::from_slice(&fs::read(&path).unwrap()).unwrap() };
    let mut journal = read();
    journal["source_build"] = true.into();
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let build = path.with_file_name("source");
    fs::create_dir_all(build.join("checkout")).unwrap();
    fs::write(build.join("launch.json"), "{}").unwrap();
    // Reads until this test has ended, however it ends.
    let mut compiler = Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let started = yinz_process::liveness::incarnation(compiler.id())
        .unwrap()
        .started;
    fs::write(
        build.join("process.json"),
        serde_json::json!({"pid": compiler.id(), "start": started.to_string()}).to_string(),
    )
    .unwrap();

    for command in [
        UpdateCommand::Start,
        UpdateCommand::StartPrerelease,
        UpdateCommand::StartSource,
    ] {
        let error = source
            .request(&uuid::Uuid::new_v4().to_string(), command)
            .unwrap_err();
        let running = format!("is still running as process {}", compiler.id());
        assert!(error.contains(&running), "{error}");
        assert!(
            error.contains(build.join("build.log").to_str().unwrap()),
            "{error}"
        );
        let journal = read();
        assert_eq!(journal["phase"], "Discover");
        let updates = fs::read_dir(data.join("updates")).unwrap();
        let started = updates
            .filter(|entry| entry.as_ref().unwrap().path().is_dir())
            .count();
        assert_eq!(started, 1, "only {abandoned} is recorded");
    }

    compiler.kill().unwrap();
    compiler.wait().unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let started = source
        .request(&operation, UpdateCommand::StartSource)
        .unwrap();
    assert_eq!(started["operation"], operation);
    assert_eq!(read()["phase"], "Failed");
    assert_alive(&pids);
}
