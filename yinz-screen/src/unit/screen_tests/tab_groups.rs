use super::*;
use crate::PluginId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::{input::actions::Action, tab_bar::TabGroupInfo};

const CLIENT: ClientId = ClientId::new(1);

fn tab_with_bar(screen: &mut Screen, index: u32, height: usize, alias: bool) -> TiledPaneLayout {
    let plugin = RunPlugin {
        location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("tab-bar")),
        ..Default::default()
    };
    let run = if alias {
        RunPluginOrAlias::Alias(PluginAlias {
            name: "tabs".into(),
            run_plugin: Some(plugin),
            ..Default::default()
        })
    } else {
        RunPluginOrAlias::RunPlugin(plugin)
    };
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Plugin(run.clone())),
                split_size: Some(yinz_types::geometry::SplitSize::Fixed(height)),
                borderless: Some(true),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let id = TabId::new(index as usize);
    screen
        .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .apply_layout(
            layout.clone(),
            vec![],
            vec![(TerminalId::new(index + 1), None)],
            vec![],
            HashMap::from([(run, vec![PluginId::new(index + 1)])]),
            id,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    screen
        .core
        .tabs
        .get_mut(&id)
        .unwrap()
        .set_pane_selectable(PaneId::Plugin(PluginId::new(index + 1)), false);
    layout
}

fn assert_bar_height(screen: &Screen, index: u32, height: usize) {
    let tab = &screen.core.tabs[&TabId::new(index as usize)];
    let bar = tab
        .get_pane_with_id(PaneId::Plugin(PluginId::new(index + 1)))
        .unwrap();
    assert_eq!(bar.position_and_size().rows.as_usize(), height);
    let terminal = tab
        .get_pane_with_id(PaneId::Terminal(TerminalId::new(index + 1)))
        .unwrap();
    assert_eq!(terminal.position_and_size().y, height);
    assert_eq!(terminal.position_and_size().rows.as_usize(), 24 - height);
    assert_eq!(tab.get_viewport().y, height);
    assert_eq!(tab.get_viewport().rows, 24 - height);
}

#[test]
fn tab_bar_height_follows_group_count_and_preserves_explicit_layout_heights() {
    for alias in [false, true] {
        for configured in [1, 2, 3] {
            let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
            let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            let layout = tab_with_bar(&mut screen, 0, configured, alias);
            tab_with_bar(&mut screen, 1, configured, alias);
            screen.sync_tab_bar_rows().unwrap();
            let collapsed = if configured == 2 { 1 } else { configured };
            for index in 0..2 {
                assert_bar_height(&screen, index, collapsed);
            }
            screen.restore_tab_group(
                TabId::new(1),
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 1,
                        name: "Other".into(),
                    }),
                    ..Default::default()
                },
            );
            screen.sync_tab_bar_rows().unwrap();
            for index in 0..2 {
                assert_bar_height(&screen, index, configured);
            }
            screen.close_tab_by_id(TabId::new(1)).unwrap();
            screen.sync_tab_bar_rows().unwrap();
            assert_bar_height(&screen, 0, collapsed);
            let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
            tab.unset_fullscreen();
            tab.override_layout(
                layout,
                vec![],
                None,
                None,
                vec![],
                vec![],
                HashMap::new(),
                true,
                true,
                CLIENT,
                None,
            )
            .unwrap();
            screen.sync_tab_bar_rows().unwrap();
            assert_bar_height(&screen, 0, collapsed);
        }
    }
}

#[test]
fn tab_bar_height_changes_preserve_fullscreen() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    for count in [2, 1] {
        let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        tab.toggle_pane_no_ui_fullscreen(PaneId::Terminal(TerminalId::new(1)));
        assert!(tab.is_fullscreen_active());
        tab.set_tab_group_count(count).unwrap();
        assert!(tab.is_fullscreen_active());
        assert!(tab.fullscreen_covers_ui());
        tab.unset_fullscreen();
        assert_bar_height(&screen, 0, count);
    }
}

#[test]
fn tab_bar_expansion_keeps_valid_geometry_when_the_screen_is_too_short() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.resize_whole_tab(Size { cols: 80, rows: 2 }).unwrap();
    tab.set_tab_group_count(2).unwrap();
    let bar = tab
        .get_pane_with_id(PaneId::Plugin(PluginId::new(1)))
        .unwrap();
    assert_eq!(bar.position_and_size().rows.as_usize(), 1);
    let terminal = tab
        .get_pane_with_id(PaneId::Terminal(TerminalId::new(1)))
        .unwrap();
    assert_eq!(terminal.position_and_size().y, 1);
    assert_eq!(terminal.position_and_size().rows.as_usize(), 1);
    let instructions = receiver.len();
    tab.set_tab_group_count(2).unwrap();
    assert_eq!(
        receiver.len(),
        instructions,
        "a refused expansion must not cause a resize loop"
    );
    tab.resize_whole_tab(Size { cols: 80, rows: 24 }).unwrap();
    assert_bar_height(&screen, 0, 2);
}

#[test]
fn collapsed_tab_bar_restores_its_configured_height_and_expands_after_restore() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    assert_bar_height(&screen, 0, 1);
    let (raw, _) = yinz_session::session_serialization::serialize_session_layout(
        screen.get_layout_metadata(None, None).into(),
    )
    .unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None)
        .unwrap()
        .tabs
        .remove(0)
        .1;
    assert_eq!(
        layout.children[0].split_size,
        Some(yinz_types::geometry::SplitSize::Fixed(2))
    );
    let run = match layout.children[0].run.clone().unwrap() {
        Run::Plugin(run) => run,
        _ => panic!("tab bar plugin"),
    };
    let mut restored = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    restored.core.bus.senders.to_plugin = screen.core.bus.senders.to_plugin.clone();
    restored
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    restored.restore_tab_group(TabId::new(0), &layout);
    restored
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::from([(run, vec![PluginId::new(1)])]),
            TabId::new(0),
            true,
            CLIENT,
            None,
        )
        .unwrap();
    restored.sync_tab_bar_rows().unwrap();
    restored
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_selectable(PaneId::Plugin(PluginId::new(1)), false);
    assert_bar_height(&restored, 0, 1);
    new_tab(&mut restored, 2, TabId::new(1));
    restored.restore_tab_group(
        TabId::new(1),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Other".into(),
            }),
            ..Default::default()
        },
    );
    restored.sync_tab_bar_rows().unwrap();
    assert_bar_height(&restored, 0, 2);
}

fn grouped_screen() -> Screen {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    for (id, group) in [(0, 0), (1, 1), (2, 0), (3, 1)] {
        let tab = TabId::new(id);
        new_tab(&mut screen, id as u32 + 1, tab);
        screen.restore_tab_group(
            tab,
            &TiledPaneLayout {
                tab_group: Some(TabGroupInfo {
                    id: group,
                    name: format!("Group {group}"),
                }),
                group_focused: true,
                ..Default::default()
            },
        );
    }
    screen
}

