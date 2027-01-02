use super::*;
use yinz_runtime::session_checkpoint::{write_checkpoint, SessionCheckpoint};
use yinz_session::session_serialization::serialize_session_layout;
use yinz_types::internal_ids::{PluginId, SupervisorId};
use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabLoadState, PaneTabsId, PaneTabsLayout};

const CLIENT: ClientId = ClientId::new(1);
const TAB: TabId = TabId::new(1);

fn screen_with_plugins() -> (Screen, PluginReceiver) {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    new_tab(&mut screen, 1, TabId::new(0));
    screen.new_tab(TAB, (vec![], vec![]), None, None).unwrap();
    (screen, rx)
}

pub(super) fn strip(active: usize) -> PaneTabsLayout {
    PaneTabsLayout {
        tabs: [
            ("Files", "yinz:strider"),
            ("Settings", "yinz:configuration"),
            ("Sessions", "yinz:session-manager"),
        ]
        .map(|(label, location)| PaneTabDescriptor {
            label: label.into(),
            location: location.into(),
            configuration: [("view".into(), label.into())].into(),
            initial_cwd: None,
            metadata: [("owner".into(), label.into()), (label.into(), true.into())].into(),
        })
        .to_vec(),
        active,
    }
}

pub(super) fn plugin_run(slot: &PaneTabDescriptor) -> RunPluginOrAlias {
    yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        &slot.location,
        &Some(slot.configuration.clone()),
        None,
        slot.initial_cwd.clone(),
    )
    .unwrap()
}

fn plugin_layout(tabs: &PaneTabsLayout) -> TiledPaneLayout {
    TiledPaneLayout {
        run: Some(Run::Plugin(plugin_run(&tabs.tabs[tabs.active]))),
        pane_tabs: Some(tabs.clone()),
        ..Default::default()
    }
}

#[test]
fn checkpoint_and_dump_round_trip_unmounted_pane_tabs() {
    let (mut screen, _plugins) = screen_with_plugins();
    let mut tiled = strip(1);
    let mut floating = strip(0);
    let tiled_id = PluginId::new(2);
    let floating_id = PluginId::new(3);
    screen
        .apply_layout(
            plugin_layout(&tiled),
            vec![FloatingPaneLayout::from(&plugin_layout(&floating))],
            vec![],
            vec![],
            [
                (plugin_run(&tiled.tabs[1]), vec![tiled_id]),
                (plugin_run(&floating.tabs[0]), vec![floating_id]),
            ]
            .into(),
            TAB,
            false,
            CLIENT,
            None,
        )
        .unwrap();
    for (id, layout) in [(tiled_id, &mut tiled), (floating_id, &mut floating)] {
        let pane = PaneId::Plugin(id);
        assert!(screen.get_pane_info(pane).unwrap().pane_tabs.is_none());
        let slot = &mut layout.tabs[layout.active];
        assert!(screen
            .update_pane_metadata(pane, "owner".into(), Some("edited".into()))
            .unwrap());
        assert!(screen
            .update_pane_metadata(pane, slot.label.clone(), None)
            .unwrap());
        slot.metadata = [("owner".into(), "edited".into())].into();
    }

    let dir = tempfile::tempdir().unwrap();
    let saved = serialize_session_layout(screen.session_save_layout_metadata(None).into()).unwrap();
    write_checkpoint(dir.path(), "", &saved).unwrap();
    let checkpoint = SessionCheckpoint::read(dir.path()).unwrap();
    let saved_kdl = std::fs::read_to_string(checkpoint.layout_path()).unwrap();
    let (dumped_kdl, _) =
        serialize_session_layout(screen.get_layout_metadata(None, Some(TAB)).into()).unwrap();
    for kdl in [saved_kdl, dumped_kdl] {
        let layout = yinz_config::kdl::layout::from_kdl(&kdl, None, None, None).unwrap();
        let (_, root, floats) = layout.tabs.last().unwrap();
        let pane = &root.children[0];
        assert_eq!(pane.pane_tabs.as_ref(), Some(&tiled));
        assert_eq!(floats[0].pane_tabs.as_ref(), Some(&floating));
        assert!(pane.metadata.is_empty());
        assert!(floats[0].metadata.is_empty());
    }
}

#[derive(Clone, Copy)]
enum WarpSource {
    WholeTab,
    Plugin,
    Cover,
}

