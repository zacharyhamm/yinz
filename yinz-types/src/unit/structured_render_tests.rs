use super::*;

fn cell(character: char) -> WireCell {
    WireCell {
        ch: character as u32,
        ..WireCell::BLANK
    }
}

fn run(text: &str) -> Vec<WireCell> {
    text.chars().map(cell).collect()
}

fn grid(cols: usize, rows: usize, frame: &[u8]) -> Vec<WireCell> {
    let view = decode(frame).expect("the frame should decode");
    let mut destination = vec![WireCell::BLANK; cols * rows];
    view.apply(&mut destination, cols, rows);
    destination
}

fn error_of(frame: &[u8]) -> Option<DecodeError> {
    decode(frame).err()
}

fn text_of(cells: &[WireCell], cols: usize, row: usize) -> String {
    cells[row * cols..(row + 1) * cols]
        .iter()
        .map(WireCell::character)
        .collect()
}

#[test]
fn a_frame_round_trips_its_header_rows_and_sideband() {
    let mut builder = FrameBuilder::new(8, 3, 42);
    builder.set_full_repaint(true);
    builder.set_cursor(CursorState {
        x: 3,
        y: 1,
        shape: CURSOR_SHAPE_BEAM | CURSOR_BLINKING,
        visible: true,
    });
    builder.push_row(1, 2, &run("abc"));
    builder.sideband_mut().extend_from_slice(b"\x1b_Gq=2\x1b\\");
    let frame = builder.finish();

    let view = decode(&frame).unwrap();
    let header = *view.header();
    assert_eq!(header.version, WIRE_VERSION);
    assert_eq!((header.cols, header.rows), (8, 3));
    assert_eq!(header.seq, 42);
    assert!(header.full_repaint());
    assert!(!header.clear());
    assert_eq!(
        view.cursor(),
        CursorState {
            x: 3,
            y: 1,
            shape: CURSOR_SHAPE_BEAM | CURSOR_BLINKING,
            visible: true
        }
    );
    assert!(view.cursor().blinking());
    assert_eq!(view.cursor().shape_kind(), CURSOR_SHAPE_BEAM);
    assert_eq!(view.sideband(), b"\x1b_Gq=2\x1b\\");

    let rows: Vec<_> = view.rows().collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].0,
        RowRecord {
            y: 1,
            x0: 2,
            len: 3
        }
    );
    assert_eq!(rows[0].1, run("abc"));
    assert_eq!(text_of(&grid(8, 3, &frame), 8, 1), "  abc   ");
}

#[test]
fn the_cell_array_starts_on_a_four_byte_boundary() {
    for record_count in 0..5u16 {
        let mut builder = FrameBuilder::new(4, 8, 0);
        for y in 0..record_count {
            builder.push_row(y, 0, &run("z"));
        }
        let frame = builder.finish();
        let view = decode(&frame).unwrap();
        assert_eq!(view.header().cells_offset % 4, 0);
    }
}

#[test]
fn every_style_field_survives_the_wire() {
    let styled = WireCell {
        ch: '\u{4f60}' as u32,
        fg: WireColor::Rgb(1, 2, 3).pack(),
        bg: WireColor::Indexed(208).pack(),
        underline_color: WireColor::Named(4).pack(),
        attrs: ATTR_BOLD | ATTR_ITALIC | ATTR_FAST_BLINK | (UNDERLINE_CURLY << UNDERLINE_SHIFT),
        width: 2,
        link: 17,
    };
    let mut builder = FrameBuilder::new(4, 1, 1);
    builder.push_row(0, 0, &[styled, WireCell::BLANK]);
    let frame = builder.finish();
    let cells = grid(4, 1, &frame);

    assert_eq!(cells[0], styled);
    assert_eq!(cells[0].character(), '\u{4f60}');
    assert!(cells[0].is_wide_head());
    assert!(cells[0].has(ATTR_BOLD) && cells[0].has(ATTR_ITALIC));
    assert!(!cells[0].has(ATTR_SLOW_BLINK) && cells[0].has(ATTR_FAST_BLINK));
    assert_eq!(cells[0].underline_style(), UNDERLINE_CURLY);
    assert_eq!(WireColor::unpack(cells[0].fg), WireColor::Rgb(1, 2, 3));
    assert_eq!(WireColor::unpack(cells[0].bg), WireColor::Indexed(208));
    assert_eq!(
        WireColor::unpack(cells[0].underline_color),
        WireColor::Named(4)
    );
    assert_eq!(WireColor::unpack(COLOR_DEFAULT), WireColor::Default);
}

#[test]
fn a_row_may_carry_several_partial_records_and_later_ones_win() {
    let mut builder = FrameBuilder::new(6, 1, 0);
    builder.push_row(0, 0, &run("aaaa"));
    builder.push_row(0, 2, &run("bb"));
    let frame = builder.finish();
    assert_eq!(text_of(&grid(6, 1, &frame), 6, 0), "aabb  ");
}

#[test]
fn a_run_that_would_overrun_the_right_edge_is_truncated_rather_than_emitted() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 2, &run("abcd"));
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    assert_eq!(
        view.rows().next().unwrap().0,
        RowRecord {
            y: 0,
            x0: 2,
            len: 2
        }
    );
    assert_eq!(text_of(&grid(4, 1, &frame), 4, 0), "  ab");
}

#[test]
fn a_run_outside_the_viewport_is_dropped_entirely() {
    let mut builder = FrameBuilder::new(4, 2, 0);
    builder.push_row(2, 0, &run("gone"));
    builder.push_row(0, 4, &run("gone"));
    builder.push_row(0, 0, &[]);
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().header().row_record_count, 0);
}

#[test]
fn a_truncated_buffer_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    let frame = builder.finish();
    assert_eq!(
        error_of(&frame[..HEADER_LEN - 1]),
        Some(DecodeError::TooShort)
    );
    for cut in [HEADER_LEN, HEADER_LEN + 4, frame.len() - 1] {
        assert!(
            decode(&frame[..cut]).is_err(),
            "a frame cut at {} decoded",
            cut
        );
    }
}

#[test]
fn a_foreign_wire_version_is_rejected() {
    let mut frame = FrameBuilder::new(4, 1, 0).finish();
    frame[0] = WIRE_VERSION + 1;
    assert_eq!(
        error_of(&frame),
        Some(DecodeError::UnsupportedVersion(WIRE_VERSION + 1))
    );
    frame[0] = OLDEST_WIRE_VERSION - 1;
    assert_eq!(
        error_of(&frame),
        Some(DecodeError::UnsupportedVersion(OLDEST_WIRE_VERSION - 1))
    );
}

#[test]
fn a_frame_of_the_previous_wire_version_still_decodes() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    builder.push_geometry(&GeometryRecord {
        panes: vec![pane(0, 0, 4, 1, 0)],
    });
    let mut frame = builder.finish();
    frame[0] = 2;
    let view = decode(&frame).unwrap();
    assert_eq!(view.header().version, 2);
    assert_eq!(view.geometry().unwrap().panes.len(), 1);
    assert!(view.scroll().is_empty());
}

#[test]
fn a_scroll_record_in_a_frame_of_the_previous_wire_version_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_scroll(&scroll(&[(0, 2)]));
    let mut frame = builder.finish();
    assert!(decode(&frame).is_ok());
    frame[0] = 2;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_row_record_outside_the_viewport_is_rejected() {
    let mut builder = FrameBuilder::new(4, 2, 0);
    builder.push_row(0, 0, &run("ab"));
    let frame = builder.finish();

    let mut past_the_bottom = frame.clone();
    past_the_bottom[HEADER_LEN] = 9;
    assert_eq!(error_of(&past_the_bottom), Some(DecodeError::RowOutOfRange));

    let mut past_the_right = frame.clone();
    past_the_right[HEADER_LEN + 2] = 3;
    assert_eq!(error_of(&past_the_right), Some(DecodeError::RowOutOfRange));

    let mut overlong = frame;
    overlong[HEADER_LEN + 4] = 5;
    assert_eq!(error_of(&overlong), Some(DecodeError::RowOutOfRange));
}

#[test]
fn section_offsets_that_leave_the_frame_are_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    builder.sideband_mut().extend_from_slice(b"xy");
    let frame = builder.finish();

    let mut cells_past_the_end = frame.clone();
    cells_past_the_end[24..28].copy_from_slice(&(frame.len() as u32 + 8).to_le_bytes());
    assert_eq!(error_of(&cells_past_the_end), Some(DecodeError::BadSection));

    let mut cells_inside_the_records = frame.clone();
    cells_inside_the_records[24..28].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    assert_eq!(
        error_of(&cells_inside_the_records),
        Some(DecodeError::BadSection)
    );

    let mut graphics_past_the_end = frame.clone();
    graphics_past_the_end[36..40].copy_from_slice(&1024u32.to_le_bytes());
    assert_eq!(
        error_of(&graphics_past_the_end),
        Some(DecodeError::BadSection)
    );

    let mut sideband_past_the_end = frame.clone();
    sideband_past_the_end[44..48].copy_from_slice(&1024u32.to_le_bytes());
    assert_eq!(
        error_of(&sideband_past_the_end),
        Some(DecodeError::BadSection)
    );

    let mut ragged_cells = frame;
    ragged_cells[28..32].copy_from_slice(&(CELL_LEN as u32 * 2 - 1).to_le_bytes());
    assert!(decode(&ragged_cells).is_err());
}

#[test]
fn records_that_name_more_cells_than_the_frame_carries_are_rejected() {
    let mut builder = FrameBuilder::new(8, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    let mut frame = builder.finish();
    frame[HEADER_LEN + 4] = 4;
    assert_eq!(error_of(&frame), Some(DecodeError::CellsExhausted));
}

#[test]
fn records_that_name_fewer_cells_than_the_frame_carries_are_rejected() {
    let mut builder = FrameBuilder::new(8, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    let mut frame = builder.finish();
    frame[HEADER_LEN + 4] = 1;
    assert_eq!(error_of(&frame), Some(DecodeError::CellCountMismatch));
}

#[test]
fn an_overlay_replays_the_writes_it_absorbed_in_order() {
    let mut overlay = PendingOverlay::new(6, 2);
    assert!(!overlay.is_dirty());
    overlay.merge_row(0, 0, &run("aaaa"));
    overlay.merge_row(0, 2, &run("bb"));
    overlay.merge_row(1, 4, &run("zz"));
    assert!(overlay.is_dirty());

    let frame = overlay.drain(7);
    assert!(!overlay.is_dirty());
    let view = decode(&frame).unwrap();
    assert_eq!(view.header().seq, 7);
    let cells = grid(6, 2, &frame);
    assert_eq!(text_of(&cells, 6, 0), "aabb  ");
    assert_eq!(text_of(&cells, 6, 1), "    zz");
}

#[test]
fn overlapping_and_adjacent_spans_are_unioned_into_one_record() {
    let mut overlay = PendingOverlay::new(8, 1);
    overlay.merge_row(0, 0, &run("ab"));
    overlay.merge_row(0, 2, &run("cd"));
    overlay.merge_row(0, 1, &run("XY"));
    let frame = overlay.drain(0);
    let view = decode(&frame).unwrap();
    let rows: Vec<_> = view.rows().collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].0,
        RowRecord {
            y: 0,
            x0: 0,
            len: 4
        }
    );
    assert_eq!(text_of(&grid(8, 1, &frame), 8, 0), "aXYd    ");
}

#[test]
fn disjoint_spans_stay_separate_so_untouched_cells_are_never_repainted() {
    let mut overlay = PendingOverlay::new(8, 1);
    overlay.merge_row(0, 0, &run("ab"));
    overlay.merge_row(0, 6, &run("yz"));
    let frame = overlay.drain(0);
    let view = decode(&frame).unwrap();
    let records: Vec<RowRecord> = view.rows().map(|(record, _)| record).collect();
    assert_eq!(
        records,
        vec![
            RowRecord {
                y: 0,
                x0: 0,
                len: 2
            },
            RowRecord {
                y: 0,
                x0: 6,
                len: 2
            }
        ]
    );
}