#[test]
fn web_agents_snapshot_tracks_moves_renames_and_project_group_names() {
    use super::agent_control::{web_agents_reference, web_agents_snapshot};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = grouped_screen();
    let pane = PaneId::Terminal(TerminalId::new(4));
    for id in [1, 3, 4] {
        screen.with_pane(PaneId::Terminal(TerminalId::new(id)), |pane| {
            pane.terminal_mut().unwrap().set_agent_info(Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some(format!("conversation-{id}")),
                run_id: None,
            }));
        });
    }
    screen.core.pane_projects.insert(
        PaneId::Terminal(TerminalId::new(3)),
        "Shared Project".into(),
    );
    screen
        .update_pane_metadata(pane, "swamp.issue".into(), Some("moving".into()))
        .unwrap();
    let before = web_agents_snapshot(&mut screen);
    assert_eq!(before.len(), 3);
    for row in &before {
        assert_eq!(
            row.tab_group,
            Some(if row.pane.id == pane {
                TabGroupInfo {
                    id: 1,
                    name: "Group 1".into(),
                }
            } else {
                TabGroupInfo {
                    id: 0,
                    name: "Shared Project".into(),
                }
            })
        );
    }
    let agent = before.iter().find(|row| row.pane.id == pane).unwrap();
    assert_eq!(agent.pane.metadata["swamp.issue"], "moving");
    let reference = web_agents_reference(agent);
    screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 1,
                name: "Release".into(),
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    let renamed = web_agents_snapshot(&mut screen);
    let row = renamed.iter().find(|row| row.matches(&reference)).unwrap();
    assert_eq!(
        row.tab_group,
        Some(TabGroupInfo {
            id: 1,
            name: "Release".into()
        })
    );
    screen.core.default_mode_info.tab_groups = Some(false);
    let disabled = web_agents_snapshot(&mut screen);
    assert_eq!(
        disabled
            .iter()
            .find(|row| row.matches(&reference))
            .unwrap()
            .tab_group,
        row.tab_group
    );
    screen.core.default_mode_info.tab_groups = Some(true);
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    screen
        .tab_group_action(
            Action::MovePaneToPreviousTabGroup,
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    let moved = web_agents_snapshot(&mut screen);
    assert_eq!(moved.len(), 3);
    assert_eq!(
        moved
            .iter()
            .find(|row| row.matches(&reference))
            .unwrap()
            .pane
            .metadata["swamp.issue"],
        "moving"
    );
    assert!(moved.iter().all(|row| row.tab_group
        == Some(TabGroupInfo {
            id: 0,
            name: "Shared Project".into(),
        })));
}

#[test]
fn warped_tabs_carry_their_groups_displayed_name() {
    for project in [None, Some("工程")] {
        let mut screen = grouped_screen();
        if let Some(project) = project {
            screen
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(1)), project.to_owned());
        }
        let (_, _, prepared) = screen
            .check_tab_can_be_warped(Some(TabId::new(0)), CLIENT)
            .unwrap();
        assert_eq!(
            prepared.tiled_layout.tab_group,
            Some(TabGroupInfo {
                id: 0,
                name: project.unwrap_or("Group 0").to_owned(),
            })
        );
        assert!(!prepared.tiled_layout.group_focused);
    }
}

#[test]
fn warped_groups_stay_together_when_project_labels_change() {
    for existing in [false, true] {
        let mut source = grouped_screen();
        for (terminal, project) in [(1, "alpha"), (3, "beta")] {
            source
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(terminal)), project.into());
        }
        let mut destination = grouped_screen();
        if existing {
            destination.core.tab_groups.get_mut(&1).unwrap().name = "alpha + beta".into();
        }
        let mut arrivals = vec![];
        for (tab, project) in [(0, "alpha"), (2, "beta")] {
            let tab = TabId::new(tab);
            let (_, _, prepared) = source.check_tab_can_be_warped(Some(tab), CLIENT).unwrap();
            assert_eq!(
                prepared.tiled_layout.tab_group.as_ref().unwrap().name,
                if arrivals.is_empty() {
                    "alpha + beta"
                } else {
                    "beta"
                }
            );
            let payload = source
                .take_released_tab_for_warp(None, tab, vec![], prepared)
                .unwrap();
            assert_eq!(
                payload.source_instance_id,
                Some(source.core.instance_id.to_string())
            );
            let arrived = adopt_grouped_tab(&mut destination, *payload);
            let terminal = destination.core.tabs[&arrived].get_all_pane_ids()[0];
            destination
                .core
                .pane_projects
                .insert(terminal, project.into());
            arrivals.push(arrived);
            assert_eq!(
                destination
                    .tab_group_name(destination.core.tab_group_ids[&arrivals[0]])
                    .as_deref(),
                Some(if arrivals.len() == 1 {
                    "alpha"
                } else {
                    "alpha + beta"
                })
            );
        }
        let group = destination.core.tab_group_ids[&arrivals[0]];
        assert_eq!(destination.core.tab_group_ids[&arrivals[1]], group);
        assert_eq!(group, if existing { 1 } else { 2 });
    }
}

#[test]
fn warped_group_identity_includes_the_source_instance_and_expires_with_the_group() {
    let source = grouped_screen();
    let other_source = grouped_screen();
    assert_ne!(source.core.instance_id, other_source.core.instance_id);
    let source = source.core.instance_id.to_string();
    let other_source = other_source.core.instance_id.to_string();
    let payload = |instance: &str, id, name: &str| yinz_types::data::WarpedTab {
        source_instance_id: Some(instance.into()),
        tiled_layout: TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id,
                name: name.into(),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut destination = grouped_screen();
    for (instance, id, name, expected) in [
        (&source, 0, "first", 2),
        (&source, 1, "second", 3),
        (&other_source, 0, "other", 4),
        (&source, 0, "Group 1", 2),
        (&source, 1, "other", 3),
        (&other_source, 0, "first", 4),
    ] {
        let tab = adopt_grouped_tab(&mut destination, payload(instance, id, name));
        assert_eq!(destination.core.tab_group_ids[&tab], expected);
    }
    assert_eq!(destination.warp.warped_tab_groups.len(), 3);
    for tab in destination.group_tabs(2) {
        destination.close_tab_by_id(tab).unwrap();
    }
    assert_eq!(destination.warp.warped_tab_groups.len(), 2);
    assert!(!destination
        .warp
        .warped_tab_groups
        .contains_key(&(source.clone(), 0)));
    let tab = adopt_grouped_tab(&mut destination, payload(&source, 0, "Group 1"));
    assert_eq!(destination.core.tab_group_ids[&tab], 1);
    let remapped = adopt_grouped_tab(&mut destination, payload(&source, 9, "temporary"));
    let prior = destination.core.tab_group_ids[&remapped];
    let layout = TiledPaneLayout {
        tab_group: Some(TabGroupInfo {
            id: 1,
            name: "Group 1".into(),
        }),
        ..Default::default()
    };
    destination.restore_tab_group(remapped, &layout);
    assert!(destination.core.tabs.contains_key(&remapped));
    assert!(!destination.core.tab_groups.contains_key(&prior));
    let next = adopt_grouped_tab(&mut destination, payload(&source, 9, "second"));
    assert_eq!(destination.core.tab_group_ids[&next], 3);
    assert_eq!(destination.warp.warped_tab_groups[&(other_source, 0)], 4);
}

fn adopt_grouped_tab(screen: &mut Screen, payload: yinz_types::data::WarpedTab) -> TabId {
    let (to_plugin, receiver) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    let tab = screen.get_new_tab_id();
    screen
        .place_adopted_tab(
            payload,
            crate::pty::AdoptedTabPanes {
                tiled: vec![],
                floating: vec![],
            },
            CLIENT,
            false,
            None,
            None,
            None,
        )
        .unwrap();
    let layout = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
            _ => None,
        })
        .unwrap();
    keep_draining(receiver);
    screen
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(tab.get() as u32 + 10), None)],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    tab
}

#[test]
fn adopted_tabs_match_group_labels_using_destination_ids() {
    for (name, project, duplicate, expected_group) in [
        (Some("Group 1"), false, false, 1),
        (Some("Incoming"), false, false, 2),
        (Some("工程"), true, false, 1),
        (Some("Group 1"), false, true, 0),
        (Some("group 1"), false, false, 2),
        (Some("Default"), false, false, 0),
        (None, false, false, 1),
    ] {
        let mut screen = grouped_screen();
        screen.core.tab_groups.get_mut(&0).unwrap().name = if duplicate {
            "Group 1".into()
        } else {
            "Default".into()
        };
        if project {
            screen
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(2)), "工程".into());
        }
        let saved_name = screen
            .core
            .tab_groups
            .get(&expected_group)
            .map(|g| g.name.clone());
        let preferred = screen
            .core
            .tab_groups
            .get(&expected_group)
            .and_then(|g| g.preferred);
        let (to_plugin, receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let tab = screen.get_new_tab_id();
        screen
            .place_adopted_tab(
                yinz_types::data::WarpedTab {
                    tiled_layout: TiledPaneLayout {
                        tab_group: name.map(|name| TabGroupInfo {
                            id: 0,
                            name: name.to_owned(),
                        }),
                        group_focused: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                crate::pty::AdoptedTabPanes {
                    tiled: vec![],
                    floating: vec![],
                },
                CLIENT,
                false,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(screen.core.tab_group_ids[&tab], expected_group, "{name:?}");
        assert!(screen.warp.warped_tab_groups.is_empty());
        assert_eq!(
            screen.core.tab_groups[&expected_group].name,
            saved_name.unwrap_or_else(|| name.unwrap().to_owned()),
        );
        assert_eq!(screen.core.tab_groups[&expected_group].preferred, preferred);
        let layout = receiver
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
                _ => None,
            })
            .unwrap();
        assert_eq!(
            layout.tab_group.as_ref().map(|g| g.id),
            name.map(|_| expected_group)
        );
        assert!(!layout.group_focused);
        assert_eq!(
            screen.core.next_tab_group_id,
            if expected_group == 2 { 3 } else { 2 }
        );
    }
}

