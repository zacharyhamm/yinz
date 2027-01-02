use super::*;

fn inputs(root: &Path) -> PathInputs {
    PathInputs::for_root(root)
}

#[test]
fn the_exact_test_cache_dir_beats_the_per_process_root_and_the_platform_cache() {
    let root = Path::new("/r");
    let mut inputs = inputs(root);
    assert_eq!(
        RuntimePaths::resolve(&inputs).unwrap().cache_dir(),
        Path::new("/r/cache")
    );

    inputs.test_cache_root = Some(PathBuf::from("/assigned"));
    inputs.pid = 4242;
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.cache_dir(), Path::new("/assigned/4242/cache"));

    inputs.test_cache_dir = Some(PathBuf::from("/shared"));
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.cache_dir(), Path::new("/shared"));
    assert_eq!(
        paths.session_info_dir(),
        Path::new("/shared")
            .join(CLIENT_SERVER_CONTRACT_DIR.as_str())
            .join("session_info")
    );
}

/// Two processes sharing a cache root get separate caches; the exact override is shared.
#[test]
fn per_process_caches_differ_by_pid() {
    let mut first = inputs(Path::new("/r"));
    first.test_cache_root = Some(PathBuf::from("/assigned"));
    let mut second = first.clone();
    first.pid = 1;
    second.pid = 2;
    assert_ne!(
        RuntimePaths::resolve(&first).unwrap().cache_dir(),
        RuntimePaths::resolve(&second).unwrap().cache_dir()
    );
    first.test_cache_dir = Some(PathBuf::from("/shared"));
    second.test_cache_dir = Some(PathBuf::from("/shared"));
    assert_eq!(
        RuntimePaths::resolve(&first).unwrap().cache_dir(),
        RuntimePaths::resolve(&second).unwrap().cache_dir()
    );
}

#[cfg(unix)]
#[test]
fn socket_root_precedence_ignores_tmpdir() {
    for (socket_override, runtime, expected) in [
        (
            Some("/socket-override"),
            Some("/runtime"),
            "/socket-override",
        ),
        (None, Some("/runtime"), "/runtime/yinz"),
        (None, None, "/Users/zacharyhamm/.yinz/run"),
    ] {
        for tmpdir in ["/tmp", "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T"] {
            let mut inputs = inputs(Path::new("/r"));
            inputs.home_dir = Some(PathBuf::from("/Users/zacharyhamm"));
            inputs.temp_dir = PathBuf::from(tmpdir);
            inputs.socket_dir = socket_override.map(PathBuf::from);
            inputs.runtime_dir = runtime.map(PathBuf::from);
            assert_eq!(
                RuntimePaths::resolve(&inputs).unwrap().socket_dir(),
                Path::new(expected).join(CLIENT_SERVER_CONTRACT_DIR.as_str()),
                "socket root {expected} with TMPDIR={tmpdir}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn no_socket_root_is_a_startup_error_naming_the_override() {
    let mut inputs = inputs(Path::new("/r"));
    inputs.socket_dir = None;
    inputs.runtime_dir = None;
    inputs.home_dir = None;
    let error = RuntimePaths::resolve(&inputs).unwrap_err().to_string();
    assert!(error.contains("set YINZ_SOCKET_DIR"), "{error}");
}

/// Builds share one local socket directory per contract; `cv1` is where sessions from builds
/// before and after the session-switch capability meet.
#[test]
fn socket_dir_is_contract_one() {
    assert_eq!(&*CLIENT_SERVER_CONTRACT_DIR, "cv1");
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r"))).unwrap();
    assert_eq!(paths.socket_dir(), Path::new("/r/run/cv1"));
}

#[test]
fn socket_paths_that_do_not_fit_sun_path_are_refused() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r"))).unwrap();
    let fits = "x".repeat(paths.max_session_name_bytes());
    let path = paths.socket_path(&fits.clone().into()).unwrap();
    assert_eq!(path.as_os_str().len(), YINZ_SOCK_MAX_LENGTH - 1);
    let too_long = format!("{fits}x");
    assert!(paths.socket_path(&too_long.into()).is_err());
}

#[cfg(unix)]
#[test]
fn temp_paths_hang_off_a_per_user_dir() {
    let mut inputs = inputs(Path::new("/r"));
    inputs.uid = 501;
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.tmp_dir(), Path::new("/r/tmp/yinz-501"));
    assert_eq!(paths.log_dir(), Path::new("/r/tmp/yinz-501/yinz-log"));
    assert_eq!(
        paths.log_file(),
        Path::new("/r/tmp/yinz-501/yinz-log/yinz.log")
    );
    assert_eq!(
        paths.plugin_tmp_dir(),
        Path::new("/r/tmp/yinz-501/plugin-tmp")
    );
}

#[test]
fn the_data_dir_prefers_an_existing_xdg_dir_then_an_existing_system_dir() {
    let root = tempfile::tempdir().unwrap();
    let inputs = inputs(root.path());
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.data_dir(), root.path().join("data"));
    assert_eq!(paths.xdg_data_dir(), root.path().join("data"));

    std::fs::create_dir_all(root.path().join("usr/share/yinz")).unwrap();
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.data_dir(), root.path().join("usr/share/yinz"));
    assert_eq!(
        paths.xdg_data_dir(),
        root.path().join("data"),
        "an existing system data dir changes data_dir but not xdg_data_dir"
    );

    std::fs::create_dir_all(root.path().join("data")).unwrap();
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.data_dir(), root.path().join("data"));
}

#[test]
fn a_data_dir_override_leaves_the_xdg_data_dir_alone() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r")))
        .unwrap()
        .with_data_dir(PathBuf::from("/custom"));
    assert_eq!(paths.data_dir(), Path::new("/custom"));
    assert_eq!(paths.xdg_data_dir(), Path::new("/r/data"));
}

