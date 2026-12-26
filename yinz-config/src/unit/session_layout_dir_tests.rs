//! A session's configuration text parses again wherever the session loaded it: layouts its
//! actions name by bare name resolve against the session's layout dir, not only at startup.
use super::*;

const BINDS_USER_LAYOUT: &str = r#"
keybinds {
    normal {
        bind "Alt y" { NewTab { layout "dev"; }; }
    }
}
"#;

/// A discovered home config dir holding `layouts/dev.kdl`, and a search that finds it.
fn home_with_user_layout() -> (tempfile::TempDir, PathBuf, ConfigSearch) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home-config");
    std::fs::create_dir_all(home.join("layouts")).unwrap();
    std::fs::write(home.join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let search = ConfigSearch::new(
        Some(home.clone()),
        root.path().join("missing-xdg"),
        root.path().join("missing-system"),
    );
    (root, home, search)
}

#[test]
fn session_layout_dir_is_the_explicit_config_dir_else_the_discovered_one() {
    let (root, home, search) = home_with_user_layout();
    assert_eq!(
        session_layout_dir(None, &search),
        Some(home.join("layouts"))
    );
    let explicit = root.path().join("explicit");
    assert_eq!(
        session_layout_dir(Some(&explicit), &search),
        Some(explicit.join("layouts"))
    );
    assert_eq!(session_layout_dir(None, &ConfigSearch::empty()), None);
}

#[test]
fn effective_configuration_naming_a_user_layout_parses_again() {
    let (_root, home, search) = home_with_user_layout();
    std::fs::write(home.join(DEFAULT_CONFIG_FILE_NAME), BINDS_USER_LAYOUT).unwrap();
    let loaded = Config::load(None, None, false, &search).unwrap();
    let effective = loaded.to_string(false).unwrap();
    assert!(effective.contains(r#"layout "dev""#), "{effective}");

    // What a replacement server, a restored client or a resumed client does with it.
    let layout_dir = session_layout_dir(None, &search);
    let reparsed = Config::from_kdl_in(&effective, None, layout_dir.as_deref()).unwrap();
    assert_eq!(reparsed.keybinds, loaded.keybinds);
    // Without the session's layout dir only builtin layouts are found by name.
    let without_dir = Config::from_kdl(&effective, None).unwrap();
    let [unresolved] = without_dir.unresolved_layouts().try_into().unwrap();
    assert_eq!(unresolved.layout, Path::new("dev"));
    assert_eq!(loaded.unresolved_layouts(), []);
}

#[test]
fn reconfigure_fragment_naming_a_user_layout_parses_over_the_session_config() {
    let (_root, _home, search) = home_with_user_layout();
    let base = Config::load(None, None, false, &search).unwrap();
    let layout_dir = session_layout_dir(None, &search);
    let reconfigured =
        Config::from_kdl_in(BINDS_USER_LAYOUT, Some(base.clone()), layout_dir.as_deref()).unwrap();
    assert_ne!(reconfigured.keybinds, base.keybinds);
    // The stored options still configure no layout dir.
    assert_eq!(reconfigured.options.layout_dir, None);
}

#[test]
fn config_file_naming_a_user_layout_checks_against_the_session_layout_dir() {
    let (root, _home, search) = home_with_user_layout();
    let explicit = root.path().join("explicit");
    std::fs::create_dir_all(explicit.join("layouts")).unwrap();
    std::fs::write(explicit.join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let file = explicit.join(DEFAULT_CONFIG_FILE_NAME);
    std::fs::write(&file, BINDS_USER_LAYOUT).unwrap();
    let layout_dir = session_layout_dir(Some(&explicit), &search);
    Config::from_path_in(&file, None, layout_dir.as_deref()).unwrap();
}
