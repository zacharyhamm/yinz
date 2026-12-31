use super::*;
use yinz_types::keys::{BareKey, KeyWithModifier};

#[test]
fn targeted_extended_function_keys_follow_terminal_keyboard_mode() {
    let terminal = TerminalId::new(1);
    let pane = PaneId::Terminal(terminal);
    for kitty in [false, true] {
        let mut tab = create_new_tab(Size { cols: 80, rows: 20 }, true);
        if kitty {
            tab.handle_pty_bytes(terminal, b"\x1b[>1u".to_vec())
                .unwrap();
        }
        let writes = install_pty_writer_capture(&mut tab);
        for number in 25..=35 {
            for ctrl in [false, true] {
                let mut key = KeyWithModifier::new(BareKey::F(number));
                if ctrl {
                    key = key.with_ctrl_modifier();
                }
                tab.write_key_to_pane_id(pane, key, None).unwrap();
                let instructions = drain_pty_writer(&writes);
                if kitty {
                    let [PtyWriteInstruction::Write(bytes, id, _)] = instructions.as_slice() else {
                        panic!("expected one function-key write, got {instructions:?}");
                    };
                    assert_eq!(*id, terminal);
                    assert_eq!(
                        bytes,
                        format!(
                            "\x1b[{};{}u",
                            57363 + u32::from(number),
                            if ctrl { 5 } else { 1 }
                        )
                        .as_bytes()
                    );
                } else {
                    assert!(instructions.is_empty(), "F{number} has no legacy encoding");
                }
            }
        }
        tab.write_key_to_pane_id(pane, KeyWithModifier::new(BareKey::Char('x')), None)
            .unwrap();
        assert!(matches!(
            drain_pty_writer(&writes).as_slice(),
            [PtyWriteInstruction::Write(bytes, id, _)] if bytes == b"x" && *id == terminal
        ));
        assert!(tab
            .write_key_to_pane_id(pane, KeyWithModifier::new(BareKey::F(0)), None)
            .is_err());
    }
}

#[test]
fn targeted_extended_function_keys_reach_plugins() {
    use crate::plugins::PluginInstruction;
    use yinz_types::data::Event;

    let mut tab = create_new_tab(Size { cols: 80, rows: 20 }, true);
    let (tx, rx) = unbounded();
    tab.senders.replace_to_plugin(SenderWithContext::new(tx));
    let plugin = crate::PluginId::new(3);
    let pane = PaneId::Plugin(plugin);
    tab.new_pane(
        pane,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(ClientId::new(1)),
        None,
    )
    .unwrap();
    rx.try_iter().for_each(drop);
    let keys: Vec<_> = (13..=35)
        .map(|number| KeyWithModifier::new(BareKey::F(number)).with_ctrl_modifier())
        .collect();
    for key in &keys {
        tab.write_key_to_pane_id(pane, key.clone(), None).unwrap();
    }
    let received: Vec<_> = rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(events) => Some(events),
            _ => None,
        })
        .flatten()
        .filter_map(|(target, client, event)| match event {
            Event::Key(key) => {
                assert_eq!((target, client), (Some(plugin), None));
                Some(key)
            },
            _ => None,
        })
        .collect();
    assert_eq!(received, keys);
}

