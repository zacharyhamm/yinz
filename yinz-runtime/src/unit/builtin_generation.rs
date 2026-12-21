use super::*;

#[test]
fn install_rejects_symlinked_web_source_directories() {
    for component in ["web", "web/static"] {
        let assets = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = assets.path().join(component);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let source = assets.path().join("web/static");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("app.js"), "unrelated").unwrap();

        let data = tempfile::tempdir().unwrap();
        let installed = data.path().join("plugins/builtins/web/static/app.js");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "keep").unwrap();

        let error = install_from(assets.path(), data.path()).unwrap_err();
        assert!(
            error.to_string().ends_with(link.to_str().unwrap()),
            "{error}"
        );
        assert_eq!(fs::read_to_string(installed).unwrap(), "keep");
    }
}

#[test]
fn session_generation_keeps_missing_builtins_missing_after_publication() {
    let data = tempfile::tempdir().unwrap();
    fs::create_dir(data.path().join("plugins")).unwrap();
    let generation = pin_session_generation(data.path()).unwrap();
    let entry = data.path().join("plugins/builtins/web/static/sample.js");
    assert!(!source_path(&entry).unwrap().exists());
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    fs::write(&entry, "new release").unwrap();
    let retained = source_path(&entry).unwrap();
    assert_ne!(retained, entry);
    assert!(!retained.exists());
    drop(generation);
    let _new_server = pin_session_generation(data.path()).unwrap();
    assert_eq!(
        fs::read_to_string(source_path(&entry).unwrap()).unwrap(),
        "new release"
    );
}

#[test]
fn session_generation_preserves_live_edits_then_pins_old_sources_after_exchange() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    fs::create_dir_all(root.join("web/static")).unwrap();
    let entry = root.join("web/static/sample.js");
    fs::write(&entry, "old").unwrap();
    fs::write(root.join("web/static/dependency.js"), "dependency old").unwrap();
    let generation = pin_session_generation(data.path()).unwrap();
    assert_eq!(source_path(&entry).unwrap(), entry);
    fs::write(&entry, "edited old").unwrap();
    // Ordinary editor writes still reload through the live installation.
    assert_eq!(
        fs::read_to_string(source_path(&entry).unwrap()).unwrap(),
        "edited old"
    );
    let backup = data.path().join("retired");
    fs::rename(&root, &backup).unwrap();
    fs::create_dir_all(root.join("web/static")).unwrap();
    fs::write(&entry, "new").unwrap();
    fs::write(root.join("web/static/dependency.js"), "dependency new").unwrap();
    fs::remove_dir_all(backup).unwrap();
    let retained = source_path(&entry).unwrap();
    assert_ne!(retained, entry);
    assert_eq!(fs::read_to_string(&retained).unwrap(), "edited old");
    assert_eq!(
        fs::read_to_string(retained.parent().unwrap().join("dependency.js")).unwrap(),
        "dependency old"
    );
    assert_eq!(
        source_path(&root.join("web/static/sample.js")).unwrap(),
        retained
    );
    drop(generation);
    assert!(!retained.exists());
    assert_eq!(source_path(&entry).unwrap(), entry);
    let _new_server = pin_session_generation(data.path()).unwrap();
    assert_eq!(
        fs::read_to_string(source_path(&entry).unwrap()).unwrap(),
        "new"
    );
}

#[test]
fn session_generation_remembers_removed_builtin_entrypoints_and_rejects_escapes() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    fs::create_dir_all(root.join("web/static")).unwrap();
    fs::write(root.join("web/static/sample.js"), "old").unwrap();
    let _generation = pin_session_generation(data.path()).unwrap();
    fs::rename(&root, data.path().join("retired")).unwrap();
    fs::create_dir(&root).unwrap();
    assert_eq!(
        fs::read_to_string(source_path(&root.join("web/static/sample.js")).unwrap()).unwrap(),
        "old"
    );
    assert!(source_path(&root.join("../secret.scm")).is_err());
}

#[test]
fn session_generation_reads_read_only_installation_without_sidecar() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    let plugins = data.path().join("plugins");
    let root = plugins.join("builtins");
    fs::create_dir_all(root.join("web/static")).unwrap();
    let entry = root.join("web/static/sample.js");
    fs::write(&entry, "read-only builtin").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o444)).unwrap();
    for directory in [&root, &plugins, data.path()] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o555)).unwrap();
    }
    // Restore directory permissions even if pinning failed, so cleanup can run.
    let result = pin_session_generation(data.path()).and_then(|generation| {
        let contents = fs::read_to_string(source_path(&root.join("web/static/sample.js"))?)?;
        Ok((generation, contents))
    });
    for directory in [data.path(), &plugins, &root] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (_generation, contents) = result.unwrap();
    assert_eq!(contents, "read-only builtin");
    assert!(!plugins.join(".yinz-update.lock").exists());
}