pub(super) fn requested_slot(loads: &PluginReceiver, id: PaneTabsId) -> (PaneTabDescriptor, u64) {
    loads
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::LoadPaneTab {
                id: group,
                index: 0,
                descriptor,
                generation,
                ..
            } if group == id => Some((descriptor, generation)),
            _ => None,
        })
        .expect("request to load the Files slot")
}

fn warp_while_selecting(source: WarpSource, fail_load: bool) {
    let (mut screen, source_loads) = screen_with_plugins();
    let tabs = strip(1);
    let displayed = PluginId::new(2);
    let displayed_pane = PaneId::Plugin(displayed);
    let run = plugin_run(&tabs.tabs[1]);
    screen
        .apply_layout(
            plugin_layout(&tabs),
            vec![],
            vec![],
            vec![],
            [(run.clone(), vec![displayed])].into(),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    screen.render_to_clients().unwrap();
    let id = screen.core.tabs[&TAB].pane_tabs_of(displayed_pane).unwrap();
    let cover = PaneId::Terminal(TerminalId::new(8));
    let root = if matches!(source, WarpSource::Cover) {
        assert!(screen.replace_pane(
            cover,
            None,
            None,
            None,
            yinz_bus::pty::ReplacedPane::Suppress,
            ClientTabIndexOrPaneId::PaneId(displayed_pane),
            &mut None,
        ));
        cover
    } else {
        displayed_pane
    };
    let (_, terminals, prepared) = match source {
        WarpSource::WholeTab => screen.check_tab_can_be_warped(Some(TAB), CLIENT).unwrap(),
        _ => screen
            .prepare_pane_group(Some(root), CLIENT)
            .unwrap()
            .unwrap(),
    };
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    tab.select_pane_tab(id, 0, CLIENT).unwrap();
    let (_, generation) = requested_slot(&source_loads, id);
    let state = if fail_load {
        tab.pane_tab_loaded(id, 0, generation, Err("failed to load".into()))
            .unwrap();
        PaneTabLoadState::Failed("failed to load".into())
    } else {
        PaneTabLoadState::Loading
    };
    let info = tab.pane_tabs_info(id).unwrap();
    assert_eq!(info.active, 0);
    assert_eq!(info.tabs[0].state, state);
    assert_eq!(info.pane_id, displayed_pane);
    screen
        .update_pane_metadata(displayed_pane, "owner".into(), Some("live".into()))
        .unwrap();
    let source_bytes = screen.core.tabs[&TAB].retained_metadata_bytes().unwrap();
    let released = terminals
        .into_iter()
        .map(|id| {
            (
                id,
                Ok(released_for_warp(ReleasedPane::Local(ReleasedPtyHost {
                    host_id: SupervisorId::new("cover"),
                    host_pid: ProcessId::new(1),
                    control_socket: Some("/tmp/cover.sock".into()),
                }))),
            )
        })
        .collect();
    let payload = screen
        .take_released_tab_for_warp(None, TAB, released, prepared)
        .unwrap();
    assert_eq!(
        yinz_types::input::layout::layout_metadata_bytes(
            &payload.tiled_layout,
            &payload.floating_layout
        )
        .unwrap(),
        source_bytes,
        "each annotation should consume the same space after transfer"
    );

    let (mut destination, loads) = screen_with_plugins();
    if let Some(relationships) = payload.relationships {
        destination
            .warp
            .pending_warp_relationships
            .insert(TAB, relationships);
    }
    let restored = PluginId::new(10);
    let new_cover = TerminalId::new(11);
    let terminals = payload
        .tiled_panes
        .iter()
        .map(|_| (new_cover, None))
        .collect();
    destination
        .apply_layout(
            payload.tiled_layout,
            payload.floating_layout,
            terminals,
            vec![],
            [(run.clone(), vec![restored])].into(),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    let pane = PaneId::Plugin(restored);
    let expected = [
        ("owner".into(), "live".into()),
        ("Settings".into(), true.into()),
    ]
    .into();
    let tab = &destination.core.tabs[&TAB];
    assert_eq!(tab.get_pane_with_id(pane).unwrap().metadata(), &expected);
    if matches!(source, WarpSource::Cover) {
        assert!(!tab.has_non_suppressed_pane_with_pid(&pane));
        destination.render_to_clients().unwrap();
        let tab = destination.core.tabs.get_mut(&TAB).unwrap();
        tab.close_pane(PaneId::Terminal(new_cover), false, None);
    }
    destination.render_to_clients().unwrap();
    let tab = destination.core.tabs.get_mut(&TAB).unwrap();
    assert!(tab.has_non_suppressed_pane_with_pid(&pane));
    let id = tab.pane_tabs_of(pane).unwrap();
    let info = tab.pane_tabs_info(id).unwrap();
    assert_eq!(info.active, 1);
    assert_eq!(info.tabs[1].plugin_id, Some(restored));
    assert_eq!(info.tabs[2].descriptor, tabs.tabs[2]);
    assert_eq!(
        tab.get_pane_with_id(pane).unwrap().invoked_with(),
        &Some(Run::Plugin(run))
    );
    assert_eq!(tab.get_pane_with_id(pane).unwrap().metadata(), &expected);
    tab.select_pane_tab(id, 0, CLIENT).unwrap();
    let (slot, generation) = requested_slot(&loads, id);
    assert_eq!(slot, tabs.tabs[0]);
    let child = PluginId::new(12);
    tab.pane_tab_loaded(id, 0, generation, Ok((child, plugin_run(&slot))))
        .unwrap();
    let selected = tab.pane_tabs_info(id).unwrap();
    assert_eq!(selected.pane_id, PaneId::Plugin(child));
    assert_eq!(
        tab.get_pane_with_id(selected.pane_id).unwrap().metadata(),
        &slot.metadata
    );
}

#[test]
fn warp_pane_tabs_during_loading_and_after_failure() {
    for source in [WarpSource::WholeTab, WarpSource::Plugin] {
        for fail_load in [false, true] {
            warp_while_selecting(source, fail_load);
        }
    }
}

#[test]
fn warp_reveals_hidden_pane_tabs_with_each_plugins_metadata() {
    warp_while_selecting(WarpSource::Cover, false);
}

#[test]
fn mount_charges_net_pane_metadata_growth_at_capacity() {
    use yinz_types::data::{pane_metadata_bytes, MAX_SESSION_METADATA_BYTES};
    use yinz_types::pane_tabs::PaneTabsCommand;

    for (replacement, dormant, fits) in [
        ("abcdefgh", None, true),
        ("", Some(""), true),
        ("", Some("x"), false),
    ] {
        let (mut screen, _loads) = screen_with_plugins();
        let pane = PaneId::Terminal(TerminalId::new(1));
        let original = "abcdefgh";
        screen
            .update_pane_metadata(pane, "x".into(), Some(original.into()))
            .unwrap();
        let before = pane_metadata_bytes(&screen.get_pane_info(pane).unwrap().metadata).unwrap();
        screen
            .core
            .tabs
            .get_mut(&TAB)
            .unwrap()
            .reserve_pending_metadata(MAX_SESSION_METADATA_BYTES - before);
        let mut layout = strip(1);
        for slot in &mut layout.tabs {
            slot.metadata.clear();
        }
        layout.tabs[1]
            .metadata
            .insert("x".into(), replacement.into());
        if let Some(value) = dormant {
            layout.tabs[0].metadata.insert("y".into(), value.into());
        }
        let result = screen.pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: pane,
                layout,
                existing: 1,
            },
            CLIENT,
        );
        if fits {
            result.unwrap();
        } else {
            assert!(result.unwrap_err().to_string().contains("4 MiB"));
            assert!(screen.get_pane_info(pane).unwrap().pane_tabs.is_none());
        }
        assert_eq!(
            screen.get_pane_info(pane).unwrap().metadata["x"],
            if fits { replacement } else { original }
        );
    }
}

