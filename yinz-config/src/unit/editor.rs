use super::*;
use serde_json::json;

#[test]
fn unknown_settings_suggest_only_close_top_level_names() {
    let document = r#"
        mouse_mode true
        ui { nested_typo true; }
        configuration_edits {}
        mouse_mod false
        pane_frame false
        keybind {}
        totally_made_up {}
        mouse_mod true
    "#
    .parse()
    .unwrap();
    assert_eq!(
        unknown_settings(&document),
        [
            r#""mouse_mod" (did you mean "mouse_mode"?)"#,
            r#""pane_frame" (did you mean "pane_frames"?)"#,
            r#""keybind" (did you mean "keybinds"?)"#,
            r#""totally_made_up""#,
        ]
    );
}

#[test]
fn the_default_config_asset_has_no_unknown_settings() {
    let text = std::str::from_utf8(crate::assets::DEFAULT_CONFIG).unwrap();
    assert_eq!(
        unknown_settings(&text.parse().unwrap()),
        Vec::<String>::new()
    );
}

fn patch(path: &[&str], value: Value) -> Patch {
    Patch {
        reset: false,
        path: path.iter().map(|s| (*s).into()).collect(),
        node: Some(Node {
            name: path.last().unwrap().to_string(),
            arguments: vec![value],
            properties: Default::default(),
            children: vec![],
        }),
    }
}

#[test]
fn ambiguous_collection_edits_leave_repeated_entries_unchanged() {
    let entry = patch(&["separator"], json!(true)).node.unwrap();
    let mut nodes = vec![Node {
        name: "context_menu".into(),
        arguments: vec![],
        properties: Default::default(),
        children: vec![entry.clone(), entry],
    }];
    let original = nodes.clone();
    for replacement in [
        None,
        Some(patch(&["separator"], json!(false)).node.unwrap()),
    ] {
        let edit = Patch {
            reset: false,
            path: vec!["context_menu".into(), "separator".into()],
            node: replacement,
        };
        assert_eq!(
            patch_document(&mut nodes, &edit).unwrap_err(),
            "Edit the ordered parent collection instead"
        );
        assert_eq!(nodes, original);
    }
}

fn alias_config(entries: &str) -> Config {
    Config::from_kdl(&format!("plugins {{ {entries} }}"), None).unwrap()
}

fn remove_alias(key: &str) -> Patch {
    Patch {
        path: vec!["plugins".into(), key.into()],
        node: None,
        reset: false,
    }
}

