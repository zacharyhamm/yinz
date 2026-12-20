use super::{PluginConfig, RunPlugin, RunPluginLocation};
use std::fs;
use tempfile::tempdir;
use yinz_types::data::PluginTag;

#[test]
fn steel_sources_resolve_by_extension_and_user_plugin_directory() {
    let plugins = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for extension in ["scm", "ss", "sld"] {
        let name = format!("keys.{extension}");
        let source = "(define (update event) #f)";
        fs::write(plugins.path().join(&name), source).unwrap();
        let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            &format!("file:{name}"),
            Some(cwd.path().to_owned()),
        )
        .unwrap();
        let plugin = PluginConfig::from_run_plugin(&run).unwrap();
        assert_eq!(
            plugin.resolve_source(Some(plugins.path())).unwrap(),
            (plugins.path().join(&name), source.to_owned())
        );
        let explicit = cwd.path().join(&name);
        assert!(file_plugin(explicit.to_str().unwrap())
            .resolve_source(Some(plugins.path()))
            .is_err());
        fs::write(&explicit, "(define explicit #t)").unwrap();
        assert_eq!(
            plugin.resolve_source(Some(plugins.path())).unwrap().1,
            "(define explicit #t)"
        );
    }
}

#[test]
fn deferred_home_paths_expand_on_the_loading_host() {
    let deferred =
        yinz_runtime::plugin_location::run_plugin_from_url_unresolved("file:~/keys.scm", None)
            .map(|run| PluginConfig::from_run_plugin(&run).unwrap())
            .unwrap();
    assert_eq!(deferred.location, RunPluginLocation::File(deferred.path));
    assert!(deferred.location.to_string().starts_with('/'));
}

#[test]
fn existing_relative_absolute_and_symlink_sources_share_a_canonical_identity() {
    let cwd = std::env::current_dir().unwrap();
    let directory = tempfile::tempdir_in(&cwd).unwrap();
    let relative = directory
        .path()
        .strip_prefix(&cwd)
        .unwrap()
        .join("keys.scm");
    fs::write(&relative, "(void)").unwrap();
    let absolute = relative.canonicalize().unwrap();
    let link = relative.with_file_name("linked.scm");
    std::os::unix::fs::symlink(&absolute, &link).unwrap();

    assert!(relative.is_relative());
    for path in [&relative, &absolute, &link] {
        let run = yinz_runtime::plugin_location::run_plugin_from_url_unresolved(
            &format!("file:{}", path.display()),
            None,
        )
        .unwrap();
        let plugin = PluginConfig::from_run_plugin(&run).unwrap();
        assert_eq!(plugin.location, RunPluginLocation::File(absolute.clone()));
        assert_eq!(
            &plugin.path, path,
            "source lookup retains the declared path"
        );
        assert_eq!(plugin.relative_path, run.relative_path);
        assert_eq!(run.declared_path.as_ref(), Some(path));
    }
}

#[test]
fn missing_sources_preserve_location_and_relative_fallback_metadata() {
    let cwd = std::env::current_dir().unwrap();
    let directory = tempfile::tempdir_in(&cwd).unwrap();
    let missing = directory
        .path()
        .strip_prefix(&cwd)
        .unwrap()
        .join("keys.scm");
    let mut run = yinz_runtime::plugin_location::run_plugin_from_url_unresolved(
        &format!("file:{}", missing.display()),
        None,
    )
    .unwrap();
    // A retained identity may differ from its declaration after the source disappears.
    for location in [missing.clone(), missing.with_file_name("retained.scm")] {
        run.location = RunPluginLocation::File(location);
        let plugin = PluginConfig::from_run_plugin(&run).unwrap();
        assert_eq!(plugin.location, run.location);
        assert_eq!(plugin.path, missing);
        assert_eq!(plugin.relative_path, run.relative_path);
    }
}

