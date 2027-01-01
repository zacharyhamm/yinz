//! `Tab::sync_pane_grids`: which panes get their own compact grid in a render pass, and that
//! every way out of that state gives the pane its normal grid back.
use super::*;
use crate::output::{native_clip, PaneGridInputs};
use yinz_types::internal_ids::PluginId;
use yinz_types::structured_render::{PaneMetrics, ScaledCells, TextScale};

const CLIENT: ClientId = TEST_TAB_CLIENT;
const PLUGIN: PluginId = PluginId::new(7);
const PANE: PaneId = PaneId::Plugin(PLUGIN);
const SIZE: Size = Size { cols: 80, rows: 24 };
const NEIGHBOUR: PaneId = PaneId::Terminal(TerminalId::new(1));

fn compact_tab() -> (Tab, Receiver<(PluginInstruction, ErrorContext)>) {
    let (mut tab, receiver) = create_new_tab_with_plugin_receiver(SIZE, ModeInfo::default());
    tab.new_pane(
        PANE,
        None,
        None,
        false,
        true,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
        },
        Some(CLIENT),
        None,
    )
    .unwrap();
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    (tab, receiver)
}

fn inputs(size: Size) -> PaneGridInputs {
    PaneGridInputs {
        metrics: PaneMetrics {
            epoch: 1,
            revision: 1,
            normal: (8, 16),
            scaled: ScaledCells::compact((4, 8)),
        },
        clip: native_clip(size, None),
        scales: HashMap::from([(PANE, TextScale::COMPACT)]),
        bars: HashSet::new(),
        title_scale: None,
    }
}

/// One whole repaint for a window of `size`, as the text it shows.
fn pass(tab: &mut Tab, size: Size, watched: Option<ClientId>) -> String {
    let mut output = Output::default();
    output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs(size))]), true);
    tab.set_force_render();
    tab.render(&mut output, watched).unwrap();
    let frames = output.serialize().unwrap();
    take_snapshot(&frames[&CLIENT], SIZE.rows, SIZE.cols, Palette::default())
}

fn content_size(tab: &Tab) -> (usize, usize) {
    let pane = tab.get_pane_with_id(PANE).unwrap();
    (pane.get_content_columns(), pane.get_content_rows())
}

fn grid_size(tab: &Tab, client: ClientId) -> Option<(usize, usize)> {
    tab.get_pane_with_id(PANE).unwrap().client_grid_size(client)
}

#[track_caller]
fn assert_compact(tab: &Tab) {
    let (cols, rows) = content_size(tab);
    assert_eq!(grid_size(tab, CLIENT), Some((cols * 2, rows * 2)));
}

/// The pane is back on the grid of its content rect, and a line drawn now is shown to its end.
#[track_caller]
fn assert_normal(tab: &mut Tab, shown: bool) {
    assert_eq!(grid_size(tab, CLIENT), None);
    let (cols, rows) = content_size(tab);
    fill(tab, 'N');
    let dump = tab
        .get_pane_with_id(PANE)
        .unwrap()
        .dump_screen(false, Some(CLIENT));
    assert_eq!(dump.matches('N').count(), cols * rows, "{dump}");
    if shown {
        let frame = pass(tab, SIZE, None);
        assert_eq!(frame.matches('N').count(), cols * rows, "{frame}");
    }
}

/// Fill the client's grid with `letter`, whatever size it has.
fn fill(tab: &mut Tab, letter: char) {
    let (cols, rows) = grid_size(tab, CLIENT).unwrap_or(content_size(tab));
    let line = letter.to_string().repeat(cols);
    let lines: String = (1..=rows)
        .map(|row| format!("\x1b[{row};1H{line}"))
        .collect();
    tab.handle_plugin_bytes(
        PLUGIN,
        CLIENT,
        format!("\x1b[2J\x1b[?7l{lines}").into_bytes(),
    )
    .unwrap();
}

#[test]
fn resize_hints_follow_each_clients_ctrl_wheel_reservation_in_a_shared_tab() {
    let tty = ClientId::new(2);
    let gridless = ClientId::new(3);
    let older_window = ClientId::new(4);
    let mut tab = create_new_tab(SIZE, ModeInfo::default());
    tab.set_pane_frames(PaneFrameStyle::Full);
    let bottom = PaneId::Terminal(TerminalId::new(2));
    tab.horizontal_split(bottom, None, None, CLIENT, None, None)
        .unwrap();
    for client in [tty, gridless, older_window] {
        tab.add_client(client, None).unwrap();
    }
    let clients = [CLIENT, tty, gridless, older_window];
    tab.mouse_help_text_visible
        .extend(clients.map(|client| (client, true)));
    let mut window = inputs(SIZE);
    window.scales.clear();
    let mut output = Output::default();
    output.set_pane_grid_inputs(
        HashMap::from([(CLIENT, window.clone()), (older_window, window)]),
        true,
    );
    output.ctrl_wheel_text_clients.extend([CLIENT, gridless]);
    tab.render(&mut output, None).unwrap();
    let frames = output.serialize().unwrap();
    for client in clients {
        let offers_scroll = client == tty || client == older_window;
        let frame = take_snapshot(&frames[&client], SIZE.rows, SIZE.cols, Palette::default());
        assert!(frame.contains("drag borders"), "{frame}");
        assert_eq!(
            frame.contains("MouseScroll"),
            offers_scroll,
            "{client}: {frame}"
        );
        let hints = &tab.last_hint_text[&client].plain;
        assert!(!hints.is_empty());
        for hint in hints.values() {
            assert!(hint.text.contains("drag borders"));
            assert_eq!(hint.text.contains("MouseScroll"), offers_scroll, "{client}");
        }
    }
}

