use super::*;

struct Installation {
    _directory: yinz_test_support::SyncedFixture,
    source: PathBuf,
    binary: PathBuf,
    data: PathBuf,
}

impl Installation {
    fn new(existing_builtins: bool) -> Self {
        let directory = yinz_test_support::SyncedFixture::new().unwrap();
        let source = directory.path().join("release");
        fs::create_dir_all(source.join("plugins/builtins/web/static/vendor")).unwrap();
        fs::write(source.join("yinz"), b"new binary").unwrap();
        fs::write(
            source.join("plugins/builtins/web/static/app.js"),
            b"new plugin",
        )
        .unwrap();
        fs::write(
            source.join("plugins/builtins/web/static/vendor/LICENSE-htm.txt"),
            b"new library",
        )
        .unwrap();
        let binary = directory.path().join("yinz");
        fs::write(&binary, b"old binary").unwrap();
        let data = directory.path().join("data");
        if existing_builtins {
            fs::create_dir_all(data.join("plugins/builtins/web/static")).unwrap();
            fs::write(
                data.join("plugins/builtins/web/static/app.js"),
                b"old plugin",
            )
            .unwrap();
            fs::write(data.join("plugins/builtins/custom.scm"), b"custom plugin").unwrap();
        }
        Self {
            _directory: directory,
            source,
            binary,
            data,
        }
    }

    fn prepare(&self) -> Transaction {
        Transaction::prepare(&self.source, &self.binary, &self.data, "operation-1").unwrap()
    }

    fn open(&self) -> Transaction {
        Transaction::open(&self.binary, &self.data, "operation-1").unwrap()
    }

    fn admit(&self) -> Result<()> {
        let _read = yinz_runtime::builtin_generation::read_guard(&self.data)?;
        yinz_runtime::install_transaction::verify_startup(&self.data, || Ok(self.binary.clone()))
    }

    fn assert_old(&self) {
        assert_eq!(fs::read(&self.binary).unwrap(), b"old binary");
        assert_eq!(
            fs::read(self.data.join("plugins/builtins/web/static/app.js")).unwrap(),
            b"old plugin"
        );
        assert_eq!(
            fs::read(self.data.join("plugins/builtins/custom.scm")).unwrap(),
            b"custom plugin"
        );
    }

    fn assert_new(&self) {
        assert_eq!(fs::read(&self.binary).unwrap(), b"new binary");
        assert_eq!(
            fs::read(self.data.join("plugins/builtins/web/static/app.js")).unwrap(),
            b"new plugin"
        );
        assert_eq!(
            fs::read(
                self.data
                    .join("plugins/builtins/web/static/vendor/LICENSE-htm.txt")
            )
            .unwrap(),
            b"new library"
        );
    }
}

#[test]
fn update_transaction_prepare_does_not_publish_and_survives_helper_exit() {
    let installation = Installation::new(true);
    let transaction = installation.prepare();
    assert_eq!(transaction.status(), Status::Prepared);
    installation.assert_old();
    drop(transaction);
    let mut resumed = installation.open();
    resumed.publish().unwrap();
    resumed.publish().unwrap();
    installation.assert_new();
    assert_eq!(fs::read(resumed.binary()).unwrap(), b"old binary");
    assert_eq!(
        fs::read(resumed.generation().join("web/static/app.js")).unwrap(),
        b"old plugin"
    );
    assert_eq!(
        fs::read(installation.data.join("plugins/builtins/custom.scm")).unwrap(),
        b"custom plugin"
    );
    let (binary_root, data_root) = resumed.backup_roots_for_test();
    resumed.commit().unwrap();
    assert!(!binary_root.exists());
    assert!(!data_root.exists());
    assert!(!resumed.location.claim.exists());
    drop(resumed);
    let mut receipt = installation.open();
    assert_eq!(receipt.status(), Status::Committed);
    receipt.commit().unwrap();
    assert!(receipt.rollback().is_err());
}