#[test]
fn rolled_back_tabs_restore_group_identity_and_existing_names() {
    for (duplicate, project, pruned) in [
        (true, false, false),
        (false, true, false),
        (true, false, true),
        (false, true, true),
    ] {
        let mut screen = grouped_screen();
        if duplicate {
            screen.core.tab_groups.get_mut(&0).unwrap().name = "Group 1".into();
        }
        if project {
            for (terminal, name) in [(2, "departing"), (4, "remaining")] {
                screen
                    .core
                    .pane_projects
                    .insert(PaneId::Terminal(TerminalId::new(terminal)), name.to_owned());
            }
        }
        if pruned {
            screen.close_tab_by_id(TabId::new(3)).unwrap();
        }
        let (_, _, prepared) = screen
            .check_tab_can_be_warped(Some(TabId::new(1)), CLIENT)
            .unwrap();
        let group = prepared.tiled_layout.tab_group.clone().unwrap();
        assert_eq!(group.id, 1);
        assert_eq!(
            group.name,
            if project && pruned {
                "departing"
            } else if project {
                "departing + remaining"
            } else {
                "Group 1"
            }
        );
        screen.empty_and_close_tab(TabId::new(1));
        assert_eq!(screen.core.tab_groups.contains_key(&1), !pruned);
        if project && !pruned {
            assert_eq!(screen.tab_group_name(1).as_deref(), Some("remaining"));
        }
        let preferred = screen
            .core
            .tab_groups
            .get(&1)
            .and_then(|group| group.preferred);
        let (to_plugin, receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let restored = screen.get_new_tab_id();
        let source = (screen.core.instance_id.to_string(), group.id);
        screen.warp.warped_tab_groups.insert(source.clone(), 0);
        screen
            .place_adopted_tab(
                yinz_types::data::WarpedTab {
                    source_instance_id: Some(source.0.clone()),
                    tiled_layout: prepared.tiled_layout,
                    ..Default::default()
                },
                crate::pty::AdoptedTabPanes {
                    tiled: vec![],
                    floating: vec![],
                },
                CLIENT,
                true,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(screen.core.tab_group_ids[&restored], group.id);
        assert_eq!(screen.warp.warped_tab_groups[&source], 0);
        let expected_name = if pruned {
            group.name.as_str()
        } else {
            "Group 1"
        };
        assert_eq!(screen.core.tab_groups[&1].name, expected_name);
        assert_eq!(screen.core.tab_groups[&1].preferred, preferred);
        assert_eq!(screen.core.tab_group_ids[&TabId::new(0)], 0);
        if !pruned {
            assert_eq!(screen.core.tab_group_ids[&TabId::new(3)], group.id);
        }
        assert_eq!(screen.core.next_tab_group_id, 2);
        let layout = receiver
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
                _ => None,
            })
            .unwrap();
        assert_eq!(
            layout.tab_group,
            Some(TabGroupInfo {
                id: 1,
                name: expected_name.into()
            })
        );
        assert!(!layout.group_focused);
    }
}

#[test]
fn group_names_follow_distinct_projects_in_tab_order() {
    let mut screen = grouped_screen();
    screen.core.pane_projects = [(1, "x"), (3, "y"), (2, "z"), (4, "z")]
        .into_iter()
        .map(|(id, name)| (PaneId::Terminal(TerminalId::new(id)), name.to_owned()))
        .collect();
    screen
        .get_tab_by_id_mut(TabId::new(0))
        .unwrap()
        .rename_by_user("notes".into());
    assert_eq!(screen.tab_group_info(TabId::new(0)).unwrap().name, "x + y");
    assert_eq!(screen.tab_group_name(1).unwrap(), "z");
    screen.move_group_tab(TabId::new(0), true).unwrap();
    assert_eq!(screen.tab_group_name(0).unwrap(), "y + x");
    screen.close_tab_by_id(TabId::new(2)).unwrap();
    assert_eq!(screen.tab_group_name(0).unwrap(), "x");
    screen
        .core
        .pane_projects
        .remove(&PaneId::Terminal(TerminalId::new(1)));
    assert_eq!(screen.tab_group_name(0).unwrap(), "Group 0");
}

#[test]
fn default_group_uses_projects_and_falls_back_when_none_are_known() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    assert_eq!(screen.tab_group_name(0).unwrap(), "Default");
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "x".into());
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(99)), "unrelated".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "x");
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "\n\r".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "Default");
}

#[test]
fn group_names_include_each_project_within_a_tab_without_branch_labels() {
    let mut screen = grouped_screen();
    screen
        .get_tab_by_id_mut(TabId::new(0))
        .unwrap()
        .horizontal_split(
            PaneId::Terminal(TerminalId::new(9)),
            None,
            None,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "x".into());
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(9)), "y".into());
    screen
        .core
        .tab_projects
        .insert(TabId::new(0), "x:main + y:topic".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "x + y");
}

#[test]
fn group_navigation_uses_local_order_and_remembers_tabs() {
    let mut screen = grouped_screen();
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    screen.switch_tab_prev(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(1),
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    screen
        .tab_group_action(Action::GoToNextTabGroup, CLIENT, None, &mut HashSet::new())
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    assert_eq!(
        screen.group_for_client(Some(CLIENT)),
        0,
        "explicit positions remain session-wide"
    );
}

#[test]
fn group_navigation_defers_stable_targets_until_tabs_load() {
    for closed in [None, Some(TabId::new(1)), Some(TabId::new(4))] {
        let mut screen = grouped_screen();
        let target = TabId::new(4);
        screen
            .new_tab(target, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        let mut switches = HashSet::new();
        screen
            .tab_group_action(
                Action::GoToTabInGroup {
                    index: TabNumber::new(3),
                },
                CLIENT,
                None,
                &mut switches,
            )
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
        assert_eq!(switches, HashSet::from([(target, CLIENT)]));
        if let Some(closed) = closed {
            screen.close_tab_by_id(closed).unwrap();
        }
        if closed != Some(target) {
            screen
                .apply_layout(
                    TiledPaneLayout::default(),
                    vec![],
                    vec![(TerminalId::new(9), None)],
                    vec![],
                    HashMap::new(),
                    target,
                    false,
                    CLIENT,
                    None,
                )
                .unwrap();
            assert!(!screen.core.tabs[&target].is_pending());
            if closed.is_some() {
                assert_eq!(screen.core.tabs[&target].position(), TabPosition::new(3));
            }
        }
        assert!(!screen.has_pending_tabs());
        screen.apply_deferred_tab_switches(&mut switches).unwrap();
        assert!(switches.is_empty());
        assert_eq!(
            screen.core.active_tab_ids[&CLIENT],
            if closed == Some(target) {
                TabId::new(3)
            } else {
                target
            }
        );
    }
}

#[test]
fn group_navigation_to_loaded_tab_waits_for_other_pending_tabs() {
    let mut screen = grouped_screen();
    screen
        .new_tab(TabId::new(4), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let mut switches = HashSet::new();
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(1),
            },
            CLIENT,
            None,
            &mut switches,
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(switches, HashSet::from([(TabId::new(1), CLIENT)]));
}

#[test]
fn new_group_tab_captures_membership_before_layout_arrives() {
    let mut screen = grouped_screen();
    let (tx, rx): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen
        .tab_group_action(Action::NewTabGroup, CLIENT, None, &mut HashSet::new())
        .unwrap();
    let tab = screen.core.tabs.keys().next_back().copied().unwrap();
    let group = screen.core.tab_group_ids[&tab];
    assert_eq!(screen.core.tab_groups[&group].name, "Group 2");
    assert!(screen.core.tabs[&tab].is_pending());
    assert!(rx
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::NewTab(..))));
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    screen
        .apply_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(9), None)],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    assert_eq!(screen.core.tab_group_ids[&tab], group);
    let next = screen.get_new_tab_id();
    new_tab(&mut screen, 10, next);
    assert_eq!(screen.core.tab_group_ids[&next], group);
}

