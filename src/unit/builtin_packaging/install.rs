use yinz_runtime::builtin_generation::{asset_dir, install};

#[test]
fn install_failure_is_reported_without_removing_other_files() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("plugins"), "keep").unwrap();
    assert!(install(data.path()).is_err());
    assert_eq!(
        std::fs::read_to_string(data.path().join("plugins")).unwrap(),
        "keep"
    );
}

#[test]
fn reinstall_replaces_file_symlinks_without_writing_their_targets() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "unrelated").unwrap();
    let root = data.path().join("plugins/builtins/web/static");
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("app.js");
    std::os::unix::fs::symlink(outside.path(), &target).unwrap();
    install(data.path()).unwrap();
    assert!(!target.is_symlink());
    assert_eq!(
        std::fs::read(target).unwrap(),
        std::fs::read(asset_dir().join("web/static/app.js")).unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(outside.path()).unwrap(),
        "unrelated"
    );
}

#[test]
fn fresh_install_and_reinstall_match_the_web_tree() {
    use std::{
        collections::BTreeMap,
        fs,
        path::{Path, PathBuf},
    };

    fn inventory(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                inventory(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }

    let mut expected = BTreeMap::new();
    inventory(&asset_dir(), &asset_dir(), &mut expected);
    for path in expected.keys() {
        assert!(path.starts_with("web/static"), "{path:?}");
        assert!(!path.to_string_lossy().to_lowercase().contains("opencode"));
        assert!(!matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("scm" | "ss" | "sld")
        ));
    }
    assert_eq!(
        expected
            .keys()
            .filter(|p| p.starts_with("web/static/vendor")
                && p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("LICENSE-"))
            .count(),
        5
    );
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    for reinstall in [false, true] {
        if reinstall {
            fs::write(root.join("web/static/app.js"), "old").unwrap();
            for path in [
                "agent-opencode.scm",
                "web.scm",
                "custom",
                "web/static/user.js",
            ] {
                fs::write(root.join(path), "keep").unwrap();
                expected.insert(path.into(), b"keep".to_vec());
            }
        }
        install(data.path()).unwrap();
        let mut actual = BTreeMap::new();
        inventory(&root, &root, &mut actual);
        assert!(actual == expected);
    }
}

#[test]
fn install_refuses_a_symlinked_web_directory() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("web")).unwrap();
    assert!(install(data.path()).is_err());
    assert!(!outside.path().join("static").exists());
}
