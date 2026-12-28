use super::super::journal::{Phase, Store};

#[test]
fn participant_states_keep_format_one_names_and_rollback_rules() {
    use super::super::journal::ParticipantState::{self, *};
    for (state, name) in [
        (Inventoried, "inventoried"),
        (Preparing, "preparing"),
        (Prepared, "prepared"),
        (Publishing, "publishing"),
        (Published, "published"),
        (Committed, "committed"),
        (RolledBack, "rolled_back"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<ParticipantState>(name.into()).unwrap(),
            state
        );
        assert_eq!(state.prepare_unconfirmed(), name == "preparing");
        assert_eq!(
            state.rollback_complete(),
            matches!(name, "inventoried" | "rolled_back")
        );
    }
    assert!(serde_json::from_value::<ParticipantState>("unknown".into()).is_err());
}

#[test]
fn relative_data_directory_and_interrupted_snapshot_become_absolute() {
    use yinz_types::session_migration::{
        MigrationPhase, SessionMigrationInventory, SessionMigrationSnapshot,
        SESSION_MIGRATION_FORMAT,
    };
    let cwd = std::env::current_dir().unwrap();
    let root = tempfile::tempdir_in(&cwd).unwrap();
    let data = root.path().strip_prefix(&cwd).unwrap().join("data");
    let socket = root.path().join("session");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&socket, &data, &operation).unwrap();
    assert!(store.directory.is_absolute());
    assert_eq!(
        store.journal.snapshot,
        store.directory.join("snapshot.json")
    );
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory: SessionMigrationInventory {
            format: SESSION_MIGRATION_FORMAT,
            session_name: "session".into(),
            instance_id: uuid::Uuid::new_v4().to_string(),
            tabs: vec![],
            clients: vec![],
            remote_hosts: vec![],
            global_last_active_tab: yinz_types::internal_ids::TabId::new(0),
            tab_group_preferences: vec![],
            paneless_plugins: vec![],
            display_size: None,
        },
        phase: MigrationPhase::Prepared,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
    };
    yinz_bus::migration::save_snapshot(&store.journal.snapshot, &snapshot).unwrap();
    // A legacy writer may have started in a different directory. The name
    // belongs to the operation even when the old relative prefix is stale.
    store.journal.snapshot = std::path::Path::new("previous-cwd")
        .join(&data)
        .join("updates")
        .join(&operation)
        .join("snapshot.json");
    store.phase(Phase::Prepare).unwrap();
    drop(store);
    let store = Store::open(&socket, &data, &uuid::Uuid::new_v4().to_string()).unwrap();
    assert_eq!(store.journal.operation, operation);
    assert!(store.directory.is_absolute());
    assert_eq!(
        store.journal.snapshot,
        store.directory.join("snapshot.json")
    );
    assert!(store.journal.snapshot.is_file());
    yinz_bus::migration::save_snapshot(&store.journal.snapshot, &snapshot).unwrap();
    let persisted: super::super::journal::Journal =
        serde_json::from_slice(&std::fs::read(store.directory.join("journal.json")).unwrap())
            .unwrap();
    assert_eq!(persisted.format, 1);
    assert_eq!(persisted.snapshot, store.journal.snapshot);
}

#[test]
fn interrupted_update_reuses_pinned_operation_and_holds_session_lock() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut original = Store::open(&socket, &data, &operation).unwrap();
    original.journal.release = Some(serde_json::json!({"tag_name":"v1.2.3","assets":[]}));
    original.phase(Phase::Transfer).unwrap();
    assert!(Store::open(&socket, &data, &uuid::Uuid::new_v4().to_string()).is_err());
    drop(original);
    let retry = Store::open(&socket, &data, &uuid::Uuid::new_v4().to_string()).unwrap();
    assert_eq!(retry.journal.operation, operation);
    assert_eq!(retry.journal.phase, Phase::Transfer);
    assert_eq!(retry.journal.release.unwrap()["tag_name"], "v1.2.3");
}