#[test]
fn an_overlay_absorbs_whole_frames_including_flags_cursor_and_sideband() {
    let mut first = FrameBuilder::new(6, 2, 1);
    first.set_clear(true);
    first.push_row(0, 0, &run("one"));
    first.sideband_mut().extend_from_slice(b"AA");
    let first = first.finish();

    let mut second = FrameBuilder::new(6, 2, 2);
    second.set_full_repaint(true);
    second.push_row(1, 0, &run("two"));
    second.set_cursor(CursorState {
        x: 5,
        y: 1,
        shape: CURSOR_SHAPE_UNDERLINE,
        visible: true,
    });
    second.sideband_mut().extend_from_slice(b"BB");
    let second = second.finish();

    let mut overlay = PendingOverlay::new(6, 2);
    overlay.merge_frame(&decode(&first).unwrap());
    overlay.merge_frame(&decode(&second).unwrap());

    let drained = overlay.drain(9);
    let view = decode(&drained).unwrap();
    assert!(view.header().full_repaint());
    assert!(view.header().clear());
    assert_eq!(view.header().seq, 9);
    assert_eq!(view.sideband(), b"AABB");
    assert_eq!(
        view.cursor(),
        CursorState {
            x: 5,
            y: 1,
            shape: CURSOR_SHAPE_UNDERLINE,
            visible: true
        }
    );
    let cells = grid(6, 2, &drained);
    assert_eq!(text_of(&cells, 6, 0), "      ");
    assert_eq!(text_of(&cells, 6, 1), "two   ");
}

#[test]
fn rows_absorbed_before_a_clear_are_not_replayed_after_it() {
    let mut first = FrameBuilder::new(6, 2, 1);
    first.push_row(0, 0, &run("stale"));
    first.push_row(1, 0, &run("old"));
    let first = first.finish();

    let mut second = FrameBuilder::new(6, 2, 2);
    second.set_clear(true);
    second.push_row(0, 0, &run("ab"));
    let second = second.finish();

    let mut overlay = PendingOverlay::new(6, 2);
    overlay.merge_frame(&decode(&first).unwrap());
    overlay.merge_frame(&decode(&second).unwrap());

    let drained = overlay.drain(3);
    let view = decode(&drained).unwrap();
    assert!(view.header().clear());
    let records: Vec<RowRecord> = view.rows().map(|(record, _)| record).collect();
    assert_eq!(
        records,
        vec![RowRecord {
            y: 0,
            x0: 0,
            len: 2
        }]
    );
}

#[test]
fn an_overlay_that_absorbs_a_reshaped_frame_adopts_the_new_dimensions() {
    let mut builder = FrameBuilder::new(3, 1, 1);
    builder.push_row(0, 0, &run("abc"));
    let frame = builder.finish();

    let mut overlay = PendingOverlay::new(8, 4);
    overlay.merge_row(3, 0, &run("stale"));
    overlay.merge_frame(&decode(&frame).unwrap());
    assert_eq!(overlay.dimensions(), (3, 1));

    let drained = overlay.drain(2);
    let view = decode(&drained).unwrap();
    assert_eq!((view.header().cols, view.header().rows), (3, 1));
    assert_eq!(text_of(&grid(3, 1, &drained), 3, 0), "abc");
}

fn residency(id: u64, medium: GraphicsMedium, data: &[u8]) -> GraphicsRecord {
    GraphicsRecord::Residency {
        id,
        width: 2,
        height: 1,
        format: GRAPHICS_FORMAT_RGBA8,
        medium,
        byte_len: 8,
        data: data.to_vec(),
    }
}

fn placement(image_id: u64, placement_id: u64, z: i32) -> GraphicsRecord {
    GraphicsRecord::Placement {
        image_id,
        placement_id,
        cell_x: 3,
        cell_y: 4,
        offset_x: 5,
        offset_y: 6,
        source_x: 7,
        source_y: 8,
        source_width: 9,
        source_height: 10,
        z,
    }
}

#[test]
fn every_graphics_record_round_trips_in_emission_order() {
    let records = vec![
        GraphicsRecord::Clear,
        residency(1, GraphicsMedium::Inline, &[1, 2, 3, 4, 5, 6, 7, 8]),
        residency(2, GraphicsMedium::SharedFile, b"/dev/shm/yinz-image"),
        placement(1, 7, -3),
        GraphicsRecord::DeletePlacement {
            image_id: 1,
            placement_id: 7,
        },
        GraphicsRecord::DeleteImage { id: 2 },
        GraphicsRecord::SixelChunk {
            cell_x: 11,
            cell_y: 12,
            pixel_x: 13,
            pixel_y: 14,
            pixel_width: 15,
            pixel_height: 16,
            payload: b"\x1bP0;1;0q#0;2;100;0;0~\x1b\\".to_vec(),
        },
    ];

    let mut builder = FrameBuilder::new(4, 2, 0);
    builder.push_row(0, 0, &run("ab"));
    builder.extend_graphics(records.iter());
    builder
        .sideband_mut()
        .extend_from_slice(b"\x1b]0;title\x07");
    let frame = builder.finish();

    let view = decode(&frame).unwrap();
    assert_eq!(view.graphics(), records);
    assert_eq!(view.sideband(), b"\x1b]0;title\x07");
    assert_eq!(text_of(&grid(4, 2, &frame), 4, 0), "ab  ");
}

#[test]
fn the_graphics_section_starts_on_a_four_byte_boundary() {
    for cells in 0..5u16 {
        let mut builder = FrameBuilder::new(8, 1, 0);
        if cells > 0 {
            builder.push_row(0, 0, &run(&"z".repeat(cells as usize)));
        }
        builder.push_graphics(&GraphicsRecord::DeleteImage { id: 9 });
        let frame = builder.finish();
        let view = decode(&frame).unwrap();
        assert_eq!(view.header().graphics_offset % 4, 0);
        assert_eq!(view.graphics(), vec![GraphicsRecord::DeleteImage { id: 9 }]);
    }
}

#[test]
fn a_graphics_record_that_overruns_its_section_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_graphics(&GraphicsRecord::DeleteImage { id: 1 });
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at + 4..at + 8].copy_from_slice(&4096u32.to_le_bytes());
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_graphics_record_of_an_unknown_kind_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_graphics(&GraphicsRecord::DeleteImage { id: 1 });
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at] = 99;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

fn transfer_chunk(transfer_id: u64, total: u32, offset: u32, data: &[u8]) -> GraphicsRecord {
    GraphicsRecord::TransferChunk {
        transfer_id,
        total,
        offset,
        data: data.to_vec(),
    }
}

fn one_record_frame(record: &GraphicsRecord) -> (Vec<u8>, usize) {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_graphics(record);
    let frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    (frame, at)
}

#[test]
fn structured_render_transfer_records_round_trip_in_emission_order() {
    let records = vec![
        transfer_chunk(7, 8, 0, &[1, 2, 3]),
        transfer_chunk(7, 8, 3, &[4, 5, 6, 7, 8]),
        residency(9, GraphicsMedium::Transfer, &7u64.to_le_bytes()),
        GraphicsRecord::TransferCancel { transfer_id: 5 },
        transfer_chunk(u64::MAX, u32::MAX, u32::MAX - 1, &[0]),
    ];
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.extend_graphics(records.iter());
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().graphics(), records);
}

#[test]
fn structured_render_transfer_chunk_lengths_must_match_their_payload() {
    let (frame, at) = one_record_frame(&transfer_chunk(1, 8, 0, &[1, 2, 3, 4]));
    // data_len sits at payload offset 16, after the 8-byte record header.
    let data_len = at + 8 + 16;
    for (declared, error) in [
        (4u32, None),
        (5, Some(DecodeError::BadGraphicsRecord)),
        (3, Some(DecodeError::BadGraphicsRecord)),
        (u32::MAX, Some(DecodeError::BadGraphicsRecord)),
    ] {
        let mut frame = frame.clone();
        frame[data_len..data_len + 4].copy_from_slice(&declared.to_le_bytes());
        assert_eq!(error_of(&frame), error, "declared {declared}");
    }
    // A payload shorter than the chunk header is truncated.
    let mut frame = frame.clone();
    frame[at + 4..at + 8].copy_from_slice(&20u32.to_le_bytes());
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn structured_render_transfer_cancel_requires_exactly_an_id() {
    let (frame, at) = one_record_frame(&GraphicsRecord::TransferCancel { transfer_id: 3 });
    for (len, error) in [(8u32, None), (4, Some(DecodeError::BadGraphicsRecord))] {
        let mut frame = frame.clone();
        frame[at + 4..at + 8].copy_from_slice(&len.to_le_bytes());
        assert_eq!(error_of(&frame), error, "length {len}");
    }
    // A cancel padded past its id is overlong, not a newer layout.
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_record(
        GRAPHICS_KIND_TRANSFER_CANCEL,
        GRAPHICS_MEDIUM_INLINE,
        |out| out.extend_from_slice(&[0; 12]),
    );
    assert_eq!(
        error_of(&builder.finish()),
        Some(DecodeError::BadGraphicsRecord)
    );
}

#[test]
fn structured_render_transfer_kinds_and_medium_are_new_to_older_decoders() {
    // A decoder from before chunked media knew kinds 0..=10 and media 0..=1 and rejects
    // anything else, which is why only chunked agreements carry these records.
    for kind in [GRAPHICS_KIND_TRANSFER_CHUNK, GRAPHICS_KIND_TRANSFER_CANCEL] {
        assert!(kind > RECORD_KIND_SHIFT);
    }
    const { assert!(GRAPHICS_MEDIUM_TRANSFER > GRAPHICS_MEDIUM_SHARED_FILE) };
    let (mut frame, at) = one_record_frame(&GraphicsRecord::TransferCancel { transfer_id: 3 });
    frame[at] = GRAPHICS_KIND_TRANSFER_CANCEL + 1;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
    let (mut frame, at) = one_record_frame(&residency(1, GraphicsMedium::Transfer, &[0; 8]));
    frame[at + 1] = GRAPHICS_MEDIUM_TRANSFER + 1;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn an_overlay_replays_the_graphics_records_it_absorbed() {
    let mut first = FrameBuilder::new(4, 1, 1);
    first.push_graphics(&GraphicsRecord::Clear);
    first.push_graphics(&residency(1, GraphicsMedium::Inline, &[9; 8]));
    let first = first.finish();

    let mut second = FrameBuilder::new(4, 1, 2);
    second.push_graphics(&placement(1, 1, 0));
    let second = second.finish();

    let mut overlay = PendingOverlay::new(4, 1);
    assert!(!overlay.is_dirty());
    overlay.merge_frame(&decode(&first).unwrap());
    overlay.merge_frame(&decode(&second).unwrap());
    assert!(overlay.is_dirty());

    let drained = overlay.drain(3);
    assert_eq!(
        decode(&drained).unwrap().graphics(),
        vec![
            GraphicsRecord::Clear,
            residency(1, GraphicsMedium::Inline, &[9; 8]),
            placement(1, 1, 0),
        ]
    );
    assert!(!overlay.is_dirty());
}

fn pane(x: u16, y: u16, cols: u16, rows: u16, flags: u8) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        top: 1,
        bottom: 1,
        left: 1,
        right: 1,
        flags: flags | PANE_FRAMED | PANE_SELECTABLE,
    }
}

#[test]
fn a_geometry_record_round_trips_every_field_of_every_pane() {
    let record = GeometryRecord {
        panes: vec![
            pane(0, 0, 40, 20, PANE_FOCUSED),
            PaneRect {
                x: 40,
                y: 0,
                cols: 40,
                rows: 20,
                top: 0,
                bottom: 0,
                left: 0,
                right: 0,
                flags: PANE_WANTS_MOUSE,
            },
            PaneRect {
                x: 0,
                y: 20,
                cols: 80,
                rows: 1,
                top: 0,
                bottom: 0,
                left: 0,
                right: 0,
                flags: 0,
            },
        ],
    };

    let mut builder = FrameBuilder::new(80, 21, 0);
    builder.push_geometry(&record);
    let frame = builder.finish();

    let view = decode(&frame).unwrap();
    assert_eq!(view.geometry(), Some(record));
    assert!(view.graphics().is_empty());
}

