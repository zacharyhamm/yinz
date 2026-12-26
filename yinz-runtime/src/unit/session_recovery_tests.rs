use super::*;

#[test]
fn recovery_survives_reopen_and_acknowledgements_are_per_run() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(pending(dir.path()).unwrap(), None);
    let first = begin(dir.path()).unwrap();
    assert_eq!(pending(dir.path()).unwrap(), Some(first.clone()));
    acknowledge(dir.path(), &first).unwrap();
    assert_eq!(pending(dir.path()).unwrap(), None);
    let second = begin(dir.path()).unwrap();
    acknowledge(dir.path(), &first).unwrap();
    assert_eq!(pending(dir.path()).unwrap(), Some(second.clone()));
    acknowledge(dir.path(), &second).unwrap();
    acknowledge(dir.path(), &first).unwrap();
    assert_eq!(pending(dir.path()).unwrap(), None);
}

#[test]
fn recovery_rejects_invalid_run_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    assert!(acknowledge(dir.path(), "../outside").is_err());
}

#[test]
fn a_run_moved_to_the_public_name_stays_pending_until_it_is_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let (private, public) = (dir.path().join("private"), dir.path().join("public"));
    // The session's folder can still hold the run of a server that ended.
    begin(&public).unwrap();
    let run = begin(&private).unwrap();
    relocate(&private, &public).unwrap();
    assert_eq!(pending(&public).unwrap(), Some(run.clone()));
    assert!(!private.exists());
    // Without a private folder there is nothing to move.
    relocate(&private, &public).unwrap();
    assert_eq!(pending(&public).unwrap(), Some(run.clone()));
    acknowledge(&public, &run).unwrap();
    assert_eq!(pending(&public).unwrap(), None);

    // A server that ends on purpose while its run is moved can acknowledge it first.
    let run = begin(&private).unwrap();
    acknowledge(&public, &run).unwrap();
    relocate(&private, &public).unwrap();
    assert_eq!(pending(&public).unwrap(), None);
}

/// The folder a private name leaves behind keeps its server from taking that name back, which a
/// rollback needs.
#[test]
fn the_private_folder_goes_even_if_its_run_cannot_be_moved() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    let obstacle = dir.path().join("obstacle");
    std::fs::write(&obstacle, "").unwrap();
    begin(&private).unwrap();
    let error = relocate(&private, &obstacle.join("public")).unwrap_err();
    assert!(
        format!("{error:#}").contains("create recovery directory"),
        "{error:#}"
    );
    assert!(!private.exists());
}