#[test]
fn closing_tabs_removes_only_empty_groups_and_relocates_focus() {
    let mut screen = grouped_screen();
    screen.close_tab_by_id(TabId::new(3)).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    assert_eq!(screen.core.tab_groups.len(), 2);
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 0);
    assert_eq!(screen.core.tab_groups.len(), 1);
    assert!(!screen.core.tab_groups.contains_key(&1));
    assert!(screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 1,
                name: "Gone".into()
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .is_err());
}

#[test]
fn closing_group_syncs_scroll_mode_for_every_relocated_client() {
    for destination_scrolled in [false, true] {
        let mut screen = grouped_screen();
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        screen.go_to_tab(TabNumber::new(2), other).unwrap();
        for id in if destination_scrolled { [0, 2] } else { [1, 3] } {
            let pane = screen
                .core
                .tabs
                .get_mut(&TabId::new(id))
                .unwrap()
                .get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(id as u32 + 1)))
                .unwrap();
            pane.terminal_mut()
                .unwrap()
                .handle_pty_bytes(b"scrollback\r\n".repeat(100));
            pane.terminal_mut().unwrap().scroll_up(5);
        }
        let (before, after) = if destination_scrolled {
            (InputMode::Normal, InputMode::Scroll)
        } else {
            (InputMode::Scroll, InputMode::Normal)
        };
        for client in [CLIENT, other] {
            screen.change_mode(before, None, client).unwrap();
            assert_eq!(
                screen.active_pane_is_scrolled(client),
                !destination_scrolled
            );
        }
        let receiver = screen_wired_to_server(&mut screen);
        screen
            .tab_group_action(
                Action::CloseTabGroup { id: 1 },
                CLIENT,
                None,
                &mut HashSet::new(),
            )
            .unwrap();
        let modes: HashMap<_, _> = receiver
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::ChangeMode(client, mode, _) => Some((client, mode)),
                _ => None,
            })
            .collect();
        assert_eq!(modes, HashMap::from([(CLIENT, after), (other, after)]));
        for client in [CLIENT, other] {
            assert_eq!(screen.group_for_client(Some(client)), 0);
            assert_eq!(screen.active_pane_is_scrolled(client), destination_scrolled);
        }
    }
}

#[test]
fn closing_tab_skips_unusable_group_history_and_preferences() {
    for pending in [false, true] {
        for remembered_by in ["history", "preferred", "position"] {
            for fallback_group in [false, true] {
                let mut screen = grouped_screen();
                let source = TabId::new(4);
                new_tab(&mut screen, 5, source);
                if fallback_group {
                    screen.restore_tab_group(
                        source,
                        &TiledPaneLayout {
                            tab_group: Some(TabGroupInfo {
                                id: 2,
                                name: "Closing".into(),
                            }),
                            ..Default::default()
                        },
                    );
                }
                let unusable = TabId::new(1);
                screen
                    .core
                    .tabs
                    .get_mut(&unusable)
                    .unwrap()
                    .suppress_pane(PaneId::Terminal(TerminalId::new(2)), None);
                if pending {
                    screen.close_tab_by_id(unusable).unwrap();
                    screen
                        .new_tab(unusable, (vec![], vec![]), None, Some(CLIENT))
                        .unwrap();
                    screen.core.tab_group_ids.insert(unusable, 1);
                    // Keep the unusable tab first in group order even after recreating it.
                    screen
                        .core
                        .tabs
                        .get_mut(&unusable)
                        .unwrap()
                        .set_position(TabPosition::new(1));
                    screen
                        .core
                        .tabs
                        .get_mut(&TabId::new(2))
                        .unwrap()
                        .set_position(TabPosition::new(2));
                    screen
                        .core
                        .tabs
                        .get_mut(&TabId::new(3))
                        .unwrap()
                        .set_position(TabPosition::new(3));
                    screen
                        .core
                        .tabs
                        .get_mut(&source)
                        .unwrap()
                        .set_position(TabPosition::new(4));
                }
                screen.core.tab_history.insert(
                    CLIENT,
                    if remembered_by == "history" {
                        vec![unusable]
                    } else {
                        vec![]
                    },
                );
                screen.core.tab_groups.get_mut(&1).unwrap().preferred =
                    (remembered_by == "preferred").then_some(unusable);
                screen.close_tab_by_id(source).unwrap();
                assert_eq!(
                    screen.core.active_tab_ids[&CLIENT],
                    TabId::new(3),
                    "pending={pending}, remembered_by={remembered_by}, fallback={fallback_group}"
                );
                assert_eq!(
                    screen.get_active_pane_id(&CLIENT),
                    Some(PaneId::Terminal(TerminalId::new(4)))
                );
            }
        }
    }
}

#[test]
fn group_navigation_recovers_hidden_preferred_terminal() {
    for action in [Action::SwitchTabGroup { id: 0 }, Action::GoToNextTabGroup] {
        let mut screen = grouped_screen();
        let hidden = PaneId::Terminal(TerminalId::new(3));
        screen
            .core
            .tabs
            .get_mut(&TabId::new(2))
            .unwrap()
            .suppress_pane(hidden, None);
        assert!(!screen.core.tabs[&TabId::new(2)].has_selectable_panes());
        let metadata = screen.get_layout_metadata(None, None);
        let (raw, _) =
            yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
        let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
        assert!(layout.tabs[2].1.group_focused);
        screen
            .tab_group_action(action, CLIENT, None, &mut HashSet::new())
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(hidden));
        assert!(screen.core.tabs[&TabId::new(2)].has_selectable_panes());
    }
}

#[test]
fn palette_moves_stay_in_source_group_and_wrap_in_both_directions() {
    for direction in [Direction::Left, Direction::Right] {
        for source in [0, 2, 4] {
            let mut screen = grouped_screen();
            screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
            new_tab(&mut screen, 5, TabId::new(4));
            let source = TabId::new(source);
            let destination = match (source.get(), direction) {
                (0, Direction::Left) | (2, Direction::Right) => TabId::new(4),
                (0, Direction::Right) | (4, Direction::Left) => TabId::new(2),
                _ => TabId::new(0),
            };
            let pane = PaneId::Terminal(TerminalId::new(source.get() as u32 + 1));
            // Palette actions retain their source even if the client has since changed groups.
            screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
            screen
                .move_command_palette_pane(pane, source, Some(direction), CLIENT)
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
            assert_eq!(screen.core.tab_group_ids[&destination], 0);
            assert!(screen.core.tabs[&destination].has_pane_with_pid(&pane));
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        }
    }
}

#[test]
fn palette_move_from_singleton_group_reports_no_other_tab() {
    for direction in [Direction::Left, Direction::Right] {
        let mut screen = grouped_screen();
        screen.close_tab_by_id(TabId::new(1)).unwrap();
        let source = TabId::new(3);
        let pane = PaneId::Terminal(TerminalId::new(4));
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        screen
            .move_command_palette_pane(pane, source, Some(direction), CLIENT)
            .unwrap();
        assert_eq!(screen.core.tabs.len(), 3);
        assert_eq!(screen.core.active_tab_ids[&CLIENT], source);
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        assert!(rx.try_iter().any(|(instruction, _)| matches!(
            instruction,
            ScreenInstruction::Notify(message, ..) if message == "Pane was not moved: no other tab"
        )));
    }
}

