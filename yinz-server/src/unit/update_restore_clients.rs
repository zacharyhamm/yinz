use super::*;
use yinz_config::theme::Theme;
use yinz_types::{data::PaletteColor, input::cli_assets::CliAssets};

fn theme(base: u8) -> Theme {
    let mut theme = Theme {
        palette: Default::default(),
        terminal: None,
        sourced_from_external_file: false,
    };
    theme.palette.text_unselected.base = PaletteColor::EightBit(base);
    theme
}

fn base(config: &Config, name: &str) -> Option<PaletteColor> {
    config
        .themes
        .get_theme(name)
        .map(|theme| theme.palette.text_unselected.base)
}

/// A replacement server whose startup assets target `operation` and read themes from `config_dir`.
fn replacement(
    operation: &str,
    config_dir: &std::path::Path,
) -> (
    Arc<RwLock<SessionState>>,
    Arc<RwLock<Option<SessionMetaData>>>,
) {
    let mut state = SessionState::new();
    state.update_startup_assets = Some(CliAssets {
        config_dir: Some(config_dir.into()),
        update_target: Some(operation.into()),
        ..Default::default()
    });
    (
        Arc::new(RwLock::new(state)),
        Arc::new(RwLock::new(Some(
            crate::session_shutdown_tests::empty_session(),
        ))),
    )
}

fn restore(operation: &str, clients: Vec<session_update::Client>) -> session_update::Request {
    session_update::Request {
        token: "token".into(),
        operation: operation.into(),
        command: session_update::Command::RestoreClients { clients },
    }
}

/// Writes a theme directory under `config_dir` holding `name` with `base`.
fn write_theme_dir(config_dir: &std::path::Path, name: &str, base: u8) {
    let themes_dir = config_dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let mut file_themes = Config::default();
    file_themes.themes.insert(name.into(), theme(base));
    std::fs::write(
        themes_dir.join("mine.kdl"),
        file_themes.to_string(false).unwrap(),
    )
    .unwrap();
}

/// Restores one client with `configuration` and carried `themes` on a replacement reading
/// themes from `config_dir`, returning the recorded configuration.
fn restore_one(
    config_dir: &std::path::Path,
    configuration: &Config,
    themes: Option<String>,
) -> Config {
    let configuration = configuration.to_string(false).unwrap();
    assert_eq!(
        Config::from_kdl(&configuration, None)
            .unwrap()
            .themes
            .inner()
            .values()
            .filter(|theme| theme.sourced_from_external_file)
            .count(),
        0,
        "the configuration KDL must not already carry file themes"
    );
    let operation = uuid::Uuid::new_v4().to_string();
    let (state, data) = replacement(&operation, config_dir);
    let client = ClientId::from(7);
    let reply = handle(
        restore(
            &operation,
            vec![session_update::Client {
                native_update: false,
                native_remote: false,
                id: client,
                supports_update: true,
                supports_source_update: false,
                resumed: None,
                configuration,
                themes,
                mode: InputMode::Locked,
            }],
        ),
        1.into(),
        &state,
        &data,
    );
    assert_eq!(reply.result, Ok(serde_json::Value::Null));

    let state = state.read().unwrap();
    let (restored, mode) = state
        .pending_update_clients
        .get(&(operation, client))
        .expect("client restoration is recorded");
    assert_eq!(*mode, InputMode::Locked);
    restored.clone()
}

/// The source server sends each client's configuration as KDL, which omits file-sourced themes,
/// and sends those themes alongside. Restoration uses what the source held, not whatever the
/// theme directory holds by now.
#[test]
fn restored_clients_keep_the_file_themes_their_source_held() {
    let dir = tempfile::tempdir().unwrap();
    write_theme_dir(dir.path(), "from-dir", 9);

    let mut source = Config::default();
    source.themes.insert("inline".into(), theme(2));
    for (name, base) in [("from-dir", 1), ("deleted-since", 3)] {
        let mut file_theme = theme(base);
        file_theme.sourced_from_external_file = true;
        source.themes.insert(name.into(), file_theme);
    }
    let carried = yinz_config::cli_assets::file_themes_to_string(&source);

    let restored = restore_one(dir.path(), &source, Some(carried));
    // The replacement adds its own built-in themes beneath these.
    for (name, theme) in source.themes.inner() {
        assert_eq!(restored.themes.get_theme(name), Some(theme), "{name}");
    }
    assert_eq!(base(&restored, "from-dir"), Some(PaletteColor::EightBit(1)));
    assert_eq!(
        base(&restored, "deleted-since"),
        Some(PaletteColor::EightBit(3))
    );
}