#[test]
fn the_flags_that_tell_popups_floating_panes_and_plugins_apart_round_trip() {
    let record = GeometryRecord {
        panes: vec![
            pane(0, 0, 40, 20, PANE_UNDER_FLOATING),
            pane(10, 5, 20, 10, PANE_FLOATING | PANE_PLUGIN_UI),
            PaneRect {
                x: 2,
                y: 2,
                cols: 10,
                rows: 3,
                top: 0,
                bottom: 0,
                left: 0,
                right: 0,
                flags: PANE_POPUP | PANE_FOCUSED,
            },
        ],
    };
    let mut builder = FrameBuilder::new(40, 20, 0);
    builder.push_geometry(&record);
    let frame = builder.finish();
    let decoded = decode(&frame).unwrap().geometry().unwrap();
    assert_eq!(decoded, record);
    assert!(decoded.panes[0].under_floating() && !decoded.panes[0].floating());
    assert!(decoded.panes[1].floating() && decoded.panes[1].plugin_ui());
    assert!(decoded.panes[2].popup() && decoded.panes[2].focused());
    assert_eq!(decoded.focused_popup(), Some(&decoded.panes[2]));
}

#[test]
fn the_pin_button_sits_where_a_click_toggles_it() {
    let floating = pane(10, 5, 40, 10, PANE_FLOATING);
    let hits: Vec<u16> = (0..60)
        .filter(|x| floating.pin_button_contains(*x, 5))
        .collect();
    assert_eq!(hits, vec![45, 46, 47]);
    assert!(!floating.pin_button_contains(46, 6));
    let tiled = pane(10, 5, 40, 10, 0);
    assert!(!tiled.pin_button_contains(46, 5));
}

#[test]
fn only_an_unfocused_popup_leaves_the_rest_of_the_screen_alone() {
    let mut record = GeometryRecord {
        panes: vec![
            pane(0, 0, 40, 20, PANE_FOCUSED),
            PaneRect {
                x: 2,
                y: 2,
                cols: 10,
                rows: 3,
                flags: PANE_POPUP,
                ..PaneRect::default()
            },
        ],
    };
    assert!(record.claims_the_click(3, 3));
    assert!(!record.claims_the_click(20, 10));
    assert_eq!(record.pointer_at(3, 3, false), PointerKind::Arrow);
    assert_eq!(record.pointer_at(20, 10, false), PointerKind::Text);
    record.panes[1].flags |= PANE_FOCUSED;
    assert!(record.claims_the_click(20, 10));
    assert_eq!(record.pointer_at(20, 10, false), PointerKind::Arrow);
}

#[test]
fn a_geometry_record_shares_the_record_stream_with_graphics_records() {
    let record = GeometryRecord {
        panes: vec![pane(0, 0, 10, 5, PANE_FOCUSED)],
    };
    let mut builder = FrameBuilder::new(10, 5, 0);
    builder.push_graphics(&GraphicsRecord::Clear);
    builder.push_geometry(&record);
    builder.push_graphics(&GraphicsRecord::DeleteImage { id: 4 });
    let frame = builder.finish();

    let view = decode(&frame).unwrap();
    assert_eq!(view.geometry(), Some(record));
    assert_eq!(
        view.graphics(),
        vec![GraphicsRecord::Clear, GraphicsRecord::DeleteImage { id: 4 }]
    );
}

#[test]
fn a_frame_without_a_geometry_record_reports_none() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("ab"));
    builder.push_graphics(&GraphicsRecord::Clear);
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().geometry(), None);
}

#[test]
fn an_empty_geometry_record_survives_the_wire_as_an_empty_list() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_geometry(&GeometryRecord::default());
    let frame = builder.finish();
    assert_eq!(
        decode(&frame).unwrap().geometry(),
        Some(GeometryRecord::default())
    );
}

#[test]
fn a_geometry_record_that_names_more_panes_than_it_carries_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_geometry(&GeometryRecord {
        panes: vec![pane(0, 0, 4, 1, 0)],
    });
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at + GRAPHICS_RECORD_HEADER_LEN..at + GRAPHICS_RECORD_HEADER_LEN + 2]
        .copy_from_slice(&9u16.to_le_bytes());
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_geometry_record_declaring_a_shorter_entry_than_this_build_knows_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_geometry(&GeometryRecord {
        panes: vec![pane(0, 0, 4, 1, 0)],
    });
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at + GRAPHICS_RECORD_HEADER_LEN + 2..at + GRAPHICS_RECORD_HEADER_LEN + 4]
        .copy_from_slice(&8u16.to_le_bytes());
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn the_content_rectangle_is_the_outer_rectangle_less_its_frame_ring() {
    let framed = pane(10, 4, 20, 8, 0);
    assert_eq!(
        (
            framed.content_x(),
            framed.content_y(),
            framed.content_cols(),
            framed.content_rows()
        ),
        (11, 5, 18, 6)
    );
    assert!(framed.contains(10, 4));
    assert!(!framed.content_contains(10, 4));
    assert!(framed.content_contains(11, 5));
    assert!(framed.content_contains(28, 10));
    assert!(!framed.content_contains(29, 10));
    assert!(!framed.contains(30, 4));
}

#[test]
fn the_topmost_pane_owns_a_cell_two_panes_share() {
    let record = GeometryRecord {
        panes: vec![pane(0, 0, 20, 10, 0), pane(4, 2, 8, 4, PANE_FOCUSED)],
    };
    assert_eq!(record.content_pane_at(1, 1), Some(&record.panes[0]));
    assert_eq!(record.content_pane_at(6, 4), Some(&record.panes[1]));
    assert_eq!(record.content_pane_at(40, 40), None);
}

fn popup(x: u16, y: u16, cols: u16, rows: u16, flags: u8) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        flags: flags | PANE_POPUP,
        ..Default::default()
    }
}

#[test]
fn image_owner_looks_through_popups_to_the_pane_beneath() {
    let record = GeometryRecord {
        panes: vec![
            pane(0, 0, 20, 10, 0),
            pane(4, 2, 8, 4, PANE_FLOATING),
            popup(2, 1, 6, 3, 0),
            popup(10, 3, 6, 4, PANE_FOCUSED),
        ],
    };
    // The popup is the topmost rect at these cells, and still owns no image.
    assert_eq!(record.content_pane_at(3, 1), Some(&record.panes[2]));
    assert_eq!(record.image_owner_at(3, 1), Some(&record.panes[0]));
    assert_eq!(record.content_pane_at(6, 3), Some(&record.panes[2]));
    assert_eq!(record.image_owner_at(6, 3), Some(&record.panes[1]));
    assert_eq!(record.content_pane_at(10, 4), Some(&record.panes[3]));
    assert_eq!(record.image_owner_at(10, 4), Some(&record.panes[1]));
    // Outside every popup, ownership is the topmost pane's, as before.
    assert_eq!(record.image_owner_at(15, 8), Some(&record.panes[0]));
}

#[test]
fn image_owner_is_absent_where_only_a_popup_or_a_frame_covers_the_cell() {
    let record = GeometryRecord {
        panes: vec![pane(0, 0, 10, 6, 0), popup(12, 0, 6, 3, PANE_FOCUSED)],
    };
    assert_eq!(record.image_owner_at(13, 1), None);
    // The frame ring holds no content, so no image anchors there either.
    assert_eq!(record.image_owner_at(0, 0), None);
    assert_eq!(record.image_owner_at(1, 1), Some(&record.panes[0]));
    assert_eq!(GeometryRecord::default().image_owner_at(0, 0), None);
}

#[test]
fn clipping_a_pane_trims_the_rectangle_and_the_frame_ring_it_loses() {
    let framed = pane(0, 0, 20, 10, 0);
    let clipped = framed.clip_to(15, 10).unwrap();
    assert_eq!((clipped.x, clipped.cols), (0, 15));
    assert_eq!(clipped.right, 0);
    assert_eq!(clipped.left, 1);
    assert_eq!(clipped.content_cols(), 14);

    let clipped = framed.clip_to(20, 6).unwrap();
    assert_eq!((clipped.y, clipped.rows), (0, 6));
    assert_eq!(clipped.bottom, 0);
    assert_eq!(clipped.content_rows(), 5);

    assert_eq!(framed.clip_to(20, 10), Some(framed));
    assert_eq!(pane(30, 0, 10, 10, 0).clip_to(20, 10), None);
    assert_eq!(pane(0, 30, 10, 10, 0).clip_to(20, 10), None);
}

#[test]
fn clipping_a_record_drops_the_panes_the_viewport_cannot_show() {
    let record = GeometryRecord {
        panes: vec![
            pane(0, 0, 20, 10, 0),
            pane(20, 0, 20, 10, 0),
            pane(0, 10, 40, 10, 0),
        ],
    };
    let clipped = record.clip_to(30, 10);
    assert_eq!(clipped.panes.len(), 2);
    assert_eq!(clipped.panes[0].cols, 20);
    assert_eq!(clipped.panes[1].cols, 10);
}

#[test]
fn a_later_geometry_record_supersedes_an_earlier_one_in_the_overlay() {
    let first = GeometryRecord {
        panes: vec![pane(0, 0, 8, 4, PANE_FOCUSED)],
    };
    let second = GeometryRecord {
        panes: vec![pane(0, 0, 4, 4, 0), pane(4, 0, 4, 4, PANE_FOCUSED)],
    };

    let mut one = FrameBuilder::new(8, 4, 1);
    one.push_geometry(&first);
    one.push_graphics(&GraphicsRecord::Clear);
    let one = one.finish();

    let mut two = FrameBuilder::new(8, 4, 2);
    two.push_geometry(&second);
    let two = two.finish();

    let mut three = FrameBuilder::new(8, 4, 3);
    three.push_graphics(&GraphicsRecord::DeleteImage { id: 1 });
    let three = three.finish();

    let mut overlay = PendingOverlay::new(8, 4);
    assert!(!overlay.is_dirty());
    overlay.merge_frame(&decode(&one).unwrap());
    overlay.merge_frame(&decode(&two).unwrap());
    overlay.merge_frame(&decode(&three).unwrap());

    let drained = overlay.drain(4);
    let view = decode(&drained).unwrap();
    assert_eq!(view.geometry(), Some(second));
    assert_eq!(
        view.graphics(),
        vec![GraphicsRecord::Clear, GraphicsRecord::DeleteImage { id: 1 }]
    );
    assert!(!overlay.is_dirty());
}

#[test]
fn an_overlay_that_absorbed_only_a_geometry_record_is_dirty_and_drains_it_once() {
    let record = GeometryRecord {
        panes: vec![pane(0, 0, 8, 4, 0)],
    };
    let mut builder = FrameBuilder::new(8, 4, 1);
    builder.push_geometry(&record);
    let frame = builder.finish();

    let mut overlay = PendingOverlay::new(8, 4);
    overlay.merge_frame(&decode(&frame).unwrap());
    assert!(overlay.is_dirty());
    assert_eq!(decode(&overlay.drain(2)).unwrap().geometry(), Some(record));
    assert!(!overlay.is_dirty());
    assert_eq!(decode(&overlay.drain(3)).unwrap().geometry(), None);
}

fn link(id: u8, uri: &str) -> LinkEntry {
    LinkEntry {
        id,
        uri: uri.to_owned(),
    }
}

fn linked(character: char, id: u8) -> WireCell {
    WireCell {
        link: id,
        ..cell(character)
    }
}

#[test]
fn a_link_table_round_trips_every_entry_and_the_cells_that_name_them() {
    let record = LinkRecord {
        entries: vec![
            link(1, "https://example.com/one"),
            link(2, "mailto:someone@example.com"),
            link(255, ""),
        ],
    };
    let mut builder = FrameBuilder::new(6, 1, 7);
    builder.push_row(0, 0, &[linked('a', 1), linked('b', 2), cell('c')]);
    builder.push_links(&record);
    let frame = builder.finish();

    let view = decode(&frame).expect("the frame should decode");
    assert_eq!(view.links(), record);
    let cells = grid(6, 1, &frame);
    assert_eq!(cells[0].link, 1);
    assert_eq!(cells[1].link, 2);
    assert_eq!(cells[2].link, LINK_NONE);
    assert_eq!(cells[3].link, LINK_NONE);
}