#[test]
fn compact_pane_stays_so_while_floating_but_not_while_that_layer_is_hidden() {
    let (mut tab, _receiver) = compact_tab();
    let tiled = grid_size(&tab, CLIENT);
    tab.toggle_pane_embed_or_floating_for_pane_id(PANE, Some(CLIENT))
        .unwrap();
    assert!(tab.pane_id_is_floating(&PANE));
    tab.show_floating_panes();
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    assert_ne!(grid_size(&tab, CLIENT), tiled);
    tab.hide_floating_panes();
    pass(&mut tab, SIZE, None);
    assert_normal(&mut tab, false);
    // A pinned pane stays on screen without its layer.
    tab.set_floating_pane_pinned(PANE, true);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    tab.show_floating_panes();
    tab.toggle_pane_embed_or_floating_for_pane_id(PANE, Some(CLIENT))
        .unwrap();
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    assert_eq!(grid_size(&tab, CLIENT), tiled);
}

/// A new subtitle gives every floating pane the plain frame again, so the next pass has to put the
/// headers of a stack list back before it sizes the pane under them.
#[test]
fn compact_floating_stack_is_sized_below_its_headers() {
    let mut tab = super::stack_list_headers::stack_tab(SIZE, true, PaneFrameStyle::Full);
    let list = tab.stack_lists.values().next().unwrap();
    let (visible, headers) = (list.visible, list.members.len());
    for subtitle in [None, Some("note")] {
        tab.set_pane_subtitle(visible, subtitle.map(Into::into))
            .unwrap();
        let mut output = Output::default();
        let mut inputs = inputs(SIZE);
        inputs.scales = HashMap::from([(visible, TextScale::COMPACT)]);
        output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs)]), true);
        tab.render(&mut output, None).unwrap();
        let pane = tab.get_pane_with_id(visible).unwrap();
        assert_eq!(pane.get_content_offset().top, headers + 1);
        assert_eq!(
            pane.client_grid_size(CLIENT),
            Some((pane.get_content_columns() * 2, pane.get_content_rows() * 2)),
            "{subtitle:?}"
        );
    }
}

/// An expanded agent covers the screen beside its column too, though its pane ends there.
#[test]
fn compact_panes_return_to_normal_beside_an_expanded_agent() {
    let size = Size {
        cols: 200,
        rows: 40,
    };
    for overlay in [true, false] {
        let mut tab = create_new_tab(size, ModeInfo::default());
        tab.max_agent_width = 80;
        let floating = PaneId::Terminal(TerminalId::new(2));
        let agent = PaneId::Terminal(TerminalId::new(3));
        for (id, placement) in [
            (floating, NewPanePlacement::Floating(None)),
            (
                agent,
                if overlay {
                    NewPanePlacement::Overlay(Default::default())
                } else {
                    NewPanePlacement::Floating(None)
                },
            ),
        ] {
            tab.new_pane(id, None, None, false, true, placement, Some(CLIENT), None)
                .unwrap();
        }
        super::centered_agents::mark_agent(&mut tab, agent);
        let sizes = |tab: &mut Tab| {
            let mut output = Output::default();
            let mut inputs = inputs(size);
            inputs.scales = [NEIGHBOUR, floating]
                .map(|id| (id, TextScale::COMPACT))
                .into();
            output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs)]), true);
            tab.render(&mut output, None).unwrap();
            [NEIGHBOUR, floating].map(|id| {
                let pane = tab.get_pane_with_id(id).unwrap();
                pane.client_grid_size(CLIENT).is_some()
            })
        };
        assert_eq!(sizes(&mut tab), [true, true], "overlay={overlay}");
        tab.toggle_pane_fullscreen(agent);
        assert_eq!(sizes(&mut tab), [false, false], "overlay={overlay}");
        let width = tab.get_pane_with_id(agent).unwrap().render_geom().cols;
        assert_eq!(width.as_usize(), 82);
        tab.toggle_pane_fullscreen(agent);
        assert_eq!(sizes(&mut tab), [true, true], "overlay={overlay}");
    }
}

