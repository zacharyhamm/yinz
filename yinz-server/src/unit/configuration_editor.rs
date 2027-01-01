use super::*;
use serde_json::json;

fn mouse(value: bool) -> Patch {
    Patch {
        reset: false,
        path: vec!["mouse_mode".into()],
        node: Some(yinz_types::configuration::Node {
            name: "mouse_mode".into(),
            arguments: vec![json!(value)],
            properties: Default::default(),
            children: vec![],
        }),
    }
}

#[test]
fn session_layer_survives_reload_and_later_clients() {
    let mut state = SessionConfiguration::default();
    let base = Config::from_kdl("mouse_mode true\npane_frames true", None).unwrap();
    state.set_saved_configuration(base.clone());
    state.set_client_runtime_configuration(ClientId::new(1), base.clone());
    state.editor_overrides.push(mouse(false));
    state.recompute_effective_keybinds();
    assert_eq!(
        state
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(false)
    );
    state.change_saved_config(base.clone());
    state.set_client_runtime_configuration(ClientId::new(2), base);
    assert_eq!(
        state
            .get_client_configuration(&ClientId::new(2))
            .options
            .mouse_mode,
        Some(false)
    );
    state.editor_overrides.clear();
    state.recompute_effective_keybinds();
    assert_eq!(
        state
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(true)
    );
}

#[test]
fn revisions_cover_other_clients_and_external_writes() {
    let dir = tempfile::tempdir().unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let mut state = SessionConfiguration::default();
    let revision = state.editor_revision(&disk);
    state.set_client_runtime_configuration(ClientId::new(1), Config::default());
    assert_ne!(revision, state.editor_revision(&disk));
    let revision = state.editor_revision(&disk);
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode false").unwrap();
    assert_ne!(
        revision,
        state.editor_revision(
            &Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap()
        )
    );
}

#[test]
fn revision_retains_shared_background_changes_after_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    let (a, b) = (ClientId::new(1), ClientId::new(2));
    session
        .session_configuration
        .set_client_runtime_configuration(a, Config::default());
    let before = session.inspect_configuration(None).unwrap();
    let state = &mut session.session_configuration;
    state.set_client_runtime_configuration(b, Config::default());
    state
        .reconfigure_runtime_config(
            &b,
            r#"load_plugins { "yinz:status-bar"; }"#.into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    state.remove_client(b);
    let after = session.inspect_configuration(None).unwrap();
    assert_ne!(
        before.clients[&a.to_string()],
        after.clients[&a.to_string()]
    );
    assert_ne!(before.revision, after.revision);
    assert_eq!(session.configuration_revision().unwrap(), after.revision);
    let stale = Edit {
        revision: before.revision,
        destination: Destination::Session,
        patches: vec![mouse(false)],
        reset: vec![],
        preview: false,
    };
    assert!(session
        .configuration_editor(Some(stale))
        .unwrap_err()
        .contains("Reload"));
}

fn write_theme(dir: &Path, name: &str, color: u8) {
    let mut definition = Config::default();
    let mut theme = yinz_config::theme::Theme {
        palette: Default::default(),
        terminal: None,
        sourced_from_external_file: false,
    };
    theme.palette.text_unselected.base = yinz_types::data::PaletteColor::EightBit(color);
    definition.themes.insert(name.into(), theme);
    std::fs::write(dir.join("theme.kdl"), definition.to_string(false).unwrap()).unwrap();
}

// The leaf edit needs the primary directory's theme, even after an intervening
// drop-in switches directories. Skipping that edit also loses the rest of 20.kdl.
fn theme_dependent_overlay(root: &Path, extra: &str) {
    for folder in ["first", "empty", "config.d", "layouts"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    write_theme(&root.join("first"), "deltaProbe", 3);
    for (file, folder) in [("config.kdl", "first"), ("config.d/10.kdl", "empty")] {
        std::fs::write(
            root.join(file),
            format!("theme_dir {:?}\n", root.join(folder)),
        )
        .unwrap();
    }
    std::fs::write(root.join("layouts/default.kdl"), "layout { pane; }").unwrap();
    std::fs::write(
        root.join("config.d/20.kdl"),
        format!(r#"configuration_edits {{ set "themes" "deltaProbe" "text_unselected" "base" {{ base 7; }}; }}
{extra}
"#),
    )
    .unwrap();
}

fn assert_stale_revision(session: &mut SessionMetaData, revision: String) {
    let edit = Edit {
        revision,
        destination: Destination::Session,
        patches: vec![mouse(false)],
        reset: vec![],
        preview: true,
    };
    assert!(session
        .configuration_editor(Some(edit))
        .unwrap_err()
        .contains("Reload"));
}

#[cfg(unix)]
#[test]
fn inspecting_either_theme_directory_refuses_a_fifo_without_waiting_for_a_writer() {
    use std::os::unix::ffi::OsStrExt;
    for folder in ["primary", "layout"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["primary", "layout", "layouts"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        std::fs::write(
            root.join("config.kdl"),
            format!("theme_dir {:?}", root.join("primary")),
        )
        .unwrap();
        std::fs::write(
            root.join("layouts/default.kdl"),
            format!("layout {{ pane; }}\ntheme_dir {:?}", root.join("layout")),
        )
        .unwrap();
        let path = root.join(folder).join("unused.kdl");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (session, _) = session(root);
        let error = session.inspect_configuration(None).unwrap_err();
        assert!(
            error.contains(path.to_str().unwrap()) && error.contains("not a regular file"),
            "{error}"
        );
    }
}

#[test]
fn revision_tracks_layout_selected_by_theme_dependent_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (mut session, _screen_rx) = session(root);
    theme_dependent_overlay(root, r#"default_layout "delta-alt""#);
    let third = root.join("third");
    std::fs::create_dir(&third).unwrap();
    std::fs::write(
        root.join("layouts/delta-alt.kdl"),
        format!("layout {{ pane; }}\ntheme_dir {third:?}\n"),
    )
    .unwrap();
    let mut previous = None;
    for color in [4, 9] {
        write_theme(&third, "third", color);
        let revision = session.configuration_revision().unwrap();
        let snapshot = session.inspect_configuration(Some("third")).unwrap();
        let path = ["themes", "third", "text_unselected", "base"].map(str::to_owned);
        assert_eq!(
            find_node(&snapshot.saved, &path).unwrap().arguments,
            [json!(color)]
        );
        assert_eq!(snapshot.revision, revision);
        assert_eq!(
            session.inspect_configuration(None).unwrap().revision,
            revision
        );
        if let Some(old) = previous.replace(revision.clone()) {
            assert_ne!(old, revision);
            assert_stale_revision(&mut session, old);
        }
    }
}

#[test]
fn revision_tracks_themes_before_overlays_and_after_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, _screen_rx) = session(root);
    for folder in ["first", "second", "third", "config.d", "layouts"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    for (file, folder, prefix) in [
        ("config.kdl", "first", ""),
        ("config.d/extra.kdl", "second", ""),
        ("layouts/default.kdl", "third", "layout { pane; }\n"),
    ] {
        std::fs::write(
            root.join(file),
            format!("{prefix}theme_dir {:?}\n", root.join(folder)),
        )
        .unwrap();
    }
    for name in ["first", "third"] {
        let mut previous = session.inspect_configuration(None).unwrap();
        for color in [7, 9] {
            write_theme(&root.join(name), name, color);
            let current = session.inspect_configuration(Some(name)).unwrap();
            assert_ne!(current.revision, previous.revision);
            assert_eq!(session.configuration_revision().unwrap(), current.revision);
            assert_eq!(
                session.inspect_configuration(None).unwrap().revision,
                current.revision
            );
            let path = ["themes", name, "text_unselected", "base"].map(str::to_owned);
            assert_eq!(
                find_node(&current.saved, &path).unwrap().arguments,
                [json!(color)]
            );
            previous = current;
        }
    }
}

#[test]
fn revision_tracks_a_binding_that_inherits_a_non_default_tab_name() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    let layouts = dir.path().join("layouts");
    std::fs::create_dir(&layouts).unwrap();
    std::fs::write(layouts.join("default.kdl"), "layout { pane; }").unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        r#"keybinds clear-defaults=true {
        normal { bind "Ctrl a" { NewTab { layout "custom"; }; }; }
    }"#,
    )
    .unwrap();
    check_tab_rename(&mut session, &layouts.join("custom.kdl"));
}

#[test]
fn revision_tracks_action_layout_in_theme_dependent_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    theme_dependent_overlay(
        dir.path(),
        r#"keybinds clear-defaults=true {
        normal { bind "Ctrl a" { NewTab { layout "delta-custom"; }; }; }
    }"#,
    );
    check_tab_rename(&mut session, &dir.path().join("layouts/delta-custom.kdl"));
}

fn check_tab_rename(session: &mut SessionMetaData, layout: &Path) {
    let mut previous = None;
    for name in ["before", "after"] {
        std::fs::write(
            layout,
            format!("layout {{ tab name={name:?} {{ pane; }}; }}"),
        )
        .unwrap();
        let snapshot = session.inspect_configuration(None).unwrap();
        let path = ["keybinds", "normal", r#"bind:["Ctrl a"]"#].map(str::to_owned);
        let binding = find_node(&snapshot.saved, &path).unwrap();
        let action = &binding.children[0];
        assert_eq!(action.name, "NewTab");
        assert!(action
            .children
            .iter()
            .any(|node| node.name == "name" && node.arguments == [json!(name)]));
        if let Some(old) = previous.replace(snapshot.revision.clone()) {
            assert_ne!(old, snapshot.revision);
            assert_stale_revision(session, old);
        }
        assert_eq!(snapshot.revision, session.configuration_revision().unwrap());
    }
}

#[test]
fn revision_tracks_switch_session_layout_in_bindings_and_menus() {
    for (source, path) in [
        (
            r#"keybinds clear-defaults=true {
                normal { bind "Ctrl a" { SwitchSession name="other" layout="strider"; }; }
            }"#,
            vec!["keybinds", "normal", r#"bind:["Ctrl a"]"#],
        ),
        (
            r#"context_menu { "Other" { SwitchSession name="other" layout="strider"; }; }"#,
            vec!["context_menu", "Other"],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _screen) = session(dir.path());
        let layouts = dir.path().join("layouts");
        std::fs::create_dir(&layouts).unwrap();
        std::fs::write(layouts.join("default.kdl"), "layout { pane; }").unwrap();
        std::fs::write(dir.path().join("config.kdl"), source).unwrap();
        let file = layouts.join("strider.kdl");
        let path: Vec<_> = path.into_iter().map(str::to_owned).collect();
        let mut previous = None;
        for present in [false, true, false] {
            if present {
                std::fs::write(&file, "layout { pane; }").unwrap();
            } else if previous.is_some() {
                std::fs::remove_file(&file).unwrap();
            }
            let snapshot = session.inspect_configuration(None).unwrap();
            let action = &find_node(&snapshot.saved, &path).unwrap().children[0];
            assert_eq!(action.name, "SwitchSession");
            assert_eq!(
                action.properties["layout"],
                if present {
                    json!(file)
                } else {
                    json!("strider")
                }
            );
            assert_eq!(snapshot.revision, session.configuration_revision().unwrap());
            if let Some(old) = previous.replace(snapshot.revision) {
                assert_stale_revision(&mut session, old);
            }
        }
    }
}

#[test]
fn revision_tracks_relative_plugin_locations_on_disk_and_in_live_clients() {
    for live in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _screen) = session(dir.path());
        // Relative plugin paths resolve from the server's working directory.
        let plugin = tempfile::tempdir_in(".").unwrap();
        let file = plugin.path().join("plugin.kdl");
        let relative = Path::new(plugin.path().file_name().unwrap()).join("plugin.kdl");
        let location = format!("file:{}", relative.display());
        let source = format!(r#"plugins {{ demo location={location:?}; }}"#);
        if live {
            let config = Config::from_kdl(&source, None).unwrap();
            session
                .session_configuration
                .set_client_runtime_configuration(ClientId::new(1), config);
        } else {
            std::fs::write(dir.path().join("config.kdl"), source).unwrap();
        }
        let mut previous = None;
        for present in [false, true, false] {
            if present {
                std::fs::write(&file, "").unwrap();
            } else if previous.is_some() {
                std::fs::remove_file(&file).unwrap();
            }
            let snapshot = session.inspect_configuration(None).unwrap();
            let layer = if live {
                &snapshot.clients["1"]
            } else {
                &snapshot.saved
            };
            let alias = find_node(layer, &["plugins".into(), "demo".into()]).unwrap();
            let shown = alias.properties["location"].as_str().unwrap();
            if present {
                assert!(
                    shown.starts_with("file:///") && shown.ends_with(relative.to_str().unwrap()),
                    "{shown}"
                );
            } else {
                assert_eq!(shown, location);
            }
            assert_eq!(snapshot.revision, session.configuration_revision().unwrap());
            if let Some(old) = previous.replace(snapshot.revision) {
                assert_stale_revision(&mut session, old);
            }
        }
    }
}

#[test]
fn missing_layout_theme_directory_refuses_session_edit_before_applying() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen) = session(dir.path());
    let client = ClientId::new(1);
    let base = Config::from_kdl("mouse_mode true", None).unwrap();
    session
        .session_configuration
        .set_client_runtime_configuration(client, base);
    let layouts = dir.path().join("layouts");
    let themes = dir.path().join("external");
    std::fs::create_dir(&layouts).unwrap();
    std::fs::create_dir(&themes).unwrap();
    std::fs::write(
        layouts.join("default.kdl"),
        format!("layout {{ pane; }}\ntheme_dir {themes:?}\n"),
    )
    .unwrap();
    let before = session.inspect_configuration(None).unwrap();
    let edit = Edit {
        revision: before.revision.clone(),
        destination: Destination::Session,
        patches: vec![mouse(false)],
        reset: vec![],
        preview: false,
    };
    std::fs::remove_dir(&themes).unwrap();
    let error = session.configuration_revision().unwrap_err();
    assert!(
        error.contains("Cannot read theme directory") && error.contains("external"),
        "{error}"
    );
    assert_eq!(
        session
            .configuration_editor(Some(edit.clone()))
            .unwrap_err(),
        error
    );
    assert!(session.session_configuration.editor_overrides.is_empty());
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&client)
            .options
            .mouse_mode,
        Some(true)
    );
    std::fs::create_dir(&themes).unwrap();
    assert_eq!(session.configuration_revision().unwrap(), before.revision);
    session.configuration_editor(Some(edit)).unwrap();
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&client)
            .options
            .mouse_mode,
        Some(false)
    );
}

#[test]
fn revision_checks_match_inspections_and_notice_color_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    let client = ClientId::new(1);
    let mut config = Config::default();
    let mut theme = yinz_config::theme::Theme {
        palette: Default::default(),
        terminal: None,
        sourced_from_external_file: false,
    };
    for color in [7, 9] {
        theme.palette.text_unselected.base = yinz_types::data::PaletteColor::EightBit(color);
        config.themes.insert("night".into(), theme.clone());
        let before = session.configuration_revision().unwrap();
        session
            .session_configuration
            .set_client_runtime_configuration(client, config.clone());
        let after = session.configuration_revision().unwrap();
        assert_ne!(after, before);
        assert_eq!(after, session.inspect_configuration(None).unwrap().revision);
        assert_eq!(
            after,
            session
                .inspect_configuration(Some("night"))
                .unwrap()
                .revision
        );
    }
}

/// The default layout can set options too, and the configuration watcher does not follow it.
#[test]
fn revisions_cover_settings_in_the_default_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (session, _screen_rx) = session(dir.path());
    let layouts = dir.path().join("layouts");
    std::fs::create_dir(&layouts).unwrap();
    let mut revisions = std::collections::BTreeSet::new();
    for value in [false, true] {
        std::fs::write(
            layouts.join("default.kdl"),
            format!("layout {{ pane; }}\nmouse_mode {value}\n"),
        )
        .unwrap();
        let snapshot = session.inspect_configuration(None).unwrap();
        let mouse = find_node(&snapshot.saved, &["mouse_mode".into()]).unwrap();
        assert_eq!(mouse.arguments, [json!(value)]);
        assert_eq!(session.configuration_revision().unwrap(), snapshot.revision);
        assert!(revisions.insert(snapshot.revision));
    }
}