#[test]
fn a_link_table_shares_the_record_stream_with_geometry_and_graphics() {
    let links = LinkRecord {
        entries: vec![link(3, "file:///tmp/x")],
    };
    let geometry = GeometryRecord {
        panes: vec![pane(0, 0, 8, 4, PANE_FRAMED)],
    };
    let mut builder = FrameBuilder::new(8, 4, 1);
    builder.push_geometry(&geometry);
    builder.push_links(&links);
    builder.extend_graphics([GraphicsRecord::Clear].iter());
    let frame = builder.finish();

    let view = decode(&frame).expect("the frame should decode");
    assert_eq!(view.links(), links);
    assert_eq!(view.geometry(), Some(geometry));
    assert_eq!(view.graphics(), vec![GraphicsRecord::Clear]);
}

#[test]
fn a_frame_without_a_link_table_reports_an_empty_one() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("abcd"));
    let frame = builder.finish();
    assert!(decode(&frame).unwrap().links().is_empty());
}

#[test]
fn an_empty_link_table_is_never_written_to_the_wire() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_links(&LinkRecord::default());
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().header().graphics_len, 0);
}

fn one_link_frame() -> (Vec<u8>, usize) {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_links(&LinkRecord {
        entries: vec![link(1, "https://example.com")],
    });
    let frame = builder.finish();
    let payload =
        decode(&frame).unwrap().header().graphics_offset as usize + GRAPHICS_RECORD_HEADER_LEN;
    (frame, payload)
}

#[test]
fn a_link_table_that_names_more_entries_than_it_carries_is_rejected() {
    let (mut frame, payload) = one_link_frame();
    frame[payload] = 2;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_link_entry_header_shorter_than_this_build_knows_is_rejected() {
    let (mut frame, payload) = one_link_frame();
    frame[payload + 2] = (LINK_ENTRY_HEADER_LEN - 1) as u8;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_link_entry_header_wider_than_this_build_knows_is_read_and_skipped() {
    let uri = "https://example.com/widened";
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u16.to_le_bytes());
    payload.extend_from_slice(&((LINK_ENTRY_HEADER_LEN + 4) as u16).to_le_bytes());
    put_u32(&mut payload, 0);
    payload.push(9);
    payload.push(0);
    payload.extend_from_slice(&(uri.len() as u16).to_le_bytes());
    payload.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    payload.extend_from_slice(uri.as_bytes());

    let record = LinkRecord::decode(&payload).expect("a widened entry should be readable");
    assert_eq!(record.entries, vec![link(9, uri)]);
}

#[test]
fn a_link_entry_claiming_the_no_link_id_is_rejected() {
    let (mut frame, payload) = one_link_frame();
    frame[payload + LINKS_HEADER_LEN] = LINK_NONE;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_link_entry_whose_uri_is_not_text_is_rejected() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u16.to_le_bytes());
    payload.extend_from_slice(&(LINK_ENTRY_HEADER_LEN as u16).to_le_bytes());
    put_u32(&mut payload, 0);
    payload.push(1);
    payload.push(0);
    payload.extend_from_slice(&2u16.to_le_bytes());
    payload.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(LinkRecord::decode(&payload), None);
}

#[test]
fn a_link_table_that_carries_no_entries_decodes_to_an_empty_one() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&(LINK_ENTRY_HEADER_LEN as u16).to_le_bytes());
    put_u32(&mut payload, 0);
    assert_eq!(LinkRecord::decode(&payload), Some(LinkRecord::default()));
}

#[test]
fn an_overlay_merges_link_tables_and_a_later_entry_supersedes_an_earlier_one() {
    let mut first = FrameBuilder::new(8, 2, 1);
    first.push_links(&LinkRecord {
        entries: vec![link(1, "https://first"), link(2, "https://kept")],
    });
    let mut second = FrameBuilder::new(8, 2, 2);
    second.push_links(&LinkRecord {
        entries: vec![link(1, "https://second")],
    });

    let mut overlay = PendingOverlay::new(8, 2);
    overlay.merge_frame(&decode(&first.finish()).unwrap());
    overlay.merge_frame(&decode(&second.finish()).unwrap());
    assert!(overlay.is_dirty());

    let drained = overlay.drain(3);
    assert_eq!(
        decode(&drained).unwrap().links().entries,
        vec![link(1, "https://second"), link(2, "https://kept")]
    );
    assert!(!overlay.is_dirty());
    let again = overlay.drain(4);
    assert!(decode(&again).unwrap().links().is_empty());
}

#[test]
fn a_drained_frame_carries_the_entry_a_later_row_still_names() {
    let mut first = FrameBuilder::new(4, 2, 1);
    first.push_row(0, 0, &[linked('a', 1), linked('b', 1)]);
    first.push_links(&LinkRecord {
        entries: vec![link(1, "https://example.com/held")],
    });
    let mut second = FrameBuilder::new(4, 2, 2);
    second.push_row(1, 0, &[linked('c', 1), linked('d', 1)]);

    let mut overlay = PendingOverlay::new(4, 2);
    overlay.merge_frame(&decode(&first.finish()).unwrap());
    overlay.merge_frame(&decode(&second.finish()).unwrap());

    let drained = overlay.drain(3);
    let view = decode(&drained).unwrap();
    assert_eq!(
        view.links().entries,
        vec![link(1, "https://example.com/held")],
        "the row that arrived later names an id only the earlier frame stated"
    );
    let mut cells = vec![WireCell::BLANK; 8];
    view.apply(&mut cells, 4, 2);
    assert_eq!(cells[0].link, 1);
    assert_eq!(cells[4].link, 1);
}

#[test]
fn an_overlay_drops_the_links_it_holds_when_it_absorbs_a_full_repaint() {
    let mut first = FrameBuilder::new(8, 2, 1);
    first.push_links(&LinkRecord {
        entries: vec![link(1, "https://before"), link(2, "https://gone")],
    });
    let mut second = FrameBuilder::new(8, 2, 2);
    second.set_full_repaint(true);
    second.push_links(&LinkRecord {
        entries: vec![link(1, "https://after")],
    });

    let mut overlay = PendingOverlay::new(8, 2);
    overlay.merge_frame(&decode(&first.finish()).unwrap());
    overlay.merge_frame(&decode(&second.finish()).unwrap());

    let drained = overlay.drain(3);
    assert_eq!(
        decode(&drained).unwrap().links().entries,
        vec![link(1, "https://after")]
    );
}

#[test]
fn applying_a_frame_to_a_differently_shaped_grid_writes_nothing() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_row(0, 0, &run("abcd"));
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    let mut destination = vec![WireCell::BLANK; 16];
    view.apply(&mut destination, 8, 2);
    assert!(destination.iter().all(|cell| *cell == WireCell::BLANK));
}

fn scroll(entries: &[(u16, i16)]) -> ScrollRecord {
    ScrollRecord {
        entries: entries
            .iter()
            .map(|&(pane, lines)| ScrollEntry { pane, lines })
            .collect(),
    }
}

#[test]
fn a_scroll_record_round_trips_every_entry() {
    let mut builder = FrameBuilder::new(8, 2, 1);
    builder.push_scroll(&scroll(&[(0, 5), (3, -2), (7, i16::MAX)]));
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    assert_eq!(view.header().version, WIRE_VERSION);
    assert_eq!(view.scroll(), scroll(&[(0, 5), (3, -2), (7, i16::MAX)]));
    assert_eq!(view.scroll().lines_for(3), Some(-2));
    assert_eq!(view.scroll().lines_for(1), None);
}

#[test]
fn a_scroll_record_shares_the_record_stream_with_geometry_and_links() {
    let mut builder = FrameBuilder::new(8, 2, 1);
    builder.push_geometry(&GeometryRecord {
        panes: vec![pane(0, 0, 8, 2, 0)],
    });
    builder.push_scroll(&scroll(&[(0, 1)]));
    builder.push_links(&LinkRecord {
        entries: vec![link(1, "https://example.com")],
    });
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    assert_eq!(view.geometry().unwrap().panes.len(), 1);
    assert_eq!(view.scroll(), scroll(&[(0, 1)]));
    assert_eq!(view.links().entries.len(), 1);
}

#[test]
fn an_empty_scroll_record_is_never_written_to_the_wire() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_scroll(&ScrollRecord::default());
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().header().graphics_len, 0);
}

#[test]
fn a_scroll_record_that_names_more_entries_than_it_carries_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_scroll(&scroll(&[(0, 1)]));
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at + GRAPHICS_RECORD_HEADER_LEN] = 2;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn a_scroll_record_declaring_a_shorter_entry_than_this_build_knows_is_rejected() {
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_scroll(&scroll(&[(0, 1)]));
    let mut frame = builder.finish();
    let at = decode(&frame).unwrap().header().graphics_offset as usize;
    frame[at + GRAPHICS_RECORD_HEADER_LEN + 2] = 2;
    assert_eq!(error_of(&frame), Some(DecodeError::BadGraphicsRecord));
}

#[test]
fn adding_to_a_scroll_record_sums_per_pane_and_drops_a_zero_sum() {
    let mut record = ScrollRecord::default();
    record.add(1, 3);
    record.add(2, -1);
    record.add(1, 2);
    assert_eq!(record, scroll(&[(1, 5), (2, -1)]));
    record.add(2, 1);
    assert_eq!(record, scroll(&[(1, 5)]));
    record.add(1, 0);
    assert_eq!(record, scroll(&[(1, 5)]));
}

fn scroll_frame(seq: u64, entries: &[(u16, i16)]) -> Vec<u8> {
    let mut builder = FrameBuilder::new(4, 2, seq);
    builder.push_row(0, 0, &run("ab"));
    builder.push_scroll(&scroll(entries));
    builder.finish()
}

#[test]
fn an_overlay_sums_the_scroll_hints_of_the_frames_it_absorbs_and_drains_them_once() {
    let mut overlay = PendingOverlay::new(4, 2);
    overlay.merge_frame(&decode(&scroll_frame(1, &[(0, 2), (1, -1)])).unwrap());
    overlay.merge_frame(&decode(&scroll_frame(2, &[(0, 3)])).unwrap());
    let drained = overlay.drain(3);
    assert_eq!(
        decode(&drained).unwrap().scroll(),
        scroll(&[(0, 5), (1, -1)])
    );
    let again = overlay.drain(4);
    assert!(decode(&again).unwrap().scroll().is_empty());
}

#[test]
fn an_overlay_that_absorbed_only_a_scroll_hint_is_dirty() {
    let mut builder = FrameBuilder::new(4, 2, 1);
    builder.push_scroll(&scroll(&[(0, 1)]));
    let mut overlay = PendingOverlay::new(4, 2);
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    overlay.merge_frame(&view);
    assert!(overlay.is_dirty());
}

#[test]
fn an_overlay_drops_held_scroll_hints_when_it_absorbs_new_geometry() {
    let mut overlay = PendingOverlay::new(4, 2);
    overlay.merge_frame(&decode(&scroll_frame(1, &[(0, 2)])).unwrap());
    let mut reshaped = FrameBuilder::new(4, 2, 2);
    reshaped.push_geometry(&GeometryRecord {
        panes: vec![pane(0, 0, 4, 2, 0)],
    });
    overlay.merge_frame(&decode(&reshaped.finish()).unwrap());
    overlay.merge_frame(&decode(&scroll_frame(3, &[(0, 1)])).unwrap());
    let drained = overlay.drain(4);
    let view = decode(&drained).unwrap();
    assert!(view.geometry().is_some());
    assert!(view.scroll().is_empty());
}

#[test]
fn an_overlay_drops_held_scroll_hints_when_it_absorbs_a_full_repaint() {
    let mut overlay = PendingOverlay::new(4, 2);
    overlay.merge_frame(&decode(&scroll_frame(1, &[(0, 2)])).unwrap());
    let mut repaint = FrameBuilder::new(4, 2, 2);
    repaint.set_full_repaint(true);
    overlay.merge_frame(&decode(&repaint.finish()).unwrap());
    let drained = overlay.drain(3);
    assert!(decode(&drained).unwrap().scroll().is_empty());
}

fn cluster_cell(builder: &mut FrameBuilder, text: &str, width: u8, attrs: u16) -> WireCell {
    WireCell {
        ch: builder.cluster(text).unwrap(),
        width,
        attrs,
        ..WireCell::BLANK
    }
}

fn texts(view: &FrameView<'_>, cells: &[WireCell]) -> Vec<String> {
    let clusters = view.clusters();
    cells
        .iter()
        .map(|c| c.text(&clusters).into_owned())
        .collect()
}