#[test]
fn update_transaction_recovers_every_publication_crash_window() {
    // A helper can disappear before the first exchange, between exchanges, or
    // after the second exchange but before publishing the final phase record.
    for exchanges in 0..=2 {
        let installation = Installation::new(true);
        let mut transaction = installation.prepare();
        transaction.publish_prefix_for_test(exchanges).unwrap();
        drop(transaction);
        assert_eq!(installation.admit().is_ok(), exchanges != 1);
        let mut resumed = installation.open();
        resumed.rollback().unwrap();
        resumed.rollback().unwrap();
        installation.assert_old();
        drop(resumed);
        installation.admit().unwrap();
        let mut receipt = installation.open();
        assert_eq!(receipt.status(), Status::RolledBack);
        receipt.rollback().unwrap();
        assert!(receipt.publish().is_err());
    }
}

#[test]
fn update_transaction_can_finish_publication_after_either_exchange() {
    for exchanges in 0..=2 {
        let installation = Installation::new(true);
        let mut transaction = installation.prepare();
        transaction.publish_prefix_for_test(exchanges).unwrap();
        drop(transaction);
        let mut resumed = installation.open();
        resumed.publish().unwrap();
        installation.assert_new();
        resumed.commit().unwrap();
    }
}

#[test]
fn update_transaction_first_builtin_installation_can_be_rolled_back() {
    let installation = Installation::new(false);
    let transaction = installation.prepare();
    assert!(!installation.data.join("plugins/builtins").exists());
    let journal_path = transaction.location.journal.clone();
    let original = fs::read(&journal_path).unwrap();
    drop(transaction);
    installation.admit().unwrap();

    let mut journal: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert!(journal
        .as_object_mut()
        .unwrap()
        .remove("old_builtins")
        .unwrap()
        .is_null());
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    assert!(
        format!("{:#}", installation.admit().unwrap_err()).contains("missing field `old_builtins`")
    );
    assert_eq!(installation.open().status(), Status::Prepared);
    fs::write(journal_path, original).unwrap();

    let mut transaction = installation.open();
    transaction.publish_prefix_for_test(1).unwrap();
    drop(transaction);
    assert!(installation.admit().is_err());
    installation.open().publish().unwrap();
    installation.admit().unwrap();
    installation.assert_new();
    installation.open().rollback().unwrap();
    assert_eq!(fs::read(&installation.binary).unwrap(), b"old binary");
    assert!(!installation.data.join("plugins/builtins").exists());
    installation.admit().unwrap();
}

#[test]
fn update_transaction_locks_binary_and_shared_data_across_helper_exits() {
    let installation = Installation::new(true);
    let transaction = installation.prepare();
    assert!(Transaction::prepare(
        &installation.source,
        &installation.binary,
        &installation.data,
        "operation-2"
    )
    .is_err());
    drop(transaction);
    // Persistent claims, rather than the now-released process lock, exclude a
    // competing operation between the prepare and publish helper invocations.
    assert!(Transaction::prepare(
        &installation.source,
        &installation.binary,
        &installation.data,
        "operation-2"
    )
    .is_err());
    let other_binary = installation.binary.with_file_name("other-yinz");
    fs::write(&other_binary, b"other binary").unwrap();
    assert!(Transaction::prepare(
        &installation.source,
        &other_binary,
        &installation.data,
        "operation-2"
    )
    .is_err());
    let other_data = installation.data.with_file_name("other-data");
    assert!(Transaction::prepare(
        &installation.source,
        &installation.binary,
        &other_data,
        "operation-2"
    )
    .is_err());
    installation.open().rollback().unwrap();
    Transaction::prepare(
        &installation.source,
        &other_binary,
        &installation.data,
        "operation-2",
    )
    .unwrap()
    .rollback()
    .unwrap();
}

