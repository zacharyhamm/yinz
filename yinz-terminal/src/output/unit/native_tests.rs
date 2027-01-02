use super::super::native::ShiftLinks;
use super::super::*;
use yinz_types::structured_render::{
    decode, ButtonCell, WireCell, WireColor, ATTR_BOLD, ATTR_THEME_BACKGROUND,
};

fn set_image_pane(output: &mut Output, client: ClientId, pane: PaneId, cols: u16, rows: u16) {
    use yinz_types::structured_render::{GeometryRecord, PaneRect};
    output.set_native_geometry(
        client,
        GeometryRecord {
            panes: vec![PaneRect {
                cols,
                rows,
                ..Default::default()
            }],
        },
        vec![NativePaneScroll {
            header_rows: 0,
            pane,
            supervisor: None,
            state: None,
        }],
    );
}

#[test]
fn native_palette_overrides_apply_to_all_cell_colors() {
    use crate::panes::terminal_character::NamedColor;

    let replacement = AnsiCode::RgbCode((10, 20, 30));
    let mut palette = [None; 256];
    for index in [1, 9, 42] {
        palette[index] = Some(replacement);
    }
    let cases = [
        (
            Some(AnsiCode::NamedColor(NamedColor::Red)),
            WireColor::Named(1),
            true,
        ),
        (
            Some(AnsiCode::NamedColor(NamedColor::BrightRed)),
            WireColor::Named(9),
            true,
        ),
        (Some(AnsiCode::ColorIndex(42)), WireColor::Indexed(42), true),
        (
            Some(AnsiCode::NamedColor(NamedColor::Green)),
            WireColor::Named(2),
            false,
        ),
        (
            Some(AnsiCode::ColorIndex(43)),
            WireColor::Indexed(43),
            false,
        ),
        (
            Some(AnsiCode::RgbCode((1, 2, 3))),
            WireColor::Rgb(1, 2, 3),
            false,
        ),
        (Some(AnsiCode::Reset), WireColor::Default, false),
        (None, WireColor::Default, false),
    ];
    for changed_colors in [None, Some(palette)] {
        let client = ClientId::new(1);
        let mut output = Output::default();
        let characters = cases
            .iter()
            .map(|(color, _, _)| {
                TerminalCharacter::new_styled(
                    'x',
                    CharacterStyles {
                        foreground: *color,
                        background: *color,
                        underline_color: *color,
                        ..DEFAULT_STYLES
                    }
                    .into(),
                )
            })
            .collect();
        let mut chunk = CharacterChunk::new(characters, 0, 0);
        chunk.add_changed_colors(changed_colors);
        output.client_character_chunks.insert(client, vec![chunk]);
        let mut states = HashMap::from([(client, NativeRenderState::default())]);
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        let (_, cells) = frame.rows().next().unwrap();
        assert_eq!(cells.len(), cases.len());
        for (cell, (color, original, overridden)) in cells.iter().zip(cases) {
            let expected = if changed_colors.is_some() && overridden {
                WireColor::Rgb(10, 20, 30)
            } else {
                original
            };
            for actual in [cell.fg, cell.bg, cell.underline_color] {
                assert_eq!(WireColor::unpack(actual), expected, "color {color:?}");
            }
        }
    }
}

#[test]
fn native_cells_mark_only_a_theme_default_background() {
    let theme = AnsiCode::RgbCode((30, 20, 40));
    let styled = |background, reverse| {
        CharacterStyles {
            background,
            reverse,
            ..DEFAULT_STYLES
        }
        .into()
    };
    let characters = || {
        vec![
            TerminalCharacter::new('a'),
            TerminalCharacter::new_styled('b', styled(Some(theme), None)),
            TerminalCharacter::new_styled('c', styled(None, Some(AnsiCode::On))),
            TerminalCharacter::new('d'),
            TerminalCharacter::new_styled('e', styled(Some(AnsiCode::Reset), None)),
            TerminalCharacter::new('界'),
        ]
    };
    let mut selection = Selection::default();
    selection.set_start_and_end_positions(
        yinz_types::position::Position::new(0, 3),
        yinz_types::position::Position::new(0, 4),
    );
    let highlight = HighlightSelection {
        selection,
        bg: Some(AnsiCode::RgbCode((1, 2, 3))),
        fg: None,
        bold: false,
        italic: false,
        underline: false,
        layer: HighlightLayer::Hint,
    };
    // A session theme supplies the pane default; a pane-specific default does not.
    for theme_background in [true, false] {
        let client = ClientId::new(1);
        let mut output = Output::default();
        let mut chunk = CharacterChunk::new(characters(), 0, 0);
        chunk.add_pane_defaults(None, Some(theme));
        chunk.theme_background = theme_background;
        chunk.add_selection_and_colors(highlight, 0, 0);
        output.client_character_chunks.insert(client, vec![chunk]);
        let mut states = HashMap::from([(client, NativeRenderState::default())]);
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        let (_, cells) = frame.rows().next().unwrap();
        let marked: Vec<bool> = cells
            .iter()
            .map(|cell| cell.has(ATTR_THEME_BACKGROUND))
            .collect();
        let expected = if theme_background {
            // default, explicit, reverse, selected, reset, wide head and tail
            vec![true, false, false, false, true, true, true]
        } else {
            vec![false; 7]
        };
        assert_eq!(marked, expected, "theme_background {theme_background}");
        for (col, cell) in cells.iter().enumerate() {
            let bg = if col == 3 {
                WireColor::Rgb(1, 2, 3)
            } else {
                WireColor::Rgb(30, 20, 40)
            };
            assert_eq!(WireColor::unpack(cell.bg), bg, "column {col}");
        }
    }

    // Without a pane default the background stays the wire default, unmarked.
    let client = ClientId::new(1);
    let mut output = Output::default();
    let mut chunk = CharacterChunk::new(vec![TerminalCharacter::new('a')], 0, 0);
    chunk.theme_background = true;
    output.client_character_chunks.insert(client, vec![chunk]);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let (_, cells) = frame.rows().next().unwrap();
    assert!(cells[0].has_default_background());
    assert!(!cells[0].has(ATTR_THEME_BACKGROUND));
}

#[test]
fn native_shared_theme_styles_respect_selection_columns_and_wide_cells() {
    use yinz_types::agent::theme::*;
    use yinz_types::position::Position;

    let snapshot = AgentThemeSnapshot {
        availability: Availability::Available,
        definitions: vec![Definition {
            token: "background".into(),
            channel: Channel::Background,
            color: SourceColor::Index(42),
            pair: None,
            target: Some(Role::Background.into()),
        }],
        ..AgentThemeSnapshot::pending("codex")
    };
    let button = ButtonCell::default();
    let styles: RcCharacterStyles = CharacterStyles {
        background: Some(AnsiCode::ColorIndex(42)),
        bold: Some(AnsiCode::On),
        button: Some(button),
        ..DEFAULT_STYLES
    }
    .into();
    let cells = "a界bc"
        .chars()
        .map(|ch| TerminalCharacter::new_styled(ch, styles.clone()))
        .collect();
    let mut chunk = CharacterChunk::new(cells, 0, 0);
    chunk.agent_theme = Some(Rc::new(crate::agent_theme::SourcePalette::new(
        Some(snapshot),
        Default::default(),
    )));
    // The cut wide cell takes only the shared background and button.
    let (clipped, text) = native_chunk(chunk.clone(), Size { cols: 2, rows: 1 });
    assert_eq!(text, ["a", " "]);
    assert!(clipped[0].has(ATTR_BOLD));
    assert_eq!(clipped[1].bg, clipped[0].bg);
    assert_eq!(clipped[1].attrs, ATTR_THEME_BACKGROUND | button.attrs());

    for end in [3, 4] {
        let mut selection = Selection::default();
        selection.set_start_and_end_positions(Position::new(0, 3), Position::new(0, end));
        chunk.selection_and_colors = vec![HighlightSelection {
            selection,
            bg: Some(AnsiCode::RgbCode((1, 2, 3))),
            fg: None,
            bold: false,
            italic: false,
            underline: false,
            layer: HighlightLayer::Hint,
        }];
        let (row, text) = native_chunk(chunk.clone(), WIDE);
        assert_eq!(text, ["a", "界", " ", "b", "c"]);
        for (column, cell) in row.iter().enumerate() {
            let selected = end == 4 && column == 3;
            assert_eq!(cell.has(ATTR_THEME_BACKGROUND), !selected);
            if selected {
                assert_eq!(WireColor::unpack(cell.bg), WireColor::Rgb(1, 2, 3));
            } else {
                assert_eq!(cell.bg, row[0].bg);
            }
        }
    }
}