#[test]
fn closing_a_tab_keeps_group_history_ready_for_toggle() {
    let mut screen = grouped_screen();
    new_tab(&mut screen, 5, TabId::new(4));
    screen.close_tab_by_id(TabId::new(4)).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(screen.core.tab_groups[&1].preferred, Some(TabId::new(3)));
    assert!(!screen.core.tab_history[&CLIENT].contains(&TabId::new(4)));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
}

#[test]
fn group_close_and_reorder_preserve_other_groups() {
    let mut screen = grouped_screen();
    screen.move_active_tab_to_left(CLIENT).unwrap();
    assert_eq!(
        screen.core.tabs[&TabId::new(0)].position(),
        TabPosition::new(0)
    );
    assert_eq!(
        screen.core.tabs[&TabId::new(2)].position(),
        TabPosition::new(2)
    );
    assert_eq!(
        screen.core.tabs[&TabId::new(3)].position(),
        TabPosition::new(1)
    );
    screen
        .tab_group_action(
            Action::CloseTabGroup { id: 1 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.tabs.len(), 2);
    assert!(screen.core.tabs.contains_key(&TabId::new(0)));
    assert!(screen.core.tabs.contains_key(&TabId::new(2)));
}

#[test]
fn closing_last_group_confirms_before_removing_its_guarding_plugin() {
    for destination in ["none", "pending", "nonselectable", "loaded"] {
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
        let (plugin_tx, _plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        new_tab(&mut screen, 1, TabId::new(0));
        new_tab(&mut screen, 2, TabId::new(1));
        let plugin = PluginId::new(42);
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(plugin), false);
        screen.set_quit_notice(plugin, Some("agent is still working".into()), true);
        if destination != "none" {
            let other = TabId::new(2);
            if destination == "pending" {
                screen.new_tab(other, (vec![], vec![]), None, None).unwrap();
            } else {
                new_tab(&mut screen, 3, other);
                if destination == "nonselectable" {
                    screen
                        .core
                        .tabs
                        .get_mut(&other)
                        .unwrap()
                        .suppress_pane(PaneId::Terminal(TerminalId::new(3)), None);
                }
            }
            screen.restore_tab_group(
                other,
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 1,
                        name: "Other".into(),
                    }),
                    ..Default::default()
                },
            );
        }
        let acting_client = ClientId::new(2);
        screen.add_client(acting_client).unwrap();
        let before = screen.core.tab_group_ids.clone();
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
        screen
            .tab_group_action(
                Action::CloseTabGroup { id: 0 },
                acting_client,
                Some(crate::NotificationEnd::new(completion_tx)),
                &mut HashSet::new(),
            )
            .unwrap();
        let launch = rx
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::LaunchPlugin(request) => {
                    let LaunchPluginRequest {
                        run_plugin: plugin,
                        client_id: client,
                        completion_tx: completion,
                        ..
                    } = *request;
                    Some((plugin, client, completion))
                },
                _ => None,
            });
        if destination == "loaded" {
            assert!(launch.is_none());
            assert_eq!(screen.core.tabs.len(), 1);
            assert!(screen.core.tabs.contains_key(&TabId::new(2)));
            assert!(!screen.quit_is_guarded());
        } else {
            let (plugin, client, completion) = launch.expect(destination);
            assert_eq!(client, acting_client);
            let RunPluginOrAlias::RunPlugin(plugin) = plugin else {
                panic!("expected quit confirmation plugin");
            };
            assert_eq!(
                plugin.configuration.inner()["notice"],
                "agent is still working"
            );
            assert_eq!(plugin.configuration.inner()["reason"], "last_pane");
            assert!(completion.is_some());
            assert!(completion_rx.try_recv().is_err());
            drop(completion);
            assert!(completion_rx.try_recv().is_ok());
            assert_eq!(screen.core.tab_group_ids, before, "{destination}");
            assert!(screen.core.tabs[&TabId::new(0)]
                .has_pane_with_pid(&PaneId::Plugin(PluginId::new(42))));
            assert!(screen.quit_is_guarded());
            assert!(screen.core.deferred_tab_closes.is_empty());
        }
    }
}

#[test]
fn closing_last_unguarded_group_closes_every_tab() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .tab_group_action(
            Action::CloseTabGroup { id: 0 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert!(screen.core.tabs.is_empty());
    assert!(screen.core.tab_groups.is_empty());
}

#[test]
fn group_focus_is_per_client() {
    let mut screen = grouped_screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.go_to_tab(TabNumber::new(1), other).unwrap();
    assert_eq!(screen.group_for_client(Some(other)), 0);
    assert_eq!(screen.group_for_client(Some(CLIENT)), 1);
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    assert_eq!(screen.core.active_tab_ids[&other], TabId::new(0));
}

#[test]
fn saved_groups_round_trip_names_order_membership_and_preferred_tabs() {
    let mut screen = grouped_screen();
    screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 0,
                name: "工程".into(),
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "project".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "project");
    let metadata = screen.get_layout_metadata(None, None);
    let (raw, _) =
        yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
    assert_eq!(
        layout
            .tabs
            .iter()
            .map(|(_, layout, _)| layout.tab_group.as_ref().unwrap().id)
            .collect::<Vec<_>>(),
        vec![0, 1, 0, 1]
    );
    assert_eq!(layout.tabs[0].1.tab_group.as_ref().unwrap().name, "工程");
    assert!(layout.tabs[2].1.group_focused);
    assert!(layout.tabs[3].1.group_focused);
    assert!(!layout.tabs[0].1.group_focused);
    let mut restored = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    for (index, (_, layout, _)) in layout.tabs.iter().enumerate() {
        let id = TabId::new(index);
        restored
            .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        restored.restore_tab_group(id, layout);
    }
    assert_eq!(restored.core.tab_groups[&0].name, "工程");
    assert_eq!(restored.core.tab_groups[&1].preferred, Some(TabId::new(3)));
    assert_eq!(restored.core.next_tab_group_id, 2);
    for (index, (_, layout, _)) in layout.tabs.into_iter().enumerate() {
        restored
            .apply_layout(
                layout,
                vec![],
                vec![(TerminalId::new(index as u32 + 10), None)],
                vec![],
                HashMap::new(),
                TabId::new(index),
                index == 3,
                CLIENT,
                None,
            )
            .unwrap();
    }
    restored
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(restored.core.active_tab_ids[&CLIENT], TabId::new(2));
}

#[test]
fn last_pane_exit_removes_group_but_pending_tabs_keep_it_alive() {
    let mut screen = grouped_screen();
    for id in [1, 3] {
        screen
            .core
            .tabs
            .get_mut(&TabId::new(id))
            .unwrap()
            .close_pane(
                PaneId::Terminal(TerminalId::new(id as u32 + 1)),
                false,
                None,
            );
    }
    screen.settle_tabs().unwrap();
    assert!(!screen.core.tab_groups.contains_key(&1));
    let pending = screen.get_new_tab_id();
    screen
        .new_tab(pending, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen.close_tab_by_id(TabId::new(0)).unwrap();
    screen.close_tab_by_id(TabId::new(2)).unwrap();
    assert!(screen.core.tab_groups.contains_key(&0));
    assert!(screen.core.tabs[&pending].is_pending());
}

#[test]
fn move_pane_between_groups_follows_both_directions_and_wraps() {
    for (action, source, destination) in [
        (Action::MovePaneToNextTabGroup, 0, 1),
        (Action::MovePaneToPreviousTabGroup, 0, 3),
        (Action::MovePaneToNextTabGroup, 3, 2),
        (Action::MovePaneToPreviousTabGroup, 1, 2),
    ] {
        for floating in [false, true] {
            let mut screen = grouped_screen();
            screen.restore_tab_group(
                TabId::new(3),
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 2,
                        name: "Third".into(),
                    }),
                    ..Default::default()
                },
            );
            screen
                .switch_active_tab(TabPosition::new(source), None, true, CLIENT)
                .unwrap();
            let pane = PaneId::Terminal(TerminalId::new(42));
            add_pane_to_tab(&mut screen, TabId::new(source), pane, floating);
            screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .focus_pane_with_id(pane, false, false, CLIENT)
                .unwrap();
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
            screen
                .tab_group_action(action.clone(), CLIENT, None, &mut HashSet::new())
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(destination));
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
            assert_eq!(
                screen.core.tabs[&TabId::new(destination)].pane_id_is_floating(&pane),
                floating
            );
            assert!(!screen.core.tabs[&TabId::new(source)].has_pane_with_pid(&pane));
        }
    }
}

