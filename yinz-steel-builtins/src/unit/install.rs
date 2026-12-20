use super::*;

#[test]
fn fresh_install_omits_retired_notes_and_todos() {
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    assert!(!root.join("todos.scm").exists());
    assert!(builtin_path(data.path(), "todos").is_err());
}

#[test]
fn fresh_install_omits_retired_agent_service() {
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    for path in [
        "agent-service.scm",
        "agent-service",
        "shared/agent-status.scm",
    ] {
        assert!(!root.join(path).exists());
    }
}

#[test]
fn fresh_install_omits_retired_project_store_sources() {
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    assert!(!root.join("project-store.scm").exists());
    assert!(!root.join("shared/archive.scm").exists());
    assert!(!root.join("project-store").exists());
    assert!(!root.join("project-store.integration.test.scm").exists());
    let error = builtin_path(data.path(), "project-store").unwrap_err();
    assert!(
        error.to_string().contains("has no Scheme source"),
        "{error:#}"
    );
}

#[test]
fn fresh_install_omits_retired_palette_sources() {
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    assert!(!root.join("testing/palette.scm").exists());
    for tag in ["layout-palette", "session-palette", "configuration-palette"] {
        assert!(!root.join(format!("{tag}.scm")).exists());
        assert!(!root.join(format!("{tag}.test.scm")).exists());
        assert!(!root.join(format!("{tag}.integration.test.scm")).exists());
        let error = builtin_path(data.path(), tag).unwrap_err();
        assert!(
            error.to_string().contains("has no Scheme source"),
            "{error:#}"
        );
    }
}

#[test]
fn install_replaces_shipped_files_and_preserves_unrelated_files() {
    let source = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join("shared")).unwrap();
    std::fs::write(source.path().join("shared/module.scm"), "first").unwrap();
    std::fs::write(source.path().join("agent-opencode.scm"), "entry").unwrap();
    std::fs::write(source.path().join("agent-opencode.test.scm"), "suite").unwrap();
    install(source.path(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::write(root.join("custom.scm"), "unrelated").unwrap();
    std::fs::write(data.path().join("plugin-data.db"), "database").unwrap();
    std::fs::write(source.path().join("shared/module.scm"), "second").unwrap();
    install(source.path(), data.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("shared/module.scm")).unwrap(),
        "second"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("custom.scm")).unwrap(),
        "unrelated"
    );
    assert_eq!(
        std::fs::read_to_string(data.path().join("plugin-data.db")).unwrap(),
        "database"
    );
    assert!(root.join("agent-opencode.test.scm").is_file());
    assert!(builtin_path(data.path(), "agent-opencode").is_err());
    assert!(builtin_path(data.path(), "../agent-opencode").is_err());
    assert_eq!(
        builtin_path(data.path(), "custom").unwrap_err().to_string(),
        "unknown builtin plugin 'custom'"
    );
}

#[test]
fn install_failure_is_reported_without_removing_other_files() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("plugins"), "keep").unwrap();
    assert!(install(&asset_dir(), data.path()).is_err());
    assert_eq!(
        std::fs::read_to_string(data.path().join("plugins")).unwrap(),
        "keep"
    );
}

#[test]
fn reinstall_replaces_file_symlinks_without_writing_their_targets() {
    let source = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "unrelated").unwrap();
    std::fs::write(source.path().join("agent-opencode.scm"), "shipped").unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("agent-opencode.scm");
    std::os::unix::fs::symlink(outside.path(), &target).unwrap();
    install(source.path(), data.path()).unwrap();
    assert!(!target.is_symlink());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "shipped");
    assert_eq!(
        std::fs::read_to_string(outside.path()).unwrap(),
        "unrelated"
    );
}

#[test]
fn steel_source_resolution_shares_the_builtin_session_generation() {
    use yinz_steel::modules::SourceRoot;

    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    let entry = root.join("agent-opencode.scm");
    std::fs::write(&entry, "; old entry").unwrap();
    std::fs::write(root.join("dependency.scm"), "; old dependency").unwrap();
    // Pin through the builtin crate, then resolve through Steel after publication.
    // A second registry in either crate would incorrectly load the new sources.
    let _generation = pin_session_generation(data.path()).unwrap();
    let retired = data.path().join("retired");
    std::fs::rename(&root, &retired).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::write(&entry, "; new entry").unwrap();
    std::fs::write(root.join("dependency.scm"), "; new dependency").unwrap();
    std::fs::remove_dir_all(retired).unwrap();
    let mut sources = SourceRoot::file(&entry, Some(&root)).unwrap();
    assert_eq!(sources.read_entry().unwrap(), "; old entry");
    let origin = sources.entry_id().to_owned();
    assert_eq!(
        sources.load(&origin, "./dependency.scm").unwrap().source,
        "; old dependency"
    );
    assert_eq!(
        std::fs::read_to_string(crate::source_path(&entry).unwrap()).unwrap(),
        "; old entry"
    );
}

#[test]
fn fresh_install_omits_retired_status_bar_sources() {
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    for file in [
        "status-bar.scm",
        "status-bar.test.scm",
        "bar/status-render.scm",
        "bar/hints.scm",
        "bar/tips.scm",
        "shared/agent-service.scm",
    ] {
        assert!(!root.join(file).exists(), "{file}");
    }
    assert!(!root.join("status-bar.integration.test.scm").exists());
    assert!(builtin_path(data.path(), "status-bar").is_err());
}

#[test]
fn retired_provider_stale_install_has_no_builtin_authority() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    install(&asset_dir(), data.path()).unwrap();
    let stale = [
        "agent-opencode.scm",
        "agent-opencode.test.scm",
        "agent-opencode.integration.test.scm",
    ];
    for file in stale {
        assert!(!root.join(file).exists());
        std::fs::write(root.join(file), "; user copy").unwrap();
    }
    install(&asset_dir(), data.path()).unwrap();
    for file in stale {
        assert_eq!(
            std::fs::read_to_string(root.join(file)).unwrap(),
            "; user copy"
        );
    }
    assert!(builtin_path(data.path(), "agent-opencode")
        .unwrap_err()
        .to_string()
        .contains("unknown builtin"));
}

#[test]
fn fresh_install_only_ships_web_assets() {
    fn check(dir: &Path) {
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            if path.is_dir() {
                check(&path)
            } else {
                assert_ne!(
                    path.extension().and_then(|v| v.to_str()),
                    Some("scm"),
                    "{path:?}"
                );
            }
        }
    }
    let data = tempfile::tempdir().unwrap();
    install(&asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    assert!(root.join("web/static/app.js").is_file());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    check(&root);
}