#[test]
fn native_and_ansi_clients_receive_the_same_composed_cells() {
    let native = ClientId::new(1);
    let ansi = ClientId::new(2);
    let mut output = Output::default();
    output.add_clients(
        &HashSet::from([native, ansi]),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    let styles = CharacterStyles {
        foreground: Some(AnsiCode::RgbCode((10, 20, 30))),
        bold: Some(AnsiCode::On),
        ..DEFAULT_STYLES
    };
    let characters = vec![
        TerminalCharacter::new_styled('界', styles.into()),
        TerminalCharacter::new('!'),
    ];
    output
        .add_character_chunks_to_multiple_clients(
            vec![CharacterChunk::new(characters, 1, 2)],
            [native, ansi].into_iter(),
            None,
        )
        .unwrap();
    output.add_post_vte_instruction_to_client(native, "\x1b[3;2H\x1b[?25h");
    let mut states = HashMap::from([(native, NativeRenderState::default())]);
    let frames = output.serialize_native(
        &mut states,
        &HashMap::from([(native, Size { cols: 8, rows: 4 })]),
        &HashMap::new(),
    );
    let frame = decode(&frames[&native]).unwrap();
    assert!(frame.header().full_repaint());
    let rows: Vec<_> = frame.rows().collect();
    assert_eq!((rows[0].0.x0, rows[0].0.y), (1, 2));
    assert_eq!(rows[0].1.len(), 3);
    assert_eq!(rows[0].1[0].character(), '界');
    assert_eq!(rows[0].1[0].width, 2);
    assert!(rows[0].1[0].has(ATTR_BOLD));
    assert_eq!(
        WireColor::unpack(rows[0].1[0].fg),
        WireColor::Rgb(10, 20, 30)
    );
    assert!(frame.header().cursor_visible);
    let ansi_output = output.serialize().unwrap();
    assert!(!ansi_output.contains_key(&native));
    assert!(ansi_output[&ansi].contains('界'));
}

#[test]
fn native_delta_sequence_and_resize_require_a_repaint() {
    let client = ClientId::new(1);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    for (sequence, cols, full) in [(1, 8, true), (2, 8, false), (3, 10, true)] {
        let mut output = Output::default();
        output.add_pre_vte_instruction_to_client(client, "");
        let frames = output.serialize_native(
            &mut states,
            &HashMap::from([(client, Size { cols, rows: 4 })]),
            &HashMap::new(),
        );
        let frame = decode(&frames[&client]).unwrap();
        assert_eq!(frame.header().seq, sequence);
        assert_eq!(frame.header().full_repaint(), full);
    }
}

#[test]
fn native_graphics_transmit_pixels_and_remove_stale_placements() {
    use super::output_tests::{create_test_kitty_parts, kitty_chunk, store_test_kitty_image};
    use yinz_types::structured_render::GraphicsRecord;
    let client = ClientId::new(1);
    let parts = create_test_kitty_parts();
    let image = store_test_kitty_image(&parts.0, 30, 40);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let sizes = HashMap::from([(client, Size { cols: 80, rows: 24 })]);
    for step in 0..4 {
        let present = step != 3;
        let presentation = Presentation {
            terminal: sizes[&client],
            content: Size {
                cols: if step < 2 { 60 } else { 70 },
                rows: 20,
            },
            background: yinz_types::data::PaletteColor::EightBit(0),
        };
        let (dx, dy) = presentation.offset();
        let mut output = Output {
            kitty_image_store: parts.0.clone(),
            kitty_host_state: parts.2.clone(),
            ..Default::default()
        };
        output.add_clients(
            &HashSet::from([client]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
        *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 10,
            height: 20,
        });
        set_image_pane(
            &mut output,
            client,
            pane,
            presentation.content.cols as u16,
            presentation.content.rows as u16,
        );
        output.add_kitty_image_chunks_to_client(
            client,
            pane,
            if present {
                vec![kitty_chunk(image, 1, 2, 3)]
            } else {
                vec![]
            },
            None,
        );
        let frames = output.serialize_native(
            &mut states,
            &sizes,
            &HashMap::from([(client, presentation)]),
        );
        let frame = decode(&frames[&client]).unwrap();
        let records = frame.graphics();
        if step == 1 {
            assert!(
                records.is_empty(),
                "unchanged placements need no delta record"
            );
        } else if present {
            assert!(records.iter().any(|record| matches!(record, GraphicsRecord::Residency { width:30,height:40,data,.. } if data.len()==30*40*4)));
            assert!(records.iter().any(|record| matches!(
                record,
                GraphicsRecord::Placement {
                    cell_x,
                    cell_y,
                    ..
                } if *cell_x == 2 + dx as u32 && *cell_y == 3 + dy as u32
            )));
        } else {
            assert!(records
                .iter()
                .any(|record| matches!(record, GraphicsRecord::DeletePlacement { .. })));
        }
    }
}

#[test]
fn native_presentation_centers_cells_cursor_geometry_and_repaints_gutters() {
    use yinz_types::{
        data::PaletteColor,
        structured_render::{GeometryRecord, PaneRect},
    };
    let client = ClientId::new(1);
    let size = Size { cols: 13, rows: 9 };
    let mut presentations = HashMap::from([(
        client,
        Presentation {
            terminal: size,
            content: Size { cols: 8, rows: 4 },
            background: PaletteColor::Rgb((12, 34, 56)),
        },
    )]);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    for step in 0..3 {
        if step == 2 {
            presentations.get_mut(&client).unwrap().content = size;
        }
        let (dx, dy) = presentations[&client].offset();
        let mut output = Output::default();
        output.add_clients(
            &HashSet::from([client]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        output
            .add_character_chunks_to_multiple_clients(
                vec![CharacterChunk::new(
                    vec![TerminalCharacter::new('界')],
                    1,
                    2,
                )],
                [client].into_iter(),
                None,
            )
            .unwrap();
        if step != 1 {
            output.add_post_vte_instruction_to_client(client, "\x1b[3;2H\x1b[?25h");
        }
        output.set_native_geometry(
            client,
            GeometryRecord {
                panes: vec![PaneRect {
                    x: 1,
                    y: 2,
                    cols: 3,
                    rows: 2,
                    ..Default::default()
                }],
            },
            Vec::new(),
        );
        let frames = output.serialize_native(
            &mut states,
            &HashMap::from([(client, size)]),
            &presentations,
        );
        let frame = decode(&frames[&client]).unwrap();
        assert_eq!((frame.header().cols, frame.header().rows), (13, 9));
        assert_eq!(
            (frame.header().cursor_x, frame.header().cursor_y),
            ((1 + dx) as u16, (2 + dy) as u16)
        );
        assert_eq!(frame.header().full_repaint(), step != 1);
        let geometry = frame.geometry().unwrap();
        assert_eq!(
            (geometry.panes[0].x, geometry.panes[0].y),
            ((1 + dx) as u16, (2 + dy) as u16)
        );
        let rows: Vec<_> = frame.rows().collect();
        let text = rows
            .iter()
            .find(|(_, cells)| cells.iter().any(|cell| cell.character() == '界'))
            .unwrap();
        assert_eq!((text.0.x0, text.0.y), ((1 + dx) as u16, (2 + dy) as u16));
        assert_eq!(text.1.len(), 2);
        if step == 0 {
            let gutter = rows.iter().find(|(row, _)| row.y == 0).unwrap();
            assert_eq!(gutter.1.len(), size.cols);
            assert!(gutter
                .1
                .iter()
                .all(|cell| WireColor::unpack(cell.bg) == WireColor::Rgb(12, 34, 56)));
        } else {
            assert_eq!(rows.len(), 1);
        }
    }
}

#[test]
fn native_sixel_origin_uses_presentation_offset() {
    use crate::panes::sixel::SixelGrid;
    use yinz_types::structured_render::GraphicsRecord;
    let client = ClientId::new(1);
    let mut output = Output::default();
    *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 10,
        height: 20,
    });
    let mut grid = SixelGrid::new(
        output.character_cell_size.clone(),
        output.sixel_image_store.clone(),
    );
    grid.start_image(None, vec![], vec![]);
    grid.handle_byte(b'~');
    assert!(grid.end_image(0, 0).is_some());
    let image = grid.image_coordinates().next().unwrap().0;
    output.add_clients(
        &HashSet::from([client]),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    set_image_pane(&mut output, client, pane, 10, 4);
    output.add_sixel_image_chunks_to_client(
        client,
        pane,
        vec![SixelImageChunk {
            drawn_size: None,
            cell_x: 1,
            cell_y: 2,
            sixel_image_pixel_x: 0,
            sixel_image_pixel_y: 0,
            sixel_image_pixel_width: 1,
            sixel_image_pixel_height: 6,
            sixel_image_id: image,
        }],
        None,
    );
    let size = Size { cols: 20, rows: 10 };
    // The scene is composed under the followed client's identity. Each watcher
    // has its own terminal and can give the opposite answer to the same probe.
    let watcher = ClientId::new(9);
    for supports in [true, false] {
        output
            .sixel_host_capabilities
            .borrow_mut()
            .extend([(client, !supports), (watcher, supports)]);
        let watched = output
            .clone()
            .serialize_for_watcher(Some(size), Some(watcher))
            .unwrap();
        let ansi = watched.get(&client).map(String::as_str).unwrap_or("");
        assert_eq!(ansi.contains("\x1bP"), supports);
    }
    let frames = output.serialize_native(
        &mut HashMap::from([(client, NativeRenderState::default())]),
        &HashMap::from([(client, size)]),
        &HashMap::from([(
            client,
            Presentation {
                terminal: size,
                content: Size { cols: 10, rows: 4 },
                background: yinz_types::data::PaletteColor::EightBit(0),
            },
        )]),
    );
    let frame = decode(&frames[&client]).unwrap();
    assert!(frame.graphics().iter().any(|record| matches!(record,
        GraphicsRecord::SixelChunk { cell_x: 6, cell_y: 5, payload, .. } if !payload.is_empty())));
}

#[test]
fn native_cursor_requests_preserve_default_and_explicit_styles() {
    use yinz_types::structured_render::*;
    let client = ClientId::new(1);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    for (request, expected) in [
        ("0", CURSOR_SHAPE_DEFAULT),
        ("1", CURSOR_SHAPE_BLOCK | CURSOR_BLINKING),
        ("2", CURSOR_SHAPE_BLOCK),
        ("3", CURSOR_SHAPE_UNDERLINE | CURSOR_BLINKING),
        ("4", CURSOR_SHAPE_UNDERLINE),
        ("5", CURSOR_SHAPE_BEAM | CURSOR_BLINKING),
        ("6", CURSOR_SHAPE_BEAM),
        ("", CURSOR_SHAPE_DEFAULT),
    ] {
        let mut output = Output::default();
        output.client_character_chunks.insert(client, vec![]);
        output.add_post_vte_instruction_to_client(client, &format!("\x1b[{request} q"));
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        assert_eq!(
            decode(&frames[&client]).unwrap().header().cursor_shape,
            expected,
            "style {request}"
        );
    }
}

/// A receiver's view of hyperlinks, as the native consumer keeps it: the table merged from each
/// frame's entries and cleared only by a full repaint, and the ID each cell shows. Tests resolve
/// URIs through it rather than reading a frame's entries, so a missed fresh entry fails them.
struct LinkConsumer {
    cols: usize,
    links: HashMap<u8, String>,
    cells: Vec<u8>,
}

impl LinkConsumer {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            links: HashMap::new(),
            cells: vec![0; cols * rows],
        }
    }

    /// Apply a frame; returns how many link entries it carried.
    fn apply(&mut self, bytes: &[u8]) -> usize {
        let frame = decode(bytes).unwrap();
        if frame.header().full_repaint() {
            self.links.clear();
        }
        if frame.header().full_repaint() || frame.header().clear() {
            self.cells.fill(0);
        }
        for entry in frame.shifts().entries {
            let mut moved = std::mem::take(&mut self.cells);
            entry.apply_links(&mut moved, self.cols);
            self.cells = moved;
        }
        let entries = frame.links().entries;
        let carried = entries.len();
        for entry in entries {
            self.links.insert(entry.id, entry.uri);
        }
        for (record, cells) in frame.rows() {
            let start = record.y as usize * self.cols + record.x0 as usize;
            for (offset, cell) in cells.iter().enumerate() {
                self.cells[start + offset] = cell.link;
            }
        }
        carried
    }

    fn uri_at(&self, x: usize, y: usize) -> Option<&str> {
        let id = self.cells[y * self.cols + x];
        (id != 0).then(|| {
            self.links
                .get(&id)
                .unwrap_or_else(|| panic!("cell ({x}, {y}) shows ID {id} with no entry"))
                .as_str()
        })
    }
}

#[test]
fn native_hyperlink_ids_are_reclaimed_on_full_repaint_and_deltas_carry_only_fresh_entries() {
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let mut consumer = LinkConsumer::new(120, 40);
    let mut last_anchor = None;
    // Each repaint starts a new table, even after more than 255 lifetime URIs.
    for index in 0..300 {
        let uri = format!("https://example.com/{index}");
        let anchor = handler.borrow_mut().link_to_detected_url(uri.clone());
        last_anchor = Some(anchor);
        let character = TerminalCharacter::new_styled(
            'x',
            CharacterStyles {
                link_anchor: Some(anchor),
                ..DEFAULT_STYLES
            }
            .into(),
        );
        output
            .client_character_chunks
            .insert(client, vec![CharacterChunk::new(vec![character], 0, 0)]);
        output.mark_host_display_cleared_for_client(client);
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.header().full_repaint());
        assert_eq!(frame.rows().next().unwrap().1[0].link, 1);
        assert_eq!(consumer.apply(&frames[&client]), 1);
        assert_eq!(consumer.uri_at(0, 0), Some(uri.as_str()));
    }
    let new_anchor = handler
        .borrow_mut()
        .link_to_detected_url("https://example.com/new".into());
    // A new identity sends its entry once; a known one sends nothing.
    for (anchor, expected_id, carried) in [(new_anchor, 2, 1), (last_anchor.unwrap(), 1, 0)] {
        let character = TerminalCharacter::new_styled(
            'y',
            CharacterStyles {
                link_anchor: Some(anchor),
                ..DEFAULT_STYLES
            }
            .into(),
        );
        output
            .client_character_chunks
            .insert(client, vec![CharacterChunk::new(vec![character], 1, 0)]);
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert!(!frame.header().full_repaint());
        assert_eq!(frame.rows().next().unwrap().1[0].link, expected_id);
        assert_eq!(consumer.apply(&frames[&client]), carried);
        assert_eq!(consumer.uri_at(0, 0), Some("https://example.com/299"));
    }
    assert_eq!(consumer.uri_at(1, 0), Some("https://example.com/299"));
    // A delta with no links carries no link record at all.
    output.client_character_chunks.insert(
        client,
        vec![CharacterChunk::new(vec![TerminalCharacter::new('z')], 5, 0)],
    );
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    assert_eq!(consumer.apply(&frames[&client]), 0);
}

