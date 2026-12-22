use super::*;
use std::fs;
use std::path::{Path, PathBuf};
use yinz_types::input::plugins::PluginTag;

const COMPACT: PluginTextSize = PluginTextSize::COMPACT;
const NORMAL: PluginTextSize = PluginTextSize::NORMAL;

fn parse(text: &str) -> Config {
    Config::from_kdl(text, None).unwrap_or_else(|error| panic!("{text}: {error:?}"))
}

fn resolved(config: &Config, directories: &[&Path]) -> ResolvedPluginTextSizes {
    resolve(
        &config.plugin_text_sizes,
        &config.plugins,
        directories.iter().copied(),
    )
}

/// Create `<root>/<name>/plugin.kdl` and return the identity the host gives it.
fn install(root: &Path, name: &str) -> RunPluginLocation {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.kdl"), "").unwrap();
    RunPluginLocation::File(dir.canonicalize().unwrap().join("plugin.kdl"))
}

fn builtin(tag: &str) -> RunPluginLocation {
    RunPluginLocation::Yinz(PluginTag::new(tag))
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    (dir, path)
}

#[test]
fn entries_parse_and_later_layers_replace_them_by_name() {
    let base = parse(r#"plugin_text_sizes { strider "compact"; tab-bar "compact"; }"#);
    assert_eq!(
        base.plugin_text_sizes,
        [("strider".into(), COMPACT), ("tab-bar".into(), COMPACT)].into()
    );
    let layered = Config::from_kdl(
        r#"plugin_text_sizes { strider "normal"; link "compact"; }"#,
        Some(base.clone()),
    )
    .unwrap();
    assert_eq!(
        layered.plugin_text_sizes,
        [
            ("link".into(), COMPACT),
            ("strider".into(), NORMAL),
            ("tab-bar".into(), COMPACT)
        ]
        .into()
    );
    let untouched = Config::from_kdl("plugin_text_sizes {}", Some(base.clone())).unwrap();
    assert_eq!(untouched.plugin_text_sizes, base.plugin_text_sizes);
}

#[test]
fn alias_url_and_git_names_round_trip() {
    let git = "git://plugin?repo=https%3A%2F%2Fexample.com%2Fa.git&entrypoint=plugin.kdl";
    let config = parse(&format!(
        r#"plugin_text_sizes {{ strider "compact"; "file:/a b/plugin.kdl" "normal"; "yinz:tab-bar" "compact"; {git:?} "compact"; }}"#
    ));
    assert_eq!(config.plugin_text_sizes.len(), 4);
    let decoded = parse(&config.to_string(false).unwrap());
    assert_eq!(decoded.plugin_text_sizes, config.plugin_text_sizes);
    assert!(!parse("")
        .to_string(false)
        .unwrap()
        .contains("plugin_text_sizes"));

    let sizes = resolved(&config, &[]);
    let location = yinz_runtime::plugin_location::git_location(git).unwrap();
    assert_eq!(sizes.sizes.get(&location), Some(&COMPACT));
}

#[test]
fn malformed_entries_are_rejected_where_they_stand() {
    for text in [
        "plugin_text_sizes",
        "plugin_text_sizes \"compact\" {}",
        "plugin_text_sizes size=\"compact\" {}",
        "plugin_text_sizes { strider; }",
        "plugin_text_sizes { strider \"small\"; }",
        "plugin_text_sizes { strider \"85%\"; }",
        "plugin_text_sizes { strider \"0125%\"; }",
        "plugin_text_sizes { strider \"+125%\"; }",
        "plugin_text_sizes { strider \"125\"; }",
        "plugin_text_sizes { strider 125; }",
        "plugin_text_sizes { strider 1; }",
        "plugin_text_sizes { strider \"compact\" \"compact\"; }",
        "plugin_text_sizes { strider size=\"compact\"; }",
        "plugin_text_sizes { strider \"compact\" { child; }; }",
        "plugin_text_sizes { \"\" \"compact\"; }",
        "plugin_text_sizes { \"old.scm\" \"compact\"; }",
        "plugin_text_sizes { \"file:/old.scm\" \"compact\"; }",
        "plugin_text_sizes { \"git://plugin\" \"compact\"; }",
        "plugin_text_sizes {}\nplugin_text_sizes {}",
    ] {
        match Config::from_kdl(text, None) {
            Err(ConfigError::KdlError(error)) => assert!(error.offset.is_some(), "{text}"),
            other => panic!("{text}: {:?}", other.map(|config| config.plugin_text_sizes)),
        }
    }
}

#[test]
fn an_alias_and_its_manifest_path_are_one_plugin() {
    let (_dir, root) = root();
    let panel = install(&root, "panel");
    let path = root.join("panel");
    let config = parse(&format!(
        r#"plugins {{ panel location="file:{0}"; }}
        plugin_text_sizes {{ panel "compact"; "file:{0}/plugin.kdl" "compact"; }}"#,
        path.display()
    ));
    let resolved = resolved(&config, &[]);
    assert_eq!(resolved.sizes, [(panel, COMPACT)].into());
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
}

#[test]
fn relative_entries_resolve_through_the_plugin_directories_in_order() {
    let (_dir, root) = root();
    let (user, site) = (root.join("user"), root.join("site"));
    let in_user = install(&user, "panel");
    install(&site, "panel");
    let in_site = install(&site, "other");
    let config = parse(
        r#"plugins { named location="file:other"; }
        plugin_text_sizes { "file:panel" "compact"; named "compact"; }"#,
    );
    let sizes = resolved(&config, &[&user, &site]);
    assert_eq!(sizes.sizes, [(in_user, COMPACT), (in_site, COMPACT)].into());
    assert!(sizes.warnings.is_empty(), "{:?}", sizes.warnings);

    let without = resolved(&config, &[]);
    assert!(without.sizes.is_empty());
    assert_eq!(without.warnings.len(), 2);
    assert!(without.warnings[0].contains("\"file:panel\""));
}

#[test]
fn the_declared_path_wins_over_the_plugin_directories() {
    let (_dir, root) = root();
    let user = root.join("user");
    install(&user, "panel");
    let declared = install(&root.join("declared"), "panel");
    let mut config = parse(r#"plugin_text_sizes { panel "compact"; }"#);
    config.plugins.aliases.insert(
        "panel".into(),
        yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            "file:panel",
            Some(root.join("declared")),
        )
        .unwrap(),
    );
    assert_eq!(
        resolved(&config, &[&user]).sizes,
        [(declared, COMPACT)].into()
    );
}

#[test]
fn names_that_meet_in_a_plugin_directory_can_disagree() {
    let (_dir, root) = root();
    let panel = install(&root, "panel");
    let config = parse(&format!(
        r#"plugins {{ named location="file:panel"; }}
        plugin_text_sizes {{ named "compact"; "file:{}/panel/plugin.kdl" "normal"; }}"#,
        root.display()
    ));
    let resolved = resolved(&config, &[&root]);
    assert_eq!(resolved.sizes, [(panel, NORMAL)].into());
    assert_eq!(resolved.warnings.len(), 1);
}

#[test]
fn disagreeing_entries_leave_the_plugin_normal_in_any_order() {
    for (alias, first, second) in [
        ("a", "compact", "normal"),
        ("a", "normal", "compact"),
        ("z", "compact", "normal"),
        ("z", "normal", "compact"),
    ] {
        let config = parse(&format!(
            r#"plugins {{ {alias} location="yinz:strider"; }}
            plugin_text_sizes {{ {alias} "{first}"; "yinz:strider" "{second}"; tab-bar "compact"; "yinz:tab-bar" "compact"; }}"#,
        ));
        let resolved = resolved(&config, &[]);
        assert_eq!(resolved.sizes.get(&builtin("strider")), Some(&NORMAL));
        assert_eq!(resolved.sizes.get(&builtin("tab-bar")), Some(&COMPACT));
        let [conflict, unknown] = &resolved.warnings[..] else {
            panic!("{:?}", resolved.warnings);
        };
        // `tab-bar` is no alias here.
        assert!(conflict.contains("tab-bar") || unknown.contains("tab-bar"));
        let conflict = resolved
            .warnings
            .iter()
            .find(|warning| warning.contains("disagree"))
            .unwrap();
        assert!(conflict.contains(&format!("{alias:?}")) && conflict.contains("yinz:strider"));
    }
}

#[test]
fn an_entry_that_names_no_plugin_is_skipped_alone() {
    let config = parse(
        r#"plugin_text_sizes {
            missing "compact"
            "yinz:does-not-exist" "compact"
            "file:/does/not/exist/plugin.kdl" "compact"
            "https://example.com/plugin.kdl" "compact"
            "yinz:strider" "compact"
        }"#,
    );
    let resolved = resolved(&config, &[]);
    assert_eq!(resolved.sizes, [(builtin("strider"), COMPACT)].into());
    assert_eq!(resolved.warnings.len(), 4);
}