#[test]
fn compact_pane_stays_under_an_overlay_but_an_overlay_is_never_compact() {
    let (mut tab, _receiver) = compact_tab();
    let overlay = PaneId::Plugin(PluginId::new(8));
    tab.new_pane(
        overlay,
        None,
        None,
        false,
        true,
        NewPanePlacement::Overlay(Default::default()),
        Some(CLIENT),
        None,
    )
    .unwrap();
    assert!(tab.pane_is_overlay(overlay));
    let mut output = Output::default();
    let mut both = inputs(SIZE);
    both.scales.insert(overlay, TextScale::COMPACT);
    output.set_pane_grid_inputs(HashMap::from([(CLIENT, both)]), true);
    tab.render(&mut output, None).unwrap();
    assert_compact(&tab);
    let covering = tab.get_pane_with_id(overlay).unwrap();
    assert_eq!(covering.client_grid_size(CLIENT), None);
}

#[test]
fn compact_pane_returns_to_normal_while_suppressed() {
    let (mut tab, _receiver) = compact_tab();
    let editor = PaneId::Terminal(TerminalId::new(9));
    tab.replace_pane_with_editor_pane(editor, PANE).unwrap();
    pass(&mut tab, SIZE, None);
    assert_eq!(grid_size(&tab, CLIENT), None);
    tab.close_pane(editor, false, None);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
}

#[test]
fn compact_pane_returns_to_normal_behind_a_fullscreen_neighbour() {
    let (mut tab, _receiver) = compact_tab();
    tab.toggle_pane_fullscreen(NEIGHBOUR);
    pass(&mut tab, SIZE, None);
    assert_normal(&mut tab, false);
    tab.toggle_pane_fullscreen(NEIGHBOUR);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    // Its own fullscreen only gives it more room.
    let before = grid_size(&tab, CLIENT);
    tab.toggle_pane_fullscreen(PANE);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    assert_ne!(grid_size(&tab, CLIENT), before);
}

#[test]
fn compact_pane_returns_to_normal_as_an_inactive_pane_tab() {
    use yinz_types::pane_tabs::*;
    let (mut tab, receiver) = compact_tab();
    let rows = grid_size(&tab, CLIENT).unwrap().1;
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["First", "Second"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            })
            .to_vec(),
    };
    let info = tab.mount_pane_tabs(PANE, layout, 0, CLIENT).unwrap();
    pass(&mut tab, SIZE, None);
    // The tab bar is one normal row of the frame, so the grid below it loses two rows.
    assert_compact(&tab);
    assert_eq!(grid_size(&tab, CLIENT).unwrap().1, rows - 2);
    assert_eq!(header_rows(&tab), 1);

    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let generation = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::LoadPaneTab { generation, .. } => Some(generation),
            _ => None,
        })
        .unwrap();
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.pane_tab_loaded(info.id, 1, generation, Ok((PluginId::new(101), run)))
        .unwrap();
    pass(&mut tab, SIZE, None);
    assert_eq!(grid_size(&tab, CLIENT), None);
    tab.select_pane_tab(info.id, 0, CLIENT).unwrap();
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
}

#[test]
fn compact_pane_grid_starts_below_a_subtitle_and_a_tab_bar() {
    use yinz_types::pane_tabs::*;
    let (mut tab, _receiver) = compact_tab();
    let rows = grid_size(&tab, CLIENT).unwrap().1;
    let subtitle = |tab: &mut Tab, text: Option<&str>| {
        let pane = tab.get_pane_with_id_mut(PANE).unwrap();
        pane.set_subtitle_enabled(true);
        pane.set_subtitle(text.map(str::to_owned));
        pass(tab, SIZE, None)
    };
    let expect = |tab: &Tab, header: u8| {
        assert_eq!(header_rows(tab), header);
        assert_compact(tab);
        assert_eq!(
            grid_size(tab, CLIENT).unwrap().1,
            rows - 2 * usize::from(header)
        );
    };
    let frame = subtitle(&mut tab, Some("about this pane"));
    assert!(frame.contains("about this pane"), "{frame}");
    expect(&tab, 1);
    let layout = PaneTabsLayout {
        active: 0,
        tabs: vec![PaneTabDescriptor {
            metadata: Default::default(),
            label: "Only".into(),
            location: "yinz:fixture-plugin-for-tests".into(),
            initial_cwd: None,
            configuration: BTreeMap::new(),
        }],
    };
    tab.mount_pane_tabs(PANE, layout, 0, CLIENT).unwrap();
    pass(&mut tab, SIZE, None);
    expect(&tab, 2);
    subtitle(&mut tab, None);
    expect(&tab, 1);
}