#[test]
fn static_assets_track_edits_and_survive_exchange() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    fs::create_dir_all(root.join("web/static")).unwrap();
    fs::write(root.join("web.scm"), "source").unwrap();
    fs::write(root.join("web/static/app.js"), "old").unwrap();
    fs::create_dir(root.join("frontend")).unwrap();
    fs::write(root.join("frontend/app.js"), "relative old").unwrap();
    fs::write(root.join("frontend/ignored.exe"), "ignore").unwrap();
    std::os::unix::fs::symlink("app.js", root.join("frontend/linked.js")).unwrap();
    let _generation = pin_session_generation(data.path()).unwrap();
    fs::write(root.join("web/static/app.js"), "edited old").unwrap();
    assert_eq!(
        fs::read_to_string(source_path(&root.join("web/static/app.js")).unwrap()).unwrap(),
        "edited old"
    );
    fs::rename(&root, data.path().join("backup")).unwrap();
    fs::create_dir_all(root.join("web/static")).unwrap();
    fs::write(root.join("web.scm"), "new source").unwrap();
    fs::write(root.join("web/static/app.js"), "new").unwrap();
    fs::remove_dir_all(data.path().join("backup")).unwrap();
    let retained = source_path(&root.join("web.scm")).unwrap();
    assert_eq!(
        fs::read_to_string(retained.parent().unwrap().join("web/static/app.js")).unwrap(),
        "edited old"
    );
    let retained_root = retained.parent().unwrap();
    assert!(!retained_root.join("frontend/app.js").exists());
    assert!(!retained_root.join("frontend/ignored.exe").exists());
    assert!(!retained_root.join("frontend/linked.js").exists());
}

#[test]
fn retained_web_denial_does_not_depend_on_file_permissions() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    fs::create_dir_all(root.join("static/site")).unwrap();
    fs::write(root.join("static/site/custom.json"), "").unwrap();
    let pin = pin_session_generation(data.path()).unwrap();
    let retained = {
        let mut state = pin._generation.as_ref().unwrap().state.lock().unwrap();
        // Model a recorded denial with a readable file at the same snapshot path.
        state.snapshot.web_asset_issues.push((
            "static/site/custom.json".into(),
            WebAssetIssue::Open(ErrorKind::PermissionDenied),
        ));
        state.snapshot.root.clone()
    };
    assert!(fs::read(retained.join("static/site/custom.json"))
        .unwrap()
        .is_empty());
    for path in [root.join("static/site"), retained.join("other")] {
        check_retained_web_assets(&path, open_root(&path).as_ref().ok()).unwrap();
    }
    let site = retained.join("static/site");
    let directory = open_root(&site).unwrap();
    let error = check_retained_web_assets(&site, Some(&directory)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(error.to_string(), "open asset custom.json");
}

#[test]
fn nested_static_assets_survive_exchange_without_unserved_records() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let shipped = [
        "web/static/vendor/preact.module.js",
        "web/static/vendor/LICENSE-preact.txt",
        "web/static/views/ui.js",
        "web/static/manifest.webmanifest",
        "web/static/icon-192.png",
    ];
    let install = |contents: &str| {
        fs::create_dir_all(root.join("web/static/vendor")).unwrap();
        fs::create_dir_all(root.join("web/static/views")).unwrap();
        fs::write(root.join("web.scm"), contents).unwrap();
        fs::write(root.join("web/static/vendor/VENDOR.md"), contents).unwrap();
        for path in shipped {
            fs::write(root.join(path), contents).unwrap();
        }
    };
    install("old");
    let _generation = pin_session_generation(data.path()).unwrap();
    // Resolve once before the exchange so the old installation is snapshotted.
    assert_eq!(
        source_path(&root.join("web.scm")).unwrap(),
        root.join("web.scm")
    );
    fs::rename(&root, data.path().join("backup")).unwrap();
    install("new");
    fs::remove_dir_all(data.path().join("backup")).unwrap();
    let retained = source_path(&root.join("web.scm")).unwrap();
    assert_ne!(retained, root.join("web.scm"));
    let retained = retained.parent().unwrap();
    for path in shipped {
        assert_eq!(
            fs::read_to_string(retained.join(path)).unwrap(),
            "old",
            "{path}"
        );
    }
    // The provenance record is installed but neither served nor retained.
    assert!(!retained.join("web/static/vendor/VENDOR.md").exists());
}

