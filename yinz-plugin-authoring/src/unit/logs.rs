use super::*;
use yinz_types::input::{git_plugin::GitPlugin, layout::RunPlugin};

#[test]
fn exact_identity_isolates_same_names_and_repository_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let repository = GitPlugin {
        repo: "https://example.com/a.git".into(),
        entrypoint: "plugin.kdl".into(),
        revision: None,
    };
    let other = GitPlugin {
        repo: "https://example.com/b.git".into(),
        ..repository.clone()
    };
    let first = cwd.join("rev1/plugin.kdl");
    let second = cwd.join("rev2/plugin.kdl");
    let marker = |repo: &GitPlugin, path: &Path| {
        LogIdentity::new(&RunPluginLocation::Git(repo.clone()), path, &cwd).marker()
    };
    let one = format!("{} [steel:plugin.kdl] console", marker(&repository, &first));
    let two = format!(
        "{} [steel:plugin.kdl] worker",
        marker(&other, &cwd.join("other/plugin.kdl"))
    );
    let three = format!("{} runtime error", marker(&repository, &second));
    let log = cwd.join("log");
    std::fs::write(&log, format!("old plugin.kdl\n{one}\n{two}\n{three}\n")).unwrap();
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
    let path = Path::new("/external/line\n\"[x]/plugin.kdl");
    let identity = LogIdentity::new(&RunPluginLocation::File(path.into()), path, Path::new("/"));
    let marker = identity.marker();
    assert!(!marker.contains('\n'));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    std::fs::write(&log, format!("{marker} stderr\nold plugin.kdl\n")).unwrap();
    assert_eq!(
        log_target_tail(&log, &LogTarget::File(path.into()), 0).unwrap(),
        format!("{marker} stderr\n")
    );
}

#[test]
fn non_utf8_source_identity_is_lossless() {
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(b"/p/\xff/plugin.kdl".to_vec()));
    let other = Path::new("/p/\u{fffd}/plugin.kdl");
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
                "file:tools.v2",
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
        symlink(&physical, base.join("tools.v2")).unwrap();
        assert!(lookup("alias").is_err());
        assert!(lookup("./tools.v2").is_err());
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
            "./tools.v2",
            "file:tools.v2",
            "./tools.v2/plugin.kdl",
        ] {
            assert_eq!(
                log_target_tail(&log, &lookup(target).unwrap(), 10).unwrap(),
                format!("{marker}\n")
            );
        }
    }
    let absolute = site.join("tools.v2");
    assert_eq!(
        log_target_tail(&log, &lookup(absolute.to_str().unwrap()).unwrap(), 10).unwrap(),
        entries[0].clone() + "\n"
    );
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

#[test]
fn legacy_scheme_log_does_not_redirect() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    for name in ["./keys.scm", "../keys.ss", "file:keys.sld", "keys.scm"] {
        let error =
            resolve_log_target(name, Some(cwd), None, &PluginAliases::default(), cwd).unwrap_err();
        assert!(format!("{error:#}").contains("plugin.kdl"));
    }
}