fn graphics_payload_with_clusters(entries: &[(u16, &[u8])]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(CLUSTER_ENTRY_HEADER_LEN as u16).to_le_bytes());
    put_u32(&mut payload, 0);
    for (id, text) in entries {
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.extend_from_slice(&(text.len() as u16).to_le_bytes());
        payload.extend_from_slice(text);
    }
    payload
}

#[test]
fn cluster_cells_groups_and_wide_cells_round_trip() {
    let mut builder = FrameBuilder::new(10, 2, 1);
    let family_head = cluster_cell(&mut builder, "\u{1F468}\u{200D}", 2, 0);
    let family_middle = cluster_cell(&mut builder, "\u{1F469}\u{200D}", 2, ATTR_GROUP_CONTINUE);
    let family_tail = WireCell {
        ch: '\u{1F467}' as u32,
        width: 2,
        attrs: ATTR_GROUP_CONTINUE,
        ..WireCell::BLANK
    };
    let filler = WireCell::BLANK;
    let wide = WireCell {
        ch: '\u{17D8}' as u32,
        width: 3,
        ..WireCell::BLANK
    };
    let row = vec![
        family_head,
        filler,
        family_middle,
        filler,
        family_tail,
        filler,
        wide,
        filler,
        filler,
    ];
    builder.push_row(0, 0, &row);
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    assert_eq!(view.header().version, WIRE_VERSION);
    let (_, cells) = view.rows().next().unwrap();
    assert_eq!(
        texts(&view, &cells),
        vec![
            "\u{1F468}\u{200D}",
            " ",
            "\u{1F469}\u{200D}",
            " ",
            "\u{1F467}",
            " ",
            "\u{17D8}",
            " ",
            " "
        ]
    );
    let continuations: Vec<bool> = cells.iter().map(|c| c.is_group_continuation()).collect();
    assert_eq!(
        continuations,
        vec![false, false, true, false, true, false, false, false, false]
    );
    assert_eq!(cells[6].width, 3);
    assert_eq!(cells[0].character(), ' ');
}

#[test]
fn a_frame_without_clusters_carries_no_cluster_record() {
    let mut builder = FrameBuilder::new(4, 1, 1);
    builder.push_row(0, 0, &run("abcd"));
    let frame = builder.finish();
    let view = decode(&frame).unwrap();
    assert!(view.clusters().is_empty());
    assert_eq!(view.header().graphics_len, 0);
}

#[test]
fn identical_cluster_texts_share_one_id_within_a_frame() {
    let mut builder = FrameBuilder::new(4, 1, 1);
    let first = builder.cluster("e\u{0301}").unwrap();
    let second = builder.cluster("e\u{0301}").unwrap();
    let third = builder.cluster("a\u{0301}").unwrap();
    assert_eq!(first, second);
    assert_ne!(first, third);
    let cells: Vec<WireCell> = [first, second, third]
        .iter()
        .map(|ch| WireCell {
            ch: *ch,
            ..WireCell::BLANK
        })
        .collect();
    builder.push_row(0, 0, &cells);
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().clusters().entries.len(), 2);
}

#[test]
fn version_three_frames_decode_but_may_not_carry_clusters() {
    let mut builder = FrameBuilder::new(4, 1, 1);
    builder.push_row(0, 0, &run("abcd"));
    let mut frame = builder.finish();
    frame[0] = 3;
    assert!(decode(&frame).is_ok());

    let mut builder = FrameBuilder::new(4, 1, 1);
    let cell = cluster_cell(&mut builder, "e\u{0301}", 1, 0);
    builder.push_row(0, 0, &[cell, cell, cell, cell]);
    let mut frame = builder.finish();
    frame[0] = 3;
    assert!(decode(&frame).is_err());
}

#[test]
fn malformed_cluster_records_are_rejected() {
    assert!(ClusterRecord::decode(&graphics_payload_with_clusters(&[(0, b"\xff\xfe")])).is_none());
    assert!(ClusterRecord::decode(&graphics_payload_with_clusters(&[(0, b"")])).is_none());
    assert!(
        ClusterRecord::decode(&graphics_payload_with_clusters(&[(0, b"ab"), (0, b"cd")])).is_none()
    );
    let oversize = vec![b'a'; MAX_CLUSTER_ENTRY_LEN + 1];
    assert!(ClusterRecord::decode(&graphics_payload_with_clusters(&[(0, &oversize)])).is_none());
    let entry = vec![b'a'; MAX_CLUSTER_ENTRY_LEN];
    let many: Vec<(u16, &[u8])> = (0..300u16).map(|id| (id, entry.as_slice())).collect();
    assert!(ClusterRecord::decode(&graphics_payload_with_clusters(&many)).is_none());
    assert_eq!(
        ClusterRecord::decode(&graphics_payload_with_clusters(&[(3, b"ok")]))
            .unwrap()
            .get(3),
        Some("ok")
    );
}

#[test]
fn a_cell_referring_to_a_missing_cluster_is_rejected() {
    let mut builder = FrameBuilder::new(2, 1, 1);
    let real = cluster_cell(&mut builder, "e\u{0301}", 1, 0);
    let missing = WireCell {
        ch: CLUSTER_CH_BASE + 7,
        ..WireCell::BLANK
    };
    builder.push_row(0, 0, &[real, missing]);
    assert!(decode(&builder.finish()).is_err());
}

#[test]
fn the_overlay_remaps_cluster_ids_from_several_frames() {
    let mut first = FrameBuilder::new(4, 2, 1);
    let a = cluster_cell(&mut first, "a\u{0301}", 1, 0);
    let b = cluster_cell(&mut first, "b\u{0301}", 1, 0);
    first.push_row(0, 0, &[a, b]);
    let first = first.finish();

    let mut second = FrameBuilder::new(4, 2, 2);
    let c = cluster_cell(&mut second, "c\u{0301}", 1, 0);
    let b_again = cluster_cell(&mut second, "b\u{0301}", 1, 0);
    second.push_row(1, 0, &[c, b_again]);
    let second = second.finish();

    let mut overlay = PendingOverlay::new(4, 2);
    overlay.merge_frame(&decode(&first).unwrap());
    overlay.merge_frame(&decode(&second).unwrap());
    let drained = overlay.drain(3);
    let view = decode(&drained).unwrap();
    let rows: Vec<(RowRecord, Vec<WireCell>)> = view.rows().collect();
    let row0 = rows.iter().find(|(r, _)| r.y == 0).unwrap();
    let row1 = rows.iter().find(|(r, _)| r.y == 1).unwrap();
    assert_eq!(texts(&view, &row0.1), vec!["a\u{0301}", "b\u{0301}"]);
    assert_eq!(texts(&view, &row1.1), vec!["c\u{0301}", "b\u{0301}"]);
    assert_eq!(view.clusters().entries.len(), 3);
}

#[test]
fn oversized_link_uris_are_omitted_without_corrupting_the_record() {
    let maximum = "a".repeat(MAX_LINK_URI_LEN);
    let record = LinkRecord {
        entries: vec![
            link(1, &"a".repeat(MAX_LINK_URI_LEN + 1)),
            link(2, &("界".to_owned() + &"a".repeat(MAX_LINK_URI_LEN - 1))),
            link(3, &maximum),
            link(4, "https://example.com"),
        ],
    };
    let mut builder = FrameBuilder::new(4, 1, 0);
    builder.push_links(&record);
    let frame = builder.finish();
    assert_eq!(decode(&frame).unwrap().links().entries, record.entries[2..]);
}

#[test]
fn pane_grid_compact_capacity_cluster_and_precise_hits() {
    let metrics = PaneMetrics {
        epoch: 2,
        revision: 1,
        normal: (8, 20),
        scaled: ScaledCells::compact((6, 16)),
    };
    let mut rect = PaneRect {
        cols: 82,
        rows: 26,
        top: 1,
        bottom: 1,
        left: 1,
        right: 1,
        ..Default::default()
    };
    assert_eq!(metrics.capacity(&rect, TextScale::NORMAL), Some((80, 24)));
    assert_eq!(metrics.capacity(&rect, TextScale::COMPACT), Some((106, 30)));
    rect.cols = 2;
    assert_eq!(metrics.capacity(&rect, TextScale::COMPACT), None);
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 2,
            rows: 1,
            ..Default::default()
        }],
    };
    let mut table = ClusterInterner::default();
    let c = WireCell {
        ch: table.intern("界\u{301}").unwrap(),
        width: 2,
        link: 1,
        attrs: ATTR_BOLD,
        ..Default::default()
    };
    let mut grids = PaneGrids {
        metrics,
        panes: vec![PaneGrid {
            token: 7,
            size: (2, 1),
            scale: TextScale::COMPACT,
            cells: vec![
                c,
                WireCell {
                    width: 0,
                    ..Default::default()
                },
            ],
            clusters: table.take(),
            ..Default::default()
        }],
    };
    let encode = |g: &PaneGrids| {
        let mut b = FrameBuilder::new(2, 1, 1);
        b.push_geometry(&geometry);
        b.push_links(&LinkRecord {
            entries: vec![LinkEntry {
                id: 1,
                uri: "link".into(),
            }],
        });
        b.push_pane_grids(g);
        b.finish()
    };
    assert_eq!(
        decode(&encode(&grids)).unwrap().pane_grids.as_ref(),
        Some(&grids)
    );
    let hit = |dx| {
        grids.local(
            &geometry,
            PaneMouse {
                epoch: 2,
                revision: 1,
                token: 7,
                dx,
                dy: 0,
                event: crate::mouse::MouseEvent::new_left_press_event(
                    crate::position::Position::new(0, 0),
                ),
            },
        )
    };
    assert_eq!(hit(5), Some(Some((0, 0))));
    assert_eq!(hit(6), Some(Some((1, 0))));
    assert_eq!(hit(8), None);
    let mut bytes = encode(&grids);
    bytes.pop();
    assert!(decode(&bytes).is_err());
    grids.panes[0].cursor = Some(CursorState {
        x: 2,
        ..Default::default()
    });
    assert!(decode(&encode(&grids)).is_err());
    grids.panes[0].cursor = None;
    grids.panes[0].size = (4097, 1);
    assert!(decode(&encode(&grids)).is_err());
    grids.panes[0].size = (2, 1);
    grids.panes[0].clusters.entries.clear();
    assert!(decode(&encode(&grids)).is_err());
}

#[test]
fn cell_density_sizes_a_grid_or_keeps_the_rectangle() {
    let density = CellDensity {
        normal: (8, 20),
        cell: (6, 16),
    };
    assert_eq!(density.grid_size(80, 24), Some((106, 30)));
    // A single cell has no room for a second compact one, but is still a grid.
    assert_eq!(density.grid_size(1, 1), Some((1, 1)));
    assert_eq!(density.grid_size(0, 24), None);
    assert_eq!(density.grid_size(80, 0), None);
    // The axis limit caps a gain, and never shrinks the grid below what is visible.
    assert_eq!(density.grid_size(4000, 1), Some((4096, 1)));
    assert_eq!(density.grid_size(4097, 24), None);
    // Larger cells leave a smaller grid, as long as one of them fits.
    let larger = CellDensity {
        normal: (8, 20),
        cell: (20, 50),
    };
    assert_eq!(larger.grid_size(80, 24), Some((32, 9)));
    assert_eq!(larger.grid_size(3, 3), Some((1, 1)));
    assert_eq!(larger.grid_size(2, 24), None);
    assert_eq!(larger.grid_size(80, 2), None);
    let taller = CellDensity {
        normal: (8, 20),
        cell: (8, 24),
    };
    assert_eq!(taller.grid_size(80, 24), Some((80, 20)));
    for (normal, cell) in [
        ((8, 20), (8, 20)),
        ((8, 20), (9, 16)),
        ((8, 20), (6, 21)),
        ((8, 20), (0, 16)),
        ((0, 20), (0, 16)),
        ((5000, 20), (6, 16)),
    ] {
        assert_eq!(CellDensity { normal, cell }.grid_size(80, 24), None);
    }
}

#[test]
fn pane_metrics_density_ignores_the_binding_and_needs_a_usable_report() {
    let metrics = PaneMetrics {
        epoch: 2,
        revision: 1,
        normal: (8, 20),
        scaled: ScaledCells::compact((6, 16)),
    };
    let density = metrics.density(TextScale::COMPACT);
    assert!(density.is_some());
    let rebound = PaneMetrics {
        epoch: 9,
        revision: 4,
        ..metrics
    };
    assert_eq!(rebound.density(TextScale::COMPACT), density);
    for unusable in [
        PaneMetrics {
            revision: 0,
            ..metrics
        },
        PaneMetrics {
            scaled: ScaledCells::compact((8, 20)),
            ..metrics
        },
    ] {
        assert_eq!(unusable.density(TextScale::COMPACT), None);
    }
}