#[test]
fn undirected_resize_reports_fixed_blockers_only_when_no_direction_succeeds() {
    for can_grow_down in [false, true] {
        let top = TiledPaneLayout {
            children_split_direction: SplitDirection::Vertical,
            children: vec![
                TiledPaneLayout {
                    split_size: Some(SplitSize::Fixed(30)),
                    ..Default::default()
                },
                TiledPaneLayout::default(),
                TiledPaneLayout {
                    split_size: Some(SplitSize::Fixed(30)),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let layout = if can_grow_down {
            TiledPaneLayout {
                children: vec![top, TiledPaneLayout::default()],
                ..Default::default()
            }
        } else {
            top
        };
        let mut tab = create_new_tab_with_layout(
            Size {
                cols: 100,
                rows: if can_grow_down { 40 } else { 20 },
            },
            layout,
        );
        let active = PaneId::Terminal(TerminalId::new(1));
        let result = tab.tiled_panes.resize_pane_with_id(
            ResizeStrategy::new(Resize::Increase, None),
            active,
            None,
        );
        if can_grow_down {
            assert!(result.unwrap());
            assert!(
                tab.get_pane_with_id(active)
                    .unwrap()
                    .current_geom()
                    .rows
                    .as_usize()
                    > 20
            );
        } else {
            let error = result.unwrap_err();
            match error.downcast_ref::<YinzError>() {
                Some(YinzError::CantResizeFixedPanes { pane_ids }) => assert_eq!(
                    pane_ids,
                    &vec![
                        PaneId::Terminal(TerminalId::new(0)),
                        PaneId::Terminal(TerminalId::new(2)),
                    ]
                ),
                _ => panic!("unexpected resize error: {error:?}"),
            }
        }
    }
}

#[test]
fn extracting_a_suppressed_pane_discards_its_old_layout_position() {
    let client = ClientId::new(1);
    for id in [
        PaneId::Terminal(TerminalId::new(2)),
        PaneId::Plugin(crate::PluginId::new(2)),
    ] {
        let mut tab = create_new_tab(
            Size {
                cols: 121,
                rows: 20,
            },
            false,
        );
        let (sender, _receiver) = unbounded();
        tab.senders
            .replace_to_plugin(SenderWithContext::new(sender));
        tab.new_pane(
            id,
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(client),
            None,
        )
        .unwrap();
        let pane = tab.get_pane_with_id_mut(id).unwrap();
        let mut geom = pane.position_and_size();
        geom.logical_position = Some(7);
        pane.set_geom(geom);
        tab.suppress_pane(id, Some(client));

        let pane = tab.extract_pane(id, true).unwrap();
        assert_eq!(pane.pid(), id);
        assert_eq!(pane.position_and_size().logical_position, None);
        assert!(!tab.has_pane_with_pid(&id));
        assert!(tab.extract_pane(id, true).is_none());
    }
}

#[test]
fn first_client_focus_follows_visible_pane_positions() {
    let client = ClientId::new(1);
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    for (explicit_focus, unselectable, fullscreen, expected) in [
        (None, false, false, second),
        (Some(first), false, false, first),
        (None, true, false, first),
        (None, false, true, first),
    ] {
        let mut tab = create_new_tab(
            Size {
                cols: 121,
                rows: 20,
            },
            false,
        );
        tab.horizontal_split(second, None, None, client, None, None)
            .unwrap();
        for (id, y) in [(first, 10), (second, 0)] {
            let pane = tab.get_pane_with_id_mut(id).unwrap();
            let mut geom = pane.position_and_size();
            geom.y = y;
            pane.set_geom(geom);
        }
        if unselectable {
            tab.set_pane_selectable(second, false);
        }
        if fullscreen {
            tab.tiled_panes.toggle_pane_fullscreen(first);
        }
        tab.remove_client(client);
        tab.focus_pane_id = explicit_focus;
        let joining = ClientId::new(7);
        tab.add_client(joining, None).unwrap();
        assert_eq!(tab.get_active_pane_id(joining), Some(expected));
    }
}

#[test]
fn revealing_a_suppressed_pane_in_place_replaces_the_focused_overlay() {
    let client = ClientId::new(1);
    let tiled = PaneId::Terminal(TerminalId::new(1));
    let floating = PaneId::Terminal(TerminalId::new(2));
    let replacement = PaneId::Terminal(TerminalId::new(3));
    let overlay = PaneId::Terminal(TerminalId::new(4));
    for show_floating in [false, true] {
        for placement in [
            OverlayPlacement::dismissible(None),
            OverlayPlacement::modal(None),
        ] {
            let mut tab = create_new_tab(
                Size {
                    cols: 121,
                    rows: 20,
                },
                false,
            );
            tab.new_pane(
                replacement,
                None,
                None,
                false,
                true,
                NewPanePlacement::Tiled {
                    direction: None,
                    borderless: None,
                },
                Some(client),
                None,
            )
            .unwrap();
            tab.suppress_pane(replacement, Some(client));
            if show_floating {
                tab.new_floating_pane(floating, None, None, false, true, None, None)
                    .unwrap();
            }
            tab.new_pane(
                overlay,
                None,
                None,
                false,
                true,
                NewPanePlacement::Overlay(placement),
                Some(client),
                None,
            )
            .unwrap();
            let original_geom = tab.get_pane_with_id(overlay).unwrap().current_geom();
            let underlying: Vec<_> = [tiled, floating]
                .into_iter()
                .filter_map(|id| {
                    tab.get_pane_with_id(id)
                        .map(|pane| (id, pane.current_geom()))
                })
                .collect();
            assert!(tab.can_replace_active_pane(client));
            tab.focus_pane_with_id(replacement, false, true, client)
                .unwrap();
            assert_eq!(tab.get_active_pane_id(client), Some(replacement));
            assert!(tab.pane_is_overlay(replacement));
            assert_eq!(
                tab.get_pane_with_id(replacement).unwrap().current_geom(),
                original_geom
            );
            assert!(tab.has_pane_with_pid(&overlay));
            assert!(!tab.has_non_suppressed_pane_with_pid(&overlay));
            assert_eq!(tab.are_floating_panes_visible(), show_floating);
            for (id, geom) in underlying {
                assert!(tab.has_non_suppressed_pane_with_pid(&id));
                assert_eq!(tab.get_pane_with_id(id).unwrap().current_geom(), geom);
            }
            tab.close_pane(replacement, false, None);
            assert_eq!(tab.get_active_pane_id(client), Some(overlay));
            assert!(tab.pane_is_overlay(overlay));
            assert_eq!(
                tab.get_pane_with_id(overlay).unwrap().current_geom(),
                original_geom
            );
            assert!(!tab.has_pane_with_pid(&replacement));
        }
    }
}

#[test]
fn showing_the_floating_layer_gives_every_client_a_selectable_pane() {
    let mut tab = create_tab_with_two_floating_panes();
    let [first, second] = [1, 2].map(ClientId::new);
    tab.add_client(second, None).unwrap();
    let [selectable, blocked] = [2, 3].map(|id| PaneId::Terminal(TerminalId::new(id)));
    tab.hide_floating_panes();
    tab.get_pane_with_id_mut(blocked)
        .unwrap()
        .set_selectable(false);
    for client in [first, second] {
        tab.floating_panes.defocus_pane(client);
    }

    tab.show_floating_panes_atomic(None);
    assert!(tab.are_floating_panes_visible());
    for client in [first, second] {
        assert_eq!(tab.get_active_pane_id(client), Some(selectable));
    }

    tab.hide_floating_panes();
    tab.get_pane_with_id_mut(selectable)
        .unwrap()
        .set_selectable(false);
    tab.show_floating_panes_atomic(None);
    assert!(!tab.are_floating_panes_visible());
}

#[test]
fn pane_managers_reject_direct_focus_on_unselectable_panes() {
    let mut tab = create_tab_with_two_floating_panes();
    let client = ClientId::new(1);
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    tab.hide_floating_panes();
    tab.vertical_split(terminal(4), None, None, client, None, None)
        .unwrap();
    tab.show_floating_panes();
    tab.tiled_panes.focus_pane(terminal(1), client);
    tab.floating_panes.focus_pane(terminal(2), client);
    for id in [terminal(3), terminal(4)] {
        tab.get_pane_with_id_mut(id).unwrap().set_selectable(false);
    }

    tab.tiled_panes.focus_pane(terminal(4), client);
    tab.floating_panes.focus_pane(terminal(3), client);
    assert_eq!(
        tab.tiled_panes.get_active_pane_id(client),
        Some(terminal(1))
    );
    assert_eq!(tab.floating_panes.active_pane_id(client), Some(terminal(2)));
}

#[test]
fn focusing_an_unselectable_pane_preserves_focus_and_layer_visibility() {
    let client = ClientId::new(1);
    let tiled = PaneId::Terminal(TerminalId::new(1));
    let floating = PaneId::Terminal(TerminalId::new(2));
    let overlay = PaneId::Terminal(TerminalId::new(3));
    for target in [tiled, floating, overlay] {
        let mut tab = create_new_tab(
            Size {
                cols: 121,
                rows: 20,
            },
            false,
        );
        tab.new_floating_pane(floating, None, None, false, true, None, None)
            .unwrap();
        tab.new_pane(
            overlay,
            None,
            None,
            false,
            true,
            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
            Some(client),
            None,
        )
        .unwrap();
        tab.get_pane_with_id_mut(target)
            .unwrap()
            .set_selectable(false);
        if target == overlay {
            tab.overlay_panes.defocus_pane(client);
            tab.hide_overlay_pane(overlay);
        }
        let focus_before = tab.get_active_pane_id(client);
        let overlay_before = tab.overlay_panes.rendered_pane_ids();
        assert!(tab
            .focus_pane_with_id(target, false, false, client)
            .is_err());
        assert_eq!(tab.get_active_pane_id(client), focus_before);
        assert!(tab.are_floating_panes_visible());
        assert_eq!(tab.overlay_panes.rendered_pane_ids(), overlay_before);
    }

    // Explicitly revealing a parked pane still makes it selectable.
    let mut tab = create_tab_with_two_floating_panes();
    tab.suppress_pane(floating, Some(client));
    tab.get_pane_with_id_mut(floating)
        .unwrap()
        .set_selectable(false);
    tab.focus_pane_with_id(floating, true, false, client)
        .unwrap();
    assert_eq!(tab.get_active_pane_id(client), Some(floating));
    assert!(tab.get_pane_with_id(floating).unwrap().selectable());
}

#[test]
fn toggling_a_background_pin_reorders_overlaps_without_changing_focus() {
    use yinz_types::geometry::FloatingPaneCoordinates;

    let mut tab = create_tab_with_two_floating_panes();
    let client = ClientId::new(1);
    let lower = PaneId::Terminal(TerminalId::new(2));
    let upper = PaneId::Terminal(TerminalId::new(3));
    tab.floating_panes.toggle_show_panes(true);
    tab.floating_panes.focus_pane(upper, client);
    tab.toggle_pane_pinned_by_pane_id(lower);
    assert_eq!(tab.floating_panes.rendered_pane_ids(), vec![upper, lower]);
    tab.toggle_pane_pinned(client);
    assert_eq!(tab.floating_panes.rendered_pane_ids(), vec![lower, upper]);
    tab.toggle_pane_pinned(client);
    assert_eq!(tab.floating_panes.rendered_pane_ids(), vec![upper, lower]);
    tab.toggle_pane_pinned_by_pane_id(lower);
    tab.floating_panes.focus_pane(upper, client);
    tab.change_floating_pane_coordinates(
        &lower,
        FloatingPaneCoordinates {
            pinned: Some(true),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(tab.floating_panes.rendered_pane_ids(), vec![upper, lower]);
    assert_eq!(tab.get_active_pane_id(client), Some(upper));
}

#[test]
fn floating_hit_testing_uses_topmost_matching_pane() {
    use yinz_types::position::Position;

    let mut tab = create_tab_with_two_floating_panes();
    let client = ClientId::new(1);
    let lower = PaneId::Terminal(TerminalId::new(2));
    let upper = PaneId::Terminal(TerminalId::new(3));
    let geom = floating_pane_geom(&tab, lower);
    tab.floating_panes
        .get_pane_mut(upper)
        .unwrap()
        .set_geom(geom);
    tab.floating_panes.focus_pane(upper, client);
    let point = Position::new((geom.y + 1) as i32, (geom.x + 1) as u16);
    assert_eq!(
        tab.floating_panes.get_pane_id_at(&point, true).unwrap(),
        Some(upper)
    );
    tab.floating_panes
        .get_pane_mut(upper)
        .unwrap()
        .set_selectable(false);
    assert_eq!(
        tab.floating_panes.get_pane_id_at(&point, true).unwrap(),
        Some(lower)
    );
    assert_eq!(
        tab.floating_panes.get_pane_id_at(&point, false).unwrap(),
        Some(upper)
    );

    tab.set_floating_pane_pinned(lower, true);
    assert_eq!(
        tab.floating_panes.get_pane_id_at(&point, false).unwrap(),
        Some(lower)
    );
    assert_eq!(tab.floating_panes.rendered_pane_ids(), vec![upper, lower]);
    assert_eq!(tab.floating_panes.active_pane_id(client), Some(upper));
    assert_eq!(
        tab.floating_panes
            .get_pinned_pane_id_at(&point, false)
            .unwrap(),
        Some(lower)
    );
    tab.set_floating_pane_pinned(upper, true);
    assert_eq!(
        tab.floating_panes
            .get_pinned_pane_id_at(&point, false)
            .unwrap(),
        Some(upper)
    );
    assert_eq!(
        tab.floating_panes
            .get_pinned_pane_id_at(&point, true)
            .unwrap(),
        Some(lower)
    );
    assert!(tab.floating_panes.has_pinned_pane_at(&point));
    let outside = Position::new(20, 121);
    assert_eq!(
        tab.floating_panes.get_pane_id_at(&outside, false).unwrap(),
        None
    );
    assert_eq!(
        tab.floating_panes
            .get_pinned_pane_id_at(&outside, false)
            .unwrap(),
        None
    );
    assert!(!tab.floating_panes.has_pinned_pane_at(&outside));
}

#[test]
fn moving_frameless_panes_keeps_the_separator_at_the_split() {
    let mut tab = create_new_tab(Size { cols: 80, rows: 20 }, false);
    tab.update_auto_layout(false);
    tab.set_pane_frames(PaneFrameStyle::None);
    let [first, second] = [1, 2].map(|id| PaneId::Terminal(TerminalId::new(id)));
    tab.vertical_split(second, None, None, ClientId::new(1), None, None)
        .unwrap();
    let check = |tab: &Tab, left, right| {
        let left = tab.tiled_panes.get_pane(left).unwrap();
        let right = tab.tiled_panes.get_pane(right).unwrap();
        assert_eq!(left.x(), 0);
        assert_eq!(left.get_content_columns() + 1, right.x());
        assert_eq!(right.x() + right.get_content_columns(), 80);
    };
    check(&tab, first, second);
    tab.move_pane_right(first);
    check(&tab, second, first);
    tab.move_pane_left(first);
    check(&tab, first, second);
}

#[test]
fn correctly_resize_frameless_panes_on_pane_close() {
    let size = Size { cols: 60, rows: 20 };
    let client = ClientId::new(1);
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    let check_full_size = |tab: &Tab| {
        let pane = tab.tiled_panes.get_pane(first).unwrap();
        assert_eq!(
            (pane.get_content_columns(), pane.get_content_rows()),
            (size.cols, size.rows)
        );
    };
    for auto_layout in [false, true] {
        let mut tab = create_new_tab(size, true);
        tab.update_auto_layout(auto_layout);
        tab.set_pane_frames(PaneFrameStyle::None);
        check_full_size(&tab);
        tab.vertical_split(second, None, None, client, None, None)
            .unwrap();
        assert_eq!(
            tab.tiled_panes
                .get_pane(first)
                .unwrap()
                .get_content_offset()
                .right,
            1
        );
        tab.close_pane(second, true, None);
        check_full_size(&tab);
    }
}

#[test]
fn floating_pane_z_index_is_tracked() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    let _client_id = ClientId::new(1);

    // Create first floating pane (should_float = true means it will be a floating pane)
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Create second floating pane
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Verify z-indices exist and are different
    let z_index_pane2 = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(2)));
    let z_index_pane3 = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(3)));

    assert!(
        z_index_pane2.is_some(),
        "First floating pane should have a z-index"
    );
    assert!(
        z_index_pane3.is_some(),
        "Second floating pane should have a z-index"
    );
    assert_ne!(
        z_index_pane2, z_index_pane3,
        "Different panes should have different z-indices"
    );
}