#[test]
fn update_transaction_refuses_changed_ownership_without_destroying_backups() {
    let installation = Installation::new(true);
    let mut transaction = installation.prepare();
    transaction.publish().unwrap();
    let foreign = installation.binary.with_file_name("foreign");
    fs::write(&foreign, b"unrelated installation").unwrap();
    fs::rename(&foreign, &installation.binary).unwrap();
    assert!(transaction.rollback().is_err());
    assert_eq!(
        fs::read(&installation.binary).unwrap(),
        b"unrelated installation"
    );
    assert_eq!(fs::read(transaction.binary()).unwrap(), b"old binary");
    assert_eq!(
        fs::read(transaction.generation().join("web/static/app.js")).unwrap(),
        b"old plugin"
    );
}

#[test]
fn update_transaction_rejects_symlinks_before_touching_active_files() {
    let installation = Installation::new(true);
    std::os::unix::fs::symlink(
        "web/static/app.js",
        installation.source.join("plugins/builtins/link.scm"),
    )
    .unwrap();
    assert!(Transaction::prepare(
        &installation.source,
        &installation.binary,
        &installation.data,
        "operation-1"
    )
    .is_err());
    installation.assert_old();
    let receipt = installation.open();
    assert_eq!(receipt.status(), Status::RolledBack);
    assert!(!receipt.location.claim.exists());
}

#[test]
fn update_transaction_recovery_resumes_interrupted_rollback_and_cleanup() {
    for exchanges in 0..=2 {
        let installation = Installation::new(true);
        let mut transaction = installation.prepare();
        transaction.publish().unwrap();
        transaction.set_status(Status::RollingBack).unwrap();
        if exchanges >= 1 {
            transition(
                &transaction.location.executable,
                &transaction.binary(),
                Some(transaction.journal.old_binary),
                transaction.journal.new_binary.unwrap(),
                false,
            )
            .unwrap();
        }
        if exchanges == 2 {
            transition(
                &transaction.location.plugins.join("builtins"),
                &transaction.generation(),
                transaction.journal.old_builtins,
                transaction.journal.new_builtins.unwrap(),
                false,
            )
            .unwrap();
        }
        drop(transaction);
        assert_eq!(installation.admit().is_ok(), exchanges != 1);
        let mut transaction = installation.open();
        transaction.rollback().unwrap();
        installation.assert_old();
        transaction.location.claim("operation-1").unwrap();
        drop(transaction);
        installation.admit().unwrap();
        installation.open().rollback().unwrap();
    }

    // A terminal receipt can still own the claim after a staging root was removed.
    let installation = Installation::new(true);
    let mut transaction = installation.prepare();
    transaction.publish().unwrap();
    transaction.set_status(Status::Committed).unwrap();
    fs::remove_dir_all(&transaction.journal.binary_root).unwrap();
    drop(transaction);
    installation.admit().unwrap();
    installation.open().commit().unwrap();
    installation.assert_new();
    installation.admit().unwrap();
}