#[test]
fn compact_pane_follows_a_tab_bar_that_changes_height_while_rendering() {
    use yinz_types::geometry::SplitSize;
    use yinz_types::input::layout::Run;
    let (mut tab, _receiver) = create_new_tab_with_plugin_receiver(SIZE, ModeInfo::default());
    let bar = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:tab-bar",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.set_tab_group_count(2).unwrap();
    tab.update_tab_groups(true).unwrap();
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                split_size: Some(SplitSize::Fixed(2)),
                borderless: Some(true),
                run: Some(Run::Plugin(bar.clone())),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let bars = HashMap::from([(bar, vec![PluginId::new(1)])]);
    tab.override_layout(
        layout,
        vec![],
        None,
        None,
        vec![],
        vec![],
        bars,
        true,
        true,
        CLIENT,
        None,
    )
    .unwrap();
    tab.new_pane(
        PANE,
        None,
        None,
        false,
        true,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
        },
        Some(CLIENT),
        None,
    )
    .unwrap();
    // Alone below the bar, it takes the whole row the bar gives up.
    tab.close_pane(NEIGHBOUR, false, None);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    let (cols, rows) = grid_size(&tab, CLIENT).unwrap();
    // The next pass notices that the second row of the bar is not needed.
    tab.default_mode_info.tab_groups = Some(false);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    assert_eq!(grid_size(&tab, CLIENT), Some((cols, rows + 2)));
}

fn header_rows(tab: &Tab) -> u8 {
    let (_, scroll) = tab.native_geometry_with_scroll(CLIENT, false);
    let pane = scroll.iter().find(|scroll| scroll.pane == PANE).unwrap();
    pane.header_rows
}

#[test]
fn compact_pane_leaving_client_returns_only_its_own_grid_to_normal() {
    let other = ClientId::new(2);
    // The client detaches from this tab, or from another one it went to before.
    for away in [false, true] {
        let (mut tab, _receiver) = compact_tab();
        tab.add_client(other, None).unwrap();
        render_for(&mut tab, &[(CLIENT, SIZE), (other, SIZE)]);
        let size = grid_size(&tab, CLIENT);
        assert_eq!(grid_size(&tab, other), size);
        if away {
            tab.drain_single_client(CLIENT);
            render_for(&mut tab, &[(CLIENT, SIZE), (other, SIZE)]);
            assert_eq!(grid_size(&tab, CLIENT), size);
        }
        tab.remove_client(CLIENT);
        // A later client can have the same id, and was never here.
        for _ in 0..2 {
            assert_eq!(grid_size(&tab, CLIENT), None);
            assert_eq!(grid_size(&tab, other), size);
            render_for(&mut tab, &[(CLIENT, SIZE), (other, SIZE)]);
        }
    }
}

/// A render pass for these clients' windows. Returns the clients whose gestures it ends.
fn render_for(tab: &mut Tab, windows: &[(ClientId, Size)]) -> HashSet<ClientId> {
    let mut output = Output::default();
    let windows = windows
        .iter()
        .map(|(client, size)| (*client, inputs(*size)));
    output.set_pane_grid_inputs(windows.collect(), true);
    tab.render(&mut output, None).unwrap();
    output.take_resized_pane_grids()
}

#[test]
fn compact_pane_follows_its_layout_while_its_client_is_in_another_tab() {
    let wider = Size {
        cols: 100,
        rows: 30,
    };
    for watched_by_another in [false, true] {
        let (mut tab, receiver) = compact_tab();
        if watched_by_another {
            tab.add_client(ClientId::new(2), None).unwrap();
        }
        sizes_sent(&receiver, CLIENT);
        tab.drain_single_client(CLIENT);
        // The clip now describes the other tab, and says nothing about this one.
        let small = Size { cols: 10, rows: 5 };
        render_for(&mut tab, &[(CLIENT, small)]);
        assert_compact(&tab);
        assert!(sizes_sent(&receiver, CLIENT).is_empty());

        tab.resize_whole_tab(wider).unwrap();
        // The client can be dragging in the other tab, which this must not end.
        assert!(render_for(&mut tab, &[(CLIENT, small)]).is_empty());
        assert_compact(&tab);
        let size = grid_size(&tab, CLIENT);
        assert_eq!(sizes_sent(&receiver, CLIENT), [size]);
        fill(&mut tab, 'a');

        tab.add_client(CLIENT, None).unwrap();
        assert!(render_for(&mut tab, &[(CLIENT, wider)]).is_empty());
        assert_eq!(grid_size(&tab, CLIENT), size);
        assert!(sizes_sent(&receiver, CLIENT).is_empty());
    }
}

#[test]
fn compact_pane_of_a_client_in_another_tab_ends_with_its_inputs() {
    let (mut tab, receiver) = compact_tab();
    sizes_sent(&receiver, CLIENT);
    tab.drain_single_client(CLIENT);
    let mut none_compact = inputs(SIZE);
    none_compact.scales.clear();
    let mut output = Output::default();
    output.set_pane_grid_inputs(HashMap::from([(CLIENT, none_compact)]), true);
    tab.render(&mut output, None).unwrap();
    assert_eq!(sizes_sent(&receiver, CLIENT), [None]);
    assert_normal(&mut tab, false);

    // A pane that was normal when the client left stays so until it is back.
    tab.add_client(CLIENT, None).unwrap();
    tab.drain_single_client(CLIENT);
    render_for(&mut tab, &[(CLIENT, SIZE)]);
    assert_eq!(grid_size(&tab, CLIENT), None);
    tab.add_client(CLIENT, None).unwrap();
    render_for(&mut tab, &[(CLIENT, SIZE)]);
    assert_compact(&tab);
}