#[test]
fn move_pane_between_groups_syncs_scroll_mode_with_final_focus() {
    for action in [
        Action::MovePaneToNextTabGroup,
        Action::MovePaneToPreviousTabGroup,
    ] {
        for source_scrolled in [false, true] {
            for mode in [InputMode::Normal, InputMode::Scroll, InputMode::Tab] {
                let mut screen = grouped_screen();
                let source = TabId::new(3);
                let destination = TabId::new(2);
                let moved = PaneId::Terminal(TerminalId::new(4));
                let resident = PaneId::Terminal(TerminalId::new(3));
                for (tab, pane, scrolled) in [
                    (source, moved, source_scrolled),
                    (destination, resident, !source_scrolled),
                ] {
                    let pane = screen
                        .core
                        .tabs
                        .get_mut(&tab)
                        .unwrap()
                        .get_pane_with_id_mut(pane)
                        .unwrap();
                    pane.terminal_mut()
                        .unwrap()
                        .handle_pty_bytes(b"scrollback\r\n".repeat(100));
                    if scrolled {
                        pane.terminal_mut().unwrap().scroll_up(5);
                    }
                }
                screen.change_mode(mode, None, CLIENT).unwrap();
                assert_eq!(screen.get_active_pane_id(&CLIENT), Some(moved));
                let receiver = screen_wired_to_server(&mut screen);
                screen
                    .tab_group_action(action.clone(), CLIENT, None, &mut HashSet::new())
                    .unwrap();

                assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
                assert_eq!(screen.get_active_pane_id(&CLIENT), Some(moved));
                for (pane, scrolled) in [(moved, source_scrolled), (resident, !source_scrolled)] {
                    assert_eq!(
                        screen.core.tabs[&destination]
                            .get_pane_with_id(pane)
                            .unwrap()
                            .terminal()
                            .unwrap()
                            .scroll_position()
                            .0,
                        if scrolled { 5 } else { 0 },
                    );
                }
                let expected_mode = if mode == InputMode::Tab {
                    mode
                } else if source_scrolled {
                    InputMode::Scroll
                } else {
                    InputMode::Normal
                };
                let changes: Vec<_> = receiver
                    .try_iter()
                    .filter_map(|(instruction, _)| match instruction {
                        ServerInstruction::ChangeMode(client, mode, _) => Some((client, mode)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    changes,
                    if mode == expected_mode {
                        vec![]
                    } else {
                        vec![(CLIENT, expected_mode)]
                    },
                    "action {action:?}, source scrolled {source_scrolled}, initial mode {mode:?}",
                );
                // Apply the queued server response only after checking for intermediate-focus changes.
                for (client, mode) in changes {
                    screen.change_mode(mode, None, client).unwrap();
                }
                assert_eq!(screen.core.mode_info[&CLIENT].mode, expected_mode);
                assert_eq!(screen.active_pane_is_scrolled(CLIENT), source_scrolled);
            }
        }
    }
}

#[test]
fn move_pane_to_group_uses_history_then_preferred_then_first_loaded_tab() {
    for (history, preferred, expected) in [(true, true, 0), (false, true, 2), (false, false, 0)] {
        let mut screen = grouped_screen();
        screen
            .core
            .tab_history
            .insert(CLIENT, if history { vec![TabId::new(0)] } else { vec![] });
        screen.core.tab_groups.get_mut(&0).unwrap().preferred = preferred.then_some(TabId::new(2));
        let pane = screen.get_active_pane_id(&CLIENT).unwrap();
        screen
            .tab_group_action(
                Action::MovePaneToNextTabGroup,
                CLIENT,
                None,
                &mut HashSet::new(),
            )
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(expected));
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        screen.settle_tabs().unwrap();
        assert!(
            !screen.core.tabs.contains_key(&TabId::new(3)),
            "empty source tab is cleaned up"
        );
        assert_eq!(screen.core.tabs.len(), 3, "no replacement tab");
    }
}

#[test]
fn move_pane_to_group_skips_pending_groups() {
    let mut screen = grouped_screen();
    screen.restore_tab_group(
        TabId::new(3),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 2,
                name: "Third".into(),
            }),
            ..Default::default()
        },
    );
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    screen
        .new_tab(TabId::new(4), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen.restore_tab_group(
        TabId::new(4),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Pending".into(),
            }),
            ..Default::default()
        },
    );
    screen
        .switch_active_tab(TabPosition::new(0), None, true, CLIENT)
        .unwrap();
    let pane = screen.get_active_pane_id(&CLIENT).unwrap();
    screen
        .tab_group_action(
            Action::MovePaneToNextTabGroup,
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
}

#[test]
fn move_pane_to_group_without_destination_or_room_preserves_pane_and_focus() {
    for no_other_group in [true, false] {
        let mut screen = grouped_screen();
        let source = TabId::new(3);
        if no_other_group {
            for group in screen.core.tab_group_ids.values_mut() {
                *group = 1;
            }
            screen.prune_tab_groups();
        } else {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(2))
                .unwrap()
                .resize_whole_tab(Size { cols: 4, rows: 2 })
                .unwrap();
        }
        let pane = screen.get_active_pane_id(&CLIENT).unwrap();
        let (sender, errors) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(sender));
        screen
            .tab_group_action(
                Action::MovePaneToNextTabGroup,
                CLIENT,
                None,
                &mut HashSet::new(),
            )
            .unwrap();
        assert!(errors.try_iter().any(|(job, _)| matches!(job,
            BackgroundJob::DisplayPaneError(None, panes, message)
                if panes == vec![pane] && message == if no_other_group {
                    "No other tab groups to add pane to!"
                } else { "Could not move pane to tab group!" }
        )));
        assert_eq!(screen.core.active_tab_ids[&CLIENT], source);
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        assert!(screen.core.tabs[&source].has_pane_with_pid(&pane));
        assert_eq!(screen.core.tabs.len(), 4);
    }
}

#[test]
fn moving_last_pane_out_of_group_removes_group_without_replacement() {
    let mut screen = grouped_screen();
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    let pane = screen.get_active_pane_id(&CLIENT).unwrap();
    screen
        .tab_group_action(
            Action::MovePaneToPreviousTabGroup,
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    assert_eq!(screen.core.tabs.len(), 2);
    assert_eq!(screen.core.tab_groups.len(), 1);
    assert!(screen.core.tab_groups.contains_key(&0));
}

#[test]
fn cli_group_lookup_uses_display_names_and_lowest_id() {
    let mut screen = grouped_screen();
    for id in [0, 1] {
        screen
            .tab_group_action(
                Action::RenameTabGroup {
                    id,
                    name: "duplicate".into(),
                },
                CLIENT,
                None,
                &mut HashSet::new(),
            )
            .unwrap();
    }
    screen
        .tab_group_action(
            Action::GoToTabGroupName {
                name: "duplicate".into(),
                create: true,
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 0);
    assert_eq!(screen.core.tab_groups.len(), 2);
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(2)), "project".into());
    screen
        .tab_group_action(
            Action::GoToTabGroupName {
                name: "project".into(),
                create: false,
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 1);
    screen
        .tab_group_action(
            Action::RenameCurrentTabGroup {
                name: "clean\n\rname".into(),
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.tab_groups[&1].name, "cleanname");
    assert_eq!(screen.tab_group_name(1).as_deref(), Some("project"));
}

#[test]
fn cli_group_errors_reach_completion() {
    for action in [
        Action::SwitchTabGroup { id: 99 },
        Action::RenameTabGroup {
            id: 99,
            name: "missing".into(),
        },
        Action::CloseTabGroup { id: 99 },
        Action::GoToTabGroupName {
            name: "missing".into(),
            create: false,
        },
    ] {
        let mut screen = grouped_screen();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        assert!(screen
            .tab_group_action(
                action,
                CLIENT,
                Some(crate::NotificationEnd::new(tx)),
                &mut HashSet::new(),
            )
            .is_err());
        assert!(rx.try_recv().unwrap().error_message.is_some());
    }
}

#[test]
fn cli_group_creation_waits_for_layout_and_reports_group_id() {
    let mut screen = grouped_screen();
    let (tx, rx): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (done, mut result) = tokio::sync::oneshot::channel();
    screen
        .tab_group_action(
            Action::NewNamedTabGroup {
                name: Some("named\n".into()),
            },
            CLIENT,
            Some(crate::NotificationEnd::new(done)),
            &mut HashSet::new(),
        )
        .unwrap();
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    let (tab, completion) = rx
        .try_iter()
        .find_map(|(instruction, _)| {
            if let PluginInstruction::NewTab(_, _, _, _, tab, _, _, _, _, completion) = instruction
            {
                Some((tab, completion))
            } else {
                None
            }
        })
        .unwrap();
    let group = screen.core.tab_group_ids[&tab];
    assert_eq!(screen.core.tab_groups[&group].name, "named");
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(9), None)],
            vec![],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            completion,
            None,
            &mut crate::screen::thread_main::PendingEvents::default(),
        )
        .unwrap();
    let result = result.try_recv().unwrap();
    assert_eq!(result.stdout_message, Some(group.to_string()));
    assert_eq!(result.error_message, None);
}