#[test]
fn update_transaction_startup_refuses_unverifiable_records_without_editing_them() {
    use std::os::unix::fs::symlink;

    let installation = Installation::new(true);
    let transaction = installation.prepare();
    let claim = transaction.location.claim.clone();
    let journal = transaction.location.journal.clone();
    let claim_bytes = fs::read(&claim).unwrap();
    let journal_bytes = fs::read(&journal).unwrap();
    drop(transaction);
    installation.admit().unwrap();

    let alternate = installation.binary.with_file_name("other-yinz");
    fs::write(&alternate, "other image").unwrap();
    let guard = yinz_runtime::builtin_generation::read_guard(&installation.data).unwrap();
    let alias = installation.binary.with_file_name("linked-yinz");
    symlink(&installation.binary, &alias).unwrap();
    yinz_runtime::install_transaction::verify_startup(&installation.data, || Ok(alias)).unwrap();
    let error =
        yinz_runtime::install_transaction::verify_startup(&installation.data, || Ok(alternate))
            .unwrap_err();
    assert!(format!("{error:#}").contains(&format!(
        "owned by {}",
        installation.binary.canonicalize().unwrap().display()
    )));
    drop(guard);

    for path in [&journal, &claim] {
        let recover = || {
            recover_standalone(
                &yinz_runtime::RuntimePaths::from_process().unwrap(),
                &installation.binary,
                &installation.data,
            )
        };
        let saved = path.with_extension("saved");
        fs::rename(path, &saved).unwrap();
        if path == &journal {
            let startup = format!("{:#}", installation.admit().unwrap_err());
            let Err(recovery) = recover() else {
                panic!("recovery reported success for a matching claim with no journal");
            };
            for error in [startup, format!("{recovery:#}")] {
                assert!(error.contains(claim.to_str().unwrap()), "{error}");
                assert!(error.contains(journal.to_str().unwrap()), "{error}");
                assert!(error.contains("inspect the update records"), "{error}");
                assert!(!error.contains("update --recover"), "{error}");
            }
            assert_eq!(fs::read(&claim).unwrap(), claim_bytes);
            assert!(!journal.exists());

            fs::remove_file(&claim).unwrap();
            assert!(matches!(recover().unwrap(), RecoveryOutcome::NoJournal));
            fs::write(&claim, &claim_bytes).unwrap();
        } else {
            installation.admit().unwrap();
        }
        symlink(&saved, path).unwrap();
        assert!(installation.admit().is_err());
        assert!(path.is_symlink());
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
        assert!(installation.admit().is_err());
        fs::remove_dir(path).unwrap();
        fs::write(path, b"{ malformed").unwrap();
        assert!(installation.admit().is_err());
        assert_eq!(fs::read(path).unwrap(), b"{ malformed");
        fs::rename(saved, path).unwrap();
    }

    if !nix::unistd::Uid::current().is_root() {
        for path in [&claim, &journal] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            let error = installation.admit().unwrap_err();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(format!("{error:#}").contains("Permission denied"));
        }
    }

    let original: serde_json::Value = serde_json::from_slice(&journal_bytes).unwrap();
    for (field, value) in [
        ("format", serde_json::json!(2)),
        ("operation", serde_json::json!("foreign")),
        ("executable", serde_json::json!("/other/yinz")),
        ("plugins", serde_json::json!("/other/plugins")),
        ("status", serde_json::json!("published")),
        ("binary_root", serde_json::json!("/wrong-stage")),
        ("data_root", serde_json::json!("/wrong-stage")),
    ] {
        let mut mismatch = original.clone();
        mismatch[field] = value;
        fs::write(&journal, serde_json::to_vec(&mismatch).unwrap()).unwrap();
        assert!(installation.admit().is_err(), "{field}");
    }
    fs::write(&journal, journal_bytes).unwrap();
    assert_eq!(fs::read(&claim).unwrap(), claim_bytes);
    installation.admit().unwrap();

    let builtins = installation.data.join("plugins/builtins");
    let saved = builtins.with_extension("saved");
    fs::rename(&builtins, &saved).unwrap();
    fs::write(&builtins, "regular file").unwrap();
    assert!(installation.admit().is_err());
    fs::remove_file(&builtins).unwrap();
    symlink(&saved, &builtins).unwrap();
    assert!(installation.admit().is_err());
    fs::remove_file(&builtins).unwrap();
    fs::rename(&saved, &builtins).unwrap();

    let mut transaction = installation.open();
    transaction.journal.new_binary = None;
    transaction.journal.new_builtins = None;
    transaction.set_status(Status::Staging).unwrap();
    drop(transaction);
    installation.admit().unwrap();
    installation.open().rollback().unwrap();
}