#[test]
fn session_info_files_hang_off_the_session_folder() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r"))).unwrap();
    let session: SessionName = "work".into();
    let folder = Path::new("/r/cache/cv1/session_info/work");
    assert_eq!(paths.session_info_folder(&session), folder);
    assert_eq!(
        paths.session_info_cache_file(&session),
        folder.join("session-metadata.kdl")
    );
    assert_eq!(
        paths.session_layout_cache_file(&session),
        folder.join("session-layout.kdl")
    );
}

#[test]
fn creating_folders_prunes_empty_session_folders_only() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&inputs(root.path())).unwrap();
    std::fs::create_dir_all(paths.session_info_folder(&"empty".into())).unwrap();
    let kept = paths.session_info_folder(&"kept".into());
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(kept.join("session-layout.kdl"), "layout {}").unwrap();
    paths.create_config_and_cache_folders();
    assert!(paths.cache_dir().is_dir());
    assert!(paths.session_info_dir().is_dir());
    assert!(!paths.session_info_folder(&"empty".into()).exists());
    assert!(kept.is_dir());
}

#[test]
fn the_config_search_comes_from_home_xdg_and_system_inputs() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r"))).unwrap();
    assert_eq!(
        paths.config().default_config_dirs(),
        vec![
            Some(PathBuf::from("/r/home/.config/yinz")),
            Some(PathBuf::from("/r/config")),
            Some(PathBuf::from("/r/etc/yinz")),
        ]
    );
}

#[test]
fn named_native_session_info_root_is_independent_of_generic_cache() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/daemon"))).unwrap();
    let selected = Path::new("/client/session-info");
    let bound = paths.clone().with_session_info_dir(selected.into());
    assert_eq!(
        bound.session_info_folder(&"restored".into()),
        selected.join("restored")
    );
    assert_eq!(bound.cache_dir(), paths.cache_dir());
    assert_eq!(bound.socket_dir(), paths.socket_dir());
}

/// On macOS the platform config dir is also the data dir, which an installation or an earlier
/// session creates. It counts as the user's config directory only once it holds configuration.
#[test]
fn a_platform_directory_that_only_holds_data_does_not_take_the_first_config_file() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home/.config/yinz");
    let shared = root.path().join("shared");
    let mut inputs = inputs(root.path());
    inputs.project_config_dir = shared.clone();
    inputs.project_data_dir = shared.clone();
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    std::fs::create_dir_all(shared.join("plugins/builtins/web/static")).unwrap();
    std::fs::write(shared.join("plugin-data.db"), "").unwrap();
    assert_eq!(paths.config().user_config_dir(), Some(home.clone()));

    for entry in ["config.d", "layouts", "themes"] {
        std::fs::create_dir(shared.join(entry)).unwrap();
        assert_eq!(paths.config().user_config_dir(), Some(shared.clone()));
        std::fs::remove_dir(shared.join(entry)).unwrap();
    }
    std::fs::write(shared.join("config.kdl"), "").unwrap();
    assert_eq!(paths.config().user_config_dir(), Some(shared.clone()));
    assert!(!home.exists());

    std::fs::create_dir_all(&home).unwrap();
    assert_eq!(paths.config().user_config_dir(), Some(home));

    // A separate platform directory is the user's as soon as it exists.
    inputs.project_config_dir = root.path().join("config");
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    std::fs::remove_dir(root.path().join("home/.config/yinz")).unwrap();
    std::fs::create_dir(root.path().join("config")).unwrap();
    assert_eq!(
        paths.config().user_config_dir(),
        Some(root.path().join("config"))
    );
}

#[test]
fn session_socket_construction_rejects_names_that_are_not_session_entries() {
    let paths = RuntimePaths::resolve(&inputs(Path::new("/r"))).unwrap();
    for name in [
        "",
        ".",
        "..",
        "/outside",
        "x/y",
        "x\0y",
        ".session-locks",
        ".session-creation-locks",
        ".apps",
        "pty-broker-v2.sock",
    ] {
        assert!(paths.socket_path(&name.into()).is_err(), "{name:?}");
    }
    assert_eq!(
        paths.socket_path(&"my project".into()).unwrap(),
        paths.socket_dir().join("my project")
    );
    assert_eq!(paths.app_socket_dir(), paths.socket_dir().join(".apps"));
}

#[test]
fn keymaps_come_from_the_directory_that_was_given() {
    let mut inputs = inputs(Path::new("/r"));
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.keymap_dir(), Path::new("/usr/share/X11/xkb"));
    inputs.keymap_dir = "/nix/xkb".into();
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert_eq!(paths.keymap_dir(), Path::new("/nix/xkb"));
}

#[test]
fn the_wayland_display_is_a_path_or_a_name_in_the_runtime_dir() {
    let mut inputs = inputs(Path::new("/r"));
    for (display, runtime_dir, socket) in [
        (None, Some("/run/user/1"), None),
        (Some(""), Some("/run/user/1"), None),
        (
            Some("wayland-1"),
            Some("/run/user/1"),
            Some("/run/user/1/wayland-1"),
        ),
        (Some("wayland-1"), None, None),
        (Some("/tmp/wayland"), None, Some("/tmp/wayland")),
    ] {
        inputs.wayland_display = display.map(PathBuf::from);
        inputs.runtime_dir = runtime_dir.map(PathBuf::from);
        let paths = RuntimePaths::resolve(&inputs).unwrap();
        assert_eq!(
            paths.wayland_display(),
            socket.map(Path::new),
            "{display:?}"
        );
    }
}
