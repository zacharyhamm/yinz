use super::{PluginConfig, RunPlugin, RunPluginLocation};
use std::fs;
use tempfile::tempdir;
use yinz_types::data::PluginTag;

#[test]
fn legacy_scheme_refuses_all_typed_path_fields() {
    for field in 0..3 {
        let mut run = RunPlugin {
            location: RunPluginLocation::File("plugin.kdl".into()),
            ..Default::default()
        };
        match field {
            0 => run.location = RunPluginLocation::File("old.scm".into()),
            1 => run.relative_path = Some("old.ss".into()),
            _ => run.declared_path = Some("old.sld".into()),
        }
        assert!(PluginConfig::select_in(&run, [])
            .unwrap_err()
            .to_string()
            .contains("plugin.kdl"));
    }
}

fn builtin_plugin(name: &str) -> PluginConfig {
    PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new(name)),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn agent_exit_is_client_specific() {
    assert!(!builtin_plugin("agent-exit").is_shared());
}

#[test]
fn file_finder_has_one_driver_per_launch_even_when_sharing_is_disabled() {
    let mut plugin = builtin_plugin("file-finder");
    assert!(plugin.is_shared());
    plugin
        .initial_userspace_configuration
        .insert("shared", "false");
    assert!(plugin.is_shared());
    assert!(!file_plugin("file-finder").is_shared());
}

/// Each client of a per-client duplicate would launch its own agent for one press.
#[test]
fn agent_duplication_has_one_driver_per_launch_even_when_sharing_is_disabled() {
    let mut plugin = builtin_plugin("new-agent");
    plugin
        .initial_userspace_configuration
        .insert("duplicate_focused", "true");
    assert!(plugin.is_shared());
    plugin
        .initial_userspace_configuration
        .insert("shared", "false");
    assert!(plugin.is_shared());
    assert!(!file_plugin("new-agent").is_shared());
}

fn file_plugin(name: &str) -> PluginConfig {
    let dir = tempdir().unwrap();
    let path = dir.path().join(name).join("plugin.kdl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "runner \"exec\"\ncommand \"demo\"\n").unwrap();
    PluginConfig::select_in(
        &RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        },
        [],
    )
    .unwrap()
}

#[test]
fn registered_builtin_tags_pass_config_validation() {
    for &tag in yinz_runtime::consts::BUILTIN_PLUGIN_NAMES {
        let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            &format!("yinz:{tag}"),
            None,
        )
        .unwrap();
        let plugin = PluginConfig::select_in(&run, []).unwrap();
        assert!(plugin.is_builtin(), "{tag}");
        assert_eq!(
            plugin.location,
            RunPluginLocation::Yinz(PluginTag::new(tag))
        );
        assert_eq!(plugin.path, std::path::Path::new(tag));
    }
}

#[test]
fn unknown_builtin_tag_is_rejected_even_with_a_matching_file() {
    let plugin_dir = tempdir().unwrap();
    for name in ["unknown", "unknown.scm"] {
        fs::write(plugin_dir.path().join(name), "(define impostor #t)").unwrap();
    }
    let run =
        yinz_runtime::plugin_location::run_plugin_from_url_with_cwd("yinz:unknown", None).unwrap();
    let error = PluginConfig::select_in(&run, [plugin_dir.path()])
        .unwrap_err()
        .to_string();
    assert_eq!(error, "unknown builtin unknown");
}

/// Builtin source lookup is reserved for the installed tree.
#[test]
fn a_builtin_tag_is_never_read_from_the_user_plugin_directory() {
    let plugin_dir = tempdir().unwrap();
    for name in yinz_runtime::consts::BUILTIN_PLUGIN_NAMES {
        fs::write(plugin_dir.path().join(name), "-- impostor").unwrap();
        fs::write(plugin_dir.path().join(format!("{name}.scm")), "-- impostor").unwrap();
        let plugin = builtin_plugin(name);
        assert!(plugin.is_builtin());
    }
    assert!(!file_plugin("context-menu").is_builtin());
}

#[test]
fn builtin_resolution_config() {
    use crate::config::Config;
    use yinz_runtime::builtins::lookup;
    use yinz_runtime::plugin_location::run_plugin_or_alias_from_url;

    let dir = tempdir().unwrap();
    let path = dir.path().join("plugin.kdl");
    let file = url::Url::from_file_path(&path).unwrap();
    fs::write(&path, "(define sentinel #t)").unwrap();
    let config = Config::from_kdl(
        &format!(
            r#"plugins {{
                retired location="yinz:%61gent-opencode"
                scheme location="yinz:%6cink" {{ keep "base"; override "base"; }}
                repl-alias location="yinz:repl"
                sdk location="yinz:%74est-fixture"
                unbound location="yinz:test-fixture-unknown"
                explicit location="{file}"
            }}"#
        ),
        None,
    )
    .unwrap();
    let select = |name| {
        let mut target = run_plugin_or_alias_from_url(
            name,
            &Some([("override".into(), "caller".into())].into()),
            Some(&config.plugins),
            None,
        )
        .unwrap();
        if let yinz_types::input::layout::RunPluginOrAlias::Alias(alias) = &mut target {
            alias.initial_cwd = Some(dir.path().to_owned());
            target.populate_run_plugin_if_needed(&config.plugins);
        }
        PluginConfig::select_in(&target.get_run_plugin().unwrap(), [dir.path()])
    };
    let scheme = select("scheme").unwrap();
    assert_eq!(scheme.location, builtin_plugin("link").location);
    assert_eq!(scheme.path, std::path::Path::new("link"));
    assert_eq!(scheme.initial_cwd.as_deref(), Some(dir.path()));
    assert_eq!(
        scheme.initial_userspace_configuration.inner()["keep"],
        "base"
    );
    assert_eq!(
        scheme.initial_userspace_configuration.inner()["override"],
        "caller"
    );
    assert_eq!(lookup("repl"), None);
    assert_eq!(
        select("repl-alias").unwrap_err().to_string(),
        "unknown builtin repl"
    );
    assert_eq!(
        select("retired").unwrap_err().to_string(),
        "unknown builtin agent-opencode"
    );
    let explicit = select("explicit").unwrap();
    assert_eq!(
        explicit.location,
        RunPluginLocation::File(path.canonicalize().unwrap())
    );
    assert!(explicit.manifest.is_some());
    fs::write(dir.path().join("unknown.scm"), "(define impostor #t)").unwrap();
    assert_eq!(
        select("yinz:unknown").unwrap_err().to_string(),
        "unknown builtin unknown"
    );

    for (alias, tag) in [("sdk", "test-fixture"), ("unbound", "test-fixture-unknown")] {
        assert!(!yinz_runtime::builtins::BUILTIN_PLUGIN_NAMES.contains(&tag));
        assert!(!yinz_runtime::builtins::BUILTINS
            .iter()
            .any(|entry| entry.tag == tag));
        match lookup(tag) {
            Some(entry) => {
                let plugin = select(alias).unwrap();
                assert_eq!(entry.tag, tag);
                assert_eq!(
                    plugin.location,
                    RunPluginLocation::Yinz(PluginTag::new(tag))
                );
                assert_eq!(plugin.path, std::path::Path::new(tag));
            },
            None => assert_eq!(
                select(alias).unwrap_err().to_string(),
                format!("unknown builtin {tag}")
            ),
        }
    }
}