#[test]
fn update_transaction_startup_directs_malformed_owner_to_record_inspection() {
    let installation = Installation::new(true);
    let transaction = installation.prepare();
    let claim = transaction.location.claim.clone();
    let claim_bytes = fs::read(&claim).unwrap();
    drop(transaction);

    for executable in ["", "relative/yinz", "/", "/invalid\0/yinz"] {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "operation": "operation-1",
            "executable": executable,
        }))
        .unwrap();
        fs::write(&claim, &bytes).unwrap();
        let error = format!("{:#}", installation.admit().unwrap_err());
        assert!(error.contains(claim.to_str().unwrap()), "{error}");
        assert!(error.contains("inspect the update records"), "{error}");
        assert!(!error.contains("update --recover"), "{error}");
        assert_eq!(fs::read(&claim).unwrap(), bytes);
    }

    fs::write(&claim, claim_bytes).unwrap();
    installation.open().rollback().unwrap();
}

#[test]
fn update_transaction_startup_recovery_command_quotes_custom_paths() {
    let mut installation = Installation::new(true);
    let binary = installation.binary.with_file_name("owner's yinz");
    let data = installation.data.with_file_name("custom data");
    fs::rename(installation.binary, &binary).unwrap();
    fs::rename(installation.data, &data).unwrap();
    installation.binary = binary;
    installation.data = data;
    installation.prepare().publish_prefix_for_test(1).unwrap();
    let error = format!("{:#}", installation.admit().unwrap_err());
    let root = installation._directory.path().canonicalize().unwrap();
    assert!(
        error.contains(&format!(
            "'{0}/owner'\\''s yinz' --data-dir '{0}/custom data' update --recover",
            root.display()
        )),
        "{error}"
    );
    installation.open().rollback().unwrap();
}

#[test]
fn update_transaction_distinguishes_first_cleanup_from_repeated_recovery() {
    let installation = Installation::new(true);
    let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
    let recover = || recover_standalone(&paths, &installation.binary, &installation.data).unwrap();
    assert_eq!(recover(), RecoveryOutcome::NoJournal);
    let mut transaction = installation.prepare();
    transaction.publish().unwrap();
    transaction.set_status(Status::Committed).unwrap();
    let operation = transaction.journal.operation.clone();
    drop(transaction);

    assert_eq!(
        recover(),
        RecoveryOutcome::CompletedCleanup(operation.clone())
    );
    installation.assert_new();
    assert_eq!(recover(), RecoveryOutcome::AlreadyClean(operation));
    installation.assert_new();
}

#[test]
fn update_transaction_standalone_retry_recovers_but_refuses_session_journal() {
    let installation = Installation::new(true);
    let transaction = installation.prepare();
    drop(transaction);
    assert!(recover_standalone(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &installation.binary,
        &installation.data
    )
    .is_err());
    installation.open().rollback().unwrap();
    let mut transaction = Transaction::prepare(
        &installation.source,
        &installation.binary,
        &installation.data,
        "standalone-test",
    )
    .unwrap();
    transaction.set_status(Status::Publishing).unwrap();
    transaction.publish_builtins().unwrap();
    drop(transaction);
    assert_eq!(
        recover_standalone(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &installation.binary,
            &installation.data,
        )
        .unwrap(),
        RecoveryOutcome::Recovered("standalone-test".into())
    );
    installation.assert_old();
}

#[test]
fn update_transaction_lookup_distinguishes_absence_from_another_active_operation() {
    let installation = Installation::new(true);
    assert!(
        Transaction::lookup(&installation.binary, &installation.data, "operation-1")
            .unwrap()
            .is_none()
    );
    drop(installation.prepare());
    assert!(Transaction::lookup(&installation.binary, &installation.data, "operation-2").is_err());
    installation.open().rollback().unwrap();
    assert!(
        Transaction::lookup(&installation.binary, &installation.data, "operation-2")
            .unwrap()
            .is_none()
    );
    assert!(Transaction::prepare(
        &installation.source,
        &installation.binary,
        &installation.data,
        "operation-1"
    )
    .is_err());
}