#[test]
fn pinned_floating_pane_has_higher_z_index() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    let _client_id = ClientId::new(1);

    // Create first floating pane (will be unpinned)
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Create second floating pane and pin it
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    tab.set_floating_pane_pinned(PaneId::Terminal(crate::TerminalId::new(3)), true);

    // Get z-indices
    let z_index_unpinned = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(2)))
        .expect("Unpinned pane should have z-index");
    let z_index_pinned = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(3)))
        .expect("Pinned pane should have z-index");

    assert!(
        z_index_pinned > z_index_unpinned,
        "Pinned pane should have higher z-index than unpinned pane (pinned: {}, unpinned: {})",
        z_index_pinned,
        z_index_unpinned
    );
}

#[test]
fn pinned_pane_z_index_higher_than_regular_floating_panes() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    let _client_id = ClientId::new(1);

    // Create first floating pane
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Create second floating pane
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Pin the second pane so it's on top
    tab.set_floating_pane_pinned(PaneId::Terminal(crate::TerminalId::new(3)), true);

    // Verify that get_pane_z_index returns correct values for both panes
    let z_index_bottom = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(2)));
    let z_index_top = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(3)));

    assert!(
        z_index_bottom.is_some(),
        "Regular floating pane should have z-index"
    );
    assert!(
        z_index_top.is_some(),
        "Pinned floating pane should have z-index"
    );
    assert!(
        z_index_top.unwrap() > z_index_bottom.unwrap(),
        "Pinned pane should have higher z-index than regular floating pane (pinned: {}, regular: {})",
        z_index_top.unwrap(),
        z_index_bottom.unwrap()
    );
}

