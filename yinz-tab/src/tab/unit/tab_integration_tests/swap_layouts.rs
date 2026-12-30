use super::*;

#[test]
fn single_pane_reports_active_swap_layout_and_dirty_state() {
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"
        layout {
            pane
            swap_tiled_layout name="single" {
                tab { pane; }
            }
        }
        "#,
        None,
        None,
        None,
    )
    .unwrap();
    let mut tab = create_new_tab_with_swap_layouts(
        Size {
            cols: 121,
            rows: 20,
        },
        ModeInfo::default(),
        (layout.swap_tiled_layouts, layout.swap_floating_layouts),
        None,
        true,
        true,
    );
    assert_eq!(
        tab.tiled_panes
            .get_panes()
            .filter(|(_, p)| p.selectable())
            .count(),
        1
    );
    assert_eq!(tab.swap_layout_info(), (Some("BASE".into()), false));

    tab.next_swap_layout().unwrap();
    assert_eq!(tab.swap_layout_info(), (Some("single".into()), false));

    tab.swap_layouts.set_is_tiled_damaged();
    assert_eq!(tab.swap_layout_info(), (Some("single".into()), true));

    tab.previous_swap_layout().unwrap();
    assert_eq!(tab.swap_layout_info(), (Some("single".into()), false));
    tab.previous_swap_layout().unwrap();
    assert_eq!(tab.swap_layout_info(), (Some("BASE".into()), false));
}

#[test]
fn pending_pane_insertion_preserves_title_borderless_and_swap_layout() {
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"
        layout {
            pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
            pane
            pane size=1 borderless=true { plugin location="yinz:status-bar"; }
            swap_tiled_layout name="ui" {
                tab {
                    pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                    pane { children; }
                    pane size=1 borderless=true { plugin location="yinz:status-bar"; }
                }
            }
        }
        "#,
        None,
        None,
        None,
    )
    .unwrap();
    let client_id = ClientId::new(1);
    let pane_id = PaneId::Terminal(TerminalId::new(2));
    for borderless in [false, true] {
        let mut tab = create_new_tab_with_swap_layouts(
            Size {
                cols: 121,
                rows: 20,
            },
            ModeInfo::default(),
            (vec![], vec![]),
            None,
            true,
            true,
        );
        tab.tiled_panes.drain();
        tab.is_pending = true;
        tab.swap_layouts = crate::tab::swap_layouts::SwapLayouts::new(
            (
                layout.swap_tiled_layouts.clone(),
                layout.swap_floating_layouts.clone(),
            ),
            tab.display_area.clone(),
        );
        let swap_layout_before = tab.swap_layouts.tiled_layout_info();
        let mut pane = tab
            .build_pane(pane_id, Some("travelling terminal".into()), None, None)
            .unwrap();
        pane.set_borderless(borderless);
        tab.add_tiled_pane(pane, pane_id, false, NewPaneFocus::Client(client_id))
            .unwrap();

        let pane = tab.get_pane_with_id(pane_id).unwrap();
        assert_eq!(pane.current_title(), "travelling terminal");
        assert_eq!(pane.borderless(), borderless);
        assert_eq!(tab.swap_layouts.tiled_layout_info(), swap_layout_before);
        assert!(tab.is_pending());

        let (mut base_layout, floating_layout) = layout.template.clone().unwrap();
        base_layout.ignore_run_instruction(None);
        let plugin_ids = ["yinz:tab-bar", "yinz:status-bar"]
            .into_iter()
            .enumerate()
            .map(|(index, url)| {
                let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                    url, &None, None, None,
                )
                .unwrap();
                (run, vec![crate::PluginId::new(index as u32 + 1)])
            })
            .collect();
        tab.apply_layout(
            base_layout,
            floating_layout,
            vec![],
            vec![],
            plugin_ids,
            client_id,
            None,
        )
        .unwrap();

        let pane = tab.get_pane_with_id(pane_id).unwrap();
        assert_eq!(pane.current_title(), "travelling terminal");
        assert_eq!(pane.borderless(), borderless);
        assert_eq!(
            tab.swap_layouts.tiled_layout_info(),
            (Some("BASE".into()), false)
        );
        assert!(!tab.is_pending());
    }
}