#[test]
fn completed_update_allows_new_operation_and_old_acknowledgements_stay_separate() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let old = uuid::Uuid::new_v4().to_string();
    let new = uuid::Uuid::new_v4().to_string();
    let mut original = Store::open(&socket, &data, &old).unwrap();
    original.journal.handoff_committed = true;
    original.phase(Phase::Complete).unwrap();
    drop(original);
    let next = Store::open(&socket, &data, &new).unwrap();
    assert_eq!(next.journal.operation, new);
    assert_eq!(next.journal.phase, Phase::Discover);
    assert!(!next.journal.handoff_committed);
    let old_record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(data.join("updates").join(old).join("journal.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(old_record["phase"], "Complete");
}

#[test]
fn socket_aliases_cannot_start_concurrent_updates() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let sockets = root.path().join("sockets");
    std::fs::create_dir(&sockets).unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&sockets, &alias).unwrap();
    let data = root.path().join("data");
    let _owner = Store::open(
        &sockets.join("session"),
        &data,
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    assert!(Store::open(
        &alias.join("session"),
        &data,
        &uuid::Uuid::new_v4().to_string()
    )
    .is_err());
}

#[test]
fn obsolete_cancellation_marker_does_not_block_transfer() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&socket, &data, &operation).unwrap();
    store.phase(Phase::Prepare).unwrap();
    std::fs::write(store.directory.join("cancel"), b"").unwrap();
    drop(store);
    let mut retry = Store::open(&socket, &data, &operation).unwrap();
    assert_eq!(retry.journal.phase, Phase::Prepare);
    retry.phase(Phase::Transfer).unwrap();
    assert_eq!(retry.journal.phase, Phase::Transfer);
}

#[test]
fn historical_cancelled_journals_are_failed_and_allow_a_new_update() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&socket, &data, &operation).unwrap();
    let mut old = serde_json::to_value(&store.journal).unwrap();
    old["phase"] = "Cancelled".into();
    std::fs::write(
        store.directory.join("journal.json"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    let decoded: super::super::journal::Journal = serde_json::from_value(old).unwrap();
    assert_eq!(decoded.phase, Phase::Failed);
    assert_eq!(serde_json::to_value(decoded).unwrap()["phase"], "Failed");
    assert_eq!(
        yinz_runtime::session_update::read_active(&data, &socket)
            .unwrap()
            .unwrap()["phase"],
        "Failed"
    );
    drop(store);
    let next = uuid::Uuid::new_v4().to_string();
    let retry = Store::open(&socket, &data, &next).unwrap();
    assert_eq!(retry.journal.operation, next);
    assert_eq!(retry.journal.phase, Phase::Discover);
}

#[test]
fn retry_before_inventory_rejects_a_different_source_mode() {
    for source_build in [false, true] {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let socket = root.path().join("session");
        let data = root.path().join("data");
        let operation = uuid::Uuid::new_v4().to_string();
        let original = Store::open_with_source(&socket, &data, &operation, source_build).unwrap();
        assert_eq!(original.journal.phase, Phase::Discover);
        assert!(original.journal.source.is_none());
        drop(original);
        // A different palette action cannot silently resume the old mode.
        let error = Store::open_with_source(
            &socket,
            &data,
            &uuid::Uuid::new_v4().to_string(),
            !source_build,
        )
        .err()
        .unwrap();
        assert!(error
            .to_string()
            .contains("update is already in progress; cancel it first"));
        let retry = Store::open_with_source(&socket, &data, &operation, source_build).unwrap();
        assert_eq!(retry.journal.operation, operation);
        assert_eq!(retry.journal.source_build, source_build);
        assert!(retry.journal.release.is_none());
        assert!(retry.journal.source.is_none());
        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(retry.directory.join("journal.json")).unwrap())
                .unwrap();
        assert_eq!(stored["source_build"], source_build);
    }
}