#[test]
fn native_hyperlinks_are_bounded_before_assigning_ids() {
    use yinz_types::structured_render::MAX_LINK_URI_LEN;
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let maximum = "a".repeat(MAX_LINK_URI_LEN);
    let uris = [
        "a".repeat(MAX_LINK_URI_LEN + 1),
        "界".to_owned() + &"a".repeat(MAX_LINK_URI_LEN - 1),
        maximum.clone(),
        "https://example.com".to_owned(),
    ];
    let characters = uris
        .iter()
        .map(|uri| {
            let anchor = handler.borrow_mut().link_to_detected_url(uri.clone());
            TerminalCharacter::new_styled(
                'x',
                CharacterStyles {
                    link_anchor: Some(anchor),
                    ..DEFAULT_STYLES
                }
                .into(),
            )
        })
        .collect();
    output
        .client_character_chunks
        .insert(client, vec![CharacterChunk::new(characters, 0, 0)]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let cells = frame.rows().next().unwrap().1;
    assert_eq!(
        cells.iter().map(|cell| cell.link).collect::<Vec<_>>(),
        [0, 0, 1, 2]
    );
    assert!(cells.iter().all(|cell| cell.ch == 'x' as u32));
    assert_eq!(
        frame
            .links()
            .entries
            .iter()
            .map(|entry| entry.uri.as_str())
            .collect::<Vec<_>>(),
        [maximum.as_str(), "https://example.com"]
    );
}

fn linked_character(handler: &mut LinkHandler, uri: &str, ch: char) -> TerminalCharacter {
    let anchor = handler.link_to_detected_url(uri.to_owned());
    TerminalCharacter::new_styled(
        ch,
        CharacterStyles {
            link_anchor: Some(anchor),
            ..DEFAULT_STYLES
        }
        .into(),
    )
}

#[test]
fn native_hyperlinks_reuse_ids_after_delta_replacements() {
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let mut consumer = LinkConsumer::new(120, 40);
    let retained = linked_character(&mut handler.borrow_mut(), "retained", 'r');
    output
        .client_character_chunks
        .insert(client, vec![CharacterChunk::new(vec![retained], 1, 0)]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    consumer.apply(&frames[&client]);
    for index in 0..520 {
        let uri = format!("https://example.com/{index}");
        let character = linked_character(&mut handler.borrow_mut(), &uri, 'x');
        output
            .client_character_chunks
            .insert(client, vec![CharacterChunk::new(vec![character], 0, 0)]);
        let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert!(!frame.header().clear());
        assert_ne!(frame.rows().next().unwrap().1[0].link, 0);
        // Only the new or retargeted ID travels, never the whole table.
        assert_eq!(consumer.apply(&frames[&client]), 1);
        assert_eq!(consumer.uri_at(0, 0), Some(uri.as_str()));
        assert_eq!(consumer.uri_at(1, 0), Some("retained"));
    }
}

#[test]
fn native_hyperlink_capacity_tracks_wide_cells_and_plain_overwrites() {
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let sizes = HashMap::from([(client, Size { cols: 258, rows: 1 })]);
    let mut consumer = LinkConsumer::new(258, 1);
    let mut characters = vec![linked_character(&mut handler.borrow_mut(), "wide", '界')];
    for index in 1..255 {
        characters.push(linked_character(
            &mut handler.borrow_mut(),
            &format!("link/{index}"),
            'x',
        ));
    }
    output
        .client_character_chunks
        .insert(client, vec![CharacterChunk::new(characters, 0, 0)]);
    let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
    consumer.apply(&frames[&client]);
    // Replacing only the leading cell must leave the continuation's ID reserved.
    for (col, expected) in [(0, None), (1, Some("new"))] {
        let new = linked_character(&mut handler.borrow_mut(), "new", 'n');
        output.client_character_chunks.insert(
            client,
            vec![
                CharacterChunk::new(vec![new], 256, 0),
                CharacterChunk::new(vec![TerminalCharacter::new(' ')], col, 0),
            ],
        );
        let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
        consumer.apply(&frames[&client]);
        assert_eq!(consumer.uri_at(256, 0), expected);
        if expected.is_none() {
            assert_eq!(consumer.uri_at(1, 0), Some("wide"));
        }
        assert_eq!(consumer.uri_at(255, 0), Some("link/254"));
    }
    // A clipped wide character cannot allocate another ID in the full table. Its visible
    // column is blanked without a link.
    let clipped = linked_character(&mut handler.borrow_mut(), "clipped", '界');
    let new = linked_character(&mut handler.borrow_mut(), "overflow", 'o');
    output.client_character_chunks.insert(
        client,
        vec![
            CharacterChunk::new(vec![clipped], 257, 0),
            CharacterChunk::new(vec![new], 257, 0),
        ],
    );
    let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let (_, fill) = frame.rows().next().unwrap();
    assert_eq!((fill.len(), fill[0].ch, fill[0].link), (1, ' ' as u32, 0));
    assert_eq!(frame.rows().last().unwrap().1[0].link, 0);
    consumer.apply(&frames[&client]);
    assert_eq!(consumer.uri_at(257, 0), None);
    assert_eq!(consumer.uri_at(256, 0), Some("new"));
}

#[test]
fn native_hyperlink_reuse_pins_all_rows_emitted_in_the_frame() {
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let chunks = (0..256)
        .map(|index| {
            CharacterChunk::new(
                vec![linked_character(
                    &mut handler.borrow_mut(),
                    &format!("link/{index}"),
                    'x',
                )],
                0,
                0,
            )
        })
        .collect();
    output.client_character_chunks.insert(client, chunks);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let mut consumer = LinkConsumer::new(120, 40);
    consumer.apply(&frames[&client]);
    for (index, (_, cells)) in frame.rows().enumerate() {
        if index == 255 {
            assert_eq!(cells[0].link, 0);
        } else {
            // Every row's ID still names its own URI after the frame: reuse never retargets
            // an ID a row earlier in the same frame emitted.
            let uri = format!("link/{index}");
            assert_eq!(consumer.links.get(&cells[0].link), Some(&uri));
        }
    }
    let new = linked_character(&mut handler.borrow_mut(), "next", 'n');
    output
        .client_character_chunks
        .insert(client, vec![CharacterChunk::new(vec![new], 0, 0)]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    assert_ne!(
        decode(&frames[&client]).unwrap().rows().next().unwrap().1[0].link,
        0
    );
}

#[test]
fn render_negotiation_native_profiles_blank_kitty_placeholders_and_text_omits_geometry() {
    use yinz_types::{render_negotiation::Agreement, structured_render::GeometryRecord};
    let mut output = Output::default();
    let limited = ClientId::new(1);
    let capable = ClientId::new(2);
    let mut states = HashMap::from([
        (capable, NativeRenderState::default()),
        (
            limited,
            NativeRenderState::negotiated(
                Agreement {
                    version: 4,
                    features: 0,
                    media: 0,
                    proof_response: vec![],
                },
                None,
                None,
            ),
        ),
    ]);
    for id in [limited, capable] {
        output.set_native_geometry(id, GeometryRecord::default(), Vec::new());
        output.client_character_chunks.insert(
            id,
            vec![CharacterChunk::new(
                vec![
                    TerminalCharacter::new(PLACEHOLDER),
                    TerminalCharacter::new('x'),
                ],
                0,
                0,
            )],
        );
    }
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    // Kitty-capable native clients take the image as placements, so neither profile shows the
    // placeholder code point.
    for id in [limited, capable] {
        let view = decode(&frames[&id]).unwrap();
        let (_, cells) = view.rows().next().unwrap();
        assert_eq!(
            (cells[0].character(), cells[0].width, cells[1].character()),
            (' ', 1, 'x')
        );
        assert_eq!(view.geometry().is_some(), id == capable);
    }
}

#[test]
fn render_negotiation_simultaneous_shared_portable_text_and_ansi_output() {
    use super::output_tests::{kitty_chunk, store_test_kitty_image};
    use yinz_runtime::native_media::{MediaBudget, MediaRoot};
    use yinz_types::{
        render_negotiation as caps,
        structured_render::{GraphicsMedium, GraphicsRecord},
    };
    let [shared, portable, text, ansi] = [1, 2, 3, 4].map(ClientId::new);
    let dir = tempfile::tempdir().unwrap();
    let root = MediaRoot::open(dir.path()).unwrap();
    let mut states = HashMap::from([
        (
            shared,
            NativeRenderState::negotiated(
                caps::Agreement {
                    media: caps::INLINE | caps::SHARED,
                    ..Default::default()
                },
                Some(root),
                Some(MediaBudget::viewer()),
            ),
        ),
        (
            portable,
            NativeRenderState::negotiated(Default::default(), None, Some(MediaBudget::viewer())),
        ),
        (
            text,
            NativeRenderState::negotiated(
                caps::Agreement {
                    features: 0,
                    media: 0,
                    ..Default::default()
                },
                None,
                Some(MediaBudget::viewer()),
            ),
        ),
    ]);
    let mut output = Output::default();
    *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 10,
        height: 20,
    });
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    let image = store_test_kitty_image(&output.kitty_image_store, 256, 256);
    output.add_clients(
        &HashSet::from([shared, portable, text, ansi]),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    for id in [shared, portable, text, ansi] {
        output.client_character_chunks.insert(
            id,
            vec![CharacterChunk::new(vec![TerminalCharacter::new('Z')], 0, 0)],
        );
        output
            .kitty_host_capabilities
            .borrow_mut()
            .insert(id, id != text);
        set_image_pane(&mut output, id, pane, 80, 24);
        output.add_kitty_image_chunks_to_client(id, pane, vec![kitty_chunk(image, 1, 2, 3)], None);
    }
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    assert!(!frames.contains_key(&ansi));
    assert!(output.serialize().unwrap()[&ansi].contains('Z'));
    for (id, medium) in [
        (shared, Some(GraphicsMedium::SharedFile)),
        (portable, Some(GraphicsMedium::Inline)),
        (text, None),
    ] {
        let view = decode(&frames[&id]).unwrap();
        assert_eq!(view.rows().next().unwrap().1[0].character(), 'Z');
        let records = view.graphics();
        if let Some(expected) = medium {
            let data = records
                .iter()
                .find_map(|r| match r {
                    GraphicsRecord::Residency { medium, data, .. } if *medium == expected => {
                        Some(data)
                    },
                    _ => None,
                })
                .unwrap();
            if expected == GraphicsMedium::SharedFile {
                assert!(std::path::Path::new(std::str::from_utf8(data).unwrap()).is_file());
            } else {
                assert_eq!(data.len(), 256 * 256 * 4);
            }
            assert!(records
                .iter()
                .any(|r| matches!(r, GraphicsRecord::Placement { .. })));
        } else {
            assert!(records.is_empty());
            assert!(view.geometry().is_none());
        }
    }
}

/// Cells as the grid stores them: zero-width code points attached to the cell before them.
fn grid_cells(text: &str) -> Vec<TerminalCharacter> {
    let mut cells: Vec<TerminalCharacter> = Vec::new();
    for c in text.chars() {
        let cell = TerminalCharacter::new(c);
        match cells.last_mut() {
            Some(last) if cell.width() == 0 => assert!(last.attach(c)),
            _ => cells.push(cell),
        }
    }
    cells
}

/// Cells as UI chrome builds them (pane_tabs::bar_cells): one per `char`, width-0 included.
fn ui_cells(text: &str) -> Vec<TerminalCharacter> {
    text.chars().map(TerminalCharacter::new).collect()
}

fn native_row(cells: Vec<TerminalCharacter>, size: Size) -> (Vec<WireCell>, Vec<String>) {
    native_chunk(CharacterChunk::new(cells, 0, 0), size)
}

fn native_chunk(chunk: CharacterChunk, size: Size) -> (Vec<WireCell>, Vec<String>) {
    let client = ClientId::new(1);
    let mut output = Output::default();
    output.client_character_chunks.insert(client, vec![chunk]);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let sizes = HashMap::from([(client, size)]);
    let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let clusters = frame.clusters();
    let (_, row) = frame.rows().next().unwrap();
    let texts = row
        .iter()
        .map(|cell| match cell.cluster_id() {
            Some(id) => clusters.get(id).unwrap().to_owned(),
            None => cell.character().to_string(),
        })
        .collect();
    (row, texts)
}

#[test]
fn button_marks_reach_native_cells_and_never_ansi_output() {
    let mark = ButtonCell {
        pressed: true,
        ..Default::default()
    };
    let plain = grid_cells("ab");
    let mut marked = plain.clone();
    marked[0].styles.update(|styles| styles.button = Some(mark));
    let (row, _) = native_row(marked.clone(), WIDE);
    assert_eq!((row[0].button(), row[1].button()), (Some(mark), None));

    let ansi = |cells: Vec<TerminalCharacter>| {
        let client = ClientId::new(1);
        let mut output = Output::default();
        output
            .client_character_chunks
            .insert(client, vec![CharacterChunk::new(cells, 0, 0)]);
        output.serialize().unwrap()
    };
    assert_eq!(ansi(marked), ansi(plain));
}

const FAMILY: &str = "\u{1F469}\u{200D}\u{1F467}";
const WIDE: Size = Size { cols: 40, rows: 2 };

#[test]
fn native_frames_carry_cluster_texts_and_group_continuations() {
    let (row, texts) = native_row(grid_cells(&format!("ae\u{301}{FAMILY}b")), WIDE);
    assert_eq!(
        texts,
        [
            "a",
            "e\u{301}",
            "\u{1F469}\u{200D}",
            " ",
            "\u{1F467}",
            " ",
            "b"
        ]
    );
    let continues: Vec<bool> = row
        .iter()
        .map(|cell| cell.is_group_continuation())
        .collect();
    assert_eq!(continues, [false, false, false, false, true, false, false]);
    assert!(row[1].cluster_id().is_some());
    assert_eq!(row[2].width, 2);
    assert_eq!(row[3].width, 1);
}

#[test]
fn ui_chunks_with_width_zero_entries_fold_like_grid_cells() {
    let label = "界e\u{301}\u{1F469}\u{200D}\u{1F4BB}";
    assert_eq!(
        native_row(ui_cells(label), WIDE),
        native_row(grid_cells(label), WIDE)
    );
    // A leading width-0 entry has nothing to join and is dropped, as before.
    let (_, texts) = native_row(ui_cells("\u{301}x"), WIDE);
    assert_eq!(texts, ["x"]);
}

#[test]
fn narrow_vs16_cells_drop_the_selector_and_flags_group() {
    let (row, texts) = native_row(grid_cells("\u{26A0}\u{FE0F}\u{1F1E9}\u{1F1EA}"), WIDE);
    assert_eq!(texts, ["\u{26A0}", "\u{1F1E9}", "\u{1F1EA}"]);
    assert!(row[0].cluster_id().is_none());
    assert!(row[2].is_group_continuation());
}

#[test]
fn styles_split_groups_and_selections_style_every_member() {
    let mut cells = grid_cells(FAMILY);
    cells[1].styles = CharacterStyles {
        bold: Some(AnsiCode::On),
        ..DEFAULT_STYLES
    }
    .into();
    let (row, _) = native_row(cells, WIDE);
    assert!(
        !row[2].is_group_continuation(),
        "a style change ends the group"
    );
    assert_eq!(row[2].attrs & ATTR_BOLD, ATTR_BOLD);
}

#[test]
fn a_full_cluster_record_falls_back_to_the_first_code_point() {
    // Distinct 61-byte clusters in every wide cell exceed the 1 MiB per-frame record.
    let size = Size {
        cols: 300,
        rows: 120,
    };
    let client = ClientId::new(1);
    let mut output = Output::default();
    let mut base = 0x4E00;
    let chunks = (0..size.rows)
        .map(|y| {
            let cells = (0..size.cols / 2)
                .map(|_| {
                    let mut cell = TerminalCharacter::new(char::from_u32(base).unwrap());
                    base += 1;
                    for mark in 0..29 {
                        assert!(cell.attach(char::from_u32(0x300 + mark).unwrap()));
                    }
                    cell
                })
                .collect();
            CharacterChunk::new(cells, 0, y)
        })
        .collect();
    output.client_character_chunks.insert(client, chunks);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let sizes = HashMap::from([(client, size)]);
    let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let rows: Vec<_> = frame.rows().collect();
    let first = &rows[0].1[0];
    assert!(first.cluster_id().is_some());
    let last = &rows.last().unwrap().1[0];
    assert!(
        last.cluster_id().is_none(),
        "the record is full by the last row"
    );
    assert_eq!(
        last.character(),
        char::from_u32(base - (size.cols / 2) as u32).unwrap()
    );
}

#[test]
fn a_unit_that_does_not_fit_blanks_the_visible_edge() {
    let (row, texts) = native_row(grid_cells(&format!("a{FAMILY}")), Size { cols: 4, rows: 1 });
    assert_eq!(texts, ["a", " ", " ", " "]);
    assert!(row[1..]
        .iter()
        .all(|cell| cell.link == 0 && cell.width == 1));
    assert!(row.iter().all(|cell| !cell.is_group_continuation()));
}

#[test]
fn explicit_osc8_ids_distinguish_links_to_one_uri() {
    let client = ClientId::new(1);
    let handler = Rc::new(RefCell::new(LinkHandler::new()));
    let mut output = Output::default();
    output.add_clients(&HashSet::from([client]), handler.clone(), None);
    let anchors = {
        let mut links = handler.borrow_mut();
        [
            links.dispatch_osc8(&[b"8", b"id=a", b"https://same"]),
            links.dispatch_osc8(&[b"8", b"id=b", b"https://same"]),
            links.dispatch_osc8(&[b"8", b"", b"https://same"]),
            Some(links.link_to_detected_url("https://same".into())),
            links.dispatch_osc8(&[b"8", b"id=a", b"https://same"]),
        ]
    };
    let cells = anchors
        .iter()
        .map(|anchor| {
            TerminalCharacter::new_styled(
                'x',
                CharacterStyles {
                    link_anchor: *anchor,
                    ..DEFAULT_STYLES
                }
                .into(),
            )
        })
        .collect();
    output
        .client_character_chunks
        .insert(client, vec![CharacterChunk::new(cells, 0, 0)]);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    let frame = decode(&frames[&client]).unwrap();
    let ids: Vec<u8> = frame
        .rows()
        .next()
        .unwrap()
        .1
        .iter()
        .map(|c| c.link)
        .collect();
    assert_eq!(ids, [1, 2, 3, 3, 1]);
    let mut consumer = LinkConsumer::new(120, 40);
    consumer.apply(&frames[&client]);
    assert!((0..5).all(|x| consumer.uri_at(x, 0) == Some("https://same")));
}

// Ported from Zellij's a_watcher_frame_carries_cluster_texts_and_group_continuations
// (output_tests.rs:3110, c8585459). Yinz's native producer serves watchers and viewers
// alike, so the frame comes from `serialize_native`.
#[test]
fn a_watcher_frame_carries_cluster_texts_and_group_continuations() {
    let cells_of = |parts: &[(&str, usize)]| -> Vec<TerminalCharacter> {
        parts
            .iter()
            .map(|(text, width)| TerminalCharacter::from_cluster(text, *width, Default::default()))
            .collect()
    };
    let mut cells = cells_of(&[
        ("\u{1F468}\u{200D}", 2),
        ("\u{1F469}\u{200D}", 2),
        ("\u{1F467}", 2),
    ]);
    cells.extend(cells_of(&[
        ("\u{26A0}\u{FE0F}", 1),
        ("e\u{0301}", 1),
        ("\u{17D8}", 3),
        ("z", 1),
    ]));
    let (row, texts) = native_row(cells, Size { cols: 20, rows: 3 });
    let continuation: Vec<bool> = row.iter().map(|c| c.is_group_continuation()).collect();
    assert_eq!(
        continuation[..12].to_vec(),
        vec![false, false, true, false, true, false, false, false, false, false, false, false]
    );
    assert_eq!(texts[0], "\u{1F468}\u{200D}");
    assert_eq!(texts[2], "\u{1F469}\u{200D}");
    assert_eq!(texts[4], "\u{1F467}");
    assert_eq!(texts[6], "\u{26A0}");
    assert_eq!(texts[7], "e\u{0301}");
    assert_eq!(row[8].width, 3);
    assert_eq!(texts[11], "z");
}

fn popup_test_output(clients: &[ClientId]) -> Output {
    let mut output = Output::default();
    output.add_clients(
        &clients.iter().copied().collect(),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    output
        .add_character_chunks_to_multiple_clients(
            vec![CharacterChunk::new(
                "popup".chars().map(TerminalCharacter::new).collect(),
                2,
                1,
            )],
            clients.iter().copied(),
            None,
        )
        .unwrap();
    output
}

fn tiled_geometry() -> yinz_types::structured_render::GeometryRecord {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_FOCUSED};
    GeometryRecord {
        panes: vec![
            PaneRect {
                x: 0,
                y: 0,
                cols: 6,
                rows: 4,
                left: 1,
                top: 1,
                right: 1,
                bottom: 1,
                flags: PANE_FOCUSED,
            },
            PaneRect {
                x: 6,
                y: 0,
                cols: 6,
                rows: 4,
                ..Default::default()
            },
        ],
    }
}

#[test]
fn native_popups_follow_the_panes_in_paint_order() {
    use crate::ui::damage::CellRect;
    use yinz_types::structured_render::{PaneRect, PANE_FOCUSED, PANE_POPUP};
    let client = ClientId::new(1);
    let mut output = popup_test_output(&[client]);
    output.set_native_geometry(client, tiled_geometry(), Vec::new());
    let toast = CellRect {
        x: 4,
        y: 0,
        cols: 5,
        rows: 2,
    };
    let palette = CellRect {
        x: 1,
        y: 1,
        cols: 9,
        rows: 3,
    };
    output.add_native_popup(client, toast, false);
    output.add_native_popup(client, palette, true);
    output.add_native_popup(
        client,
        CellRect {
            x: 3,
            y: 3,
            cols: 0,
            rows: 2,
        },
        true,
    );
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let frames = output.serialize_native(
        &mut states,
        &HashMap::from([(client, Size { cols: 12, rows: 4 })]),
        &HashMap::new(),
    );
    let geometry = decode(&frames[&client]).unwrap().geometry().unwrap();
    let mut expected = tiled_geometry().panes;
    expected.push(PaneRect {
        x: 4,
        y: 0,
        cols: 5,
        rows: 2,
        flags: PANE_POPUP,
        ..Default::default()
    });
    expected.push(PaneRect {
        x: 1,
        y: 1,
        cols: 9,
        rows: 3,
        flags: PANE_POPUP | PANE_FOCUSED,
        ..Default::default()
    });
    assert_eq!(geometry.panes, expected, "empty popups are dropped");
    // The topmost rect at a covered cell is the popup, whose border is part of it.
    assert_eq!(geometry.pane_at(1, 1), Some(&expected[3]));
}

#[test]
fn native_popups_share_the_presentation_offset() {
    use crate::ui::damage::CellRect;
    use yinz_types::{data::PaletteColor, structured_render::PANE_POPUP};
    let client = ClientId::new(1);
    let presentation = Presentation {
        terminal: Size { cols: 16, rows: 8 },
        content: Size { cols: 12, rows: 4 },
        background: PaletteColor::Rgb((0, 0, 0)),
    };
    let (dx, dy) = presentation.offset();
    assert!(dx > 0 && dy > 0);
    let mut output = popup_test_output(&[client]);
    output.set_native_geometry(client, tiled_geometry(), Vec::new());
    output.add_native_popup(
        client,
        CellRect {
            x: 2,
            y: 1,
            cols: 3,
            rows: 2,
        },
        false,
    );
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let frames = output.serialize_native(
        &mut states,
        &HashMap::from([(client, presentation.terminal)]),
        &HashMap::from([(client, presentation)]),
    );
    let geometry = decode(&frames[&client]).unwrap().geometry().unwrap();
    let popup = geometry.panes.last().unwrap();
    assert_eq!(popup.flags, PANE_POPUP);
    assert_eq!(
        (popup.x, popup.y),
        ((2 + dx) as u16, (1 + dy) as u16),
        "popups and panes share one coordinate space"
    );
    assert_eq!(
        (geometry.panes[1].x, geometry.panes[1].y),
        ((6 + dx) as u16, dy as u16)
    );
}

#[test]
fn native_popups_need_negotiated_tab_geometry() {
    use crate::ui::damage::CellRect;
    use yinz_types::render_negotiation::Agreement;
    let limited = ClientId::new(1);
    let deferred = ClientId::new(2);
    let mut output = popup_test_output(&[limited, deferred]);
    output.set_native_geometry(limited, tiled_geometry(), Vec::new());
    let rect = CellRect {
        x: 1,
        y: 1,
        cols: 3,
        rows: 2,
    };
    for client in [limited, deferred] {
        output.add_native_popup(client, rect, true);
    }
    let mut states = HashMap::from([
        (
            limited,
            NativeRenderState::negotiated(
                Agreement {
                    version: 4,
                    features: 0,
                    media: 0,
                    proof_response: vec![],
                },
                None,
                None,
            ),
        ),
        (deferred, NativeRenderState::default()),
    ]);
    let frames = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
    assert!(decode(&frames[&limited]).unwrap().geometry().is_none());
    assert!(
        decode(&frames[&deferred]).unwrap().geometry().is_none(),
        "popups alone never replace a scene the tab did not provide"
    );
}

#[test]
fn native_cursor_outside_a_cropped_recipient_is_hidden_and_restored() {
    use yinz_types::structured_render::CURSOR_SHAPE_BEAM;
    let client = ClientId::new(1);
    let mut states = HashMap::from([(client, NativeRenderState::default())]);
    let frame_for = |states: &mut HashMap<ClientId, NativeRenderState>,
                     size: Size,
                     instruction: Option<&str>| {
        let mut output = Output::default();
        output.client_character_chunks.insert(client, vec![]);
        if let Some(instruction) = instruction {
            output.add_post_vte_instruction_to_client(client, instruction);
        }
        let frames =
            output.serialize_native(states, &HashMap::from([(client, size)]), &HashMap::new());
        *decode(&frames[&client]).unwrap().header()
    };
    let full = Size { cols: 20, rows: 8 };
    let cropped = Size { cols: 10, rows: 8 };
    let header = frame_for(&mut states, full, Some("\x1b[3;15H\x1b[6 q\x1b[?25h"));
    assert!(header.cursor_visible);
    assert_eq!((header.cursor_x, header.cursor_y), (14, 2));

    // The tab has not shrunk yet: the cursor is past this recipient's right edge.
    let header = frame_for(&mut states, cropped, None);
    assert!(
        !header.cursor_visible,
        "a cursor outside the grid is hidden"
    );
    assert_eq!((header.cursor_x, header.cursor_y), (14, 2));
    assert_eq!(header.cursor_shape, CURSOR_SHAPE_BEAM);

    // Only the frame hid it: once the tab fits, the cursor shows again with no new instruction.
    let header = frame_for(&mut states, full, None);
    assert!(header.cursor_visible);
    assert_eq!((header.cursor_x, header.cursor_y), (14, 2));
    assert_eq!(header.cursor_shape, CURSOR_SHAPE_BEAM);

    // A cursor moved inside the cropped grid shows there.
    let header = frame_for(&mut states, cropped, Some("\x1b[2;4H"));
    assert!(header.cursor_visible);
    assert_eq!((header.cursor_x, header.cursor_y), (3, 1));
}

#[test]
fn native_popups_leave_ansi_output_unchanged() {
    use crate::ui::damage::CellRect;
    let native = ClientId::new(1);
    let ansi = ClientId::new(2);
    let render = |with_popups: bool| {
        let mut output = popup_test_output(&[native, ansi]);
        output.add_post_vte_instruction_to_client(ansi, "\x1b[2;3H\x1b[?25h");
        output.set_native_geometry(native, tiled_geometry(), Vec::new());
        if with_popups {
            for client in [native, ansi] {
                output.add_native_popup(
                    client,
                    CellRect {
                        x: 1,
                        y: 1,
                        cols: 4,
                        rows: 2,
                    },
                    true,
                );
            }
        }
        let mut states = HashMap::from([(native, NativeRenderState::default())]);
        output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        output.serialize().unwrap()
    };
    let without = render(false);
    assert_eq!(render(true), without);
    assert!(without[&ansi].contains("popup"));
}

mod app_keys;
mod input_ack;
mod locked_mode;
mod popup_graphics;
mod withheld;

mod row_shifts {
    use super::*;
    use yinz_types::data::PaletteColor;
    use yinz_types::structured_render::{FrameView, ShiftEntry};

    const SIZE: Size = Size { cols: 8, rows: 5 };

    fn shifting() -> NativeRenderState {
        let mut state = NativeRenderState::default();
        state.agreement.features |= yinz_types::render_negotiation::SHIFTS;
        state
    }

    fn text_row(text: &str, x: usize, y: usize) -> CharacterChunk {
        CharacterChunk::new(text.chars().map(TerminalCharacter::new).collect(), x, y)
    }

    /// A 4x3 pane at (1, 1) after one full-height scroll: the bottom row is new.
    fn pane_rows(texts: [&str; 3]) -> Vec<CharacterChunk> {
        texts
            .iter()
            .enumerate()
            .map(|(row, text)| {
                let mut chunk = text_row(text, 1, 1 + row);
                chunk.row_shift = Some(RowShift {
                    x: 1,
                    top: 1,
                    width: 4,
                    height: 3,
                    lines: 1,
                    moved: row < 2,
                });
                chunk
            })
            .collect()
    }

    fn baseline_rows() -> Vec<CharacterChunk> {
        ["aaaa", "bbbb", "cccc"]
            .iter()
            .enumerate()
            .map(|(row, text)| text_row(text, 1, 1 + row))
            .collect()
    }

    fn frame_for(
        output: &mut Output,
        states: &mut HashMap<ClientId, NativeRenderState>,
        sizes: &HashMap<ClientId, Size>,
        presentations: &HashMap<ClientId, Presentation>,
    ) -> HashMap<ClientId, Vec<u8>> {
        output.serialize_native(states, sizes, presentations)
    }

    /// Serializes a baseline for every client, then the shifted rows; returns the second frames.
    fn baseline_then_shift(
        clients: &[ClientId],
        states: &mut HashMap<ClientId, NativeRenderState>,
        sizes: &HashMap<ClientId, Size>,
        presentations: &HashMap<ClientId, Presentation>,
        prepare: impl FnOnce(&mut Output),
    ) -> HashMap<ClientId, Vec<u8>> {
        let mut output = Output::default();
        for client in clients {
            output
                .client_character_chunks
                .insert(*client, baseline_rows());
        }
        let first = frame_for(&mut output, states, sizes, presentations);
        for client in clients {
            assert!(decode(&first[client]).unwrap().header().full_repaint());
        }
        let mut output = Output::default();
        for client in clients {
            output
                .client_character_chunks
                .insert(*client, pane_rows(["bbbb", "cccc", "dddd"]));
        }
        prepare(&mut output);
        frame_for(&mut output, states, sizes, presentations)
    }

    fn row_ys(frame: &FrameView<'_>) -> Vec<u16> {
        frame.rows().map(|(row, _)| row.y).collect()
    }

    #[test]
    fn native_shift_is_sent_only_with_the_agreement_and_omits_moved_rows() {
        let (with, without) = (ClientId::new(1), ClientId::new(2));
        let mut states =
            HashMap::from([(with, shifting()), (without, NativeRenderState::default())]);
        let sizes = HashMap::from([(with, SIZE), (without, SIZE)]);
        let frames = baseline_then_shift(
            &[with, without],
            &mut states,
            &sizes,
            &HashMap::new(),
            |_| {},
        );
        let shifted = decode(&frames[&with]).unwrap();
        assert!(!shifted.header().full_repaint() && !shifted.header().clear());
        assert_eq!(
            shifted.shifts().entries,
            vec![ShiftEntry {
                x: 1,
                y: 1,
                cols: 4,
                rows: 3,
                lines: 1
            }]
        );
        assert_eq!(row_ys(&shifted), vec![3]);
        let plain = decode(&frames[&without]).unwrap();
        assert!(plain.shifts().is_empty());
        assert_eq!(row_ys(&plain), vec![1, 2, 3]);
    }

    #[test]
    fn native_shift_is_translated_by_the_presentation_offset() {
        let client = ClientId::new(1);
        let terminal = Size { cols: 12, rows: 9 };
        let presentations = HashMap::from([(
            client,
            Presentation {
                terminal,
                content: SIZE,
                background: PaletteColor::Rgb((1, 2, 3)),
            },
        )]);
        let (dx, dy) = presentations[&client].offset();
        assert!(dx > 0 && dy > 0);
        let mut states = HashMap::from([(client, shifting())]);
        let sizes = HashMap::from([(client, terminal)]);
        let frames = baseline_then_shift(&[client], &mut states, &sizes, &presentations, |_| {});
        let frame = decode(&frames[&client]).unwrap();
        assert_eq!(
            frame.shifts().entries,
            vec![ShiftEntry {
                x: (1 + dx) as u16,
                y: (1 + dy) as u16,
                cols: 4,
                rows: 3,
                lines: 1
            }]
        );
        assert_eq!(row_ys(&frame), vec![(3 + dy) as u16]);
    }

    #[test]
    fn native_shift_is_omitted_for_cropped_cleared_resized_and_re_presented_recipients() {
        let client = ClientId::new(1);
        // Cropped: the recipient is narrower than the shifting rectangle's right edge.
        let cropped = Size { cols: 4, rows: 5 };
        let mut states = HashMap::from([(client, shifting())]);
        let sizes = HashMap::from([(client, cropped)]);
        let frames = baseline_then_shift(&[client], &mut states, &sizes, &HashMap::new(), |_| {});
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.shifts().is_empty());
        assert_eq!(row_ys(&frame), vec![1, 2, 3]);
        // Cleared: a host display clear makes the frame a baseline.
        let mut states = HashMap::from([(client, shifting())]);
        let sizes = HashMap::from([(client, SIZE)]);
        let frames = baseline_then_shift(&[client], &mut states, &sizes, &HashMap::new(), |o| {
            o.mark_host_display_cleared_for_client(client)
        });
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.header().full_repaint() && frame.shifts().is_empty());
        assert_eq!(row_ys(&frame), vec![1, 2, 3]);
        // A display erase in the frame's own instructions clears too.
        let mut states = HashMap::from([(client, shifting())]);
        let frames = baseline_then_shift(&[client], &mut states, &sizes, &HashMap::new(), |o| {
            o.add_pre_vte_instruction_to_client(client, "\x1b[2J")
        });
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.header().clear() && frame.shifts().is_empty());
        // Resized between the frames.
        let mut states = HashMap::from([(client, shifting())]);
        let mut output = Output::default();
        output
            .client_character_chunks
            .insert(client, baseline_rows());
        output.serialize_native(&mut states, &sizes, &HashMap::new());
        output
            .client_character_chunks
            .insert(client, pane_rows(["bbbb", "cccc", "dddd"]));
        let bigger = HashMap::from([(client, Size { cols: 9, rows: 6 })]);
        let frames = output.serialize_native(&mut states, &bigger, &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.header().full_repaint() && frame.shifts().is_empty());
        // Presentation changed between the frames.
        let mut states = HashMap::from([(client, shifting())]);
        let mut output = Output::default();
        output
            .client_character_chunks
            .insert(client, baseline_rows());
        output.serialize_native(&mut states, &sizes, &HashMap::new());
        output
            .client_character_chunks
            .insert(client, pane_rows(["bbbb", "cccc", "dddd"]));
        let presented = HashMap::from([(
            client,
            Presentation {
                terminal: SIZE,
                content: Size { cols: 6, rows: 5 },
                background: PaletteColor::Rgb((1, 2, 3)),
            },
        )]);
        let frames = output.serialize_native(&mut states, &sizes, &presented);
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.header().full_repaint() && frame.shifts().is_empty());
    }

    #[test]
    fn native_shift_is_omitted_where_a_floating_pane_cuts_the_rows() {
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, shifting())]);
        let sizes = HashMap::from([(client, SIZE)]);
        let mut output = Output::default();
        output
            .client_character_chunks
            .insert(client, baseline_rows());
        output.serialize_native(&mut states, &sizes, &HashMap::new());
        let float = FloatingPanesStack {
            layers: vec![PaneGeom {
                x: 3,
                y: 2,
                cols: yinz_types::pane_size::Dimension::fixed(1),
                rows: yinz_types::pane_size::Dimension::fixed(1),
                ..Default::default()
            }],
        };
        let mut output = Output::default();
        output.add_clients(
            &HashSet::from([client]),
            Rc::new(RefCell::new(LinkHandler::new())),
            Some(float),
        );
        output
            .add_character_chunks_to_multiple_clients(
                pane_rows(["bbbb", "cccc", "dddd"]),
                [client].into_iter(),
                None,
            )
            .unwrap();
        let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert!(frame.shifts().is_empty());
        let mut ys = row_ys(&frame);
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys, vec![1, 2, 3]);
    }

    #[test]
    fn native_shift_is_omitted_under_toasts_menus_and_input_overlays() {
        let client = ClientId::new(1);
        let sizes = HashMap::from([(client, SIZE)]);
        let over_pane = CellRect {
            x: 4,
            y: 3,
            cols: 3,
            rows: 2,
        };
        let beside_pane = CellRect {
            x: 6,
            y: 0,
            cols: 2,
            rows: 5,
        };
        type Prepare = fn(&mut Output, ClientId, CellRect);
        let cases: [(Prepare, &str); 4] = [
            (
                |o, c, r| o.set_notification_rects(HashMap::from([(c, vec![r])])),
                "toast",
            ),
            (
                |o, c, r| o.set_context_menu_rects(HashMap::from([(c, vec![r])])),
                "menu",
            ),
            // Any overlay the native scene lists as a popup, such as the notification browser.
            (|o, c, r| o.add_native_popup(c, r, false), "popup"),
            (
                |o, c, _| o.set_input_overlay_clients([c].into_iter()),
                "input overlay",
            ),
        ];
        for (prepare, name) in cases {
            let mut states = HashMap::from([(client, shifting())]);
            let frames =
                baseline_then_shift(&[client], &mut states, &sizes, &HashMap::new(), |o| {
                    prepare(o, client, over_pane)
                });
            let frame = decode(&frames[&client]).unwrap();
            assert!(frame.shifts().is_empty(), "{name}");
            assert_eq!(row_ys(&frame), vec![1, 2, 3], "{name}");
        }
        // A toast, menu or popup beside the pane leaves the shift alone.
        for (prepare, name) in &cases[..3] {
            let mut states = HashMap::from([(client, shifting())]);
            let frames =
                baseline_then_shift(&[client], &mut states, &sizes, &HashMap::new(), |o| {
                    prepare(o, client, beside_pane)
                });
            let frame = decode(&frames[&client]).unwrap();
            assert_eq!(frame.shifts().entries.len(), 1, "{name}");
        }
    }

    /// Toast, menu and popup rectangles are in session coordinates, like the chunks; the presentation
    /// offset applies to neither when deciding whether one covers a shift.
    #[test]
    fn native_shift_overlay_checks_ignore_the_presentation_offset() {
        let client = ClientId::new(1);
        let terminal = Size { cols: 16, rows: 11 };
        let presentations = HashMap::from([(
            client,
            Presentation {
                terminal,
                content: SIZE,
                background: PaletteColor::Rgb((1, 2, 3)),
            },
        )]);
        let (dx, dy) = presentations[&client].offset();
        assert_eq!((dx, dy), (4, 3));
        let sizes = HashMap::from([(client, terminal)]);
        // Over the pane in session space, clear of the translated rectangle (x 5..9, y 4..7).
        let over_session = CellRect {
            x: 1,
            y: 1,
            cols: 2,
            rows: 1,
        };
        // Over the translated rectangle only, clear of the pane in session space (x 1..5).
        let over_translated = CellRect {
            x: 6,
            y: 1,
            cols: 2,
            rows: 3,
        };
        for kind in ["toast", "menu", "popup"] {
            let set = |o: &mut Output, rect: CellRect| match kind {
                "menu" => o.set_context_menu_rects(HashMap::from([(client, vec![rect])])),
                "toast" => o.set_notification_rects(HashMap::from([(client, vec![rect])])),
                _ => o.add_native_popup(client, rect, false),
            };
            let mut states = HashMap::from([(client, shifting())]);
            let frames = baseline_then_shift(&[client], &mut states, &sizes, &presentations, |o| {
                set(o, over_session)
            });
            let frame = decode(&frames[&client]).unwrap();
            assert!(frame.shifts().is_empty(), "{kind}");
            assert_eq!(
                row_ys(&frame),
                vec![(1 + dy) as u16, (2 + dy) as u16, (3 + dy) as u16]
            );
            let mut states = HashMap::from([(client, shifting())]);
            let frames = baseline_then_shift(&[client], &mut states, &sizes, &presentations, |o| {
                set(o, over_translated)
            });
            let frame = decode(&frames[&client]).unwrap();
            assert_eq!(frame.shifts().entries.len(), 1, "{kind}");
            assert_eq!(frame.shifts().entries[0].x, (1 + dx) as u16);
        }
    }

    #[test]
    fn native_shift_other_tabs_floating_stack_does_not_suppress_shifts() {
        let (a, b) = (ClientId::new(1), ClientId::new(2));
        let mut states = HashMap::from([(a, shifting()), (b, shifting())]);
        let sizes = HashMap::from([(a, SIZE), (b, SIZE)]);
        let mut output = Output::default();
        for client in [a, b] {
            output
                .client_character_chunks
                .insert(client, baseline_rows());
        }
        output.serialize_native(&mut states, &sizes, &HashMap::new());
        let handler = Rc::new(RefCell::new(LinkHandler::new()));
        let mut output = Output::default();
        // Client A's tab: one shifting tiled pane, no floats.
        output.add_clients(&HashSet::from([a]), handler.clone(), None);
        output
            .add_character_chunks_to_multiple_clients(
                pane_rows(["bbbb", "cccc", "dddd"]),
                [a].into_iter(),
                None,
            )
            .unwrap();
        // Client B's tab renders later, with a float over the same cells; its stack stays in
        // the output's slot until serialization.
        let float = FloatingPanesStack {
            layers: vec![PaneGeom {
                x: 2,
                y: 1,
                cols: yinz_types::pane_size::Dimension::fixed(2),
                rows: yinz_types::pane_size::Dimension::fixed(3),
                ..Default::default()
            }],
        };
        output.add_clients(&HashSet::from([b]), handler, Some(float));
        output
            .add_character_chunks_to_multiple_clients(
                pane_rows(["bbbb", "cccc", "dddd"]),
                [b].into_iter(),
                None,
            )
            .unwrap();
        let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
        let frame_a = decode(&frames[&a]).unwrap();
        assert_eq!(frame_a.shifts().entries.len(), 1);
        assert_eq!(row_ys(&frame_a), vec![3]);
        let frame_b = decode(&frames[&b]).unwrap();
        assert!(frame_b.shifts().is_empty());
        let mut ys = row_ys(&frame_b);
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys, vec![1, 2, 3]);
    }

    #[test]
    fn native_shift_moves_the_link_shadow_so_moved_ids_stay_pinned() {
        let client = ClientId::new(1);
        let handler = Rc::new(RefCell::new(LinkHandler::new()));
        let sizes = HashMap::from([(client, SIZE)]);
        let mut states = HashMap::from([(client, shifting())]);
        let mut consumer = LinkConsumer::new(SIZE.cols, SIZE.rows);
        let linked_row = |handler: &Rc<RefCell<LinkHandler>>, uri: &str, y: usize| {
            CharacterChunk::new(
                vec![linked_character(&mut handler.borrow_mut(), uri, 'l')],
                1,
                y,
            )
        };
        // Baseline: a link on each pane row.
        let mut output = Output::default();
        output.add_clients(&HashSet::from([client]), handler.clone(), None);
        let rows: Vec<_> = (0..3)
            .map(|row| linked_row(&handler, &format!("https://row/{row}"), 1 + row))
            .collect();
        output.client_character_chunks.insert(client, rows);
        consumer.apply(&output.serialize_native(&mut states, &sizes, &HashMap::new())[&client]);
        assert_eq!(consumer.uri_at(1, 1), Some("https://row/0"));
        // Scroll by one: rows 1 and 2 move up, the bottom row gets a new link.
        let mut rows: Vec<_> = (0..3)
            .map(|row| {
                let uri = format!("https://row/{}", row + 1);
                let mut chunk = linked_row(&handler, &uri, 1 + row);
                chunk.row_shift = Some(RowShift {
                    x: 1,
                    top: 1,
                    width: 1,
                    height: 3,
                    lines: 1,
                    moved: row < 2,
                });
                chunk
            })
            .collect();
        output.add_clients(&HashSet::from([client]), handler.clone(), None);
        output
            .client_character_chunks
            .insert(client, std::mem::take(&mut rows));
        let frames = output.serialize_native(&mut states, &sizes, &HashMap::new());
        let frame = decode(&frames[&client]).unwrap();
        assert_eq!(frame.shifts().entries.len(), 1);
        consumer.apply(&frames[&client]);
        for (y, uri) in [
            (1, "https://row/1"),
            (2, "https://row/2"),
            (3, "https://row/3"),
        ] {
            assert_eq!(consumer.uri_at(1, y), Some(uri));
        }
        // Exhaust the ID space with links written elsewhere: reclamation must never retarget
        // the IDs still visible in the moved cells.
        for index in 0..300 {
            output.add_clients(&HashSet::from([client]), handler.clone(), None);
            output.client_character_chunks.insert(
                client,
                vec![linked_row(&handler, &format!("https://other/{index}"), 0)],
            );
            consumer.apply(&output.serialize_native(&mut states, &sizes, &HashMap::new())[&client]);
            for (y, uri) in [
                (1, "https://row/1"),
                (2, "https://row/2"),
                (3, "https://row/3"),
            ] {
                assert_eq!(consumer.uri_at(1, y), Some(uri), "after {index}");
            }
        }
    }
}