/// Sources that predate carried themes send none; the replacement rereads the theme directory.
#[test]
fn restored_clients_from_older_sources_reread_the_theme_directory() {
    let dir = tempfile::tempdir().unwrap();
    write_theme_dir(dir.path(), "from-dir", 1);
    let mut source = Config::default();
    source.themes.insert("inline".into(), theme(2));

    let restored = restore_one(dir.path(), &source, None);
    assert_eq!(base(&restored, "from-dir"), Some(PaletteColor::EightBit(1)));
    assert_eq!(base(&restored, "inline"), Some(PaletteColor::EightBit(2)));
}

/// A shared alias can leave a running session with entries that disagree about one plugin.
#[test]
fn restored_clients_keep_plugin_text_sizes_that_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let source = Config::from_kdl(
        r#"plugins { panel location="yinz:strider"; }
        plugin_text_sizes { panel "compact"; "yinz:strider" "normal"; }"#,
        None,
    )
    .unwrap();
    let restored = restore_one(dir.path(), &source, None);
    assert_eq!(source.plugin_text_sizes.len(), 2);
    assert_eq!(restored.plugin_text_sizes, source.plugin_text_sizes);

    let assets = CliAssets {
        config_dir: Some(dir.path().into()),
        update_configuration: Some(restored.to_string(false).unwrap()),
        ..Default::default()
    };
    let session = restore_configuration(&assets, &yinz_runtime::ConfigSearch::empty()).unwrap();
    assert_eq!(session.plugin_text_sizes, source.plugin_text_sizes);
}

#[test]
fn restoration_for_another_update_is_refused_before_recording_clients() {
    let dir = tempfile::tempdir().unwrap();
    let (state, data) = replacement(&uuid::Uuid::new_v4().to_string(), dir.path());
    let other = uuid::Uuid::new_v4().to_string();
    let reply = handle(
        restore(
            &other,
            vec![session_update::Client {
                native_update: false,
                native_remote: false,
                id: 7.into(),
                supports_update: true,
                supports_source_update: false,
                resumed: None,
                configuration: Config::default().to_string(false).unwrap(),
                themes: Some(String::new()),
                mode: InputMode::Normal,
            }],
        ),
        1.into(),
        &state,
        &data,
    );
    assert!(
        reply
            .result
            .as_ref()
            .is_err_and(|error| error.contains("different update target")),
        "{:?}",
        reply.result
    );
    assert!(state.read().unwrap().pending_update_clients.is_empty());
}

/// The source parsed each client's configuration against the session's layout dir; a layout its
/// actions name by bare name must resolve there again on the replacement.
#[test]
fn restored_clients_resolve_named_user_layouts_in_the_session_layout_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("layouts")).unwrap();
    std::fs::write(dir.path().join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let source = Config::from_kdl_in(
        r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#,
        None,
        Some(&dir.path().join("layouts")),
    )
    .unwrap();
    let configuration = source.to_string(false).unwrap();
    let without_dir = Config::from_kdl(&configuration, None).unwrap();
    assert_eq!(without_dir.unresolved_layouts().len(), 1);
    let operation = uuid::Uuid::new_v4().to_string();
    let (state, data) = replacement(&operation, dir.path());
    let client = ClientId::from(7);
    let reply = handle(
        restore(
            &operation,
            vec![session_update::Client {
                native_update: false,
                native_remote: false,
                id: client,
                supports_update: true,
                supports_source_update: false,
                resumed: None,
                configuration,
                themes: None,
                mode: InputMode::Normal,
            }],
        ),
        1.into(),
        &state,
        &data,
    );
    assert_eq!(reply.result, Ok(serde_json::Value::Null));
    let state = state.read().unwrap();
    let (restored, _) = state
        .pending_update_clients
        .get(&(operation, client))
        .expect("client restoration is recorded");
    assert_eq!(restored.keybinds, source.keybinds);
}

/// The replacement server and its restored clients keep a binding without a layout as it was,
/// although the file is back, and one whose file has gone does not stop the update.
#[test]
fn a_replacement_keeps_the_layouts_of_bindings_as_the_source_had_them() {
    let dir = tempfile::tempdir().unwrap();
    let layouts = dir.path().join("layouts");
    std::fs::create_dir(&layouts).unwrap();
    std::fs::write(layouts.join("compact.kdl"), "layout {\n").unwrap();
    std::fs::write(layouts.join("dev.kdl"), "layout { pane; }").unwrap();
    let source = Config::from_kdl_in(
        r#"keybinds { normal {
            bind "Alt a" { OverrideLayout { layout "compact"; name "n"; cwd "/tmp"; }; }
            bind "Alt b" { NewTab { layout "dev"; }; }
            bind "Alt c" { OverrideLayout { layout "dev"; name "n"; cwd "/tmp"; }; }
        }; }"#,
        None,
        Some(&layouts),
    )
    .unwrap();
    assert_eq!(source.unresolved_layouts().len(), 1);
    let assets = CliAssets {
        config_dir: Some(dir.path().into()),
        update_configuration: Some(source.to_transfer_string(Some(&layouts)).unwrap()),
        ..Default::default()
    };
    let search = yinz_runtime::ConfigSearch::empty();
    std::fs::write(layouts.join("compact.kdl"), "layout { pane; }").unwrap();
    let restored = restore_configuration(&assets, &search).unwrap();
    assert_eq!(restored.keybinds, source.keybinds);
    std::fs::remove_file(layouts.join("dev.kdl")).unwrap();
    let restored = restore_configuration(&assets, &search).unwrap();
    assert_eq!(restored.unresolved_layouts().len(), 3);
}