#[test]
fn disabled_groups_use_all_tabs_and_preserve_assignments() {
    let mut screen = grouped_screen();
    let original = screen.core.tab_group_ids.clone();
    let mut config = ScreenConfig::from_config(&Config::default());
    config.tab_groups = false;
    screen
        .reconfigure(config.clone(), Keybinds::default(), CLIENT)
        .unwrap();
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
    screen.switch_tab_prev(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(2),
            },
            CLIENT,
            None,
            &mut HashSet::new(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.move_active_tab_to_left(CLIENT).unwrap();
    assert_eq!(
        screen.core.tabs[&TabId::new(3)].position(),
        TabPosition::new(2)
    );
    for action in [
        Action::NewTabGroup,
        Action::GoToNextTabGroup,
        Action::CloseCurrentTabGroup,
        Action::RenameCurrentTabGroup {
            name: "ignored".into(),
        },
        Action::MovePaneToNextTabGroup,
    ] {
        screen
            .tab_group_action(action, CLIENT, None, &mut HashSet::new())
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
        assert_eq!(screen.core.tab_group_ids, original);
        assert_eq!(screen.core.tabs.len(), 4);
    }
    assert_eq!(screen.core.tab_groups[&1].name, "Group 1");
    config.tab_groups = true;
    screen
        .reconfigure(config, Keybinds::default(), CLIENT)
        .unwrap();
    assert_eq!(screen.core.tab_group_ids, original);
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
}

#[test]
fn disabled_group_bar_serialization_retains_two_row_layout() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver) = yinz_runtime::channels::unbounded();
    screen
        .core
        .bus
        .senders
        .replace_to_plugin(SenderWithContext::new(sender));
    screen.core.default_mode_info.tab_groups = Some(false);
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"layout { tab {
        pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
        pane
    }; }"#,
        None,
        None,
        None,
    )
    .unwrap()
    .tabs
    .remove(0)
    .1;
    let plugin = match layout.children[0].run.as_ref().unwrap() {
        Run::Plugin(plugin) => plugin.clone(),
        _ => unreachable!(),
    };
    screen
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::from([(plugin, vec![PluginId::new(1)])]),
            TabId::new(0),
            true,
            CLIENT,
            None,
        )
        .unwrap();
    assert_eq!(screen.core.tabs[&TabId::new(0)].get_viewport().y, 1);
    let metadata = screen.get_layout_metadata(None, None);
    let (raw, _) =
        yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
    assert_eq!(
        layout.tabs[0].1.children[0].split_size,
        Some(yinz_types::geometry::SplitSize::Fixed(2)),
        "{raw}"
    );
}

fn cutout(rows: usize) -> Option<yinz_types::data::CutoutColumns> {
    Some(yinz_types::data::CutoutColumns {
        start: 30,
        end: 45,
        rows,
    })
}

/// The bar fills the rows that fit beside every viewer's display cutout, and only the windows
/// that have one are told to draw them there.
#[test]
fn tab_bar_fills_the_rows_beside_every_viewers_cutout() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    let bar = PluginId::new(1);
    let first = TabId::new(0);
    let settle = |screen: &mut Screen| screen.sync_tab_bar_rows().unwrap();
    let top_rows = |screen: &Screen, client| screen.core.tabs[&first].top_rows(client);
    settle(&mut screen);
    assert_bar_height(&screen, 0, 1);
    assert_eq!(top_rows(&screen, CLIENT), 1);

    screen.update_top_row_cutout(CLIENT, cutout(2)).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 2);
    assert_eq!(top_rows(&screen, CLIENT), 2);
    assert_eq!(
        screen.core.tabs[&first].plugin_top_cutout(bar, CLIENT),
        cutout(2)
    );

    // A viewer without a cutout shares the bar, so it goes back to one row.
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 1);
    assert_eq!(top_rows(&screen, CLIENT), 1);
    // With tab groups the bar has two rows anyway, and each window places them for itself.
    screen
        .core
        .tabs
        .get_mut(&first)
        .unwrap()
        .set_tab_group_count(2)
        .unwrap();
    assert_bar_height(&screen, 0, 2);
    assert_eq!(top_rows(&screen, CLIENT), 2);
    assert_eq!(top_rows(&screen, other), 1);
    settle(&mut screen);
    screen.update_top_row_cutout(other, cutout(3)).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 2);
    screen.update_top_row_cutout(CLIENT, cutout(3)).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 3);

    // A pane over the whole screen leaves no bar beside the cutout.
    let tab = screen.core.tabs.get_mut(&first).unwrap();
    tab.toggle_pane_no_ui_fullscreen(PaneId::Terminal(TerminalId::new(1)));
    assert_eq!(tab.top_rows(CLIENT), 1);
    tab.unset_fullscreen();

    // Leaving fullscreen clears the cutout, and an absurd report cannot take the screen.
    screen.update_top_row_cutout(other, cutout(1000)).unwrap();
    screen.update_top_row_cutout(CLIENT, cutout(1000)).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 4);
    screen.update_top_row_cutout(CLIENT, None).unwrap();
    settle(&mut screen);
    assert_bar_height(&screen, 0, 1);
}

