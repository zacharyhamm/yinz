use crate::steel::preparation::script_source;
use yinz_config::plugins::PluginConfig;
use yinz_types::data::PluginTag;
use yinz_types::input::layout::{RunPlugin, RunPluginLocation};

fn file_plugin(path: &std::path::Path) -> PluginConfig {
    PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(path.into()),
        ..Default::default()
    })
    .unwrap()
}
fn builtin_plugin(name: &str) -> PluginConfig {
    PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new(name)),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn builtin_prefetch_guard_blocks_publication_until_initializers_release_the_generation() {
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let entry = data.path().join("plugins/builtins/probe.scm");
    std::fs::write(&entry, "; probe").unwrap();
    let guard = script_source(&file_plugin(&entry), None, data.path())
        .unwrap()
        .guard
        .unwrap();
    let worker_guard = guard.clone();
    let publisher = std::fs::OpenOptions::new()
        .read(true)
        .open(data.path().join("plugins"))
        .unwrap();
    assert!(publisher.try_lock().is_err());
    drop(guard);
    assert!(
        publisher.try_lock().is_err(),
        "a queued named worker still owns the prefetched generation"
    );
    drop(worker_guard);
    publisher.try_lock().unwrap();
}

#[test]
fn builtins_use_only_selected_data_directory_and_reload_disk_edits() {
    let data = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    std::fs::write(user.path().join("agent-opencode.scm"), "; impostor").unwrap();
    assert!(PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new("agent-opencode")),
        ..Default::default()
    })
    .is_none());
    let mut plugin = builtin_plugin("link");
    plugin.location = RunPluginLocation::Yinz(PluginTag::new("agent-opencode"));
    let error = script_source(&plugin, Some(user.path()), data.path()).unwrap_err();
    assert!(error.to_string().contains("unknown builtin"));
    let missing = yinz_steel_builtins::builtin_path(data.path(), "agent-opencode").unwrap_err();
    assert_eq!(format!("{error:#}"), format!("{missing:#}"));
    let mut direct = plugin.clone();
    let entry = data.path().join("plugins/builtins/agent-opencode.scm");
    direct.location = RunPluginLocation::File(entry.clone());
    direct.path = entry.clone();
    let lock = yinz_steel_builtins::source_read_guard(&entry).unwrap_err();
    let error = script_source(&direct, None, data.path()).unwrap_err();
    assert_eq!(format!("{error:#}"), format!("{lock:#}"));
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let path = data.path().join("plugins/builtins/agent-opencode.scm");
    for source in ["; first", "; second"] {
        std::fs::write(&path, source).unwrap();
        assert!(script_source(&plugin, None, data.path()).is_err());
        let selected = script_source(&direct, Some(user.path()), data.path()).unwrap();
        assert_eq!(selected.path, path);
        assert_eq!(&*selected.source, source);
    }
    assert!(yinz_steel_builtins::builtin_path(data.path(), "../agent-opencode").is_err());
    assert!(script_source(&plugin, None, user.path()).is_err());
}

#[test]
fn builtin_entrypoint_symlink_escape_is_rejected() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::Builder::new().suffix(".scm").tempfile().unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("agent-opencode.scm")).unwrap();
    assert!(
        yinz_steel::modules::SourceRoot::file(&root.join("agent-opencode.scm"), Some(&root))
            .and_then(|s| s.read_entry())
            .is_err()
    );
}

#[test]
fn builtin_dependencies_and_source_sizes_remain_confined() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::Builder::new().suffix(".scm").tempfile().unwrap();
    let root = data.path().join("plugins/builtins");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("agent-opencode.scm");
    std::fs::write(&path, "; entry").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("dependency.scm")).unwrap();
    let selected = script_source(&file_plugin(&path), None, data.path()).unwrap();
    let mut sources = yinz_steel::modules::SourceRoot::file(&selected.path, None).unwrap();
    let entry = sources.entry_id().to_owned();
    assert!(sources.load(&entry, "./dependency.scm").is_err());
    assert!(sources.load(&entry, "../escape.scm").is_err());
    std::fs::write(
        root.join("agent-opencode.scm"),
        vec![b' '; yinz_steel::MAX_SOURCE_BYTES + 1],
    )
    .unwrap();
    assert!(script_source(&file_plugin(&path), None, data.path()).is_err());
}