#[test]
fn native_resume_assets_cannot_fall_through_to_ordinary_attach() {
    use yinz_types::update_client::{NativeClaim, NATIVE_RESUME_REVISION};
    let mut assets = CliAssets {
        update_resume: Some(("operation".into(), ClientId::new(3))),
        ..Default::default()
    };
    assert!(!unadmitted_native_resume(&assets));
    assets.native_update = Some(NATIVE_RESUME_REVISION);
    assert!(unadmitted_native_resume(&assets));
    assets.update_resume = None;
    assert!(!unadmitted_native_resume(&assets));
    assets.native_resume = Some(NativeClaim {
        attempt: uuid::Uuid::new_v4(),
        generation: 1,
        destination: identity(),
    });
    assert!(unadmitted_native_resume(&assets));
}

/// A promoted native original is restored once per grant. Its state stays aside, and only a
/// newer grant (`--resume-client` recovering an unretired successor, #428) re-arms it. An
/// ordinary original may attach repeatedly until its client confirms that it resumed.
#[test]
fn promoted_native_restore_is_rearmed_only_by_a_newer_grant() {
    let mut state = crate::SessionState::new();
    let native = ("operation".to_owned(), ClientId::from(3));
    let ordinary = ("operation".to_owned(), ClientId::from(4));
    for identity in [&native, &ordinary] {
        state
            .pending_update_clients
            .insert(identity.clone(), (Config::default(), InputMode::Locked));
    }
    assert!(state.take_update_restore(&ordinary, false).is_some());
    assert!(state.take_update_restore(&ordinary, false).is_some());

    assert!(state.take_update_restore(&native, true).is_some());
    assert!(
        state.take_update_restore(&native, true).is_none(),
        "the same grant never restores twice"
    );
    state.rearm_native_restore(&native);
    let (_, mode) = state
        .take_update_restore(&native, true)
        .expect("a newer grant restores the original again");
    assert_eq!(mode, InputMode::Locked);
    assert!(state.take_update_restore(&native, true).is_none());
    state.rearm_native_restore(&ordinary);
    assert!(state.take_update_restore(&ordinary, false).is_some());
}

/// A remote client sends the identity it resumed with every reconnect. Restoring it again after it
/// confirmed would undo what its user did since the update.
#[test]
fn ordinary_original_is_restored_only_until_its_client_confirms() {
    let mut state = crate::SessionState::new();
    let original = ("operation".to_owned(), ClientId::from(4));
    let other = ("operation".to_owned(), ClientId::from(5));
    for identity in [&original, &other] {
        state
            .pending_update_clients
            .insert(identity.clone(), (Config::default(), InputMode::Locked));
    }
    let attach = |state: &mut crate::SessionState, participant| {
        let client = state.new_client().unwrap();
        state.update_client_assets.insert(
            client,
            CliAssets {
                supports_in_place_update: participant,
                update_resume: Some(original.clone()),
                ..Default::default()
            },
        );
        let restored = state.take_update_restore(&original, false).is_some();
        state.recognize_resumed(client);
        (client, restored)
    };

    // The link was lost before the client could confirm.
    let (lost, restored) = attach(&mut state, true);
    assert!(restored);
    assert!(!state.resumed_updates.contains_key(&lost));
    state.remove_client(lost);

    let (resumed, restored) = attach(&mut state, true);
    assert!(restored);
    state.observe_resumed(resumed, original.clone());
    state.remove_client(resumed);

    let (reconnected, restored) = attach(&mut state, true);
    assert!(!restored, "the client already has its state back");
    assert_eq!(
        state.resumed_updates.get(&reconnected),
        Some(&original),
        "the update must still find the client that confirmed"
    );
    // A recovery of the update sends the captured clients again.
    state
        .pending_update_clients
        .insert(original.clone(), (Config::default(), InputMode::Locked));
    assert!(state.take_update_restore(&original, false).is_none());

    let (unable, _) = attach(&mut state, false);
    assert!(!state.resumed_updates.contains_key(&unable));
    assert!(state.take_update_restore(&other, false).is_some());
}