/// Cells of 10 by 20 pixels scaled to each text size, rounded down.
fn scaled_metrics() -> PaneMetrics {
    PaneMetrics {
        epoch: 3,
        revision: 1,
        normal: (10, 20),
        scaled: ScaledCells::measure(|scale| (scale.percent() / 10, scale.percent() / 5)),
    }
}

#[test]
fn text_scales_ascend_around_normal_and_parse_only_their_own_steps() {
    let percents: Vec<_> = TextScale::all().map(TextScale::percent).collect();
    assert!(percents.is_sorted());
    assert_eq!(TextScale::NORMAL.percent(), 100);
    assert_eq!(TextScale::COMPACT.percent(), 80);
    assert_eq!(TextScale::default(), TextScale::NORMAL);
    for scale in TextScale::all() {
        assert_eq!(TextScale::from_percent(scale.percent()), Some(scale));
    }
    assert_eq!(TextScale::from_percent(85), None);
}

#[test]
fn next_text_scale_skips_sizes_that_look_the_same() {
    let scale = |percent| TextScale::from_percent(percent).unwrap();
    let steps = |metrics: PaneMetrics, from, larger| {
        std::iter::successors(metrics.next_scale(from, larger), |from| {
            metrics.next_scale(*from, larger)
        })
        .map(TextScale::percent)
        .collect::<Vec<_>>()
    };
    let metrics = scaled_metrics();
    assert_eq!(
        steps(metrics, TextScale::NORMAL, true),
        [110, 125, 150, 175, 200, 250, 300]
    );
    assert_eq!(
        steps(metrics, TextScale::NORMAL, false),
        [90, 80, 70, 60, 50]
    );
    assert_eq!(metrics.next_scale(scale(90), true), Some(TextScale::NORMAL));

    // Small fonts round several sizes to one cell.
    let coarse = PaneMetrics {
        normal: (3, 6),
        scaled: ScaledCells::measure(|scale| {
            let cell = (scale.percent() * 3 / 100).max(2);
            (cell, cell * 2)
        }),
        ..metrics
    };
    assert_eq!(steps(coarse, TextScale::NORMAL, false), [90]);
    assert_eq!(
        steps(coarse, scale(50), true),
        [100, 150, 175, 200, 250, 300]
    );
    // A choice that is drawn with normal cells steps on from normal.
    assert_eq!(coarse.next_scale(scale(110), true), Some(scale(150)));

    // An older window measures compact alone, and one without a report nothing.
    let old = PaneMetrics {
        scaled: ScaledCells::compact((8, 16)),
        ..metrics
    };
    assert_eq!(steps(old, TextScale::NORMAL, false), [80]);
    assert_eq!(steps(old, TextScale::COMPACT, true), [100]);
    assert_eq!(
        PaneMetrics::default().next_scale(TextScale::NORMAL, true),
        None
    );
}

#[test]
fn a_cell_on_the_wrong_side_of_normal_is_no_text_size() {
    let scale = |percent| TextScale::from_percent(percent).unwrap();
    let rect = PaneRect {
        cols: 40,
        rows: 20,
        ..Default::default()
    };
    // An older window rejects a compact grid of larger cells.
    let compact = PaneMetrics {
        normal: (8, 16),
        scaled: ScaledCells::compact((10, 20)),
        ..scaled_metrics()
    };
    assert!(compact.valid());
    assert_eq!(compact.density(TextScale::COMPACT), None);
    assert_eq!(compact.capacity(&rect, TextScale::COMPACT), None);
    assert_eq!(compact.next_scale(TextScale::NORMAL, true), None);

    // 60% measured larger than normal, 80% like normal and 125% smaller than it.
    let mixed = PaneMetrics {
        scaled: ScaledCells::measure(|scale| match scale.percent() {
            60 => (12, 24),
            80 => (10, 20),
            125 => (8, 16),
            percent => (percent / 10, percent / 5),
        }),
        ..scaled_metrics()
    };
    for percent in [60, 80, 125] {
        assert_eq!(mixed.density(scale(percent)), None);
        assert_eq!(mixed.capacity(&rect, scale(percent)), None);
    }
    let steps = |from, larger| {
        std::iter::successors(mixed.next_scale(from, larger), |from| {
            mixed.next_scale(*from, larger)
        })
        .map(TextScale::percent)
        .collect::<Vec<_>>()
    };
    assert_eq!(
        steps(scale(50), true),
        [70, 90, 100, 110, 150, 175, 200, 250, 300]
    );
    assert_eq!(
        steps(scale(300), false),
        [250, 200, 175, 150, 110, 100, 90, 70, 50]
    );
    // From a size drawn with normal cells, the steps go on from normal.
    assert_eq!(mixed.next_scale(scale(125), false), Some(scale(90)));
}

#[test]
fn pane_grids_carry_each_panes_scale_only_to_a_window_that_measured_it() {
    let rect = |x| PaneRect {
        x,
        cols: 10,
        rows: 4,
        ..Default::default()
    };
    let geometry = GeometryRecord {
        panes: vec![rect(0), rect(10), rect(20)],
    };
    let grids = |metrics: PaneMetrics, scales: [TextScale; 3]| PaneGrids {
        metrics,
        panes: (1..)
            .zip(scales)
            .zip(&geometry.panes)
            .map(|((token, scale), rect)| {
                let size = metrics.capacity(rect, scale).unwrap();
                PaneGrid {
                    token,
                    scale,
                    size,
                    cells: vec![WireCell::BLANK; usize::from(size.0) * usize::from(size.1)],
                    ..Default::default()
                }
            })
            .collect(),
    };
    let record = |grids: &PaneGrids| {
        let mut builder = FrameBuilder::new(30, 4, 1);
        builder.push_geometry(&geometry);
        builder.push_pane_grids(grids);
        builder.finish()
    };
    let scale = |percent| TextScale::from_percent(percent).unwrap();
    let all = grids(scaled_metrics(), [scale(50), TextScale::NORMAL, scale(200)]);
    assert_eq!(all.panes[0].size, (20, 8));
    assert_eq!(all.panes[2].size, (5, 2));
    let bytes = record(&all);
    assert_eq!(decode(&bytes).unwrap().pane_grids.as_ref(), Some(&all));

    // The record of an older window has no tail: the scaled one ends in the cells and scales.
    let compact = PaneMetrics {
        scaled: ScaledCells::compact((8, 16)),
        ..scaled_metrics()
    };
    let old = grids(
        compact,
        [TextScale::COMPACT, TextScale::NORMAL, TextScale::COMPACT],
    );
    assert_eq!(
        decode(&record(&old)).unwrap().pane_grids.as_ref(),
        Some(&old)
    );
    let same = grids(
        scaled_metrics(),
        [TextScale::COMPACT, TextScale::NORMAL, TextScale::COMPACT],
    );
    let tail = 1 + TextScale::COUNT * 4 + 3;
    assert_eq!(record(&same).len(), record(&old).len() + tail);

    // The tail ends in one scale for each pane, after the largest cell.
    let largest = scaled_metrics().cell(scale(300));
    let mut last = [largest.0.to_le_bytes(), largest.1.to_le_bytes()].concat();
    last.extend([0, 5, 10]);
    let found = bytes.windows(last.len()).rposition(|part| part == last);
    let end = found.unwrap() + last.len();
    let normal = end - 3 - (TextScale::COUNT - 5) * 4;
    for (at, value) in [
        (end - 1, TextScale::COUNT as u8),
        // A pane without its own cells, and one with them, that say otherwise.
        (end - 1, 5),
        (end - 2, 6),
        // Another scale does not fit the grid.
        (end - 1, 11),
        (end - tail, TextScale::COUNT as u8 + 1),
        // The normal cell differs from the head's.
        (normal, 11),
    ] {
        let mut bytes = bytes.clone();
        assert_ne!(bytes[at], value);
        bytes[at] = value;
        assert!(decode(&bytes).is_err(), "{at} {value}");
    }
}

#[test]
fn a_pointer_in_larger_cells_projects_onto_them() {
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 10,
            rows: 5,
            ..Default::default()
        }],
    };
    let metrics = scaled_metrics();
    let scale = TextScale::from_percent(200).unwrap();
    let size = metrics.capacity(&geometry.panes[0], scale).unwrap();
    assert_eq!(size, (5, 2));
    let grids = PaneGrids {
        metrics,
        panes: vec![PaneGrid {
            token: 7,
            scale,
            size,
            ..Default::default()
        }],
    };
    let local = |x, y| {
        let pointer = PaneMouse {
            epoch: 3,
            revision: 1,
            token: 7,
            dx: 9,
            dy: 19,
            event: crate::mouse::MouseEvent::new_left_press_event(crate::position::Position::new(
                y, x,
            )),
        };
        grids.local(&geometry, pointer)
    };
    assert_eq!(local(0, 0), Some(Some((0, 0))));
    assert_eq!(local(1, 1), Some(Some((0, 0))));
    assert_eq!(local(2, 2), Some(Some((1, 1))));
    assert_eq!(local(9, 3), Some(Some((4, 1))));
    // Half a cell is left at the bottom.
    assert_eq!(local(9, 4), None);
}

/// One framed pane of 10 by 6 cells with its compact grid, on a client that shows 8x16 pixel
/// cells normally and 4x8 compact.
mod compact_panes {
    use super::*;
    use crate::{mouse::MouseEvent, position::Position};

    const METRICS: PaneMetrics = PaneMetrics {
        epoch: 3,
        revision: 1,
        normal: (8, 16),
        scaled: ScaledCells::compact((4, 8)),
    };

    fn framed() -> PaneRect {
        PaneRect {
            x: 2,
            y: 1,
            cols: 10,
            rows: 6,
            top: 1,
            bottom: 1,
            left: 1,
            right: 1,
            ..Default::default()
        }
    }

    fn grid(rect: &PaneRect, header: u8) -> PaneGrid {
        let size = METRICS
            .capacity(&rect.below_header(header).unwrap(), TextScale::COMPACT)
            .unwrap();
        PaneGrid {
            token: 7,
            scale: TextScale::COMPACT,
            changeable: true,
            header,
            size,
            cells: vec![WireCell::BLANK; usize::from(size.0) * usize::from(size.1)],
            ..Default::default()
        }
    }

    fn frame(size: (u16, u16), rect: PaneRect, pane: PaneGrid) -> Vec<u8> {
        let mut builder = FrameBuilder::new(size.0, size.1, 1);
        builder.push_geometry(&GeometryRecord { panes: vec![rect] });
        builder.push_pane_grids(&PaneGrids {
            metrics: METRICS,
            panes: vec![pane],
        });
        builder.finish()
    }

    fn decoded(size: (u16, u16), rect: PaneRect, pane: PaneGrid) -> Option<PaneGrid> {
        decode(&frame(size, rect, pane))
            .ok()?
            .pane_grids?
            .panes
            .pop()
    }

