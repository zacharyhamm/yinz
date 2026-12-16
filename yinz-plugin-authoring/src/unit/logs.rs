use super::*;
use yinz_types::input::{git_plugin::GitPlugin, layout::RunPlugin};

#[test]
fn paths_aliases_and_missing_sources_resolve_without_loading() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("nested")).unwrap();
    let path = cwd.join("nested/main.scm");
    std::fs::write(&path, "").unwrap();
    std::os::unix::fs::symlink(cwd.join("nested"), cwd.join("linked")).unwrap();
    let repository = GitPlugin {
        repo: "https://example.com/a.git".into(),
        entrypoint: "main.scm".into(),
        revision: None,
    };
    let aliases = PluginAliases::from_data(
        [
            (
                "file".into(),
                RunPlugin {
                    location: RunPluginLocation::File(path.clone()),
                    ..Default::default()
                },
            ),
            (
                "repo".into(),
                RunPlugin {
                    location: RunPluginLocation::Git(repository.clone()),
                    ..Default::default()
                },
            ),
            (
                "builtin".into(),
                RunPlugin {
                    location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("agent")),
                    ..Default::default()
                },
            ),
        ]
        .into(),
    );
    for name in [
        path.to_str().unwrap(),
        "./nested/main.scm",
        "../nested/main.scm",
        "./linked/main.scm",
        "file:./nested/main.scm",
        "file",
    ] {
        let base = if name.starts_with("../") {
            cwd.join("nested")
        } else {
            cwd.clone()
        };
        assert!(
            matches!(resolve_log_target(name, None, None, &aliases, &base).unwrap(), LogTarget::File(found) if found == path),
            "{name}"
        );
    }
    for name in ["repo", &repository.descriptor()] {
        assert!(
            matches!(resolve_log_target(name, None, None, &aliases, &cwd).unwrap(), LogTarget::Repository(found) if found == repository.descriptor())
        );
    }
    for name in ["builtin", "yinz:agent"] {
        assert!(
            matches!(resolve_log_target(name, None, None, &aliases, &cwd).unwrap(), LogTarget::Builtin(found) if found == "agent")
        );
    }
    assert!(
        matches!(resolve_log_target("nested/main", Some(&cwd), None, &aliases, &cwd).unwrap(), LogTarget::Legacy(found) if found == path)
    );
    std::fs::remove_file(&path).unwrap();
    assert!(
        matches!(resolve_log_target("./linked/main.scm", None, None, &aliases, &cwd).unwrap(), LogTarget::File(found) if found == path)
    );
    assert!(
        matches!(resolve_log_target("./absent/../main.scm", None, None, &aliases, &cwd).unwrap(), LogTarget::File(found) if found == cwd.join("main.scm"))
    );
}

#[test]
fn exact_identity_isolates_same_names_and_repository_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let repository = GitPlugin {
        repo: "https://example.com/a.git".into(),
        entrypoint: "main.scm".into(),
        revision: None,
    };
    let other = GitPlugin {
        repo: "https://example.com/b.git".into(),
        ..repository.clone()
    };
    let first = cwd.join("rev1/main.scm");
    let second = cwd.join("rev2/main.scm");
    let marker = |repo: &GitPlugin, path: &Path| {
        LogIdentity::new(&RunPluginLocation::Git(repo.clone()), path, &cwd).marker()
    };
    let one = format!("{} [steel:main.scm] console", marker(&repository, &first));
    let two = format!(
        "{} [steel:main.scm] worker",
        marker(&other, &cwd.join("other/main.scm"))
    );
    let three = format!("{} runtime error", marker(&repository, &second));
    let log = cwd.join("log");
    std::fs::write(&log, format!("old main.scm\n{one}\n{two}\n{three}\n")).unwrap();
    assert_eq!(
        log_target_tail(&log, &LogTarget::File(first), 10).unwrap(),
        format!("{one}\n")
    );
    assert_eq!(
        log_target_tail(&log, &LogTarget::Repository(repository.descriptor()), 10).unwrap(),
        format!("{one}\n{three}\n")
    );
    assert_eq!(
        log_target_tail(&log, &LogTarget::Repository(repository.descriptor()), 1).unwrap(),
        format!("{three}\n")
    );
    assert!(
        log_target_tail(&cwd.join("missing"), &LogTarget::File(second), 10)
            .unwrap_err()
            .to_string()
            .contains("no yinz log")
    );
}

