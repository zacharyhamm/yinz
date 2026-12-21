use yinz_config::plugins::PluginConfig;
use yinz_types::data::PluginTag;
use yinz_types::input::layout::{RunPlugin, RunPluginLocation};

fn builtin_plugin(name: &str) -> PluginConfig {
    PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new(name)),
        ..Default::default()
    })
    .unwrap()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn builtin_resolution_loader() {
    use crate::{runner::Runner, runner_registry::RunnerRegistry};
    use std::{fs, path::Path};

    let data = tempfile::tempdir().unwrap();
    let config = yinz_config::config::Config::from_kdl(
        r#"plugin_runners { builtin-sdk "/usr/bin/true"; }"#,
        None,
    )
    .unwrap();
    let registry = RunnerRegistry(config.plugin_runners, std::env::vars_os);
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    let source = root.join("test-fixture.scm");
    let read = |config: &PluginConfig, runner: &dyn Runner| {
        let entry = runner
            .read_entry(config, [None, None], data.path())
            .unwrap();
        runner.prepare(entry, false).unwrap()
    };
    let stale = r#"(yinz-declare-pane) (define (render rows columns) "STALE_SCHEME")"#;
    for exists in [false, true] {
        if exists {
            fs::write(&source, stale).unwrap();
        }
        if yinz_runtime::builtins::lookup("test-fixture").is_some() {
            let mut config = builtin_plugin("test-fixture");
            let runner = registry.select(&mut config, None).unwrap();
            let prepared = read(&config, runner.as_ref());
            assert_eq!(prepared.path, Path::new("test-fixture"));
            assert!(prepared.source.is_none() && prepared.guard.is_none());
            assert!(runner.resolved_source_path(&prepared.path).is_none());
            assert_eq!(
                prepared.declaration,
                Some(yinz_types::pane_declaration::PaneDeclaration::Always)
            );
            assert!(matches!(
                runner.spec(&prepared, &registry).unwrap().recipe,
                crate::plugin_process::Recipe::BuiltinSdk {
                    tag: "test-fixture",
                    ..
                }
            ));
            assert!(crate::agent_provider::inspect_agent_provider(
                "yinz:test-fixture",
                data.path()
            )
            .is_err());
        }
    }

    for &tag in yinz_runtime::builtins::BUILTIN_PLUGIN_NAMES {
        let retired = root.join(format!("{tag}.scm"));
        assert!(!retired.exists());
        for exists in [false, true] {
            if exists {
                fs::write(&retired, stale).unwrap();
            }
            let mut config = builtin_plugin(tag);
            let runner = registry.select(&mut config, None).unwrap();
            let prepared = read(&config, runner.as_ref());
            assert_eq!(prepared.path, Path::new(tag));
            assert!(prepared.source.is_none() && prepared.guard.is_none());
            assert!(runner.resolved_source_path(&prepared.path).is_none());
            assert!(matches!(
                runner.spec(&prepared, &registry).unwrap().recipe,
                crate::plugin_process::Recipe::BuiltinSdk { tag: selected, .. } if selected == tag
            ));
        }
    }

    assert!(PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(source.clone()),
        ..Default::default()
    })
    .is_none());
    assert_eq!(fs::read_to_string(&source).unwrap(), stale);
    let manifest = data.path().join("plugin.kdl");
    fs::write(data.path().join("entry.data"), "fixture").unwrap();
    fs::write(
        &manifest,
        "runner \"builtin-sdk\"\nentrypoint \"entry.data\"\n",
    )
    .unwrap();
    let mut config = PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(manifest),
        ..Default::default()
    })
    .unwrap();
    let runner = registry.select(&mut config, None).unwrap();
    let prepared = read(&config, runner.as_ref());
    assert!(matches!(
        runner.spec(&prepared, &registry).unwrap().recipe,
        crate::plugin_process::Recipe::Command { .. }
    ));
}