mod scroll_hints {
    use super::*;
    use yinz_types::render_negotiation as caps;
    use yinz_types::structured_render::{GeometryRecord, PaneRect, ScrollEntry};

    const SIZE: Size = Size { cols: 20, rows: 10 };

    fn agreed(features: u32) -> NativeRenderState {
        let mut state = NativeRenderState::default();
        state.agreement.features |= features;
        state
    }

    fn pane(n: u32) -> PaneId {
        PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(n))
    }

    fn geometry(rows: u16) -> GeometryRecord {
        GeometryRecord {
            panes: vec![
                PaneRect {
                    cols: 10,
                    rows,
                    ..Default::default()
                },
                PaneRect {
                    x: 10,
                    cols: 10,
                    rows,
                    ..Default::default()
                },
            ],
        }
    }

    /// Sends a frame whose second pane is scrolled back `offset` lines in `epoch`.
    fn frame(
        output: &mut Output,
        states: &mut HashMap<ClientId, NativeRenderState>,
        client: ClientId,
        geometry: GeometryRecord,
        (offset, epoch): (usize, u64),
    ) -> Vec<ScrollEntry> {
        output.client_character_chunks.insert(client, vec![]);
        output.set_native_geometry(
            client,
            geometry,
            vec![
                NativePaneScroll {
                    header_rows: 0,
                    pane: pane(1),
                    supervisor: None,
                    state: None,
                },
                NativePaneScroll {
                    header_rows: 0,
                    pane: pane(2),
                    supervisor: None,
                    state: Some((offset, epoch)),
                },
            ],
        );
        let frames =
            output.serialize_native(states, &HashMap::from([(client, SIZE)]), &HashMap::new());
        decode(&frames[&client]).unwrap().scroll().entries
    }

    #[test]
    fn native_scroll_hint_reports_the_signed_offset_change_by_geometry_index() {
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, agreed(caps::GEOMETRY | caps::SCROLL))]);
        let mut output = Output::default();
        // The first frame is a baseline: nothing to compare with.
        assert!(frame(&mut output, &mut states, client, geometry(10), (0, 7)).is_empty());
        assert_eq!(
            frame(&mut output, &mut states, client, geometry(10), (3, 7)),
            vec![ScrollEntry { pane: 1, lines: 3 }]
        );
        assert_eq!(
            frame(&mut output, &mut states, client, geometry(10), (1, 7)),
            vec![ScrollEntry { pane: 1, lines: -2 }]
        );
        // An unchanged offset carries nothing.
        assert!(frame(&mut output, &mut states, client, geometry(10), (1, 7)).is_empty());
    }

    #[test]
    fn native_scroll_hint_is_suppressed_by_clears_geometry_and_epoch_changes() {
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, agreed(caps::GEOMETRY | caps::SCROLL))]);
        let mut output = Output::default();
        frame(&mut output, &mut states, client, geometry(10), (0, 1));
        // A cleared frame is a baseline.
        output.mark_host_display_cleared_for_client(client);
        assert!(frame(&mut output, &mut states, client, geometry(10), (2, 1)).is_empty());
        // Tracking moved to the cleared frame's state, so the next change is relative to it.
        assert_eq!(
            frame(&mut output, &mut states, client, geometry(10), (5, 1)),
            vec![ScrollEntry { pane: 1, lines: 3 }]
        );
        // Changed geometry: indices may name other panes.
        assert!(frame(&mut output, &mut states, client, geometry(9), (6, 1)).is_empty());
        assert_eq!(
            frame(&mut output, &mut states, client, geometry(9), (4, 1)),
            vec![ScrollEntry { pane: 1, lines: -2 }]
        );
        // A new epoch: the offsets are not comparable.
        assert!(frame(&mut output, &mut states, client, geometry(9), (1, 2)).is_empty());
    }

    /// Popups follow the panes in the geometry, so they leave pane indices alone: a hint still
    /// names its pane. A popup appearing changes the geometry, which suppresses that frame's hints.
    #[test]
    fn native_scroll_hint_indexes_panes_before_popups() {
        use crate::ui::damage::CellRect;
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, agreed(caps::GEOMETRY | caps::SCROLL))]);
        let mut output = Output::default();
        let toast = CellRect {
            x: 12,
            y: 1,
            cols: 6,
            rows: 2,
        };
        frame(&mut output, &mut states, client, geometry(10), (0, 1));
        output.add_native_popup(client, toast, false);
        assert!(frame(&mut output, &mut states, client, geometry(10), (2, 1)).is_empty());
        output.add_native_popup(client, toast, false);
        assert_eq!(
            frame(&mut output, &mut states, client, geometry(10), (5, 1)),
            vec![ScrollEntry { pane: 1, lines: 3 }]
        );
    }

    #[test]
    fn native_scroll_hint_indexes_only_panes_inside_the_recipient_grid() {
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, agreed(caps::GEOMETRY | caps::SCROLL))]);
        let mut output = Output::default();
        let mut panes = geometry(10);
        panes.panes[0].x = SIZE.cols as u16;
        frame(&mut output, &mut states, client, panes.clone(), (0, 7));
        assert_eq!(
            frame(&mut output, &mut states, client, panes, (3, 7)),
            vec![ScrollEntry { pane: 0, lines: 3 }]
        );
    }

    #[test]
    fn native_scroll_hint_is_omitted_without_the_agreement() {
        let client = ClientId::new(1);
        let mut states = HashMap::from([(client, agreed(caps::GEOMETRY))]);
        let mut output = Output::default();
        frame(&mut output, &mut states, client, geometry(10), (0, 1));
        assert!(frame(&mut output, &mut states, client, geometry(10), (4, 1)).is_empty());
    }
}