/// Bars whose layout fixes another height keep it, and a tab nobody views keeps its panes.
#[test]
fn rows_beside_a_cutout_respect_fixed_bars_and_unviewed_tabs() {
    for configured in [1, 3] {
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
        let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        tab_with_bar(&mut screen, 0, configured, false);
        screen.update_top_row_cutout(CLIENT, cutout(2)).unwrap();
        screen.sync_tab_bar_rows().unwrap();
        assert_bar_height(&screen, 0, configured);
        let tab = &screen.core.tabs[&TabId::new(0)];
        assert_eq!(tab.top_rows(CLIENT), configured.min(2));
    }
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.update_top_row_cutout(CLIENT, cutout(2)).unwrap();
    screen.sync_tab_bar_rows().unwrap();
    tab_with_bar(&mut screen, 1, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    assert_bar_height(&screen, 0, 2);
    assert_bar_height(&screen, 1, 2);
}

/// A window adds the bar's extra rows beside its notch to its grid. With a shorter viewer those
/// rows must not push the tab off the window's top row, which would take them away again.
#[test]
fn rows_a_window_adds_beside_its_cutout_do_not_move_the_tab() {
    use yinz_types::render_negotiation::{Offer, Request};
    let size = |rows| Size { cols: 80, rows };
    // The other viewer is an ordinary terminal one row shorter, with tab groups giving the bar
    // its second row, or a notch window that has not answered with its own added rows yet.
    for (rows, groups, other_rows) in [(2, 2, 23), (3, 1, 24), (4, 1, 23)] {
        let mut screen = create_non_mirrored_screen(size(24));
        let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        let _server = screen_wired_to_server(&mut screen);
        tab_with_bar(&mut screen, 0, 2, false);
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        screen.set_client_size(other, size(other_rows)).unwrap();
        screen
            .negotiate_render(CLIENT, Request::Offer(Offer::reader(None)))
            .unwrap();
        screen.update_top_row_cutout(CLIENT, cutout(rows)).unwrap();
        if groups == 1 {
            screen.update_top_row_cutout(other, cutout(rows)).unwrap();
        }
        let mut told = Vec::new();
        for _ in 0..6 {
            let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
            tab.set_tab_group_count(groups).unwrap();
            screen.render_to_clients().unwrap();
            told.push(screen.core.native_render_clients[&CLIENT].top_rows());
            assert_eq!(screen.core.client_presentations[&CLIENT].1.offset(), (0, 0));
            // The window answers each frame with the grid those rows leave it.
            let answer = size(24 + told[told.len() - 1] - 1);
            screen.set_client_size(CLIENT, answer).unwrap();
        }
        assert_eq!(told, [rows; 6], "{groups} groups");

        // Without its cutout the window has no added rows, and centring counts all of them.
        screen.update_top_row_cutout(CLIENT, None).unwrap();
        screen
            .set_client_size(CLIENT, size(other_rows + 4))
            .unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(screen.core.client_presentations[&CLIENT].1.offset(), (0, 2));
    }
}

/// A screen with the channels its frames and plugin updates go to.
struct NotchWindow {
    screen: Screen,
    _server: channels::Receiver<(ServerInstruction, ErrorContext)>,
    _plugins: channels::Receiver<(PluginInstruction, ErrorContext)>,
}

/// A notch window on tab 1, with bars of `bars[i]` rows on tab `i`, two rows beside its notch
/// and `other` (with its rows) as a second, ordinary viewer that has the same cutout.
fn notch_window_with_tabs(bars: [usize; 2], other: Option<usize>) -> NotchWindow {
    use yinz_types::render_negotiation::{Offer, Request};
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, plugins): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let server = screen_wired_to_server(&mut screen);
    tab_with_bar(&mut screen, 0, bars[0], false);
    tab_with_bar(&mut screen, 1, bars[1], false);
    if let Some(rows) = other {
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        screen
            .set_client_size(other, Size { cols: 80, rows })
            .unwrap();
        screen.update_top_row_cutout(other, cutout(2)).unwrap();
    }
    screen
        .negotiate_render(CLIENT, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.update_top_row_cutout(CLIENT, cutout(2)).unwrap();
    NotchWindow {
        screen,
        _server: server,
        _plugins: plugins,
    }
}

/// The rows `CLIENT`'s tab had after each frame, with the window answering each frame with
/// the grid the top rows it was told leave it: 24 rows and one for each extra top row.
fn rows_until_the_window_answers(screen: &mut Screen) -> Vec<usize> {
    let mut seen = Vec::new();
    for _ in 0..3 {
        screen.render_to_clients().unwrap();
        let tab = screen.core.active_tab_ids[&CLIENT];
        seen.push(screen.core.tabs[&tab].get_display_area().rows);
        let told = screen.core.native_render_clients[&CLIENT].top_rows();
        let answer = Size {
            cols: 80,
            rows: 24 + told - 1,
        };
        screen.set_client_size(CLIENT, answer).unwrap();
    }
    seen
}

/// A tab is laid out for the rows its own top rows give the window, not those the tab it
/// replaced left there, so its panes get the window's answer as their only size.
#[test]
fn switching_tabs_lays_each_out_for_its_own_rows_beside_the_notch() {
    let mut window = notch_window_with_tabs([2, 1], None);
    let screen = &mut window.screen;
    assert_eq!(rows_until_the_window_answers(screen), [24, 24, 24]);
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    assert_eq!(rows_until_the_window_answers(screen), [25, 25, 25]);
    screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
    assert_eq!(rows_until_the_window_answers(screen), [24, 24, 24]);
}

/// A pane over the whole screen takes the bar's extra rows away in the frame that shows it,
/// and leaving it gives them back the same way.
#[test]
fn fullscreen_over_the_bar_lays_the_tab_out_once() {
    let mut window = notch_window_with_tabs([1, 2], None);
    let screen = &mut window.screen;
    assert_eq!(rows_until_the_window_answers(screen), [25, 25, 25]);
    let terminal = PaneId::Terminal(TerminalId::new(2));
    let tab = screen.core.tabs.get_mut(&TabId::new(1)).unwrap();
    tab.toggle_pane_no_ui_fullscreen(terminal);
    assert_eq!(rows_until_the_window_answers(screen), [24, 24, 24]);
    let tab = screen.core.tabs.get_mut(&TabId::new(1)).unwrap();
    tab.toggle_pane_no_ui_fullscreen(terminal);
    assert_eq!(rows_until_the_window_answers(screen), [25, 25, 25]);
}

/// An ordinary terminal adds no rows beside its cutout, so only the notch window's size moves
/// with the tab, and the tab still fits the smaller of the two.
#[test]
fn only_notch_windows_add_rows_for_a_tab() {
    let mut window = notch_window_with_tabs([1, 2], Some(24));
    let screen = &mut window.screen;
    // Both viewers start at the top, so the bar keeps its two rows beside the notch.
    assert_eq!(rows_until_the_window_answers(screen), [24, 24, 24]);
    let tab = TabId::new(1);
    assert_eq!(screen.core.tabs[&tab].top_rows(CLIENT), 2);
    let other = ClientId::new(2);
    let reported = screen.core.client_sizes[&other];
    assert_eq!(screen.client_size_for_tab(other, tab, reported), reported);
    assert_eq!(
        screen
            .client_size_for_tab(CLIENT, tab, screen.core.client_sizes[&CLIENT])
            .rows,
        25
    );
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    assert_eq!(rows_until_the_window_answers(screen), [24, 24, 24]);
    assert_eq!(screen.core.client_sizes[&CLIENT].rows, 24);
}

/// A window leaving fullscreen sends its new size before it clears its cutout. That size has
/// no rows beside a notch, so the tab still fills all of it.
#[test]
fn a_window_leaving_its_notch_resizes_before_it_clears_the_cutout() {
    let mut window = notch_window_with_tabs([1, 2], None);
    let screen = &mut window.screen;
    assert_eq!(rows_until_the_window_answers(screen), [25, 25, 25]);
    screen
        .set_client_size(CLIENT, Size { cols: 80, rows: 20 })
        .unwrap();
    screen.render_to_clients().unwrap();
    screen.update_top_row_cutout(CLIENT, None).unwrap();
    screen.render_to_clients().unwrap();
    let tab = screen.core.active_tab_ids[&CLIENT];
    assert_eq!(screen.core.tabs[&tab].get_display_area().rows, 20);
    assert_eq!(screen.core.client_presentations[&CLIENT].1.offset(), (0, 0));
}

/// Until a window answers a frame that took rows from beside its notch, the size it last
/// reported still holds them, so a frame in between keeps the tab at the window's top.
#[test]
fn a_tab_stays_at_the_top_until_the_window_answers_for_fewer_rows() {
    use yinz_types::render_negotiation::{Offer, Request};
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _plugins): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    tab_with_bar(&mut screen, 0, 2, false);
    tab_with_bar(&mut screen, 1, 1, false);
    screen
        .negotiate_render(CLIENT, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.update_top_row_cutout(CLIENT, cutout(3)).unwrap();
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    for _ in 0..2 {
        screen.render_to_clients().unwrap();
        let told = screen.core.native_render_clients[&CLIENT].top_rows();
        let answer = Size {
            cols: 80,
            rows: 24 + told - 1,
        };
        screen.set_client_size(CLIENT, answer).unwrap();
    }
    assert_eq!(screen.core.client_sizes[&CLIENT].rows, 26);
    screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
    for frame in 0..2 {
        screen.render_to_clients().unwrap();
        assert_eq!(
            screen.core.client_presentations[&CLIENT].1.offset(),
            (0, 0),
            "frame {frame}"
        );
    }
    assert_eq!(screen.core.native_render_clients[&CLIENT].top_rows(), 1);
}