#[test]
fn active_pane_z_index_retrieved_for_cursor_visibility() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    let client_id = ClientId::new(1);

    // Start with tiled panes - active pane should not have z-index
    let active_pane_id_tiled = tab.get_active_pane_id(client_id).unwrap();
    let z_index_tiled = tab.floating_panes.get_pane_z_index(active_pane_id_tiled);
    assert!(
        z_index_tiled.is_none(),
        "Tiled pane should not have z-index in floating panes"
    );

    // Create a floating pane
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Active pane should now have a z-index
    let active_pane_id_floating = tab.get_active_pane_id(client_id).unwrap();
    let z_index_floating = tab.floating_panes.get_pane_z_index(active_pane_id_floating);
    assert!(
        z_index_floating.is_some(),
        "Active floating pane should have a z-index"
    );
}

#[test]
fn get_pane_z_index_returns_none_for_nonexistent_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    let _client_id = ClientId::new(1);

    // Create two floating panes
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();

    // Query for a pane that doesn't exist
    let z_index_nonexistent = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(999)));

    assert!(
        z_index_nonexistent.is_none(),
        "Non-existent pane should return None for z-index"
    );

    // Query for existing panes
    let z_index_2 = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(2)));
    let z_index_3 = tab
        .floating_panes
        .get_pane_z_index(PaneId::Terminal(crate::TerminalId::new(3)));

    assert!(
        z_index_2.is_some(),
        "Existing floating pane 2 should return Some for z-index"
    );
    assert!(
        z_index_3.is_some(),
        "Existing floating pane 3 should return Some for z-index"
    );
    assert_ne!(
        z_index_2, z_index_3,
        "Different floating panes should have different z-indices"
    );
}

#[test]
pub fn bell_in_unfocused_pane_sets_notification() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let client_id = ClientId::new(1);

    // Create a second pane; client is focused on pane 1 (PaneId::Terminal(TerminalId::new(1)))
    tab.horizontal_split(new_pane_id, None, None, client_id, None, None)
        .unwrap();
    // Move focus back to pane 1
    tab.move_focus_up(client_id).unwrap();

    // Simulate bell in pane 2 via pty bytes (\x07)
    tab.handle_pty_bytes(crate::TerminalId::new(2), vec![7u8])
        .unwrap();

    // Now call check_and_handle_bell_notifications as non-active tab
    let (new_panes, tab_newly_set) = tab.check_and_handle_bell_notifications(false);

    assert!(
        new_panes.contains(&new_pane_id),
        "Pane 2 should be in new_panes"
    );
    assert!(
        tab.panes_with_pending_bell.contains(&new_pane_id),
        "Pane 2 should be in panes_with_pending_bell"
    );
    assert!(
        tab.tab_has_pending_bell,
        "tab_has_pending_bell should be true"
    );
    assert!(tab_newly_set, "tab_bell_newly_set should be true");
    assert!(
        tab.get_pane_with_id(new_pane_id)
            .map(|p| p.terminal().unwrap().get_bell_notification())
            .unwrap_or(false),
        "Pane 2 should have bell notification"
    );
}

#[test]
pub fn clearing_last_pane_bell_clears_tab_bell() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let client_id = ClientId::new(1);

    tab.horizontal_split(new_pane_id, None, None, client_id, None, None)
        .unwrap();
    tab.move_focus_up(client_id).unwrap();

    // Set bell on unfocused pane 2 via check_and_handle_bell_notifications
    tab.handle_pty_bytes(crate::TerminalId::new(2), vec![7u8])
        .unwrap();
    tab.check_and_handle_bell_notifications(false);

    assert!(
        tab.tab_has_pending_bell,
        "tab_has_pending_bell should be set before clearing"
    );

    // Clear bell for pane 2
    tab.clear_bell_notification_for_pane(new_pane_id);

    assert!(
        tab.panes_with_pending_bell.is_empty(),
        "panes_with_pending_bell should be empty after clearing"
    );
    assert!(
        !tab.tab_has_pending_bell,
        "tab_has_pending_bell should be false after last pane bell cleared"
    );
}

// Category 5: pane-id-based operations

#[test]
pub fn scroll_up_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    tab.scroll_up_by_pane_id(pane_id).unwrap();
}

#[test]
pub fn scroll_down_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.scroll_down_by_pane_id(pane_id);
}

#[test]
pub fn scroll_to_top_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.scroll_to_top_by_pane_id(pane_id);
}

