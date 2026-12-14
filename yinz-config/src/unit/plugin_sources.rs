use super::*;
use std::os::unix::{ffi::OsStrExt, fs::symlink};

#[test]
fn special_sources_are_rejected_without_waiting_for_a_fifo_writer() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("blocked.scm");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let link = dir.path().join("link.scm");
    symlink(&fifo, &link).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let errors: Vec<_> = [fifo, link, dir.path().to_owned(), "/dev/null".into()]
            .iter()
            .map(|path| format!("{:#}", read_source_file(path).unwrap_err()))
            .collect();
        sender.send(errors).unwrap();
    });
    let errors = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("source validation must not wait for a FIFO writer");
    for error in errors {
        assert!(error.contains("not a regular file"), "{error}");
    }
}

#[test]
fn source_reader_follows_regular_symlinks_and_keeps_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.scm");
    let link = dir.path().join("current.scm");
    fs::write(&source, "(define value 1)").unwrap();
    symlink(&source, &link).unwrap();
    assert_eq!(
        read_source_file(&link).unwrap().as_deref(),
        Some("(define value 1)")
    );
    fs::File::create(&source)
        .unwrap()
        .set_len(MAX_PLUGIN_SOURCE_BYTES as u64 + 1)
        .unwrap();
    assert!(format!("{:#}", read_source_file(&link).unwrap_err()).contains("source-file budget"));
    fs::remove_file(source).unwrap();
    assert_eq!(read_source_file(&link).unwrap(), None);
}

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
        assert!(config.resolve_source(None).is_err());
        assert!(resolve(cwd.join(name).to_str().unwrap()).is_err());
    }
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