#[test]
fn restored_update_reason_excludes_recovery_only_history() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let mut store = Store::open(
        &root.path().join("session"),
        root.path(),
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    let journal = &mut store.journal;
    journal.phase = Phase::Failed;
    journal.source_restored = true;
    let retry = "Reconnect its client and retry recovery";
    for cause in [
        None,
        Some("Preparation failed: missing release"),
        Some("Publication failed: installation changed"),
        Some("Handoff failed: could not adopt panes"),
    ] {
        journal.errors = cause.into_iter().map(str::to_owned).collect();
        journal.errors.push(format!("Recovery incomplete: {retry}"));
        journal.errors.push(retry.into());
        assert_eq!(journal.failed_update_reason(), cause);
        assert_eq!(journal.restored_session_ending(), None);
        // Nor is the end of the restored session a reason for the update to have failed.
        journal.errors.push(format!(
            "{}it ended",
            super::super::journal::RESTORED_SESSION_ENDED
        ));
        assert_eq!(journal.failed_update_reason(), cause);
        assert_eq!(journal.restored_session_ending(), Some("it ended"));
    }
}

#[test]
fn named_recovery_retires_unidentified_discovery_without_contacting_the_socket_owner() {
    use std::os::unix::net::UnixListener;
    use yinz_runtime::{PathInputs, RuntimePaths};

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    let name = "local\tsession";
    let socket = paths.socket_dir().join(name);
    let operation = uuid::Uuid::new_v4().to_string();
    drop(Store::open(&socket, paths.data_dir(), &operation).unwrap());

    // A different process has taken the name since the coordinator stopped.
    let owner = UnixListener::bind(&socket).unwrap();
    owner.set_nonblocking(true).unwrap();
    let error = super::super::recover_session(&paths, name, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains(&operation), "{error}");
    assert!(error.contains(name), "{error:?}");
    assert!(error.contains("Start a new update"), "{error}");
    let store = Store::open_active(&socket, paths.data_dir()).unwrap();
    assert_eq!(store.journal.phase, Phase::Failed);
    let reason = store.journal.errors.last().unwrap();
    assert!(reason.contains(name));
    assert_eq!(
        error,
        format!("{reason} Start a new update in the intended session.")
    );
    assert!(store.journal.source.is_none());
    drop(store);
    super::super::recover_session(&paths, name, None).unwrap();
    assert_eq!(
        owner.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let fresh = uuid::Uuid::new_v4().to_string();
    let store = Store::open_with_source(&socket, paths.data_dir(), &fresh, false).unwrap();
    assert_eq!(store.journal.operation, fresh);
    assert_eq!(store.journal.phase, Phase::Discover);
}

/// Records an update that was started in the session `started_as`, which was called `session` when
/// it completed and whose client `original` restarted. `age` orders the updates.
fn completed_update(
    paths: &yinz_runtime::RuntimePaths,
    started_as: &str,
    session: &str,
    original: u32,
    age: u64,
) -> String {
    let operation = uuid::Uuid::new_v4().to_string();
    let socket = paths.socket_dir().join(started_as);
    let mut store = Store::open(&socket, paths.data_dir(), &operation).unwrap();
    let original = yinz_types::data::ClientId::new(original);
    let journal = &mut store.journal;
    journal.source = Some(yinz_types::session_update::Inventory {
        session: session.into(),
        server_pid: std::process::id(),
        server_instance: "source".into(),
        executable: "/installed/yinz".into(),
        running_version: "1.0.0".into(),
        running_binary_sha256: None,
        assets: Default::default(),
        configuration: serde_json::json!(""),
        themes: None,
        clients: vec![],
    });
    journal.handoff_committed = true;
    journal.restart_attempted = vec![original];
    journal.restarted_clients = vec![original];
    store.phase(Phase::Complete).unwrap();
    let finished = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
    store.journal.finished_at = yinz_runtime::session_update::epoch_millis(finished);
    store.save().unwrap();
    operation
}

/// Showing or recovering an update, or an update of another session, writes a finished journal
/// again. That must not make it the latest one.
#[test]
fn finished_update_that_is_written_again_does_not_become_the_latest() {
    use yinz_runtime::{PathInputs, RuntimePaths};
    // Journals of older versions do not say when they finished.
    for recorded in [true, false] {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
        std::fs::create_dir_all(paths.socket_dir()).unwrap();
        let resume = |session: &str, original| {
            super::super::resume_client_update(&paths, session, None, original, 99)
        };
        let first = completed_update(&paths, "started", "renamed", 7, 300);
        let second = completed_update(&paths, "renamed", "renamed", 9, 100);
        if !recorded {
            for (operation, age) in [(&first, 300), (&second, 100)] {
                let path = paths
                    .data_dir()
                    .join("updates")
                    .join(operation)
                    .join("journal.json");
                let mut journal: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                journal.as_object_mut().unwrap().remove("finished_at");
                std::fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
                std::fs::File::open(&path)
                    .unwrap()
                    .set_modified(
                        std::time::SystemTime::now() - std::time::Duration::from_secs(age),
                    )
                    .unwrap();
            }
        }
        resume("renamed", 9).unwrap();
        super::super::recover_session(&paths, "started", None).unwrap();
        resume("started", 7).unwrap();
        resume("renamed", 9).unwrap();
    }
}

/// The window's notice gives the command with the session's current name, and the update is filed
/// under the one it started with. Both name it, before and after it completes.
#[test]
fn finished_update_is_found_under_either_name_of_its_session() {
    use yinz_runtime::{PathInputs, RuntimePaths};
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    let resume = |session: &str, original| {
        super::super::resume_client_update(&paths, session, None, original, 99)
    };
    let active = |session: &str| {
        yinz_runtime::session_update::read_active(
            paths.data_dir(),
            &paths.socket_dir().join(session),
        )
        .unwrap()
        .unwrap()["operation"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // An earlier session had the later name, and completed an update of its own.
    completed_update(&paths, "renamed", "renamed", 6, 300);
    completed_update(&paths, "started", "renamed", 7, 200);
    resume("started", 7).unwrap();
    resume("renamed", 7).unwrap();
    super::super::recover_session(&paths, "renamed", None).unwrap();
    let error = resume("renamed", 6).unwrap_err().to_string();
    assert!(error.contains("no recorded replacement attempt"), "{error}");
    let error = resume("other", 7).unwrap_err().to_string();
    assert!(error.contains("no recorded update"), "{error}");

    // A later session took the first name. The updates of both stay reachable.
    let later = completed_update(&paths, "started", "started", 8, 100);
    resume("renamed", 7).unwrap();
    assert_eq!(active("started"), later);
    resume("started", 8).unwrap();
}

#[test]
fn old_journals_default_to_stable_and_reject_prerelease_starts() {
    use yinz_types::session_update::ReleaseChannel;
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&socket, &data, &operation).unwrap();
    let path = store.directory.join("journal.json");
    let mut old = serde_json::to_value(&store.journal).unwrap();
    old.as_object_mut().unwrap().remove("channel");
    std::fs::write(path, serde_json::to_vec(&old).unwrap()).unwrap();
    drop(store);
    let error = Store::open_with_channel(
        &socket,
        &data,
        &uuid::Uuid::new_v4().to_string(),
        false,
        ReleaseChannel::Prerelease,
    )
    .err()
    .unwrap();
    assert!(error
        .to_string()
        .contains("stable update is already in progress; cancel it first"));
    let resumed = Store::open(&socket, &data, &operation).unwrap();
    assert_eq!(resumed.journal.channel, ReleaseChannel::Stable);
    assert_eq!(resumed.journal.operation, operation);
}

/// Journals of v0.1.3 and earlier do not say which process had a recorded pid.
#[test]
fn server_incarnations_are_absent_from_old_journals_and_survive_a_save() {
    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&socket, &data, &operation).unwrap();
    let written = serde_json::to_value(&store.journal).unwrap();
    for field in [
        "source_incarnation",
        "replacement_incarnation",
        "recovery_source_incarnation",
    ] {
        assert!(written.get(field).is_none(), "{field}");
    }
    drop(store);
    let mut store = Store::open(&socket, &data, &operation).unwrap();
    assert_eq!(store.journal.source_incarnation, None);
    let incarnation = yinz_process::liveness::incarnation(std::process::id()).unwrap();
    store.journal.source_incarnation = Some(incarnation.clone());
    store.journal.replacement_incarnation = Some(incarnation.clone());
    store.journal.recovery_source_incarnation = Some(incarnation.clone());
    store.save().unwrap();
    drop(store);
    let journal = Store::open(&socket, &data, &operation).unwrap().journal;
    assert_eq!(journal.source_incarnation, Some(incarnation.clone()));
    assert_eq!(journal.replacement_incarnation, Some(incarnation.clone()));
    assert_eq!(journal.recovery_source_incarnation, Some(incarnation));
}

/// Journals written before native restart (#257) have no native records and still open;
/// recorded paths survive a save and Complete discards whatever no launch claimed.
#[test]
fn native_restart_journal_records_default_for_old_journals() {
    use yinz_client::update::resume::{BoundRecord, ExecutableIdentity, Executables};
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let socket = root.path().join("session");
    let data = root.path().join("data");
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&socket, &data, &operation).unwrap();
    let path = store.directory.join("journal.json");
    let mut old = serde_json::to_value(&store.journal).unwrap();
    assert!(old
        .as_object_mut()
        .unwrap()
        .remove("native_records")
        .is_some());
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    drop(store);
    let mut store = Store::open(&socket, &data, &operation).unwrap();
    assert!(store.journal.native_records.is_empty());
    let original = yinz_types::data::ClientId::new(4);
    assert_eq!(store.journal.native_record(original), None);

    let records = root.path().join("records");
    yinz_runtime::shared::ensure_secure_dir(&records).unwrap();
    let running = ExecutableIdentity::current().unwrap();
    let record = BoundRecord::create_in(
        &records,
        uuid::Uuid::parse_str(&operation).unwrap(),
        original,
        Executables {
            forward: running,
            rollback: running,
        },
        &serde_json::json!({}),
    )
    .unwrap()
    .hand_off();
    store.journal.record_native(original, records.join("stale"));
    store.journal.record_native(original, record.clone());
    store.save().unwrap();
    drop(store);
    let mut store = Store::open(&socket, &data, &operation).unwrap();
    assert_eq!(
        store.journal.native_records,
        vec![(original, record.clone())],
        "one record per original, the latest kept"
    );
    assert!(record.exists());
    store.phase(Phase::Complete).unwrap();
    assert!(
        !record.parent().unwrap().exists(),
        "Complete discards an unclaimed native record"
    );
}