#[test]
fn configuration_reply_snapshots_match_public_contract() {
    let dir = tempfile::tempdir().unwrap();
    let source = "mouse_mode true\npane_frames true\n";
    let path = dir.path().join("config.kdl");
    std::fs::write(&path, source).unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    let mut base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let state = &mut session.session_configuration;
    state.set_saved_configuration(base.clone());
    state.set_client_runtime_configuration(ClientId::new(7), base.clone());
    base.options.pane_frames = Some(false);
    state.set_client_runtime_configuration(ClientId::new(42), base);

    fn named<'a>(nodes: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
        nodes
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["name"] == name)
            .unwrap()
    }

    fn keys(value: &serde_json::Value) -> Vec<&str> {
        value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    }

    let assert_snapshot = |snapshot: &ConfigurationSnapshot, mouse_mode: bool| {
        let wire = serde_json::to_value(snapshot).unwrap();
        // Map order is visible in the worker frame, but JSON object equality ignores it.
        assert_eq!(
            keys(&wire),
            [
                "revision",
                "catalog",
                "saved",
                "clients",
                "overrides",
                "notice",
                "actions",
                "action_properties",
                "action_children",
                "sections",
                "section_timing",
                "templates",
            ]
        );
        assert_eq!(keys(&wire["clients"]), ["42", "7"]);
        assert_eq!(
            serde_json::to_string(&wire["catalog"]).unwrap(),
            serde_json::to_string(&editor::catalog()).unwrap()
        );
        assert_eq!(
            serde_json::to_string(&wire["action_properties"]).unwrap(),
            json!({
                "EditScrollback": {"ansi": false},
                "LaunchOrFocusPlugin": {"cwd": ""},
                "MessagePlugin": {"cwd": "", "in_place": false},
                "MessagePluginId": {"in_place": false},
                "SwitchSession": {
                    "cwd": "", "is_plugin": false, "layout": "", "name": "",
                    "pane_id": 0, "tab_position": 0
                }
            })
            .to_string()
        );
        assert_eq!(
            keys(named(&wire["saved"], "mouse_mode")),
            ["name", "arguments", "properties", "children"]
        );
        assert!(!wire["revision"].as_str().unwrap().is_empty());
        assert_eq!(
            named(&wire["saved"], "mouse_mode")["arguments"],
            json!([true])
        );
        assert_eq!(wire["clients"].as_object().unwrap().len(), 2);
        for (client, pane_frames) in [("7", true), ("42", false)] {
            let nodes = &wire["clients"][client];
            assert_eq!(named(nodes, "mouse_mode")["arguments"], json!([mouse_mode]));
            assert_eq!(
                named(nodes, "pane_frames")["arguments"],
                json!([pane_frames])
            );
        }
        let opacity = named(&wire["catalog"], "background_opacity");
        assert_eq!(opacity["kind"], "number");
        assert_eq!(opacity["minimum"], 0);
        assert_eq!(opacity["maximum"], 100);
        let mouse_setting = named(&wire["catalog"], "mouse_mode");
        assert_eq!(mouse_setting.get("minimum"), Some(&serde_json::Value::Null));
        assert_eq!(mouse_setting.get("maximum"), Some(&serde_json::Value::Null));
        assert_eq!(
            named(&wire["actions"], "Quit"),
            &json!({"name": "Quit", "arguments": [], "properties": {}, "children": []})
        );
        assert_eq!(
            named(&wire["action_children"]["NewTab"], "name"),
            &json!({"name": "name", "arguments": [""], "properties": {}, "children": []})
        );
        assert_eq!(
            wire["templates"]["plugins"][0]["properties"],
            json!({"location": "file:/path/to/plugin.kdl"})
        );
        assert!(wire["sections"].as_array().unwrap().contains(&json!("env")));
        assert_eq!(
            wire["section_timing"],
            json!({
                "env": "On next session start",
                "overlay_tab_plugins": "Applies when you open the overlay again",
                "plugin_runners": "Applies to plugins started after saving",
                "plugins": "Applies to new plugin instances"
            })
        );
        let size = named(&wire["catalog"], "terminal.font_size");
        assert_eq!(size["path"], json!(["terminal", "font_size"]));
        assert_eq!(size["range"], json!([3.0, 384.0]));
        assert_eq!(size["timing"], "Open windows update after saving");
        assert_eq!(
            wire["templates"]["keybinds/*"],
            json!([{"name": "bind", "arguments": ["Ctrl x"], "properties": {}, "children": [
                {"name": "NoOp", "arguments": [], "properties": {}, "children": []}
            ]}])
        );
        assert_eq!(
            wire["templates"]["plugin_runners/*/env"],
            json!([{"name": "NAME", "arguments": [""], "properties": {}, "children": []}])
        );
        let typed: ConfigurationSnapshot = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(&typed, snapshot);
        assert_eq!(serde_json::to_value(typed).unwrap(), wire);
        wire
    };

    let inspected = session.inspect_configuration(None).unwrap();
    let wire = assert_snapshot(&inspected, true);
    assert_eq!(wire["overrides"], json!([]));
    assert_eq!(wire["notice"], "");
    let edit = Edit {
        revision: inspected.revision.clone(),
        destination: Destination::Session,
        patches: vec![mouse(false)],
        reset: vec![],
        preview: false,
    };
    let edited = session.configuration_editor(Some(edit.clone())).unwrap();
    let wire = assert_snapshot(&edited, false);
    assert_ne!(edited.revision, inspected.revision);
    assert_eq!(keys(&wire["overrides"][0]), ["reset", "path", "node"]);
    assert_eq!(
        wire["notice"],
        "Applied to this session, including future clients"
    );
    assert_eq!(
        wire["overrides"],
        json!([{
            "reset": false, "path": ["mouse_mode"],
            "node": {"name": "mouse_mode", "arguments": [false], "properties": {}, "children": []}
        }])
    );

    let stale = Edit {
        patches: vec![mouse(true)],
        ..edit
    };
    assert_eq!(
        session.configuration_editor(Some(stale)).unwrap_err(),
        "Configuration changed. Reload before applying your draft."
    );
    let mut last_accepted = edited;
    last_accepted.notice.clear();
    assert_eq!(session.inspect_configuration(None).unwrap(), last_accepted);
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}

#[test]
fn configuration_transactions_preserve_temporary_edits_and_reject_failed_or_stale_writes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "mouse_mode true\npane_frames true\n",
    )
    .unwrap();
    let (mut session, screen_rx) = session(dir.path());
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    for id in [1, 2] {
        session
            .session_configuration
            .set_client_runtime_configuration(ClientId::new(id), base.clone());
    }
    submit(
        &mut session,
        Destination::Session,
        vec![mouse(false)],
        vec![],
    )
    .unwrap();
    assert_eq!(
        screen_rx
            .try_iter()
            .filter(|(i, _)| matches!(i, ScreenInstruction::Reconfigure { .. }))
            .count(),
        2
    );
    let mut frames = mouse(false);
    frames.path[0] = "pane_frames".into();
    frames.node.as_mut().unwrap().name = "pane_frames".into();
    submit(&mut session, Destination::Permanent, vec![frames], vec![]).unwrap();
    let saved = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(saved.options.mouse_mode, Some(true));
    assert_eq!(saved.options.pane_frames, Some(false));
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(false)
    );
    session
        .session_configuration
        .change_saved_config(saved.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(3), saved);
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(3))
            .options
            .mouse_mode,
        Some(false)
    );
    let stale = session.configuration_editor(None).unwrap().revision;
    std::fs::write(
        dir.path().join("config.kdl"),
        "mouse_mode true\npane_frames true\n// changed\n",
    )
    .unwrap();
    assert!(session
        .configuration_editor(Some(Edit {
            revision: stale,
            destination: Destination::Permanent,
            patches: vec![mouse(true)],
            reset: vec![],
            preview: false,
        }))
        .unwrap_err()
        .contains("Reload"));
    let overlay = dir.path().join("config.d");
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(overlay.join(".yinz-managed.kdl.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert!(submit(
        &mut session,
        Destination::Permanent,
        vec![mouse(true)],
        vec![]
    )
    .unwrap_err()
    .contains("busy"));
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(false)
    );
    drop(lock);
    submit(
        &mut session,
        Destination::Session,
        vec![],
        vec![vec!["mouse_mode".into()]],
    )
    .unwrap();
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(true)
    );
    let mut host = mouse(true);
    host.path[0] = "host_id".into();
    host.node.as_mut().unwrap().name = "host_id".into();
    host.node.as_mut().unwrap().arguments = vec![json!("host")];
    assert!(
        submit(&mut session, Destination::Session, vec![host], vec![])
            .unwrap_err()
            .contains("next session")
    );
}

#[test]
fn session_splash_edits_are_rejected_without_changing_state_or_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let contents = "mouse_mode true\ndisable_splash_screen false\n";
    std::fs::write(&path, contents).unwrap();
    let (mut session, screen_rx) = session(dir.path());
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    let before = session.configuration_editor(None).unwrap();
    let mut splash = mouse(true);
    splash.path[0] = "disable_splash_screen".into();
    splash.node.as_mut().unwrap().name = "disable_splash_screen".into();
    for (patches, reset) in [
        (vec![splash.clone()], vec![]),
        (vec![], vec![splash.path.clone()]),
        (vec![mouse(false), splash.clone()], vec![]),
        (vec![mouse(false)], vec![splash.path.clone()]),
    ] {
        let error = submit(&mut session, Destination::Session, patches, reset).unwrap_err();
        assert_eq!(
            error,
            "This setting can only be saved permanently; it takes effect on next client start"
        );
        assert_eq!(session.configuration_editor(None).unwrap(), before);
        assert!(session.session_configuration.editor_overrides.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
        assert!(!dir.path().join("config.d/yinz-managed.kdl").exists());
        assert!(screen_rx.try_recv().is_err());
    }
}

#[test]
fn permanent_splash_edits_report_next_client_start() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "disable_splash_screen false\n",
    )
    .unwrap();
    let (mut session, _screen_rx) = session(dir.path());
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    let mut splash = mouse(true);
    splash.path[0] = "disable_splash_screen".into();
    splash.node.as_mut().unwrap().name = "disable_splash_screen".into();
    for (patches, reset, expected) in [
        (vec![splash.clone()], vec![], true),
        (vec![], vec![splash.path], false),
    ] {
        let result = submit(&mut session, Destination::Permanent, patches, reset).unwrap();
        assert_eq!(
            result.notice,
            "Saved permanently; startup settings take effect on next client start"
        );
        assert_eq!(
            Config::load(
                None,
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty()
            )
            .unwrap()
            .options
            .disable_splash_screen,
            Some(expected)
        );
        assert!(session.session_configuration.editor_overrides.is_empty());
    }
}

#[test]
fn legacy_reconfigure_does_not_copy_the_session_layer_into_client_base() {
    let mut state = SessionConfiguration::default();
    let base = Config::from_kdl("mouse_mode true\npane_frames true", None).unwrap();
    state.set_saved_configuration(base.clone());
    state.set_client_runtime_configuration(ClientId::new(1), base);
    state.editor_overrides.push(mouse(false));
    state.recompute_effective_keybinds();
    state
        .reconfigure_runtime_config(
            &ClientId::new(1),
            "pane_frames false".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    state.editor_overrides.clear();
    state.recompute_effective_keybinds();
    let config = state.get_client_configuration(&ClientId::new(1));
    assert_eq!(config.options.mouse_mode, Some(true));
    assert_eq!(config.options.pane_frames, Some(false));
}

fn session(
    dir: &Path,
) -> (
    SessionMetaData,
    channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let (screen_tx, screen_rx) = channels::unbounded();
    let session = SessionMetaData {
        final_save: Default::default(),
        shutdown: Default::default(),
        senders: ThreadSenders {
            context: Some(crate::test_context()),
            to_screen: Some(SenderWithContext::new(screen_tx)),
            ..Default::default()
        }
        .or_sink(),
        data_access: Arc::new(yinz_storage::data_access::DataAccess::sqlite(Path::new(
            "/unused",
        ))),
        default_shell: None,
        current_input_modes: Default::default(),
        session_configuration: Default::default(),
        effective_layout: Default::default(),
        key_passthrough_clients: Default::default(),
        locked_escapes: Default::default(),
        input_layers: Default::default(),
        command_palette_restore_modes: Default::default(),
        pending_mouse_updates: Vec::new(),
        keyboards: HashMap::new(),
        screen_thread: None,
        pty_thread: None,
        plugin_thread: None,
        web_server: None,
        pty_writer_thread: None,
        background_jobs_thread: None,
        config_file_path: None,
        config_dir: Some(dir.into()),
    };
    (session, screen_rx)
}

#[test]
fn permanent_binding_reconciliation_keeps_both_modes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "keybinds clear-defaults=true { normal { bind \"Ctrl a\" { Quit; }; }; locked { bind \"Ctrl a\" { Copy; }; }; }").unwrap();
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let (mut session, _) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    let snapshot = session.configuration_editor(None).unwrap();
    let path = vec![
        "keybinds".into(),
        "normal".into(),
        "bind:[\"Ctrl a\"]".into(),
    ];
    let nodes = editor::document(&session.session_configuration.saved_config).unwrap();
    let mut binding = find_node(&nodes, &path).unwrap().clone();
    binding.children[0].name = "Copy".into();
    let result = session
        .configuration_editor(Some(Edit {
            revision: snapshot.revision,
            destination: Destination::Permanent,
            patches: vec![Patch {
                path: path.clone(),
                node: Some(binding.clone()),
                reset: false,
            }],
            reset: vec![],
            preview: false,
        }))
        .unwrap();
    assert_eq!(result.notice, "Saved permanently");
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty())
        .unwrap()
        .preview(&[], &[])
        .unwrap()
        .1;
    let state = &mut session.session_configuration;
    assert!(state.change_saved_config(disk.clone()).is_empty());
    for config in [disk, state.get_client_configuration(&ClientId::new(1))] {
        let nodes = editor::document(&config).unwrap();
        for mode in ["normal", "locked"] {
            assert_eq!(
                find_node(&nodes, &["keybinds".into(), mode.into(), path[2].clone()]),
                Some(&binding)
            );
        }
    }
    for destination in [Destination::Session, Destination::Permanent] {
        let snapshot = session.configuration_editor(None).unwrap();
        session
            .configuration_editor(Some(Edit {
                revision: snapshot.revision,
                destination,
                patches: vec![Patch {
                    path: path.clone(),
                    node: None,
                    reset: false,
                }],
                reset: vec![],
                preview: false,
            }))
            .unwrap();
        let config = session
            .session_configuration
            .get_client_configuration(&ClientId::new(1));
        assert!(config.keybinds.0[&InputMode::Normal].is_empty());
        assert_eq!(config.keybinds.0[&InputMode::Locked].len(), 1);
    }
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty())
        .unwrap()
        .preview(&[], &[])
        .unwrap()
        .1;
    assert!(disk.keybinds.0[&InputMode::Normal].is_empty());
    assert_eq!(disk.keybinds.0[&InputMode::Locked].len(), 1);
}

#[test]
fn remote_picture_preview_and_save_use_files_before_the_default_layout() {
    let dir = yinz_test_support::SyncedFixture::new().unwrap();
    std::fs::create_dir(dir.path().join("layouts")).unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        r#"default_layout "conflict"
terminal { opacity 0.8; remote_background_images { mimir "/a.png"; }; }"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("layouts/conflict.kdl"),
        r#"layout { pane; }
pane_frames false
terminal { remote_background_images { mimir "/b.png"; }; }"#,
    )
    .unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    let field = path(&["terminal", "remote_background_images"]);
    let picture = |snapshot: &ConfigurationSnapshot| {
        let map = find_node(&snapshot.saved, &field).unwrap();
        find_node(&map.children, &path(&["mimir"]))
            .unwrap()
            .arguments[0]
            .clone()
    };
    let before = session.configuration_editor(None).unwrap();
    assert_eq!(picture(&before), json!("/a.png"));
    assert_eq!(saved_value(&before, "pane_frames"), Some(json!(false)));
    let patch = Patch {
        reset: false,
        path: field.clone(),
        node: Some(node(
            "remote_background_images",
            &[],
            vec![node("mimir", &[json!("/c.png")], vec![])],
        )),
    };
    let written = save(&mut session, vec![patch], vec![]);
    assert_eq!(picture(&written), json!("/c.png"));
    assert!(!written.notice.contains("overrides"));
    assert_eq!(
        load_saved(dir.path())
            .terminal
            .background_image_for(Some("mimir")),
        Some("/c.png")
    );
    let reset = save(&mut session, vec![], vec![field.clone()]);
    assert_eq!(picture(&reset), json!("/a.png"));
}