#[test]
fn escaped_identity_survives_log_framing() {
    let path = Path::new("/external/line\n\"[x]/main.scm");
    let identity = LogIdentity::new(&RunPluginLocation::File(path.into()), path, Path::new("/"));
    let marker = identity.marker();
    assert!(!marker.contains('\n'));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    std::fs::write(&log, format!("{marker} stderr\nold main.scm\n")).unwrap();
    assert_eq!(
        log_target_tail(&log, &LogTarget::File(path.into()), 0).unwrap(),
        format!("{marker} stderr\n")
    );
}

#[test]
fn builtin_aliases_exclude_legacy_and_bare_names_ignore_other_sources_messages() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let builtin = LogIdentity::new(
        &RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("agent-policy")),
        Path::new("agent-policy"),
        dir.path(),
    )
    .marker();
    let file = LogIdentity::new(
        &RunPluginLocation::File("/p/other.scm".into()),
        Path::new("/p/other.scm"),
        dir.path(),
    )
    .marker();
    let entry = format!("{builtin} [steel:agent-policy] new");
    let source = dir.path().join("agent-policy.scm");
    std::fs::write(&source, "").unwrap();
    let managed = LogIdentity::new(
        &RunPluginLocation::File(source.clone()),
        &source,
        dir.path(),
    )
    .marker();
    std::fs::write(
        &log,
        format!("[steel:agent-policy] old\n{entry}\n{managed} managed\n{file} mentions agent-policy.scm\n"),
    )
    .unwrap();
    assert_eq!(
        log_target_tail(&log, &LogTarget::Builtin("agent-policy".into()), 10).unwrap(),
        format!("{entry}\n")
    );
    let target = resolve_log_target(
        "agent-policy",
        Some(dir.path()),
        None,
        &PluginAliases::default(),
        dir.path(),
    )
    .unwrap();
    assert!(matches!(&target, LogTarget::Legacy(path) if *path == source));
    assert_eq!(
        log_target_tail(&log, &target, 10).unwrap(),
        format!("[steel:agent-policy] old\n{entry}\n{managed} managed\n")
    );
}

#[test]
fn non_utf8_source_identity_is_lossless() {
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(b"/p/\xff/main.scm".to_vec()));
    let other = Path::new("/p/\u{fffd}/main.scm");
    let identity = LogIdentity::new(
        &RunPluginLocation::File(path.clone()),
        &path,
        Path::new("/"),
    );
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    std::fs::write(&log, identity.marker() + " line\n").unwrap();
    assert!(!log_target_tail(&log, &LogTarget::File(path), 1)
        .unwrap()
        .is_empty());
    assert!(log_target_tail(&log, &LogTarget::File(other.into()), 1)
        .unwrap()
        .is_empty());
}

#[test]
fn file_aliases_select_the_loaders_fallback_and_preferred_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cwd = root.join("cwd");
    let scripts = root.join("scripts");
    for directory in [&cwd, &scripts] {
        std::fs::create_dir_all(directory).unwrap();
    }
    for name in ["keys.scm", "keys.ss", "keys.sld"] {
        let fallback = scripts.join(name);
        let (location, relative_path) =
            yinz_runtime::plugin_location::parse_plugin_location_with_relative(
                &format!("file:{name}"),
                Some(cwd.clone()),
            )
            .unwrap();
        let plugin = RunPlugin {
            location,
            relative_path,
            ..Default::default()
        };
        let config = PluginConfig::from_run_plugin(&plugin).unwrap();
        let aliases = PluginAliases::from_data([("alias".into(), plugin)].into());
        std::fs::write(&fallback, "fallback").unwrap();
        let preferred = cwd.join(name);
        for expected in [&fallback, &preferred] {
            std::fs::write(expected, "source").unwrap();
            let loaded = config.resolve_source(Some(&scripts)).unwrap().0;
            assert_eq!(&loaded, expected);
            let target = resolve_log_target("alias", Some(&scripts), None, &aliases, &cwd).unwrap();
            assert!(matches!(&target, LogTarget::File(path) if path == &loaded));
            let selected = LogIdentity::new(&config.location, &loaded, &cwd).marker() + " selected";
            let unrelated = LogIdentity::new(&config.location, &root.join(name), &cwd).marker();
            let log = root.join("log");
            std::fs::write(&log, format!("{selected}\n{unrelated} unrelated\n")).unwrap();
            assert_eq!(log_target_tail(&log, &target, 10).unwrap(), selected + "\n");
        }
        std::fs::remove_file(&fallback).unwrap();
        std::fs::remove_file(&preferred).unwrap();
        assert!(matches!(
            resolve_log_target("alias", Some(&scripts), None, &aliases, &cwd).unwrap(),
            LogTarget::File(path) if path == cwd.join(name)
        ));
    }
}

