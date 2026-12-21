use super::*;
use std::os::unix::fs::symlink;

#[test]
fn manifest_location_search_and_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    let user = tmp.path().join("user");
    let site = tmp.path().join("site");
    for dir in [&cwd, &user, &site] {
        fs::create_dir(dir).unwrap();
    }
    let physical = site.join("tools.v1");
    fs::create_dir(&physical).unwrap();
    let manifest = physical.join("plugin.kdl");
    let valid = "runner \"demo\"\nentrypoint \"launch\"\n";
    fs::write(physical.join("launch"), "ok").unwrap();
    fs::write(&manifest, valid).unwrap();
    let run = |name: &str| {
        yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            &format!("file:{name}"),
            Some(cwd.clone()),
        )
        .unwrap()
    };
    let resolve =
        |name: &str| PluginConfig::resolve_in(&run(name), [user.as_path(), site.as_path()]);
    for name in ["tools.v1", "tools.v1/plugin.kdl"] {
        let config = resolve(name).unwrap();
        let selected = config.manifest.as_ref().unwrap();
        assert_eq!(selected.selected, manifest);
        assert_eq!(selected.root, physical.canonicalize().unwrap());
        assert_eq!(selected.runner.as_deref(), Some("demo"));

        assert!(resolve(cwd.join(name).to_str().unwrap()).is_err());
    }
    let retired = site.join("old.scm");
    fs::create_dir(&retired).unwrap();
    fs::write(retired.join("plugin.kdl"), valid).unwrap();
    fs::write(retired.join("launch"), "ok").unwrap();
    symlink(&retired, user.join("panel")).unwrap();
    assert!(resolve("panel")
        .unwrap_err()
        .to_string()
        .contains("old.scm"));
    resolve("panel/plugin.kdl").unwrap();
    fs::create_dir(user.join("tools.v1")).unwrap();
    assert!(resolve("tools.v1").is_err());
    let higher = user.join("tools.v1/plugin.kdl");
    fs::write(&higher, "broken").unwrap();
    for name in ["tools.v1", "tools.v1/plugin.kdl"] {
        assert!(resolve(name).is_err());
    }
    fs::write(&higher, "runner \"exec\"\ncommand \"demo\"\n").unwrap();
    assert_eq!(
        resolve("tools.v1").unwrap().manifest.unwrap().selected,
        higher
    );
    symlink(&physical, cwd.join("tools.v1")).unwrap();
    for name in ["tools.v1", "tools.v1/plugin.kdl"] {
        let config = PluginConfig::from_run_plugin(&run(name)).unwrap();
        assert_eq!(
            config.manifest.unwrap().identity(),
            manifest.canonicalize().unwrap()
        );
    }
    let mut stale = PluginConfig::select_in(&run("tools.v1"), [])
        .unwrap()
        .manifest
        .unwrap();
    fs::remove_file(cwd.join("tools.v1")).unwrap();
    symlink(user.join("tools.v1"), cwd.join("tools.v1")).unwrap();
    assert!(stale
        .read(None)
        .unwrap_err()
        .to_string()
        .contains("directory changed"));
    assert!(stale.runner.is_none());
    fs::remove_file(cwd.join("tools.v1")).unwrap();
    symlink(&physical, cwd.join("tools.v1")).unwrap();
    fs::remove_file(&manifest).unwrap();
    for target in [&higher, &cwd.join("absent")] {
        symlink(target, &manifest).unwrap();
        for name in ["tools.v1", "tools.v1/plugin.kdl"] {
            let selected = PluginConfig::select_in(&run(name), []).unwrap();
            assert_eq!(
                selected.manifest.unwrap().selected,
                cwd.join("tools.v1/plugin.kdl")
            );
            assert!(resolve(name).is_err());
        }
        fs::remove_file(&manifest).unwrap();
    }
    fs::write(&manifest, valid).unwrap();
    fs::remove_file(physical.join("launch")).unwrap();
    symlink(&higher, physical.join("launch")).unwrap();
    let error = format!("{:#}", resolve("tools.v1").unwrap_err());
    assert!(
        error.contains("launch") && error.contains("entrypoint"),
        "{error}"
    );
}
