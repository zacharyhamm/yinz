use crate::config::Config;

#[test]
fn defaults_replacement_empty_and_round_trip() {
    let default = Config::from_kdl("", None).unwrap();
    let tabs = default.resolved_overlay_tab_plugins().unwrap();
    assert!(tabs.is_empty());
    let custom = Config::from_kdl(
        r#"
        plugins { custom location="file:custom/plugin.kdl" { cwd "/work"; setting "value"; }; }
        overlay_tab_plugins { "yinz:strider"; custom label="Custom"; }
    "#,
        Some(default),
    )
    .unwrap();
    let tabs = custom.resolved_overlay_tab_plugins().unwrap();
    assert_eq!(tabs[0].label, "yinz:strider");
    assert_eq!(tabs[1].location, "file:custom/plugin.kdl");
    assert_eq!(
        tabs[1].initial_cwd.as_deref(),
        Some(std::path::Path::new("/work"))
    );
    assert_eq!(
        tabs[1].configuration.get("setting").map(String::as_str),
        Some("value")
    );
    let roundtrip = Config::from_kdl(&custom.to_string(false).unwrap(), None).unwrap();
    assert_eq!(roundtrip.overlay_tab_plugins, custom.overlay_tab_plugins);
    assert_eq!(roundtrip.resolved_overlay_tab_plugins().unwrap(), tabs);
    assert_eq!(
        Config::from_kdl("mouse_mode false", Some(custom.clone()))
            .unwrap()
            .overlay_tab_plugins,
        custom.overlay_tab_plugins
    );
    let empty = Config::from_kdl("overlay_tab_plugins {}", Some(custom)).unwrap();
    assert!(empty.resolved_overlay_tab_plugins().unwrap().is_empty());
    assert!(Config::from_kdl(&empty.to_string(false).unwrap(), None)
        .unwrap()
        .resolved_overlay_tab_plugins()
        .unwrap()
        .is_empty());
}

#[test]
fn invalid_entries_and_resolved_duplicates_have_diagnostics() {
    for text in [
        "overlay_tab_plugins { missing; }",
        "overlay_tab_plugins { \"yinz:does-not-exist\"; }",
        "overlay_tab_plugins { \"file:/plugin.wasm\"; }",
        "overlay_tab_plugins { \"https://example.com/a/plugin.kdl\"; }",
        "overlay_tab_plugins { \"yinz:strider\" label=1; }",
        "overlay_tab_plugins { \"yinz:strider\" label=\"\"; }",
        "overlay_tab_plugins { \"yinz:strider\" unexpected=true; }",
        "overlay_tab_plugins { \"yinz:strider\"; \"yinz:strider\"; }",
        "plugins { files location=\"yinz:strider\"; } overlay_tab_plugins { files; \"yinz:strider\"; }",
        "overlay_tab_plugins {}\noverlay_tab_plugins {}",
    ] {
        assert!(Config::from_kdl(text, None).is_err(), "{text}");
    }
    let missing = r#"overlay_tab_plugins { "file:/gone/plugin.kdl"; }"#;
    let error = Config::from_kdl(missing, None).unwrap_err();
    let error = crate::editor::validation_error(error);
    let expected = "Cannot use the overlay tab file:/gone/plugin.kdl: \
        failed to find the plugin '/gone/plugin.kdl'";
    assert!(error.starts_with(expected), "{error}");
}

#[test]
fn editor_replaces_ordered_entries_and_preserves_alias_configuration() {
    use crate::editor;
    use yinz_types::configuration::Patch;
    let config = Config::from_kdl(
        r#"plugins { custom location="file:custom/plugin.kdl" { setting "value"; }; }"#,
        None,
    )
    .unwrap();
    let replacement = Config::from_kdl(
        r#"overlay_tab_plugins { custom label="C"; "yinz:strider" label="T"; }"#,
        Some(config.clone()),
    )
    .unwrap();
    let node = editor::document(&replacement)
        .unwrap()
        .into_iter()
        .find(|node| node.name == "overlay_tab_plugins")
        .unwrap();
    let result = editor::apply(
        &config,
        &[Patch {
            path: vec!["overlay_tab_plugins".into()],
            node: Some(node),
            reset: false,
        }],
    )
    .unwrap();
    assert_eq!(result.overlay_tab_plugins, replacement.overlay_tab_plugins);
    assert_eq!(
        result.resolved_overlay_tab_plugins().unwrap()[0].configuration["setting"],
        "value"
    );
    assert!(editor::document(&config)
        .unwrap()
        .iter()
        .any(|node| node.name == "overlay_tab_plugins" && node.children.is_empty()));
}

#[test]
fn editor_validates_alias_changes_and_overlay_changes_as_one_batch() {
    use crate::editor;
    use yinz_types::configuration::Patch;
    let base = Config::default();
    let wanted = Config::from_kdl(
        r#"
        plugins { custom location="file:custom/plugin.kdl"; }
        overlay_tab_plugins { custom; }
    "#,
        None,
    )
    .unwrap();
    let patches: Vec<_> = editor::document(&wanted)
        .unwrap()
        .into_iter()
        .filter(|node| matches!(node.name.as_str(), "plugins" | "overlay_tab_plugins"))
        .map(|node| Patch {
            path: vec![node.name.clone()],
            node: Some(node),
            reset: false,
        })
        .collect();
    let result = editor::apply(&base, &patches).unwrap();
    assert_eq!(
        result.resolved_overlay_tab_plugins().unwrap(),
        wanted.resolved_overlay_tab_plugins().unwrap()
    );
    assert!(editor::apply(
        &result,
        &[Patch {
            path: vec!["plugins".into(), "custom".into()],
            node: None,
            reset: false
        }]
    )
    .is_err());
}