#[test]
fn plugin_cli_explicit_targets_match_log_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let path = cwd.join("space name.scm");
    for target in [
        path.display().to_string(),
        "./space name.scm".into(),
        format!(
            "../{}/space name.scm",
            cwd.file_name().unwrap().to_str().unwrap()
        ),
        format!("file:{}", path.display()),
        format!("file://{}", path.display()),
        format!("file://{}", path.display()).replace(' ', "%20"),
        "file:./space name.scm".into(),
    ] {
        let resolved = resolve_explicit_plugin_path(&target, &cwd)
            .unwrap()
            .unwrap();
        assert_eq!(source_path(&resolved, &cwd), path, "{target}");
        assert!(
            matches!(resolve_log_target(&target, None, None, &PluginAliases::default(), &cwd).unwrap(), LogTarget::File(found) if found == path)
        );
    }
    for name in ["foo", "foo.scm", "folder/foo", " space.scm "] {
        assert_eq!(resolve_explicit_plugin_path(name, &cwd).unwrap(), None);
    }
    assert_eq!(
        resolve_explicit_plugin_path("./ missing.scm ", &cwd).unwrap(),
        Some(cwd.join(" missing.scm "))
    );
}

#[test]
fn manifest_selection_preserves_native_markers_and_first_candidate_errors() {
    for siblings in [*b"abc", [0xfd, 0xfe, 0xff]] {
        check_manifest_selection(siblings);
    }
}

fn check_manifest_selection(siblings: [u8; 3]) {
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [cwd, user, site] = ["cwd", "user", "site"].map(|name| root.join(name));
    let aliases = PluginAliases::from_data(
        [(
            "alias".into(),
            yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
                "file:tools.scm",
                Some(cwd.clone()),
            )
            .unwrap(),
        )]
        .into(),
    );
    let lookup = |name| resolve_log_target(name, Some(&user), Some(&site), &aliases, &cwd);
    let log = root.join("log");
    let mut entries = vec![];
    for (index, base) in [&site, &user, &cwd].into_iter().enumerate() {
        let physical = root.join(std::ffi::OsString::from_vec(vec![siblings[index]]));
        match std::fs::create_dir(&physical) {
            Ok(()) => {},
            Err(error)
                if !siblings[index].is_ascii()
                    && matches!(error.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) =>
            {
                return;
            },
            Err(error) => panic!("creating {physical:?}: {error}"),
        }
        std::fs::create_dir_all(base).unwrap();
        symlink(&physical, base.join("tools.scm")).unwrap();
        assert!(lookup("alias").is_err());
        assert!(lookup("./tools.scm").is_err());
        let path = physical.join("plugin.kdl");
        if index == 1 {
            symlink(root.join("missing"), &path).unwrap();
        } else {
            std::fs::write(&path, "invalid").unwrap();
        }
        let marker = LogIdentity::manifest(&RunPluginLocation::File(path.clone()), &path).marker();
        entries.push(marker.clone());
        std::fs::write(&log, entries.join("\n")).unwrap();
        for target in [
            "alias",
            "./tools.scm",
            "file:tools.scm",
            "./tools.scm/plugin.kdl",
        ] {
            assert_eq!(
                log_target_tail(&log, &lookup(target).unwrap(), 10).unwrap(),
                format!("{marker}\n")
            );
        }
    }
    let absolute = site.join("tools.scm");
    assert_eq!(
        log_target_tail(&log, &lookup(absolute.to_str().unwrap()).unwrap(), 10).unwrap(),
        entries[0].clone() + "\n"
    );
}