#[cfg(unix)]
#[test]
fn a_target_that_becomes_a_retired_script_still_decodes() {
    let (_dir, root) = root();
    install(&root, "panel");
    fs::write(root.join("old.scm"), "").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(root.join("panel"), &link).unwrap();
    let config = parse(&format!(
        r#"plugin_text_sizes {{ "file:{}" "compact"; "yinz:strider" "compact"; }}"#,
        link.display()
    ));
    assert_eq!(resolved(&config, &[]).sizes.len(), 2);

    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(root.join("old.scm"), &link).unwrap();
    let decoded = parse(&config.to_string(false).unwrap());
    assert_eq!(decoded.plugin_text_sizes, config.plugin_text_sizes);
    let resolved = resolved(&decoded, &[]);
    assert_eq!(resolved.sizes, [(builtin("strider"), COMPACT)].into());
    assert_eq!(resolved.warnings.len(), 1);
}

#[test]
fn a_configuration_whose_aliases_changed_after_parsing_still_decodes() {
    let (_dir, root) = root();
    install(&root, "a");
    let b = install(&root, "b");
    let mut config = parse(&format!(
        r#"plugins {{ panel location="file:{0}/a"; }}
        plugin_text_sizes {{ panel "compact"; "file:{0}/b" "normal"; }}"#,
        root.display()
    ));
    let check = |config: &Config| {
        let decoded = parse(&config.to_string(false).unwrap());
        assert_eq!(decoded.plugin_text_sizes, config.plugin_text_sizes);
        let sizes = resolved(config, &[]);
        assert_eq!(resolved(&decoded, &[]), sizes);
        sizes
    };
    assert_eq!(check(&config).sizes.len(), 2);

    let shared = parse(&format!(
        r#"plugins {{ panel location="file:{}/b"; }}"#,
        root.display()
    ));
    config.plugins.merge(shared.plugins);
    let conflict = check(&config);
    assert_eq!(conflict.sizes, [(b.clone(), NORMAL)].into());
    assert_eq!(conflict.warnings.len(), 1);

    config.plugins.aliases.remove("panel");
    assert_eq!(check(&config).sizes, [(b, NORMAL)].into());
}