#[test]
fn permanent_preview_matches_watcher_layout_precedence_and_preserves_client_values() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("layouts")).unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "default_layout \"conflict\"\nmouse_mode true\npane_frames true\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("layouts/conflict.kdl"),
        "mouse_mode true\npane_frames false\nlayout { pane; }\n",
    )
    .unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (_, base, underlay) = disk.preview(&[], &[]).unwrap();
    assert_eq!(underlay.options.pane_frames, Some(true));
    assert_eq!(base.options.pane_frames, Some(false));
    let (mut session, _) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(2), base.clone());
    let mut client = base;
    client.options.pane_frames = Some(true);
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), client);
    let snapshot = session.configuration_editor(None).unwrap();
    let result = session
        .configuration_editor(Some(Edit {
            revision: snapshot.revision,
            destination: Destination::Permanent,
            patches: vec![mouse(false)],
            reset: vec![],
            preview: false,
        }))
        .unwrap();
    assert!(result.notice.contains("another configuration layer"));
    let loaded = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(loaded.options.mouse_mode, Some(false));
    let (_, mut watched) = yinz_config::config::load_layout_and_config(
        None,
        loaded,
        Some(dir.path().into()),
        Some(&dir.path().join("config.kdl")),
        None,
        None,
        ".".into(),
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    yinz_config::config::apply_themes(
        &mut watched,
        None,
        Some(dir.path().into()),
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let preview = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty())
        .unwrap()
        .preview(&[], &[])
        .unwrap()
        .1;
    assert_eq!(preview, watched);
    let state = &mut session.session_configuration;
    assert_eq!(state.pending_editor_reload.as_ref(), Some(&watched));
    for _ in 0..3 {
        assert!(state.change_saved_config(watched.clone()).is_empty());
    }
    let client = state.get_client_configuration(&ClientId::new(1));
    assert_eq!(client.options.mouse_mode, Some(true));
    assert_eq!(client.options.pane_frames, Some(true));
    assert_eq!(
        state
            .get_client_configuration(&ClientId::new(2))
            .options
            .pane_frames,
        Some(false)
    );
    watched.options.copy_command = Some("external-copy".into());
    assert!(!state.change_saved_config(watched.clone()).is_empty());
    assert!(state.pending_editor_reload.is_none());
    assert_eq!(
        state
            .get_client_configuration(&ClientId::new(1))
            .options
            .pane_frames,
        Some(false)
    );
}

#[test]
fn captured_key_spellings_survive_save_remove_and_reset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "keybinds clear-defaults=true { normal { bind \"esc\" { Quit; }; }; }",
    )
    .unwrap();
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let (mut session, _) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    let path = vec!["keybinds".into(), "normal".into(), "bind:[\"ESC\"]".into()];
    let binding = yinz_types::configuration::Node {
        name: "bind".into(),
        arguments: vec![serde_json::json!("ESC")],
        properties: Default::default(),
        children: vec![yinz_types::configuration::Node {
            name: "Copy".into(),
            arguments: vec![],
            properties: Default::default(),
            children: vec![],
        }],
    };
    for operation in ["save", "remove", "reset"] {
        let snapshot = session.configuration_editor(None).unwrap();
        let result = session
            .configuration_editor(Some(Edit {
                revision: snapshot.revision,
                destination: Destination::Permanent,
                patches: if operation == "reset" {
                    vec![]
                } else {
                    vec![Patch {
                        path: path.clone(),
                        node: (operation == "save").then_some(binding.clone()),
                        reset: false,
                    }]
                },
                reset: if operation == "reset" {
                    vec![path.clone()]
                } else {
                    vec![]
                },
                preview: false,
            }))
            .unwrap();
        assert_eq!(result.notice, "Saved permanently");
        let saved = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        for config in [
            saved,
            session
                .session_configuration
                .get_client_configuration(&ClientId::new(1)),
        ] {
            let nodes = editor::document(&config).unwrap();
            let found = find_node(
                &nodes,
                &["keybinds".into(), "normal".into(), "bind:[\"esc\"]".into()],
            );
            assert_eq!(
                found.map(|n| n.children[0].name.as_str()),
                match operation {
                    "save" => Some("Copy"),
                    "reset" => Some("Quit"),
                    _ => None,
                }
            );
        }
    }
}

fn submit(
    session: &mut SessionMetaData,
    destination: Destination,
    patches: Vec<Patch>,
    reset: Vec<Vec<String>>,
) -> Result<ConfigurationSnapshot, String> {
    let snapshot = session.configuration_editor(None)?;
    let result = session.configuration_editor(Some(Edit {
        revision: snapshot.revision,
        destination,
        patches,
        reset,
        preview: false,
    }));
    if result.is_ok() {
        assert_effective_configuration_matches_recompute(&session.session_configuration);
    }
    result
}

fn assert_effective_configuration_matches_recompute(state: &SessionConfiguration) {
    let mut recomputed = state.clone();
    recomputed.recompute_effective_keybinds();
    assert_eq!(state.editor_effective, recomputed.editor_effective);
    assert_eq!(state.effective_keybinds, recomputed.effective_keybinds);
}

#[test]
fn saving_disk_scalar_clears_conflicting_session_override() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true").unwrap();
    let (mut session, _) = session(dir.path());
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    submit(
        &mut session,
        Destination::Session,
        vec![mouse(false)],
        vec![],
    )
    .unwrap();
    submit(
        &mut session,
        Destination::Permanent,
        vec![mouse(true)],
        vec![],
    )
    .unwrap();
    assert!(session.session_configuration.editor_overrides.is_empty());
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .mouse_mode,
        Some(true)
    );
}

#[test]
fn combined_binding_save_reconciles_each_key_and_clears_overrides() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        r#"keybinds clear-defaults=true {
        normal { bind "Ctrl a" "Ctrl b" "Ctrl c" { Quit; }; }
        locked { bind "Ctrl a" { Quit; }; }
    }"#,
    )
    .unwrap();
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let (mut session, _) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base.clone());
    let nodes = editor::document(&base).unwrap();
    let path = vec![
        "keybinds".into(),
        "normal".into(),
        r#"bind:["Ctrl a"]"#.into(),
    ];
    let mut binding = find_node(&nodes, &path).unwrap().clone();
    binding.children[0].name = "Copy".into();
    let single = Patch {
        path,
        node: Some(binding.clone()),
        reset: false,
    };
    submit(&mut session, Destination::Session, vec![single], vec![]).unwrap();
    binding.arguments = vec![json!("Ctrl a"), json!("Ctrl b")];
    binding.children[0].name = "ToggleFocusFullscreen".into();
    let combined = Patch {
        path: vec![
            "keybinds".into(),
            "normal".into(),
            editor::node_key(&binding),
        ],
        node: Some(binding),
        reset: false,
    };
    // Combined temporary edits must also clear when both keys are saved.
    submit(
        &mut session,
        Destination::Session,
        vec![combined.clone()],
        vec![],
    )
    .unwrap();
    let result = submit(&mut session, Destination::Permanent, vec![combined], vec![]).unwrap();
    assert_eq!(result.notice, "Saved permanently");
    assert!(session.session_configuration.editor_overrides.is_empty());
    let live = session
        .session_configuration
        .get_client_configuration(&ClientId::new(1));
    let loaded = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    for config in [&live, &loaded] {
        let nodes = editor::document(config).unwrap();
        for (mode, key, action) in [
            ("normal", "a", "ToggleFocusFullscreen"),
            ("normal", "b", "ToggleFocusFullscreen"),
            ("normal", "c", "Quit"),
            ("locked", "a", "Quit"),
        ] {
            let path = vec![
                "keybinds".into(),
                mode.into(),
                format!("bind:[\"Ctrl {key}\"]"),
            ];
            assert_eq!(find_node(&nodes, &path).unwrap().children[0].name, action);
        }
    }
    assert!(session
        .session_configuration
        .change_saved_config(loaded)
        .is_empty());
}

#[test]
fn input_options_use_effective_cache_and_uncached_fallback() {
    let mut state = SessionConfiguration::default();
    state.set_saved_configuration(
        Config::from_kdl(
            "default_mode \"locked\"\nlocked_escape_timeout_ms 450",
            None,
        )
        .unwrap(),
    );
    let cached = ClientId::new(1);
    let absent = ClientId::new(2);
    state.set_client_runtime_configuration(cached, state.saved_config.clone());
    let options = Config::from_kdl(
        "default_mode \"normal\"\nlocked_escape_timeout_ms 123",
        None,
    )
    .unwrap();
    let nodes = editor::document(&options).unwrap();
    state.editor_overrides = ["default_mode", "locked_escape_timeout_ms"]
        .into_iter()
        .map(|name| Patch {
            path: vec![name.into()],
            node: find_node(&nodes, &[name.into()]).cloned(),
            reset: false,
        })
        .collect();
    state.recompute_effective_keybinds();
    assert!(state.editor_effective.contains_key(&cached));
    assert!(!state.editor_effective.contains_key(&absent));
    for client in [cached, absent] {
        assert_eq!(
            state.get_client_default_input_mode(&client),
            InputMode::Normal
        );
        assert_eq!(
            state.get_client_locked_escape_timeout(&client),
            Duration::from_millis(123)
        );
    }
    state.editor_overrides.clear();
    state.recompute_effective_keybinds();
    for client in [cached, absent] {
        assert_eq!(
            state.get_client_default_input_mode(&client),
            InputMode::Locked
        );
        assert_eq!(
            state.get_client_locked_escape_timeout(&client),
            Duration::from_millis(450)
        );
    }
    let state = SessionConfiguration::default();
    assert_eq!(
        state.get_client_default_input_mode(&absent),
        InputMode::default()
    );
    assert_eq!(
        state.get_client_locked_escape_timeout(&absent),
        Duration::from_millis(DEFAULT_LOCKED_ESCAPE_TIMEOUT.get())
    );
}

#[test]
fn legacy_shared_binding_reset_restores_underlay_live_and_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        r#"keybinds clear-defaults=true {
        normal { bind "Ctrl a" { Quit; }; }
    }"#,
    )
    .unwrap();
    Config::write_managed_fragment(
        &dir.path().join("config.d"),
        r#"keybinds {
        shared_among "normal" "locked" { bind "Ctrl a" "Ctrl b" { Copy; }; }
    }"#,
    )
    .unwrap();
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let (mut session, _) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    submit(
        &mut session,
        Destination::Permanent,
        vec![],
        vec![vec![
            "keybinds".into(),
            "normal".into(),
            "bind:[\"Ctrl a\"]".into(),
        ]],
    )
    .unwrap();
    for config in [
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap(),
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1)),
    ] {
        let nodes = editor::document(&config).unwrap();
        for (mode, key, action) in [
            ("normal", "a", "Quit"),
            ("normal", "b", "Copy"),
            ("locked", "a", "Copy"),
            ("locked", "b", "Copy"),
        ] {
            let path = vec![
                "keybinds".into(),
                mode.into(),
                format!("bind:[\"Ctrl {key}\"]"),
            ];
            assert_eq!(find_node(&nodes, &path).unwrap().children[0].name, action);
        }
    }
}

#[test]
fn bundled_theme_edits_survive_startup_loading_and_directory_precedence() {
    use yinz_types::{data::PaletteColor, input::cli_assets::CliAssets};
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.kdl");
    std::fs::write(&config_path, "theme \"dracula\"\n").unwrap();
    let disk = Disk::read(
        Some(&config_path),
        Some(dir.path()),
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let (fragment, _, underlay) = disk
        .preview(
            &[Patch {
                path: vec![
                    "themes".into(),
                    "dracula".into(),
                    "text_unselected".into(),
                    "base".into(),
                ],
                node: Some(yinz_types::configuration::Node {
                    name: "base".into(),
                    arguments: vec![json!(7)],
                    properties: Default::default(),
                    children: vec![],
                }),
                reset: false,
            }],
            &[],
        )
        .unwrap();
    Config::try_write_editor_fragment(&disk.overlay, &fragment, underlay, || Ok(())).unwrap();
    let assets = CliAssets {
        config_file_path: Some(config_path),
        config_dir: Some(dir.path().into()),
        ..Default::default()
    };
    let (loaded, _) = yinz_config::cli_assets::load_config_and_layout(
        &assets,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(
        loaded
            .themes
            .get_theme("dracula")
            .unwrap()
            .palette
            .text_unselected
            .base,
        PaletteColor::EightBit(7)
    );
    let mut external = Config::default();
    let mut theme = loaded.themes.get_theme("dracula").unwrap().clone();
    theme.palette.text_unselected.base = PaletteColor::EightBit(9);
    external.themes.insert("dracula".into(), theme);
    std::fs::create_dir(dir.path().join("themes")).unwrap();
    std::fs::write(
        dir.path().join("themes/dracula.kdl"),
        external.to_string(false).unwrap(),
    )
    .unwrap();
    let (loaded, _) = yinz_config::cli_assets::load_config_and_layout(
        &assets,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(
        loaded
            .themes
            .get_theme("dracula")
            .unwrap()
            .palette
            .text_unselected
            .base,
        PaletteColor::EightBit(9)
    );
}

#[test]
fn detached_configuration_participates_in_editor_revisions_and_permanent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, screen_rx) = session(dir.path());
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let revision = session.session_configuration.editor_revision(&disk);
    session
        .session_configuration
        .reconfigure_runtime_config(
            &ClientId::NONE,
            "mouse_mode false\npane_frames false".into(),
            None,
            None,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
    assert_ne!(
        revision,
        session.session_configuration.editor_revision(&disk)
    );
    submit(
        &mut session,
        Destination::Permanent,
        vec![mouse(true)],
        vec![],
    )
    .unwrap();
    let detached = session
        .session_configuration
        .get_client_configuration(&ClientId::NONE);
    assert_eq!(detached.options.mouse_mode, Some(true));
    assert_eq!(detached.options.pane_frames, Some(false));
    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::Reconfigure {
            client_id: ClientId::NONE,
            ..
        }
    )));
}

fn loaded_theme_config(dir: &Path) -> Config {
    yinz_config::cli_assets::load_config_and_layout(
        &yinz_types::input::cli_assets::CliAssets {
            config_file_path: Some(dir.join("config.kdl")),
            config_dir: Some(dir.into()),
            ..Default::default()
        },
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap()
    .0
}

#[test]
fn palette_theme_transaction_uses_live_themes_when_a_drop_in_overrides_a_missing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let active = root.join("active-themes");
    std::fs::create_dir(&active).unwrap();
    std::fs::create_dir(root.join("config.d")).unwrap();
    for (file, folder) in [
        ("config.kdl", root.join("missing-primary-themes")),
        ("config.d/10.kdl", active.clone()),
    ] {
        std::fs::write(root.join(file), format!("theme_dir {folder:?}\n")).unwrap();
    }
    let base = loaded_theme_config(root);
    assert_eq!(base.options.theme_dir.as_ref(), Some(&active));
    assert!(base.themes.get_theme("dracula").is_some());
    let (mut session, screen) = session(root);
    let client = ClientId::new(1);
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(client, base);

    let request = uuid::Uuid::new_v4();
    session
        .apply_palette_theme(client, request, "dracula", false, &Default::default())
        .unwrap();
    let current = session
        .session_configuration
        .get_client_configuration(&client);
    assert_eq!(current.options.theme.as_deref(), Some("dracula"));
    assert!(screen.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::PaletteThemeSaved { request: actual, result: Ok(_), .. } if actual == request
    )));

    // Drafts and permanent saves still need the primary themes before replaying drop-ins.
    let error = session.configuration_revision().unwrap_err();
    assert!(error.contains("missing-primary-themes"), "{error}");
    assert_eq!(
        session
            .apply_palette_theme(
                client,
                uuid::Uuid::new_v4(),
                "dracula",
                true,
                &Default::default()
            )
            .unwrap_err(),
        error
    );
    assert!(!root.join("config.d/yinz-managed.kdl").exists());
}

