use crate::migration::*;
use yinz_types::internal_ids::SessionName;

fn snapshot(operation: &str) -> SessionMigrationSnapshot {
    SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.into(),
        inventory: SessionMigrationInventory {
            format: SESSION_MIGRATION_FORMAT,
            session_name: SessionName::new("source"),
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
    }
}

#[test]
fn snapshot_is_private_durable_and_operation_scoped() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = snapshot(&operation);
    save_snapshot(&path, &source).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    source.phase = MigrationPhase::Released;
    save_snapshot(&path, &source).unwrap();
    assert_eq!(
        load_snapshot(&path, &operation).unwrap().phase,
        MigrationPhase::Released
    );
    assert!(load_snapshot(&path, &uuid::Uuid::new_v4().to_string()).is_err());
    assert!(save_snapshot(&path, &snapshot(&operation)).is_err());
    assert_eq!(
        load_snapshot(&path, &operation).unwrap().phase,
        MigrationPhase::Released
    );
}

#[test]
fn snapshot_refuses_symlinks_public_permissions_and_unknown_formats() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let link = directory.path().join("link.json");
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = snapshot(&operation);
    save_snapshot(&path, &source).unwrap();
    symlink(&path, &link).unwrap();
    assert!(load_snapshot(&link, &operation).is_err());
    assert!(save_snapshot(&link, &source).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(load_snapshot(&path, &operation).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    source.format += 1;
    // Unsupported formats cannot be passed to an owner-transfer operation.
    std::fs::write(&path, serde_json::to_vec(&source).unwrap()).unwrap();
    assert!(load_snapshot(&path, &operation).is_err());
}

/// Renames a session whose screen gives `answers`, and returns the outcome and the answers left.
fn rename_with(
    answers: Vec<Result<RenameOutcome, String>>,
    checkpoint_timeout: std::time::Duration,
) -> (anyhow::Result<()>, usize) {
    let (to_screen, screen) = yinz_runtime::channels::unbounded();
    let senders = crate::thread_bus::ThreadSenders {
        to_screen: Some(yinz_runtime::channels::SenderWithContext::new(to_screen)),
        ..Default::default()
    };
    let answering = std::thread::spawn(move || {
        let mut answers = answers.into_iter();
        while let Ok((instruction, _)) = screen.recv() {
            let crate::screen::ScreenInstruction::SessionMigration(ScreenRequest::Rename {
                name,
                reply,
                ..
            }) = instruction
            else {
                panic!("unexpected instruction");
            };
            assert_eq!(name, SessionName::new("renamed"));
            reply.send(answers.next().unwrap()).unwrap();
        }
        answers.len()
    });
    let renamed = rename_session(
        &senders,
        &uuid::Uuid::new_v4().to_string(),
        SessionName::new("renamed"),
        yinz_types::internal_ids::ClientId::new(1),
        std::time::Duration::from_secs(30),
        checkpoint_timeout,
    );
    drop(senders);
    (renamed, answering.join().unwrap())
}

#[test]
fn an_update_waits_for_a_slow_checkpoint_to_rename_its_session() {
    let busy = || Ok(RenameOutcome::CheckpointBusy("still being saved".into()));
    let minute = std::time::Duration::from_secs(60);
    let (renamed, left) = rename_with(vec![busy(), busy(), Ok(RenameOutcome::Renamed)], minute);
    renamed.unwrap();
    assert_eq!(left, 0);
    // Only a checkpoint is worth waiting for: a session that ends refuses the rename.
    let (renamed, left) = rename_with(
        vec![
            busy(),
            Err("session is shutting down".into()),
            Ok(RenameOutcome::Renamed),
        ],
        minute,
    );
    assert_eq!(renamed.unwrap_err().to_string(), "session is shutting down");
    assert_eq!(left, 1);
    // The wait has an end, and its error names the cause.
    let (renamed, left) = rename_with(
        vec![busy(), Ok(RenameOutcome::Renamed)],
        std::time::Duration::ZERO,
    );
    assert_eq!(renamed.unwrap_err().to_string(), "still being saved");
    assert_eq!(left, 1);
}