#[test]
fn scheme_links_and_manifest_link_keep_separate_histories() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let script = cwd.join("keys.scm");
    let manifest = cwd.join("plugin.kdl");
    std::fs::write(&script, "").unwrap();
    for name in ["current", "current.v2", "current.lua"] {
        symlink("keys.scm", cwd.join(name)).unwrap();
    }
    symlink("keys.scm", &manifest).unwrap();
    let scheme = LogIdentity::new(&RunPluginLocation::File(script.clone()), &script, &cwd).marker();
    let selected =
        LogIdentity::manifest(&RunPluginLocation::File(manifest.clone()), &manifest).marker();
    let log = cwd.join("log");
    std::fs::write(&log, format!("{scheme}\n{selected}\n")).unwrap();

    for (name, expected) in [
        ("./current", &scheme),
        ("file:current", &scheme),
        ("./current.v2", &scheme),
        ("file:current.v2", &scheme),
        ("./plugin.kdl", &selected),
        ("file:plugin.kdl", &selected),
    ] {
        let target = resolve_log_target(name, None, None, &PluginAliases::default(), &cwd).unwrap();
        assert_eq!(
            log_target_tail(&log, &target, 10).unwrap(),
            format!("{expected}\n"),
            "{name}"
        );
    }
    for name in ["./current.lua", "file:current.lua"] {
        assert!(resolve_log_target(name, None, None, &PluginAliases::default(), &cwd).is_err());
    }
}

#[test]
fn explicit_scheme_history_ignores_competing_scripts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [cwd, user, site] = ["cwd", "user", "site"].map(|name| root.join(name).join("child"));
    let log = root.join("log");
    for name in ["./keys.scm", "../keys.ss", "file:keys.sld"] {
        let relative = name.strip_prefix("file:").unwrap_or(name);
        let mut markers = vec![];
        for base in [&cwd, &site, &user] {
            std::fs::create_dir_all(base).unwrap();
            let path = base.join(relative);
            std::fs::write(&path, "").unwrap();
            markers.push(
                LogIdentity::new(&RunPluginLocation::File(path.clone()), &path, &cwd).marker(),
            );
            if base == &cwd {
                std::fs::remove_file(path).unwrap();
                continue;
            }
            std::fs::write(&log, markers.join("\n")).unwrap();
            let target = resolve_log_target(
                name,
                Some(&user),
                Some(&site),
                &PluginAliases::default(),
                &cwd,
            )
            .unwrap();
            assert_eq!(
                log_target_tail(&log, &target, 10).unwrap(),
                markers[0].clone() + "\n"
            );
        }
    }
}

#[test]
fn manifest_directory_and_alias_select_only_marked_history() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let [selected, other] = ["tools", "other"].map(|name| {
        let root = cwd.join(name);
        std::fs::create_dir(&root).unwrap();
        let path = root.join("plugin.kdl");
        std::fs::write(&path, "runner \"exec\"\ncommand \"peer\"\n").unwrap();
        LogIdentity::manifest(&RunPluginLocation::File(path.clone()), &path).marker()
    });
    let aliases = PluginAliases::from_data(
        [(
            "my-tools".into(),
            RunPlugin {
                location: RunPluginLocation::File(cwd.join("tools")),
                ..Default::default()
            },
        )]
        .into(),
    );
    let path = cwd.join("tools/plugin.kdl");
    let url = format!("file://{}", path.display());
    let file = cwd.join("log");
    let tag = format!("[exec:{}]", path.display());
    let first = format!("{selected} {tag} output\n");
    let second = format!("{selected} {tag} [stderr] final\n");
    std::fs::write(
        &file,
        format!("{first}{other} {tag} foreign\n{tag} unmarked\n{second}"),
    )
    .unwrap();
    for name in [
        "./tools",
        "./tools/plugin.kdl",
        "file:tools",
        "my-tools",
        url.as_str(),
    ] {
        let target = resolve_log_target(name, None, None, &aliases, &cwd).unwrap();
        assert_eq!(
            log_target_tail(&file, &target, 1).unwrap(),
            second,
            "{name}"
        );
        assert_eq!(
            log_target_tail(&file, &target, 10).unwrap(),
            format!("{first}{second}"),
            "{name}"
        );
    }
}