#[test]
fn palette_theme_transaction_preserves_overrides_variants_and_future_clients() {
    for permanent in [false, true] {
        for variants in ["", "theme_dark \"nightfox\"\ntheme_light \"dayfox\"\n"] {
            let dir = tempfile::tempdir().unwrap();
            let original = format!("theme \"default\"\nmouse_mode true\n{variants}");
            std::fs::write(dir.path().join("config.kdl"), &original).unwrap();
            let base = loaded_theme_config(dir.path());
            let (mut session, screen_rx) = session(dir.path());
            session
                .session_configuration
                .set_saved_configuration(base.clone());
            let plugin_bindings = Config::from_kdl(
                r#"keybinds clear-defaults=true { normal { bind "Ctrl Alt F12" { Quit; }; }; }"#,
                None,
            )
            .unwrap()
            .keybinds;
            let plugin_key = plugin_bindings.0[&InputMode::Normal]
                .keys()
                .next()
                .unwrap()
                .clone();
            session
                .session_configuration
                .register_plugin_default_keybinds(PluginId::new(1), plugin_bindings);
            for id in [1, 2] {
                let mut client = base.clone();
                client.options.scroll_buffer_size = Some(1000 * id as usize);
                if id == 1 {
                    client
                        .keybinds
                        .0
                        .entry(InputMode::Normal)
                        .or_default()
                        .insert(plugin_key.clone(), vec![Action::Copy]);
                }
                session
                    .session_configuration
                    .set_client_runtime_configuration(ClientId::new(id), client);
            }
            session
                .session_configuration
                .editor_overrides
                .push(mouse(false));
            let request = uuid::Uuid::new_v4();
            session
                .apply_palette_theme(
                    ClientId::new(1),
                    request,
                    "dracula",
                    permanent,
                    &Default::default(),
                )
                .unwrap();
            assert_effective_configuration_matches_recompute(&session.session_configuration);
            for id in [1, 2] {
                assert_eq!(
                    session
                        .session_configuration
                        .get_client_keybinds(&ClientId::new(id))
                        .get_actions_for_key_in_mode(&InputMode::Normal, &plugin_key),
                    Some(&vec![if id == 1 { Action::Copy } else { Action::Quit }]),
                );
            }
            let instructions: Vec<_> = screen_rx
                .try_iter()
                .map(|(instruction, _)| instruction)
                .collect();
            // The saved theme's application baseline reaches the screen before the
            // preview closes, so closing it keeps the saved pane palette.
            assert!(
                matches!(
                    instructions.first(),
                    Some(ScreenInstruction::SetApplicationThemeConfig(_))
                ),
                "{instructions:?}"
            );
            assert!(
                matches!(instructions.get(1), Some(ScreenInstruction::PaletteThemeSaved { client, request: actual, result: Ok(_) }) if *client == ClientId::new(1) && *actual == request)
            );
            assert_eq!(
                instructions
                    .iter()
                    .filter(|i| matches!(i, ScreenInstruction::SetApplicationThemeConfig(_)))
                    .count(),
                1
            );
            assert_eq!(
                instructions
                    .iter()
                    .filter(|i| matches!(i, ScreenInstruction::Reconfigure { .. }))
                    .count(),
                2
            );
            for id in [1, 2] {
                let config = session
                    .session_configuration
                    .get_client_configuration(&ClientId::new(id));
                assert_eq!(config.options.theme.as_deref(), Some("dracula"));
                assert_eq!(
                    config.options.theme_dark.as_deref(),
                    (!variants.is_empty()).then_some("dracula")
                );
                assert_eq!(
                    config.options.theme_light.as_deref(),
                    (!variants.is_empty()).then_some("dracula")
                );
                assert_eq!(config.options.mouse_mode, Some(false));
                assert_eq!(config.options.scroll_buffer_size, Some(1000 * id as usize));
            }
            if !permanent {
                session
                    .apply_palette_theme(
                        ClientId::new(1),
                        uuid::Uuid::new_v4(),
                        "dracula",
                        false,
                        &Default::default(),
                    )
                    .unwrap();
                assert_effective_configuration_matches_recompute(&session.session_configuration);
                assert!(!screen_rx.try_iter().any(|(instruction, _)| matches!(
                    instruction,
                    ScreenInstruction::Reconfigure { .. }
                )));
            }
            let saved = loaded_theme_config(dir.path());
            assert_eq!(
                saved.options.theme.as_deref(),
                Some(if permanent { "dracula" } else { "default" })
            );
            assert_eq!(saved.options.mouse_mode, Some(true));
            assert_eq!(
                std::fs::read_to_string(dir.path().join("config.kdl")).unwrap(),
                original
            );
            assert_eq!(
                dir.path().join("config.d/yinz-managed.kdl").exists(),
                permanent
            );
            session
                .session_configuration
                .change_saved_config(saved.clone());
            session
                .session_configuration
                .set_client_runtime_configuration(ClientId::new(3), saved);
            let future = session
                .session_configuration
                .get_client_configuration(&ClientId::new(3));
            assert_eq!(future.options.theme.as_deref(), Some("dracula"));
            assert_eq!(future.options.mouse_mode, Some(false));
        }
    }
}

#[test]
fn palette_theme_transaction_cancellation_and_failed_write_leave_state_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen_rx) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base.clone());
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let revision = session.session_configuration.editor_revision(&disk);
    for permanent in [false, true] {
        let error = session
            .apply_palette_theme(
                ClientId::new(1),
                uuid::Uuid::new_v4(),
                "dracula",
                permanent,
                &std::sync::atomic::AtomicBool::new(true),
            )
            .unwrap_err();
        assert!(error.contains("cancelled"), "{error}");
        assert_eq!(
            session.session_configuration.editor_revision(&disk),
            revision
        );
        assert!(!dir.path().join("config.d").exists());
        assert!(screen_rx.try_recv().is_err());
    }
    let overlay = dir.path().join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    let lock = std::fs::File::create(overlay.join(".yinz-managed.kdl.lock")).unwrap();
    lock.lock().unwrap();
    let error = session
        .apply_palette_theme(
            ClientId::new(1),
            uuid::Uuid::new_v4(),
            "dracula",
            true,
            &Default::default(),
        )
        .unwrap_err();
    assert!(error.contains("busy"), "{error}");
    assert_eq!(
        session.session_configuration.editor_revision(&disk),
        revision
    );
    assert_eq!(loaded_theme_config(dir.path()), base);
    assert!(!overlay.join("yinz-managed.kdl").exists());
    assert!(screen_rx.try_recv().is_err());
    drop(lock);
    session
        .apply_palette_theme(
            ClientId::new(1),
            uuid::Uuid::new_v4(),
            "dracula",
            true,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap()
        .options
        .theme
        .as_deref(),
        Some("dracula")
    );
}

#[test]
fn attachment_generation_queued_theme_save_checks_preview_owner() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    let old = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let new = ClientId::for_attachment(1, AttachmentGeneration([2; 16]));
    let request = uuid::Uuid::new_v4();
    let cancelled = Default::default();
    session.senders.session.register_attachment(old);
    session.senders.session.register_attachment(new);
    session
        .session_configuration
        .set_client_runtime_configuration(new, base.clone());
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let revision = session.session_configuration.editor_revision(&disk);
    for permanent in [false, true] {
        assert!(session
            .apply_palette_theme(old, request, "dracula", permanent, &cancelled)
            .unwrap_err()
            .contains("cancelled"));
        assert_eq!(
            session.session_configuration.editor_revision(&disk),
            revision
        );
        assert!(!dir.path().join("config.d").exists());
        assert!(screen.try_recv().is_err());
    }
    session
        .apply_palette_theme(new, request, "dracula", true, &cancelled)
        .unwrap();
    assert_eq!(
        loaded_theme_config(dir.path()).options.theme.as_deref(),
        Some("dracula")
    );
    assert!(screen.try_iter().any(|(msg, _)| matches!(msg,
        ScreenInstruction::PaletteThemeSaved { client, request: saved, result: Ok(message) } if client == new && saved == request && message == "Theme: dracula (saved)")));
}

/// The next session would not find a theme that was never saved.
#[test]
fn palette_theme_save_includes_a_theme_that_only_the_session_has() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen) = session(dir.path());
    let configuration = &mut session.session_configuration;
    configuration.set_saved_configuration(base.clone());
    configuration.set_client_runtime_configuration(ClientId::new(1), base.clone());
    let path = |name: &str| vec!["themes".to_owned(), name.to_owned()];
    let nodes = editor::inspection_document(&base, Some("dracula"), false).unwrap();
    let mine = Node {
        name: "mine".into(),
        ..find_node(&nodes, &path("dracula")).unwrap().clone()
    };
    configuration.editor_overrides.push(Patch {
        reset: false,
        path: path("mine"),
        node: Some(mine.clone()),
    });
    configuration.recompute_effective_keybinds();
    let apply = |session: &mut SessionMetaData, name: &str, permanent| {
        let request = uuid::Uuid::new_v4();
        let client = ClientId::new(1);
        session.apply_palette_theme(client, request, name, permanent, &Default::default())
    };
    let told = |screen: &channels::Receiver<(ScreenInstruction, _)>| -> Vec<String> {
        let told = screen
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::PaletteThemeSaved { result, .. } => result.ok(),
                _ => None,
            });
        told.collect()
    };
    let managed = dir.path().join("config.d/yinz-managed.kdl");

    apply(&mut session, "mine", false).unwrap();
    assert!(!managed.exists());
    apply(&mut session, "dracula", true).unwrap();
    assert!(!std::fs::read_to_string(&managed)
        .unwrap()
        .contains("themes"));

    assert_eq!(
        told(&screen),
        ["Theme: mine (this session)", "Theme: dracula (saved)"]
    );
    apply(&mut session, "mine", true).unwrap();
    assert_eq!(
        told(&screen),
        ["Theme: mine (saved). The theme mine is saved too."]
    );
    let saved = loaded_theme_config(dir.path());
    assert_eq!(saved.options.theme.as_deref(), Some("mine"));
    let nodes = editor::inspection_document(&saved, Some("mine"), false).unwrap();
    assert_eq!(find_node(&nodes, &path("mine")), Some(&mine));
    assert_eq!(saved.themes.inner().len(), base.themes.inner().len() + 1);
    assert!(session.session_configuration.editor_overrides.is_empty());
}

#[test]
fn palette_theme_permanent_save_respects_later_layers_and_clears_theme_override() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    std::fs::create_dir(dir.path().join("config.d")).unwrap();
    std::fs::write(
        dir.path().join("config.d/zz-theme.kdl"),
        "theme \"nightfox\"\n",
    )
    .unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, _screen_rx) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    session
        .apply_palette_theme(
            ClientId::new(1),
            uuid::Uuid::new_v4(),
            "dracula",
            false,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .theme
            .as_deref(),
        Some("dracula")
    );
    session
        .apply_palette_theme(
            ClientId::new(1),
            uuid::Uuid::new_v4(),
            "dayfox",
            true,
            &Default::default(),
        )
        .unwrap();
    let saved = loaded_theme_config(dir.path());
    assert_eq!(saved.options.theme.as_deref(), Some("nightfox"));
    assert_eq!(
        session
            .session_configuration
            .get_client_configuration(&ClientId::new(1))
            .options
            .theme,
        saved.options.theme
    );
    assert!(session.session_configuration.editor_overrides.is_empty());
    std::fs::remove_file(dir.path().join("config.d/zz-theme.kdl")).unwrap();
    assert_eq!(
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty()
        )
        .unwrap()
        .options
        .theme
        .as_deref(),
        Some("dayfox")
    );
}

#[test]
fn configuration_transaction_rechecks_disk_before_writing_without_a_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    std::fs::write(&path, "mouse_mode true\n").unwrap();
    let (mut session, screen_rx) = session(dir.path());
    let base = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let revision = session.session_configuration.editor_revision(&disk);
    let changed = "mouse_mode true\n// external change\n";
    std::fs::write(&path, changed).unwrap();
    let error = session
        .apply_configuration_edit(
            Some(&disk),
            Edit {
                revision: revision.clone(),
                destination: Destination::Permanent,
                patches: vec![mouse(false)],
                reset: vec![],
                preview: false,
            },
            None,
            Some((ClientId::new(1), uuid::Uuid::new_v4(), "Theme".into())),
        )
        .unwrap_err();
    assert!(error.contains("changed on disk"), "{error}");
    assert_eq!(
        session.session_configuration.editor_revision(&disk),
        revision
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
    assert!(!dir.path().join("config.d/yinz-managed.kdl").exists());
    assert!(screen_rx.try_recv().is_err());
}

#[test]
fn editor_rejects_stale_draft_after_theme_confirmation() {
    for destination in [Destination::Session, Destination::Permanent] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
        let (mut session, screen_rx) = session(dir.path());
        let base = loaded_theme_config(dir.path());
        session
            .session_configuration
            .set_saved_configuration(base.clone());
        session
            .session_configuration
            .set_client_runtime_configuration(ClientId::new(1), base);
        let disk =
            Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
        let revision = session.session_configuration.editor_revision(&disk);
        session
            .apply_palette_theme(
                ClientId::new(1),
                uuid::Uuid::new_v4(),
                "dracula",
                false,
                &Default::default(),
            )
            .unwrap();
        screen_rx.try_iter().for_each(drop);
        let committed = session.session_configuration.editor_revision(&disk);
        let error = session
            .configuration_editor(Some(Edit {
                revision,
                destination,
                patches: vec![mouse(false)],
                reset: vec![],
                preview: false,
            }))
            .unwrap_err();
        assert!(error.contains("Reload"), "{error}");
        assert_eq!(
            session.session_configuration.editor_revision(&disk),
            committed
        );
        assert!(screen_rx.try_recv().is_err());
        assert!(!dir.path().join("config.d/yinz-managed.kdl").exists());
    }
}

fn theme_patch(name: &str) -> Patch {
    Patch {
        reset: false,
        path: vec!["theme".into()],
        node: Some(yinz_types::configuration::Node {
            name: "theme".into(),
            arguments: vec![json!(name)],
            properties: Default::default(),
            children: vec![],
        }),
    }
}

#[test]
fn permanent_theme_resets_cannot_expose_a_broken_selection() {
    for option in ["theme", "theme_dark", "theme_light"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("themes")).unwrap();
        std::fs::write(root.join("themes/mine.kdl"), "themes { mine {").unwrap();
        std::fs::write(root.join("config.kdl"), format!(r#"{option} "mine""#)).unwrap();
        let (mut session, screen) = session(root);
        let client = ClientId::new(1);
        let base = Disk::read(None, Some(root), &yinz_runtime::ConfigSearch::empty())
            .unwrap()
            .preview(&[], &[])
            .unwrap()
            .1;
        session
            .session_configuration
            .set_saved_configuration(base.clone());
        session
            .session_configuration
            .set_client_runtime_configuration(client, base);
        let save = |session: &mut SessionMetaData, patches| {
            submit(session, Destination::Permanent, patches, vec![])
        };
        save(&mut session, vec![mouse(false)]).unwrap();
        let choice = |name| {
            let mut patch = theme_patch(name);
            patch.path = vec![option.into()];
            patch.node.as_mut().unwrap().name = option.into();
            patch
        };
        save(&mut session, vec![choice("dracula")]).unwrap();
        let managed = root.join("config.d/yinz-managed.kdl");
        let bytes = std::fs::read(&managed).unwrap();
        let before = session.configuration_revision().unwrap();
        screen.try_iter().for_each(drop);
        for (patches, reset) in [
            (vec![], vec![vec![option.into()]]),
            (vec![choice("mine")], vec![]),
        ] {
            let error = submit(&mut session, Destination::Permanent, patches, reset).unwrap_err();
            assert!(error.contains("themes/mine.kdl"), "{option}: {error}");
            assert_eq!(std::fs::read(&managed).unwrap(), bytes);
            assert_eq!(session.configuration_revision().unwrap(), before);
            assert!(screen.try_recv().is_err());
        }
        std::fs::write(root.join("themes/mine.kdl"), b"\xff").unwrap();
        let error = submit(
            &mut session,
            Destination::Permanent,
            vec![],
            vec![vec![option.into()]],
        )
        .unwrap_err();
        assert!(
            error.contains("UTF-8") && error.contains("themes/mine.kdl"),
            "{error}"
        );
    }
}

fn published_application_themes(
    screen_rx: &channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<yinz_config::screen_config::ApplicationThemeConfig> {
    screen_rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::SetApplicationThemeConfig(config) => Some(config),
            _ => None,
        })
        .collect()
}

