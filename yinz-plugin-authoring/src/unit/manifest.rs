use super::*;
use std::os::unix::fs::symlink;

#[test]
fn legacy_scheme_managed_selection_preserves_files_and_guards_links() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for name in ["demo.scm", "demo.ss", "demo.sld"] {
        let path = dir.join(name);
        fs::write(&path, "sentinel").unwrap();
        assert!(managed(dir, name, true)
            .unwrap_err()
            .to_string()
            .contains("plugin.kdl"));
        assert!(file(&path).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "sentinel");
    }
    assert_eq!(
        managed(dir, "demo", false).unwrap(),
        dir.join("demo/plugin.kdl")
    );
    symlink(dir, dir.join("linked")).unwrap();
    assert!(managed(dir, "linked/demo", true).is_err());
}

#[test]
fn manifest_check_paths_provider_and_lines() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let selection = ManifestSelection::new(root.join("plugin.kdl")).unwrap();
    let runners = yinz_config::config::Config::from_kdl(r#"plugin_runners { demo "true"; }"#, None)
        .unwrap()
        .plugin_runners;
    let inspect = |text: &str| check(&selection, None, Some(text), &runners, None);
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("entry"), "").unwrap();
    for build in ["", "\nbuild \"true\""] {
        for (path, reason) in [
            ("absent", "expected an existing regular file"),
            ("entry/sub", "Not a directory"),
            ("dir", "not a regular file"),
        ] {
            let text=format!("/-runner \"ignored\"\nrunner \"demo\"\nentrypoint \"{path}\"\nworkers \"a\" \"b\"\npermissions \"ReadFiles\"{build}");
            let (r, launch) = inspect(&text);
            assert!(launch.is_none());
            assert_eq!(
                r.outline.iter().map(|e| e.line).collect::<Vec<_>>(),
                [2, 4, 4]
            );
            assert_eq!(r.permissions.len(), 1);
            if path == "absent" && !build.is_empty() {
                assert!(r.diagnostics.is_empty() && !r.warnings.is_empty(), "{r:?}");
            } else {
                assert!(r.diagnostics[0].contains(reason), "{r:?}");
            }
        }
    }
    let base = "runner \"demo\"\nentrypoint \"entry\"\nagent-provider \"p.json\"";
    for bad in ["{", "{}", r#"{"kind":"INVALID","executable":"test"}"#] {
        fs::write(root.join("p.json"), bad).unwrap();
        assert!(inspect(base).0.diagnostics[0].contains("agent-provider"));
    }
    fs::write(
        root.join("p.json"),
        r#"{"kind":"demo","executable":"test"}"#,
    )
    .unwrap();
    let (report, launch) = inspect(base);
    assert!(launch.is_some(), "{report:?}");
    assert!(syntax(&selection.selected, &" ".repeat(65537)).diagnostics[0].contains("exceeds"));
    for text in [
        "runner \"missing\"\nentrypoint \"entry\"",
        "runner \"exec\"\ncommand \"missing-command\"\nbuild \"true\"",
        "runner \"exec\"\ncommand \"./absent\"\nbuild \"missing-build\"",
        "runner \"exec\"\ncommand \"./entry\"",
    ] {
        assert!(!inspect(text).0.diagnostics.is_empty());
    }
}

#[test]
fn manifest_check_inline_provider_file_limit() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    let dir = repo.join("demo");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("plugin.kdl");
    fs::write(&file, "invalid disk manifest").unwrap();
    let selection = ManifestSelection::new(file).unwrap();
    let source = "runner \"exec\"\ncommand \"true\"\nagent-provider \"../provider.json\"";
    let inspect = || {
        check(
            &selection,
            Some(repo),
            Some(source),
            &Default::default(),
            None,
        )
    };
    let mut json = br#"{"kind":"demo","executable":"test"}"#.to_vec();
    json.resize(65_536, b' ');
    fs::write(repo.join("provider.json"), &json).unwrap();
    let (report, launch) = inspect();
    assert!(
        report.diagnostics.is_empty() && launch.is_some(),
        "{report:?}"
    );

    json.push(b' ');
    fs::write(repo.join("provider.json"), json).unwrap();
    let (report, launch) = inspect();
    assert!(launch.is_none());
    assert!(
        report.diagnostics[0].contains("../provider.json"),
        "{report:?}"
    );
    assert!(
        report.diagnostics[0].contains("exceeds 65536 bytes"),
        "{report:?}"
    );
}

#[test]
fn manifest_check_command_search() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("bin")).unwrap();
    symlink("/usr/bin/true", dir.join("bin/tool")).unwrap();
    fs::write(dir.join("tool"), "").unwrap();
    assert!(executable(dir, "tool", Some(OsStr::new(":bin"))).is_ok());
    assert!(format!(
        "{:#}",
        executable(dir, "tool", Some(OsStr::new(":absent"))).unwrap_err()
    )
    .contains("Permission denied"));
    assert!(executable(dir, "true", None).is_ok());
}

#[test]
fn directory_link_checks_only_the_selected_leaf() {
    let root = tempfile::tempdir().unwrap();
    let link = root.path().join("panel");
    let retired = root.path().join("old.scm");
    fs::create_dir(&retired).unwrap();
    symlink(&retired, &link).unwrap();
    assert!(file(&link).unwrap_err().to_string().contains("old.scm"));
    let manifest = link.join("plugin.kdl");
    assert_eq!(file(&manifest).unwrap(), manifest);
    let supported = root.path().join("supported");
    symlink(root.path(), &supported).unwrap();
    assert_eq!(file(&supported).unwrap(), supported.join("plugin.kdl"));
}