/// One journal with four native records whose originals' successors all stopped holding
/// before Complete, the order that timing alone cannot produce reliably (#428).
struct NativeRecords {
    _root: yinz_test_support::SyncedFixture,
    store: Store,
    operation: uuid::Uuid,
    records: std::path::PathBuf,
}

impl NativeRecords {
    fn new() -> Self {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let operation = uuid::Uuid::new_v4();
        let store = Store::open(
            &root.path().join("session"),
            &root.path().join("data"),
            &operation.to_string(),
        )
        .unwrap();
        let records = root.path().join("records");
        yinz_runtime::shared::ensure_secure_dir(&records).unwrap();
        Self {
            _root: root,
            store,
            operation,
            records,
        }
    }

    /// A record for `original`, launched (`restart_attempted`) or not, pinned to this test
    /// executable so its own leased input can claim it.
    fn record(
        &mut self,
        original: u32,
        launched: bool,
    ) -> (
        yinz_types::data::ClientId,
        yinz_client::update::resume::BoundRecord,
    ) {
        use yinz_client::update::resume::{BoundRecord, ExecutableIdentity, Executables};
        let original = yinz_types::data::ClientId::new(original);
        let running = ExecutableIdentity::current().unwrap();
        let record = BoundRecord::create_in(
            &self.records,
            self.operation,
            original,
            Executables {
                forward: running,
                rollback: running,
            },
            &serde_json::json!({ "original": original.get() }),
        )
        .unwrap();
        self.store.journal.record_native(original, record.path());
        if launched {
            self.store.journal.restart_attempted.push(original);
        }
        (original, record)
    }