#[test]
fn application_theme_follows_permanent_picker_and_settings_saves_once() {
    use yinz_config::screen_config::ApplicationThemeConfig;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen_rx) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base.clone());
    // An earlier session save of the same path.
    session
        .apply_palette_theme(
            ClientId::new(1),
            uuid::Uuid::new_v4(),
            "dayfox",
            false,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(published_application_themes(&screen_rx).len(), 1);

    let request = uuid::Uuid::new_v4();
    session
        .apply_palette_theme(
            ClientId::new(1),
            request,
            "dracula",
            true,
            &Default::default(),
        )
        .unwrap();
    let instructions: Vec<_> = screen_rx.try_iter().map(|(i, _)| i).collect();
    let position = |predicate: &dyn Fn(&ScreenInstruction) -> bool| {
        instructions.iter().position(predicate).unwrap()
    };
    let published = position(&|i| matches!(i, ScreenInstruction::SetApplicationThemeConfig(_)));
    let saved = position(&|i| matches!(i, ScreenInstruction::PaletteThemeSaved { .. }));
    assert!(published < saved, "{instructions:?}");
    assert_eq!(
        instructions
            .iter()
            .filter(|i| matches!(i, ScreenInstruction::SetApplicationThemeConfig(_)))
            .count(),
        1
    );
    let dracula = ApplicationThemeConfig::from_config(&loaded_theme_config(dir.path()));
    assert_eq!(
        session
            .session_configuration
            .application_theme_configuration(),
        dracula
    );
    assert!(matches!(
        &instructions[published],
        ScreenInstruction::SetApplicationThemeConfig(config) if *config == dracula
    ));

    // The watcher's echo of that write publishes nothing more.
    let changes = session
        .session_configuration
        .reload_saved_config(loaded_theme_config(dir.path()));
    session.propagate_configuration_changes(changes, true);
    assert!(published_application_themes(&screen_rx).is_empty());

    // A permanent settings-editor save of the theme publishes it once.
    submit(
        &mut session,
        Destination::Permanent,
        vec![theme_patch("nightfox")],
        vec![],
    )
    .unwrap();
    assert_eq!(
        published_application_themes(&screen_rx),
        vec![ApplicationThemeConfig::from_config(&loaded_theme_config(
            dir.path()
        ))]
    );
    assert_eq!(
        loaded_theme_config(dir.path()).options.theme.as_deref(),
        Some("nightfox")
    );
}

#[test]
fn application_theme_ignores_unrelated_editor_edits() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"nightfox\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen_rx) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(1), base);
    submit(
        &mut session,
        Destination::Session,
        vec![mouse(false)],
        vec![],
    )
    .unwrap();
    let mut frames = mouse(false);
    frames.path[0] = "pane_frames".into();
    frames.node.as_mut().unwrap().name = "pane_frames".into();
    submit(&mut session, Destination::Permanent, vec![frames], vec![]).unwrap();
    let instructions: Vec<_> = screen_rx.try_iter().map(|(i, _)| i).collect();
    assert!(instructions
        .iter()
        .any(|i| matches!(i, ScreenInstruction::Reconfigure { .. })));
    assert!(!instructions
        .iter()
        .any(|i| matches!(i, ScreenInstruction::SetApplicationThemeConfig(_))));
}

#[test]
fn application_theme_picker_save_replaces_a_pair_only_the_session_source_has() {
    use yinz_config::screen_config::ApplicationThemeConfig;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "theme \"default\"\n").unwrap();
    let base = loaded_theme_config(dir.path());
    let (mut session, screen_rx) = session(dir.path());
    session
        .session_configuration
        .set_saved_configuration(base.clone());
    // The creating client's own `--theme-dark` / `--theme-light` define the session pair;
    // the client saving a theme has no pair of its own.
    let creator = Config::from_kdl(
        "theme_dark \"nightfox\"\ntheme_light \"dayfox\"",
        Some(base.clone()),
    )
    .unwrap();
    session
        .session_configuration
        .initialize_application_theme(creator);
    session
        .session_configuration
        .set_client_runtime_configuration(ClientId::new(2), base.clone());
    assert!(session
        .session_configuration
        .application_theme_configuration()
        .pair
        .is_some());
    session
        .apply_palette_theme(
            ClientId::new(2),
            uuid::Uuid::new_v4(),
            "dracula",
            false,
            &Default::default(),
        )
        .unwrap();
    let expected = ApplicationThemeConfig::from_config(
        &Config::from_kdl(
            "theme \"dracula\"\ntheme_dark \"dracula\"\ntheme_light \"dracula\"",
            Some(base),
        )
        .unwrap(),
    );
    assert_eq!(published_application_themes(&screen_rx), vec![expected]);
}

fn runner_editor_case(replace: bool, selected: bool, site: bool, change: Option<&str>) {
    use std::fs;
    use yinz_types::session_update::{Command, Inventory, Request};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let main = root.join("config.kdl");
    fs::write(&main, "mouse_mode true\ndefault_layout \"test\"").unwrap();
    fs::create_dir(root.join("layouts")).unwrap();
    fs::write(root.join("layouts/test.kdl"), "layout { pane; }").unwrap();
    let layers = if site {
        root.join("site")
    } else {
        root.to_owned()
    };
    fs::create_dir_all(layers.join("config.d")).unwrap();
    let layer = layers.join("config.d/base.kdl");
    let text = |program: &str| format!("plugin_runners {{ demo \"{program}\"; }}");
    fs::write(&layer, text("A")).unwrap();
    let dirs = if site {
        ConfigWatchDirs::Named(yinz_runtime::session_checkpoint::NamedConfig {
            main: Some(main.clone()),
            layers: Some(layers),
            bootstrap_dir: Some(root.into()),
            required: true,
            candidates: vec![],
        })
    } else {
        ConfigWatchDirs::Session {
            config_dir: Some(root.into()),
            search: Default::default(),
        }
    };
    let view = || dirs.observe(Some(&main)).unwrap().resolved;
    let (mut source, _screen) = session(root);
    let (tx, rx) = channels::unbounded();
    source.senders.to_plugin = Some(SenderWithContext::new(tx));
    source.config_file_path = Some(main.clone());
    let client = ClientId::new(1);
    let mut config = view();
    if selected {
        fs::write(
            root.join("layouts/selected.kdl"),
            format!("{}\nlayout {{ pane; }}", text("R")),
        )
        .unwrap();
        config = Config::load(None, Some(root), false, &Default::default()).unwrap();
        config.options.default_layout = Some("selected".into());
        config = yinz_config::config::load_layout_and_config(
            None,
            config,
            Some(root.into()),
            Some(&main),
            None,
            None,
            ".".into(),
            &Default::default(),
        )
        .unwrap()
        .1;
    }
    source
        .session_configuration
        .initialize_config(config.clone(), dirs.clone(), Some(&main))
        .unwrap();
    source
        .session_configuration
        .set_client_runtime_configuration(client, config);
    let mut state = SessionState::new();
    state.clients.insert(client);
    state.interactive_clients.insert(client);
    state.update_startup_assets = Some(CliAssets {
        config_dir: Some(root.into()),
        config_file_path: Some(main.clone()),
        ..Default::default()
    });
    state.update_executable = Some(std::env::current_exe().unwrap());
    let state = Arc::new(RwLock::new(state));
    let data = Arc::new(RwLock::new(Some(source)));
    if !selected {
        reconfigure_client(client, text("R"), false, &state, &data).unwrap();
        assert!(
            matches!(rx.try_recv().unwrap().0,PluginInstruction::ReplacePluginRunners(r) if r["demo"].program=="R")
        );
    }
    if replace {
        let request = Request {
            token: "fixture".into(),
            operation: uuid::Uuid::new_v4().to_string(),
            command: Command::Inventory,
        };
        let inv: Inventory = serde_json::from_value(
            crate::update::handle(request, client, &state, &data)
                .result
                .unwrap(),
        )
        .unwrap();
        for kdl in [
            inv.configuration.as_str().unwrap(),
            &inv.clients[0].configuration,
        ] {
            assert_eq!(
                Config::from_kdl(kdl, None).unwrap().plugin_runners["demo"].program,
                "R"
            );
        }
        let assets = CliAssets {
            update_target: Some("replacement".into()),
            update_configuration: Some(inv.configuration.as_str().unwrap().into()),
            update_themes: inv.themes,
            ..inv.assets
        };
        let restored = crate::update::restore_configuration(&assets, &Default::default()).unwrap();
        let mut guard = data.write().unwrap();
        let old = guard.as_mut().unwrap();
        let mut replacement = SessionConfiguration::default();
        replacement
            .initialize_config(restored.clone(), dirs.clone(), Some(&main))
            .unwrap();
        replacement.set_client_runtime_configuration(client, restored);
        old.session_configuration = replacement;
    }
    let mut session = data.write().unwrap().take().unwrap();
    let runners = |s: &SessionMetaData| {
        s.session_configuration
            .get_client_configuration(&client)
            .plugin_runners
            .get("demo")
            .map(|r| r.program.clone())
    };
    let snapshots = || {
        rx.try_iter()
            .filter_map(|(i, _)| match i {
                PluginInstruction::ReplacePluginRunners(r) => {
                    Some(r.get("demo").map(|r| r.program.clone()))
                },
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let initial = &session.session_configuration;
    assert_eq!(
        initial.disk_view.as_ref().unwrap().plugin_runners["demo"].program,
        "A"
    );
    assert_eq!(initial.enqueued_runners, initial.runners);
    assert_eq!(runners(&session).as_deref(), Some("R"));
    assert!(snapshots().is_empty());
    let revision = session.configuration_editor(None).unwrap().revision;
    if let Some(value) = change {
        if value.is_empty() {
            fs::remove_file(&layer).unwrap();
        } else {
            fs::write(&layer, text(value)).unwrap();
        }
    }
    let stale = Edit {
        revision: format!("{revision}-invalid"),
        destination: Destination::Permanent,
        patches: vec![mouse(false)],
        reset: vec![],
        preview: false,
    };
    assert!(session.configuration_editor(Some(stale)).is_err());
    assert_eq!(runners(&session).as_deref(), Some("R"));
    assert!(snapshots().is_empty());
    submit(
        &mut session,
        Destination::Permanent,
        vec![mouse(false)],
        vec![],
    )
    .unwrap();
    assert!(fs::read_to_string(root.join("config.d/yinz-managed.kdl"))
        .unwrap()
        .contains("mouse_mode"));
    let expected = change.unwrap_or("R");
    let expected = (!expected.is_empty()).then(|| expected.to_owned());
    assert_eq!(runners(&session), expected);
    assert_eq!(
        session.session_configuration.saved_config.plugin_runners,
        view().plugin_runners
    );
    assert_eq!(
        snapshots(),
        if change.is_some() {
            vec![expected.clone()]
        } else {
            vec![]
        }
    );
    let deliver = |s: &mut SessionMetaData| {
        for axes in [None, Some(101), None] {
            let mut config = view();
            config.terminal.initial_columns = axes;
            s.publish_disk_config(yinz_config::config::DiskConfigChange {
                read_started: std::time::Instant::now(),
                main_revision: Default::default(),
                config,
                requires_live_reload: true,
                unchanged_managed_revision: None,
            });
        }
    };
    deliver(&mut session);
    assert_eq!(runners(&session), expected);
    assert!(snapshots().is_empty());
    session.session_configuration.remove_client(client);
    fs::write(&layer, text("C")).unwrap();
    deliver(&mut session);
    assert_eq!(snapshots(), [Some("C".into())]);
    let state = &mut session.session_configuration;
    assert_eq!(
        state
            .get_client_configuration(&ClientId::NONE)
            .plugin_runners["demo"]
            .program,
        "C"
    );
    state.set_client_runtime_configuration(client, state.saved_config.clone());
    assert_eq!(runners(&session).as_deref(), Some("C"));
}

#[test]
fn plugin_runners_editor_runtime_override() {
    for (replace, selected, site) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        runner_editor_case(replace, selected, site, None);
    }
}
fn changed_disk(replace: bool, selected: bool, site: bool) {
    for change in ["B", ""] {
        runner_editor_case(replace, selected, site, Some(change));
    }
}
#[test]
fn plugin_runners_editor_changed_disk() {
    changed_disk(false, false, false);
}
#[test]
fn plugin_runners_editor_changed_disk_after_an_update() {
    changed_disk(true, false, false);
}
#[test]
fn plugin_runners_editor_changed_disk_with_a_selected_layout() {
    changed_disk(false, true, false);
}
#[test]
fn plugin_runners_editor_changed_disk_in_a_site_layer() {
    changed_disk(true, false, true);
}

/// Every file below `dir`, with its contents.
fn tree(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(tree(&path));
        } else {
            files.insert(path.clone(), std::fs::read_to_string(path).unwrap());
        }
    }
    files
}

fn frames(value: bool) -> Patch {
    let mut patch = mouse(value);
    patch.path = vec!["pane_frames".into()];
    patch.node.as_mut().unwrap().name = "pane_frames".into();
    patch
}

fn with_clients(
    dir: &Path,
) -> (
    SessionMetaData,
    channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let base = Config::load(None, Some(dir), false, &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (mut session, screen_rx) = session(dir);
    let state = &mut session.session_configuration;
    state.set_saved_configuration(base.clone());
    for id in [1, 2] {
        state.set_client_runtime_configuration(ClientId::new(id), base.clone());
    }
    (session, screen_rx)
}

fn saved_value(snapshot: &ConfigurationSnapshot, name: &str) -> Option<serde_json::Value> {
    find_node(&snapshot.saved, &[name.into()]).map(|node| node.arguments[0].clone())
}

#[test]
fn session_theme_reset_preview_uses_live_clients_despite_a_new_saved_theme() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    let colors = session.inspect_configuration(Some("dracula")).unwrap();
    let mut mine = find_node(&colors.saved, &["themes".into(), "dracula".into()])
        .unwrap()
        .clone();
    mine.name = "mine".into();
    let path = vec!["themes".into(), "mine".into()];
    let copy = Patch {
        path: path.clone(),
        node: Some(mine),
        reset: false,
    };
    submit(&mut session, Destination::Session, vec![copy], vec![]).unwrap();

    // The default layout changes without a reload of either client's base.
    write_theme(dir.path(), "mine", 7);
    let definition = std::fs::read_to_string(dir.path().join("theme.kdl")).unwrap();
    std::fs::create_dir(dir.path().join("layouts")).unwrap();
    std::fs::write(
        dir.path().join("layouts/default.kdl"),
        format!("layout {{ pane; }}\n{definition}"),
    )
    .unwrap();
    let before = session.configuration_editor(None).unwrap();
    assert!(find_node(&before.saved, &path).is_some());
    assert!(before
        .clients
        .values()
        .all(|layer| find_node(layer, &path).is_some()));
    let edit = Edit {
        revision: before.revision.clone(),
        destination: Destination::Session,
        patches: vec![],
        reset: vec![path.clone()],
        preview: true,
    };
    let preview = session.configuration_editor(Some(edit.clone())).unwrap();
    assert!(find_node(&preview.saved, &path).is_some());
    assert!(preview
        .clients
        .values()
        .all(|layer| find_node(layer, &path).is_none()));
    assert_eq!(session.configuration_editor(None).unwrap(), before);
    let result = session
        .configuration_editor(Some(Edit {
            preview: false,
            ..edit
        }))
        .unwrap();
    assert_eq!(result.clients, preview.clients);
    assert_eq!(result.saved, before.saved);
}

