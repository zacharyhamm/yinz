use super::*;
use std::os::unix::fs::symlink;

#[test]
fn manifest_check_selection_and_mutations() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let folder = dir.join("demo");
    fs::create_dir(&folder).unwrap();
    let target = folder.join("plugin.kdl");
    let scheme = dir.join("demo.scm");
    fs::write(&scheme, "original").unwrap();
    assert_eq!(managed(dir, "demo", true).unwrap(), scheme);
    fs::write(&target, "invalid").unwrap();
    let error = require_scheme(&target, None, "write").unwrap_err();
    let file_error = error.downcast_ref::<ManifestFileError>().unwrap();
    assert_eq!(file_error.selected, target);
    assert_eq!(file_diagnostic(&error), Some(file_error.to_string()));
    for name in ["demo", "demo/plugin.kdl"] {
        assert_eq!(managed(dir, name, true).unwrap(), target);
        assert!(crate::write(dir, name, "new", true, false, dir).is_err());
        assert!(crate::edit(dir, name, &[], dir).is_err());
    }
    assert_eq!(fs::read_to_string(&scheme).unwrap(), "original");
    assert!(!dir.join("demo.bak.scm").exists());
    for name in ["demo.scm", "demo.ss", "demo.sld"] {
        assert_eq!(managed(dir, name, true).unwrap(), dir.join(name));
    }
    for name in ["../demo", "demo.lua", "a/b/c"] {
        assert!(managed(dir, name, true).is_err());
    }
    symlink("demo", dir.join("link")).unwrap();
    assert!(managed(dir, "link", true).is_err());
    assert_eq!(
        managed(dir, "link", false).unwrap(),
        dir.join("link/plugin.kdl")
    );
    fs::remove_file(&target).unwrap();
    symlink("broken", &target).unwrap();
    assert!(crate::write(dir, "demo", "new", true, false, dir).is_err());
}

#[test]
fn manifest_check_linked_root_only_guards_selected_manifests() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("linked");
    symlink("real", &dir).unwrap();
    fs::create_dir_all(temp.path().join("real/folder/foo")).unwrap();
    for name in ["folder/foo", "folder/foo.scm"] {
        assert_eq!(
            managed(&dir, name, true).unwrap(),
            dir.join("folder/foo.scm")
        );
    }
    fs::write(dir.join("folder/foo/plugin.kdl"), "invalid").unwrap();
    assert!(managed(&dir, "folder/foo", true)
        .unwrap_err()
        .to_string()
        .contains("symlink"));
    assert_eq!(
        managed(&dir, "folder/foo.scm", true).unwrap(),
        dir.join("folder/foo.scm")
    );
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
            ("absent", "No such file"),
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
