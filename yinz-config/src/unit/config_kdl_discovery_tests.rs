use super::*;
#[test]
fn discovery_ignores_lua_and_reloads_kdl_and_overlays() {
    let dir = tempfile::tempdir().unwrap();
    let lua = dir.path().join("config.lua");
    std::fs::write(&lua, "error('must never execute')").unwrap();
    let defaults = Config::from_default_assets().unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap(),
        defaults
    );
    let kdl = dir.path().join("config.kdl");
    assert_eq!(
        Config::config_file_path(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()),
        Some(kdl.clone())
    );
    std::fs::write(&kdl, "mouse_mode false\n").unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap()
        .options
        .mouse_mode,
        Some(false)
    );
    let overlays = dir.path().join(CONFIG_OVERLAY_DIR_NAME);
    std::fs::create_dir(&overlays).unwrap();
    std::fs::write(overlays.join("10-override.kdl"), "mouse_mode true\n").unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap()
        .options
        .mouse_mode,
        Some(true)
    );
    std::fs::write(overlays.join("10-override.kdl"), "mouse_mode false\n").unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap()
        .options
        .mouse_mode,
        Some(false)
    );
    assert!(Config::load(
        Some(&lua),
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty()
    )
    .unwrap_err()
    .to_string()
    .contains("Lua configuration is no longer supported"));
    assert_eq!(
        std::fs::read_to_string(&lua).unwrap(),
        "error('must never execute')"
    );
}

/// Resolving where `config.kdl` belongs never creates a directory, so a check or an attach
/// cannot hide a configuration kept in the platform directory, and it names the same file as
/// the selection a named window makes.
#[test]
fn the_config_file_path_keeps_an_existing_user_directory_and_creates_nothing() {
    for (existing, expected) in [
        (&[][..], "home"),
        (&["home"], "home"),
        (&["xdg"], "xdg"),
        (&["system"], "home"),
        (&["home", "xdg"], "home"),
        (&["system", "xdg"], "xdg"),
        (&["home", "system", "xdg"], "home"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let search = yinz_runtime::ConfigSearch::new(
            Some(root.path().join("home")),
            root.path().join("xdg"),
            root.path().join("system"),
        );
        for directory in existing {
            std::fs::create_dir(root.path().join(directory)).unwrap();
        }
        let main = Some(root.path().join(expected).join("config.kdl"));
        for _ in 0..2 {
            assert_eq!(
                Config::config_file_path(None, None, &search),
                main,
                "{existing:?}"
            );
        }
        let mut found: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        found.sort();
        assert_eq!(found, existing, "{existing:?}");
        assert_eq!(
            Config::select_named_config(None, None, &search)
                .unwrap()
                .1
                .main,
            main,
            "{existing:?}"
        );
    }
    assert_eq!(
        Config::config_file_path(None, None, &yinz_runtime::ConfigSearch::empty()),
        None
    );
}