#[test]
fn native_resume_pane_association_tracks_clipped_geometry_and_negotiation() {
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation::PANE_ASSOCIATIONS,
        structured_render::{GeometryRecord, PaneAssociation, PaneRect, PANE_SELECTABLE},
    };
    let client = ClientId::new(1);
    let visible = TerminalId::new(4);
    let supervisor = *b"0123456789ab";
    let rect = PaneRect {
        rows: 3,
        cols: 5,
        flags: PANE_SELECTABLE,
        ..Default::default()
    };
    for negotiated in [false, true] {
        let mut output = Output::default();
        output.client_character_chunks.insert(client, vec![]);
        output.set_native_geometry(
            client,
            GeometryRecord {
                panes: vec![PaneRect { x: 20, ..rect }, rect],
            },
            vec![
                NativePaneScroll {
                    header_rows: 0,
                    pane: PaneId::Terminal(TerminalId::new(3)),
                    supervisor: Some(*b"aaaaaaaaaaaa"),
                    state: None,
                },
                NativePaneScroll {
                    header_rows: 0,
                    pane: PaneId::Terminal(visible),
                    supervisor: Some(supervisor),
                    state: None,
                },
            ],
        );
        let mut state = NativeRenderState::default();
        if negotiated {
            state.agreement.features |= PANE_ASSOCIATIONS;
        }
        let frames = output.serialize_native(
            &mut HashMap::from([(client, state)]),
            &HashMap::from([(client, Size { rows: 3, cols: 10 })]),
            &HashMap::new(),
        );
        let frame = decode(&frames[&client]).unwrap();
        assert_eq!(frame.geometry().unwrap().panes, vec![rect]);
        let association = PaneAssociation {
            pane: 0,
            terminal: visible,
            supervisor,
        };
        let expected = negotiated
            .then_some(association)
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(frame.pane_associations(), expected);
    }
}

