use crate::session_serialization::serialize_session_layout;
use yinz_types::{
    input::{
        git_plugin::{GitPlugin, GitRevision},
        layout::{Run, RunPlugin, RunPluginLocation, RunPluginOrAlias},
    },
    pane_size::{Dimension, PaneGeom},
    session_manifest::{GlobalLayoutManifest, PaneLayoutManifest, TabLayoutManifest},
};

#[test]
fn git_plugins_survive_saved_layouts() {
    let location = RunPluginLocation::Git(GitPlugin {
        repo: "git@example.com:team/panel.git".into(),
        entrypoint: "src/my panel/plugin.kdl".into(),
        revision: Some(GitRevision::Tag("v1".into())),
    });
    let run = Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
        location: location.clone(),
        ..Default::default()
    }));
    let pane = PaneLayoutManifest {
        run: Some(run),
        geom: PaneGeom {
            rows: Dimension::fixed(24),
            cols: Dimension::fixed(80),
            ..Default::default()
        },
        ..Default::default()
    };
    for floating in [false, true] {
        let mut tab = TabLayoutManifest::default();
        if floating {
            tab.floating_panes.push(pane.clone());
        } else {
            tab.tiled_panes.push(pane.clone());
        }
        let (raw, _) = serialize_session_layout(GlobalLayoutManifest {
            tabs: vec![("repository".into(), tab)],
            ..Default::default()
        })
        .unwrap();
        assert!(raw.contains("git://plugin?repo="));
        let restored = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
        let (_, tiled, floats) = &restored.tabs[0];
        let restored = if floating {
            floats[0].run.as_ref()
        } else {
            tiled.children[0].run.as_ref()
        };
        assert_eq!(
            restored.unwrap().get_run_plugin().unwrap().location,
            location
        );
    }
}

#[test]
fn legacy_scheme_saved_layout_refuses_retired_locations() {
    use yinz_runtime::{
        session_checkpoint::{write_checkpoint, SessionCheckpoint},
        PathInputs, RuntimePaths,
    };
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    let name = "legacy".into();
    let folder = paths.session_info_folder(&name);
    for location in ["file:/old.scm", "file:old.ss", "file:old.sld"] {
        let raw = format!("layout {{ pane {{ plugin location=\"{location}\"; }}; }}");
        write_checkpoint(&folder, "metadata", &(raw.clone(), Default::default())).unwrap();
        let file = SessionCheckpoint::read(&folder).unwrap().layout_path();
        let message = crate::sessions::resurrection_layout(&paths, &name).unwrap_err();
        assert_eq!(
            SessionCheckpoint::read(&folder).unwrap().layout_path(),
            file
        );
        assert_eq!(std::fs::read(&file).unwrap(), raw.as_bytes());
        std::fs::write(file, raw.replace(location, "yinz:status-bar")).unwrap();
        assert!(crate::sessions::resurrection_layout(&paths, &name)
            .unwrap()
            .is_some());
        assert!(
            message.contains("old.") && message.contains("plugin.kdl"),
            "{message}"
        );
    }
}