#[test]
fn configuration_previews_match_the_write_and_change_nothing() {
    for destination in [Destination::Session, Destination::Permanent] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            "mouse_mode true\npane_frames true\n",
        )
        .unwrap();
        let (mut session, screen_rx) = with_clients(dir.path());
        submit(
            &mut session,
            Destination::Permanent,
            vec![mouse(false)],
            vec![],
        )
        .unwrap();
        submit(
            &mut session,
            Destination::Session,
            vec![mouse(true)],
            vec![],
        )
        .unwrap();
        let before = session.configuration_editor(None).unwrap();
        let files = tree(dir.path());
        screen_rx.try_iter().for_each(drop);

        let edit = Edit {
            revision: before.revision.clone(),
            destination: destination.clone(),
            patches: vec![frames(false)],
            reset: vec![vec!["mouse_mode".into()]],
            preview: true,
        };
        let preview = session.configuration_editor(Some(edit.clone())).unwrap();
        assert_eq!(preview.revision, before.revision);
        assert_eq!(preview.notice, "");
        assert_eq!(session.configuration_editor(None).unwrap(), before);
        assert_eq!(tree(dir.path()), files);
        assert_eq!(screen_rx.try_iter().count(), 0);

        // The preview left the revision current, so the same edit still applies.
        let written = session
            .configuration_editor(Some(Edit {
                preview: false,
                ..edit
            }))
            .unwrap();
        assert_ne!(written.revision, before.revision);
        assert_ne!(written.notice, "");
        assert_eq!(
            preview,
            ConfigurationSnapshot {
                revision: before.revision,
                notice: String::new(),
                ..written
            }
        );
        assert_eq!(
            saved_value(&preview, "mouse_mode"),
            Some(json!(destination == Destination::Permanent))
        );
    }
}

#[test]
fn configuration_previews_are_refused_like_writes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true\n").unwrap();
    let (mut session, _screen_rx) = with_clients(dir.path());
    let revision = session.configuration_editor(None).unwrap().revision;
    let env = Patch {
        path: vec!["env".into()],
        node: None,
        reset: false,
    };
    let mut unknown = mouse(false);
    unknown.path = vec!["unknown".into()];
    unknown.node.as_mut().unwrap().name = "unknown".into();
    for (revision, destination, patch) in [
        ("stale", Destination::Permanent, mouse(false)),
        (revision.as_str(), Destination::Session, env),
        (revision.as_str(), Destination::Permanent, unknown),
    ] {
        let mut refused = |preview| {
            session
                .configuration_editor(Some(Edit {
                    revision: revision.into(),
                    destination: destination.clone(),
                    patches: vec![patch.clone()],
                    reset: vec![],
                    preview,
                }))
                .unwrap_err()
        };
        assert_eq!(refused(true), refused(false));
    }
}

#[test]
fn configuration_previews_tell_managed_values_from_other_files() {
    let preview = |files: &[(&str, &str)], managed: bool, edit: (Vec<Patch>, Vec<Vec<String>>)| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("config.d")).unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let (mut session, _screen_rx) = with_clients(dir.path());
        if managed {
            submit(
                &mut session,
                Destination::Permanent,
                vec![frames(true)],
                vec![],
            )
            .unwrap();
        }
        submit(
            &mut session,
            Destination::Session,
            vec![frames(false)],
            vec![],
        )
        .unwrap();
        let before = session.configuration_editor(None).unwrap();
        assert_eq!(saved_value(&before, "pane_frames"), Some(json!(true)));
        let (patches, reset) = edit;
        let after = session
            .configuration_editor(Some(Edit {
                revision: before.revision,
                destination: Destination::Permanent,
                patches,
                reset,
                preview: true,
            }))
            .unwrap();
        saved_value(&after, "pane_frames")
    };
    let reset = || (vec![], vec![vec!["pane_frames".into()]]);
    let set = || (vec![frames(false)], vec![]);
    let text = "pane_frames true\n";

    // Only a reset of a value in the managed file removes it. The inspections are alike.
    assert_eq!(
        preview(&[("config.kdl", text)], false, reset()),
        Some(json!(true))
    );
    assert_eq!(preview(&[("config.kdl", "")], true, reset()), None);
    // A file that loads after yinz-managed.kdl overrides a permanent patch.
    assert_eq!(
        preview(&[("config.d/aa-local.kdl", text)], false, set()),
        Some(json!(false))
    );
    assert_eq!(
        preview(&[("config.d/zz-local.kdl", text)], false, set()),
        Some(json!(true))
    );
}

#[test]
fn plugin_text_sizes_are_saved_for_the_session_and_then_permanently() {
    use yinz_config::config::PluginTextSize;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.kdl");
    let source = "plugin_text_sizes {\n    \"yinz:tab-bar\" \"compact\"\n}\n";
    std::fs::write(&path, source).unwrap();
    let load = || {
        let search = yinz_runtime::ConfigSearch::empty();
        Config::load(None, Some(dir.path()), false, &search).unwrap()
    };
    let (mut session, _screen) = session(dir.path());
    let client = ClientId::new(1);
    session
        .session_configuration
        .set_saved_configuration(load());
    session
        .session_configuration
        .set_client_runtime_configuration(client, load());
    let patch = || Patch {
        reset: false,
        path: vec!["plugin_text_sizes".into(), "yinz:strider".into()],
        node: Some(yinz_types::configuration::Node {
            name: "yinz:strider".into(),
            arguments: vec![json!("compact")],
            properties: Default::default(),
            children: vec![],
        }),
    };
    let expected: BTreeMap<_, _> = [
        ("yinz:strider".to_owned(), PluginTextSize::COMPACT),
        ("yinz:tab-bar".to_owned(), PluginTextSize::COMPACT),
    ]
    .into();
    let live = |session: &SessionMetaData| {
        let configuration = &session.session_configuration;
        configuration
            .get_client_configuration(&client)
            .plugin_text_sizes
    };

    submit(&mut session, Destination::Session, vec![patch()], vec![]).unwrap();
    assert_eq!(live(&session), expected);
    assert_eq!(load().plugin_text_sizes.len(), 1);

    submit(&mut session, Destination::Permanent, vec![patch()], vec![]).unwrap();
    assert_eq!(live(&session), expected);
    assert_eq!(load().plugin_text_sizes, expected);
    assert!(session.session_configuration.editor_overrides.is_empty());

    // The saved entry is in the managed file, beside the user's own.
    std::fs::write(&path, source.replace("compact", "normal")).unwrap();
    let reloaded = load();
    session.session_configuration.change_saved_config(reloaded);
    assert_eq!(
        live(&session),
        [
            ("yinz:strider".to_owned(), PluginTextSize::COMPACT),
            ("yinz:tab-bar".to_owned(), PluginTextSize::NORMAL)
        ]
        .into()
    );
}

type Value = serde_json::Value;

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn node(name: &str, arguments: &[Value], children: Vec<Node>) -> Node {
    Node {
        name: name.into(),
        arguments: arguments.to_vec(),
        properties: Default::default(),
        children,
    }
}

/// Set the entry at `parts` to one value.
fn set(parts: &[&str], value: Value) -> Patch {
    Patch {
        reset: false,
        path: path(parts),
        node: Some(node(parts.last().unwrap(), &[value], vec![])),
    }
}

fn remove(parts: &[&str]) -> Patch {
    Patch {
        reset: false,
        path: path(parts),
        node: None,
    }
}

/// Save `patches` and `reset`, after checking that a preview shows the same result.
fn save(
    session: &mut SessionMetaData,
    patches: Vec<Patch>,
    reset: Vec<Vec<String>>,
) -> ConfigurationSnapshot {
    let before = session.configuration_editor(None).unwrap();
    let edit = |preview| Edit {
        revision: before.revision.clone(),
        destination: Destination::Permanent,
        patches: patches.clone(),
        reset: reset.clone(),
        preview,
    };
    let preview = session.configuration_editor(Some(edit(true))).unwrap();
    let written = session.configuration_editor(Some(edit(false))).unwrap();
    assert_effective_configuration_matches_recompute(&session.session_configuration);
    assert_eq!(
        preview,
        ConfigurationSnapshot {
            revision: before.revision.clone(),
            notice: String::new(),
            ..written.clone()
        }
    );
    written
}

fn load_saved(dir: &Path) -> Config {
    Config::load(None, Some(dir), false, &yinz_runtime::ConfigSearch::empty()).unwrap()
}

fn reconfigured_clients(
    screen: &channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<ClientId> {
    let mut clients: Vec<_> = screen
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::Reconfigure { client_id, .. } => Some(client_id),
            _ => None,
        })
        .collect();
    clients.sort();
    clients
}

fn deliver(session: &mut SessionMetaData, config: Config) {
    session.publish_disk_config(DiskConfigChange {
        read_started: Instant::now(),
        main_revision: Default::default(),
        config,
        requires_live_reload: true,
        unchanged_managed_revision: None,
    });
}

#[test]
fn every_permanent_only_timing_has_its_own_words() {
    let timings = [
        timing::SESSION,
        timing::NEW_PANES,
        timing::NEW_PLUGINS,
        timing::NEXT_SESSION,
        timing::NEXT_CLIENT,
        timing::OPEN_WINDOWS,
        timing::NEW_WINDOWS,
        timing::COMMANDS,
        timing::OPEN_OVERLAYS,
        timing::RUNNERS,
    ];
    for timing in timings {
        assert_eq!(
            SAVED_ONLY.iter().any(|saved| saved.timing == timing),
            timing::permanent_only(timing),
            "{timing}"
        );
    }
    for setting in editor::catalog() {
        assert!(timings.contains(&setting.timing), "{}", setting.name);
    }
    for (section, timing) in SECTION_TIMING {
        assert!(editor::SECTIONS.contains(&section), "{section}");
        assert!(timings.contains(&timing), "{section}");
    }
}

#[test]
fn a_value_that_stops_the_next_start_is_refused_where_it_is_set() {
    let dir = tempfile::tempdir().unwrap();
    // This program is missing too. Only an edit that sets the shell is about it.
    let source = "mouse_mode true\ndefault_shell \"/missing/before\"\n";
    std::fs::write(dir.path().join("config.kdl"), source).unwrap();
    let (mut session, screen) = with_clients(dir.path());
    let before = session.configuration_editor(None).unwrap();
    let shell = |program: &str| set(&["default_shell"], json!(program));
    let name = |name: &str| set(&["session_name"], json!(name));
    let missing = |program: &str| format!("Yinz cannot find the program {program}");
    let (now, saved) = (Destination::Session, Destination::Permanent);
    for (destination, patch, reason) in [
        (&now, shell("/nonexistent"), missing("/nonexistent")),
        (&saved, shell("/nonexistent"), missing("/nonexistent")),
        (&saved, shell("/bin/sh -l"), missing("/bin/sh -l")),
        (&saved, shell("no-such-shell"), missing("no-such-shell")),
        (
            &saved,
            name("a/b"),
            validate_session_name("a/b").unwrap_err(),
        ),
        (&saved, name(" "), validate_session_name(" ").unwrap_err()),
    ] {
        for preview in [true, false] {
            let error = session
                .configuration_editor(Some(Edit {
                    revision: before.revision.clone(),
                    destination: destination.clone(),
                    patches: vec![mouse(false), patch.clone()],
                    reset: vec![],
                    preview,
                }))
                .unwrap_err();
            assert_eq!(error, reason);
        }
    }
    assert_eq!(session.configuration_editor(None).unwrap(), before);
    assert!(!dir.path().join("config.d").exists());
    assert!(screen.is_empty());

    submit(&mut session, saved.clone(), vec![mouse(false)], vec![]).unwrap();
    submit(&mut session, now, vec![shell("sh")], vec![]).unwrap();
    save(
        &mut session,
        vec![shell("/bin/sh"), name("work")],
        vec![vec!["mouse_mode".into()]],
    );
    save(&mut session, vec![remove(&["default_shell"])], vec![]);
}

/// Each edit is refused for its reason, as a preview too, and leaves nothing behind.
fn assert_refused(dir: &Path, edits: &[(Destination, Patch, String)]) {
    let (mut session, screen) = with_clients(dir);
    let before = session.configuration_editor(None).unwrap();
    for (destination, patch, reason) in edits {
        for preview in [true, false] {
            let error = session
                .configuration_editor(Some(Edit {
                    revision: before.revision.clone(),
                    destination: destination.clone(),
                    patches: vec![mouse(false), patch.clone()],
                    reset: vec![],
                    preview,
                }))
                .unwrap_err();
            assert_eq!(error, *reason);
        }
    }
    assert_eq!(session.configuration_editor(None).unwrap(), before);
    assert!(!dir.join("config.d").exists());
    assert!(screen.is_empty());
}

#[test]
fn a_starting_folder_that_a_session_cannot_open_in_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // This folder is missing too. Only an edit that sets the starting folder is about it.
    let source = "mouse_mode true\ndefault_cwd \"/missing/before\"\n";
    let config = dir.path().join("config.kdl");
    std::fs::write(&config, source).unwrap();
    let folder = |folder: &str| set(&["default_cwd"], json!(folder));
    let file = config.to_str().unwrap();
    let missing = ["/nope/dir", file].map(|name| {
        let reason = format!("Yinz cannot find the folder {name}");
        (Destination::Permanent, folder(name), reason)
    });
    assert_refused(dir.path(), &missing);
    let not_full = ["~/proj", "~", "src"].map(|name| {
        let reason =
            format!("The starting folder needs a full path that starts with /, not {name}");
        (Destination::Permanent, folder(name), reason)
    });
    assert_refused(dir.path(), &not_full);

    let (mut session, _screen) = with_clients(dir.path());
    save(&mut session, vec![mouse(false)], vec![]);
    let work = dir.path().join("my work");
    std::fs::create_dir(&work).unwrap();
    // No folder means the one where Yinz is started.
    for name in [work.to_str().unwrap(), ""] {
        save(&mut session, vec![folder(name)], vec![]);
        assert_eq!(
            load_saved(dir.path()).options.default_cwd,
            Some(name.into())
        );
    }
    save(&mut session, vec![remove(&["default_cwd"])], vec![]);
}

#[test]
fn an_editor_that_a_session_cannot_run_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // This program is missing too. Only an edit that sets the editor is about it.
    let source = "mouse_mode true\nscrollback_editor \"missing-before\"\n";
    std::fs::write(dir.path().join("config.kdl"), source).unwrap();
    let editor = |editor: &str| set(&["scrollback_editor"], json!(editor));
    let refused = [
        (Destination::Session, "no-such-editor --x", "no-such-editor"),
        (
            Destination::Permanent,
            "no-such-editor --x",
            "no-such-editor",
        ),
        (Destination::Permanent, "/missing/vi", "/missing/vi"),
        // A folder is there but does not run.
        (Destination::Permanent, "/usr/bin", "/usr/bin"),
    ]
    .map(|(destination, value, program)| {
        let reason = format!("Yinz cannot find the program {program}");
        (destination, editor(value), reason)
    });
    assert_refused(dir.path(), &refused);

    let (mut session, _screen) = with_clients(dir.path());
    save(&mut session, vec![mouse(false)], vec![]);
    let program = dir.path().join("my editor");
    yinz_test_support::write_warm_script(&program, "exit 0\n");
    let program = program.to_str().unwrap();
    let escaped = format!("{} -e", program.replace(' ', "\\ "));
    submit(
        &mut session,
        Destination::Session,
        vec![editor("sh -e")],
        vec![],
    )
    .unwrap();
    for value in [program, &escaped] {
        save(&mut session, vec![editor(value)], vec![]);
        assert_eq!(
            load_saved(dir.path()).options.scrollback_editor,
            Some(value.into())
        );
    }
    save(&mut session, vec![remove(&["scrollback_editor"])], vec![]);
}