#[test]
fn source_resolves_the_file_and_reads_edits_on_reload() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("plugin.scm");
    let config = PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(path.clone()),
        ..Default::default()
    })
    .unwrap();
    for source in ["(define title \"first\")", "(define title \"second\")"] {
        std::fs::write(&path, source).unwrap();
        let selected = script_source(&config, None, directory.path()).unwrap();
        assert_eq!(selected.path, path.canonicalize().unwrap());
        assert_eq!(&*selected.source, source);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn builtin_resolution_loader() {
    use crate::{runner::Runner, runner_registry::RunnerRegistry, steel::preparation::Steel};
    use std::{fs, path::Path};

    let data = tempfile::tempdir().unwrap();
    let config = yinz_config::config::Config::from_kdl(
        r#"plugin_runners { builtin-sdk "/usr/bin/true"; }"#,
        None,
    )
    .unwrap();
    let registry = RunnerRegistry(config.plugin_runners, std::env::vars_os);
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let root = data.path().join("plugins/builtins");
    let source = root.join("test-fixture.scm");
    let read = |config: &PluginConfig, runner: &dyn Runner| {
        let entry = runner
            .read_entry(config, [None, None], data.path())
            .unwrap();
        runner.prepare(entry, false).unwrap()
    };
    fs::write(&source, "; probe").unwrap();
    let prepared = read(&file_plugin(&source), &Steel);
    assert!(prepared.source.is_some() && prepared.guard.is_some());
    fs::remove_file(&source).unwrap();

    let stale = r#"(yinz-declare-pane) (define (render rows columns) "STALE_SCHEME")"#;
    for exists in [false, true] {
        if exists {
            fs::write(&source, stale).unwrap();
        }
        if yinz_runtime::builtins::lookup("test-fixture").is_some() {
            let mut config = builtin_plugin("test-fixture");
            let runner = registry.select(&mut config, None).unwrap().unwrap();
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
            for error in [
                yinz_steel_builtins::builtin_path(data.path(), "test-fixture").unwrap_err(),
                crate::agent_provider::inspect_agent_provider("yinz:test-fixture", data.path())
                    .unwrap_err(),
            ] {
                assert!(
                    error.to_string().contains("has no Scheme source"),
                    "{error:#}"
                );
            }
        }
    }

    for tag in [
        "context-menu",
        "agent-exit",
        "agent-policy",
        "configuration",
        "session-palette",
        "layout-palette",
        "plugin-palette",
        "link",
        "multiple-select",
        "file-finder",
        "new-agent",
        "agent-service",
        "project-store",
        "strider",
        "configuration-palette",
        "web",
        "compact-bar",
        "tab-bar",
        "status-bar",
    ] {
        let retired = root.join(format!("{tag}.scm"));
        assert!(!retired.exists());
        for exists in [false, true] {
            if exists {
                fs::write(&retired, stale).unwrap();
            }
            let mut config = builtin_plugin(tag);
            let runner = registry.select(&mut config, None).unwrap().unwrap();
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

    let mut direct = PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::File(source.clone()),
        ..Default::default()
    })
    .unwrap();
    assert!(registry.select(&mut direct, None).unwrap().is_none());
    assert_eq!(read(&direct, &Steel).source.as_deref(), Some(stale));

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
    let runner = registry.select(&mut config, None).unwrap().unwrap();
    let prepared = read(&config, runner.as_ref());
    assert!(matches!(
        runner.spec(&prepared, &registry).unwrap().recipe,
        crate::plugin_process::Recipe::Command { .. }
    ));
}