#[test]
pub fn scroll_to_bottom_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.scroll_to_bottom_by_pane_id(pane_id);
}

#[test]
pub fn page_scroll_up_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    tab.page_scroll_up_by_pane_id(pane_id).unwrap();
}

#[test]
pub fn page_scroll_down_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.page_scroll_down_by_pane_id(pane_id);
}

#[test]
pub fn half_page_scroll_up_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    tab.half_page_scroll_up_by_pane_id(pane_id).unwrap();
}

#[test]
pub fn half_page_scroll_down_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.half_page_scroll_down_by_pane_id(pane_id);
}

#[test]
pub fn rename_pane_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.rename_pane_by_pane_id(pane_id, "new-name".as_bytes().to_vec());
}

#[test]
pub fn undo_rename_pane_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.rename_pane_by_pane_id(pane_id, "new-name".as_bytes().to_vec());
    tab.undo_rename_pane_by_pane_id(pane_id);
}

#[test]
pub fn explicitly_close_pane_by_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = true;
    let mut tab = create_new_tab(size, stacked_resize);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, crate::ClientId::new(1), None, None)
        .unwrap();
    assert_eq!(tab.tiled_panes.get_panes().count(), 2);
    assert_eq!(
        tab.close_pane_explicitly(new_pane_id, None),
        vec![new_pane_id]
    );
    assert_eq!(tab.tiled_panes.get_panes().count(), 1);
    assert!(!tab.has_pane_with_pid(&new_pane_id));
}

#[test]
pub fn resize_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, crate::ClientId::new(1), None, None)
        .unwrap();
    assert_eq!(tab.tiled_panes.get_panes().count(), 2);
    tab.resize_by_pane_id(
        new_pane_id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Down)),
    );
}

#[test]
pub fn toggle_fullscreen_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, crate::ClientId::new(1), None, None)
        .unwrap();
    assert_eq!(tab.tiled_panes.get_panes().count(), 2);
    tab.toggle_pane_fullscreen(new_pane_id);
}

#[test]
pub fn move_pane_by_pane_id_down() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, crate::ClientId::new(1), None, None)
        .unwrap();
    assert_eq!(tab.tiled_panes.get_panes().count(), 2);
    tab.move_pane_by_pane_id(new_pane_id, Some(Direction::Down));
}

#[test]
pub fn move_pane_backwards_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.horizontal_split(new_pane_id, None, None, crate::ClientId::new(1), None, None)
        .unwrap();
    assert_eq!(tab.tiled_panes.get_panes().count(), 2);
    tab.move_pane_backwards_by_pane_id(new_pane_id);
}

#[test]
pub fn clear_screen_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.clear_screen_by_pane_id(pane_id);
}

#[test]
pub fn toggle_pane_embed_or_floating_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    let _ = tab.toggle_pane_embed_or_floating_for_pane_id(pane_id, None);
}

#[test]
pub fn toggle_pane_pinned_by_pane_id() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.has_pane_with_pid(&pane_id));
    tab.toggle_pane_pinned_by_pane_id(pane_id);
}

#[test]
pub fn scroll_up_nonexistent_pane_id_does_not_panic() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let pane_id = PaneId::Terminal(crate::TerminalId::new(999));
    assert!(!tab.has_pane_with_pid(&pane_id));
    tab.scroll_up_by_pane_id(pane_id).unwrap();
}

/// A pane named by id that is in neither layer - suppressed behind another pane, as `hide_self`
/// and the scrollback editor leave one - is left alone. The tiled grid used to be asked to move
/// it, and unwrapped the position it did not have among the selectable panes, taking the screen
/// thread down.
#[test]
pub fn moving_a_suppressed_pane_by_id_does_nothing() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = crate::ClientId::new(1);
    let suppressed_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let mut tab = create_new_tab(size, false);
    tab.horizontal_split(suppressed_pane_id, None, None, client_id, None, None)
        .unwrap();
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    assert!(tab.floating_panes.panes_are_visible());
    tab.suppress_pane(suppressed_pane_id, None);
    assert!(
        tab.has_pane_with_pid(&suppressed_pane_id),
        "the tab still holds the pane"
    );
    assert!(!tab.tiled_panes.panes_contain(&suppressed_pane_id));
    assert!(!tab.floating_panes.panes_contain(&suppressed_pane_id));
    let geoms_before = tiled_pane_geoms(&tab);

    for pane_id in [
        suppressed_pane_id,
        PaneId::Terminal(crate::TerminalId::new(999)),
    ] {
        tab.move_pane(pane_id);
        tab.move_pane_backwards_by_pane_id(pane_id);
        tab.move_pane_by_pane_id(pane_id, None);
        tab.move_pane_by_pane_id(pane_id, Some(Direction::Down));
    }

    assert_eq!(
        tiled_pane_geoms(&tab),
        geoms_before,
        "nothing in the grid moved"
    );
}

/// The tiled grid itself refuses to move a pane it does not hold, rather than unwrapping the
/// position it would have had among the selectable panes.
#[test]
pub fn moving_an_unknown_pane_in_the_tiled_grid_does_nothing() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, false);
    tab.horizontal_split(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        crate::ClientId::new(1),
        None,
        None,
    )
    .unwrap();
    let unknown_pane_id = PaneId::Terminal(crate::TerminalId::new(999));
    let geoms_before = tiled_pane_geoms(&tab);

    tab.tiled_panes.move_pane(false, unknown_pane_id);
    tab.tiled_panes.move_pane(true, unknown_pane_id);

    assert_eq!(tiled_pane_geoms(&tab), geoms_before);
}

/// A tiled pane moved by id moves in the grid, even while floating panes are shown. The by-id
/// entry points used to choose the layer by whether floating panes were visible rather than by
/// where the pane is, so the move went to the floating grid, which did not have the pane and
/// did nothing.
#[test]
pub fn moving_a_tiled_pane_by_id_while_floating_panes_are_shown_moves_it_in_the_grid() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = crate::ClientId::new(1);
    let tiled_pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    let mut tab = create_new_tab(size, false);
    tab.horizontal_split(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        client_id,
        None,
        None,
    )
    .unwrap();
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    assert!(tab.floating_panes.panes_are_visible());
    assert_eq!(
        tab.tiled_panes.get_pane(tiled_pane_id).unwrap().y(),
        0,
        "the first pane starts at the top"
    );

    tab.move_pane_down(tiled_pane_id);

    assert_eq!(
        tab.tiled_panes.get_pane(tiled_pane_id).unwrap().y(),
        10,
        "the first pane moved to the bottom"
    );
}

