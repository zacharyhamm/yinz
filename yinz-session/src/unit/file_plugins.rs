use crate::session_serialization::serialize_session_layout;
use std::path::Path;
use yinz_config::plugin_manifest::{
    parse_manifest, ManifestLaunch, ManifestProgram, ManifestTextError, PluginManifest,
};
use yinz_config::plugins::PluginConfig;
use yinz_types::{
    input::layout::{PluginAlias, Run, RunPlugin, RunPluginLocation, RunPluginOrAlias},
    pane_size::{Dimension, PaneGeom},
    session_manifest::{GlobalLayoutManifest, PaneLayoutManifest, TabLayoutManifest},
};

#[test]
fn parse_manifest_public_api() {
    let path = Path::new("./fixtures/../plugin.kdl");
    let manifest: PluginManifest =
        parse_manifest(path, "runner \"exec\"\ncommand \"demo\" \"kept\"\n").unwrap();
    let ManifestLaunch::Exec(command) = manifest.launch else {
        panic!("expected an exec launch");
    };
    assert_eq!(command.program, ManifestProgram::Lookup("demo".into()));
    assert_eq!(command.args, ["kept"]);

    let syntax: ManifestTextError =
        parse_manifest(path, "runner \"exec\"\ncommand \"demo\" /-\n").unwrap_err();
    let ManifestTextError::Syntax { diagnostic, .. } = syntax else {
        panic!("expected a syntax error, got {syntax:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), path.as_os_str());
    assert_eq!(diagnostic.field, "command");

    let validation: ManifestTextError = parse_manifest(path, "runner \"exec\"\n").unwrap_err();
    let ManifestTextError::Validation(diagnostic) = validation else {
        panic!("expected a validation error, got {validation:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), path.as_os_str());
    assert_eq!(diagnostic.field, "command");
}

#[test]
fn file_plugins_survive_saved_layouts_with_directory_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let name = format!(
        "{} # %20?/plugin.kdl",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let source = "runner \"exec\"\ncommand \"demo\"\n";
    std::fs::create_dir_all(directory.path().join(&name).parent().unwrap()).unwrap();
    std::fs::write(directory.path().join(&name), source).unwrap();
    std::fs::create_dir_all(cwd.path().join("existing/plugin.kdl").parent().unwrap()).unwrap();
    std::fs::write(cwd.path().join("existing/plugin.kdl"), source).unwrap();
    let file_url = |path| {
        RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        }
        .location_for_serialization()
    };
    let mut cases = vec![
        (format!("file:{name}"), Some(directory.path().join(&name))),
        (
            "file:existing/plugin.kdl".into(),
            Some(cwd.path().join("existing/plugin.kdl")),
        ),
        (file_url(cwd.path().join(&name)), None),
    ];
    for name in [
        "hash#/plugin.kdl",
        "percent%20/plugin.kdl",
        "query?/plugin.kdl",
        "space name/plugin.kdl",
    ] {
        let path = cwd.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, source).unwrap();
        cases.push((file_url(path.clone()), Some(path)));
    }
    #[cfg(unix)]
    {
        let path = cwd.path().join("current # %20?/plugin.kdl");
        std::os::unix::fs::symlink(
            cwd.path().join("existing/plugin.kdl").parent().unwrap(),
            path.parent().unwrap(),
        )
        .unwrap();
        cases.push((file_url(path.clone()), Some(path)));
    }
    for (url, expected_source) in cases {
        let direct = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            &url,
            &None,
            None,
            Some(cwd.path().to_owned()),
        )
        .unwrap();
        let plugin = direct.get_run_plugin().unwrap();
        let alias = RunPluginOrAlias::Alias(PluginAlias {
            name: "panel".into(),
            run_plugin: Some(plugin.clone()),
            ..Default::default()
        });
        for run in [direct, alias] {
            for floating in [false, true] {
                let pane = PaneLayoutManifest {
                    run: Some(Run::Plugin(run.clone())),
                    geom: PaneGeom {
                        rows: Dimension::fixed(24),
                        cols: Dimension::fixed(80),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut tab = TabLayoutManifest::default();
                if floating {
                    tab.floating_panes.push(pane);
                } else {
                    tab.tiled_panes.push(pane);
                }
                let (raw, _) = serialize_session_layout(GlobalLayoutManifest {
                    tabs: vec![("files".into(), tab)],
                    ..Default::default()
                })
                .unwrap();
                let restored = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
                let (_, tiled, floats) = &restored.tabs[0];
                let restored = if floating {
                    floats[0].run.as_ref()
                } else {
                    tiled.children[0].run.as_ref()
                }
                .unwrap()
                .get_run_plugin()
                .unwrap();
                let resolved = PluginConfig::resolve_in(&restored, [directory.path()]);
                if let Some(path) = &expected_source {
                    assert_eq!(
                        resolved.unwrap().manifest.unwrap().identity(),
                        path.canonicalize().unwrap()
                    );
                } else {
                    assert!(resolved.is_err());
                }
                if url.starts_with("file:/") || url == "file:existing/plugin.kdl" {
                    assert_eq!(restored.location, plugin.location);
                    assert_eq!(restored.relative_path, None);
                    assert_eq!(restored.declared_path, plugin.declared_path);
                } else {
                    assert_eq!(restored.relative_path, plugin.relative_path);
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn read_manifest_public_api() {
    use std::fs;
    use yinz_config::plugin_manifest::{read_manifest, ManifestFile, ManifestFileError};

    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::create_dir(root.join("tools")).unwrap();
    let text = "runner \"python\"\nentrypoint \"../shared\"";
    let (result, error): (ManifestFile, ManifestFileError) = {
        let path = root.join("tools//./plugin.kdl");
        let pin = root.join("./");
        fs::write(&path, text).unwrap();
        fs::write(root.join("shared"), "").unwrap();
        (
            read_manifest(&path, Some(&pin)).unwrap(),
            read_manifest(&path, None).unwrap_err(),
        )
    };
    assert_eq!(
        result.selected.as_os_str(),
        root.join("tools//./plugin.kdl").as_os_str()
    );
    assert_eq!(
        result.pinned_root.unwrap().as_os_str(),
        root.join("./").as_os_str()
    );
    assert_eq!(
        result.manifest_dir,
        root.join("tools").canonicalize().unwrap()
    );
    assert_eq!(result.containment_root, root.canonicalize().unwrap());
    assert_eq!(
        result.manifest,
        parse_manifest(&result.selected, text).unwrap()
    );
    assert_eq!(error.selected.as_os_str(), result.selected.as_os_str());
    assert_eq!(
        error.to_string(),
        format!(
            "{}: entrypoint ../shared: outside the containment root",
            result.selected.display()
        )
    );
}
