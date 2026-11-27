use super::*;

fn record_interrupted_update(
    session: &Session,
    source: &mut Peer,
    data: &Path,
    phase: &str,
) -> String {
    let operation = uuid::Uuid::new_v4().to_string();
    let directory = data.join("updates").join(&operation);
    fs::create_dir_all(&directory).unwrap();
    let inventory = source
        .request(&operation, UpdateCommand::Inventory)
        .unwrap();
    let socket = yinz_runtime::session_update::canonical_socket(&session.socket()).unwrap();
    let journal = serde_json::json!({
        "format":1, "operation":operation, "phase":phase, "source_build":false, "channel":"Stable",
        "source_socket":socket, "replacement_socket":socket.with_file_name(format!(".update-{operation}")),
        "source":inventory, "migration":null, "release":{"tag_name":"v0.1.1", "assets":[]},
        "participants":[], "snapshot":directory.join("snapshot.json"), "mapping":null,
        "restarted_clients":[], "disconnected_clients":[], "restart_required":[],
        "errors":["source server is newer than the selected release; refusing downgrade"]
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
        "update",
        "--recover",
        "--session",
        NAME,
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
    let other = record_interrupted_update(&session, &mut source, &default_data, "Complete");
    let operation = record_interrupted_update(&session, &mut source, &data, "Prepare");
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
    let result = session.success(&recover);
    assert!(String::from_utf8_lossy(&result.stdout).contains(&operation));
    let journal = yinz_runtime::session_update::read_active(&data, &session.socket())
        .unwrap()
        .unwrap();
    assert_eq!(journal["operation"], operation);
    assert_eq!(journal["phase"], "Failed");
    assert_eq!(journal["source_restored"], true);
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
fn active_stable_update_rejects_prerelease_and_source_starts_even_during_launch() {
    let (session, pids) = setup();
    let mut source = Peer::connect(&session.socket());
    let data = session.0.path().join("data/yinz");
    let operation = record_interrupted_update(&session, &mut source, &data, "Discover");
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