#[test]
fn pending_tab_retains_two_arrivals_and_replays_their_output() {
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"
        layout {
            pane
            pane
            swap_tiled_layout name="two panes" {
                tab { pane; pane; }
            }
        }
        "#,
        None,
        None,
        None,
    )
    .unwrap();
    let client_id = ClientId::new(1);
    for apply_layout in [true, false] {
        let mut tab = create_new_tab_with_swap_layouts(
            Size {
                cols: 121,
                rows: 20,
            },
            ModeInfo::default(),
            (
                layout.swap_tiled_layouts.clone(),
                layout.swap_floating_layouts.clone(),
            ),
            None,
            true,
            true,
        );
        tab.tiled_panes.drain();
        tab.is_pending = true;
        let swap_state = format!("{:?}", tab.swap_layouts);
        for (id, title, borderless, focus) in [
            (2, "first arrival", false, Some(client_id)),
            (3, "second arrival", true, None),
        ] {
            let terminal_id = TerminalId::new(id);
            let pane_id = PaneId::Terminal(terminal_id);
            let mut pane = tab
                .build_pane(pane_id, Some(title.into()), None, None)
                .unwrap();
            pane.set_borderless(borderless);
            tab.add_tiled_pane(pane, pane_id, false, focus.into())
                .unwrap();
            tab.handle_pty_bytes(terminal_id, title.as_bytes().to_vec())
                .unwrap();
            let pane = tab.get_pane_with_id(pane_id).unwrap();
            assert!(pane.cols() > 0 && pane.rows() > 0);
            assert_eq!(pane.current_title(), title);
            assert_eq!(pane.borderless(), borderless);
            assert!(!pane.dump_screen(false, None).contains(title));
            assert_eq!(format!("{:?}", tab.swap_layouts), swap_state);
        }
        assert!(tab.is_pending());
        assert_eq!(tab.tiled_panes.get_panes().count(), 2);
        assert!(tab.suppressed_panes.is_empty());
        assert_eq!(
            tab.get_active_pane_id(client_id),
            Some(PaneId::Terminal(TerminalId::new(2)))
        );

        if apply_layout {
            let (mut base_layout, floating_layout) = layout.template.clone().unwrap();
            base_layout.ignore_run_instruction(None);
            base_layout.ignore_run_instruction(None);
            tab.apply_layout(
                base_layout,
                floating_layout,
                vec![],
                vec![],
                HashMap::new(),
                client_id,
                None,
            )
            .unwrap();
            let mut bounds: Vec<_> = tab
                .get_tiled_panes()
                .map(|(_, pane)| {
                    let g = pane.position_and_size();
                    (g.x, g.y, g.cols.as_usize(), g.rows.as_usize())
                })
                .collect();
            bounds.sort_unstable();
            assert_eq!(bounds, [(0, 0, 121, 10), (0, 10, 121, 10)]);
        } else {
            tab.finish_pending_layout();
            assert_eq!(format!("{:?}", tab.swap_layouts), swap_state);
        }

        assert!(!tab.is_pending());
        assert!(tab.pending_instructions.is_empty());
        assert_eq!(tab.tiled_panes.get_panes().count(), 2);
        for (id, title, borderless) in [(2, "first arrival", false), (3, "second arrival", true)] {
            let pane = tab
                .get_pane_with_id(PaneId::Terminal(TerminalId::new(id)))
                .unwrap();
            assert_eq!(pane.current_title(), title);
            assert_eq!(pane.borderless(), borderless);
            assert!(pane.dump_screen(false, None).contains(title));
        }
        tab.assert_invariants();
    }
}