#[test]
fn migration_to_legacy_destination_rejects_live_and_dormant_pane_metadata() {
    use yinz_bus::migration::ScreenRequest;
    for dormant in [false, true] {
        let (mut source, _loads) = screen_with_plugins();
        let mut layout = strip(0);
        for slot in &mut layout.tabs {
            slot.metadata.clear();
        }
        if dormant {
            layout.tabs[1].metadata.insert("x".into(), true.into());
        }
        let plugin = PluginId::new(2);
        let pane = PaneId::Plugin(plugin);
        source
            .apply_layout(
                plugin_layout(&layout),
                vec![],
                vec![],
                vec![],
                [(plugin_run(&layout.tabs[0]), vec![plugin])].into(),
                TAB,
                true,
                CLIENT,
                None,
            )
            .unwrap();
        source.close_tab_by_id(TabId::new(0)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        let (reply, released) = channels::bounded(1);
        source.session_migration(ScreenRequest::Release {
            operation: operation.clone(),
            snapshot: dir.path().join("session.json"),
            client: CLIENT,
            deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
            forward_agent_reports: false,
            destination_pane_metadata: false,
            destination_app_panes: false,
            reply,
        });
        if !dormant {
            source
                .update_pane_metadata(pane, "x".into(), Some(true.into()))
                .unwrap();
        }
        source.session_migration(ScreenRequest::InputDrained {
            operation,
            result: Ok(vec![]),
        });
        assert!(released
            .try_recv()
            .unwrap()
            .unwrap_err()
            .contains("does not support pane metadata"));
        assert!(source.transfer.migration.is_none());
        assert!(source
            .update_pane_metadata(pane, "still_live".into(), Some(true.into()))
            .unwrap());
    }
}

#[test]
fn migration_reveals_hidden_plugin_strip_with_snapshot_time_metadata() {
    use yinz_bus::migration::ScreenRequest;
    use yinz_bus::pty::{AdoptedPane, AdoptedTabPanes};

    let (mut source, _loads) = screen_with_plugins();
    let tabs = strip(1);
    let displayed = PluginId::new(2);
    let run = plugin_run(&tabs.tabs[1]);
    source
        .apply_layout(
            plugin_layout(&tabs),
            vec![],
            vec![],
            vec![],
            [(run.clone(), vec![displayed])].into(),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    source.close_tab_by_id(TabId::new(0)).unwrap();
    source.render_to_clients().unwrap();
    let hidden = PaneId::Plugin(displayed);
    let cover = TerminalId::new(8);
    assert!(source.replace_pane(
        PaneId::Terminal(cover),
        None,
        None,
        None,
        yinz_bus::pty::ReplacedPane::Suppress,
        ClientTabIndexOrPaneId::PaneId(hidden),
        &mut None
    ));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let operation = uuid::Uuid::new_v4().to_string();
    let (reply, released) = channels::bounded(1);
    source.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: CLIENT,
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: true,
        destination_app_panes: true,
        reply,
    });
    assert!(source.transfer.migration.is_some());
    source
        .update_pane_metadata(hidden, "owner".into(), Some("edited".into()))
        .unwrap();
    source
        .update_pane_metadata(hidden, "Settings".into(), None)
        .unwrap();
    let address = ReleasedPane::Local(ReleasedPtyHost {
        host_id: SupervisorId::new("cover"),
        host_pid: ProcessId::new(42),
        control_socket: Some(dir.path().join("cover.sock")),
    });
    source.session_migration(ScreenRequest::InputDrained {
        operation: operation.clone(),
        result: Ok(vec![(cover, address.clone())]),
    });
    source.session_migration(ScreenRequest::Released {
        operation: operation.clone(),
        results: vec![(cover, Ok(released_for_warp(address)))],
    });
    let snapshot = released.try_recv().unwrap().unwrap();
    let saved = &snapshot.tabs[0].payload;
    let (tiled, floating) = (saved.tiled_layout.clone(), saved.floating_layout.clone());

    let mut destination = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let (tx, loads) = channels::unbounded();
    destination.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (reply, adopted) = channels::bounded(1);
    destination.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: CLIENT,
        reply: reply.clone(),
    });
    let new_cover = TerminalId::new(11);
    destination.session_migration(ScreenRequest::Adopted {
        snapshot: Box::new(snapshot),
        client: CLIENT,
        path,
        reply,
        result: Ok(vec![AdoptedTabPanes {
            tiled: vec![AdoptedPane {
                terminal_id: new_cover,
                cmd: RunCommand::default(),
                buffered: vec![],
                child_exit_status: None,
            }],
            floating: vec![],
        }]),
    });
    let restored = PluginId::new(10);
    destination
        .apply_layout(
            tiled,
            floating,
            vec![(new_cover, None)],
            vec![],
            [(run, vec![restored])].into(),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    destination.session_migration(ScreenRequest::TabReplayed {
        operation,
        tab: TAB,
    });
    adopted.try_recv().unwrap().unwrap();

    let restored = PaneId::Plugin(restored);
    let tab = destination.core.tabs.get_mut(&TAB).unwrap();
    assert!(!tab.has_non_suppressed_pane_with_pid(&restored));
    tab.close_pane(PaneId::Terminal(new_cover), false, None);
    destination.render_to_clients().unwrap();
    let tab = destination.core.tabs.get_mut(&TAB).unwrap();
    assert!(tab.has_non_suppressed_pane_with_pid(&restored));
    assert_eq!(
        tab.get_pane_with_id(restored).unwrap().metadata(),
        &[("owner".into(), "edited".into())].into()
    );
    let id = tab.pane_tabs_of(restored).unwrap();
    tab.select_pane_tab(id, 0, CLIENT).unwrap();
    let (slot, generation) = requested_slot(&loads, id);
    assert_eq!(slot, tabs.tabs[0]);
    let child = PluginId::new(12);
    tab.pane_tab_loaded(id, 0, generation, Ok((child, plugin_run(&slot))))
        .unwrap();
    assert_eq!(
        tab.get_pane_with_id(PaneId::Plugin(child))
            .unwrap()
            .metadata(),
        &slot.metadata
    );
}

