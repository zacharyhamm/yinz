use super::*;
use std::fs;

struct BuildFixture {
    store: Store,
    inventory: Inventory,
    _root: tempfile::TempDir,
}

impl BuildFixture {
    fn new(probe: &str) -> Self {
        let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        let store = Store::open_with_source(
            &root.path().join("session"),
            &root.path().join("data"),
            &operation,
            true,
        )
        .unwrap();
        let build = store.directory.join("source");
        fs::create_dir(&build).unwrap();
        fs::create_dir(build.join("checkout")).unwrap();
        journal::atomic_json(
            &build.join("build.json"),
            &serde_json::json!({
                "operation": operation,
                "repository": root.path(),
                "commit": "pinned",
                "version": "1.0.0",
                "snapshot": build.join("checkout"),
                "snapshot_ready": true,
                "targets": ["x86_64-unknown-linux-gnu"],
                "log": build.join("build.log"),
                "artifacts": {},
                "sha256": {},
                "pane": "terminal_42"
            }),
        )
        .unwrap();
        journal::atomic_json(
            &build.join("launch.json"),
            &serde_json::json!({"operation": operation}),
        )
        .unwrap();
        fs::write(build.join("build.log"), "retained build output\n").unwrap();
        let executable = root.path().join("yinz");
        // Refuse any attempt to launch a second worker or close the retained pane.
        yinz_test_support::write_warm_script(
            &executable,
            &format!("case \"$*\" in *'action list-panes --json') {probe} ;; *) exit 1 ;; esac"),
        );
        let inventory = Inventory {
            session: "session".into(),
            server_pid: std::process::id(),
            server_instance: "source".into(),
            executable,
            running_version: "1.0.0".into(),
            running_binary_sha256: None,
            assets: Default::default(),
            configuration: serde_json::json!({}),
            themes: None,
            clients: vec![],
        };
        Self {
            store,
            inventory,
            _root: root,
        }
    }

    fn fail(&mut self) -> anyhow::Error {
        let error = source_build::build(
            &self.store,
            &self.inventory,
            &["x86_64-unknown-linux-gnu".into()],
        )
        .unwrap_err()
        .context("build source release");
        record_source_build_failure(&mut self.store, &error).unwrap();
        error
    }

    fn assert_retry(self, phase: Phase) {
        let persisted: Journal =
            serde_json::from_slice(&fs::read(self.store.directory.join("journal.json")).unwrap())
                .unwrap();
        assert_eq!(persisted.phase, phase);
        let old = self.store.journal.operation.clone();
        let socket = self.store.journal.source_socket.clone();
        drop(self.store);
        let new = uuid::Uuid::new_v4().to_string();
        let retry =
            Store::open_with_source(&socket, &self._root.path().join("data"), &new, true).unwrap();
        assert_eq!(
            retry.journal.operation,
            if phase == Phase::Discover { old } else { new }
        );
        assert_eq!(retry.journal.phase, Phase::Discover);
    }
}

#[test]
fn exited_source_worker_without_receipt_finalizes_operation() {
    let mut fixture = BuildFixture::new("printf '%s' '[{\"id\":42,\"exited\":true}]'");
    let error = fixture.fail();
    assert!(error.is::<source_build::TerminalFailure>());
    assert!(format!("{error:#}").contains("worker exited without a result"));
    let build = fixture.store.directory.join("source");
    assert!(!build.join("result.json").exists());
    assert!(!build.join("cancel").exists());
    assert_eq!(
        fs::read_to_string(build.join("build.log")).unwrap(),
        "retained build output\n"
    );
    fixture.assert_retry(Phase::Failed);
}

#[test]
fn closed_source_pane_finalizes_operation_with_or_without_receipt() {
    for receipt in [None, Some(true), Some(false)] {
        let mut fixture = BuildFixture::new("printf '%s' '[]'");
        if let Some(success) = receipt {
            journal::atomic_json(
                &fixture.store.directory.join("source/result.json"),
                &serde_json::json!({"success": success}),
            )
            .unwrap();
        }
        let error = fixture.fail();
        assert!(error.is::<source_build::TerminalFailure>());
        assert!(format!("{error:#}").contains("pane was closed"));
        fixture.assert_retry(Phase::Failed);
    }
}