#[test]
fn pending_tab_parks_arrivals_when_no_tiled_room_remains() {
    let mut tab = create_new_tab_with_swap_layouts(
        Size { cols: 5, rows: 5 },
        ModeInfo::default(),
        (vec![], vec![]),
        None,
        true,
        true,
    );
    tab.tiled_panes.drain();
    tab.is_pending = true;
    let swap_state = format!("{:?}", tab.swap_layouts);
    let client_id = ClientId::new(1);
    for id in [2, 3] {
        let pane_id = PaneId::Terminal(TerminalId::new(id));
        let pane = tab.build_pane(pane_id, None, None, None).unwrap();
        tab.add_tiled_pane(pane, pane_id, false, NewPaneFocus::Client(client_id))
            .unwrap();
    }

    let first = PaneId::Terminal(TerminalId::new(2));
    let second = PaneId::Terminal(TerminalId::new(3));
    assert_eq!(tab.tiled_panes.get_panes().count(), 1);
    assert_eq!(tab.get_active_pane_id(client_id), Some(first));
    assert!(tab.get_pane_with_id(second).is_some());
    assert!(tab.suppressed_panes.contains_key(&second));
    assert_eq!(format!("{:?}", tab.swap_layouts), swap_state);
    assert!(tab.is_pending());

    tab.finish_pending_layout();
    assert!(!tab.is_pending());
    assert_eq!(tab.get_all_pane_ids().len(), 2);
    assert!(tab.suppressed_panes.contains_key(&second));
    tab.assert_invariants();
}

const SWAP_SIZE: Size = Size {
    cols: 121,
    rows: 20,
};
const BARS: &[(u32, &str, &str)] = &[
    (1, "yinz:tab-bar", "I am a tab bar"),
    (2, "yinz:status-bar", "I am a\n\rstatus bar"),
];

fn command_panes(hold_on_close: bool) -> [Option<RunCommand>; 3] {
    let command = |name: &str| {
        Some(RunCommand {
            command: PathBuf::from(name),
            hold_on_close,
            ..Default::default()
        })
    };
    [command("command1"), None, command("command2")]
}

fn swapped_tab(
    base: &str,
    swap: &str,
    commands: [Option<RunCommand>; 3],
    bars: &[(u32, &str, &str)],
) -> Tab {
    let parse = |kdl| {
        yinz_config::kdl::layout::from_kdl(kdl, Some("file_name.kdl".into()), None, None).unwrap()
    };
    let (tiled, floating) = parse(base).template.unwrap();
    let layouts = parse(swap);
    let terminals = (1..)
        .zip(commands)
        .map(|(id, command)| (TerminalId::new(id), command))
        .collect();
    let (tiled_ids, floating_ids) = if floating.is_empty() {
        (terminals, vec![])
    } else {
        // Floating fixtures still need a tiled terminal beneath them.
        (vec![(TerminalId::new(4), None)], terminals)
    };
    let mut plugin_ids = HashMap::new();
    for &(id, url, _) in bars {
        let plugin =
            yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None)
                .unwrap();
        plugin_ids.insert(plugin, vec![crate::PluginId::new(id)]);
    }
    let mut tab = create_new_tab_with_swap_layouts(
        SWAP_SIZE,
        ModeInfo::default(),
        (layouts.swap_tiled_layouts, layouts.swap_floating_layouts),
        Some((tiled, floating, tiled_ids, floating_ids, plugin_ids)),
        true,
        true,
    );
    for &(id, _, text) in bars {
        tab.handle_plugin_bytes(
            crate::PluginId::new(id),
            TEST_TAB_CLIENT,
            text.as_bytes().to_vec(),
        )
        .unwrap();
    }
    tab.next_swap_layout().unwrap();
    tab
}

fn render_swapped_tab(tab: &mut Tab) -> String {
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    take_snapshot(
        output.serialize().unwrap().get(&TEST_TAB_CLIENT).unwrap(),
        SWAP_SIZE.rows,
        SWAP_SIZE.cols,
        Palette::default(),
    )
}

const TILED_BASE: &str = r#"
    layout {
        pane size=1 borderless=true {
            plugin location="yinz:tab-bar"
        }
        pane split_direction="vertical" {
            pane command="command1"
            pane
            pane command="command2"
        }
        pane size=2 borderless=true {
            plugin location="yinz:status-bar"
        }
    }
"#;

const TILED_SWAP: &str = r#"
    layout {
        swap_tiled_layout {
            tab {
                pane size=2 borderless=true {
                    plugin location="yinz:status-bar"
                }
                pane command="command2"
                pane command="command1"
                pane
                pane size=1 borderless=true {
                    plugin location="yinz:tab-bar"
                }
            }
        }
    }
"#;

