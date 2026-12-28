use std::os::unix::fs::PermissionsExt;

#[test]
fn local_rows_report_the_invalid_socket_directory_and_remedy() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    std::fs::create_dir_all(paths.socket_dir().parent().unwrap()).unwrap();
    std::fs::write(paths.socket_dir(), b"").unwrap();
    let error = crate::session_discovery::local_rows(&paths).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains(&paths.socket_dir().display().to_string()),
        "{message}"
    );
    assert!(message.contains("YINZ_SOCKET_DIR"), "{message}");
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotADirectory
    );
}

#[test]
fn prepare_socket_dir_creates_the_directory_with_mode_0700() {
    let dir = tempfile::tempdir().unwrap();
    let sock_dir = dir.path().join("a").join("b");

    crate::prepare_socket_dir(&sock_dir).unwrap();

    let mode = std::fs::metadata(&sock_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn prepare_socket_dir_preserves_secure_modes_and_tightens_insecure_ones() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [0o700, 0o755, 0o2700] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        crate::prepare_socket_dir(dir.path()).unwrap();
        let permissions = std::fs::metadata(dir.path()).unwrap().permissions();
        assert_eq!(permissions.mode() & 0o7777, 0o700);
    }
}

#[test]
fn prepare_socket_dir_reports_a_parent_that_is_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-dir");
    std::fs::write(&file, b"").unwrap();
    let sock_dir = file.join("sock");

    let message = crate::prepare_socket_dir(&sock_dir).unwrap_err();

    assert!(message.contains("socket directory"), "{message}");
    assert!(
        message.contains(&sock_dir.display().to_string()),
        "{message}"
    );
}

#[test]
fn prepare_socket_dir_rejects_symlinks_and_leaves_owned_parents_alone() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = dir.path().join("sockets");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = crate::prepare_socket_dir(&link).unwrap_err();
    assert!(error.contains("socket directory"), "{error}");
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o755
    );

    // Parents the user owns are under the user's control, so their mode is left alone.
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o777)).unwrap();
    crate::prepare_socket_dir(&target.join("nested")).unwrap();
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o777
    );
}

#[test]
fn local_session_targets_validate_the_full_encoded_path_before_connecting() {
    use crate::session_target::SessionTarget;
    let inputs = yinz_runtime::PathInputs::for_root(std::path::Path::new("/r"));
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    let fits = "a".repeat(paths.max_session_name_bytes() - 2) + "é";
    let target = SessionTarget::local(&paths, &fits.clone().into()).unwrap();
    assert_eq!(target.socket, paths.socket_dir().join(&fits));
    for name in [
        &(fits + "x"),
        "../another",
        "prefix\0suffix",
        "pty-broker-v1.sock",
    ] {
        assert!(
            SessionTarget::local(&paths, &name.into()).is_err(),
            "{name:?}"
        );
    }
}
