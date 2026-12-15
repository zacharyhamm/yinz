use super::*;
use std::{fs, os::unix::fs::symlink};

#[test]
fn explicit_manifest_and_recursive_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let root = dir.join("demo");
    fs::create_dir_all(root.join("nested")).unwrap();
    for name in [
        "plugin.kdl",
        "smoke.integration.test.scm",
        "helper.test.scm",
        "nested/other.test.scm",
        ".hidden.integration.test.scm",
        "ignored.data",
    ] {
        fs::write(root.join(name), "").unwrap();
    }
    let mut files = vec![];
    discover_manifest(&root, &mut files).unwrap();
    assert_eq!(files, [root.join("smoke.integration.test.scm")]);
    let mut files = vec![];
    discover(&root, &root, PluginTestKind::All, &mut files).unwrap();
    files.sort();
    assert_eq!(
        files,
        [
            "helper.test.scm",
            "nested/other.test.scm",
            "smoke.integration.test.scm"
        ]
        .map(|n| root.join(n))
    );
    fs::write(root.join("nested/inner.integration.test.scm"), "").unwrap();
    files.clear();
    discover_manifest(&root, &mut files).unwrap();
    assert_eq!(files.len(), 1);
    files.clear();
    discover(&root, &root, PluginTestKind::All, &mut files).unwrap();
    assert_eq!(files.len(), 4);
    let options = PluginTestOptions {
        kind: PluginTestKind::Unit,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    for report in [
        run_named(dir, dir, " demo ", &options, None, &cancel).unwrap(),
        run(dir, &root.join("plugin.kdl"), &options, None, &cancel).unwrap(),
    ] {
        assert!(!report.passed());
        let error = report.tests[0].error.as_ref().unwrap();
        for hint in [
            "Steel-only",
            "native",
            "yinz_plugin_sdk::testing::Harness",
            "yinz plugins check --file ./plugin.kdl from the selected plugin directory",
        ] {
            assert!(error.contains(hint), "{error}");
        }
    }
    assert!(run_named(dir, dir, "../demo", &options, None, &cancel).is_err());
    assert!(run_named(dir, dir, "demo.scm", &options, None, &cancel).is_err());
    symlink("demo", dir.join("linked")).unwrap();
    assert!(run_named(dir, dir, "linked", &options, None, &cancel).is_err());
    symlink("missing", dir.join("demo.scm")).unwrap();
    assert!(run_named(dir, dir, "demo", &options, None, &cancel).is_err());
    symlink("helper.test.scm", root.join("link.integration.test.scm")).unwrap();
    assert!(discover_manifest(&root, &mut vec![]).is_err());
}

#[test]
fn permissions_are_rechecked_after_preflight() {
    let grants = [PermissionType::RunCommands];
    check_manifest_permissions(&[], Some(&[])).unwrap();
    check_manifest_permissions(&grants, None).unwrap();
    check_manifest_permissions(&grants, Some(&grants)).unwrap();
    assert!(check_manifest_permissions(&grants, Some(&[])).is_err());
}

#[test]
fn scheme_precedence_and_manifest_filtering() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let demo = dir.join("demo");
    fs::create_dir(&demo).unwrap();
    fs::write(demo.join("plugin.kdl"), "malformed").unwrap();
    fs::write(
        demo.join("smoke.integration.test.scm"),
        r#"(test "smoke" (lambda () #t))"#,
    )
    .unwrap();
    let options = PluginTestOptions {
        filter: Some("other".into()),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let report = run_named(dir, dir, "demo", &options, None, &cancel).unwrap();
    assert_eq!(report.tests[0].error.as_deref(), Some("no matching tests"));
    let scheme = dir.join("demo.scm");
    fs::write(&scheme, "").unwrap();
    assert_eq!(named_target(dir, "demo").unwrap(), scheme);
    for name in ["demo.ss", "demo.sld", "demo.scm"] {
        assert_eq!(named_target(dir, name).unwrap(), dir.join(name));
    }
}