    #[test]
    fn compact_pane_entries_round_trip_flags_and_header_rows() {
        for header in 0..3 {
            let pane = grid(&framed(), header);
            assert_eq!(pane.size, (16, 2 * (4 - u16::from(header))));
            assert_eq!(decoded((20, 10), framed(), pane.clone()), Some(pane));
        }
        let bar = PaneGrid {
            bar: true,
            ..grid(&framed(), 0)
        };
        assert!(bar.unchanged().bar && !bar.token_only().bar);
        assert!(!bar.same_binding(&grid(&framed(), 0)));
        assert_eq!(decoded((20, 10), framed(), bar.clone()), Some(bar));
        // A pane says that there are groups whether or not it has cells of its own.
        let groups = PaneGrid {
            tab_groups: true,
            ..grid(&framed(), 0)
        };
        assert!(groups.unchanged().tab_groups && groups.token_only().tab_groups);
        assert!(!groups.same_binding(&grid(&framed(), 0)));
        for groups in [groups.token_only(), groups] {
            assert_eq!(decoded((20, 10), framed(), groups.clone()), Some(groups));
        }
        let token_only = grid(&framed(), 1).token_only();
        assert!(token_only.changeable && !token_only.has_grid());
        assert_eq!(
            decoded((20, 10), framed(), token_only.clone()),
            Some(token_only)
        );
        // A header that leaves no content, and flags or rows without a grid.
        let mut whole = grid(&framed(), 1);
        whole.header = 4;
        assert_eq!(decoded((20, 10), framed(), whole), None);
        let bare = PaneGrid {
            token: 7,
            ..Default::default()
        };
        for invalid in [
            PaneGrid {
                header: 1,
                ..bare.clone()
            },
            PaneGrid {
                scale: TextScale::COMPACT,
                ..bare.clone()
            },
            PaneGrid {
                bar: true,
                ..bare.clone()
            },
        ] {
            assert_eq!(decoded((20, 10), framed(), invalid), None);
        }
        let popup = PaneRect {
            flags: PANE_POPUP,
            ..framed()
        };
        assert!(decoded((20, 10), popup, PaneGrid::default()).is_some());
        let changeable = PaneGrid {
            changeable: true,
            ..Default::default()
        };
        assert_eq!(decoded((20, 10), popup, changeable), None);
    }

    #[test]
    fn compact_pane_entries_reject_unknown_flags() {
        let changeable = grid(&framed(), 0).token_only();
        let plain = PaneGrid {
            changeable: false,
            ..changeable.clone()
        };
        let known = frame((20, 10), framed(), changeable);
        // The flags byte is the only one that differs.
        let flags = known
            .iter()
            .zip(&frame((20, 10), framed(), plain))
            .position(|(a, b)| a != b)
            .unwrap();
        assert!(decode(&known).is_ok());
        for unknown in [16u8, 0x80] {
            let mut bytes = known.clone();
            bytes[flags] |= unknown;
            assert!(decode(&bytes).is_err(), "flag {unknown:#x}");
        }
    }

    #[test]
    fn compact_rows_split_at_a_notch_bands_edge_only_if_none_is_lost() {
        let density = CellDensity {
            normal: (10, 20),
            cell: (8, 16),
        };
        for (rows, band, split) in [
            (1, 0, Some((0, 1))),
            (1, 1, Some((1, 0))),
            (2, 2, Some((2, 0))),
            (3, 3, Some((3, 0))),
            (4, 4, Some((5, 0))),
            // Tab groups, with a band of one row.
            (2, 1, Some((1, 1))),
            // A band taller than the bar.
            (1, 3, Some((1, 0))),
            (4, 2, None),
        ] {
            assert_eq!(density.band_split(rows, band), split, "{rows} {band}");
            if let Some((above, below)) = split {
                assert_eq!(density.grid_size(1, rows), Some((1, above + below)));
            }
        }
        assert_eq!(density.columns(4, 8), (5, 10));
        assert_eq!(density.columns(3, 7), (3, 9));
        let same = CellDensity {
            cell: density.normal,
            ..density
        };
        assert_eq!(same.band_split(1, 1), None);
    }

    #[test]
    fn compact_pane_grid_must_fit_the_rect_the_window_receives() {
        let unclipped = framed();
        for (header, clip) in [(0, (9, 20)), (0, (20, 5)), (1, (20, 5)), (2, (9, 5))] {
            let clipped = unclipped.clip_to(clip.0, clip.1).unwrap();
            let fitting = grid(&clipped, header);
            let stale = grid(&unclipped, header);
            assert_ne!(fitting.size, stale.size, "{header} {clip:?}");
            assert!(
                decoded(clip, clipped, fitting).is_some(),
                "{header} {clip:?}"
            );
            assert_eq!(decoded(clip, clipped, stale), None, "{header} {clip:?}");
        }
        // Losing only the bottom frame row leaves the content whole.
        let clipped = unclipped.clip_to(20, 6).unwrap();
        assert!(decoded((20, 6), clipped, grid(&unclipped, 0)).is_some());
    }

    #[test]
    fn compact_pane_presses_need_a_cell_while_drags_project_past_the_edges() {
        // Compact cells of 5x7 leave trailing pixels: 64x64 holds 12 by 9 cells.
        let metrics = PaneMetrics {
            scaled: ScaledCells::compact((5, 7)),
            ..METRICS
        };
        let geometry = GeometryRecord {
            panes: vec![
                framed(),
                PaneRect {
                    x: 12,
                    y: 1,
                    cols: 4,
                    rows: 6,
                    ..Default::default()
                },
            ],
        };
        let size = metrics
            .capacity(&geometry.panes[0], TextScale::COMPACT)
            .unwrap();
        assert_eq!(size, (12, 9));
        let grids = PaneGrids {
            metrics,
            panes: vec![
                PaneGrid {
                    token: 7,
                    scale: TextScale::COMPACT,
                    size,
                    ..Default::default()
                },
                PaneGrid {
                    token: 8,
                    ..Default::default()
                },
            ],
        };
        let mouse = |x: u16, y: i32, (dx, dy): (u16, u16)| PaneMouse {
            epoch: 3,
            revision: 1,
            token: grids.target(&geometry, x, y as u16),
            dx,
            dy,
            event: MouseEvent::new_left_press_event(Position::new(y, x)),
        };
        let local = |m| grids.local(&geometry, m);
        let project = |m| grids.project(&geometry, m, 7);
        // The content starts at column 3, row 2. Its first cells, and its last ones.
        assert_eq!(local(mouse(3, 2, (4, 6))), Some(Some((0, 0))));
        assert_eq!(local(mouse(3, 2, (5, 7))), Some(Some((1, 1))));
        assert_eq!(local(mouse(10, 5, (3, 14))), Some(Some((11, 8))));
        // Trailing pixels, on the right and at the bottom.
        assert_eq!(local(mouse(10, 5, (4, 0))), None);
        assert_eq!(project(mouse(10, 5, (4, 0))), Some((12, 6)));
        assert_eq!(local(mouse(3, 5, (0, 15))), None);
        assert_eq!(project(mouse(3, 5, (0, 15))), Some((0, 9)));
        // Frames and other panes route by the outer cell, and a drag projects from there.
        assert_eq!(local(mouse(2, 1, (0, 0))), Some(None));
        assert_eq!(project(mouse(2, 1, (0, 0))), Some((-2, -3)));
        assert_eq!(local(mouse(13, 3, (0, 0))), Some(None));
        assert_eq!(project(mouse(13, 3, (0, 0))), Some((16, 2)));
        // Neither accepts a pointer measured against other grids.
        let stale = PaneMouse {
            epoch: 2,
            ..mouse(3, 2, (0, 0))
        };
        assert_eq!((local(stale), project(stale)), (None, None));
    }
}

#[test]
fn button_marks_round_trip_beside_the_other_attributes() {
    let others = !BUTTON_MASK;
    let mut seen = std::collections::HashSet::new();
    for bits in 0..8 {
        let mark = ButtonCell {
            pressed: bits & 1 != 0,
            alternate: bits & 2 != 0,
            joined: bits & 4 != 0,
        };
        assert_eq!(mark.attrs() & others, 0);
        let mut cell = cell('a');
        cell.attrs = others;
        assert_eq!(cell.button(), None);
        cell.attrs |= mark.attrs();
        // A pressed, joined cell does not tell its neighbors apart.
        let expected = ButtonCell {
            alternate: mark.alternate && !(mark.pressed && mark.joined),
            ..mark
        };
        assert_eq!(cell.button(), Some(expected));
        assert!(cell.is_group_continuation() && cell.has(ATTR_THEME_BACKGROUND));
        seen.insert(mark.attrs());
    }
    assert_eq!(seen.len(), 7);
}

mod title_rows {
    use super::*;

    fn geometry() -> GeometryRecord {
        GeometryRecord {
            panes: vec![
                PaneRect {
                    cols: 20,
                    rows: 4,
                    ..Default::default()
                },
                PaneRect {
                    x: 2,
                    y: 2,
                    cols: 4,
                    rows: 1,
                    flags: PANE_POPUP,
                    ..Default::default()
                },
            ],
        }
    }

    fn titles() -> TitleRows {
        let mut clusters = ClusterInterner::default();
        let mut cells = vec![WireCell::BLANK; 20];
        cells[0].ch = 't' as u32;
        cells[1].ch = clusters.intern("e\u{301}").unwrap();
        TitleRows {
            scale: TextScale::COMPACT,
            normal: (10, 20),
            cell: (8, 16),
            rows: vec![TitleRow {
                pane: 0,
                x: 1,
                y: 1,
                cols: 16,
                width: 20,
                cells,
                clusters: clusters.take(),
            }],
        }
    }

    fn frame(titles: &TitleRows) -> Vec<u8> {
        let mut builder = FrameBuilder::new(20, 4, 1);
        builder.push_geometry(&geometry());
        let mut bytes = builder.finish();
        assert!(titles.append(&mut bytes));
        bytes
    }

    #[test]
    fn titles_round_trip_and_leave_out_what_the_window_has() {
        let all = titles();
        let bytes = frame(&all);
        assert_eq!(decode(&bytes).unwrap().title_rows, Some(all.clone()));

        // Two rows of these cells would fit in the frame's row. A title still has one.
        let mut half = all.clone();
        (half.scale, half.cell) = (TextScale::from_percent(50).unwrap(), (5, 10));
        half.rows[0].width = 32;
        half.rows[0].cells.resize(32, WireCell::BLANK);
        assert_eq!(decode(&frame(&half)).unwrap().title_rows, Some(half));

        let mut next = all.clone();
        next.rows.push(TitleRow {
            y: 2,
            ..all.rows[0].clone()
        });
        let delta = next.since(&all);
        assert!(delta.rows[0].cells.is_empty() && !delta.rows[1].cells.is_empty());
        let received = decode(&frame(&delta)).unwrap().title_rows.unwrap();
        assert_eq!(received.clone().complete(Some(&all)), Some(next.clone()));
        // The window has nothing to complete these from.
        assert_eq!(received.clone().complete(None), None);
        let other_cells = TitleRows {
            cell: (9, 18),
            ..all.clone()
        };
        assert_eq!(received.complete(Some(&other_cells)), None);
        // Cells of another size are all new.
        assert_eq!(next.since(&other_cells), next);
    }

    #[test]
    fn titles_that_do_not_fit_the_frame_are_rejected() {
        type Change = fn(&mut TitleRows);
        let changes: [(&str, Change); 9] = [
            ("unknown pane", |t| t.rows[0].pane = 2),
            ("popup", |t| t.rows[0].pane = 1),
            ("below the frame", |t| t.rows[0].y = 4),
            ("past the right edge", |t| t.rows[0].x = 5),
            ("overflowing", |t| t.rows[0].x = u16::MAX),
            ("other width", |t| t.cell = (9, 16)),
            ("cell without a size", |t| t.cell = (0, 0)),
            ("unknown cluster", |t| {
                t.rows[0].clusters = Default::default()
            }),
            ("link", |t| t.rows[0].cells[3].link = 1),
        ];
        for (what, change) in changes {
            let mut titles = titles();
            change(&mut titles);
            assert!(decode(&frame(&titles)).is_err(), "{what}");
        }
        // Cut short anywhere, the record does not decode.
        let bytes = {
            let mut builder = FrameBuilder::new(0, 0, 0);
            builder.push_title_rows(&titles());
            builder.graphics[GRAPHICS_RECORD_HEADER_LEN..].to_vec()
        };
        let whole = (0..bytes.len())
            .filter(|len| super::super::TitleRows::decode(&bytes[..*len]).is_some())
            .count();
        assert!(whole <= 3, "only the padding can be missing");
    }
}

mod input_ack {
    use super::*;

    fn frame(records: &[(u8, &[u8])]) -> Vec<u8> {
        let mut builder = FrameBuilder::new(4, 1, 1);
        for (medium, payload) in records {
            builder.push_record(RECORD_KIND_INPUT_ACK, *medium, |out| {
                out.extend_from_slice(payload)
            });
        }
        builder.finish()
    }