/// A tiled pane resized by id marks the tiled layout as changed, as a keyboard resize always
/// has. Without the mark the next swap-layout request discarded the layout the user had just
/// adjusted.
#[test]
pub fn resizing_a_tiled_pane_by_id_marks_the_tiled_layout_as_changed() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let initial_layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
        ..Default::default()
    };
    let mut tab = create_new_tab_with_layout(size, initial_layout);
    // the layout helper numbers its panes from zero
    let right_pane_id = PaneId::Terminal(crate::TerminalId::new(1));
    assert!(tab.tiled_panes.panes_contain(&right_pane_id));
    assert!(
        !tab.swap_layouts.is_tiled_damaged(),
        "a layout applied as given is not a change to it"
    );

    tab.resize_pane_with_id(
        ResizeStrategy::new(Resize::Increase, Some(Direction::Left)),
        right_pane_id,
    )
    .unwrap();

    assert!(tab.swap_layouts.is_tiled_damaged());
}

/// A floating pane resized by id marks only the floating layout as changed: the tiled grid was
/// not touched. It used to mark both.
#[test]
pub fn resizing_a_floating_pane_by_id_marks_only_the_floating_layout_as_changed() {
    let mut tab = create_tab_with_two_floating_panes();
    tab.swap_layouts.reset_floating_damage();
    assert!(!tab.swap_layouts.is_tiled_damaged());

    tab.resize_pane_with_id(
        ResizeStrategy::new(Resize::Increase, None),
        PaneId::Terminal(crate::TerminalId::new(3)),
    )
    .unwrap();

    assert!(tab.swap_layouts.is_floating_damaged());
    assert!(!tab.swap_layouts.is_tiled_damaged());
}

#[test]
fn request_pane_redraw_restores_content_size_and_pixels_without_changing_geometry() {
    for columns in [1, 80] {
        let mut tab = create_new_tab(Size { cols: 80, rows: 24 }, false);
        let terminal_id = TerminalId::new(1);
        let id = PaneId::Terminal(terminal_id);
        *tab.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 8,
            height: 16,
        });
        let pane = tab.get_pane_with_id_mut(id).unwrap();
        let mut geom = pane.current_geom();
        geom.cols = yinz_types::pane_size::Dimension::fixed(columns + 2);
        pane.set_geom(geom);
        pane.set_content_offset(yinz_types::pane_size::Offset::frame(1));
        let geometry = pane.current_geom();
        let rows = pane.get_content_rows() as u16;
        let rx = install_pty_writer_capture(&mut tab);
        tab.request_pane_redraw(terminal_id).unwrap();
        let instructions = drain_pty_writer(&rx);
        assert!(matches!(instructions.as_slice(), [
            PtyWriteInstruction::RedrawPty(id, width, height, Some(pixels_x), Some(pixels_y)),
        ] if *id == terminal_id && *width == columns as u16 && *height == rows
            && *pixels_x == columns as u16 * 8 && *pixels_y == rows * 16));
        assert_eq!(tab.get_pane_with_id(id).unwrap().current_geom(), geometry);
        tab.request_pane_redraw(TerminalId::new(99)).unwrap();
        tab.hold_pane(id, Some(0), false, RunCommand::default());
        tab.request_pane_redraw(terminal_id).unwrap();
        assert!(drain_pty_writer(&rx).is_empty());
    }
}

#[test]
fn request_pane_redraw_waits_for_the_entire_pending_layout_event() {
    let mut tab = create_new_tab(Size { cols: 80, rows: 24 }, false);
    let terminal_id = TerminalId::new(1);
    let id = PaneId::Terminal(terminal_id);
    let rx = install_pty_writer_capture(&mut tab);
    let (tx, screen_rx) = unbounded();
    tab.senders.to_screen = Some(SenderWithContext::new(tx));
    tab.is_pending = true;
    tab.request_pane_redraw(terminal_id).unwrap();
    assert!(drain_pty_writer(&rx).is_empty());
    assert!(screen_rx.is_empty());
    tab.is_pending = false;
    tab.apply_buffered_instructions().unwrap();
    assert!(drain_pty_writer(&rx).is_empty());
    // Group relocation happens after the buffered instructions are drained.
    let pane = tab.get_pane_with_id_mut(id).unwrap();
    let mut geom = pane.current_geom();
    geom.cols = yinz_types::pane_size::Dimension::fixed(42);
    pane.set_geom(geom);
    let columns = pane.get_content_columns() as u16;
    let (crate::screen::ScreenInstruction::RequestPaneRedraw(requested), _) =
        screen_rx.try_recv().unwrap()
    else {
        panic!("expected deferred redraw");
    };
    tab.request_pane_redraw(requested).unwrap();
    assert!(
        matches!(drain_pty_writer(&rx).last(), Some(PtyWriteInstruction::RedrawPty(_, width, ..)) if *width == columns)
    );
}

#[test]
fn float_embed_rejects_last_tiled_missing_and_no_room_targets() {
    let mut tab = create_new_tab(Size { cols: 80, rows: 24 }, false);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    assert!(tab
        .toggle_pane_embed_or_floating_for_pane_id(pane, None)
        .unwrap_err()
        .to_string()
        .contains("last tiled pane"));
    assert!(!tab.pane_id_is_floating(&pane));
    // The focused pane is refused the same way, and stays fullscreen.
    tab.toggle_pane_no_ui_fullscreen(pane);
    assert!(tab.tiled_panes.fullscreen_is_active());
    assert!(tab
        .toggle_pane_embed_or_floating(ClientId::new(1))
        .unwrap_err()
        .to_string()
        .contains("last tiled pane"));
    assert!(tab.tiled_panes.panes_contain(&pane));
    assert!(!tab.floating_panes.panes_are_shown());
    assert!(tab.tiled_panes.fullscreen_is_active());
    tab.toggle_pane_no_ui_fullscreen(pane);
    assert!(!tab.tiled_panes.fullscreen_is_active());
    assert!(tab
        .toggle_pane_embed_or_floating_for_pane_id(other, None)
        .is_err());
    tab.horizontal_split(other, None, None, ClientId::new(1), None, None)
        .unwrap();
    tab.toggle_pane_embed_or_floating_for_pane_id(other, None)
        .unwrap();
    assert!(tab.pane_id_is_floating(&other));
    tab.toggle_pane_embed_or_floating_for_pane_id(other, None)
        .unwrap();
    assert!(!tab.pane_id_is_floating(&other));
    tab.toggle_pane_embed_or_floating_for_pane_id(other, None)
        .unwrap();
    tab.resize_whole_tab(Size { cols: 5, rows: 3 }).unwrap();
    assert!(tab
        .toggle_pane_embed_or_floating_for_pane_id(other, None)
        .unwrap_err()
        .to_string()
        .contains("not enough room"));
    assert!(tab.pane_id_is_floating(&other));
    // The focused pane is refused the same way, and the floating layer stays up.
    tab.show_floating_panes();
    tab.focus_pane_with_id(other, true, false, ClientId::new(1))
        .unwrap();
    assert_eq!(tab.get_active_pane_id(ClientId::new(1)), Some(other));
    assert!(tab
        .toggle_pane_embed_or_floating(ClientId::new(1))
        .unwrap_err()
        .to_string()
        .contains("not enough room to embed"));
    assert!(tab.pane_id_is_floating(&other));
    assert!(tab.floating_panes.panes_are_shown());
    assert_eq!(tab.get_active_pane_id(ClientId::new(1)), Some(other));
}