#[test]
fn the_editor_edits_entries_and_accepts_a_conflicting_alias() {
    use crate::editor::{apply, document, node_key, SECTIONS};
    use yinz_types::configuration::{Node, Patch};
    assert!(SECTIONS.contains(&"plugin_text_sizes"));
    let entry = |name: &str, size: &str| Node {
        name: name.into(),
        arguments: vec![size.into()],
        properties: Default::default(),
        children: vec![],
    };
    let patch = |path: &[&str], node| Patch {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        node,
        reset: false,
    };
    let config = parse(r#"plugins { files location="yinz:tab-bar"; }"#);
    let edited = apply(
        &config,
        &[
            patch(
                &["plugin_text_sizes", "files"],
                Some(entry("files", "compact")),
            ),
            patch(
                &["plugin_text_sizes", "yinz:strider"],
                Some(entry("yinz:strider", "normal")),
            ),
        ],
    )
    .unwrap();
    assert_eq!(edited.plugin_text_sizes.len(), 2);
    let section = document(&edited)
        .unwrap()
        .into_iter()
        .find(|node| node.name == "plugin_text_sizes")
        .unwrap();
    assert_eq!(
        section.children.iter().map(node_key).collect::<Vec<_>>(),
        ["files", "yinz:strider"]
    );

    let mut alias = entry("files", "x");
    alias.arguments.clear();
    alias
        .properties
        .insert("location".into(), "yinz:strider".into());
    let conflicting = apply(&edited, &[patch(&["plugins", "files"], Some(alias))]).unwrap();
    assert_eq!(resolved(&conflicting, &[]).warnings.len(), 1);

    let removed = apply(&edited, &[patch(&["plugin_text_sizes", "files"], None)]).unwrap();
    assert_eq!(
        removed.plugin_text_sizes,
        [("yinz:strider".into(), NORMAL)].into()
    );
    let cleared = apply(&edited, &[patch(&["plugin_text_sizes"], None)]).unwrap();
    assert!(cleared.plugin_text_sizes.is_empty());
    assert!(apply(
        &config,
        &[patch(
            &["plugin_text_sizes", "files"],
            Some(entry("files", "tiny"))
        )]
    )
    .is_err());
}

#[test]
fn every_text_size_has_a_percentage_and_two_have_names() {
    for percent in [50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300] {
        let config = parse(&format!(r#"plugin_text_sizes {{ strider "{percent}%"; }}"#));
        let size = config.plugin_text_sizes["strider"];
        assert_eq!(size.scale().percent(), percent);
        let written = config.to_string(false).unwrap();
        let name = match percent {
            80 => "compact".to_owned(),
            100 => "normal".to_owned(),
            _ => format!("{percent}%"),
        };
        assert!(
            written.contains(&format!("strider \"{name}\"")),
            "{written}"
        );
        assert_eq!(parse(&written).plugin_text_sizes, config.plugin_text_sizes);
    }
    let Err(ConfigError::KdlError(error)) =
        Config::from_kdl(r#"plugin_text_sizes { strider "85%"; }"#, None)
    else {
        panic!("85% is not a text size");
    };
    for accepted in ["\"compact\"", "\"normal\"", "\"50%\"", "\"300%\""] {
        assert!(error.error_message.contains(accepted), "{error:?}");
    }
}