#[test]
fn compact_pane_with_images_is_normal_in_the_same_pass() {
    let (mut tab, _receiver) = compact_tab();
    tab.character_cell_size.replace(Some(SizeInPixels {
        height: 16,
        width: 8,
    }));
    let (cols, _) = content_size(&tab);
    let near_edge = format!("\x1b[1;{}H", cols * 2 - 3);
    let kitty = "\x1b_Ga=T,f=24,s=1,v=1,i=5,q=2,c=4,r=1;AAAA\x1b\\";
    let placeholder =
        "\x1b_Ga=T,U=1,f=24,s=1,v=1,i=5,q=2,c=2,r=1;AAAA\x1b\\\x1b[38;5;5m\u{10eeee}\u{305}\u{305}";
    let sixel = "\x1bPq#0;2;0;0;0#0~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~\x1b\\";
    for (image, delete) in [
        (kitty, "\x1b_Ga=d,d=I,i=5,q=2\x1b\\"),
        (placeholder, "\x1b_Ga=d,d=I,i=5,q=2\x1b\\"),
        (sixel, "\x1b[2J"),
    ] {
        let draw = |tab: &mut Tab, bytes: &str| {
            tab.handle_plugin_bytes(PLUGIN, CLIENT, bytes.as_bytes().to_vec())
                .unwrap();
            pass(tab, SIZE, None);
        };
        draw(&mut tab, &format!("{near_edge}{image}"));
        assert_eq!(grid_size(&tab, CLIENT), None, "{image:?}");
        draw(&mut tab, "\x1b[2;1Htext only");
        assert_eq!(grid_size(&tab, CLIENT), None, "{image:?}");
        draw(&mut tab, delete);
        assert_compact(&tab);
        draw(&mut tab, "\x1b[2;1Htext only");
        assert_compact(&tab);
    }
}

#[test]
fn compact_pane_clipped_by_the_window_is_normal() {
    let (mut tab, _receiver) = compact_tab();
    let pane = tab.get_pane_with_id(PANE).unwrap();
    let right = pane.get_content_x() + pane.get_content_columns();
    let bottom = pane.get_content_y() + pane.get_content_rows();
    for (cols, rows, compact) in [
        (right - 1, SIZE.rows, false),
        (right, SIZE.rows, true),
        (SIZE.cols, bottom - 1, false),
        // Only the bottom frame row is out of sight.
        (SIZE.cols, bottom, true),
    ] {
        pass(&mut tab, Size { cols, rows }, None);
        if compact {
            assert_compact(&tab);
        } else {
            assert_eq!(grid_size(&tab, CLIENT), None, "{cols}x{rows}");
        }
    }
}

#[test]
fn compact_pane_follows_layout_changes_of_the_same_pass() {
    let (mut tab, _receiver) = compact_tab();
    let before = grid_size(&tab, CLIENT).unwrap();
    let wider = Size {
        cols: 100,
        rows: 30,
    };
    tab.resize_whole_tab(wider).unwrap();
    // The resize itself leaves the grid alone: only the pass knows the client's window.
    assert_eq!(grid_size(&tab, CLIENT), Some(before));
    pass(&mut tab, wider, None);
    assert_compact(&tab);
    assert_ne!(grid_size(&tab, CLIENT), Some(before));
}

#[test]
fn compact_pane_survives_a_watcher_pass_with_its_inputs_only() {
    let (mut tab, _receiver) = compact_tab();
    let mut output = Output::default();
    output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs(SIZE))]), false);
    tab.render(&mut output, Some(CLIENT)).unwrap();
    assert_compact(&tab);
    assert!(output.take_resized_pane_grids().is_empty());
    let mut output = Output::default();
    tab.render(&mut output, Some(CLIENT)).unwrap();
    assert_normal(&mut tab, false);
}

#[test]
fn compact_pane_drag_keeps_its_grid_position_until_release() {
    let (mut tab, _receiver) = compact_tab();
    let (cols, rows) = grid_size(&tab, CLIENT).unwrap();
    tab.handle_plugin_bytes(
        PLUGIN,
        CLIENT,
        format!("\x1b[{rows};{}Hab界", cols - 3).into_bytes(),
    )
    .unwrap();
    tab.get_pane_with_id_mut(PANE)
        .unwrap()
        .plugin_control_mut()
        .unwrap()
        .set_mouse_selection_support(true);
    let pane = tab.get_pane_with_id(PANE).unwrap();
    let outer = Position::new(pane.get_content_y() as i32, pane.get_content_x() as u16);
    let at = |column: usize| Some((PANE, Position::new(rows as i32 - 1, column as u16)));
    for (event, column) in [
        (MouseEvent::new_left_press_event(outer), cols - 4),
        (MouseEvent::new_left_motion_event(outer), cols),
    ] {
        tab.handle_grid_mouse(&event, CLIENT, None, at(column), None)
            .unwrap();
    }
    let release = MouseEvent::new_left_release_event(outer);
    assert_eq!(tab.grid_gesture_pane(CLIENT, &release), Some(PANE));
    let pane = tab.get_pane_with_id(PANE).unwrap();
    assert_eq!(pane.get_selected_text(CLIENT).as_deref(), Some("ab界"));
    tab.handle_grid_mouse(&release, CLIENT, None, at(cols), None)
        .unwrap();
    assert_eq!(tab.grid_gesture_pane(CLIENT, &release), None);
}