/// The indices are those of the frame, which leaves out the panes that are outside it.
#[test]
fn native_pane_headers_follow_the_clipped_geometry_and_negotiation() {
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation::{PANE_ASSOCIATIONS, PANE_HEADERS},
        structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE},
    };
    let client = ClientId::new(1);
    let rect = |x| PaneRect {
        x,
        rows: 3,
        cols: 3,
        flags: PANE_SELECTABLE,
        ..Default::default()
    };
    // Their columns and header rows. The second one is right of the frame.
    let panes = [(0, 1), (20, 1), (3, 0), (6, 2)];
    for features in [PANE_ASSOCIATIONS, PANE_ASSOCIATIONS | PANE_HEADERS] {
        let mut output = Output::default();
        output.client_character_chunks.insert(client, vec![]);
        output.set_native_geometry(
            client,
            GeometryRecord {
                panes: panes.iter().map(|(x, _)| rect(*x)).collect(),
            },
            panes
                .iter()
                .zip(1..)
                .map(|((_, header_rows), id)| NativePaneScroll {
                    header_rows: *header_rows,
                    pane: PaneId::Terminal(TerminalId::new(id)),
                    supervisor: Some([b'0' + id as u8; 12]),
                    state: None,
                })
                .collect(),
        );
        let mut state = NativeRenderState::default();
        state.agreement.features |= features;
        let frames = output.serialize_native(
            &mut HashMap::from([(client, state)]),
            &HashMap::from([(client, Size { rows: 3, cols: 10 })]),
            &HashMap::new(),
        );
        let frame = decode(&frames[&client]).unwrap();
        // Copying text and restoring a session need the panes with headers too.
        let named: Vec<_> = frame
            .pane_associations()
            .iter()
            .map(|association| (association.pane, association.terminal.get()))
            .collect();
        assert_eq!(named, [(0, 1), (1, 3), (2, 4)]);
        let marked: &[u16] = if features & PANE_HEADERS == 0 {
            &[]
        } else {
            &[0, 2]
        };
        assert_eq!(frame.pane_headers(), marked);
    }
}

