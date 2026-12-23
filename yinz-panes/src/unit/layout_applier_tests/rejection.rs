use super::*;
use crate::panes::PaneEnvironment;
use std::collections::BTreeMap;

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

/// The scratch solve must say that the solver refused, where `TiledPanes::resize` only logs it,
/// and must not touch the panes it was asked about.
#[test]
fn placements_the_solver_rejects_are_an_error_and_leave_the_panes_alone() {
    use yinz_types::pane_size::{Dimension, PaneGeom};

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
        _pty_receiver,
        _plugin_receiver,
    ) = create_layout_applier_fixtures_with_receivers(Size {
        cols: 100,
        rows: 50,
    });
    let environment = PaneEnvironment {
        sixel_image_store,
        kitty_image_store: Rc::new(RefCell::new(KittyImageStore::default())),
        link_handler,
        terminal_emulator_colors,
        terminal_emulator_color_codes,
        character_cell_size,
        debug,
        arrow_fonts,
        styled_underlines,
        osc8_hyperlinks,
        explicitly_disable_kitty_keyboard_protocol,
    };
    let mut applier = LayoutApplier::new(
        &viewport,
        &senders,
        &connected_clients,
        &style,
        &display_area,
        &mut tiled_panes,
        &mut floating_panes,
        pane_frame_style,
        &mut focus_pane_id,
        terminal_io,
        &environment,
        None,
    );
    let (layout, floating) = parse_kdl_layout(r#"layout { pane; pane; }"#);
    applier
        .apply_layout(
            layout,
            floating,
            vec![(TerminalId::new(1), None), (TerminalId::new(2), None)],
            vec![],
            HashMap::new(),
            ClientId::new(1),
        )
        .unwrap();
    let ids = [1, 2].map(|id| PaneId::Terminal(TerminalId::new(id)));
    let halves = |cols: Dimension| {
        let mut geom = PaneGeom {
            cols,
            rows: Dimension::percent(100.0),
            ..Default::default()
        };
        geom.rows.set_inner(50);
        let left = geom;
        geom.x = cols.as_usize();
        [(ids[0], left), (ids[1], geom)]
    };
    let mut half = Dimension::percent(50.0);
    half.set_inner(50);

    let solved = applier.solve_regions(halves(half)).unwrap();
    assert_eq!(solved[&ids[1]].x, 50);

    // One region for both panes: the other pane takes no part, though it still covers half the
    // tab. Nor need the pane that stands for the region be in the grid.
    let mut whole = halves(half)[0].1;
    whole.cols = Dimension::percent(100.0);
    whole.cols.set_inner(100);
    for id in [ids[1], PaneId::Terminal(TerminalId::new(9))] {
        let solved = applier.solve_regions([(id, whole)]).unwrap();
        assert_eq!(solved, BTreeMap::from([(id, whole)]));
    }

    let error = applier
        .solve_regions(halves(Dimension::fixed(80)))
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("failed to fit the columns"),
        "{error:#}"
    );

    // Still one above the other, as the layout placed them.
    let geoms: Vec<_> = tiled_panes
        .get_panes()
        .map(|(id, pane)| {
            let geom = pane.position_and_size();
            (
                *id,
                (geom.x, geom.y),
                (geom.cols.as_usize(), geom.rows.as_usize()),
            )
        })
        .collect();
    assert_eq!(
        geoms,
        [(ids[0], (0, 0), (100, 25)), (ids[1], (0, 25), (100, 25))]
    );
}