#[test]
fn a_layouts_folder_that_a_session_cannot_read_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // This folder is missing too. Only an edit that sets the layouts folder is about it.
    let source = "mouse_mode true\nlayout_dir \"/missing/before\"\n";
    let config = dir.path().join("config.kdl");
    std::fs::write(&config, source).unwrap();
    let folder = |folder: &str| set(&["layout_dir"], json!(folder));
    let full_path = "The layouts folder needs a full path that starts with /, not";
    let not_there = "Yinz cannot find the folder";
    let file = config.to_str().unwrap();
    let mut refused = vec![];
    for (name, reason) in [
        ("/nope/dir", format!("{not_there} /nope/dir")),
        (file, format!("{not_there} {file}")),
        ("~/layouts", format!("{full_path} ~/layouts")),
        ("layouts", format!("{full_path} layouts")),
        ("", format!("{full_path} an empty one")),
    ] {
        for destination in [Destination::Session, Destination::Permanent] {
            refused.push((destination, folder(name), reason.clone()));
        }
    }
    assert_refused(dir.path(), &refused);

    let (mut session, _screen) = with_clients(dir.path());
    save(&mut session, vec![mouse(false)], vec![]);
    let layouts = dir.path().join("my layouts");
    std::fs::create_dir(&layouts).unwrap();
    let name = layouts.to_str().unwrap();
    submit(
        &mut session,
        Destination::Session,
        vec![folder(name)],
        vec![],
    )
    .unwrap();
    save(&mut session, vec![folder(name)], vec![]);
    assert_eq!(
        load_saved(dir.path()).options.layout_dir,
        Some(layouts.clone())
    );
    save(&mut session, vec![remove(&["layout_dir"])], vec![]);
}

#[test]
fn a_plugins_folder_that_a_session_cannot_find_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // This folder is missing too. Only an edit that sets the plugins folder is about it.
    let source = "mouse_mode true\nuser_plugin_dir \"/missing/before\"\n";
    let config = dir.path().join("config.kdl");
    std::fs::write(&config, source).unwrap();
    let folder = |folder: &str| set(&["user_plugin_dir"], json!(folder));
    let full_path = "The plugins folder needs a full path that starts with /, not";
    let not_there = "Yinz cannot find the folder";
    let file = config.to_str().unwrap();
    let mut refused = vec![];
    for (name, reason) in [
        ("~/plugs", format!("{full_path} ~/plugs")),
        ("~", format!("{full_path} ~")),
        ("plugs", format!("{full_path} plugs")),
        ("", format!("{full_path} an empty one")),
        ("/nope/plugs", format!("{not_there} /nope/plugs")),
        (file, format!("{not_there} {file}")),
    ] {
        for destination in [Destination::Session, Destination::Permanent] {
            refused.push((destination, folder(name), reason.clone()));
        }
    }
    assert_refused(dir.path(), &refused);

    let (mut session, _screen) = with_clients(dir.path());
    save(&mut session, vec![mouse(false)], vec![]);
    let plugins = dir.path().join("my plugins");
    std::fs::create_dir(&plugins).unwrap();
    let name = plugins.to_str().unwrap();
    submit(
        &mut session,
        Destination::Session,
        vec![folder(name)],
        vec![],
    )
    .unwrap();
    save(&mut session, vec![folder(name)], vec![]);
    assert_eq!(
        load_saved(dir.path()).options.user_plugin_dir,
        Some(plugins)
    );
    save(&mut session, vec![remove(&["user_plugin_dir"])], vec![]);
}

#[test]
fn a_copy_command_that_a_session_cannot_run_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // This program is missing too. Only an edit that sets the copy command is about it.
    let source = "mouse_mode true\ncopy_command \"missing-before\"\n";
    std::fs::write(dir.path().join("config.kdl"), source).unwrap();
    let copy = |command: &str| set(&["copy_command"], json!(command));
    let program = dir.path().join("my copy");
    yinz_test_support::write_warm_script(&program, "exit 0\n");
    let spaced = program.to_str().unwrap();
    // Copying splits the command at each space, so it cannot run this program.
    let first_word = spaced.split(' ').next().unwrap();
    let not_there = "Yinz cannot find the program";
    let no_program = "The command has to start with the name of a program";
    let mut refused = vec![];
    for (command, reason) in [
        ("no-such-copy --x", format!("{not_there} no-such-copy")),
        ("/missing/copy", format!("{not_there} /missing/copy")),
        // A folder is there but does not run.
        ("/usr/bin", format!("{not_there} /usr/bin")),
        (spaced, format!("{not_there} {first_word}")),
        ("", no_program.into()),
        (" sh", no_program.into()),
    ] {
        for destination in [Destination::Session, Destination::Permanent] {
            refused.push((destination, copy(command), reason.clone()));
        }
    }
    assert_refused(dir.path(), &refused);

    let (mut session, _screen) = with_clients(dir.path());
    save(&mut session, vec![mouse(false)], vec![]);
    let plain = dir.path().join("copy");
    yinz_test_support::write_warm_script(&plain, "exit 0\n");
    submit(
        &mut session,
        Destination::Session,
        vec![copy("sh -s")],
        vec![],
    )
    .unwrap();
    let command = format!("{} --selection clipboard", plain.display());
    save(&mut session, vec![copy(&command)], vec![]);
    assert_eq!(load_saved(dir.path()).options.copy_command, Some(command));
    save(&mut session, vec![remove(&["copy_command"])], vec![]);
}

#[test]
fn a_session_takes_overlay_tabs_for_the_next_overlay() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true\n").unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    let snapshot = session.configuration_editor(None).unwrap();
    assert_eq!(
        snapshot.section_timing["overlay_tab_plugins"],
        timing::OPEN_OVERLAYS
    );
    let mut tab = node("strider", &[], vec![]);
    tab.properties.insert("label".into(), json!("Files"));
    let patch = Patch {
        reset: false,
        path: path(&["overlay_tab_plugins"]),
        node: Some(node("overlay_tab_plugins", &[], vec![tab])),
    };
    let snapshot = submit(&mut session, Destination::Session, vec![patch], vec![]).unwrap();
    assert_eq!(
        snapshot.notice,
        "Applied to this session, including future clients"
    );
}

#[test]
fn values_a_session_cannot_apply_are_refused_at_every_depth() {
    const WINDOWS: &str = "Yinz windows read saved settings only";
    const NEXT_SESSION: &str = "it takes effect on next session start";
    const RUNNER: &str = "it applies to plugins started after saving";
    let dir = tempfile::tempdir().unwrap();
    let source = "mouse_mode true\nterminal { font_size 12; }\nplugin_runners { x \"A\"; }\n";
    std::fs::write(dir.path().join("config.kdl"), source).unwrap();
    let (mut session, screen) = with_clients(dir.path());
    let before = session.configuration_editor(None).unwrap();
    let section = |name: &str, child: Node| Patch {
        reset: false,
        path: path(&[name]),
        node: Some(node(name, &[], vec![child])),
    };
    for (patch, reason) in [
        (
            section("terminal", node("font_size", &[json!(14)], vec![])),
            WINDOWS,
        ),
        // The refusal is about the block, so an edit that changes nothing is no exception.
        (
            section("terminal", node("font_size", &[json!(12)], vec![])),
            WINDOWS,
        ),
        (set(&["terminal", "font_size"], json!(14)), WINDOWS),
        (set(&["terminal", "font_family"], json!("Mono")), WINDOWS),
        (set(&["terminal", "initial_columns"], json!(100)), WINDOWS),
        (
            section("web", node("port", &[json!(8000)], vec![])),
            NEXT_SESSION,
        ),
        (set(&["web", "port"], json!(8000)), NEXT_SESSION),
        (set(&["env", "NAME"], json!("value")), NEXT_SESSION),
        (set(&["host_id"], json!("host")), NEXT_SESSION),
        (
            set(&["web", "https_port_hint"], json!(8443)),
            "only commands outside a session read it",
        ),
        (
            section("plugin_runners", node("x", &[json!("B")], vec![])),
            RUNNER,
        ),
        (set(&["plugin_runners", "x"], json!("B")), RUNNER),
        (
            set(&["plugin_runners", "x", "env", "NAME"], json!("value")),
            RUNNER,
        ),
    ] {
        let expected = format!("This setting can only be saved permanently; {reason}");
        let target = patch.path.clone();
        let removal = Patch {
            node: None,
            ..patch.clone()
        };
        for (patches, reset) in [
            (vec![patch.clone()], vec![]),
            (vec![removal], vec![]),
            (vec![], vec![target.clone()]),
            (vec![mouse(false), patch], vec![]),
            (vec![mouse(false)], vec![target.clone()]),
        ] {
            for preview in [true, false] {
                let error = session
                    .configuration_editor(Some(Edit {
                        revision: before.revision.clone(),
                        destination: Destination::Session,
                        patches: patches.clone(),
                        reset: reset.clone(),
                        preview,
                    }))
                    .unwrap_err();
                assert_eq!(error, expected, "{target:?}");
            }
        }
        assert_eq!(session.configuration_editor(None).unwrap(), before);
    }
    assert!(session.session_configuration.editor_overrides.is_empty());
    assert!(!dir.path().join("config.d").exists());
    assert!(screen.is_empty());
}

#[test]
fn a_session_takes_plugin_entries_but_not_the_web_app_title() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "plugins { web location=\"yinz:web\" { title \"Desk\"; }; }\n",
    )
    .unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    let snapshot = session.configuration_editor(None).unwrap();
    let plugins = path(&["plugins"]);
    let web = path(&["plugins", "web"]);
    let current = |target: &[String]| find_node(&snapshot.saved, target).unwrap().clone();
    let whole = |target: &[String], node: Node| Patch {
        reset: false,
        path: target.to_vec(),
        node: Some(node),
    };

    let mut entry = current(&web);
    entry.children.push(node("cwd", &[json!("/tmp")], vec![]));
    let mut section = current(&plugins);
    section
        .children
        .push(entry_named("mine", current(&web), "file:/mine/plugin.kdl"));
    for (patches, reset) in [
        (vec![whole(&web, entry.clone())], vec![]),
        (vec![whole(&plugins, section)], vec![]),
        (
            vec![set(&["plugins", "status-bar", "classic"], json!("true"))],
            vec![],
        ),
        (vec![], vec![web.clone()]),
        (vec![], vec![plugins]),
    ] {
        submit(&mut session, Destination::Session, patches, reset).unwrap();
    }

    let title = ["plugins", "web", "title"];
    entry
        .children
        .iter_mut()
        .find(|child| child.name == "title")
        .unwrap()
        .arguments = vec![json!("Phone")];
    let mut untitled = entry.clone();
    untitled.children.retain(|child| child.name != "title");
    for (patches, reset) in [
        (vec![set(&title, json!("Phone"))], vec![]),
        (vec![], vec![path(&title)]),
        (vec![whole(&web, entry)], vec![]),
        (vec![whole(&web, untitled)], vec![]),
    ] {
        let error = submit(&mut session, Destination::Session, patches, reset).unwrap_err();
        assert_eq!(
            error,
            "This setting can only be saved permanently; it takes effect on next session start"
        );
    }

    // The same edits are saved, and only the title waits for the next session.
    let saved = save(
        &mut session,
        vec![set(&["plugins", "web", "cwd"], json!("/tmp"))],
        vec![],
    );
    assert_eq!(saved.notice, "Saved permanently");
    let saved = save(&mut session, vec![set(&title, json!("Phone"))], vec![]);
    assert_eq!(
        saved.notice,
        "Saved permanently; startup settings take effect on next session start"
    );
    let saved = save(&mut session, vec![], vec![path(&["plugins", "web"])]);
    assert_eq!(
        saved.notice,
        "Saved permanently; startup settings take effect on next session start"
    );
    assert_eq!(find_node(&saved.saved, &web), Some(&current(&web)));
}

#[test]
fn a_plugin_file_that_is_not_there_yet_is_taken_with_a_notice() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    let there = dir.path().join("there").join("plugin.kdl");
    std::fs::create_dir(there.parent().unwrap()).unwrap();
    std::fs::write(&there, "").unwrap();
    let missing = dir.path().join("missing").join("plugin.kdl");
    let [there, missing] = [there, missing].map(|path| format!("file://{}", path.display()));
    let whole = |parts: &[&str], node: Node| Patch {
        reset: false,
        path: path(parts),
        node: Some(node),
    };
    let alias = |location: &str, options: Vec<Node>| {
        let alias = entry_named("mine", node("", &[], options), location);
        whole(&["plugins", "mine"], alias)
    };
    let hook = |plugin: &str| {
        whole(
            &["hooks", "agent_exit"],
            node("agent_exit", &[json!(plugin)], vec![]),
        )
    };
    let sizes = |plugins: &[&str]| {
        let sizes = plugins
            .iter()
            .map(|plugin| node(plugin, &[json!("80%")], vec![]));
        let sizes = node("plugin_text_sizes", &[], sizes.collect());
        whole(&["plugin_text_sizes"], sizes)
    };
    let mut check = |patch: Patch, says: bool| {
        let destination = Destination::Session;
        let written = submit(&mut session, destination, vec![patch.clone()], vec![]).unwrap();
        assert_eq!(written.notice.contains(MISSING_PLUGIN), says, "{patch:?}");
    };
    check(alias(&there, vec![]), false);
    check(alias("yinz:strider", vec![]), false);
    check(alias(&missing, vec![]), true);
    // An edit of something else does not say it again.
    check(
        alias(&missing, vec![node("size", &[json!("2")], vec![])]),
        false,
    );
    check(hook("mine"), false);
    check(hook(&there), false);
    check(hook(&missing), true);
    check(sizes(&["mine", &there]), false);
    check(sizes(&["mine", &missing]), true);
    check(sizes(&[&missing]), false);

    let mut other = alias(&missing, vec![]);
    other.path = path(&["plugins", "other"]);
    other.node.as_mut().unwrap().name = "other".into();
    let written = save(&mut session, vec![other], vec![]);
    assert_eq!(
        written.notice,
        format!("Saved permanently; {MISSING_PLUGIN}")
    );
}

/// A plugin alias like `alias`, with another name and location.
fn entry_named(name: &str, mut alias: Node, location: &str) -> Node {
    alias.name = name.into();
    alias.properties.insert("location".into(), json!(location));
    alias
}

#[test]
fn terminal_decimals_are_saved_removed_and_reset_as_submitted() {
    const FIELD: [&str; 2] = ["terminal", "font_size"];
    // The saves of this test sync many files.
    let dir = yinz_test_support::SyncedFixture::new().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "terminal { font_size 12; opacity 0.9; }\n",
    )
    .unwrap();
    let (mut session, screen) = with_clients(dir.path());
    let clients = [ClientId::new(1), ClientId::new(2)];
    let size = |snapshot: &ConfigurationSnapshot| {
        let layers: Vec<_> = [&snapshot.saved]
            .into_iter()
            .chain(snapshot.clients.values())
            .map(|nodes| find_node(nodes, &path(&FIELD)).map(|node| node.arguments.clone()))
            .collect();
        assert_eq!(layers.len(), 3);
        assert!(layers.iter().all(|layer| *layer == layers[0]), "{layers:?}");
        layers[0].clone()
    };
    for (value, points) in [(json!(13.3), 13.3_f32), (json!(14), 14.0)] {
        // The main file has 12, which a removal hides and a reset brings back.
        for (patches, reset, shown, loaded, managed) in [
            (
                vec![set(&FIELD, value.clone())],
                vec![],
                Some(value),
                Some(points),
                true,
            ),
            (vec![remove(&FIELD)], vec![], None, None, true),
            (
                vec![],
                vec![path(&FIELD)],
                Some(json!(12)),
                Some(12.0),
                false,
            ),
        ] {
            let saved = save(&mut session, patches, reset);
            assert_eq!(size(&saved), shown.map(|value| vec![value]));
            assert_eq!(saved.managed.contains(&path(&FIELD)), managed);
            assert_eq!(
                saved.notice,
                "Saved permanently; open Yinz windows on the session's computer update now"
            );
            let terminal = load_saved(dir.path()).terminal;
            assert_eq!(terminal.font_size, loaded);
            assert_eq!(terminal.opacity, Some(0.9));
            assert_eq!(reconfigured_clients(&screen), clients);
        }
    }
}