#[test]
fn plugin_alias_identity_control() {
    let ordinary = alias_config(r#"custom location="yinz:strider";"#);
    let nodes = document(&ordinary).unwrap();
    let custom = find_node(&nodes, &["plugins".into(), "custom".into()]).unwrap();
    assert_eq!(node_key(custom), "custom");

    for name in ["bind", "unbind"] {
        let key = format!("{name}:[]");
        let remove = remove_alias(&key);
        let bare = format!(r#"{name} location="yinz:strider";"#);
        let quoted = format!(r#""{key}" location="yinz:configuration";"#);
        let nodes = document(&alias_config(&bare)).unwrap();
        let alias = find_node(&nodes, &remove.path).unwrap();
        assert_eq!(alias.name, name);
        assert!(alias.arguments.is_empty());
        assert_eq!(node_key(alias), key);
        assert!(find_node(&nodes, &["plugins".into(), name.into()]).is_none());

        let literal = alias_config(&quoted);
        let nodes = document(&literal).unwrap();
        let alias = find_node(&nodes, &remove.path).unwrap();
        assert_eq!(alias.name, key);
        assert_eq!(node_key(alias), key);
        let removed = apply(&literal, std::slice::from_ref(&remove)).unwrap();
        assert!(!removed.plugins.aliases.contains_key(&key));

        let both = alias_config(&format!("{bare} {quoted}"));
        assert_ne!(
            both.plugins.aliases[name].location,
            both.plugins.aliases[&key].location
        );
        let original = document(&both).unwrap();
        for edit in [
            remove,
            patch(&["plugins", &key, "location"], json!("yinz:strider")),
        ] {
            let mut nodes = original.clone();
            assert_eq!(
                patch_document(&mut nodes, &edit).unwrap_err(),
                "Edit the ordered parent collection instead"
            );
            assert_eq!(nodes, original);
            assert!(apply(&both, &[edit]).is_err());
        }
    }
}

#[test]
fn plugin_alias_replay_control() {
    for name in ["bind", "unbind"] {
        let base = Config::default();
        let unrelated = patch(&["plugins", "custom", "location"], json!("yinz:strider"));
        let custom = r#"custom location="yinz:strider";"#;
        let write = |arg: &str, location: &str| Patch {
            path: vec!["plugins".into(), format!(r#"{name}:["{arg}"]"#)],
            node: Some(Node {
                name: name.into(),
                arguments: vec![json!(arg)],
                properties: [("location".into(), json!(location))].into(),
                children: vec![],
            }),
            reset: false,
        };
        // The editor distinguishes the arguments until KDL collapses the literal names.
        let a = write("a", "yinz:strider");
        let b = write("b", "yinz:configuration");
        for (first, last, winner) in [
            (a.clone(), b.clone(), "yinz:configuration"),
            (b, a, "yinz:strider"),
        ] {
            let result = apply(&base, &[first, unrelated.clone(), last]).unwrap();
            let expected = alias_config(&format!(r#"{name} location="{winner}"; {custom}"#));
            assert_eq!(result.plugins.aliases, expected.plugins.aliases);
        }

        let create = patch(&["plugins", name, "location"], json!("yinz:configuration"));
        let created = apply(&base, std::slice::from_ref(&create)).unwrap();
        let expected = alias_config(&format!(r#"{name} location="yinz:configuration";"#));
        assert_eq!(created.plugins.aliases, expected.plugins.aliases);
        let remove = remove_alias(&format!("{name}:[]"));
        let result = apply(&base, &[create, unrelated, remove]).unwrap();
        assert_eq!(result.plugins.aliases, alias_config(custom).plugins.aliases);
    }
}

#[test]
fn numeric_boundaries_and_whitespace_are_validated_by_kdl() {
    for value in [-1, 101] {
        assert!(apply(
            &Config::default(),
            &[patch(&["background_opacity"], json!(value))]
        )
        .is_err());
    }
    assert!(apply(
        &Config::default(),
        &[patch(&["serialization_interval"], json!(0))]
    )
    .is_err());
    let config = apply(
        &Config::default(),
        &[patch(&["word_separators"], json!(" \t"))],
    )
    .unwrap();
    assert_eq!(config.options.word_separators.as_deref(), Some(" \t"));
    let empty = apply(&config, &[patch(&["word_separators"], json!(""))]).unwrap();
    assert_eq!(empty.options.word_separators.as_deref(), Some(""));
    let unset = apply(
        &config,
        &[Patch {
            reset: false,
            path: vec!["word_separators".into()],
            node: None,
        }],
    )
    .unwrap();
    assert_eq!(unset.options.word_separators, None);
}

#[test]
fn removals_and_targeted_edits_survive_reload() {
    let base = Config::from_kdl("env {\n A \"secret\"\n B \"keep\"\n}\n", None).unwrap();
    let edits = vec![Patch {
        reset: false,
        path: vec!["env".into(), "A".into()],
        node: None,
    }];
    let fragment = patches_to_kdl(&edits).unwrap().to_string();
    let changed = Config::from_kdl(&fragment, Some(base.clone())).unwrap();
    let nodes = document(&changed).unwrap();
    let env = nodes.iter().find(|n| n.name == "env").unwrap();
    assert_eq!(env.children.len(), 1);
    assert_eq!(env.children[0].name, "B");
    let mut managed: KdlDocument = fragment.parse().unwrap();
    crate::config::merge_kdl_fragment(
        &mut managed,
        &"configuration_edits { reset \"env\" \"A\"; }"
            .parse()
            .unwrap(),
    );
    assert_eq!(
        Config::from_kdl(&managed.to_string(), Some(base.clone())).unwrap(),
        base
    );
}

#[test]
fn disk_preview_preserves_other_layers_and_reports_precedence() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("config.d")).unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true\n").unwrap();
    std::fs::write(dir.path().join("config.d/z-last.kdl"), "mouse_mode true\n").unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (fragment, config, underlay) = disk
        .preview(&[patch(&["mouse_mode"], json!(false))], &[])
        .unwrap();
    assert_eq!(config.options.mouse_mode, Some(true));
    Config::try_write_editor_fragment(&disk.overlay, &fragment, underlay, || Err("stale".into()))
        .unwrap_err();
    assert!(!disk
        .overlay
        .join(crate::config::MANAGED_CONFIG_FILE_NAME)
        .exists());
}

#[test]
fn action_catalog_covers_parser_spellings() {
    let parser = include_str!("../kdl/action.rs")
        .split("pub fn from_kdl")
        .nth(1)
        .unwrap();
    let mut names: Vec<_> = parser
        .lines()
        .filter_map(|line| {
            let line = line.strip_prefix("        ")?;
            let line = line.strip_prefix("| ").unwrap_or(line);
            line.starts_with('"').then_some(line)
        })
        .flat_map(|line| {
            line.split(" | ").filter_map(|alternative| {
                alternative
                    .strip_prefix('"')
                    .map(|name| name.split('"').next().unwrap())
            })
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut catalog = ACTION_NAMES.to_vec();
    catalog.sort_unstable();
    catalog.dedup();
    let retired = "ArrangePanesByProject";
    assert!(names.contains(&retired));
    assert!(!catalog.contains(&retired));
    names.retain(|name| *name != retired);
    assert_eq!(names, catalog);
}

#[test]
fn binding_edits_do_not_capture_other_bindings() {
    let base = Config::from_kdl("keybinds clear-defaults=true { normal { bind \"Ctrl a\" { Quit; }; bind \"Ctrl b\" { NoOp; }; }; }", None).unwrap();
    let mut bind = document(&base)
        .unwrap()
        .into_iter()
        .find(|n| n.name == "keybinds")
        .unwrap()
        .children[0]
        .children[0]
        .clone();
    bind.children[0].name = "Copy".into();
    let edit = Patch {
        reset: false,
        path: vec!["keybinds".into(), "normal".into(), node_key(&bind)],
        node: Some(bind),
    };
    let changed = apply(&base, std::slice::from_ref(&edit)).unwrap();
    let serialized = patches_to_kdl(&[edit]).unwrap().to_string();
    assert!(!serialized.contains("Ctrl b"));
    assert_eq!(Config::from_kdl(&serialized, Some(base)).unwrap(), changed);
}

#[test]
fn reset_nested_override_reveals_underlying_config_and_preserves_siblings() {
    let base = Config::from_kdl("env { A \"configured\"; B \"original\"; }", None).unwrap();
    let whole = Patch {
        reset: false,
        path: vec!["env".into()],
        node: Some(Node {
            name: "env".into(),
            arguments: vec![],
            properties: Default::default(),
            children: vec![
                patch(&["A"], json!("temporary")).node.unwrap(),
                patch(&["B"], json!("temporary-b")).node.unwrap(),
            ],
        }),
    };
    let reset = Patch {
        reset: true,
        path: vec!["env".into(), "A".into()],
        node: None,
    };
    let changed = apply(&base, &[whole.clone(), reset.clone()]).unwrap();
    let nodes = document(&changed).unwrap();
    assert_eq!(
        find_node(&nodes, &reset.path).unwrap().arguments,
        vec![json!("configured")]
    );
    assert_eq!(
        find_node(&nodes, &["env".into(), "B".into()])
            .unwrap()
            .arguments,
        vec![json!("temporary-b")]
    );
    let mut managed: KdlDocument = patches_to_kdl(&[whole])
        .unwrap()
        .to_string()
        .parse()
        .unwrap();
    crate::config::merge_kdl_fragment(
        &mut managed,
        &patches_to_kdl(&[reset])
            .unwrap()
            .to_string()
            .parse()
            .unwrap(),
    );
    assert_eq!(
        Config::from_kdl(&managed.to_string(), Some(base)).unwrap(),
        changed
    );
    let mut legacy: KdlDocument = "mouse_mode false\nenv { A \"managed\"; B \"keep\"; }"
        .parse()
        .unwrap();
    crate::config::merge_kdl_fragment(
        &mut legacy,
        &"configuration_edits { reset \"mouse_mode\"; reset \"env\" \"A\"; }"
            .parse()
            .unwrap(),
    );
    assert!(legacy.get("mouse_mode").is_none());
    assert!(legacy
        .get("env")
        .unwrap()
        .children()
        .unwrap()
        .get("A")
        .is_none());
}

#[test]
fn edits_to_multiple_options_accumulate_and_theme_edits_survive_theme_loading() {
    let changed = apply(
        &Config::default(),
        &[
            patch(&["mouse_mode"], json!(false)),
            patch(&["pane_frames"], json!(false)),
        ],
    )
    .unwrap();
    assert_eq!(changed.options.mouse_mode, Some(false));
    assert_eq!(changed.options.pane_frames, Some(false));
    let mut base = Config::default();
    base.themes.insert(
        "default".into(),
        crate::theme::Theme {
            palette: Default::default(),
            terminal: None,
            sourced_from_external_file: true,
        },
    );
    let mut changed = apply(
        &base,
        &[patch(
            &["themes", "default", "text_unselected", "base"],
            json!(7),
        )],
    )
    .unwrap();
    crate::config::apply_themes(
        &mut changed,
        None,
        None,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(
        changed
            .themes
            .get_theme("default")
            .unwrap()
            .palette
            .text_unselected
            .base,
        yinz_types::data::PaletteColor::EightBit(7)
    );
}

#[test]
fn effective_values_use_the_same_defaults_as_the_screen() {
    let document = effective_document(&Config::default()).unwrap();
    assert_eq!(
        find_node(&document, &["pane_animations".into()])
            .unwrap()
            .arguments,
        [json!(true)]
    );
    assert_eq!(
        find_node(&document, &["agent_pane_min_columns".into()])
            .unwrap()
            .arguments,
        [json!(80)]
    );
    assert_eq!(
        find_node(&document, &["focus_follows_mouse".into()])
            .unwrap()
            .arguments,
        [json!(false)]
    );
}

#[test]
fn theme_discovery_defers_color_fields_until_a_theme_is_opened() {
    let mut config = Config::default();
    for name in ["first", "second"] {
        config.themes.insert(
            name.into(),
            crate::theme::Theme {
                palette: Default::default(),
                terminal: None,
                sourced_from_external_file: true,
            },
        );
    }
    let summary = inspection_document(&config, None, false).unwrap();
    let option = vec!["focus_follows_mouse".to_owned()];
    assert_eq!(
        nodes_at(&config, std::slice::from_ref(&option)).unwrap(),
        summary
    );
    // A batch can reach a theme after other settings. Its colors must survive readback.
    let mixed = nodes_at(&config, &[option, vec!["themes".into(), "second".into()]]).unwrap();
    assert_eq!(mixed, document(&config).unwrap());
    let names = find_node(&summary, &["themes".into()]).unwrap();
    assert_eq!(names.children.len(), 2);
    assert!(names.children.iter().all(|node| node.children.is_empty()));
    let detail = inspection_document(&config, Some("second"), false).unwrap();
    assert!(find_node(&detail, &["themes".into(), "first".into()])
        .unwrap()
        .children
        .is_empty());
    assert!(!find_node(&detail, &["themes".into(), "second".into()])
        .unwrap()
        .children
        .is_empty());
}

#[test]
fn directory_theme_edits_reload_and_preview_reports_directory_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let themes_dir = dir.path().join("themes");
    std::fs::create_dir(&themes_dir).unwrap();
    let mut definition = Config::default();
    definition.themes.insert(
        "custom".into(),
        crate::theme::Theme {
            palette: Default::default(),
            terminal: None,
            sourced_from_external_file: false,
        },
    );
    std::fs::write(
        themes_dir.join("custom.kdl"),
        definition.to_string(false).unwrap(),
    )
    .unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (fragment, preview, underlay) = disk
        .preview(
            &[patch(
                &["themes", "custom", "text_unselected", "base"],
                json!(7),
            )],
            &[],
        )
        .unwrap();
    Config::try_write_editor_fragment(&disk.overlay, &fragment, underlay, || Ok(())).unwrap();
    let mut loaded = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(
        loaded
            .themes
            .get_theme("custom")
            .unwrap()
            .palette
            .text_unselected
            .base,
        yinz_types::data::PaletteColor::EightBit(7)
    );
    crate::config::apply_themes(
        &mut loaded,
        None,
        Some(dir.path().into()),
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(loaded.themes, preview.themes);
    Config::write_managed_fragment(&disk.overlay, "mouse_mode false").unwrap();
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
}

#[test]
fn overlay_validation_uses_the_selected_base_and_preceding_theme_definitions() {
    for source in ["base", "explicit", "overlay", "directory"] {
        let dir = tempfile::tempdir().unwrap();
        let overlay = dir.path().join("config.d");
        std::fs::create_dir(&overlay).unwrap();
        let explicit = dir.path().join("selected.kdl");
        let name = "custom";
        let mut definition = Config::default();
        definition.themes.insert(
            name.into(),
            crate::theme::Theme {
                palette: Default::default(),
                terminal: None,
                sourced_from_external_file: false,
            },
        );
        let fragment = patches_to_kdl(&[patch(
            &["themes", name, "text_unselected", "base"],
            json!(7),
        )])
        .unwrap()
        .to_string();
        // Create the edit first: validation must sort filenames, not use directory order.
        std::fs::write(overlay.join("20-edit.kdl"), &fragment).unwrap();
        let path = match source {
            "base" => Some(dir.path().join("config.kdl")),
            "explicit" => Some(explicit.clone()),
            "overlay" => Some(overlay.join("10-theme.kdl")),
            "directory" => {
                std::fs::create_dir(dir.path().join("themes")).unwrap();
                Some(dir.path().join("themes/custom.kdl"))
            },
            _ => None,
        };
        if let Some(path) = path {
            std::fs::write(path, definition.to_string(false).unwrap()).unwrap();
        }
        let config_path = (source == "explicit").then_some(explicit.as_path());
        Config::validate_plugin_overlays(
            config_path,
            Some(dir.path()),
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap_or_else(|error| panic!("{source}: {error}"));
        let loaded = Config::load(
            config_path,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(
            loaded
                .themes
                .get_theme(name)
                .unwrap()
                .palette
                .text_unselected
                .base,
            yinz_types::data::PaletteColor::EightBit(7)
        );
        for malformed in [
            "mouse_mode 1",
            "configuration_edits {",
            "plugins { bad repo=1; }",
        ] {
            std::fs::write(overlay.join("30-broken.kdl"), malformed).unwrap();
            assert!(Config::validate_plugin_overlays(
                config_path,
                Some(dir.path()),
                &yinz_runtime::ConfigSearch::empty()
            )
            .is_err());
        }
        if source == "overlay" {
            std::fs::remove_file(overlay.join("30-broken.kdl")).unwrap();
            std::fs::rename(overlay.join("10-theme.kdl"), overlay.join("30-theme.kdl")).unwrap();
            assert!(Config::validate_plugin_overlays(
                config_path,
                Some(dir.path()),
                &yinz_runtime::ConfigSearch::empty()
            )
            .is_err());
        }
    }
}

#[test]
fn legacy_writes_supersede_matching_edits_and_keep_other_managed_entries() {
    let mut managed: KdlDocument = r#"configuration_edits {
        set "mouse_mode" { mouse_mode true; }
        set "env" { env { A "old"; B "keep"; }; }
        set "env" "A" { A "override"; }
    }"#
    .parse()
    .unwrap();
    crate::config::merge_kdl_fragment(
        &mut managed,
        &r#"mouse_mode false
env { A "latest"; }
"#
        .parse()
        .unwrap(),
    );
    let config = Config::from_kdl(&managed.to_string(), None).unwrap();
    assert_eq!(config.options.mouse_mode, Some(false));
    assert_eq!(
        config.env.inner().get("A").map(String::as_str),
        Some("latest")
    );
    assert_eq!(
        config.env.inner().get("B").map(String::as_str),
        Some("keep")
    );
}

#[test]
fn disk_revisions_include_theme_file_contents() {
    let dir = tempfile::tempdir().unwrap();
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    std::fs::write(themes.join("custom.kdl"), "themes {}\n").unwrap();
    let before = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    std::fs::write(themes.join("custom.kdl"), "themes {}\n// changed\n").unwrap();
    let after = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    assert_ne!(before, after);
}

#[test]
fn editor_binding_paths_survive_becoming_shared() {
    let base = Config::from_kdl(
        "keybinds clear-defaults=true { normal { bind \"Ctrl a\" { Quit; }; }; locked { bind \"Ctrl a\" { Copy; }; }; }",
        None,
    ).unwrap();
    let path = vec![
        "keybinds".into(),
        "normal".into(),
        "bind:[\"Ctrl a\"]".into(),
    ];
    let mut binding = find_node(&document(&base).unwrap(), &path).unwrap().clone();
    binding.children[0].name = "Copy".into();
    let edit = Patch {
        path: path.clone(),
        node: Some(binding.clone()),
        reset: false,
    };
    let changed = apply(&base, std::slice::from_ref(&edit)).unwrap();
    let nodes = document(&changed).unwrap();
    assert_eq!(find_node(&nodes, &path), Some(&binding));
    let locked = vec!["keybinds".into(), "locked".into(), path[2].clone()];
    assert_eq!(find_node(&nodes, &locked), Some(&binding));
    let reconciled = apply(
        &base,
        &[Patch {
            path,
            node: find_node(&nodes, &edit.path).cloned(),
            reset: false,
        }],
    )
    .unwrap();
    assert_eq!(reconciled, changed);
    let fragment = patches_to_kdl(&[edit]).unwrap().to_string();
    assert_eq!(Config::from_kdl(&fragment, Some(base)).unwrap(), changed);
}

#[test]
fn removing_last_binding_preserves_empty_mode_blocks() {
    let base = Config::from_kdl(
        "keybinds clear-defaults=true { normal { bind \"Ctrl a\" { Quit; }; }; }",
        None,
    )
    .unwrap();
    let remove = Patch {
        path: vec![
            "keybinds".into(),
            "normal".into(),
            "bind:[\"Ctrl a\"]".into(),
        ],
        node: None,
        reset: false,
    };
    let changed = apply(&base, std::slice::from_ref(&remove)).unwrap();
    assert!(changed.keybinds.0[&yinz_types::data::InputMode::Normal].is_empty());
    let fragment = patches_to_kdl(&[remove]).unwrap().to_string();
    assert_eq!(
        Config::from_kdl(&fragment, Some(base.clone())).unwrap(),
        changed
    );
    for mode in ["normal", "shared", "shared_except", "shared_among"] {
        let node = Node {
            name: mode.into(),
            arguments: vec![],
            properties: Default::default(),
            children: vec![],
        };
        let edit = Patch {
            path: vec!["keybinds".into(), mode.into()],
            node: Some(node),
            reset: false,
        };
        let serialized = patches_to_kdl(&[edit]).unwrap();
        let set = &serialized.children().unwrap().nodes()[0];
        assert!(set.children().unwrap().nodes()[0].children().is_some());
        Config::from_kdl(&serialized.to_string(), Some(base.clone())).unwrap();
    }
}

#[test]
fn legacy_binding_fragments_preserve_siblings_and_override_ancestors() {
    for ancestor in [false, true] {
        let source = r#"keybinds clear-defaults=true {
            normal { bind "Ctrl a" { Quit; }; bind "Ctrl c" { Copy; }; }
            locked { bind "Ctrl a" { Quit; }; }
        }"#;
        let config = Config::from_kdl(source, None).unwrap();
        let nodes = document(&config).unwrap();
        let patches = if ancestor {
            vec![Patch {
                path: vec!["keybinds".into()],
                node: find_node(&nodes, &["keybinds".into()]).cloned(),
                reset: false,
            }]
        } else {
            ["normal", "locked"]
                .into_iter()
                .flat_map(|mode| {
                    find_node(&nodes, &["keybinds".into(), mode.into()])
                        .unwrap()
                        .children
                        .iter()
                        .map(move |binding| Patch {
                            path: vec!["keybinds".into(), mode.into(), node_key(binding)],
                            node: Some(binding.clone()),
                            reset: false,
                        })
                })
                .collect()
        };
        for (fragment, normal_a, locked_a, keep_c) in [
            (
                r#"keybinds { normal { bind "Ctrl b" { Copy; }; }; }"#,
                Some("Quit"),
                Some("Quit"),
                true,
            ),
            (
                r#"keybinds { normal { bind "Ctrl a" { Copy; }; }; }"#,
                Some("Copy"),
                Some("Quit"),
                true,
            ),
            (
                r#"keybinds { shared_among "Normal" "locked" { bind "Ctrl a" { Copy; }; }; }"#,
                Some("Copy"),
                Some("Copy"),
                true,
            ),
            (
                r#"keybinds { shared_except "locked" { unbind "Ctrl a"; }; }"#,
                None,
                Some("Quit"),
                true,
            ),
            (r#"keybinds { unbind "Ctrl a"; }"#, None, None, true),
            (
                r#"keybinds { normal clear-defaults=true { bind "Ctrl b" { Copy; }; }; }"#,
                None,
                Some("Quit"),
                false,
            ),
            (
                r#"keybinds clear-defaults=true { normal { bind "Ctrl b" { Copy; }; }; }"#,
                None,
                None,
                false,
            ),
        ] {
            let mut managed = KdlDocument::new();
            managed.nodes_mut().push(patches_to_kdl(&patches).unwrap());
            crate::config::merge_kdl_fragment(&mut managed, &fragment.parse().unwrap());
            let result = Config::from_kdl(&managed.to_string(), None).unwrap();
            let result = document(&result).unwrap();
            for (mode, expected) in [("normal", normal_a), ("locked", locked_a)] {
                let binding = find_node(
                    &result,
                    &["keybinds".into(), mode.into(), "bind:[\"Ctrl a\"]".into()],
                );
                assert_eq!(
                    binding.map(|n| n.children[0].name.as_str()),
                    expected,
                    "{ancestor}: {fragment}"
                );
            }
            assert_eq!(
                find_node(
                    &result,
                    &[
                        "keybinds".into(),
                        "normal".into(),
                        "bind:[\"Ctrl c\"]".into()
                    ]
                )
                .is_some(),
                keep_c,
                "{ancestor}: {fragment}"
            );
        }
    }
}

#[test]
fn binding_aliases_are_canonical_in_managed_edits_and_resets() {
    let mut managed: KdlDocument = r#"configuration_edits {
        set "keybinds" "normal" "bind:[\"ESC\"]" { bind "ESC" { Quit; }; }
    }"#
    .parse()
    .unwrap();
    let edits = patches_from_kdl(managed.get(EDITS_BLOCK).unwrap()).unwrap();
    assert_eq!(edits[0].path[2], "bind:[\"esc\"]");
    assert_eq!(
        edits[0].node.as_ref().unwrap().arguments,
        vec![json!("esc")]
    );
    let mut reset = edits[0].clone();
    reset.node = None;
    reset.reset = true;
    let mut fragment = KdlDocument::new();
    fragment.nodes_mut().push(patches_to_kdl(&[reset]).unwrap());
    crate::config::merge_kdl_fragment(&mut managed, &fragment);
    assert!(patches_from_kdl(managed.get(EDITS_BLOCK).unwrap())
        .unwrap()
        .is_empty());
    let mut invalid = edits[0].clone();
    invalid.path[2] = "bind:[\"not-a-key\"]".into();
    assert!(normalize_patch(&mut invalid).is_err());
}

#[test]
fn managed_binding_resets_expand_only_explicit_legacy_bindings() {
    use strum::IntoEnumIterator;
    use yinz_types::data::InputMode;
    let base = Config::from_kdl(
        r#"keybinds clear-defaults=true {
        shared { bind "Ctrl a" "Ctrl c" "Ctrl d" { Quit; }; }
    }"#,
        None,
    )
    .unwrap();
    for (source, clears_normal) in [
        (
            r#"keybinds { shared { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            false,
        ),
        (
            r#"keybinds { shared_among "Normal" "locked" { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            false,
        ),
        (
            r#"keybinds { shared_except "locked" { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            false,
        ),
        (
            r#"keybinds { shared "locked" { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            false,
        ),
        (
            r#"keybinds {
            normal { bind "Ctrl a" "Ctrl b" { ToggleFocusFullscreen; }; }
            shared { unbind "Ctrl c"; bind "Ctrl a" "Ctrl b" "Ctrl c" { Copy; }; }
            shared_among "normal" { bind "Ctrl c" { Copy; }; }
            unbind "Ctrl d";
            unbind "Ctrl c";
        }"#,
            false,
        ),
        (
            r#"keybinds { shared { bind "Ctrl a" "Ctrl b" { Copy; }; }; normal clear-defaults=true { bind "Ctrl a" "Ctrl c" { Copy; }; }; }"#,
            true,
        ),
        (
            r#"keybinds clear-defaults=true { shared { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            true,
        ),
        (
            r#"keybinds { normal { bind "Ctrl a" "Ctrl b" { Copy; }; }; }"#,
            false,
        ),
    ] {
        let mut managed: KdlDocument = source.parse().unwrap();
        let mut expected = Config::from_kdl(source, Some(base.clone())).unwrap();
        let key = "Ctrl a".parse().unwrap();
        let normal = expected.keybinds.0.get_mut(&InputMode::Normal).unwrap();
        if clears_normal {
            normal.remove(&key);
        } else {
            normal.insert(
                key.clone(),
                base.keybinds.0[&InputMode::Normal][&key].clone(),
            );
        }
        crate::config::merge_kdl_fragment(
            &mut managed,
            &r#"configuration_edits {
            reset "keybinds" "normal" "bind:[\"Ctrl a\"]";
        }"#
            .parse()
            .unwrap(),
        );
        let actual = Config::from_kdl(&managed.to_string(), Some(base.clone())).unwrap();
        for mode in InputMode::iter() {
            assert_eq!(
                actual.keybinds.0.get(&mode),
                expected.keybinds.0.get(&mode),
                "{mode:?}: {source}"
            );
        }
        let alone = Config::from_kdl(&managed.to_string(), None).unwrap();
        assert!(
            !alone
                .keybinds
                .0
                .get(&InputMode::Normal)
                .is_some_and(|keys| keys.contains_key(&key)),
            "reset copied an inherited binding: {source}"
        );
    }
}

#[test]
fn shared_binding_saves_keep_their_precedence_after_repeated_resets() {
    use yinz_types::{data::InputMode, input::actions::Action};

    for shared in [
        "shared",
        "shared_among \"Normal\" \"locked\"",
        "shared_except \"pane\"",
        "shared \"pane\"",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            r#"keybinds clear-defaults=true {
                shared { bind "Ctrl a" { NoOp; }; }
            }"#,
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        Config::write_managed_fragment(
            &overlay,
            &format!(
                r#"keybinds {{
                    normal {{ bind "Ctrl a" {{ ToggleFocusFullscreen; }}; }}
                    {shared} {{ bind "Ctrl a" "Ctrl b" {{ Copy; }}; }}
                    shared_among "normal" {{ bind "Ctrl c" {{ Quit; }}; }}
                    shared_among "normal" "pane" {{ bind "Ctrl c" {{ Copy; }}; }}
                    locked {{ bind "Ctrl b" {{ ToggleFocusFullscreen; }}; }}
                }}"#
            ),
        )
        .unwrap();
        for _ in 0..2 {
            Config::write_managed_fragment(
                &overlay,
                r#"configuration_edits { reset "keybinds" "normal" "bind:[\"Ctrl a\"]"; }"#,
            )
            .unwrap();
        }
        Config::write_managed_fragment(
            &overlay,
            &format!(r#"keybinds {{ {shared} {{ bind "Ctrl b" {{ Quit; }}; }}; }}"#),
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        let normal = &loaded.keybinds.0[&InputMode::Normal];
        assert_eq!(
            normal[&"Ctrl a".parse().unwrap()],
            vec![Action::NoOp],
            "{shared}"
        );
        assert_eq!(
            normal[&"Ctrl b".parse().unwrap()],
            vec![Action::Quit],
            "{shared}"
        );
        assert_eq!(
            normal[&"Ctrl c".parse().unwrap()],
            vec![Action::Copy],
            "{shared}"
        );
        assert_eq!(
            loaded.keybinds.0[&InputMode::Locked][&"Ctrl b".parse().unwrap()],
            vec![Action::ToggleFocusFullscreen],
            "{shared}"
        );
    }
}

#[test]
fn resetting_shared_binding_preserves_identity_on_later_save() {
    use yinz_types::{data::InputMode, input::actions::Action};

    for shared in [
        "shared",
        "shared_among \"Normal\" \"locked\"",
        "shared_except \"pane\"",
        "shared \"pane\"",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            r#"keybinds clear-defaults=true { shared { bind "Ctrl a" { NoOp; }; }; }"#,
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        Config::write_managed_fragment(
            &overlay,
            &format!(
                r#"keybinds {{
                    {shared} {{ bind "Ctrl a" "Ctrl b" {{ Copy; }}; }}
                    shared_among "normal" {{ bind "Ctrl c" {{ Quit; }}; }}
                    locked {{ bind "Ctrl b" {{ ToggleFocusFullscreen; }}; }}
                }}"#,
            ),
        )
        .unwrap();
        for _ in 0..2 {
            let disk =
                Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
            let (fragment, expected, underlay) = disk
                .preview(
                    &[],
                    &[vec![
                        "keybinds".into(),
                        "normal".into(),
                        "bind:[\"Ctrl a\"]".into(),
                    ]],
                )
                .unwrap();
            Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
            let loaded = Config::load(
                None,
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!(loaded.keybinds, expected.keybinds, "{shared}");
            assert_eq!(
                loaded.keybinds.0[&InputMode::Normal][&"Ctrl a".parse().unwrap()],
                vec![Action::NoOp]
            );
        }
        let mut expected = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        expected
            .keybinds
            .0
            .get_mut(&InputMode::Normal)
            .unwrap()
            .insert("Ctrl c".parse().unwrap(), vec![Action::NoOp]);
        Config::write_managed_fragment(
            &overlay,
            r#"keybinds { shared_among "normal" { bind "Ctrl c" { NoOp; }; }; }"#,
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, expected.keybinds, "{shared}");
        assert_eq!(
            loaded.keybinds.0[&InputMode::Normal][&"Ctrl b".parse().unwrap()],
            vec![Action::Copy]
        );
        assert_eq!(
            loaded.keybinds.0[&InputMode::Locked][&"Ctrl a".parse().unwrap()],
            vec![Action::Copy]
        );
    }
}

#[test]
fn shared_reset_splits_do_not_collide_with_legacy_save_identities() {
    use strum::IntoEnumIterator;
    use yinz_types::{data::InputMode, input::actions::Action};

    for (source, collision, nested) in [
        ("shared", "shared \"normal\"", false),
        (
            "shared_except \"pane\"",
            "shared_except \"pane\" \"normal\"",
            false,
        ),
        (
            "shared_among \"Normal\" \"locked\"",
            "shared_among \"locked\"",
            false,
        ),
        ("shared", "shared_among \"normal\"", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            "keybinds clear-defaults=true { shared { bind \"Ctrl a\" { NoOp; }; }; }",
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        Config::write_managed_fragment(
            &overlay,
            &format!(
                r#"keybinds {{
                    {source} {{ bind "Ctrl a" {{ Copy; Quit; }}; }}
                    {collision} {{ bind "Ctrl b" {{ Quit; }}; }}
                }}"#
            ),
        )
        .unwrap();
        let original = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        let mut expected = original.clone();
        expected
            .keybinds
            .0
            .get_mut(&InputMode::Normal)
            .unwrap()
            .insert(
                "Ctrl a".parse().unwrap(),
                if nested {
                    vec![Action::Quit]
                } else {
                    vec![Action::NoOp]
                },
            );
        for _ in 0..2 {
            let mut path = vec![
                "keybinds".into(),
                "normal".into(),
                "bind:[\"Ctrl a\"]".into(),
            ];
            if nested {
                path.push("Copy".into());
            }
            let disk =
                Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
            let (fragment, preview, underlay) = disk.preview(&[], &[path]).unwrap();
            Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
            let loaded = Config::load(
                None,
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert_eq!(loaded.keybinds, preview.keybinds, "{source}");
            assert_eq!(loaded.keybinds, expected.keybinds, "{source}");
        }
        // Splitting an already split block must retain the first source identity.
        expected
            .keybinds
            .0
            .get_mut(&InputMode::Locked)
            .unwrap()
            .insert("Ctrl a".parse().unwrap(), vec![Action::NoOp]);
        Config::write_managed_fragment(
            &overlay,
            r#"configuration_edits { reset "keybinds" "locked" "bind:[\"Ctrl a\"]"; }"#,
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, expected.keybinds, "{source}");
        for bindings in expected.keybinds.0.values_mut() {
            if let Some(actions) = bindings.get_mut(&"Ctrl b".parse().unwrap()) {
                *actions = vec![Action::NoOp];
            }
        }
        Config::write_managed_fragment(
            &overlay,
            &format!(r#"keybinds {{ {collision} {{ bind "Ctrl b" {{ NoOp; }}; }}; }}"#),
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, expected.keybinds, "{source}");

        // Replacing the source must replace all its split pieces, too.
        for mode in InputMode::iter() {
            if original.keybinds.0[&mode][&"Ctrl a".parse().unwrap()]
                == vec![Action::Copy, Action::Quit]
            {
                expected.keybinds.0.get_mut(&mode).unwrap().insert(
                    "Ctrl a".parse().unwrap(),
                    vec![Action::ToggleFocusFullscreen],
                );
            }
        }
        Config::write_managed_fragment(
            &overlay,
            &format!(
                r#"keybinds {{ {source} {{ bind "Ctrl a" {{ ToggleFocusFullscreen; }}; }}; }}"#
            ),
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, expected.keybinds, "{source}");
    }
}

#[test]
fn invalid_shared_source_metadata_is_rejected_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = Config::write_managed_fragment(dir.path(), "mouse_mode false").unwrap();
    let before = std::fs::read(&path).unwrap();
    for source in [
        Value::Bool(true),
        Value::from("invalid json"),
        Value::from(r#"["normal", []]"#),
        Value::from(r#"["shared", ["invalid-mode"]]"#),
        Value::from(r#"["shared", [42]]"#),
    ] {
        let node = Node {
            name: "shared".into(),
            arguments: vec![],
            properties: [(KEYBIND_BLOCK_SOURCE.into(), source)].into(),
            children: vec![],
        };
        let block = to_kdl(&node, &["keybinds"]).unwrap();
        let fragment = format!("keybinds {{\n{block}\n}}\n");
        let error = Config::from_kdl(&fragment, None).unwrap_err();
        assert!(
            format!("{error:?}").contains("Invalid configuration-editor-source"),
            "{error:?}"
        );
        assert!(Config::write_managed_fragment(dir.path(), &fragment).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn shared_resets_preserve_unbind_order_and_nested_actions() {
    use strum::IntoEnumIterator;
    use yinz_types::{data::InputMode, input::actions::Action};

    for (suffix, normal_actions) in [
        (r#""bind:[\"Ctrl b\"]""#, vec![]),
        (r#""bind:[\"Ctrl b\"]" "Copy""#, vec![Action::Quit]),
        (r#""unbind:[\"Ctrl a\"]""#, vec![Action::Copy, Action::Quit]),
        ("", vec![]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            "keybinds clear-defaults=true {}",
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        Config::write_managed_fragment(
            &overlay,
            r#"keybinds { shared {
                unbind "Ctrl a";
                bind "Ctrl a" "Ctrl b" { Copy; Quit; }
            }; }"#,
        )
        .unwrap();
        let mut expected = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        let normal = expected.keybinds.0.get_mut(&InputMode::Normal).unwrap();
        if suffix.is_empty() {
            normal.clear();
        } else {
            let key = if suffix.contains("unbind") {
                "Ctrl a"
            } else {
                "Ctrl b"
            }
            .parse()
            .unwrap();
            if normal_actions.is_empty() {
                normal.remove(&key);
            } else {
                normal.insert(key, normal_actions);
            }
        }
        for _ in 0..2 {
            Config::write_managed_fragment(
                &overlay,
                &format!(r#"configuration_edits {{ reset "keybinds" "normal" {suffix}; }}"#),
            )
            .unwrap();
            let loaded = Config::load(
                None,
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            for mode in InputMode::iter() {
                assert_eq!(
                    loaded.keybinds.0.get(&mode).cloned().unwrap_or_default(),
                    expected.keybinds.0.get(&mode).cloned().unwrap_or_default(),
                    "{suffix}: {mode:?}"
                );
            }
        }
    }
}

#[test]
fn binding_reset_uses_configured_layout_directory() {
    use yinz_types::{data::InputMode, input::actions::Action};

    let dir = tempfile::tempdir().unwrap();
    let layouts = tempfile::tempdir().unwrap();
    std::fs::write(layouts.path().join("custom.kdl"), "layout { pane; }").unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        format!(
            "layout_dir {:?}\nkeybinds clear-defaults=true {{}}",
            layouts.path()
        ),
    )
    .unwrap();
    let overlay = dir.path().join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    std::fs::write(
        overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME),
        r#"keybinds { normal {
            bind "Ctrl a" { NewTab { layout "custom"; }; }
            bind "Ctrl b" { Copy; }
        }; }"#,
    )
    .unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (fragment, expected, underlay) = disk
        .preview(
            &[],
            &[vec![
                "keybinds".into(),
                "normal".into(),
                "bind:[\"Ctrl b\"]".into(),
            ]],
        )
        .unwrap();
    Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
    let loaded = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(loaded.keybinds, expected.keybinds);
    let bindings = &loaded.keybinds.0[&InputMode::Normal];
    assert!(!bindings.contains_key(&"Ctrl b".parse().unwrap()));
    assert!(matches!(
        bindings[&"Ctrl a".parse().unwrap()].as_slice(),
        [Action::NewTab { .. }]
    ));
}

#[test]
fn binding_reset_preserves_empty_action_blocks() {
    use yinz_types::data::InputMode;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        "keybinds clear-defaults=true {}",
    )
    .unwrap();
    let overlay = dir.path().join("config.d");
    Config::write_managed_fragment(
        &overlay,
        r#"keybinds { normal { bind "Ctrl a" {}; bind "Ctrl b" { Copy; }; }; }"#,
    )
    .unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let (fragment, expected, underlay) = disk
        .preview(
            &[],
            &[vec![
                "keybinds".into(),
                "normal".into(),
                "bind:[\"Ctrl b\"]".into(),
            ]],
        )
        .unwrap();
    Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
    let loaded = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(loaded.keybinds, expected.keybinds);
    let bindings = &loaded.keybinds.0[&InputMode::Normal];
    assert!(!bindings.contains_key(&"Ctrl b".parse().unwrap()));
    assert!(bindings[&"Ctrl a".parse().unwrap()].is_empty());
}

#[test]
fn binding_resets_leave_malformed_configuration_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    let path = overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME);
    for source in [
        "keybinds",
        "keybinds { normal; }",
        "keybinds { unknown {}; }",
        "keybinds { shared_among \"unknown\" {}; }",
        "keybinds { normal { bind \"Ctrl a\"; }; }",
        "keybinds { normal { bind \"not-a-key\" {}; }; }",
        "keybinds { normal { unknown; }; }",
        "keybinds { normal { bind \"Ctrl b\" { UnknownAction; }; }; }",
    ] {
        std::fs::write(&path, source).unwrap();
        let disk =
            Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
        assert!(
            disk.preview(
                &[],
                &[vec![
                    "keybinds".into(),
                    "normal".into(),
                    "bind:[\"Ctrl a\"]".into()
                ]]
            )
            .is_err(),
            "{source}"
        );
        assert!(
            Config::write_managed_fragment(
                &overlay,
                r#"configuration_edits { reset "keybinds" "normal" "bind:[\"Ctrl a\"]"; }"#,
            )
            .is_err(),
            "{source}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
}

#[test]
fn raw_grouped_resets_remove_each_stored_edit_and_restore_inherited_bindings() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.kdl"),
        r#"keybinds clear-defaults=true {
            normal { bind "esc" "Ctrl a" { Copy; }; }
        }"#,
    )
    .unwrap();
    let inherited = Config::load(
        None,
        Some(dir.path()),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    let overlay = dir.path().join("config.d");
    let path = Config::write_managed_fragment(
        &overlay,
        r#"configuration_edits {
            set "keybinds" "normal" "bind:[\"ESC\",\"Ctrl a\"]" {
                bind "ESC" "Ctrl a" { Quit; }
            }
            set "mouse_mode" { mouse_mode false; }
        }"#,
    )
    .unwrap();
    let stored: KdlDocument = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(
        patches_from_kdl(stored.get(EDITS_BLOCK).unwrap())
            .unwrap()
            .len(),
        3
    );
    for _ in 0..2 {
        Config::write_managed_fragment(
            &overlay,
            r#"configuration_edits {
                reset "keybinds" "normal" "bind:[\"esc\",\"Ctrl a\"]";
            }"#,
        )
        .unwrap();
        let stored: KdlDocument = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let edits = patches_from_kdl(stored.get(EDITS_BLOCK).unwrap()).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].path, vec!["mouse_mode"]);
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, inherited.keybinds);
        assert_eq!(loaded.options.mouse_mode, Some(false));
    }
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(Config::write_managed_fragment(
        &overlay,
        r#"configuration_edits { reset "keybinds" "normal" "bind:[\"not-a-key\"]"; }"#,
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn persisted_resets_preserve_unrelated_kdl_subtrees() {
    use yinz_types::data::InputMode;

    for block in ["normal", "shared", "shared_among \"normal\" \"locked\""] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            "keybinds clear-defaults=true {}",
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        let path = Config::write_managed_fragment(
            &overlay,
            &format!(r#"keybinds {{
                {block} {{
                    bind "Ctrl a" "Ctrl b" {{ Copy; }}
                    bind "Ctrl c" {{ LaunchOrFocusPlugin "foo" {{ custom {{}}; }}; }}
                    bind "Ctrl d" {{ NewTab {{}}; }}
                }}
                pane {{ bind "Ctrl e" {{ LaunchOrFocusPlugin "foo" {{ custom {{}}; }}; NewTab {{}}; }}; }}
            }}"#),
        ).unwrap();
        let before = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        let disk =
            Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
        let (fragment, preview, underlay) = disk
            .preview(
                &[],
                &[vec![
                    "keybinds".into(),
                    "normal".into(),
                    "bind:[\"Ctrl a\"]".into(),
                ]],
            )
            .unwrap();
        Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(loaded.keybinds, preview.keybinds);
        for (mode, keys) in [
            (InputMode::Normal, vec!["Ctrl b", "Ctrl c", "Ctrl d"]),
            (InputMode::Pane, vec!["Ctrl e"]),
        ] {
            for key in keys {
                assert_eq!(
                    loaded.keybinds.0[&mode][&key.parse().unwrap()],
                    before.keybinds.0[&mode][&key.parse().unwrap()]
                );
            }
        }
        let persisted: KdlDocument = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        fn check_empty_blocks(node: &KdlNode) -> usize {
            if matches!(node.name().value(), "custom" | "NewTab") {
                assert!(node.children().unwrap().nodes().is_empty());
                return 1;
            }
            node.children()
                .into_iter()
                .flat_map(|children| children.nodes())
                .map(check_empty_blocks)
                .sum()
        }
        assert_eq!(check_empty_blocks(persisted.get("keybinds").unwrap()), 4);
    }
}

#[test]
fn resetting_one_global_unbind_keeps_the_other_lines() {
    use strum::IntoEnumIterator;
    use yinz_types::data::InputMode;

    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("config.d");
    Config::write_managed_fragment(
        &overlay,
        r#"keybinds { unbind "Ctrl g"; unbind "Ctrl q"; }"#,
    )
    .unwrap();
    let disk = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
    let reset = ["keybinds", "normal", r#"unbind:["Ctrl g"]"#].map(str::to_owned);
    let (saved, config, _) = disk.preview(&[], &[reset.to_vec()]).unwrap();
    let bound =
        |mode: InputMode, key: &str| config.keybinds.0[&mode].contains_key(&key.parse().unwrap());
    for mode in InputMode::iter() {
        assert_eq!(
            bound(mode, "Ctrl g"),
            mode == InputMode::Normal,
            "{mode:?}, {saved}"
        );
        assert!(
            !bound(mode, "Ctrl q"),
            "Ctrl q in {mode:?} mode, saved:\n{saved}"
        );
    }
}

#[test]
fn global_unbind_resets_keep_identity_and_precedence_across_legacy_saves() {
    use strum::IntoEnumIterator;
    use yinz_types::{data::InputMode, input::actions::Action};

    for binding_only in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.kdl"),
            r#"keybinds clear-defaults=true {
            shared { bind "Ctrl a" "Ctrl c" { NoOp; }; }
        }"#,
        )
        .unwrap();
        let overlay = dir.path().join("config.d");
        let path = Config::write_managed_fragment(
            &overlay,
            r#"keybinds {
            unbind "Ctrl a";
            unbind "Ctrl c";
        }"#,
        )
        .unwrap();
        let mut reset = vec!["keybinds".into(), "normal".into()];
        if binding_only {
            reset.push("unbind:[\"Ctrl a\"]".into());
        }
        for _ in 0..2 {
            let disk =
                Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty()).unwrap();
            let (fragment, preview, underlay) = disk.preview(&[], &[reset.clone()]).unwrap();
            Config::try_write_editor_fragment(&overlay, &fragment, underlay, || Ok(())).unwrap();
            assert_eq!(
                Config::load(
                    None,
                    Some(dir.path()),
                    false,
                    &yinz_runtime::ConfigSearch::empty()
                )
                .unwrap()
                .keybinds,
                preview.keybinds
            );
        }
        for (binding, binds_the_key) in [
            (r#"bind "Ctrl b" { Copy; }"#, false),
            (r#"bind "Ctrl a" { Quit; }; bind "Ctrl b" { Copy; }"#, true),
        ] {
            Config::write_managed_fragment(
                &overlay,
                &format!("keybinds {{ locked {{ {binding}; }}; }}"),
            )
            .unwrap();
            let loaded = Config::load(
                None,
                Some(dir.path()),
                false,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            for mode in InputMode::iter() {
                let bindings = &loaded.keybinds.0[&mode];
                // The newer binding ends the unbind in its mode, and the others keep it.
                assert_eq!(
                    bindings.contains_key(&"Ctrl a".parse().unwrap()),
                    mode == InputMode::Normal || (binds_the_key && mode == InputMode::Locked)
                );
                // The second line applies as well. Only a reset of the whole mode lifts it.
                assert_eq!(
                    bindings.contains_key(&"Ctrl c".parse().unwrap()),
                    mode == InputMode::Normal && !binding_only
                );
            }
            assert_eq!(
                loaded.keybinds.0[&InputMode::Locked][&"Ctrl b".parse().unwrap()],
                vec![Action::Copy]
            );
        }
        // Reconciliation of an ancestor editor edit must use the same ordering as loading. An older
        // version leaves a binding in the file beside the unbind that still ends it.
        let mut persisted: KdlDocument = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let ended: KdlDocument = r#"pane { bind "Ctrl a" { Quit; }; }"#.parse().unwrap();
        let keybinds = persisted.get_mut("keybinds").unwrap().ensure_children();
        keybinds.nodes_mut().extend_from_slice(ended.nodes());
        persisted.fmt();
        let edits: KdlDocument = r#"configuration_edits { set "keybinds" { keybinds {}; }; }"#
            .parse()
            .unwrap();
        let reconciled = reconcile_legacy_keybinds(
            edits.get(EDITS_BLOCK).unwrap(),
            persisted.get("keybinds").unwrap(),
        )
        .unwrap();
        let reconciled = Config::from_kdl(&reconciled.to_string(), None).unwrap();
        let loaded = Config::from_kdl(&persisted.to_string(), None).unwrap();
        for keybinds in [&loaded.keybinds, &reconciled.keybinds] {
            assert!(!keybinds.0[&InputMode::Pane].contains_key(&"Ctrl a".parse().unwrap()));
            assert_eq!(
                keybinds.0[&InputMode::Locked][&"Ctrl b".parse().unwrap()],
                vec![Action::Copy]
            );
        }

        // Resetting another generated descendant must retain the original source identity.
        Config::write_managed_fragment(
            &overlay,
            r#"configuration_edits { reset "keybinds" "pane" "unbind:[\"Ctrl a\"]"; }"#,
        )
        .unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        assert_eq!(
            loaded.keybinds.0[&InputMode::Pane][&"Ctrl a".parse().unwrap()],
            vec![Action::NoOp]
        );
        Config::write_managed_fragment(&overlay, r#"keybinds { unbind "Ctrl a"; }"#).unwrap();
        let loaded = Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        for bindings in loaded.keybinds.0.values() {
            assert!(!bindings.contains_key(&"Ctrl a".parse().unwrap()));
        }
        // The new line replaced the pieces of the old one, and only those.
        let persisted: KdlDocument = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let split_lines: std::collections::BTreeSet<_> = persisted
            .get("keybinds")
            .unwrap()
            .children()
            .unwrap()
            .nodes()
            .iter()
            .filter_map(|block| keybind_block_source(block).unwrap())
            .map(|source| source.to_string())
            .collect();
        let expected: &[&str] = if binding_only {
            &[]
        } else {
            &[r#"unbind "Ctrl c""#]
        };
        assert!(split_lines.iter().eq(expected), "{split_lines:?}");
    }
}

#[test]
fn invalid_global_unbind_source_metadata_is_rejected_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = Config::write_managed_fragment(dir.path(), "mouse_mode false").unwrap();
    let before = std::fs::read(&path).unwrap();
    for block in [
        r##"normal configuration-editor-source=true { unbind "Ctrl a"; }"##,
        r##"normal configuration-editor-source=r#"["unbind", ["invalid-key"]]"# { unbind "Ctrl a"; }"##,
        r##"normal configuration-editor-source=r#"["unbind", [42]]"# { unbind "Ctrl a"; }"##,
        r##"normal configuration-editor-source=r#"["unbind", ["Ctrl a"]]"# { bind "Ctrl a" { Quit; }; }"##,
        r##"normal clear-defaults=true configuration-editor-source=r#"["unbind", ["Ctrl a"]]"# { unbind "Ctrl a"; }"##,
        r##"normal configuration-editor-source=r#"["unbind", ["Ctrl a"]]"#"##,
        r##"shared configuration-editor-source=r#"["unbind", ["Ctrl a"]]"# { unbind "Ctrl a"; }"##,
    ] {
        let fragment = format!("keybinds {{ {block}; }}");
        let error = Config::from_kdl(&fragment, None).unwrap_err();
        assert!(
            format!("{error:?}").contains("Invalid configuration-editor-source"),
            "{error:?}"
        );
        assert!(Config::write_managed_fragment(dir.path(), &fragment).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

mod keybinding_saves {
    use super::*;
    use crate::config::{FIRST_RUN_CONFIG, MANAGED_CONFIG_FILE_NAME};
    use yinz_types::{
        data::InputMode,
        input::{actions::Action, keybinds::Keybinds},
        keys::KeyWithModifier,
    };

    fn key(chord: &str) -> KeyWithModifier {
        chord.parse().unwrap()
    }

    /// A first-run config directory: the comment-only `config.kdl` and nothing else.
    fn bootstrapped() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.kdl"), FIRST_RUN_CONFIG).unwrap();
        dir
    }

    fn reload(dir: &tempfile::TempDir) -> Config {
        Config::load(
            None,
            Some(dir.path()),
            false,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap()
    }

    fn save(dir: &tempfile::TempDir, changes: &[KeybindingChange]) {
        Config::write_managed_fragment(
            &dir.path().join("config.d"),
            &keybinding_edits(changes).unwrap(),
        )
        .unwrap();
    }

    fn bind(mode: InputMode, chord: &str, actions: Vec<Action>) -> KeybindingChange {
        KeybindingChange {
            mode,
            key: key(chord),
            actions: Some(actions),
        }
    }

    fn unbind(mode: InputMode, chord: &str) -> KeybindingChange {
        KeybindingChange {
            mode,
            key: key(chord),
            actions: None,
        }
    }

    fn unwritable() -> Action {
        Action::NewPane {
            direction: None,
            pane_name: Some("named".into()),
            start_suppressed: false,
        }
    }

    #[test]
    fn keybinding_changes_list_each_difference_once_in_order() {
        let mut saved = Keybinds::default();
        let normal = saved.0.entry(InputMode::Normal).or_default();
        normal.insert(key("Ctrl a"), vec![Action::Quit]);
        normal.insert(key("Ctrl b"), vec![Action::Detach]);
        normal.insert(key("Ctrl c"), vec![Action::NoOp]);
        saved
            .0
            .entry(InputMode::Tab)
            .or_default()
            .insert(key("x"), vec![Action::NoOp]);
        let mut target = saved.clone();
        let normal = target.0.get_mut(&InputMode::Normal).unwrap();
        normal.remove(&key("Ctrl a"));
        normal.insert(key("Ctrl b"), vec![Action::Quit]);
        target
            .0
            .entry(InputMode::Locked)
            .or_default()
            .insert(key("Ctrl z"), vec![Action::Quit]);
        // A mode present but empty on one side is the same as a missing mode.
        target.0.entry(InputMode::Scroll).or_default();

        let changes = keybinding_changes(&saved, &target);
        assert_eq!(
            changes,
            vec![
                unbind(InputMode::Normal, "Ctrl a"),
                bind(InputMode::Normal, "Ctrl b", vec![Action::Quit]),
                bind(InputMode::Locked, "Ctrl z", vec![Action::Quit]),
            ]
        );
        assert_eq!(keybinding_changes(&target, &target), vec![]);
        // The written form is deterministic.
        assert_eq!(
            keybinding_edits(&changes).unwrap(),
            keybinding_edits(&keybinding_changes(&saved, &target)).unwrap()
        );
    }

    #[test]
    fn successive_saves_in_one_mode_keep_earlier_bindings() {
        let dir = bootstrapped();
        save(
            &dir,
            &[bind(InputMode::Normal, "Ctrl Alt y", vec![Action::Quit])],
        );
        save(
            &dir,
            &[bind(InputMode::Normal, "Ctrl Alt u", vec![Action::Detach])],
        );
        let reloaded = reload(&dir).keybinds;
        let normal = &reloaded.0[&InputMode::Normal];
        assert_eq!(normal.get(&key("Ctrl Alt y")), Some(&vec![Action::Quit]));
        assert_eq!(normal.get(&key("Ctrl Alt u")), Some(&vec![Action::Detach]));
        let managed =
            std::fs::read_to_string(dir.path().join("config.d").join(MANAGED_CONFIG_FILE_NAME))
                .unwrap();
        assert!(managed.contains(EDITS_BLOCK), "{managed}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("config.kdl")).unwrap(),
            FIRST_RUN_CONFIG
        );
    }

    #[test]
    fn removing_a_default_binding_survives_reload_and_keeps_other_defaults() {
        let dir = bootstrapped();
        let defaults = reload(&dir).keybinds;
        assert!(defaults.0[&InputMode::Locked].contains_key(&key("Ctrl g")));
        save(&dir, &[unbind(InputMode::Locked, "Ctrl g")]);
        let mut expected = defaults.clone();
        expected
            .0
            .get_mut(&InputMode::Locked)
            .unwrap()
            .remove(&key("Ctrl g"));
        assert_eq!(reload(&dir).keybinds, expected);
    }

    /// An unsaved rebinding moved a default key elsewhere in several modes; the later save
    /// must record the whole difference, or the old key comes back on reload.
    #[test]
    fn saving_the_saved_to_runtime_difference_reloads_to_the_runtime_keymap() {
        let dir = bootstrapped();
        let saved = reload(&dir);
        let mut target = saved.keybinds.clone();
        let mut moved = 0;
        for bindings in target.0.values_mut() {
            if let Some(actions) = bindings.remove(&key("Ctrl g")) {
                bindings.insert(key("Ctrl Alt g"), actions);
                moved += 1;
            }
        }
        assert!(moved > 1, "Ctrl g is bound in several modes by default");
        let changes = keybinding_changes(&saved.keybinds, &target);
        assert_eq!(changes.len(), moved * 2);
        save(&dir, &changes);
        let reloaded = reload(&dir);
        assert_eq!(reloaded.keybinds, target);
        // The loader's application of the edits is what a session marks saved.
        assert_eq!(
            apply(&saved, &keybinding_patches(&changes).unwrap()).unwrap(),
            reloaded
        );
    }

    #[test]
    fn an_unwritable_action_refuses_only_a_changed_binding() {
        let dir = bootstrapped();
        save(
            &dir,
            &[bind(InputMode::Normal, "Ctrl Alt y", vec![Action::Quit])],
        );
        let managed = dir.path().join("config.d").join(MANAGED_CONFIG_FILE_NAME);
        let before = std::fs::read(&managed).unwrap();

        let error = keybinding_edits(&[bind(InputMode::Normal, "Ctrl Alt u", vec![unwritable()])])
            .unwrap_err();
        assert!(error.contains("Ctrl Alt u"), "{error}");
        assert!(error.contains("normal"), "{error}");
        assert_eq!(std::fs::read(&managed).unwrap(), before);

        // The same action in a binding both keymaps share is not part of the save.
        let mut saved = Keybinds::default();
        saved
            .0
            .entry(InputMode::Normal)
            .or_default()
            .insert(key("Ctrl Alt p"), vec![unwritable()]);
        let mut target = saved.clone();
        target
            .0
            .get_mut(&InputMode::Normal)
            .unwrap()
            .insert(key("Ctrl Alt u"), vec![Action::Detach]);
        let changes = keybinding_changes(&saved, &target);
        assert_eq!(
            changes,
            vec![bind(InputMode::Normal, "Ctrl Alt u", vec![Action::Detach])]
        );
        keybinding_edits(&changes).unwrap();
    }

    /// Once the managed file holds edits, later managed writes are validated over the whole
    /// configuration on disk rather than over the built-in defaults.
    #[test]
    fn a_legacy_fragment_after_keybinding_edits_is_validated_over_the_disk_config() {
        let dir = bootstrapped();
        let overlay = dir.path().join("config.d");
        save(
            &dir,
            &[bind(InputMode::Normal, "Ctrl Alt y", vec![Action::Quit])],
        );
        Config::write_managed_fragment(&overlay, "pane_frames false\n").unwrap();
        let reloaded = reload(&dir);
        assert_eq!(reloaded.options.pane_frames, Some(false));
        assert_eq!(
            reloaded.keybinds.0[&InputMode::Normal].get(&key("Ctrl Alt y")),
            Some(&vec![Action::Quit])
        );

        let managed = overlay.join(MANAGED_CONFIG_FILE_NAME);
        let before = std::fs::read(&managed).unwrap();
        let broken = overlay.join("broken.kdl");
        std::fs::write(&broken, "pane_frames {\n").unwrap();
        let error = Config::write_managed_fragment(&overlay, "mouse_mode false\n").unwrap_err();
        assert!(error.contains("broken.kdl"), "{error}");
        assert_eq!(std::fs::read(&managed).unwrap(), before);
    }
}

#[test]
fn hover_defaults_are_visible_without_saving_implicit_overrides() {
    let mut config = Config::default();
    config.options.mouse_hover_effects = Some(false);
    let edited = apply(&config, &[patch(&["mouse_hover_bars"], json!(true))]).unwrap();
    assert_eq!(edited.options.mouse_hover_bars, Some(true));
    assert_eq!(edited.options.mouse_hover_tips, None);
    let effective = effective_document(&edited).unwrap();
    assert_eq!(
        find_node(&effective, &["mouse_hover_tips".into()])
            .unwrap()
            .arguments,
        [json!(false)]
    );
}

fn block(path: &[&str], children: Vec<Node>) -> Patch {
    let mut patch = patch(path, json!(null));
    if let Some(node) = &mut patch.node {
        node.arguments.clear();
        node.children = children;
    }
    patch
}

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).into()).collect()
}

/// The managed file after `edits`, and the configuration it makes of `base`.
fn save(managed: &str, edits: &[Patch], base: &Config) -> (String, Config) {
    let mut managed: KdlDocument = managed.parse().unwrap();
    let fragment = patches_to_kdl(edits).unwrap().to_string();
    crate::config::merge_kdl_fragment(&mut managed, &fragment.parse().unwrap());
    let managed = managed.to_string();
    let config = Config::from_kdl(&managed, Some(base.clone()))
        .unwrap_or_else(|error| panic!("{error}\n{managed}"));
    (managed, config)
}

fn reset(parts: &[&str]) -> Patch {
    Patch {
        reset: true,
        path: path(parts),
        node: None,
    }
}

#[test]
fn decimals_have_one_spelling_and_do_not_block_other_terminal_edits() {
    for (value, expected) in [
        (13.3, json!(13.3)),
        (f64::from(13.3_f32), json!(13.3)),
        (14.0, json!(14)),
        (-3.0, json!(-3)),
        (-0.0, json!(0)),
        (0.9, json!(0.9)),
        (1.0 / 3.0, json!(0.33333334)),
    ] {
        assert_eq!(
            canonical_decimal(value).map(Value::Number),
            Some(expected),
            "{value}"
        );
    }
    assert_eq!(canonical_decimal(f64::NAN), None);
    assert_eq!(canonical_decimal(f64::MAX), None);

    let base = Config::from_kdl(
        "terminal { opacity 0.9; font_size 13.3; padding 4.0; line_height 1.25; }",
        None,
    )
    .unwrap();
    let edits = [patch(&["terminal", "cursor_trail"], json!(false))];
    let edited = apply(&base, &edits).unwrap();
    assert_eq!(edited.terminal.cursor_trail, Some(false));
    assert_eq!(edited.terminal.opacity, base.terminal.opacity);
    assert_eq!(edited.terminal.font_size, base.terminal.font_size);
    let (_, reloaded) = save("", &edits, &base);
    assert_eq!(reloaded, edited);

    let saved = document(&edited).unwrap();
    let value = |name| {
        find_node(&saved, &path(&["terminal", name]))
            .unwrap()
            .arguments[0]
            .clone()
    };
    assert_eq!(value("opacity"), json!(0.9));
    assert_eq!(value("font_size"), json!(13.3));
    assert_eq!(value("padding"), json!(4));
    assert_eq!(value("line_height"), json!(1.25));
}

#[test]
fn unusable_numbers_are_refused_with_a_message_about_numbers() {
    let refuse = |name: &str, value: Value| {
        apply(&Config::default(), &[patch(&["terminal", name], value)]).unwrap_err()
    };
    assert_eq!(
        refuse("font_size", json!(null)),
        "Expected text, boolean or number"
    );
    assert_eq!(
        refuse("font_size", json!(u64::MAX)),
        "Expected a number in range"
    );
    assert_eq!(
        refuse("font_size", json!(1e300)),
        "Expected a number in range"
    );
    assert!(refuse("font_size", json!(2.9)).contains("between 3 and 384"));
    assert!(refuse("opacity", json!(1.1)).contains("number from 0 to 1"));
    assert!(refuse("baseline_offset", json!(0.5)).contains("integer between -64 and 64"));
}

/// The user never edits the managed file, so its name would only hide what is wrong.
#[test]
fn an_error_about_a_new_value_does_not_name_the_managed_file() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    std::fs::write(overlay.join("yinz-managed.kdl"), "web { port 8000; }\n").unwrap();
    let search = yinz_runtime::ConfigSearch::empty();
    let refuse = |address: &str| {
        let disk = Disk::read(None, Some(dir.path()), &search).unwrap();
        let patches = [patch(&["web", "address"], json!(address))];
        disk.preview(&patches, &[]).unwrap_err()
    };
    assert_eq!(refuse("abc"), "web address 'abc' is not an IP address");
    assert_eq!(
        refuse("192.168.1.5"),
        "other computers can reach the web address '192.168.1.5'; turn on network access \
         (`allow_non_loopback true`) first"
    );
    // A file that is broken already is where the user has to look.
    std::fs::write(overlay.join("yinz-managed.kdl"), "web { port 0.5; }\n").unwrap();
    let error = refuse("127.0.0.1");
    assert!(error.contains("yinz-managed.kdl"), "{error}");
}

#[test]
fn edits_name_a_known_section_or_option() {
    for name in [
        "unknown",
        "terminal.font_size",
        "configuration_edits",
        "layout",
    ] {
        let error = apply(&Config::default(), &[patch(&[name], json!(1))]).unwrap_err();
        assert!(
            error.contains(&format!("Unknown configuration section: {name}")),
            "{error}"
        );
    }
    let edited = apply(
        &Config::default(),
        &[
            patch(&["terminal", "font_size"], json!(15.5)),
            patch(&["web", "port"], json!(8123)),
            patch(&["pane_frames"], json!(false)),
        ],
    )
    .unwrap();
    assert_eq!(edited.terminal.font_size, Some(15.5));
    assert_eq!(edited.web.port, Some(8123));
    assert_eq!(edited.options.pane_frames, Some(false));
    let removed = apply(
        &edited,
        &[Patch {
            reset: false,
            path: path(&["terminal"]),
            node: None,
        }],
    )
    .unwrap();
    assert_eq!(removed.terminal, Default::default());
    assert_eq!(removed.web, edited.web);
}

#[test]
fn terminal_aliases_name_one_setting_in_every_layer() {
    let base = Config::from_kdl(r#"terminal { font "Base"; ligatures true; }"#, None).unwrap();
    let legacy = r#"terminal { font_family "Legacy"; font_ligatures false; padding 2; }"#;
    for name in ["font", "font_family"] {
        let (managed, config) = save(
            legacy,
            &[patch(&["terminal", name], json!("Edited"))],
            &base,
        );
        assert_eq!(config.terminal.font_family.as_deref(), Some("Edited"));
        assert_eq!(
            managed_paths(&managed).unwrap(),
            [path(&["terminal", "font"])]
        );
        let applied = apply(&base, &[patch(&["terminal", name], json!("Edited"))]).unwrap();
        assert_eq!(applied.terminal.font_family.as_deref(), Some("Edited"));

        for alias in ["font", "font_family"] {
            let (managed, config) = save(&managed, &[reset(&["terminal", alias])], &base);
            assert_eq!(config.terminal.font_family.as_deref(), Some("Base"));
            assert_eq!(config.terminal.font_ligatures, Some(false));
            assert_eq!(config.terminal.padding, Some(2.0));
            assert_eq!(managed_paths(&managed).unwrap(), Vec::<Vec<String>>::new());
        }
    }
    // An edit saved under the other name by an earlier version.
    let stored =
        r#"configuration_edits { set "terminal" "font_ligatures" { font_ligatures false; }; }"#;
    let config = Config::from_kdl(stored, Some(base.clone())).unwrap();
    assert_eq!(config.terminal.font_ligatures, Some(false));
    let (managed, config) = save(stored, &[reset(&["terminal", "ligatures"])], &base);
    assert_eq!(config.terminal.font_ligatures, Some(true), "{managed}");
    let (managed, config) = save(
        stored,
        &[patch(&["terminal", "ligatures"], json!(true))],
        &base,
    );
    assert_eq!(config.terminal.font_ligatures, Some(true));
    assert_eq!(managed_paths(&managed).unwrap().len(), 1, "{managed}");
    // The whole section, as the advanced editor sends it.
    let section = block(
        &["terminal"],
        vec![patch(&["font_family"], json!("Whole")).node.unwrap()],
    );
    let config = apply(&base, &[section]).unwrap();
    assert_eq!(config.terminal.font_family.as_deref(), Some("Whole"));
    assert_eq!(config.terminal.font_ligatures, None);
}

#[test]
fn runner_names_and_variables_may_repeat_other_block_names() {
    let base = Config::from_kdl(r#"plugin_runners { kept "K" "arg"; }"#, None).unwrap();
    let names = ["web", "ui", "env", "terminal", "true", "null", "-1", "a b"];
    let variables: Vec<_> = names
        .iter()
        .map(|name| patch(&[name], json!("va\"lue # \\")).node.unwrap())
        .collect();
    for name in ["custom", "web", "true", "-1"] {
        let mut runner = block(
            &["plugin_runners", name],
            vec![block(&["env"], variables.clone()).node.unwrap()],
        );
        runner.node.as_mut().unwrap().arguments = vec![json!("run it"), json!(""), json!("\"#")];
        let applied = apply(&base, std::slice::from_ref(&runner)).unwrap();
        assert_eq!(applied.plugin_runners["kept"].args, ["arg"]);
        let stored = &applied.plugin_runners[name];
        assert_eq!(stored.program, "run it");
        assert_eq!(stored.args, ["", "\"#"]);
        assert_eq!(stored.env.len(), names.len());
        assert_eq!(stored.env["web"], "va\"lue # \\");

        let (managed, reloaded) = save("", std::slice::from_ref(&runner), &base);
        assert_eq!(reloaded, applied);
        let saved = document(&reloaded).unwrap();
        let mut expected = runner.node.clone().unwrap();
        // The model sorts variables by name.
        expected.children[0]
            .children
            .sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(find_node(&saved, &runner.path), Some(&expected));

        // Later saves rewrite the file, and must keep it readable.
        let variable = patch(&["plugin_runners", name, "env", "web"], json!("new"));
        let (managed, config) = save(&managed, &[variable], &base);
        assert_eq!(config.plugin_runners[name].env["web"], "new");
        assert_eq!(config.plugin_runners[name].env["ui"], "va\"lue # \\");
        let (_, config) = save(&managed, &[reset(&["plugin_runners", name])], &base);
        assert_eq!(config, base);
    }
    let environment = patch(&["env", "true"], json!("yes"));
    let (_, config) = save("", &[environment], &base);
    assert_eq!(config.env.inner()["true"], "yes");

    let error = apply(&base, &[patch(&["plugin_runners", "exec"], json!("x"))]).unwrap_err();
    assert!(error.contains("reserved runner name"), "{error}");
}

#[test]
fn macro_arguments_keep_their_names_in_a_saved_binding() {
    let names = ["true", "null", "\0", "a\0\"b", "-1", "a b"];
    let mut run = patch(&["RunMacro"], json!("Review")).node.unwrap();
    run.properties = names.map(|name| (name.to_owned(), json!("x"))).into();
    let path = ["keybinds", "normal", "bind:[\"Ctrl a\"]"];
    let mut bind = block(&path, vec![run]);
    let node = bind.node.as_mut().unwrap();
    node.name = "bind".into();
    node.arguments = vec![json!("Ctrl a")];

    let base = Config::default();
    let applied = apply(&base, std::slice::from_ref(&bind)).unwrap();
    let text = applied.to_string(false).unwrap();
    assert_eq!(
        Config::from_kdl(&text, None).unwrap().keybinds,
        applied.keybinds
    );
    let (managed, _) = save("", &[bind], &base);

    // A later save formats the whole file again, with the bindings of an older version in it.
    let keybinds: KdlDocument = text.parse().unwrap();
    let keybinds = keybinds.get("keybinds").unwrap();
    for stored in [managed, keybinds.to_string()] {
        let (managed, config) = save(&stored, &[patch(&["mouse_mode"], json!(false))], &base);
        assert_eq!(config.keybinds, applied.keybinds, "{managed}");
    }
}

#[test]
fn frame_flags_change_one_at_a_time_and_keep_an_explicit_off() {
    let corners = ["ui", "pane_frames", "rounded_corners"];
    let name = ["ui", "pane_frames", "hide_session_name"];
    let base = Config::from_kdl("ui { pane_frames { rounded_corners true; }; }", None).unwrap();
    let layered = Config::from_kdl(
        "ui { pane_frames { hide_session_name true; }; }",
        Some(base.clone()),
    )
    .unwrap();
    assert!(layered.ui.pane_frames.rounded_corners);
    assert!(layered.ui.pane_frames.hide_session_name);

    let edit = patch(&corners, json!(false));
    let (_, config) = save("", std::slice::from_ref(&edit), &layered);
    assert!(!config.ui.pane_frames.rounded_corners);
    assert!(config.ui.pane_frames.hide_session_name);
    let saved = document(&config).unwrap();
    assert_eq!(find_node(&saved, &edit.path), edit.node.as_ref());
    // An unset flag is not shown as off.
    let saved = document(&base).unwrap();
    assert_eq!(find_node(&saved, &path(&name)), None);

    // Edits that an earlier version saved for the section and its block.
    for stored in [
        r#"set "ui" { ui { pane_frames { rounded_corners true; }; }; }"#,
        r#"set "ui" "pane_frames" { pane_frames { rounded_corners true; }; }"#,
        r#"set "ui" "pane_frames" "rounded_corners" { rounded_corners true; }"#,
    ] {
        let stored = format!("configuration_edits {{ {stored}; }}");
        let config = Config::from_kdl(&stored, None).unwrap();
        assert!(config.ui.pane_frames.rounded_corners, "{stored}");

        // A plain write of the other flag, as `reconfigure --write` makes it, keeps this one.
        for on in [true, false] {
            let mut managed: KdlDocument = stored.parse().unwrap();
            let plain = format!("ui {{ pane_frames {{ hide_session_name {on}; }}; }}");
            crate::config::merge_kdl_fragment(&mut managed, &plain.parse().unwrap());
            let config = Config::from_kdl(&managed.to_string(), None).unwrap();
            assert!(config.ui.pane_frames.rounded_corners, "{managed}");
            assert_eq!(config.ui.pane_frames.hide_session_name, on, "{managed}");
        }
        // A plain write of the same flag replaces the edit.
        let mut managed: KdlDocument = stored.parse().unwrap();
        let plain = "ui { pane_frames { rounded_corners false; }; }";
        crate::config::merge_kdl_fragment(&mut managed, &plain.parse().unwrap());
        let config = Config::from_kdl(&managed.to_string(), None).unwrap();
        assert!(!config.ui.pane_frames.rounded_corners, "{managed}");
    }

    let mut managed: KdlDocument = "ui { pane_frames { rounded_corners true; }; }"
        .parse()
        .unwrap();
    let plain = "ui { pane_frames { hide_session_name true; }; }";
    crate::config::merge_kdl_fragment(&mut managed, &plain.parse().unwrap());
    let config = Config::from_kdl(&managed.to_string(), None).unwrap();
    assert!(config.ui.pane_frames.rounded_corners);
    assert!(config.ui.pane_frames.hide_session_name);
}

#[test]
fn managed_paths_list_what_saved_edits_set_or_remove() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = dir.path().join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    std::fs::write(dir.path().join("config.kdl"), "mouse_mode true\n").unwrap();
    let search = yinz_runtime::ConfigSearch::empty();
    let read = || Disk::read(None, Some(dir.path()), &search).unwrap();
    assert_eq!(read().managed().unwrap(), Vec::<Vec<String>>::new());
    std::fs::write(
        overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME),
        r#"mouse_mode false
configuration_edits {
    set "pane_frames" { pane_frames false; }
    remove "env" "OLD"
    set "terminal" "font_family" { font_family "Mono"; }
    set "keybinds" "normal" "bind:[\"Ctrl Shift a\",\"Alt b\"]" { bind "Ctrl Shift a" "Alt b" { Quit; }; }
    reset "theme"
    set "web" "port" { port 8123; }
    reset "web"
}
"#,
    )
    .unwrap();
    let binding = |key: &str| {
        let mut path = path(&["keybinds", "normal", &format!("bind:[\"{key}\"]")]);
        normalize_path(&mut path).unwrap();
        path
    };
    assert_eq!(
        read().managed().unwrap(),
        [
            path(&["pane_frames"]),
            path(&["env", "OLD"]),
            path(&["terminal", "font"]),
            binding("Ctrl Shift a"),
            binding("Alt b"),
        ]
    );
    assert!(managed_paths(r#"configuration_edits { set 1 { pane_frames true; }; }"#).is_err());
}

#[test]
fn templates_are_valid_edits() {
    let base = Config::from_kdl(
        r#"plugins { custom location="yinz:strider"; };
context_menu { "Copy it" { Copy; }; }"#,
        None,
    )
    .unwrap();
    let templates = templates(&base).unwrap();
    for (section, minimum) in [
        ("plugins", 4),
        ("plugin_runners", 1),
        ("load_plugins", 2),
        ("overlay_tab_plugins", 2),
        ("plugin_text_sizes", 2),
        ("context_menu", 2),
        ("env", 1),
        ("keybinds", 17),
    ] {
        let entries = &templates[section];
        assert!(entries.len() >= minimum, "{section}");
        for node in entries {
            let mut patch = block(&[section, &node.name], vec![]);
            patch.node = Some(node.clone());
            // Without a file to open, only the alias of an overlay tab can be checked.
            if node.name.starts_with("file:") {
                continue;
            }
            let config = apply(&base, std::slice::from_ref(&patch))
                .unwrap_or_else(|error| panic!("{section}/{}: {error}", node.name));
            let saved = document(&config).unwrap();
            // The host writes a file URL with an empty authority.
            let mut node = node.clone();
            if let Some(location) = node.properties.get_mut("location") {
                *location = json!(location.as_str().unwrap().replace("file:/", "file:///"));
            }
            assert_eq!(
                find_node(&saved, &patch.path),
                Some(&node),
                "{section}/{}",
                node.name
            );
        }
    }
    let properties = |section: &str| -> std::collections::BTreeSet<_> {
        templates[section]
            .iter()
            .flat_map(|node| node.properties.keys().map(String::as_str))
            .collect()
    };
    assert_eq!(
        properties("plugins"),
        ["branch", "commit", "entrypoint", "location", "repo", "tag"].into()
    );
    assert_eq!(properties("overlay_tab_plugins"), ["label"].into());
    assert_eq!(properties("context_menu"), ["shortcut"].into());

    let mut runner = templates["plugin_runners"][0].clone();
    let mut environment = templates["plugin_runners/*"][0].clone();
    environment.children = templates["plugin_runners/*/env"].clone();
    runner.children.push(environment);
    let mut patch = block(&["plugin_runners", &runner.name], vec![]);
    patch.node = Some(runner);
    let config = apply(&base, &[patch]).unwrap();
    assert_eq!(config.plugin_runners["new-runner"].env["NAME"], "");

    let mut nodes = templates.values().flatten();
    assert!(nodes.all(|node| node.name != "unbind"));
    assert!(!templates.keys().any(|pattern| pattern.starts_with("ui")));
}

#[test]
fn a_plugin_alias_keeps_its_title_option() {
    for (value, expected) in [
        (r#""Agents""#, "Agents"),
        (r#""true""#, "true"),
        (r#""7""#, "7"),
        ("7", "7"),
        ("true", "true"),
    ] {
        let source = format!(r#"plugins {{ web location="yinz:web" {{ title {value}; }}; }}"#);
        let config = Config::from_kdl(&source, None).unwrap();
        let read = |config: &Config| config.plugins.aliases["web"].configuration.inner().clone();
        assert_eq!(read(&config)["title"], expected);
        let written = config.to_string(false).unwrap();
        let written = Config::from_kdl(&written, None).unwrap();
        assert_eq!(read(&written), read(&config));
    }
}

/// The user did not type these mistakes in the palette, so the message has to say where they are.
#[test]
fn a_mistake_in_a_configuration_file_is_reported_with_its_file_and_line() {
    for (source, line, mistake) in [
        (
            "mouse_mode true\n\npane_frames {\n",
            3,
            "Expected closing '}'",
        ),
        (
            "mouse_mode true\ncopy_on_select maybe\n",
            2,
            "Failed to deserialize KDL node",
        ),
        (
            "mouse_mode true\r\ncopy_on_select \"maybe\"\r\n",
            2,
            "Property copy_on_select must be true or false",
        ),
    ] {
        for name in ["config.kdl", "config.d/extra.kdl"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, source).unwrap();
            let error = Disk::read(None, Some(dir.path()), &yinz_runtime::ConfigSearch::empty())
                .and_then(|disk| disk.preview(&[], &[]))
                .unwrap_err();
            let expected = format!("{}, line {line}: {mistake}", file.display());
            assert!(error.starts_with(&expected), "{error}");
        }
    }
}