    /// Authorize, claim and consume the record as a successor does, then let go of it: the
    /// marker and backup stay, the original is unlinked and nothing is claimed.
    fn consume(record: &mut yinz_client::update::resume::BoundRecord) {
        use yinz_client::update::resume::{open_input, Direction};
        use yinz_types::{session_update::ServerIdentity, update_client::NativeClaim};
        let ticket = record
            .authorize(
                Direction::Forward,
                &NativeClaim {
                    attempt: uuid::Uuid::new_v4(),
                    generation: 1,
                    destination: ServerIdentity {
                        server_pid: 1,
                        server_instance: "destination".into(),
                    },
                },
            )
            .unwrap();
        drop(
            open_input(&record.path(), &ticket)
                .unwrap()
                .consume()
                .unwrap(),
        );
    }
}

fn names(path: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn native_record_complete_keeps_an_unclaimed_unconsumed_original_of_a_launched_client() {
    let mut journal = NativeRecords::new();
    let (original, record) = journal.record(4, true);
    let path = record.hand_off();
    let before = names(&path);
    journal.store.phase(Phase::Complete).unwrap();
    assert_eq!(names(&path), before, "nothing of the record was touched");
    assert!(
        yinz_client::update::resume::record_recoverable(&path, journal.operation, original)
            .unwrap()
    );
}

#[test]
fn native_record_complete_keeps_an_unclaimed_consumed_record() {
    let mut journal = NativeRecords::new();
    let (original, mut record) = journal.record(5, true);
    NativeRecords::consume(&mut record);
    let path = record.hand_off();
    assert!(!path.exists(), "the consumed original was unlinked");
    let before = names(&path);
    journal.store.phase(Phase::Complete).unwrap();
    assert_eq!(
        names(&path),
        before,
        "the marker and backup stay for a newer attempt"
    );
    assert!(
        yinz_client::update::resume::record_recoverable(&path, journal.operation, original)
            .unwrap()
    );
}

#[test]
fn native_record_complete_discards_a_record_whose_original_was_never_launched() {
    let mut journal = NativeRecords::new();
    let (_, record) = journal.record(6, false);
    let path = record.hand_off();
    journal.store.phase(Phase::Complete).unwrap();
    assert!(!path.parent().unwrap().exists());
}

#[test]
fn native_record_complete_finishes_a_partial_retire() {
    use yinz_client::update::resume::native_input::BACKUP_FILE;
    let mut journal = NativeRecords::new();
    let (_, mut record) = journal.record(7, true);
    NativeRecords::consume(&mut record);
    let path = record.hand_off();
    // The retire removed the backup, then stopped: nothing is left to admit.
    std::fs::remove_file(path.with_file_name(BACKUP_FILE)).unwrap();
    journal.store.phase(Phase::Complete).unwrap();
    assert!(
        !path.parent().unwrap().exists(),
        "Complete removes the marker, attempt and directory"
    );
}

/// The inventory that a source server reports, with these startup assets.
fn source_inventory(
    assets: yinz_types::input::cli_assets::CliAssets,
) -> yinz_types::session_update::Inventory {
    yinz_types::session_update::Inventory {
        session: "session".into(),
        server_pid: 1,
        server_instance: uuid::Uuid::new_v4().to_string(),
        executable: "/usr/bin/true".into(),
        running_version: "0.0.0".into(),
        running_binary_sha256: None,
        assets,
        configuration: serde_json::Value::String(String::new()),
        themes: Some("carried".into()),
        clients: vec![],
    }
}

/// A replacement starts at the size the session had when it froze, not the size its source
/// server's first client had at startup - which no resize ever updates. Likewise it takes the
/// file themes the source last held, not any its own startup assets inherited.
#[test]
fn replacement_assets_start_at_the_frozen_session_size() {
    use yinz_types::{
        pane_size::Size,
        session_migration::{SessionMigrationInventory, SESSION_MIGRATION_FORMAT},
    };
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(
        &root.path().join("session"),
        &root.path().join("data"),
        &operation,
    )
    .unwrap();
    let startup = Size {
        rows: 86,
        cols: 317,
    };
    let command_line = yinz_types::input::options::Options {
        theme: Some("nord".into()),
        ..Default::default()
    };
    store.journal.source = Some(source_inventory(yinz_types::input::cli_assets::CliAssets {
        terminal_window_size: startup,
        supports_in_place_update: true,
        update_themes: Some("stale".into()),
        configuration_options: Some(Default::default()),
        command_line_options: Some(Box::new(command_line.clone())),
        ..Default::default()
    }));
    let frozen = |display_size| SessionMigrationInventory {
        format: SESSION_MIGRATION_FORMAT,
        session_name: "session".into(),
        instance_id: uuid::Uuid::new_v4().to_string(),
        tabs: vec![],
        clients: vec![],
        remote_hosts: vec![],
        global_last_active_tab: yinz_types::internal_ids::TabId::new(0),
        tab_group_preferences: vec![],
        paneless_plugins: vec![],
        display_size,
    };

    let current = Size {
        rows: 89,
        cols: 319,
    };
    store.journal.migration = Some(frozen(Some(current)));
    let assets = super::super::coordinator::replacement_assets(&store.journal).unwrap();
    assert_eq!(assets.terminal_window_size, current);
    assert_eq!(assets.update_target.as_deref(), Some(operation.as_str()));
    assert!(!assets.supports_in_place_update);
    assert_eq!(assets.update_themes.as_deref(), Some("carried"));
    // The effective configuration replaces the merged options. The reloads of the replacement
    // still have to know which options the command line gave.
    assert!(assets.configuration_options.is_none());
    assert_eq!(assets.command_line_options.as_deref(), Some(&command_line));

    // A source from before the size was recorded keeps its startup size.
    store.journal.migration = Some(frozen(None));
    let assets = super::super::coordinator::replacement_assets(&store.journal).unwrap();
    assert_eq!(assets.terminal_window_size, startup);
}

/// The replacement and a source that a rollback recreates both start from these assets.
#[test]
fn replacement_assets_carry_the_session_incarnation() {
    use super::super::{coordinator::replacement_assets, journal::Journal};
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let mut store = Store::open(
        &root.path().join("session"),
        &root.path().join("data"),
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    let incarnation = yinz_types::data::SessionIncarnation {
        id: "incarnation".into(),
        legacy_session: Some("older".into()),
    };
    store.journal.source = Some(source_inventory(yinz_types::input::cli_assets::CliAssets {
        update_incarnation: Some(incarnation.clone()),
        ..Default::default()
    }));
    let mut saved = serde_json::to_value(&store.journal).unwrap();
    let journal: Journal = serde_json::from_value(saved.clone()).unwrap();
    for journal in [&store.journal, &journal] {
        assert_eq!(
            replacement_assets(journal).unwrap().update_incarnation,
            Some(incarnation.clone())
        );
    }

    // A source from before incarnations writes its assets without the field.
    saved["source"]["assets"]
        .as_object_mut()
        .unwrap()
        .remove("update_incarnation")
        .unwrap();
    let journal: Journal = serde_json::from_value(saved).unwrap();
    let assets = replacement_assets(&journal).unwrap();
    assert_eq!(assets.update_incarnation, None);
    assert_eq!(
        assets
            .update_source_session
            .as_ref()
            .map(|name| name.as_str()),
        Some("session")
    );
}

#[test]
fn new_update_discards_the_terminal_contents_of_finished_updates_only() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let data = root.path().join("data");
    let channel = yinz_types::session_update::ReleaseChannel::Stable;
    let start = |name: &str| {
        Store::open_with_channel(
            &root.path().join(name),
            &data,
            &uuid::Uuid::new_v4().to_string(),
            false,
            channel,
        )
        .unwrap()
    };
    let mut kept = Vec::new();
    let mut discarded = Vec::new();
    let stores = [
        ("complete", Phase::Complete),
        ("failed", Phase::Failed),
        ("unfinished", Phase::RecoveryRequired),
        ("unreadable", Phase::Complete),
    ]
    .map(|(name, phase)| {
        let mut store = start(name);
        store.phase(phase).unwrap();
        (name, store)
    });
    for (name, store) in stores {
        // Written after the phase, as versions that kept the contents left them.
        std::fs::write(&store.journal.snapshot, "terminal contents").unwrap();
        std::fs::write(
            store.directory.join(".migration-interrupted"),
            "terminal contents",
        )
        .unwrap();
        if name == "unreadable" {
            std::fs::write(store.directory.join("journal.json"), "{").unwrap();
        }
        match name {
            "complete" | "failed" => &mut discarded,
            _ => &mut kept,
        }
        .push(store.directory.clone());
    }
    drop(Store::open(
        &root.path().join("recovery"),
        &data,
        &uuid::Uuid::new_v4().to_string(),
    ));
    assert!(discarded
        .iter()
        .all(|directory| directory.join("snapshot.json").exists()));
    drop(start("next"));
    for directory in discarded {
        assert!(!directory.join("snapshot.json").exists());
        assert!(!directory.join(".migration-interrupted").exists());
        assert!(directory.join("journal.json").exists());
    }
    for directory in kept {
        assert!(directory.join("snapshot.json").exists());
        assert!(directory.join(".migration-interrupted").exists());
    }
}

/// A process that dies while it rewrites the snapshot leaves a full copy of it. The copy has to be
/// recognizable, or it would outlive the update.
#[test]
fn unpublished_snapshot_can_be_told_from_an_unpublished_journal() {
    struct Staged<'a>(&'a std::path::Path);
    impl serde::Serialize for Staged<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let staged: Vec<_> = std::fs::read_dir(self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            serde::Serialize::serialize(&staged, serializer)
        }
    }
    let directory = yinz_test_support::SyncedFixture::new().unwrap();
    let path = directory.path().join("snapshot.json");
    super::super::journal::atomic_snapshot(&path, &Staged(directory.path())).unwrap();
    let staged: Vec<String> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(
        matches!(&staged[..], [name] if name.starts_with(".migration-")),
        "{staged:?}"
    );
}