#[test]
fn compact_pane_context_menu_reports_the_logical_cell() {
    let (mut tab, _receiver) = compact_tab();
    tab.update_context_menu_on_right_click(true);
    let (cols, rows) = grid_size(&tab, CLIENT).unwrap();
    let pane = tab.get_pane_with_id(PANE).unwrap();
    let outer = Position::new(
        pane.get_content_y() as i32 + 2,
        pane.get_content_x() as u16 + 3,
    );
    let press = MouseEvent::new_right_press_event(outer);
    let past_the_frame = Position::new(rows as i32 - 1, cols as u16 - 1);
    for (local, expected) in [
        (Some((PANE, past_the_frame)), (cols - 1, rows - 1)),
        // Without a cell of this pane's own grid, the frame's cell is the pane's.
        (None, (3, 2)),
        (Some((NEIGHBOUR, past_the_frame)), (3, 2)),
    ] {
        let effect = tab
            .handle_grid_mouse(&press, CLIENT, None, local, None)
            .unwrap();
        let menu = effect.open_context_menu.unwrap();
        assert_eq!(menu.pane_id, PANE);
        assert_eq!(menu.click_in_pane, expected, "{local:?}");
        // The menu is drawn on the frame, so its anchor stays in frame cells.
        assert_eq!(menu.click, (outer.column(), outer.line() as usize));
    }
}

/// The sizes the plugin host was told for `client` since the last call.
fn sizes_sent(
    receiver: &Receiver<(PluginInstruction, ErrorContext)>,
    client: ClientId,
) -> Vec<Option<(usize, usize)>> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::ResizeClient {
                plugin_id: PLUGIN,
                client_id,
                size,
            } if client_id == client => Some(size),
            _ => None,
        })
        .collect()
}

#[test]
fn compact_pane_tells_the_host_each_size_once() {
    let (mut tab, receiver) = compact_tab();
    let size = grid_size(&tab, CLIENT);
    assert_eq!(sizes_sent(&receiver, CLIENT), [size]);
    pass(&mut tab, SIZE, None);
    assert!(sizes_sent(&receiver, CLIENT).is_empty());
    let wider = Size {
        cols: 100,
        rows: 30,
    };
    tab.resize_whole_tab(wider).unwrap();
    pass(&mut tab, wider, None);
    let wide = grid_size(&tab, CLIENT);
    assert_ne!(wide, size);
    assert_eq!(sizes_sent(&receiver, CLIENT), [wide]);
    // The client goes to another tab, and comes back to the same size.
    tab.drain_single_client(CLIENT);
    tab.add_client(CLIENT, None).unwrap();
    pass(&mut tab, wider, None);
    assert_eq!(grid_size(&tab, CLIENT), wide);
    assert!(sizes_sent(&receiver, CLIENT).is_empty());
}

/// A detach forgets the panes' state first; a client that is still followed is only removed.
#[test]
fn compact_pane_leaving_client_withdraws_its_size_once() {
    for forget_first in [true, false] {
        let (mut tab, receiver) = compact_tab();
        tab.add_client(ClientId::new(2), None).unwrap();
        sizes_sent(&receiver, CLIENT);
        if forget_first {
            tab.remove_client_pane_state(CLIENT);
        }
        tab.remove_client(CLIENT);
        assert_eq!(sizes_sent(&receiver, CLIENT), [None], "{forget_first}");
    }
}

/// Cutouts are measured in frame columns, so a pane laid out in other columns would avoid the
/// wrong ones.
#[test]
fn compact_pane_under_a_notch_is_normal() {
    let (mut tab, _receiver) = create_new_tab_with_plugin_receiver(SIZE, ModeInfo::default());
    // A pane on the window's top row, without a frame above its content.
    tab.new_pane(
        PANE,
        None,
        None,
        false,
        true,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: Some(true),
        },
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.toggle_pane_fullscreen(PANE);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
    let pane = tab.get_pane_with_id(PANE).unwrap();
    assert_eq!(pane.get_content_y(), 0);
    let start = pane.get_content_x() + 2;
    let mode_info = ModeInfo {
        top_cutout: Some(yinz_types::data::CutoutColumns {
            start,
            end: start + 4,
            rows: 1,
        }),
        ..Default::default()
    };
    tab.change_mode_info(mode_info, CLIENT);
    assert!(tab.plugin_top_cutout(PLUGIN, CLIENT).is_some());
    pass(&mut tab, SIZE, None);
    assert_normal(&mut tab, true);
    tab.change_mode_info(ModeInfo::default(), CLIENT);
    pass(&mut tab, SIZE, None);
    assert_compact(&tab);
}