fn floating_coordinates() -> yinz_types::geometry::FloatingPaneCoordinates {
    yinz_types::geometry::FloatingPaneCoordinates::new(
        Some("5".to_owned()),
        Some("4".to_owned()),
        Some("40".to_owned()),
        Some("10".to_owned()),
        None,
        None,
    )
    .unwrap()
}

fn tab_with_two_tiled_panes(second: PaneId) -> Tab {
    let mut tab = create_new_tab(
        Size {
            cols: 121,
            rows: 40,
        },
        false,
    );
    tab.vertical_split(second, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
    tab
}

#[test]
fn changing_floating_coordinates_of_a_tiled_pane_floats_it() {
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    assert!(!tab.floating_panes.panes_are_shown());

    tab.change_floating_pane_coordinates(&second, floating_coordinates(), true)
        .unwrap();

    let geom = tab
        .floating_panes
        .get_pane(second)
        .unwrap()
        .position_and_size();
    assert_eq!(
        (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize()),
        (5, 4, 40, 10)
    );
    assert!(tab.floating_panes.panes_are_shown());
    assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(second));

    // The remaining pane is the last tiled one, so it is refused.
    assert!(tab
        .change_floating_pane_coordinates(&first, floating_coordinates(), true)
        .unwrap_err()
        .to_string()
        .contains("last tiled pane"));
    assert!(tab.tiled_panes.panes_contain(&first));
}

#[test]
fn floating_the_visible_member_of_the_only_tiled_stack_leaves_the_next_member_tiled() {
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    let pane = tab.extract_pane(second, true).unwrap();
    tab.stack_panes(first, vec![pane]);
    tab.stacked_pane_list.set(true);
    tab.sync_stacked_pane_list_mode();
    assert_eq!(tab.get_selectable_tiled_panes_count(), 1);
    let (visible, hidden) = if tab.tiled_panes.panes_contain(&first) {
        (first, second)
    } else {
        (second, first)
    };
    assert!(tab.pane_is_hidden_stack_list_member(&hidden));

    tab.change_floating_pane_coordinates(&visible, floating_coordinates(), true)
        .unwrap();
    assert!(tab.floating_panes.panes_contain(&visible));
    assert!(tab.tiled_panes.panes_contain(&hidden));
}

#[test]
fn changing_coordinates_without_floating_tiled_panes_moves_only_suppressed_ones() {
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    assert!(tab
        .change_floating_pane_coordinates(&second, floating_coordinates(), false)
        .is_err());
    assert!(tab.tiled_panes.panes_contain(&second));

    tab.suppress_pane(second, None);
    // The only tiled pane used to be floated here, which left the tab with none.
    assert!(tab
        .change_floating_pane_coordinates(&first, floating_coordinates(), false)
        .is_err());
    assert!(tab.tiled_panes.panes_contain(&first));

    tab.change_floating_pane_coordinates(&second, floating_coordinates(), false)
        .unwrap();
    assert!(tab.floating_panes.panes_contain(&second));
}

#[test]
fn changing_coordinates_without_room_to_float_keeps_the_pane_where_it_was() {
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    // Half of nine rows is below the minimum height of an automatically placed pane.
    tab.resize_whole_tab(Size { cols: 121, rows: 9 }).unwrap();
    let refusal = |tab: &mut Tab, float_tiled_panes| {
        tab.change_floating_pane_coordinates(&second, floating_coordinates(), float_tiled_panes)
            .unwrap_err()
            .to_string()
    };

    assert!(refusal(&mut tab, true).contains("not enough room"));
    assert!(tab.tiled_panes.panes_contain(&second));
    assert!(!tab.floating_panes.panes_are_shown());
    assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(second));

    tab.suppress_pane(second, None);
    assert!(refusal(&mut tab, false).contains("not enough room"));
    assert!(tab.suppressed_panes.contains_key(&second));
}

/// Both ways to toggle a tiled pane, and what refusing one must leave alone.
#[test]
fn toggling_a_tiled_pane_without_room_to_float_changes_nothing() {
    let panes: Vec<PaneId> = (1..=4)
        .map(|id| PaneId::Terminal(TerminalId::new(id)))
        .collect();
    let toggled = panes[3];
    // Half of nine rows is below the minimum height of a floating pane. Twelve rows have room
    // for two.
    for (rows, already_floating) in [(9, 0), (12, 2)] {
        for by_id in [false, true] {
            let what = format!("{rows} rows, by id: {by_id}");
            let mut tab = create_new_tab(Size { cols: 121, rows }, false);
            for pane in &panes[1..] {
                tab.vertical_split(*pane, None, None, TEST_TAB_CLIENT, None, None)
                    .unwrap();
            }
            for pane in &panes[..already_floating] {
                tab.toggle_pane_embed_or_floating_for_pane_id(*pane, None)
                    .unwrap();
                assert!(tab.pane_id_is_floating(pane), "{what}: {pane:?} has room");
            }
            tab.hide_floating_panes();
            tab.focus_pane_with_id(toggled, false, false, TEST_TAB_CLIENT)
                .unwrap();
            tab.toggle_active_pane_fullscreen(TEST_TAB_CLIENT);
            assert!(tab.tiled_panes.fullscreen_is_active());

            let refusal = if by_id {
                tab.toggle_pane_embed_or_floating_for_pane_id(toggled, Some(TEST_TAB_CLIENT))
            } else {
                tab.toggle_pane_embed_or_floating(TEST_TAB_CLIENT)
            }
            .expect_err(&what);

            assert!(
                refusal.to_string().contains("not enough room to float"),
                "{what}: {refusal:#}"
            );
            assert!(tab.tiled_panes.panes_contain(&toggled), "{what}");
            assert!(!tab.floating_panes.panes_are_shown(), "{what}");
            assert!(tab.tiled_panes.fullscreen_is_active(), "{what}");
            assert_eq!(
                tab.get_active_pane_id(TEST_TAB_CLIENT),
                Some(toggled),
                "{what}"
            );
        }
    }
}

