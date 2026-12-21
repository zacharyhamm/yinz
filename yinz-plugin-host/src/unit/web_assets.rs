use super::*;
#[test]
fn asset_freezing_confines_paths_and_refuses_links_special_files() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("static")).unwrap();
    let source = temp.path().join("plugin.kdl");
    std::fs::write(&source, "").unwrap();
    std::fs::write(temp.path().join("static/app.js"), "old").unwrap();
    std::fs::write(temp.path().join("static/ignored.exe"), "skip").unwrap();
    let files = load_directory(temp.path(), Some(&source), "static").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files["app.js"].etag.len(), 34);
    std::fs::write(temp.path().join("static/app.js"), "new").unwrap();
    assert_eq!(&*files["app.js"].bytes, b"old");
    for path in ["/tmp", "../static", "static/../static"] {
        assert!(load_directory(temp.path(), Some(&source), path).is_err());
    }
    symlink("static", temp.path().join("link")).unwrap();
    assert!(load_directory(temp.path(), Some(&source), "link").is_err());
    symlink("app.js", temp.path().join("static/leaf.js")).unwrap();
    assert!(load_directory(temp.path(), Some(&source), "static").is_err());
    std::fs::remove_file(temp.path().join("static/leaf.js")).unwrap();
    let fifo =
        std::ffi::CString::new(temp.path().join("static/fifo").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(load_directory(temp.path(), Some(&source), "static").is_err());
}
#[test]
fn a_builtin_without_a_source_path_publishes_only_installed_builtin_assets() {
    use std::{fs, os::unix::fs::symlink};
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let message = |directory: &str| {
        format!(
            "{:#}",
            load_directory(data.path(), None, directory).unwrap_err()
        )
    };
    fs::create_dir(data.path().join("plugins")).unwrap();
    let missing = message("builtin:web/static");
    assert!(
        missing.contains(root.join("web/static").to_str().unwrap()),
        "{missing}"
    );

    fs::create_dir_all(root.join("web/static/views")).unwrap();
    fs::write(root.join("web/static/app.js"), "app").unwrap();
    fs::write(root.join("web/static/views/agents.js"), "agents").unwrap();
    fs::write(data.path().join("plugins/outside.js"), "outside").unwrap();
    assert!(!root.join("web.scm").exists());
    let files = load_directory(data.path(), None, "builtin:web/static").unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["app.js", "views/agents.js"]
    );
    assert_eq!(&*files["app.js"].bytes, b"app");

    assert!(message("web/static").contains("plugin has no resolved source"));
    for directory in [
        "builtin:",
        "builtin:/tmp",
        "builtin:..",
        "builtin:web/../..",
    ] {
        assert!(message(directory).contains("confined relative path"));
    }
    symlink("../..", root.join("web/up")).unwrap();
    assert!(load_directory(data.path(), None, "builtin:web/up").is_err());
}
#[test]
fn asset_file_tree_and_depth_limits() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("big.js"), vec![0; 2 * 1024 * 1024 + 1]).unwrap();
    assert!(load_tree(open_root(temp.path()).unwrap()).is_err());
    std::fs::remove_file(temp.path().join("big.js")).unwrap();
    for i in 0..257 {
        std::fs::write(temp.path().join(format!("{i}.js")), "").unwrap();
    }
    assert!(load_tree(open_root(temp.path()).unwrap()).is_err());
    let deep = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(deep.path().join("a/b/c/d/e/f/g")).unwrap();
    assert!(load_tree(open_root(deep.path()).unwrap()).is_err());
}

#[test]
fn builtin_assets_remain_in_the_retained_generation_after_exchange() {
    use std::fs;

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let custom = data.path().join("custom");
    fs::create_dir_all(custom.join("frontend")).unwrap();
    fs::write(custom.join("frontend/app.js"), "custom bytes").unwrap();
    let install = |bytes| {
        for directory in ["web/static", "static/invalid", "static/sibling", "frontend"] {
            fs::create_dir_all(root.join(directory)).unwrap();
            fs::write(root.join(directory).join("app.js"), bytes).unwrap();
        }
        fs::write(root.join("plugin.kdl"), bytes).unwrap();
    };
    let source = root.join("plugin.kdl");
    let assert_assets = |expected: &[u8]| {
        // An SDK builtin has no source; a manifest plugin publishes both kinds of directory.
        for (source, directory) in [
            (None, "builtin:web/static"),
            (Some(source.as_path()), "builtin:web/static"),
            (Some(source.as_path()), "static/sibling"),
        ] {
            let files = load_directory(data.path(), source, directory).unwrap();
            assert_eq!(&*files["app.js"].bytes, expected);
        }
        let files =
            load_directory(data.path(), Some(&custom.join("plugin.kdl")), "frontend").unwrap();
        assert_eq!(&*files["app.js"].bytes, b"custom bytes");
    };
    let assert_invalid_site = || {
        let error = load_directory(data.path(), Some(&source), "static/invalid").unwrap_err();
        assert!(format!("{error:#}").contains("alias.txt"), "{error:#}");
    };
    for rollback in [true, false] {
        install("old bytes");
        let alias = root.join("static/invalid/alias.txt");
        std::os::unix::fs::symlink("app.js", &alias).unwrap();
        let _generation =
            yinz_runtime::builtin_generation::pin_session_generation(data.path()).unwrap();
        assert_invalid_site();
        let live_frontend = load_directory(data.path(), Some(&source), "frontend").unwrap();
        assert_eq!(&*live_frontend["app.js"].bytes, b"old bytes");

        let backup = data.path().join("backup");
        fs::rename(&root, &backup).unwrap();
        install("new bytes");
        assert_assets(b"old bytes");
        assert_invalid_site();
        let retained = yinz_runtime::builtin_generation::source_path(&source).unwrap();
        assert!(!retained
            .with_file_name("static/invalid/alias.txt")
            .is_symlink());
        assert!(!retained.with_file_name("static/invalid/alias.txt").exists());
        assert!(format!(
            "{:#}",
            load_directory(data.path(), Some(&source), "frontend").unwrap_err()
        )
        .contains("outside the retained builtin static directories"));
        if rollback {
            fs::remove_dir_all(&root).unwrap();
            fs::rename(&backup, &root).unwrap();
            fs::remove_file(alias).unwrap();
        } else {
            fs::remove_dir_all(backup).unwrap();
        }
        assert_invalid_site();
        assert_assets(b"old bytes");
    }
    assert_assets(b"new bytes");
}