#[test]
fn oversized_runner_diagnostic_omits_environment() {
    let table = [(
        "local".into(),
        yinz_config::config::PluginRunner {
            program: "peer".into(),
            args: vec![],
            env: [(
                "SECRET".into(),
                "sensitive".repeat(yinz_ipc::MAX_IPC_FRAME_LEN / 32),
            )]
            .into(),
        },
    )]
    .into();
    let runners = TestRunners {
        table: Some(&table),
        config_error: None,
    };
    let info = ManifestInfo {
        path: "/demo/plugin.kdl".into(),
        runner: "local".into(),
        permissions: vec![],
    };
    let Err(error) = runners.prepare(info, None) else {
        panic!("oversized definition accepted")
    };
    assert_eq!(
        error.to_string(),
        "plugin runner configuration exceeds test request limit"
    );
}

#[test]
fn disposable_config_copies_only_the_selected_runner() {
    use yinz_config::config::Config;

    let config = Config::from_kdl(
        r#"plugin_runners {
    local "peer" "$literal *" { env { SELECTED "explicit value"; }; }
    unrelated "other" { env { UNRELATED "private"; }; }
}"#,
        None,
    )
    .unwrap();
    let table = &config.plugin_runners;
    assert_eq!(table.len(), 2);
    let runners = TestRunners {
        table: Some(table),
        config_error: None,
    };
    let prepare = |runner: &str| {
        let info = ManifestInfo {
            path: "/demo/plugin.kdl".into(),
            runner: runner.into(),
            permissions: vec![],
        };
        runners.prepare(info, None).unwrap().fragment
    };
    let selected = Config::from_kdl(&prepare("local"), None).unwrap();
    assert_eq!(
        selected.plugin_runners,
        [("local".into(), table["local"].clone())].into()
    );
    assert!(prepare("exec").is_empty());
}

#[test]
fn adjacent_steel_classifies_the_complete_integration_stem() {
    use PluginTestKind::{All, Integration, Unit};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let entry = root.join("demo.integration.scm");
    let short = root.join("demo.integration.test.scm");
    let long = root.join("demo.integration.integration.test.scm");
    let suites = |kind| {
        let mut files = Vec::new();
        discover(&entry, root, kind, &mut files).unwrap();
        files
    };
    fs::write(&entry, "").unwrap();
    fs::write(&short, "").unwrap();
    assert_eq!(suites(Integration), std::slice::from_ref(&short));

    fs::write(&long, "").unwrap();
    for kind in [Integration, All] {
        assert_eq!(suites(kind), [short.clone(), long.clone()]);
    }
    assert!(suites(Unit).is_empty());

    fs::remove_file(&short).unwrap();
    symlink("missing", &short).unwrap();
    assert!(suites(Unit).is_empty());
    let error = discover(&entry, root, Integration, &mut vec![]).unwrap_err();
    assert!(error.to_string().contains("refuses symlinks"), "{error}");
}

#[test]
fn adjacent_steel_checks_only_selected_links() {
    use PluginTestKind::{All, Integration, Unit};
    for (kind, selected, excluded, other) in [
        (
            Unit,
            "demo.test.scm",
            "demo.integration.test.scm",
            Integration,
        ),
        (
            Integration,
            "demo.integration.test.scm",
            "demo.test.scm",
            Unit,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let entry = root.join("demo.scm");
        fs::write(&entry, "").unwrap();
        fs::write(root.join(selected), "").unwrap();
        symlink("missing", root.join(excluded)).unwrap();
        let mut files = Vec::new();
        discover(&entry, root, kind, &mut files).unwrap();
        assert_eq!(files, [root.join(selected)]);
        for (path, selection) in [(entry.as_path(), other), (&entry, All), (root, kind)] {
            let error = discover(path, root, selection, &mut vec![]).unwrap_err();
            assert!(error.to_string().contains("refuses symlinks"), "{error}");
        }
    }
}