    #[test]
    fn an_input_ack_round_trips_beside_other_records() {
        for count in [1, u64::from(u32::MAX) + 1, u64::MAX] {
            let mut builder = FrameBuilder::new(4, 1, 1);
            builder.push_graphics(&GraphicsRecord::Clear);
            builder.push_input_ack(count);
            builder.push_graphics(&GraphicsRecord::TransferCancel { transfer_id: 3 });
            let bytes = builder.finish();
            let view = decode(&bytes).unwrap();
            assert_eq!(view.input_ack, Some(count));
            assert_eq!(view.graphics().len(), 2);
        }
        let bytes = FrameBuilder::new(4, 1, 1).finish();
        assert_eq!(decode(&bytes).unwrap().input_ack, None);
    }

    #[test]
    fn a_malformed_input_ack_is_rejected() {
        const INLINE: u8 = GRAPHICS_MEDIUM_INLINE;
        let count = 7u64.to_le_bytes();
        let good = frame(&[(INLINE, &count)]);
        assert_eq!(decode(&good).unwrap().input_ack, Some(7));
        let mut old = good;
        old[0] = 3;
        let long = [&count[..], &[0]].concat();
        for (what, bytes) in [
            ("older frame", old),
            ("two records", frame(&[(INLINE, &count), (INLINE, &count)])),
            ("medium", frame(&[(GRAPHICS_MEDIUM_SHARED_FILE, &count)])),
            ("empty", frame(&[(INLINE, &[])])),
            ("short", frame(&[(INLINE, &count[..7])])),
            ("long", frame(&[(INLINE, &long)])),
            ("zero", frame(&[(INLINE, &[0; 8])])),
        ] {
            assert_eq!(
                error_of(&bytes),
                Some(DecodeError::BadGraphicsRecord),
                "{what}"
            );
        }
    }
}

#[test]
fn navigation_metadata_plugin_tokens_are_optional_for_older_peers() {
    #[derive(serde::Deserialize, serde::Serialize)]
    struct LegacyNavigation {
        active: String,
        order: Vec<String>,
        shortcuts: Vec<(crate::keys::KeyWithModifier, NavigationAction)>,
        bars: Vec<(u64, Vec<crate::tab_bar::TabHit>)>,
    }

    let legacy = br#"{"active":"a","order":["a"],"shortcuts":[],"bars":[]}"#;
    let mut nav = Navigation::decode(legacy).unwrap();
    assert!(nav.non_navigation_plugins.is_empty());
    assert!(!nav.quic_tooltip);
    assert_eq!(serde_json::to_vec(&nav).unwrap(), legacy);
    nav.non_navigation_plugins.push(9);
    let status_only = br#"{"active":"a","order":["a"],"shortcuts":[],"bars":[],"status_bars":[9]}"#;
    assert_eq!(Navigation::decode(status_only).unwrap(), nav);
    nav.redirects = Some(vec![]);
    nav.held_prefix = true;
    nav.quic_tooltip = true;
    let bytes = serde_json::to_vec(&nav).unwrap();
    let old: LegacyNavigation = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(serde_json::to_vec(&old).unwrap(), legacy);
    assert_eq!(Navigation::decode(&bytes), Some(nav));
}

mod locked {
    use super::*;

    fn frame(records: &[(u8, &[u8])]) -> Vec<u8> {
        let mut builder = FrameBuilder::new(4, 1, 1);
        for (medium, payload) in records {
            builder.push_record(RECORD_KIND_LOCKED, *medium, |out| {
                out.extend_from_slice(payload)
            });
        }
        builder.finish()
    }

    #[test]
    fn a_report_of_locked_mode_round_trips_beside_other_records() {
        for locked in [false, true] {
            let mut builder = FrameBuilder::new(4, 1, 1);
            builder.push_input_ack(5);
            builder.push_locked(locked);
            builder.push_graphics(&GraphicsRecord::Clear);
            let bytes = builder.finish();
            let view = decode(&bytes).unwrap();
            assert_eq!((view.locked, view.input_ack), (Some(locked), Some(5)));
            assert_eq!(view.graphics(), [GraphicsRecord::Clear]);
        }
        assert_eq!(decode(&frame(&[])).unwrap().locked, None);
    }

    #[test]
    fn a_malformed_report_of_locked_mode_is_rejected() {
        const INLINE: u8 = GRAPHICS_MEDIUM_INLINE;
        let good = frame(&[(INLINE, &[1])]);
        assert_eq!(decode(&good).unwrap().locked, Some(true));
        let mut old = good;
        old[0] = 3;
        for (what, bytes) in [
            ("older frame", old),
            ("two records", frame(&[(INLINE, &[1]), (INLINE, &[1])])),
            ("medium", frame(&[(GRAPHICS_MEDIUM_SHARED_FILE, &[1])])),
            ("empty", frame(&[(INLINE, &[])])),
            ("long", frame(&[(INLINE, &[1, 0])])),
            ("another value", frame(&[(INLINE, &[2])])),
        ] {
            assert_eq!(
                error_of(&bytes),
                Some(DecodeError::BadGraphicsRecord),
                "{what}"
            );
        }
    }
}

mod pane_headers {
    use super::*;

    /// A frame with this many panes and the given header records.
    fn frame(panes: usize, records: &[(u8, &[u8])]) -> Vec<u8> {
        let mut builder = FrameBuilder::new(4, 1, 1);
        builder.push_geometry(&GeometryRecord {
            panes: vec![PaneRect::default(); panes],
        });
        for (medium, payload) in records {
            builder.push_record(RECORD_KIND_PANE_HEADERS, *medium, |out| {
                out.extend_from_slice(payload)
            });
        }
        builder.finish()
    }

    #[test]
    fn pane_headers_round_trip_beside_associations() {
        let association = PaneAssociation {
            pane: 2,
            terminal: crate::internal_ids::TerminalId::new(4),
            supervisor: *b"0123456789ab",
        };
        for panes in [vec![], vec![2], vec![0, 1, 299]] {
            let mut builder = FrameBuilder::new(4, 1, 1);
            builder.push_geometry(&GeometryRecord {
                panes: vec![PaneRect::default(); 300],
            });
            builder.push_pane_associations(&[association]);
            builder.push_pane_headers(&panes);
            let bytes = builder.finish();
            let view = decode(&bytes).unwrap();
            assert_eq!(view.pane_headers(), panes);
            assert_eq!(view.pane_associations(), [association]);
        }
    }

    #[test]
    fn malformed_pane_headers_are_rejected() {
        const INLINE: u8 = GRAPHICS_MEDIUM_INLINE;
        let good = frame(2, &[(INLINE, &[0, 0, 1, 0])]);
        assert_eq!(decode(&good).unwrap().pane_headers(), [0, 1]);
        let mut old = good;
        old[0] = 3;
        assert!(decode(&old).is_err(), "version 3");
        type Records<'a> = &'a [(u8, &'a [u8])];
        let cases: [(&str, usize, Records<'_>); 8] = [
            ("empty", 2, &[(INLINE, &[])]),
            ("half an entry", 2, &[(INLINE, &[0, 0, 1])]),
            ("twice the same", 2, &[(INLINE, &[1, 0, 1, 0])]),
            ("descending", 2, &[(INLINE, &[1, 0, 0, 0])]),
            ("not in the geometry", 2, &[(INLINE, &[2, 0])]),
            ("no geometry", 0, &[(INLINE, &[0, 0])]),
            ("two records", 2, &[(INLINE, &[0, 0]), (INLINE, &[1, 0])]),
            ("other medium", 2, &[(GRAPHICS_MEDIUM_SHARED_FILE, &[0, 0])]),
        ];
        for (what, panes, records) in cases {
            assert!(decode(&frame(panes, records)).is_err(), "{what}");
        }
    }
}

mod app_panes {
    use super::*;
    use crate::{app_pane::AppPaneId, internal_ids::TerminalId};

    /// A frame with this many panes and the given records about apps.
    fn frame(panes: usize, records: &[(u8, &[u8])]) -> Vec<u8> {
        let mut builder = FrameBuilder::new(4, 1, 1);
        builder.push_geometry(&GeometryRecord {
            panes: vec![PaneRect::default(); panes],
        });
        for (medium, payload) in records {
            builder.push_record(RECORD_KIND_APP_PANES, *medium, |out| {
                out.extend_from_slice(payload)
            });
        }
        builder.finish()
    }

    fn entry(app: u8, kind: u8, pane: u8, terminal: u8) -> [u8; 16] {
        let mut entry = [0; 16];
        (entry[0], entry[8], entry[10], entry[12]) = (app, kind, pane, terminal);
        entry
    }

    fn payload(entries: &[[u8; 16]]) -> Vec<u8> {
        let mut payload = 7u64.to_le_bytes().to_vec();
        payload.extend(entries.as_flattened());
        payload
    }

    #[test]
    fn app_pane_places_round_trip() {
        let terminal = TerminalId::new(70_000);
        let places = [
            AppPanePlace::Visible { pane: 2, terminal },
            AppPanePlace::Hidden { terminal },
            AppPanePlace::Missing,
            AppPanePlace::Visible {
                pane: 0,
                terminal: TerminalId::new(1),
            },
        ];
        for count in 0..=places.len() {
            let panes = AppPanes {
                question: u64::MAX,
                apps: [9, u64::MAX - 1, 1, u64::MAX]
                    .into_iter()
                    .map(AppPaneId::new)
                    .zip(places)
                    .take(count)
                    .collect(),
            };
            let mut builder = FrameBuilder::new(4, 1, 1);
            builder.push_geometry(&GeometryRecord {
                panes: vec![PaneRect::default(); 3],
            });
            builder.push_app_panes(&panes);
            let bytes = builder.finish();
            let view = decode(&bytes).unwrap();
            assert_eq!(view.app_panes.as_ref(), Some(&panes));
            let visible: Vec<_> = panes
                .visible()
                .map(|(app, pane, _)| (app.get(), pane))
                .collect();
            let expected: &[(u64, u16)] = match count {
                0 => &[],
                4 => &[(9, 2), (u64::MAX, 0)],
                _ => &[(9, 2)],
            };
            assert_eq!(visible, expected);
        }
        assert_eq!(decode(&frame(1, &[])).unwrap().app_panes, None);
    }

    #[test]
    fn app_pane_records_that_are_malformed_are_rejected() {
        const INLINE: u8 = GRAPHICS_MEDIUM_INLINE;
        let good = payload(&[entry(1, 0, 1, 4), entry(2, 1, 0, 5), entry(3, 2, 0, 0)]);
        let bytes = frame(2, &[(INLINE, &good)]);
        assert_eq!(decode(&bytes).unwrap().app_panes.unwrap().apps.len(), 3);
        let mut old = bytes;
        old[0] = 3;
        assert!(decode(&old).is_err(), "version 3");
        let mut flagged = entry(1, 1, 0, 4);
        flagged[9] = 1;
        let many: Vec<_> = (0..=crate::app_pane::MAX_APPS)
            .map(|app| {
                let mut entry = entry(0, 2, 0, 0);
                entry[..8].copy_from_slice(&(app as u64).to_le_bytes());
                entry
            })
            .collect();
        for (what, panes, entries) in [
            (
                "twice the same app",
                2,
                &[entry(1, 2, 0, 0), entry(1, 2, 0, 0)][..],
            ),
            ("descending", 2, &[entry(2, 2, 0, 0), entry(1, 2, 0, 0)]),
            (
                "two apps in a pane",
                2,
                &[entry(1, 0, 1, 4), entry(2, 0, 1, 4)],
            ),
            ("not in the geometry", 2, &[entry(1, 0, 2, 4)]),
            ("no geometry", 0, &[entry(1, 0, 0, 4)]),
            ("a hidden pane's index", 2, &[entry(1, 1, 1, 4)]),
            ("a missing pane's terminal", 2, &[entry(1, 2, 0, 4)]),
            ("an unknown place", 2, &[entry(1, 3, 0, 0)]),
            ("an unknown flag", 2, &[flagged]),
            ("too many", 2, &many),
        ] {
            assert!(
                decode(&frame(panes, &[(INLINE, &payload(entries))])).is_err(),
                "{what}"
            );
        }
        for (what, records) in [
            ("no question", &[(INLINE, &good[..7])][..]),
            ("half an entry", &[(INLINE, &good[..30])]),
            ("two records", &[(INLINE, &good), (INLINE, &good)]),
            ("other medium", &[(GRAPHICS_MEDIUM_SHARED_FILE, &good)]),
        ] {
            assert!(decode(&frame(2, records)).is_err(), "{what}");
        }
    }
}