/// A plain bar would take the columns of a short hint from its tabs, so only the plugins that were
/// told a cutout get one, whatever else the client shows. A window reports its cutout after its
/// first frame, so a hint that is already on screen then is sent to them again.
#[test]
fn short_hint_goes_only_to_the_plugins_beside_a_cutout() {
    use crate::ui::hint_text::COMPACT_HINT_COLUMNS;
    use yinz_types::data::{CutoutColumns, Event};
    let (mut tab, receiver) = create_new_tab_with_plugin_receiver(SIZE, ModeInfo::default());
    tab.new_pane(
        PANE,
        None,
        None,
        false,
        true,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: Some(true),
        },
        Some(CLIENT),
        None,
    )
    .unwrap();
    // Each hint that was sent: to which plugin, and whether it has a short version.
    let sent = || -> Vec<(Option<PluginId>, bool)> {
        let updates = receiver.try_iter().filter_map(|(instruction, _)| {
            let PluginInstruction::Update(updates) = instruction else {
                return None;
            };
            Some(updates)
        });
        let hints = updates.flatten().filter_map(|(plugin, client, event)| {
            let Event::HintText(hint) = event else {
                return None;
            };
            assert_eq!(client, Some(CLIENT));
            let short = hint.keys().any(|columns| *columns <= COMPACT_HINT_COLUMNS);
            Some((plugin, short))
        });
        hints.collect()
    };
    let suspend = |tab: &mut Tab, suspended| {
        tab.focus_pane_with_id(NEIGHBOUR, false, false, CLIENT)
            .unwrap();
        tab.set_pane_suspended(NEIGHBOUR, suspended).unwrap();
    };
    tab.sync_top_cutouts(CLIENT, (0, 0)).unwrap();
    sent();
    suspend(&mut tab, true);
    assert_eq!(sent(), [(None, false)], "without a cutout");
    suspend(&mut tab, false);
    assert_eq!(sent(), [(None, false)], "no hint is left");

    let pane = tab.get_pane_with_id(PANE).unwrap();
    let (start, row) = (pane.get_content_x() + 2, pane.get_content_y());
    for (rows, expected) in [
        // The hint for all plugins comes first, so that the other one replaces it.
        (row + 1, vec![(None, false), (Some(PLUGIN), true)]),
        // The cutout ends above the plugin.
        (row, vec![(None, false)]),
    ] {
        let mode_info = ModeInfo {
            top_cutout: Some(CutoutColumns {
                start,
                end: start + 4,
                rows,
            }),
            ..Default::default()
        };
        tab.change_mode_info(mode_info, CLIENT);
        tab.sync_top_cutouts(CLIENT, (0, 0)).unwrap();
        assert_eq!(tab.plugin_top_cutout(PLUGIN, CLIENT).is_some(), rows > row);
        assert_eq!(sent(), [], "there is no hint to show");
        suspend(&mut tab, true);
        assert_eq!(sent(), expected, "{rows} rows");
        suspend(&mut tab, false);
        assert_eq!(sent(), [(None, false)], "no hint is left");
    }

    let cutout = |start, rows| CutoutColumns {
        start,
        end: start + 4,
        rows,
    };
    let report = |tab: &mut Tab, top_cutout| {
        let mode_info = ModeInfo {
            top_cutout,
            ..Default::default()
        };
        tab.change_mode_info(mode_info, CLIENT);
        tab.sync_top_cutouts(CLIENT, (0, 0)).unwrap();
        pass(tab, SIZE, None);
    };
    report(&mut tab, None);
    suspend(&mut tab, true);
    sent();
    for (top_cutout, expected, what) in [
        (Some(cutout(start, row)), vec![], "it ends above the plugin"),
        (
            Some(cutout(start, row + 1)),
            vec![(Some(PLUGIN), true)],
            "the plugin has only the plain versions",
        ),
        (Some(cutout(start, row + 1)), vec![], "nothing changed"),
        (Some(cutout(start + 1, row + 1)), vec![], "it only moved"),
        (None, vec![], "the plugin has the plain versions too"),
        (
            Some(cutout(start, row + 1)),
            vec![(Some(PLUGIN), true)],
            "a plugin drops the short version with its cutout",
        ),
    ] {
        report(&mut tab, top_cutout);
        assert_eq!(sent(), expected, "{what}");
    }
    // A bar that subscribes late is sent everything.
    tab.clear_hint_text_cache();
    pass(&mut tab, SIZE, None);
    assert_eq!(sent(), [(None, false), (Some(PLUGIN), true)]);
}