#[test]
fn refusing_to_float_a_pane_keeps_the_floating_fullscreen() {
    let panes: Vec<PaneId> = (1..=4)
        .map(|id| PaneId::Terminal(TerminalId::new(id)))
        .collect();
    let mut tab = create_new_tab(
        Size {
            cols: 121,
            rows: 12,
        },
        false,
    );
    for pane in &panes[1..] {
        tab.vertical_split(*pane, None, None, TEST_TAB_CLIENT, None, None)
            .unwrap();
    }
    for pane in &panes[..2] {
        tab.toggle_pane_embed_or_floating_for_pane_id(*pane, None)
            .unwrap();
    }
    tab.show_floating_panes();
    tab.toggle_pane_fullscreen(panes[1]);
    assert_eq!(tab.floating_panes.fullscreen_pane_id(), Some(panes[1]));

    tab.toggle_pane_embed_or_floating_for_pane_id(panes[3], None)
        .unwrap_err();
    assert!(tab.tiled_panes.panes_contain(&panes[3]));
    assert_eq!(tab.floating_panes.fullscreen_pane_id(), Some(panes[1]));
}

#[test]
fn revealing_a_suppressed_pane_without_room_to_float_keeps_it_suppressed() {
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    tab.suppress_pane(second, None);
    tab.resize_whole_tab(Size { cols: 121, rows: 9 }).unwrap();

    tab.focus_suppressed_pane_for_all_clients(second);
    assert!(tab.suppressed_panes.contains_key(&second));
    assert!(!tab.floating_panes.panes_are_shown());

    tab.unsuppress_pane(second, true);
    assert!(tab.suppressed_panes.contains_key(&second));
}

/// The callers check for room before they take a pane out of the layout. Should one forget, the
/// pane can still be asked for, instead of leaving a process that nothing holds.
#[test]
fn a_floating_pane_that_arrives_without_room_is_hidden_rather_than_dropped() {
    let second = PaneId::Terminal(TerminalId::new(2));
    let mut tab = tab_with_two_tiled_panes(second);
    tab.resize_whole_tab(Size { cols: 121, rows: 9 }).unwrap();
    let pane = tab.extract_pane(second, true).unwrap();

    tab.add_floating_pane(pane, second, None, true, Some(TEST_TAB_CLIENT))
        .unwrap();
    assert!(tab.suppressed_panes.contains_key(&second));

    // A new pane has no history to keep: the screen closes a terminal that no tab placed.
    let third = PaneId::Terminal(TerminalId::new(3));
    tab.new_floating_pane(third, None, None, false, true, None, None)
        .unwrap();
    assert!(!tab.has_pane_with_pid(&third));
}

#[test]
fn a_floated_tiled_pane_takes_the_keyboard_from_the_hidden_floating_pane() {
    let first = PaneId::Terminal(TerminalId::new(1));
    let second = PaneId::Terminal(TerminalId::new(2));
    let older = PaneId::Terminal(TerminalId::new(3));
    for focused in [second, first] {
        let mut tab = tab_with_two_tiled_panes(second);
        tab.new_pane(
            older,
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(None),
            Some(TEST_TAB_CLIENT),
            None,
        )
        .unwrap();
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(older));
        tab.hide_floating_panes();
        tab.focus_pane_with_id(focused, false, false, TEST_TAB_CLIENT)
            .unwrap();
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(focused));

        tab.change_floating_pane_coordinates(&second, floating_coordinates(), true)
            .unwrap();
        assert!(tab.floating_panes.panes_are_shown());
        assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(second));
    }
}

#[test]
fn floating_a_tiled_pane_behind_a_shown_floating_pane_leaves_the_keyboard_there() {
    let second = PaneId::Terminal(TerminalId::new(2));
    let older = PaneId::Terminal(TerminalId::new(3));
    let mut tab = tab_with_two_tiled_panes(second);
    tab.new_pane(
        older,
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(None),
        Some(TEST_TAB_CLIENT),
        None,
    )
    .unwrap();

    tab.change_floating_pane_coordinates(&second, floating_coordinates(), true)
        .unwrap();
    assert!(tab.floating_panes.panes_contain(&second));
    assert_eq!(tab.get_active_pane_id(TEST_TAB_CLIENT), Some(older));
}

#[test]
fn repeated_plugin_placement_keeps_launch_order_across_layers() {
    use yinz_types::input::layout::Run;
    let source = r#"layout {
        tab {
            pane { plugin location="yinz:strider" cwd="/a"; }
            floating_panes { pane { plugin location="yinz:strider" cwd="/b"; }; }
        }
    }"#;
    let mut layout = yinz_config::kdl::layout::from_kdl(source, None, None, None).unwrap();
    let (_, tiled, floating) = layout.tabs.remove(0);
    let mut ids = HashMap::new();
    for (i, run) in tiled
        .extract_run_instructions()
        .into_iter()
        .chain(floating.iter().map(|pane| pane.run.clone()))
        .enumerate()
    {
        let Some(Run::Plugin(plugin)) = run else {
            panic!("expected plugin")
        };
        ids.entry(plugin)
            .or_insert_with(Vec::new)
            .push(crate::PluginId::new(i as u32));
    }
    assert_eq!(ids.len(), 1);
    let mut senders = test_tab_senders();
    let (tx, _rx) = unbounded();
    senders.replace_to_plugin(SenderWithContext::new(tx));
    let mut tab = TestTab::new(
        Size {
            cols: 100,
            rows: 30,
        },
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        senders,
    )
    .build();
    tab.apply_layout(tiled, floating, vec![], vec![], ids, TEST_TAB_CLIENT, None)
        .unwrap();
    for (i, path) in [(0, "/a"), (1, "/b")] {
        let id = PaneId::Plugin(crate::PluginId::new(i));
        assert_eq!(tab.pane_id_is_floating(&id), i == 1);
        let Some(Run::Plugin(run)) = tab.get_pane_with_id(id).unwrap().invoked_with() else {
            panic!("missing plugin binding");
        };
        assert_eq!(run.get_initial_cwd(), Some(path.into()));
    }
}