/// The record names the panes of this frame, which leaves out those that are outside it, and it is
/// owed until a frame had it.
#[test]
fn app_pane_answers_follow_the_clipped_geometry() {
    use crate::output::AppTerminals;
    use yinz_types::{
        app_pane::AppPaneId,
        internal_ids::TerminalId,
        structured_render::{AppPanePlace, GeometryRecord, PaneRect, PANE_SELECTABLE},
    };
    let client = ClientId::new(1);
    let rect = |x, flags| PaneRect {
        x,
        rows: 3,
        cols: 3,
        flags,
        ..Default::default()
    };
    let selectable = PANE_SELECTABLE;
    let panes = [(0, selectable), (20, selectable), (3, 0), (6, selectable)];
    let mut state = NativeRenderState::default();
    let frame = |state: NativeRenderState| {
        let mut output = Output::default();
        output.client_character_chunks.insert(client, vec![]);
        output.set_native_geometry(
            client,
            GeometryRecord {
                panes: panes.iter().map(|(x, flags)| rect(*x, *flags)).collect(),
            },
            (1..=4)
                .map(|id| NativePaneScroll {
                    header_rows: 0,
                    pane: PaneId::Terminal(TerminalId::new(id)),
                    supervisor: None,
                    state: None,
                })
                .collect(),
        );
        let mut states = HashMap::from([(client, state)]);
        let frames = output.serialize_native(
            &mut states,
            &HashMap::from([(client, Size { rows: 3, cols: 10 })]),
            &HashMap::new(),
        );
        let answer = decode(&frames[&client]).unwrap().app_panes;
        (answer, states.remove(&client).unwrap())
    };
    let answer;
    (answer, state) = frame(state);
    assert_eq!(answer, None, "the client never asked");
    assert!(!state.owes_app_panes());

    let terminal = TerminalId::new;
    let app = AppPaneId::new;
    let hidden = |id| AppPanePlace::Hidden {
        terminal: terminal(id),
    };
    state.set_app_panes(AppTerminals {
        question: 3,
        terminals: [
            (app(1), Some(terminal(4))),
            (app(2), Some(terminal(2))),
            (app(3), Some(terminal(3))),
            (app(4), Some(terminal(9))),
            (app(5), None),
        ]
        .into(),
    });
    assert!(state.owes_app_panes());
    let (answer, state) = frame(state);
    let answer = answer.unwrap();
    assert!(!state.owes_app_panes());
    assert_eq!(answer.question, 3);
    let visible = AppPanePlace::Visible {
        pane: 2,
        terminal: terminal(4),
    };
    let places = [
        visible,
        hidden(2),
        hidden(3),
        hidden(9),
        AppPanePlace::Missing,
    ];
    assert_eq!(answer.apps, (1..).map(app).zip(places).collect());
}

mod frame_window {
    use super::super::super::native::{MAX_UNACKED_FRAMES, MAX_WINDOW_BYTES, MIN_WINDOW_BYTES};
    use super::*;
    use std::time::{Duration, Instant};

    const CLIENT: ClientId = ClientId::new(1);

    /// A round trip that leaves the byte limit at its floor for anything these tests send.
    const SLOW: Duration = Duration::from_secs(10);
    const MS: Duration = Duration::from_millis(1);

    /// Sends and acknowledges at instants the test sets, so scheduling cannot change how long
    /// an ACK took.
    struct Sender {
        states: HashMap<ClientId, NativeRenderState>,
        now: Instant,
    }

    impl Sender {
        fn new() -> Self {
            let mut sender = Sender {
                states: HashMap::from([(CLIENT, NativeRenderState::default())]),
                now: Instant::now(),
            };
            sender.wait(Duration::ZERO);
            sender
        }