/// The builtin tab bar lays its tabs out around a notch in its own cells, if the window places
/// its rows there.
#[test]
fn compact_tab_bar_under_a_notch_is_told_the_cutout_in_its_own_cells() {
    use yinz_types::data::{CutoutColumns, Event};
    use yinz_types::geometry::SplitSize;
    use yinz_types::input::layout::Run;
    const DENSITY: PaneMetrics = PaneMetrics {
        epoch: 1,
        revision: 1,
        normal: (10, 20),
        scaled: ScaledCells::compact((8, 16)),
    };
    let (mut tab, receiver) = create_new_tab_with_plugin_receiver(SIZE, ModeInfo::default());
    let bar = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:tab-bar",
        &None,
        None,
        None,
    )
    .unwrap();
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                split_size: Some(SplitSize::Fixed(1)),
                borderless: Some(true),
                run: Some(Run::Plugin(bar.clone())),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    tab.override_layout(
        layout,
        vec![],
        None,
        None,
        vec![],
        vec![],
        HashMap::from([(bar, vec![PLUGIN])]),
        true,
        true,
        CLIENT,
        None,
    )
    .unwrap();
    let draw_at = |tab: &mut Tab, places_rows: bool, scale: TextScale| {
        let mut inputs = inputs(SIZE);
        inputs.metrics = DENSITY;
        inputs.metrics.scaled = ScaledCells::measure(|scale| match scale {
            TextScale::COMPACT => (8, 16),
            _ => (scale.percent() / 10, scale.percent() / 5),
        });
        inputs.scales = HashMap::from([(PANE, scale)]);
        if places_rows {
            inputs.bars.insert(PANE);
        }
        let mut output = Output::default();
        output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs)]), true);
        tab.sync_top_cutouts(CLIENT, (0, 0)).unwrap();
        tab.set_force_render();
        tab.render(&mut output, None).unwrap();
    };
    let draw = |tab: &mut Tab, places_rows| draw_at(tab, places_rows, TextScale::COMPACT);
    let told = || {
        let updates = receiver.try_iter().filter_map(|(instruction, _)| {
            let PluginInstruction::Update(updates) = instruction else {
                return None;
            };
            Some(updates)
        });
        let cutouts = updates.flatten().filter_map(|(plugin, _, event)| {
            let Event::ModeUpdate(mode) = event else {
                return None;
            };
            (plugin == Some(PLUGIN)).then_some(mode.top_cutout)
        });
        cutouts.collect::<Vec<_>>()
    };
    draw(&mut tab, true);
    assert_eq!(grid_size(&tab, CLIENT), Some((100, 1)));
    told();

    let cutout = |start, end, rows| CutoutColumns { start, end, rows };
    let mode_info = ModeInfo {
        top_cutout: Some(cutout(33, 47, 2)),
        ..Default::default()
    };
    tab.change_mode_info(mode_info, CLIENT);
    draw(&mut tab, true);
    assert_eq!(content_size(&tab), (80, 2));
    assert_eq!(grid_size(&tab, CLIENT), Some((100, 2)));
    // 33 * 10 / 8 = 41.25 and 47 * 10 / 8 = 58.75.
    let own = Some(cutout(41, 59, 2));
    assert_eq!(tab.plugin_top_cutout(PLUGIN, CLIENT), own);
    assert_eq!(told().last(), Some(&own));
    draw(&mut tab, true);
    assert_eq!(told(), [], "it is told once");

    // A window that does not place the rows keeps the bar in the frame's cells there.
    draw(&mut tab, false);
    assert_eq!(grid_size(&tab, CLIENT), None);
    assert_eq!(told().last(), Some(&Some(cutout(33, 47, 2))));
    draw(&mut tab, true);
    assert_eq!(told().last(), Some(&own));

    // Rows of a tall bar without a notch have no columns in either size of cells.
    let tall = Some(CutoutColumns::tall(3));
    let mode_info = ModeInfo {
        top_cutout: tall,
        ..Default::default()
    };
    tab.change_mode_info(mode_info, CLIENT);
    draw(&mut tab, true);
    assert_eq!(content_size(&tab), (80, 3));
    assert_eq!(grid_size(&tab, CLIENT), Some((100, 3)));
    assert_eq!(told().last(), Some(&tall));
    let mode_info = ModeInfo {
        top_cutout: Some(cutout(33, 47, 2)),
        ..Default::default()
    };
    tab.change_mode_info(mode_info, CLIENT);

    // The window makes room beside the notch for compact letters alone.
    let half = TextScale::from_percent(50).unwrap();
    draw_at(&mut tab, true, half);
    assert_eq!(grid_size(&tab, CLIENT), None);
    assert_eq!(told().last(), Some(&Some(cutout(33, 47, 2))));
    tab.change_mode_info(ModeInfo::default(), CLIENT);
    draw_at(&mut tab, true, half);
    assert_eq!(grid_size(&tab, CLIENT), Some((160, 2)));
}
