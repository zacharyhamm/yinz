use super::*;

#[test]
fn inspection_reads_selected_installed_source_and_imports_again() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    let embedded = yinz_runtime::builtins::opencode::provider().unwrap();
    assert_eq!(
        inspect_agent_provider("yinz:agent-opencode", data.path()).unwrap(),
        embedded
    );
    assert!(inspect_agent_provider("yinz:compact-bar", data.path()).is_err());
    assert!(inspect_agent_provider("yinz:../agent-opencode", data.path()).is_err());
    std::fs::create_dir_all(&root).unwrap();
    let opencode = root.join("agent-opencode.scm");
    for path in [&opencode, &root.join("compact-bar.scm")] {
        std::fs::write(path, "(require \"./provider.scm\")").unwrap();
    }
    for kind in ["first", "second"] {
        std::fs::write(root.join("provider.scm"), format!("(provide agent-provider) (define agent-provider (hash \"kind\" \"{kind}\" \"executable\" \"/usr/bin/true\"))")).unwrap();
        let provider = inspect_agent_provider(opencode.to_str().unwrap(), data.path()).unwrap();
        assert_eq!(provider.kind, kind);
        assert!(inspect_agent_provider("yinz:compact-bar", data.path()).is_err());
        assert_eq!(
            inspect_agent_provider("yinz:agent-opencode", data.path()).unwrap(),
            embedded
        );
    }
}

#[test]
fn named_tests_use_the_selected_installed_suite_and_read_edits() {
    let data = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("agent-opencode.scm"), "; entry").unwrap();
    std::fs::write(
        user.path().join("agent-opencode.test.scm"),
        "invalid user suite",
    )
    .unwrap();
    for name in ["first", "second"] {
        std::fs::write(
            root.join("agent-opencode.test.scm"),
            format!("(test \"{name}\" (lambda () (assert #t)))"),
        )
        .unwrap();
        let report = crate::testing::run_named(
            data.path(),
            user.path(),
            "agent-opencode",
            &Default::default(),
            None,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert!(report.passed(), "{report:#?}");
        assert_eq!(report.tests.len(), 1);
        assert_eq!(report.tests[0].name, name);
    }
    assert!(crate::testing::run_named(
        user.path(),
        user.path(),
        "agent-opencode",
        &Default::default(),
        None,
        &std::sync::atomic::AtomicBool::new(false)
    )
    .is_err());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn inspection_reads_manifest_without_a_configured_runner() {
    use std::{fs, os::unix::fs::symlink};
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let dir = root.join("plugin");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("plugin.kdl");
    let inspect = |path: &Path| inspect_agent_provider(path.to_str().unwrap(), root);
    let source = "runner \"absent\"\nentrypoint \"./entry\"\n";
    fs::write(dir.join("entry"), "").unwrap();
    fs::write(&path, source).unwrap();
    let error = inspect(&path).unwrap_err().to_string();
    assert!(
        error.contains("plugin.kdl") && error.contains("agent-provider"),
        "{error}"
    );
    fs::write(&path, format!("{source}agent-provider \"provider.data\"\n")).unwrap();
    fs::write(
        dir.join("provider.data"),
        r#"{"kind":"offline","executable":"offline"}"#,
    )
    .unwrap();
    let alias = root.join("alias");
    symlink(&dir, &alias).unwrap();
    for selection in [&path, &dir, &alias] {
        assert_eq!(inspect(selection).unwrap().kind, "offline");
    }
    let linked = root.join("plugin.kdl");
    for target in [&path, &dir] {
        symlink(target, &linked).unwrap();
        let error = inspect(&linked).unwrap_err().to_string();
        assert!(error.contains("without following symlinks"), "{error}");
        fs::remove_file(&linked).unwrap();
    }
}