#[test]
fn builtin_assets_remain_invalid_when_an_oversized_file_is_requested() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let oversized = root.join("web/static/custom.json");
    std::fs::create_dir_all(oversized.parent().unwrap()).unwrap();
    File::create(&oversized)
        .unwrap()
        .set_len(WEB_ASSET_FILE_LIMIT + 1)
        .unwrap();
    let _generation =
        yinz_runtime::builtin_generation::pin_session_generation(data.path()).unwrap();
    let assert_invalid_site = || {
        let error = load_directory(data.path(), None, "builtin:web/static").unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains(root.join("web/static").to_str().unwrap()),
            "{error}"
        );
        assert!(
            error.contains("asset file count or size exceeded at custom.json"),
            "{error}"
        );
    };
    assert_invalid_site();
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::create_dir_all(root.join("web/static")).unwrap();
    assert_invalid_site();
}

#[test]
fn builtin_assets_remain_local_errors_when_a_file_is_unreadable() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use yinz_runtime::builtin_generation::{pin_session_generation, source_path};

    if nix::unistd::Uid::current().is_root() {
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let source = root.join("plugin.kdl");
    let custom = root.join("static/private/custom.json");
    fs::create_dir_all(custom.parent().unwrap()).unwrap();
    fs::create_dir(root.join("static/public")).unwrap();
    fs::write(root.join("static/public/empty.js"), "").unwrap();
    fs::write(&source, "old").unwrap();
    File::create(&custom)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    let set_mode = |mode| fs::set_permissions(&custom, Permissions::from_mode(mode)).unwrap();
    let assert_invalid_site = |source: &Path, directory| {
        let error = load_directory(data.path(), Some(source), directory).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("open asset custom.json"), "{message}");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    };

    set_mode(0o000);
    {
        let _generation = pin_session_generation(data.path()).unwrap();
        assert_eq!(source_path(&source).unwrap(), source);
        assert_invalid_site(&source, "static/private");
    }
    set_mode(0o600);
    let _generation = pin_session_generation(data.path()).unwrap();
    set_mode(0o000);
    fs::write(root.join("static/public/edit.js"), "edited").unwrap();
    assert_eq!(source_path(&source).unwrap(), source);
    assert_invalid_site(&source, "static/private");

    fs::rename(&root, data.path().join("backup")).unwrap();
    fs::create_dir(&root).unwrap();
    let retained = source_path(&source).unwrap();
    assert_eq!(
        fs::read(retained.with_file_name("static/public/edit.js")).unwrap(),
        b"edited"
    );
    let retained_asset = retained
        .with_file_name("static/private")
        .join("custom.json");
    assert!(!retained_asset.exists());
    // A readable path in the snapshot cannot override the recorded denial.
    fs::write(&retained_asset, "").unwrap();
    assert_invalid_site(&source, "static/private");
    assert_invalid_site(&retained, "static/private");
    // The alternate spelling resolves on case-insensitive snapshot volumes.
    if retained.with_file_name("static/Private").is_dir() {
        assert_invalid_site(&retained, "static/Private");
    }
    let files = load_directory(data.path(), Some(&retained), "static/public").unwrap();
    assert!(files["empty.js"].bytes.is_empty());
}

#[test]
fn aggregate_asset_bytes_are_bounded_and_exact_limit_is_accepted() {
    let temp = tempfile::tempdir().unwrap();
    for i in 0..4 {
        std::fs::File::create(temp.path().join(format!("{i}.js")))
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
    }
    assert_eq!(load_tree(open_root(temp.path()).unwrap()).unwrap().len(), 4);
    std::fs::write(temp.path().join("extra.js"), "x").unwrap();
    assert!(load_tree(open_root(temp.path()).unwrap()).is_err());
}