#[test]
fn relative_overlay_alias_loads_from_user_plugin_directory() {
    use crate::plugins::PluginConfig;
    use yinz_runtime::plugin_location::run_plugin_from_url;

    let plugins = tempfile::tempdir().unwrap();
    let name = format!(
        "{}-overlay/plugin.kdl",
        plugins.path().file_name().unwrap().to_str().unwrap()
    );
    assert!(!std::path::Path::new(&name).exists());
    let source = "runner \"exec\"\ncommand \"demo\"\n";
    std::fs::create_dir_all(plugins.path().join(&name).parent().unwrap()).unwrap();
    std::fs::write(plugins.path().join(&name), source).unwrap();
    let config = Config::from_kdl(
        &format!(
            r#"
            plugins {{ custom location="file:{name}"; }}
            overlay_tab_plugins {{ custom; }}
        "#
        ),
        None,
    )
    .unwrap();
    let descriptor = config.resolved_overlay_tab_plugins().unwrap().remove(0);
    assert_eq!(descriptor.location, format!("file:{name}"));
    let run = run_plugin_from_url(&descriptor.location).unwrap();
    assert_eq!(
        PluginConfig::resolve_in(&run, [plugins.path()])
            .unwrap()
            .manifest
            .unwrap()
            .selected,
        plugins.path().join(name)
    );
}

#[test]
fn equivalent_relative_and_absolute_overlay_plugins_are_duplicates() {
    let root = tempfile::tempdir_in(".").unwrap();
    let absolute = root.path().canonicalize().unwrap().join("plugin.kdl");
    std::fs::write(&absolute, "runner \"exec\"\ncommand \"demo\"\n").unwrap();
    let error = Config::from_kdl(
        &format!(
            r#"overlay_tab_plugins {{ "file:{}/plugin.kdl"; "file:{}"; }}"#,
            root.path().file_name().unwrap().to_str().unwrap(),
            absolute.display()
        ),
        None,
    )
    .unwrap_err();
    assert!(
        format!("{error:?}").contains("Duplicate resolved plugin"),
        "{error:?}"
    );
}

#[test]
fn manifest_location_overlay_duplicates() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let tools = tmp.path().join("tools");
    let other = tmp.path().join("other");
    for dir in [&tools, &other] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("launch"), "").unwrap();
        fs::write(
            dir.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./launch\"\n",
        )
        .unwrap();
    }
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&tools, &link).unwrap();
    let literal = format!("file:{}", tools.display());
    let parse = |target: &std::path::Path, reverse| {
        let tabs = if reverse {
            format!("panel; \"{literal}\";")
        } else {
            format!("\"{literal}\"; panel;")
        };
        Config::from_kdl(
            &format!(
                r#"plugins {{ panel location="file:{}" {{ cwd "/work"; setting "ok"; }}; }}
overlay_tab_plugins {{ {tabs} }}"#,
                target.display()
            ),
            None,
        )
    };
    for dir in [&tools, &link] {
        for reverse in [false, true] {
            let error = format!("{:?}", parse(&dir.join("plugin.kdl"), reverse).unwrap_err());
            assert!(
                error.contains(&format!(
                    "Duplicate resolved plugin in overlay_tab_plugins: {}",
                    if reverse { &literal } else { "panel" }
                )),
                "{error}"
            );
        }
    }
    for target in [other.join("plugin.kdl"), other.clone()] {
        let config = parse(&target, false).unwrap();
        let saved = Config::from_kdl(&config.to_string(false).unwrap(), None).unwrap();
        assert_eq!(saved.overlay_tab_plugins, config.overlay_tab_plugins);
        let tabs = saved.resolved_overlay_tab_plugins().unwrap();
        assert_eq!(tabs, config.resolved_overlay_tab_plugins().unwrap());
        assert_eq!(tabs[0].label, literal);
        assert_eq!(tabs[1].label, "panel");
        assert_eq!(tabs[1].configuration["setting"], "ok");
        assert_eq!(tabs[1].initial_cwd, Some("/work".into()));
    }
}

#[test]
fn manifest_location_lazy_overlay() {
    let config = Config::from_kdl(
        r#"plugins { panel location="file:missing.wasm/plugin.kdl"; }
overlay_tab_plugins { "file:missing.wasm"; panel; }"#,
        None,
    )
    .unwrap();
    let saved = Config::from_kdl(&config.to_string(false).unwrap(), None).unwrap();
    let tabs = saved.resolved_overlay_tab_plugins().unwrap();
    assert_eq!(tabs[0].location, "file:missing.wasm");
    assert_eq!(tabs[1].location, "file:missing.wasm/plugin.kdl");
}

#[test]
fn legacy_scheme_overlay_cannot_bind_a_matching_alias() {
    let error = Config::from_kdl(
        r#"
        plugins { "old.scm" location="yinz:strider"; }
        overlay_tab_plugins { "old.scm"; }
    "#,
        None,
    )
    .unwrap_err()
    .diagnostic_message();
    assert!(
        error.contains("old.scm") && error.contains("plugin.kdl"),
        "{error}"
    );
}