        fn state(&mut self) -> &mut NativeRenderState {
            self.states.get_mut(&CLIENT).unwrap()
        }

        /// Lets `time` pass.
        fn wait(&mut self, time: Duration) {
            self.now += time;
            let now = self.now;
            self.state().set_test_now(now);
        }

        /// Acknowledges `seq` once `time` more has passed.
        fn ack_after(&mut self, time: Duration, seq: u64) {
            self.wait(time);
            self.state().acknowledge(seq);
        }

        fn ack(&mut self, seq: u64) {
            self.ack_after(SLOW, seq);
        }

        fn limit(&self) -> usize {
            self.states[&CLIENT].window_bytes.0
        }

        /// Sends a frame with `rows` rows of 100 cells and returns its encoded length.
        fn send(&mut self, rows: usize) -> usize {
            let mut output = Output::default();
            let chunks = (0..rows)
                .map(|y| CharacterChunk::new(vec![TerminalCharacter::new('x'); 100], 0, y))
                .collect();
            output.client_character_chunks.insert(CLIENT, chunks);
            output.serialize_native(&mut self.states, &HashMap::new(), &HashMap::new())[&CLIENT]
                .len()
        }

        fn is_full(&self) -> bool {
            self.states[&CLIENT].window_is_full()
        }
    }

    #[test]
    fn render_compression_window_tracks_encoded_bytes_until_ack() {
        let mut sender = Sender::new();
        assert!(Sender::new().send(24) > MIN_WINDOW_BYTES);
        sender.state().agreement.features |= yinz_types::render_negotiation::QUIC_ZSTD;
        let first = sender.send(24);
        assert!(first < MIN_WINDOW_BYTES);
        assert!(!sender.is_full());
        let mut remaining = 0;
        for _ in 1..MAX_UNACKED_FRAMES {
            remaining += sender.send(24);
        }
        assert_eq!(sender.state().unacked_frame_bytes(), first + remaining);
        assert!(sender.is_full());
        sender.ack(1);
        assert_eq!(sender.state().unacked_frame_bytes(), remaining);
        assert!(!sender.is_full());
    }

    #[test]
    fn native_frame_window_fills_at_the_frame_count() {
        let mut sender = Sender::new();
        assert!(!sender.is_full());
        let mut bytes = 0;
        for sent in 1..=MAX_UNACKED_FRAMES {
            bytes += sender.send(1);
            assert_eq!(sender.is_full(), sent == MAX_UNACKED_FRAMES, "{sent} sent");
        }
        assert!(bytes < MIN_WINDOW_BYTES, "only the count filled it");
        // One acknowledged frame makes room for one more.
        sender.ack(1);
        assert!(!sender.is_full());
        sender.send(1);
        assert!(sender.is_full());
        sender.ack(5);
        assert!(!sender.is_full());
    }

    #[test]
    fn native_frame_window_fills_at_the_byte_limit() {
        let mut sender = Sender::new();
        let mut lengths = vec![];
        while lengths.iter().sum::<usize>() < MIN_WINDOW_BYTES {
            assert!(!sender.is_full(), "{lengths:?}");
            lengths.push(sender.send(6));
        }
        assert!(sender.is_full());
        assert!((2..MAX_UNACKED_FRAMES).contains(&lengths.len()));
        sender.ack(1);
        assert!(!sender.is_full(), "{lengths:?}");
    }

    #[test]
    fn native_frame_window_admits_one_frame_of_any_size() {
        let mut sender = Sender::new();
        assert!(sender.send(40) > MIN_WINDOW_BYTES);
        assert!(sender.is_full());
        sender.ack(1);
        assert!(!sender.is_full());
        // A partial ACK that leaves an oversized frame outstanding does not reopen it.
        sender.send(1);
        sender.send(40);
        sender.ack(2);
        assert!(sender.is_full());
        sender.ack(3);
        assert!(!sender.is_full());
    }

    #[test]
    fn native_frame_window_ignores_stale_duplicate_and_future_acks() {
        let mut sender = Sender::new();
        sender.send(1);
        sender.ack(1);
        for _ in 0..MAX_UNACKED_FRAMES {
            sender.send(1);
        }
        for seq in [0, 1, 6, u64::MAX] {
            sender.ack(seq);
            assert!(sender.is_full(), "ACK {seq}");
        }
        sender.ack(2);
        assert!(!sender.is_full());
    }

    /// A client may be sent a frame past its window, such as the last one before a handoff. It
    /// reopens only once fewer than the limit are outstanding, whatever their size.
    #[test]
    fn native_frame_window_stays_exact_past_its_limit() {
        let mut sender = Sender::new();
        sender.send(40);
        for _ in 0..9 {
            sender.send(1);
        }
        for (seq, full) in [(1, true), (6, true), (7, false), (10, false)] {
            sender.ack(seq);
            assert_eq!(sender.is_full(), full, "ACK {seq}");
        }
        // An oversized frame among the newest still counts after the older ones are gone.
        for rows in [1, 1, 1, 1, 40, 1] {
            sender.send(rows);
        }
        sender.ack(14);
        assert!(sender.is_full());
        sender.ack(15);
        assert!(!sender.is_full());
    }

    #[test]
    fn native_frame_window_forgets_frames_above_a_retained_prefix() {
        let mut sender = Sender::new();
        for _ in 0..MAX_UNACKED_FRAMES {
            sender.send(1);
        }
        sender.state().retain_prefix(2);
        assert!(!sender.is_full());
        sender.ack(2);
        assert!(!sender.is_full());
        // The window counts what is recorded, not `seq - acknowledged`: a resumed legacy
        // client restores its sequence with nothing acknowledged.
        let mut resumed = Sender::new();
        resumed.state().seq = 90;
        assert!(!resumed.is_full());
        for _ in 0..MAX_UNACKED_FRAMES {
            assert!(!resumed.is_full());
            resumed.send(1);
        }
        assert!(resumed.is_full());
    }

    #[test]
    fn native_frame_window_bytes_follow_the_ack_round_trip() {
        let mut sender = Sender::new();
        assert_eq!(sender.limit(), MIN_WINDOW_BYTES);
        // 10 rows are 20 KB: twice what arrived in 100 ms fits in 200 ms.
        let len = sender.send(10);
        sender.ack_after(100 * MS, 1);
        assert_eq!(sender.limit(), 2 * len);
        assert!(2 * len > MIN_WINDOW_BYTES);
        // The window admits frames up to the new limit.
        assert!(sender.send(10) + sender.send(8) > MIN_WINDOW_BYTES);
        assert!(!sender.is_full());
        sender.send(3);
        assert!(sender.is_full());
        // A slow ACK returns it to the floor.
        sender.ack(4);
        assert_eq!(sender.limit(), MIN_WINDOW_BYTES);
        assert!(!sender.is_full());
        // At exactly the target round trip, what was outstanding is the limit.
        let len = sender.send(40);
        sender.ack_after(200 * MS, 5);
        assert_eq!(sender.limit(), len);
    }

    #[test]
    fn native_frame_window_bytes_stay_within_their_floor_and_ceiling() {
        let mut sender = Sender::new();
        let len = sender.send(40);
        sender.ack_after(SLOW, 1);
        assert_eq!(sender.limit(), MIN_WINDOW_BYTES);
        sender.send(40);
        sender.ack_after(50 * MS, 2);
        assert!(4 * len > MAX_WINDOW_BYTES);
        assert_eq!(sender.limit(), MAX_WINDOW_BYTES);
        // An ACK in no measurable time.
        sender.send(1);
        sender.ack_after(SLOW, 3);
        assert_eq!(sender.limit(), MIN_WINDOW_BYTES);
        sender.send(1);
        sender.ack_after(Duration::ZERO, 4);
        assert_eq!(sender.limit(), MAX_WINDOW_BYTES);
        // Small frames show no more than the rate they were sent at.
        sender.send(1);
        sender.ack_after(50 * MS, 5);
        assert_eq!(sender.limit(), MIN_WINDOW_BYTES);
    }

    #[test]
    fn native_frame_window_bytes_come_from_the_newest_frame_an_ack_covers() {
        let mut sender = Sender::new();
        let older = sender.send(20);
        sender.wait(60 * MS);
        let newer = sender.send(10);
        sender.wait(20 * MS);
        let third = sender.send(1);
        // Frame 2 left 100 ms before this ACK, with both frames outstanding.
        sender.ack_after(80 * MS, 2);
        assert_eq!(sender.limit(), 2 * (older + newer));
        // Frame 1 no longer counts towards what frame 4 found outstanding.
        let last = sender.send(20);
        sender.ack_after(100 * MS, 4);
        assert_eq!(sender.limit(), 2 * (third + last));
    }

    #[test]
    fn native_frame_window_bytes_ignore_acks_that_cover_no_recorded_frame() {
        let mut sender = Sender::new();
        let len = sender.send(20);
        sender.ack_after(150 * MS, 1);
        let limit = len * 200 / 150;
        assert_eq!(sender.limit(), limit);
        assert!((MIN_WINDOW_BYTES + 1..MAX_WINDOW_BYTES).contains(&limit));
        for seq in [0, 1, 2, u64::MAX] {
            sender.ack_after(MS, seq);
            assert_eq!(sender.limit(), limit, "ACK {seq} with nothing outstanding");
        }
        sender.send(1);
        for seq in [0, 1, 3, u64::MAX] {
            sender.ack_after(MS, seq);
            assert_eq!(sender.limit(), limit, "ACK {seq} with frame 2 outstanding");
        }
        // Frames above a retained prefix never reached the client.
        let mut sealed = Sender::new();
        let kept = sealed.send(20);
        sealed.wait(90 * MS);
        sealed.send(40);
        sealed.state().retain_prefix(1);
        sealed.ack_after(10 * MS, 1);
        assert_eq!(sealed.limit(), 2 * kept);
    }
}

#[test]
fn pane_grid_roster_tracks_replacement_partial_writes_and_reuse() {
    use yinz_types::{render_negotiation as caps, structured_render::*};
    let client = ClientId::new(1);
    let mut state = NativeRenderState::default();
    state.agreement.features |= caps::PANE_GRIDS;
    let mut states = HashMap::from([(client, state)]);
    let render = |states: &mut HashMap<ClientId, NativeRenderState>, id, x, ch: Option<char>| {
        let mut output = Output::default();
        set_image_pane(
            &mut output,
            client,
            PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(id)),
            4,
            1,
        );
        output.client_character_chunks.insert(
            client,
            ch.map(|c| CharacterChunk::new(vec![TerminalCharacter::new(c)], x, 0))
                .into_iter()
                .collect(),
        );
        let frames = output.serialize_native(states, &HashMap::new(), &HashMap::new());
        decode(&frames[&client]).unwrap().pane_grids.unwrap()
    };
    let a = render(&mut states, 1, 0, None);
    assert!(a.panes[0].cells.is_empty());
    let b = render(&mut states, 2, 0, None);
    assert_ne!(a.panes[0].token, b.panes[0].token);
    let mut report = PaneMetrics {
        epoch: a.metrics.epoch,
        revision: 1,
        normal: (8, 20),
        scaled: ScaledCells::compact((6, 16)),
    };
    let cell = Some(SizeInPixels {
        width: 8,
        height: 20,
    });
    let state = states.get_mut(&client).unwrap();
    assert!(!state.accept_metrics(report, cell));
    report.epoch = b.metrics.epoch;
    assert!(state.accept_metrics(report, cell));
    assert!(!state.accept_metrics(report, cell));
    let first = render(&mut states, 2, 0, Some('A'));
    // A pane at normal size is drawn from the frame's own cells.
    assert_eq!(first.panes[0].size, (0, 0));
    let second = render(&mut states, 2, 1, Some('B'));
    assert_eq!(second, first);
    assert_ne!(first.panes[0].token, 0);
}