/// What the update did is settled by then, so a snapshot that cannot be removed only stays behind.
#[test]
fn undeletable_terminal_contents_do_not_change_the_outcome() {
    for phase in [Phase::Complete, Phase::Failed] {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let mut store = Store::open(
            &root.path().join("session"),
            &root.path().join("data"),
            &uuid::Uuid::new_v4().to_string(),
        )
        .unwrap();
        std::fs::create_dir(store.directory.join("snapshot.json")).unwrap();
        let copy = store.directory.join(".migration-interrupted");
        std::fs::write(&copy, "terminal contents").unwrap();
        store.phase(phase).unwrap();
        assert_eq!(store.journal.phase, phase);
        assert!(!copy.exists());
    }
}

#[test]
fn every_finished_update_of_a_session_is_found_once_under_either_name() {
    use yinz_runtime::{PathInputs, RuntimePaths};
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    std::fs::create_dir_all(paths.socket_dir()).unwrap();
    let found = |session: &str| {
        let mut operations: Vec<_> = yinz_runtime::session_update::finished_updates(
            paths.data_dir(),
            &paths.socket_dir().join(session),
        )
        .unwrap()
        .iter()
        .map(|journal| journal["operation"].as_str().unwrap().to_owned())
        .collect();
        operations.sort();
        operations
    };
    assert!(found("started").is_empty());
    let sorted = |mut operations: Vec<String>| {
        operations.sort();
        operations
    };
    let moved = completed_update(&paths, "started", "renamed", 7, 300);
    let stayed = completed_update(&paths, "started", "started", 8, 200);
    completed_update(&paths, "other", "other", 9, 100);
    let mut unfinished = Store::open(
        &paths.socket_dir().join("started"),
        paths.data_dir(),
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    unfinished.phase(Phase::RecoveryRequired).unwrap();
    std::fs::create_dir_all(paths.data_dir().join("updates/unreadable")).unwrap();
    assert_eq!(found("started"), sorted(vec![moved.clone(), stayed]));
    assert_eq!(found("renamed"), [moved]);
}