const TILED_BASE_WITHOUT_COMMANDS: &str = r#"
    layout {
        pane size=1 borderless=true {
            plugin location="yinz:tab-bar"
        }
        pane split_direction="vertical" {
            pane
            pane
            pane
        }
        pane size=2 borderless=true {
            plugin location="yinz:status-bar"
        }
    }
"#;

const TILED_SWAP_WITHOUT_COMMANDS: &str = r#"
    layout {
        swap_tiled_layout {
            tab {
                pane size=2 borderless=true {
                    plugin location="yinz:status-bar"
                }
                pane
                pane
                pane
                pane size=1 borderless=true {
                    plugin location="yinz:tab-bar"
                }
            }
        }
    }
"#;

#[test]
fn layout_with_plugins_and_commands_swaped_properly() {
    let mut tab = swapped_tab(TILED_BASE, TILED_SWAP, command_panes(true), BARS);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn base_layout_is_included_in_swap_layouts() {
    let mut tab = swapped_tab(TILED_BASE, TILED_SWAP, command_panes(false), BARS);
    tab.previous_swap_layout().unwrap();
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_layouts_including_command_panes_absent_from_existing_layout() {
    let mut tab = swapped_tab(
        TILED_BASE_WITHOUT_COMMANDS,
        TILED_SWAP,
        [None, None, None],
        BARS,
    );
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_layouts_not_including_command_panes_present_in_existing_layout() {
    let mut tab = swapped_tab(
        TILED_BASE,
        TILED_SWAP_WITHOUT_COMMANDS,
        command_panes(false),
        BARS,
    );
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_layouts_including_plugin_panes_absent_from_existing_layout() {
    let base = r#"
        layout {
            pane size=2 borderless=true
            pane split_direction="vertical" {
                pane
                pane
                pane
            }
            pane size=1 borderless=true
        }
    "#;
    let mut tab = swapped_tab(base, TILED_SWAP_WITHOUT_COMMANDS, [None, None, None], &[]);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_layouts_not_including_plugin_panes_present_in_existing_layout() {
    let swap = r#"
        layout {
            swap_tiled_layout {
                tab {
                    pane size=2 borderless=true
                    pane
                    pane
                    pane
                    pane size=1 borderless=true
                }
            }
        }
    "#;
    let mut tab = swapped_tab(TILED_BASE_WITHOUT_COMMANDS, swap, [None, None, None], BARS);
    // The swap has no plugin slots. Both bars and all three terminals must survive,
    // including the borderless pane that has no visible text.
    let ids: HashSet<_> = tab.tiled_panes.get_panes().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        HashSet::from([
            PaneId::Plugin(crate::PluginId::new(1)),
            PaneId::Plugin(crate::PluginId::new(2)),
            PaneId::Terminal(TerminalId::new(1)),
            PaneId::Terminal(TerminalId::new(2)),
            PaneId::Terminal(TerminalId::new(3)),
        ])
    );
    let snapshot = render_swapped_tab(&mut tab);
    assert!(snapshot.contains("I am a tab bar"), "{snapshot}");
    assert!(snapshot.contains("status bar"), "{snapshot}");
}

#[test]
fn new_pane_in_auto_layout() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout
    "#;
    let swap_layouts = r#"
        layout {
            swap_tiled_layout {
                tab max_panes=5 {
                    pane split_direction="vertical" {
                        pane
                        pane { children; }
                    }
                }
                tab max_panes=8 {
                    pane split_direction="vertical" {
                        pane { children; }
                        pane { pane; pane; pane; pane; }
                    }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );

    let mut expected_cursor_coordinates = vec![
        (62, 1),
        (62, 11),
        (62, 15),
        (62, 16),
        (62, 16),
        (62, 16),
        (62, 16),
    ];
    for i in 0..7 {
        let new_pane_id = i + 2;
        tab.new_pane(
            PaneId::Terminal(crate::TerminalId::new(new_pane_id)),
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(client_id),
            None,
        )
        .unwrap();
        tab.render(&mut output, None).unwrap();

        let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
            output.serialize().unwrap().get(&client_id).unwrap(),
            size.rows,
            size.cols,
            Palette::default(),
        );
        let (expected_x, expected_y) = expected_cursor_coordinates.remove(0);
        assert_eq!(
            cursor_coordinates,
            Some((expected_x, expected_y)),
            "cursor coordinates moved to the new pane",
        );
        assert_snapshot!(snapshot);
    }
}

#[test]
fn new_pane_in_stacked_resizes() {
    let size = Size {
        cols: 200,
        rows: 40,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_tiled_layouts = vec![];
    let swap_floating_layouts = vec![];
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );

    let mut expected_cursor_coordinates = vec![(101, 1), (101, 21), (151, 21), (151, 22)];
    for i in 0..4 {
        let new_pane_id = i + 2;
        tab.new_pane(
            PaneId::Terminal(crate::TerminalId::new(new_pane_id)),
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(client_id),
            None,
        )
        .unwrap();
        tab.render(&mut output, None).unwrap();

        let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
            output.serialize().unwrap().get(&client_id).unwrap(),
            size.rows,
            size.cols,
            Palette::default(),
        );
        let (expected_x, expected_y) = expected_cursor_coordinates.remove(0);
        assert_eq!(
            cursor_coordinates,
            Some((expected_x, expected_y)),
            "cursor coordinates moved to the new pane",
        );
        assert_snapshot!(snapshot);
    }
}

#[test]
fn when_swapping_tiled_layouts_in_a_damaged_state_layout_and_pane_focus_are_unchanged() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            pane
            pane
            pane
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_tiled_layout {
                tab {
                    pane split_direction="vertical" {
                        pane
                        pane
                        pane
                    }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let _ = tab.move_focus_down(client_id);
    tab.resize(
        client_id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Down)),
    )
    .unwrap();
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((1, 8)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_swapping_tiled_layouts_in_an_undamaged_state_pane_focuses_on_focused_node() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            pane
            pane
            pane
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_tiled_layout {
                tab {
                    pane split_direction="vertical" {
                        pane focus=true
                        pane
                        pane
                    }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let _ = tab.move_focus_down(client_id);
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((1, 1)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_swapping_tiled_layouts_in_an_undamaged_state_with_no_focus_node_pane_focuses_on_deepest_node(
) {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            pane
            pane
            pane
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_tiled_layout {
                tab {
                    pane split_direction="vertical" {
                        pane
                        pane
                        pane
                    }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let _ = tab.move_focus_down(client_id);
    let _ = tab.move_focus_down(client_id);
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((82, 1)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_closing_a_pane_in_auto_layout_the_focus_goes_to_last_focused_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            pane
            pane
            pane
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_tiled_layout {
                tab {
                    pane split_direction="vertical" {
                        pane
                        pane
                        pane
                    }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let _ = tab.move_focus_down(client_id);
    let _ = tab.move_focus_down(client_id);
    tab.close_pane(PaneId::Terminal(crate::TerminalId::new(3)), false, None);
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((62, 1)),
        "cursor coordinates moved to the new pane",
    );
    assert_snapshot!(snapshot);
}

const FLOATING_BASE: &str = r#"
    layout {
        floating_panes {
            pane x=0 y=0 {
                plugin location="yinz:tab-bar"
            }
            pane x=0 y=10 command="command1"
            pane
            pane x=50 y=10 command="command2"
            pane x=50 y=0 {
                plugin location="yinz:status-bar"
            }
        }
    }
"#;

const FLOATING_SWAP: &str = r#"
    layout {
        swap_floating_layout {
            floating_panes {
                pane x=0 y=0 {
                    plugin location="yinz:status-bar"
                }
                pane x=0 y=10 command="command2"
                pane
                pane x=50 y=10 command="command1"
                pane x=50 y=0 {
                    plugin location="yinz:tab-bar"
                }
            }
        }
    }
"#;

#[test]
fn floating_layout_with_plugins_and_commands_swaped_properly() {
    let mut tab = swapped_tab(FLOATING_BASE, FLOATING_SWAP, command_panes(false), BARS);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn base_floating_layout_is_included_in_swap_layouts() {
    let mut tab = swapped_tab(FLOATING_BASE, FLOATING_SWAP, command_panes(false), BARS);
    tab.previous_swap_layout().unwrap();
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_floating_layouts_including_command_panes_absent_from_existing_layout() {
    let base = r#"
        layout {
            floating_panes {
                pane {
                    plugin location="yinz:tab-bar"
                }
                pane
                pane
                pane
                pane {
                    plugin location="yinz:status-bar"
                }
            }
        }
    "#;
    let swap = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane {
                        plugin location="yinz:status-bar"
                    }
                    pane x=0 y=0 command="command1"
                    pane x=10 y=10 command="command2"
                    pane
                    pane {
                        plugin location="yinz:tab-bar"
                    }
                }
            }
        }
    "#;
    let mut tab = swapped_tab(base, swap, [None, None, None], BARS);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_floating_layouts_not_including_command_panes_present_in_existing_layout() {
    let base = r#"
        layout {
            floating_panes {
                pane {
                    plugin location="yinz:tab-bar"
                }
                pane command="command1"
                pane
                pane command="command2"
                pane {
                    plugin location="yinz:status-bar"
                }
            }
        }
    "#;
    let swap = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane {
                        plugin location="yinz:status-bar"
                    }
                    pane
                    pane
                    pane
                    pane {
                        plugin location="yinz:tab-bar"
                    }
                }
            }
        }
    "#;
    let mut tab = swapped_tab(base, swap, command_panes(false), BARS);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_floating_layouts_including_plugin_panes_absent_from_existing_layout() {
    let base = r#"
        layout {
            floating_panes {
                pane
                pane
                pane
            }
        }
    "#;
    let swap = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane {
                        plugin location="yinz:status-bar"
                    }
                    pane
                    pane {
                        plugin location="yinz:tab-bar"
                    }
                }
            }
        }
    "#;
    let mut tab = swapped_tab(base, swap, [None, None, None], &[]);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn swap_floating_layouts_not_including_plugin_panes_present_in_existing_layout() {
    let base = r#"
        layout {
            floating_panes {
                pane {
                    plugin location="yinz:tab-bar"
                }
                pane
                pane {
                    plugin location="yinz:status-bar"
                }
            }
        }
    "#;
    let swap = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane
                    pane
                    pane
                }
            }
        }
    "#;
    let mut tab = swapped_tab(base, swap, command_panes(false), BARS);
    let snapshot = render_swapped_tab(&mut tab);
    assert_snapshot!(snapshot);
}

#[test]
fn new_floating_pane_in_auto_layout() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout
    "#;
    let swap_layouts = r#"
        layout {
            swap_floating_layout name="spread" {
                floating_panes max_panes=1 {
                    pane {y "50%"; x "50%"; }
                }
                floating_panes max_panes=2 {
                    pane { x "1%"; y "25%"; width "45%"; }
                    pane { x "50%"; y "25%"; width "45%"; }
                }
                floating_panes max_panes=3 {
                    pane { x "1%"; y "1%"; width "45%"; }
                    pane { x "50%"; y "1%"; width "45%"; }
                    pane { y "55%"; width "45%"; height "45%"; }
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_terminal_ids = vec![(TerminalId::new(1), None)];
    let new_floating_terminal_ids = vec![];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );

    let mut expected_cursor_coordinates = vec![(61, 11), (61, 6), (34, 12)];
    for i in 0..3 {
        let new_pane_id = i + 2;
        tab.new_pane(
            PaneId::Terminal(crate::TerminalId::new(new_pane_id)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(None),
            Some(client_id),
            None,
        )
        .unwrap();
        tab.render(&mut output, None).unwrap();

        let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
            output.serialize().unwrap().get(&client_id).unwrap(),
            size.rows,
            size.cols,
            Palette::default(),
        );
        let (expected_x, expected_y) = expected_cursor_coordinates.remove(0);
        assert_eq!(
            cursor_coordinates,
            Some((expected_x, expected_y)),
            "cursor coordinates moved to the new pane",
        );
        assert_snapshot!(snapshot);
    }
}

#[test]
fn when_swapping_floating_layouts_in_a_damaged_state_layout_and_pane_focus_are_unchanged() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            floating_panes {
                pane x=0 y=0
                pane
                pane
            }
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane
                    pane
                    pane
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_floating_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_terminal_ids = vec![(TerminalId::new(4), None)];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    tab.resize(
        client_id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Down)),
    )
    .unwrap();
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((33, 8)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_swapping_floating_layouts_in_an_undamaged_state_pane_focuses_on_focused_node() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            floating_panes {
                pane x=0 y=0
                pane
                pane
            }
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane
                    pane
                    pane
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_floating_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_terminal_ids = vec![(TerminalId::new(4), None)];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((35, 10)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_swapping_floating_layouts_in_an_undamaged_state_with_no_focus_node_pane_focuses_on_deepest_node(
) {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            floating_panes {
                pane
                pane
                pane
            }
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane
                    pane
                    pane
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_floating_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_terminal_ids = vec![(TerminalId::new(4), None)];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    tab.next_swap_layout().unwrap();
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((35, 10)),
        "cursor coordinates moved to the new pane",
    );

    assert_snapshot!(snapshot);
}

#[test]
fn when_closing_a_floating_pane_in_auto_layout_the_focus_goes_to_last_focused_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            floating_panes {
                pane
                pane
                pane
            }
        }
    "#;
    let swap_layouts = r#"
        layout {
            swap_floating_layout {
                floating_panes {
                    pane
                    pane
                    pane
                }
            }
        }
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_floating_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_terminal_ids = vec![(TerminalId::new(4), None)];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let _ = tab.move_focus_up(client_id);
    let _ = tab.move_focus_up(client_id);
    tab.close_pane(PaneId::Terminal(crate::TerminalId::new(1)), false, None);
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((31, 6)),
        "cursor coordinates moved to the new pane",
    );
    assert_snapshot!(snapshot);
}

#[test]
fn when_resizing_whole_tab_with_auto_layout_and_floating_panes_the_layout_is_maintained() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut output = Output::default();
    let base_layout = r#"
        layout {
            floating_panes {
                pane
                pane
                pane
            }
        }
    "#;
    let swap_layouts = r#"
        layout
    "#;
    let (base_layout, base_floating_layout) =
        yinz_config::kdl::layout::from_kdl(base_layout, Some("file_name.kdl".into()), None, None)
            .unwrap()
            .template
            .unwrap();

    let new_floating_terminal_ids = vec![
        (TerminalId::new(1), None),
        (TerminalId::new(2), None),
        (TerminalId::new(3), None),
    ];
    let new_terminal_ids = vec![(TerminalId::new(4), None)];
    let new_plugin_ids = HashMap::new();

    let swap_layout =
        yinz_config::kdl::layout::from_kdl(swap_layouts, Some("file_name.kdl".into()), None, None)
            .unwrap();
    let swap_tiled_layouts = swap_layout.swap_tiled_layouts.clone();
    let swap_floating_layouts = swap_layout.swap_floating_layouts.clone();
    let stacked_resize = true;
    let mut tab = create_new_tab_with_swap_layouts(
        size,
        ModeInfo::default(),
        (swap_tiled_layouts, swap_floating_layouts),
        Some((
            base_layout,
            base_floating_layout,
            new_terminal_ids,
            new_floating_terminal_ids,
            new_plugin_ids,
        )),
        true,
        stacked_resize,
    );
    let new_size = Size {
        cols: 150,
        rows: 30,
    };
    let _ = tab.resize_whole_tab(new_size);
    tab.render(&mut output, None).unwrap();

    let (snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        new_size.rows,
        new_size.cols,
        Palette::default(),
    );
    assert_eq!(
        cursor_coordinates,
        Some((43, 13)),
        "cursor coordinates moved to the new pane",
    );
    assert_snapshot!(snapshot);
}

#[test]
fn when_applying_a_truncated_swap_layout_child_attributes_are_not_ignored() {
    // here we want to make sure that the nested borderless is preserved on resize (when the layout
    // is reapplied, and thus is truncated to just one pane rather than a logical container pane
    // and an actual pane as it is described here)
    let layout = r#"
        layout {
            pane {
                pane borderless=true
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    let new_size = Size {
        cols: 122,
        rows: 20,
    };
    let _ = tab.resize_whole_tab(new_size);
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        new_size.rows,
        new_size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn can_define_expanded_pane_in_stack() {
    let layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane
                pane stacked=true {
                    pane
                    pane expanded=true
                    pane
                    pane
                }
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}