#[test]
fn source_worker_cleanup_failure_keeps_operation_resumable() {
    let mut fixture = BuildFixture::new("printf '%s' '[{\"id\":42,\"exited\":true}]'");
    fs::write(
        fixture.store.directory.join("source/process.json"),
        "invalid",
    )
    .unwrap();
    let error = fixture.fail();
    assert!(!error.is::<source_build::TerminalFailure>());
    assert!(format!("{error:#}").contains("source-update command failed"));
    fixture.assert_retry(Phase::Discover);
}

#[test]
fn source_worker_probe_failure_keeps_operation_resumable() {
    let mut fixture = BuildFixture::new("exit 1");
    let error = fixture.fail();
    assert!(!error.is::<source_build::TerminalFailure>());
    fixture.assert_retry(Phase::Discover);
}

#[test]
fn ambiguous_source_worker_launch_keeps_operation_resumable() {
    let mut fixture = BuildFixture::new("exit 1");
    let record_path = fixture.store.directory.join("source/build.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["pane"] = serde_json::Value::Null;
    journal::atomic_json(&record_path, &record).unwrap();
    let error = fixture.fail();
    assert!(format!("{error:#}").contains("launch was interrupted"));
    fixture.assert_retry(Phase::Discover);
}

#[test]
fn interrupted_source_build_finalizes_as_failed_despite_obsolete_markers() {
    let mut fixture = BuildFixture::new("printf '%s' '[{\"id\":42,\"exited\":true}]'");
    fs::write(fixture.store.directory.join("cancel"), "").unwrap();
    fs::write(fixture.store.directory.join("source/cancel"), "").unwrap();
    journal::atomic_json(
        &fixture.store.directory.join("source/result.json"),
        &serde_json::json!({"success": false, "error": "source build interrupted"}),
    )
    .unwrap();
    let error = fixture.fail();
    assert!(format!("{error:#}").contains("source build interrupted"));
    assert!(fixture.store.directory.join("source/build.log").is_file());
    fixture.assert_retry(Phase::Failed);
}

#[test]
fn refusal_after_a_finished_source_build_is_terminal() {
    let mut fixture = BuildFixture::new("exit 1");
    journal::atomic_json(
        &fixture.store.directory.join("source/result.json"),
        &serde_json::json!({"success":true}),
    )
    .unwrap();
    record_discovery_failure(&mut fixture.store, &anyhow!("invalid source artifact")).unwrap();
    fixture.assert_retry(Phase::Failed);
}

#[test]
fn failed_source_receipt_still_finalizes_operation() {
    let mut fixture = BuildFixture::new("printf '%s' '[{\"id\":42,\"exited\":true}]'");
    journal::atomic_json(
        &fixture.store.directory.join("source/result.json"),
        &serde_json::json!({"success": false, "error": "compiler failed"}),
    )
    .unwrap();
    let error = fixture.fail();
    assert!(format!("{error:#}").contains("compiler failed"));
    fixture.assert_retry(Phase::Failed);
}

/// Ends the update of a session whose recorded process is gone.
impl BuildFixture {
    fn abandoned() -> Self {
        let mut fixture = Self::new("exit 1");
        let mut source = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        source.wait().unwrap();
        fixture.store.journal.source = Some(Inventory {
            server_pid: source.id(),
            ..fixture.inventory.clone()
        });
        fixture.store.save().unwrap();
        fixture
    }

    fn build(&self) -> PathBuf {
        self.store.directory.join("source")
    }

    /// The update still owns the session, and says why and where its log is.
    fn assert_unsettled(mut self, reason: &str) {
        let error = format!("{:#}", settle_discovery(&mut self.store).unwrap_err());
        assert!(error.contains(reason), "{error}");
        assert!(error.contains("build.log"), "{error}");
        assert!(self.build().join("checkout").exists());
        assert!(!self.build().join("abandoned").exists());
        let (socket, operation) = (
            self.store.journal.source_socket.clone(),
            self.store.journal.operation.clone(),
        );
        let data = self._root.path().join("data");
        drop(self.store);
        for _ in 0..2 {
            settle(&socket, &data, &operation).unwrap_err();
        }
        self.store = Store::open(&socket, &data, &operation).unwrap();
        assert_eq!(self.store.journal.errors, [error], "said once");
        self.assert_retry(Phase::Discover);
    }
}

#[test]
fn a_build_that_died_with_its_session_ends_the_update_for_every_later_one() {
    let mut fixture = BuildFixture::abandoned();
    fs::write(fixture.build().join("checkout/output"), "built").unwrap();
    let checkout = settle_discovery(&mut fixture.store).unwrap().unwrap();
    assert_eq!(checkout, fixture.build().join("checkout"));
    assert!(fixture.build().join("abandoned").exists());
    remove_abandoned(&checkout);
    assert!(!checkout.exists());
    remove_abandoned(&checkout);
    assert_eq!(fixture.store.journal.phase, Phase::Failed);
    let reason = fixture.store.journal.failed_update_reason().unwrap();
    assert!(reason.contains("session ended"), "{reason}");
    let (socket, data) = (
        fixture.store.journal.source_socket.clone(),
        fixture._root.path().join("data"),
    );
    drop(fixture.store);
    // One of another kind, which this update refused for as long as it was open.
    let next = uuid::Uuid::new_v4().to_string();
    let store = Store::open_with_channel(
        &socket,
        &data,
        &next,
        false,
        yinz_types::session_update::ReleaseChannel::Prerelease,
    )
    .unwrap();
    assert_eq!(store.journal.operation, next);
}

/// `yinz update --recover` and the server's own request reach the same end.
#[test]
fn recovery_and_a_later_start_both_settle_an_abandoned_build() {
    let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
    let recovered = BuildFixture::abandoned();
    let build = recovered.build();
    let journal = run_store(&paths, recovered.store).unwrap();
    assert_eq!(journal.phase, Phase::Failed);
    assert!(!build.join("checkout").exists());

    let settled = BuildFixture::abandoned();
    let build = settled.build();
    let (socket, operation) = (
        settled.store.journal.source_socket.clone(),
        settled.store.journal.operation.clone(),
    );
    let data = settled._root.path().join("data");
    drop(settled.store);
    settle(&socket, &data, &operation).unwrap();
    assert!(!build.join("checkout").exists());
    let journal = yinz_runtime::session_update::read_active(&data, &socket)
        .unwrap()
        .unwrap();
    assert_eq!(journal["phase"], "Failed");
}

#[test]
fn a_build_that_may_still_run_keeps_its_update_open() {
    let locked = BuildFixture::abandoned();
    let lock = fs::File::create(locked.build().join("worker.lock")).unwrap();
    lock.lock().unwrap();
    locked.assert_unsettled("is still running");

    // The worker was killed, and its compiler goes on.
    let compiling = BuildFixture::abandoned();
    let pid = std::process::id();
    let start = yinz_process::liveness::incarnation(pid).unwrap().started;
    let process = compiling.build().join("process.json");
    journal::atomic_json(
        &process,
        &serde_json::json!({"pid": pid, "start": start.to_string()}),
    )
    .unwrap();
    compiling.assert_unsettled(&format!("is still running as process {pid}"));

    let unreadable = BuildFixture::abandoned();
    fs::write(unreadable.build().join("process.json"), "invalid").unwrap();
    unreadable.assert_unsettled("could not tell whether");
}

#[test]
fn a_compiler_whose_pid_was_reused_does_not_keep_its_update_open() {
    let mut fixture = BuildFixture::abandoned();
    let pid = std::process::id();
    let start = yinz_process::liveness::incarnation(pid).unwrap().started - 1;
    journal::atomic_json(
        &fixture.build().join("process.json"),
        &serde_json::json!({"pid": pid, "start": start.to_string()}),
    )
    .unwrap();
    settle_discovery(&mut fixture.store).unwrap();
    fixture.assert_retry(Phase::Failed);
}

#[test]
fn an_update_in_discovery_is_settled_only_once_its_session_is_gone() {
    let mut live = BuildFixture::abandoned();
    live.store.journal.source = Some(live.inventory.clone());
    live.store.save().unwrap();
    let mut release = BuildFixture::abandoned();
    release.store.journal.source_build = false;
    release.store.save().unwrap();
    let mut unidentified = BuildFixture::abandoned();
    unidentified.store.journal.source = None;
    unidentified.store.save().unwrap();
    for (fixture, expected) in [
        (live, Phase::Discover),
        (release, Phase::Failed),
        (unidentified, Phase::Failed),
    ] {
        let (socket, operation) = (
            fixture.store.journal.source_socket.clone(),
            fixture.store.journal.operation.clone(),
        );
        let path = fixture.store.directory.join("journal.json");
        drop(fixture.store);
        settle(&socket, &fixture._root.path().join("data"), &operation).unwrap();
        let journal: Journal = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(journal.phase, expected);
    }
}