#[test]
fn override_reuses_three_mib_of_saved_plugin_annotations() {
    let (mut screen, _plugins) = screen_with_plugins();
    let mut slot = strip(0).tabs.remove(0);
    slot.metadata = [("x".into(), "a".repeat(65536 - 8).into())].into();
    let panes = PaneTabsLayout {
        tabs: vec![slot; 48],
        active: 0,
    };
    let plugin = PluginId::new(8);
    let run = plugin_run(&panes.tabs[0]);
    screen
        .apply_layout(
            plugin_layout(&panes),
            vec![],
            vec![],
            vec![],
            [(run, vec![plugin])].into(),
            TAB,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    screen.render_to_clients().unwrap();
    let bytes = 3 * 1024 * 1024;
    assert_eq!(
        screen.core.tabs[&TAB].retained_metadata_bytes().unwrap(),
        bytes
    );
    let (kdl, _) =
        serialize_session_layout(screen.get_layout_metadata(None, Some(TAB)).into()).unwrap();
    let mut saved = yinz_config::kdl::layout::from_kdl(&kdl, None, None, None).unwrap();
    let (_, tiled_layout, floating_layouts) = saved.tabs.pop().unwrap();
    assert_eq!(
        yinz_types::input::layout::layout_metadata_bytes(&tiled_layout, &floating_layouts).unwrap(),
        bytes
    );
    let result = yinz_bus::screen::TabOverrideResult {
        tab_index: TAB,
        tab_name: None,
        tiled_layout,
        floating_layouts,
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        new_terminal_pids: vec![],
        new_floating_pane_pids: vec![],
        plugin_ids: HashMap::new(),
    };
    screen
        .complete_override_layout(
            vec![result.clone()],
            vec![],
            screen.override_tab_cleanup([TAB], vec![], vec![]).unwrap(),
            false,
            false,
            CLIENT,
            &mut Default::default(),
        )
        .unwrap();
    assert!(screen.core.tabs[&TAB].has_pane_with_pid(&PaneId::Plugin(plugin)));
    assert_eq!(
        screen.core.tabs[&TAB].retained_metadata_bytes().unwrap(),
        bytes
    );

    // Matching a live pane still validates the incoming map that reuse will discard.
    let mut invalid = result.clone();
    invalid.tiled_layout.warp_slots_mut()[0].metadata =
        [("x".into(), "x".repeat(65536).into())].into();
    let error = screen
        .complete_override_layout(
            vec![invalid],
            vec![],
            screen
                .override_tab_cleanup([TAB], vec![], vec![TabId::new(0)])
                .unwrap(),
            false,
            false,
            CLIENT,
            &mut Default::default(),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("64 KiB"));
    assert!(screen.core.tabs.contains_key(&TabId::new(0)));
    assert!(screen.core.tabs[&TAB].has_pane_with_pid(&PaneId::Plugin(plugin)));

    // Replacing the visible plugin also releases the strip's dormant maps.
    let mut replacement = result;
    let mut next = panes;
    next.tabs[0].location = "yinz:configuration".into();
    let new_plugin = PluginId::new(9);
    replacement.tiled_layout = plugin_layout(&next);
    replacement
        .plugin_ids
        .insert(plugin_run(&next.tabs[0]), vec![new_plugin]);
    screen
        .complete_override_layout(
            vec![replacement],
            vec![],
            screen.override_tab_cleanup([TAB], vec![], vec![]).unwrap(),
            false,
            false,
            CLIENT,
            &mut Default::default(),
        )
        .unwrap();
    assert!(screen.core.tabs[&TAB].has_pane_with_pid(&PaneId::Plugin(new_plugin)));
    assert!(!screen.core.tabs[&TAB].has_pane_with_pid(&PaneId::Plugin(plugin)));
    assert_eq!(
        screen.core.tabs[&TAB].retained_metadata_bytes().unwrap(),
        bytes
    );
}
