use super::*;
use crate::panes::PaneEnvironment;

#[test]
fn rejected_layouts_leave_existing_panes_and_processes_untouched() {
    for override_existing in [false, true] {
        for (rejected, retain, small) in [
            (r#"layout { pane size=200; pane; }"#, false, false),
            (
                r#"layout { pane command="replacement"; pane { plugin location="yinz:missing"; }; }"#,
                false,
                false,
            ),
            (
                r#"layout { pane command="replacement"; floating_panes { pane { plugin location="yinz:missing"; }; }; }"#,
                false,
                false,
            ),
            (
                r#"layout { pane command="replacement"; floating_panes { pane; }; }"#,
                false,
                true,
            ),
            (r#"layout { pane command="replacement"; }"#, true, true),
        ] {
            if retain && !override_existing {
                continue;
            }
            let (
                viewport,
                senders,
                sixel_image_store,
                link_handler,
                terminal_emulator_colors,
                terminal_emulator_color_codes,
                character_cell_size,
                connected_clients,
                style,
                display_area,
                mut tiled_panes,
                mut floating_panes,
                pane_frame_style,
                mut focus_pane_id,
                terminal_io,
                debug,
                arrow_fonts,
                styled_underlines,
                osc8_hyperlinks,
                explicitly_disable_kitty_keyboard_protocol,
                pty_receiver,
                plugin_receiver,
            ) = create_layout_applier_fixtures_with_receivers(if small {
                Size { cols: 5, rows: 5 }
            } else {
                Size {
                    cols: 100,
                    rows: 50,
                }
            });
            let kitty_image_store = Rc::new(RefCell::new(KittyImageStore::default()));
            macro_rules! applier {
                () => {
                    LayoutApplier::new(
                        &viewport,
                        &senders,
                        &connected_clients,
                        &style,
                        &display_area,
                        &mut tiled_panes,
                        &mut floating_panes,
                        pane_frame_style,
                        &mut focus_pane_id,
                        terminal_io.clone(),
                        &PaneEnvironment {
                            link_handler: link_handler.clone(),
                            character_cell_size: character_cell_size.clone(),
                            sixel_image_store: sixel_image_store.clone(),
                            kitty_image_store: kitty_image_store.clone(),
                            terminal_emulator_colors: terminal_emulator_colors.clone(),
                            terminal_emulator_color_codes: terminal_emulator_color_codes.clone(),
                            debug,
                            arrow_fonts,
                            styled_underlines,
                            osc8_hyperlinks,
                            explicitly_disable_kitty_keyboard_protocol,
                        },
                        None,
                    )
                };
            }
            let initial = if small {
                r#"layout { pane command="original" name="keep me"; }"#
            } else {
                r#"layout { pane command="original" name="keep me"; floating_panes { pane command="original-float"; }; }"#
            };
            let (layout, floating) = parse_kdl_layout(initial);
            applier!()
                .apply_layout(
                    layout,
                    floating,
                    vec![(TerminalId::new(1), None)],
                    vec![(TerminalId::new(2), None)],
                    HashMap::new(),
                    ClientId::new(1),
                )
                .unwrap();
            let before = take_pane_state_snapshot(
                &tiled_panes,
                &floating_panes,
                &focus_pane_id,
                &viewport,
                &display_area,
            );
            collect_close_pane_messages(&pty_receiver);
            collect_unload_plugin_messages(&plugin_receiver);

            let (layout, floating) = parse_kdl_layout(rejected);
            let result = if override_existing {
                applier!().override_layout(
                    layout,
                    floating,
                    vec![(TerminalId::new(3), None)],
                    vec![(TerminalId::new(4), None), (TerminalId::new(5), None)],
                    HashMap::new(),
                    retain,
                    retain,
                    ClientId::new(1),
                )
            } else {
                applier!().apply_layout(
                    layout,
                    floating,
                    vec![(TerminalId::new(3), None)],
                    vec![(TerminalId::new(4), None), (TerminalId::new(5), None)],
                    HashMap::new(),
                    ClientId::new(1),
                )
            };
            assert!(result.is_err(), "accepted invalid layout: {rejected}");
            if override_existing {
                let (layout, floating) = parse_kdl_layout(rejected);
                let result = if floating.is_empty() {
                    applier!().override_tiled_panes_layout_for_existing_panes(
                        &layout,
                        vec![(TerminalId::new(3), None)],
                        &mut HashMap::new(),
                        retain,
                        retain,
                        ClientId::new(1),
                    )
                } else {
                    applier!()
                        .override_floating_panes_layout_for_existing_panes(
                            &floating,
                            vec![(TerminalId::new(4), None), (TerminalId::new(5), None)],
                            &mut HashMap::new(),
                            retain,
                            retain,
                        )
                        .map(|_| ())
                };
                assert!(
                    result.is_err(),
                    "direct override accepted invalid layout: {rejected}"
                );
            }

            assert_eq!(
                before,
                take_pane_state_snapshot(
                    &tiled_panes,
                    &floating_panes,
                    &focus_pane_id,
                    &viewport,
                    &display_area
                )
            );
            assert!(collect_close_pane_messages(&pty_receiver).is_empty());
            assert!(collect_unload_plugin_messages(&plugin_receiver).is_empty());
        }
    }
}

#[test]
fn existing_pane_layout_preflight_refusal_preserves_panes_and_geometry() {
    let (
        viewport,
        senders,
        sixel_image_store,
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        connected_clients,
        style,
        display_area,
        mut tiled_panes,
        mut floating_panes,
        pane_frame_style,
        mut focus_pane_id,
        terminal_io,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
        pty_receiver,
        plugin_receiver,
    ) = create_layout_applier_fixtures_with_receivers(Size { cols: 12, rows: 7 });
    let kitty_image_store = Rc::new(RefCell::new(KittyImageStore::default()));
    macro_rules! applier {
        () => {
            LayoutApplier::new(
                &viewport,
                &senders,
                &connected_clients,
                &style,
                &display_area,
                &mut tiled_panes,
                &mut floating_panes,
                pane_frame_style,
                &mut focus_pane_id,
                terminal_io.clone(),
                &PaneEnvironment {
                    link_handler: link_handler.clone(),
                    character_cell_size: character_cell_size.clone(),
                    sixel_image_store: sixel_image_store.clone(),
                    kitty_image_store: kitty_image_store.clone(),
                    terminal_emulator_colors: terminal_emulator_colors.clone(),
                    terminal_emulator_color_codes: terminal_emulator_color_codes.clone(),
                    debug,
                    arrow_fonts,
                    styled_underlines,
                    osc8_hyperlinks,
                    explicitly_disable_kitty_keyboard_protocol,
                },
                None,
            )
        };
    }
    let (initial, floating) =
        parse_kdl_layout(r#"layout { pane stacked=true { pane; pane; pane; }; }"#);
    applier!()
        .apply_layout(
            initial,
            floating,
            vec![
                (TerminalId::new(1), None),
                (TerminalId::new(2), None),
                (TerminalId::new(3), None),
            ],
            vec![],
            HashMap::new(),
            ClientId::new(1),
        )
        .unwrap();
    assert_eq!(tiled_panes.get_panes().count(), 3);
    let ids = [1, 2, 3].map(|id| PaneId::Terminal(TerminalId::new(id)));
    for (id, text) in ids.iter().zip(["one", "two", "three"]) {
        tiled_panes
            .get_pane_mut(*id)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(text.as_bytes().to_vec());
    }
    let contents =
        |panes: &TiledPanes| ids.map(|id| panes.get_pane(id).unwrap().dump_screen(true, None));
    let original_contents = contents(&tiled_panes);
    assert!(original_contents
        .iter()
        .zip(["one", "two", "three"])
        .all(|(screen, text)| screen.contains(text)));
    let before = take_pane_state_snapshot(
        &tiled_panes,
        &floating_panes,
        &focus_pane_id,
        &viewport,
        &display_area,
    );
    collect_close_pane_messages(&pty_receiver);
    collect_unload_plugin_messages(&plugin_receiver);

    let (replacement, _) = parse_kdl_layout(r#"layout { pane; }"#);
    let geometry = yinz_types::pane_size::PaneGeom::from(&display_area.get());
    let positions = replacement
        .position_panes_in_space(&geometry, Some(3), false, false)
        .unwrap();
    assert_eq!(positions.len(), 1);
    let error = applier!()
        .apply_tiled_panes_layout_to_existing_panes(&replacement)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("not enough room for retained pane {:?}", ids[2])),
        "{error:#}"
    );
    assert_eq!(
        before,
        take_pane_state_snapshot(
            &tiled_panes,
            &floating_panes,
            &focus_pane_id,
            &viewport,
            &display_area,
        )
    );
    assert_eq!(contents(&tiled_panes), original_contents);
    assert!(collect_close_pane_messages(&pty_receiver).is_empty());
    assert!(collect_unload_plugin_messages(&plugin_receiver).is_empty());
}