#[test]
fn update_transaction_unconfirmed_rollback_leaves_another_operations_claim() {
    let installation = Installation::new(true);
    installation.prepare().publish().unwrap();
    // Another executable sharing the data directory has no journal, but its preparation is
    // refused by the first operation's claim.
    let other_binary = installation.binary.with_file_name("other-yinz");
    fs::write(&other_binary, b"other binary").unwrap();
    let refused = Transaction::prepare(
        &installation.source,
        &other_binary,
        &installation.data,
        "operation-2",
    )
    .err()
    .expect("the first operation claims the shared data directory");
    assert!(
        format!("{refused:#}")
            .contains("builtin installation belongs to unfinished update operation-1"),
        "{refused:#}"
    );
    assert!(Transaction::lookup_for_rollback(
        &other_binary,
        &installation.data,
        "operation-2",
        false,
        Ok
    )
    .is_err());
    assert!(Transaction::lookup_for_rollback(
        &other_binary,
        &installation.data,
        "operation-2",
        true,
        Ok
    )
    .unwrap()
    .is_none());
    assert_eq!(fs::read(&other_binary).unwrap(), b"other binary");
    installation.assert_new();
    assert_eq!(installation.open().status(), Status::Published);
}

#[test]
fn update_transaction_finished_binary_can_update_another_data_directory() {
    let installation = Installation::new(true);
    let mut transaction = installation.prepare();
    transaction.publish().unwrap();
    transaction.commit().unwrap();
    drop(transaction);
    let other_data = installation.data.with_file_name("other-data");
    let mut next = Transaction::prepare(
        &installation.source,
        &installation.binary,
        &other_data,
        "operation-2",
    )
    .unwrap();
    next.publish().unwrap();
    next.commit().unwrap();
    assert_eq!(
        fs::read(other_data.join("plugins/builtins/web/static/app.js")).unwrap(),
        b"new plugin"
    );
    assert_eq!(
        fs::read(installation.data.join("plugins/builtins/custom.scm")).unwrap(),
        b"custom plugin"
    );
}

#[test]
fn update_transaction_preserves_private_custom_directory_modes() {
    let installation = Installation::new(true);
    let private = installation.data.join("plugins/builtins/private");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(private.join("custom.scm"), b"private").unwrap();
    let mut transaction = installation.prepare();
    transaction.publish().unwrap();
    transaction.commit().unwrap();
    assert_eq!(
        fs::metadata(&private).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read(private.join("custom.scm")).unwrap(), b"private");
}

#[test]
fn update_transaction_cleans_read_only_backups_without_changing_active_permissions() {
    for rollback in [false, true] {
        let installation = Installation::new(true);
        let private = installation.data.join("plugins/builtins/private");
        fs::create_dir(&private).unwrap();
        fs::write(private.join("custom.scm"), b"private").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o500)).unwrap();
        let mut transaction = installation.prepare();
        transaction.publish().unwrap();
        if rollback {
            transaction.rollback().unwrap();
        } else {
            transaction.commit().unwrap();
        }
        assert!(!transaction.journal.binary_root.exists());
        assert!(!transaction.journal.data_root.exists());
        assert_eq!(
            fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o500
        );
        assert_eq!(fs::read(private.join("custom.scm")).unwrap(), b"private");
        // Allow TempDir to dispose the intentionally read-only active fixture.
        fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn update_transaction_directory_lock_excludes_generation_readers() {
    let installation = Installation::new(true);
    let plugins = installation.data.join("plugins");
    let reader = yinz_runtime::builtin_generation::read_guard(&installation.data).unwrap();
    assert!(lock_directory(&plugins, std::time::Duration::ZERO).is_err());
    drop(reader);
    let transaction = installation.prepare();
    let reader = File::open(&plugins).unwrap();
    assert!(matches!(
        reader.try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(transaction);
    reader.try_lock_shared().unwrap();
}