#[test]
fn deferred_access_keeps_the_removed_inode_and_releases_the_generation() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let entry = root.join("web/static/sample.js");
    fs::create_dir_all(root.join("web/static")).unwrap();
    fs::write(&entry, "A").unwrap();
    let pin = pin_session_generation(data.path()).unwrap();
    let other_pin = pin_session_generation(data.path()).unwrap();
    let generation = pin._generation.as_ref().unwrap();
    let weak = Arc::downgrade(generation);
    let identity = directory_identity(generation._root.as_ref()).unwrap();
    for bytes in ["B", "C"] {
        let backup = data.path().join("backup");
        fs::rename(&root, &backup).unwrap();
        fs::create_dir_all(root.join("web/static")).unwrap();
        fs::write(&entry, bytes).unwrap();
        fs::remove_dir_all(backup).unwrap();
    }
    assert_eq!(
        directory_identity(generation._root.as_ref()).unwrap(),
        identity
    );
    assert_eq!(
        generation
            ._root
            .as_ref()
            .unwrap()
            .metadata()
            .unwrap()
            .nlink(),
        0
    );
    let retained = source_path(&entry).unwrap();
    assert_eq!(fs::read(&retained).unwrap(), b"A");
    drop(pin);
    assert!(retained.exists());
    drop(other_pin);
    assert!(weak.upgrade().is_none());
    assert!(!retained.exists());
}

#[test]
fn replaced_directory_path_cannot_redirect_snapshot_descent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("builtins");
    let retired = temp.path().join("retired");
    let outside = temp.path().join("outside");
    fs::create_dir_all(root.join("static")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(root.join("static/source.js"), "confined").unwrap();
    fs::write(outside.join("app.js"), "outside").unwrap();
    fs::write(outside.join("escape.scm"), "outside").unwrap();

    let mut retained = Vec::new();
    let directory = crate::fs_beneath::open_root(&root).unwrap();
    walk_sources(&directory, Path::new(""), 0, &mut 0, &mut |path, entry| {
        if path == Path::new("static") {
            fs::rename(root.join(path), &retired).unwrap();
            std::os::unix::fs::symlink(&outside, root.join(path)).unwrap();
        }
        if let SourceEntry::File(mut input, _) = entry {
            let mut contents = String::new();
            input.read_to_string(&mut contents).unwrap();
            retained.push((path.to_owned(), contents));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        retained,
        vec![(PathBuf::from("static/source.js"), "confined".into())]
    );
    assert!(
        matches!(fingerprint(&directory).unwrap().as_slice(), [(path, Err(WebAssetIssue::SpecialFile))] if path == Path::new("static"))
    );
    let retained = snapshot(Some(&directory), &root).unwrap();
    assert!(!retained.root.join("static").exists());
}

#[test]
fn session_generation_distinguishes_invalid_roots_and_retains_servable_bytes() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, "").unwrap();
    assert!(pin_session_generation(data.path()).is_err());
    fs::remove_file(&root).unwrap();
    std::os::unix::fs::symlink(data.path(), &root).unwrap();
    assert!(pin_session_generation(data.path()).is_err());
    fs::remove_file(&root).unwrap();
    fs::create_dir_all(root.join("web/static")).unwrap();
    let entry = root.join("web/static/sample.js");
    fs::write(&entry, "old").unwrap();
    let pin = pin_session_generation(data.path()).unwrap();
    let records = root.join("private-records");
    fs::create_dir(&records).unwrap();
    for index in 0..33 {
        File::create(records.join(format!("{index:02}.json")))
            .unwrap()
            .set_len(WEB_ASSET_FILE_LIMIT)
            .unwrap();
    }
    let custom = root.join("static/custom.json");
    fs::create_dir(custom.parent().unwrap()).unwrap();
    File::create(&custom)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    fs::write(&entry, "edited").unwrap();
    assert_eq!(source_path(&entry).unwrap(), entry);
    let scheme = root.join("too-large.scm");
    File::create(&scheme)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    let directory = crate::fs_beneath::open_root(&root).unwrap();
    let before = fingerprint(&directory).unwrap();
    assert_eq!(source_path(&entry).unwrap(), entry);
    fs::write(&scheme, "edited").unwrap();
    assert!(before == fingerprint(&directory).unwrap());
    File::create(&scheme)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    let backup = data.path().join("backup");
    fs::rename(&root, &backup).unwrap();
    fs::create_dir(&root).unwrap();
    assert_eq!(fs::read(source_path(&entry).unwrap()).unwrap(), b"edited");
    assert_eq!(
        fs::metadata(source_path(&custom).unwrap()).unwrap().len(),
        WEB_ASSET_FILE_LIMIT + 1
    );
    assert!(!source_path(&scheme).unwrap().exists());
    drop(pin);
    fs::remove_dir(&root).unwrap();
    fs::rename(&backup, &root).unwrap();
    assert_eq!(fs::metadata(&scheme).unwrap().len(), 9 * 1024 * 1024);
    pin_session_generation(data.path()).unwrap();
}