#[test]
fn an_edited_group_names_each_timing_once_and_reconfigures_once() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    std::fs::write(&main, "mouse_mode true\n").unwrap();
    let (mut session, screen) = with_clients(dir.path());
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(dir.path().into()),
        search: Default::default(),
    };
    let view = || dirs.observe(Some(&main)).unwrap().resolved;
    let state = &mut session.session_configuration;
    state.initialize_config(view(), dirs.clone(), Some(&main));
    let clients = [ClientId::new(1), ClientId::new(2)];
    for client in clients {
        state.set_client_runtime_configuration(client, view());
    }
    let terminal = Patch {
        reset: false,
        path: path(&["terminal"]),
        node: Some(node(
            "terminal",
            &[],
            vec![
                node("cell_width", &[json!(1.1)], vec![]),
                node("line_height", &[json!(1.2)], vec![]),
                node("startup_mode", &[json!("maximized")], vec![]),
            ],
        )),
    };
    let web = set(&["web", "port"], json!(8000));
    let saved = save(&mut session, vec![terminal, web], vec![]);
    assert_eq!(
        saved.notice,
        "Saved permanently; startup settings take effect on next session start; \
         open Yinz windows on the session's computer update now; \
         window startup settings apply to windows opened later"
    );
    assert_eq!(reconfigured_clients(&screen), clients);
    // The watcher then reports the same files, which no client has to hear about again.
    deliver(&mut session, view());
    assert_eq!(reconfigured_clients(&screen), []);

    let runner = set(&["plugin_runners", "demo"], json!("program"));
    let saved = save(&mut session, vec![runner], vec![]);
    assert_eq!(
        saved.notice,
        "Saved permanently; plugins started from now on use the saved runners"
    );
    assert_eq!(reconfigured_clients(&screen), []);
    deliver(&mut session, view());
    assert_eq!(reconfigured_clients(&screen), []);
}

#[test]
fn managed_paths_appear_with_a_save_and_disappear_with_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true\n").unwrap();
    let (mut session, _screen) = with_clients(dir.path());
    assert!(session
        .inspect_configuration(None)
        .unwrap()
        .managed
        .is_empty());

    // A session edit saves nothing.
    let edited = submit(
        &mut session,
        Destination::Session,
        vec![frames(false)],
        vec![],
    )
    .unwrap();
    assert!(edited.managed.is_empty());

    let port = path(&["web", "port"]);
    let runner = path(&["plugin_runners", "demo"]);
    let saved = save(
        &mut session,
        vec![
            frames(false),
            remove(&["mouse_mode"]),
            set(&["web", "port"], json!(8000)),
            set(&["plugin_runners", "demo"], json!("program")),
        ],
        vec![],
    );
    let mut managed = saved.managed.clone();
    managed.sort();
    let frames_path = path(&["pane_frames"]);
    let mouse_path = path(&["mouse_mode"]);
    assert_eq!(
        managed,
        [
            mouse_path.clone(),
            frames_path.clone(),
            runner.clone(),
            port.clone()
        ]
    );
    let wire = serde_json::to_value(&saved).unwrap();
    assert_eq!(wire["managed"], json!(saved.managed));
    assert_eq!(
        wire.as_object()
            .unwrap()
            .keys()
            .next_back()
            .map(String::as_str),
        Some("managed")
    );
    let inspected = session.inspect_configuration(None).unwrap();
    assert_eq!(inspected.managed, saved.managed);

    let saved = save(&mut session, vec![], vec![mouse_path, port]);
    let mut managed = saved.managed;
    managed.sort();
    assert_eq!(managed, [frames_path.clone(), runner.clone()]);
    let saved = save(&mut session, vec![], vec![frames_path, runner]);
    assert!(saved.managed.is_empty());
}

/// A session whose watcher baseline is known, with a runner that only a runtime edit defined.
struct RunnerSession {
    dir: tempfile::TempDir,
    main: PathBuf,
    dirs: ConfigWatchDirs,
    session: SessionMetaData,
    screen: channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
    plugin: channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
}

impl RunnerSession {
    const CLIENT: ClientId = ClientId::new(1);

    fn new(source: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("config.kdl");
        std::fs::write(&main, source).unwrap();
        let dirs = ConfigWatchDirs::Session {
            config_dir: Some(dir.path().into()),
            search: Default::default(),
        };
        let (mut session, screen) = session(dir.path());
        let (sender, plugin) = channels::unbounded();
        session.senders.to_plugin = Some(SenderWithContext::new(sender));
        session.config_file_path = Some(main.clone());
        let config = dirs.observe(Some(&main)).unwrap().resolved;
        let state = &mut session.session_configuration;
        state
            .initialize_config(config.clone(), dirs.clone(), Some(&main))
            .unwrap();
        state.set_client_runtime_configuration(Self::CLIENT, config);
        state
            .reconfigure_runtime_config(
                &Self::CLIENT,
                "plugin_runners { runtime \"R\"; }".into(),
                Some(&main),
                Some(dir.path()),
                &Default::default(),
            )
            .unwrap();
        session.publish_runners().unwrap();
        let this = Self {
            dir,
            main,
            dirs,
            session,
            screen,
            plugin,
        };
        assert_eq!(this.published().len(), 1);
        this
    }

    fn view(&self) -> Config {
        self.dirs.observe(Some(&self.main)).unwrap().resolved
    }

    /// The runner tables sent to the plugin host since the last call.
    fn published(&self) -> Vec<PluginRunners> {
        self.plugin
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::ReplacePluginRunners(runners) => Some(runners),
                _ => None,
            })
            .collect()
    }

    /// The live table as `name=program args env`, after checking that every view of it agrees.
    fn live(&self) -> Vec<String> {
        let state = &self.session.session_configuration;
        assert_eq!(state.enqueued_runners, state.runners);
        for client in [Self::CLIENT, ClientId::NONE] {
            let config = state.get_client_configuration(&client);
            assert_eq!(config.plugin_runners, state.runners);
        }
        assert_eq!(
            state.saved_config.plugin_runners,
            self.view().plugin_runners
        );
        state
            .runners
            .iter()
            .map(|(name, runner)| {
                let env: Vec<_> = runner.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
                let mut words = vec![format!("{name}={}", runner.program)];
                words.extend(runner.args.clone());
                words.extend(env);
                words.join(" ")
            })
            .collect()
    }
}

fn runner(name: &str, words: &[&str], env: &[(&str, &str)]) -> Patch {
    let words: Vec<_> = words.iter().map(|word| json!(word)).collect();
    let env = env
        .iter()
        .map(|(name, value)| node(name, &[json!(value)], vec![]))
        .collect();
    Patch {
        reset: false,
        path: path(&["plugin_runners", name]),
        node: Some(node(name, &words, vec![node("env", &[], env)])),
    }
}

/// Patches, resets and the live table they lead to.
type RunnerEdit<'a> = (Vec<Patch>, Vec<Vec<String>>, &'a [&'a str]);

/// Save each edit and compare the live table, `runtime=R` being the runtime definition.
fn check_runner_saves(f: &mut RunnerSession, edits: Vec<RunnerEdit>, watched: bool) {
    for (patches, reset, expected) in edits {
        let saved = save(&mut f.session, patches, reset);
        assert_eq!(f.live(), expected);
        let runners = f.session.session_configuration.runners.clone();
        assert_eq!(f.published(), [runners], "{expected:?}");
        let shown = find_node(&saved.clients["1"], &path(&["plugin_runners"])).unwrap();
        assert_eq!(shown.children.len(), expected.len(), "{expected:?}");
        if watched {
            let view = f.view();
            deliver(&mut f.session, view);
            assert_eq!(f.live(), expected, "after the watcher");
            assert!(f.published().is_empty(), "{expected:?}");
        }
        assert_eq!(reconfigured_clients(&f.screen), [], "{expected:?}");
    }
}

const RUNNERS_SOURCE: &str = "plugin_runners { demo \"A\"; other \"O\"; }";

#[test]
fn plugin_runners_editor_saves_reach_the_session_and_keep_runtime_definitions() {
    let mut f = RunnerSession::new(RUNNERS_SOURCE);
    assert_eq!(f.live(), ["demo=A", "other=O", "runtime=R"]);
    let edits: Vec<RunnerEdit> = vec![
        (
            vec![runner("demo", &["B", "--flag"], &[("LEVEL", "1")])],
            vec![],
            &["demo=B --flag LEVEL=1", "other=O", "runtime=R"],
        ),
        (
            vec![
                set(&["plugin_runners", "demo", "env", "LEVEL"], json!("2")),
                runner("web", &["W"], &[]),
                remove(&["plugin_runners", "other"]),
            ],
            vec![],
            &["demo=B --flag LEVEL=2", "runtime=R", "web=W"],
        ),
        (
            vec![],
            vec![
                path(&["plugin_runners", "demo"]),
                path(&["plugin_runners", "other"]),
            ],
            &["demo=A", "other=O", "runtime=R", "web=W"],
        ),
        // A saved definition replaces the runtime one of the same name.
        (
            vec![runner("runtime", &["S"], &[])],
            vec![],
            &["demo=A", "other=O", "runtime=S", "web=W"],
        ),
    ];
    check_runner_saves(&mut f, edits, true);
}

#[test]
fn plugin_runners_editor_saves_keep_runtime_definitions_without_a_settings_baseline() {
    let mut f = RunnerSession::new(RUNNERS_SOURCE);
    let state = &mut f.session.session_configuration;
    let view = state.disk_view.take().unwrap();
    state.runner_only_baseline = Some(view.plugin_runners);
    let edits: Vec<RunnerEdit> = vec![
        (
            vec![runner("demo", &["B"], &[])],
            vec![],
            &["demo=B", "other=O", "runtime=R"],
        ),
        (
            vec![],
            vec![path(&["plugin_runners", "demo"])],
            &["demo=A", "other=O", "runtime=R"],
        ),
    ];
    check_runner_saves(&mut f, edits, false);
}

#[test]
fn plugin_runners_editor_saves_part_of_a_runner_that_a_client_base_lacks() {
    let mut f = RunnerSession::new("plugin_runners { demo \"A\"; }");
    std::fs::write(&f.main, "plugin_runners { demo \"A\"; late \"L\"; }").unwrap();
    let view = f.view();
    deliver(&mut f.session, view);
    assert_eq!(f.live(), ["demo=A", "late=L"]);
    let state = &f.session.session_configuration;
    let base = &state.runtime_config[&RunnerSession::CLIENT].plugin_runners;
    assert!(!base.contains_key("late"), "{base:?}");

    let level = set(&["plugin_runners", "late", "env", "LEVEL"], json!("1"));
    save(&mut f.session, vec![level], vec![]);
    assert_eq!(f.live(), ["demo=A", "late=L LEVEL=1"]);

    // A runtime definition changes the revision, so an older draft cannot replace it unseen.
    let revision = |f: &RunnerSession| f.session.inspect_configuration(None).unwrap().revision;
    let before = revision(&f);
    f.session
        .session_configuration
        .reconfigure_runtime_config(
            &RunnerSession::CLIENT,
            "plugin_runners { late \"R\"; }".into(),
            Some(&f.main),
            Some(f.dir.path()),
            &Default::default(),
        )
        .unwrap();
    assert_ne!(revision(&f), before);
}

#[test]
fn a_saved_terminal_edit_makes_open_windows_read_their_settings_again() {
    use yinz_ipc::ipc::ServerToClientMsg;
    // There is no main configuration file, so the watcher is not looking at config.d yet.
    let dir = tempfile::tempdir().unwrap();
    let (session, _screen) = with_clients(dir.path());
    let session = Arc::new(RwLock::new(Some(session)));
    let mut state = SessionState::new();
    for id in [1, 2] {
        state.clients.insert(ClientId::new(id));
        state.interactive_clients.insert(ClientId::new(id));
    }
    let state = Arc::new(RwLock::new(state));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn crate::os_input_output::ServerOsApi> = Box::new(capture.clone());
    let mut told = |destination, patches: Vec<Patch>, reset: Vec<Vec<String>>, preview| {
        let mut request = |edit| {
            let (reply, answer) = channels::bounded(1);
            crate::edit_configuration(edit, None, reply, &mut os, &state, &session).unwrap();
            answer.try_recv().unwrap()
        };
        let revision = request(None).unwrap().revision;
        let result = request(Some(Edit {
            revision,
            destination,
            patches,
            reset,
            preview,
        }));
        let messages = std::mem::take(&mut *capture.server_to_client_messages.lock());
        let told = !messages.is_empty();
        if told {
            for id in [1, 2] {
                assert_eq!(
                    messages[&ClientId::new(id)],
                    [ServerToClientMsg::ConfigFileUpdated]
                );
            }
        }
        (result.is_ok(), told)
    };
    let size = || set(&["terminal", "font_size"], json!(13.3));
    let field = || path(&["terminal", "font_size"]);
    use Destination::{Permanent, Session};
    assert_eq!(told(Permanent, vec![size()], vec![], true), (true, false));
    assert_eq!(told(Session, vec![size()], vec![], false), (false, false));
    assert_eq!(
        told(Session, vec![mouse(false)], vec![], false),
        (true, false)
    );
    assert_eq!(
        told(Permanent, vec![mouse(false)], vec![], false),
        (true, false)
    );
    let wrong = set(&["terminal", "font_size"], json!("large"));
    assert_eq!(told(Permanent, vec![wrong], vec![], false), (false, false));

    let window = || {
        let search = yinz_runtime::ConfigSearch::empty();
        Config::load_checked(None, Some(dir.path()), false, &search)
            .unwrap()
            .terminal
            .font_size
    };
    assert_eq!(window(), None);
    assert_eq!(told(Permanent, vec![size()], vec![], false), (true, true));
    assert_eq!(window(), Some(13.3));
    assert_eq!(told(Permanent, vec![], vec![field()], false), (true, true));
    assert_eq!(window(), None);
    for (name, value) in [
        ("screensaver", json!(false)),
        ("screensaver_idle_timeout", json!(90)),
    ] {
        let edit = set(&[name], value);
        assert_eq!(
            told(Session, vec![edit.clone()], vec![], false),
            (false, false)
        );
        assert_eq!(told(Permanent, vec![edit], vec![], false), (true, true));
        assert_eq!(
            told(Permanent, vec![], vec![path(&[name])], false),
            (true, true)
        );
    }
    assert!(!dir.path().join("config.kdl").exists());
}

#[test]
fn a_reload_that_skips_a_theme_file_keeps_the_other_session_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let theme = dir.path().join("themes/mine.kdl");
    std::fs::create_dir(theme.parent().unwrap()).unwrap();
    let valid = "themes { mine { fg 1; bg 2; red 3; green 4; yellow 5; blue 6; magenta 7; orange 8; cyan 9; black 10; white 11; }; }";
    std::fs::write(&theme, valid).unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true").unwrap();
    let (mut session, _screen) = session(dir.path());
    let loaded = loaded_theme_config(dir.path());
    let state = &mut session.session_configuration;
    state.set_saved_configuration(loaded.clone());
    state.set_client_runtime_configuration(ClientId::new(1), loaded);
    let leaf = |value: u8| Patch {
        reset: false,
        path: ["themes", "mine", "text_unselected", "base"]
            .map(String::from)
            .to_vec(),
        node: Some(yinz_types::configuration::Node {
            name: "base".into(),
            arguments: vec![json!(value)],
            properties: Default::default(),
            children: vec![],
        }),
    };
    submit(
        &mut session,
        Destination::Session,
        vec![leaf(7), mouse(false)],
        vec![],
    )
    .unwrap();
    std::fs::write(&theme, "themes {\n    mine {\n").unwrap();
    let state = &mut session.session_configuration;
    state.reload_saved_config(loaded_theme_config(dir.path()));
    let client = state.get_client_configuration(&ClientId::new(1));
    assert!(client.themes.get_theme("mine").is_none());
    assert_eq!(client.options.mouse_mode, Some(false));

    // A new edit of the broken theme is refused with its file, for either destination.
    for destination in [Destination::Session, Destination::Permanent] {
        let error = submit(&mut session, destination, vec![leaf(8)], vec![]).unwrap_err();
        assert!(error.contains(theme.to_str().unwrap()), "{error}");
    }
    let error = session
        .session_configuration
        .reconfigure_runtime_config(
            &ClientId::new(1),
            r#"configuration_edits { set "themes" "mine" "text_unselected" "base" { base 8; }; }"#
                .into(),
            None,
            Some(dir.path()),
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(theme.to_str().unwrap()),
        "{error:#}"
    );

    std::fs::write(&theme, valid).unwrap();
    let state = &mut session.session_configuration;
    state.reload_saved_config(loaded_theme_config(dir.path()));
    let client = state.get_client_configuration(&ClientId::new(1));
    assert_eq!(
        client
            .themes
            .get_theme("mine")
            .unwrap()
            .palette
            .text_unselected
            .base,
        yinz_types::data::PaletteColor::EightBit(7)
    );
}