#[test]
fn unsupported_source_extensions_are_rejected() {
    for name in [
        "keys",
        "keys.wasm",
        "keys.js",
        "keys.ts",
        "keys.mjs",
        "keys.mts",
        "keys.SCM",
    ] {
        assert!(
            PluginConfig::from_run_plugin(&RunPlugin {
                location: RunPluginLocation::File(name.into()),
                ..Default::default()
            })
            .is_none(),
            "{name}"
        );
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
    assert!(!file_plugin("file-finder.scm").is_shared());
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
    assert!(!file_plugin("new-agent.scm").is_shared());
}

fn file_plugin(path: &str) -> PluginConfig {
    PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(std::path::PathBuf::from(path)),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn a_script_plugin_is_found_in_the_user_plugin_dir_by_name() {
    let plugin_dir = tempdir().unwrap();
    fs::write(plugin_dir.path().join("keys.scm"), "-- from the dir").unwrap();

    assert_eq!(
        file_plugin("keys.scm")
            .resolve_source(Some(plugin_dir.path()))
            .unwrap(),
        (
            plugin_dir.path().join("keys.scm"),
            "-- from the dir".to_owned()
        )
    );
}

/// A plugin as the `yinz plugin -- file:keys.scm` path builds one: the URL was relative, so
/// the cwd has already been joined onto it and the path is absolute by now. Only
/// `relative_path` still knows the plugin was named `keys.scm`, and without it the folder
/// would be searched for `$cwd/keys.scm` - which `Path::join` returns unchanged, so nothing
/// in the folder could ever match.
#[test]
fn a_relative_url_launched_from_elsewhere_is_found_in_the_user_plugin_dir() {
    let plugin_dir = tempdir().unwrap();
    fs::write(plugin_dir.path().join("keys.scm"), "-- from the dir").unwrap();
    let cwd = tempdir().unwrap();

    let (location, relative_path) =
        yinz_runtime::plugin_location::parse_plugin_location_with_relative(
            "file:keys.scm",
            Some(cwd.path().to_owned()),
        )
        .unwrap();
    assert!(
        matches!(&location, RunPluginLocation::File(path) if path.is_absolute()),
        "the cwd should already have been joined on: {location:?}"
    );
    let plugin = PluginConfig::from_run_plugin(&RunPlugin {
        location,
        relative_path,
        ..Default::default()
    })
    .unwrap();

    assert_eq!(
        plugin.resolve_source(Some(plugin_dir.path())).unwrap(),
        (
            plugin_dir.path().join("keys.scm"),
            "-- from the dir".to_owned()
        )
    );
}

/// The other half of the same rule, and the reason relativity is carried rather than the
/// file name simply being retried: a path the user gave in full names one file. If it is not
/// there, that is the answer - loading a same-named plugin out of the user's folder instead
/// would run something they did not ask for.
#[test]
fn an_absolute_url_that_is_missing_does_not_fall_back_to_the_user_plugin_dir() {
    let plugin_dir = tempdir().unwrap();
    fs::write(plugin_dir.path().join("keys.scm"), "-- from the dir").unwrap();
    let elsewhere = tempdir().unwrap();
    let missing = elsewhere.path().join("keys.scm");

    let (location, relative_path) =
        yinz_runtime::plugin_location::parse_plugin_location_with_relative(
            &format!("file:{}", missing.display()),
            Some(elsewhere.path().to_owned()),
        )
        .unwrap();
    assert_eq!(relative_path, None, "the URL was absolute");
    let plugin = PluginConfig::from_run_plugin(&RunPlugin {
        location,
        relative_path,
        ..Default::default()
    })
    .unwrap();

    let error = plugin
        .resolve_source(Some(plugin_dir.path()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("keys.scm"), "{error}");
}

/// The path as given always wins, so an existing declaration cannot start meaning a
/// different file the day a same-named plugin appears in the folder.
#[test]
fn a_path_that_exists_beats_the_user_plugin_dir() {
    let plugin_dir = tempdir().unwrap();
    fs::write(plugin_dir.path().join("keys.scm"), "-- from the dir").unwrap();
    let elsewhere = tempdir().unwrap();
    let explicit = elsewhere.path().join("keys.scm");
    fs::write(&explicit, "-- from the explicit path").unwrap();

    assert_eq!(
        file_plugin(&explicit.display().to_string())
            .resolve_source(Some(plugin_dir.path()))
            .unwrap(),
        (explicit, "-- from the explicit path".to_owned())
    );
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
        let error = plugin
            .resolve_source(Some(plugin_dir.path()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("installed builtin"), "{error}");
    }
    assert!(!file_plugin("context-menu.scm").is_builtin());
}

/// A typo is much harder to diagnose if the error names only one of the places looked in.
#[test]
fn a_missing_script_plugin_names_every_path_tried() {
    let plugin_dir = tempdir().unwrap();
    let error = file_plugin("nope.scm")
        .resolve_source(Some(plugin_dir.path()))
        .unwrap_err()
        .to_string();

    assert!(error.contains("nope.scm"), "{error}");
    assert!(
        error.contains(&plugin_dir.path().display().to_string()),
        "the folder that was searched should be named too: {error}"
    );
}

#[test]
fn a_script_plugin_resolves_with_no_user_plugin_dir_at_all() {
    let elsewhere = tempdir().unwrap();
    let explicit = elsewhere.path().join("keys.scm");
    fs::write(&explicit, "-- standalone").unwrap();

    assert_eq!(
        file_plugin(&explicit.display().to_string())
            .resolve_source(None)
            .unwrap(),
        (explicit, "-- standalone".to_owned())
    );
}

#[test]
fn builtin_resolution_config() {
    use crate::config::Config;
    use yinz_runtime::builtins::{lookup, Destination};
    use yinz_runtime::plugin_location::run_plugin_or_alias_from_url;

    let dir = tempdir().unwrap();
    let path = dir.path().join("test-fixture.scm");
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
    assert_eq!(
        explicit.resolve_source(Some(dir.path())).unwrap().1,
        "(define sentinel #t)"
    );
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
                assert_eq!(entry.destination, Destination::Sdk);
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
