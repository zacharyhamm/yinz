use super::*;
use yinz_types::pane_size::Dimension;
use yinz_types::pane_tabs::*;

#[test]
fn pane_tabs_metadata_roundtrip_omits_terminal_backed_wrappers() {
    for terminal_member in [true, false] {
        for active in 0..2 {
            for floating in [false, true] {
                let tabs = PaneTabsInfo {
                    overlay_group: false,
                    id: PaneTabsId(1),
                    pane_id: if terminal_member && active == 0 {
                        PaneId::Terminal(TerminalId::new(1))
                    } else {
                        PaneId::Plugin(PluginId::new(active as u32 + 1))
                    },
                    tabs: ["Conversation", "Overview"]
                        .into_iter()
                        .enumerate()
                        .map(|(index, label)| PaneTabInfo {
                            descriptor: PaneTabDescriptor {
                                metadata: Default::default(),
                                label: label.into(),
                                location: "yinz:configuration".into(),
                                configuration: BTreeMap::from([("custom".into(), "value".into())]),
                                initial_cwd: Some("/project/overlay".into()),
                            },
                            plugin_id: (!(terminal_member && index == 0))
                                .then_some(PluginId::new(index as u32 + 1)),
                            terminal_id: (terminal_member && index == 0)
                                .then_some(TerminalId::new(1)),
                            state: PaneTabLoadState::Ready,
                        })
                        .collect(),
                    active,
                    bar_focused: vec![],
                };
                let run = if terminal_member && active == 0 {
                    Run::Command(RunCommand {
                        command: "claude".into(),
                        args: vec!["--resume".into()],
                        cwd: Some("/project/overlay".into()),
                        hold_on_start: true,
                        hold_on_close: true,
                        ..Default::default()
                    })
                } else {
                    Run::Plugin(
                        yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                            "yinz:configuration",
                            &None,
                            None,
                            None,
                        )
                        .unwrap(),
                    )
                };
                let pane = PaneLayoutMetadata::new(
                    tabs.pane_id,
                    PaneGeom {
                        rows: Dimension::fixed(24),
                        cols: Dimension::fixed(80),
                        ..Default::default()
                    },
                    false,
                    Some(run.clone()),
                    None,
                    true,
                    None,
                    vec![],
                    None,
                    None,
                )
                .with_pane_state(
                    &Default::default(),
                    Some((&tabs, None)),
                    None,
                    |id| Some([("yinz.issue".into(), serde_json::json!(id.to_string()))].into()),
                );
                let mut metadata = SessionLayoutMetadata::default();
                let (tiled, floats) = if floating {
                    (vec![], vec![pane])
                } else {
                    (vec![pane], vec![])
                };
                metadata.add_tab("overlay".into(), true, false, false, tiled, floats);
                let (source, _) =
                    yinz_session::session_serialization::serialize_session_layout(metadata.into())
                        .unwrap();
                let layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None)
                    .unwrap_or_else(|error| panic!("{error:?}\n{source}"));
                let (_, tiled, floats) = &layout.tabs[0];
                let (restored_tabs, restored_run) = if floating {
                    (&floats[0].pane_tabs, &floats[0].run)
                } else {
                    (&tiled.children[0].pane_tabs, &tiled.children[0].run)
                };
                if terminal_member {
                    assert_eq!(restored_tabs, &None, "{source}");
                    assert_eq!(restored_run, &Some(run), "{source}");
                } else {
                    assert_eq!(
                        restored_tabs,
                        &Some(PaneTabsLayout {
                            active,
                            tabs: tabs
                                .tabs
                                .into_iter()
                                .map(|slot| {
                                    let id = slot.pane_id().unwrap();
                                    let mut descriptor = slot.descriptor;
                                    descriptor.metadata.insert(
                                        "yinz.issue".into(),
                                        serde_json::json!(id.to_string()),
                                    );
                                    descriptor
                                })
                                .collect(),
                        }),
                        "{source}"
                    );
                }
            }
        }
    }
}

#[test]
fn saved_tab_templates_keep_the_location_and_settings_behind_a_plugin_alias() {
    use yinz_types::input::layout::{PluginAlias, RunPluginLocation, TiledPaneLayout};

    let tile = TiledPaneLayout {
        run: Some(Run::Plugin(RunPluginOrAlias::Alias(PluginAlias::new(
            "picker", &None, None,
        )))),
        ..Default::default()
    };
    let mut metadata = SessionLayoutMetadata::new(Box::new(Layout {
        template: Some((tile, vec![])),
        ..Default::default()
    }));
    let mut plugin = RunPlugin {
        location: RunPluginLocation::File("/plugins/files".into()),
        ..Default::default()
    };
    plugin.configuration.insert("mode", "tree");
    metadata.update_plugin_aliases_in_default_layout(&PluginAliases::from_data(
        [("picker".into(), plugin)].into(),
    ));

    let (layout, _) =
        yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
    assert!(layout.contains("/plugins/files"), "{layout}");
    assert!(layout.contains(r#"mode "tree""#), "{layout}");
}

#[test]
fn require_cwd_is_absent_from_saved_session_layouts() {
    let command = RunCommand {
        command: "/bin/zsh".into(),
        cwd: Some("/project".into()),
        require_cwd: true,
        ..Default::default()
    };
    let pane = || {
        PaneLayoutMetadata::new(
            PaneId::Terminal(TerminalId::new(1)),
            PaneGeom {
                rows: Dimension::fixed(24),
                cols: Dimension::fixed(80),
                ..Default::default()
            },
            false,
            Some(Run::Command(command.clone())),
            None,
            true,
            None,
            vec![],
            None,
            None,
        )
    };
    let mut metadata = SessionLayoutMetadata::default();
    metadata.add_tab("tab".into(), true, false, false, vec![pane()], vec![pane()]);
    let manifest = GlobalLayoutManifest::from(metadata);
    let expected = Some(Run::Command(RunCommand {
        require_cwd: false,
        ..command.clone()
    }));
    let tab = &manifest.tabs[0].1;
    assert_eq!(tab.tiled_panes[0].run, expected);
    assert_eq!(tab.floating_panes[0].run, expected);
    let (source, _) =
        yinz_session::session_serialization::serialize_session_layout(manifest).unwrap();
    assert!(source.contains("/bin/zsh"), "{source}");
    assert!(!source.contains("require_cwd"), "{source}");
}

#[test]
fn client_timezone_metadata_is_transient_and_survives_pty_enrichment() {
    let mut metadata = SessionLayoutMetadata::default();
    let first = yinz_types::internal_ids::ClientId::new(1);
    metadata.set_client_timezones([(first, Some("America/Chicago".into()))].into());
    metadata.update_default_shell("/bin/sh".into());
    let snapshot = metadata.clone();
    metadata.set_client_timezones(Default::default());
    assert_eq!(
        snapshot.client_timezone(first).as_deref(),
        Some("America/Chicago")
    );
    assert_eq!(metadata.client_timezone(first), None);
    let serialize = |value: SessionLayoutMetadata| {
        yinz_session::session_serialization::serialize_session_layout(value.into()).unwrap()
    };
    assert_eq!(
        serialize(snapshot),
        serialize(metadata),
        "timezone projection must not change saved layouts"
    );
}
