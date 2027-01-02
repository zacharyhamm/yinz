use super::*;
use yinz_types::structured_render::{
    CursorState, FrameBuilder, ScaledCells, TextScale, WireCell, CURSOR_SHAPE_BEAM,
};

fn run(text: &str) -> Vec<WireCell> {
    text.chars()
        .map(|character| WireCell {
            ch: character as u32,
            ..WireCell::BLANK
        })
        .collect()
}

fn frame_of(cols: u16, rows: u16, seq: u64, sideband: &[u8]) -> Vec<u8> {
    let mut builder = FrameBuilder::new(cols, rows, seq);
    builder.sideband_mut().extend_from_slice(sideband);
    builder.finish()
}

fn sixel_image(width: usize, bands: usize) -> Vec<u8> {
    let mut body = format!("\u{1b}P0;1;0q\"1;1;{};{}", width, bands * 6);
    for _ in 0..bands {
        body.push_str(&format!("#0;2;100;0;0!{}~-", width));
    }
    body.push_str("\u{1b}\\");
    body.into_bytes()
}

fn row_text(state: &TerminalState, row: usize) -> String {
    (0..state.size().cols)
        .map(|col| state.screen().cell(row, col).character())
        .collect()
}

#[test]
fn a_frame_paints_the_grid_and_reports_its_sequence_number() {
    let mut state = TerminalState::new(2, 8);
    let mut builder = FrameBuilder::new(8, 2, 11);
    builder.push_row(0, 0, &run("hello"));
    builder.set_cursor(CursorState {
        x: 5,
        y: 0,
        shape: CURSOR_SHAPE_BEAM,
        visible: true,
    });
    assert_eq!(state.apply_frame(&builder.finish()).unwrap().seq, 11);
    assert_eq!(row_text(&state, 0), "hello   ");
    assert_eq!(state.cursor_position(), (0, 5));
    assert!(state.cursor_is_visible());
    assert_eq!(state.cursor_shape(), CursorShape::Beam);
}

#[test]
fn a_malformed_frame_is_refused_rather_than_partly_applied() {
    let mut state = TerminalState::new(2, 8);
    let mut builder = FrameBuilder::new(8, 2, 1);
    builder.push_row(0, 0, &run("kept"));
    state.apply_frame(&builder.finish()).unwrap();

    assert!(matches!(
        state.apply_frame(b"nonsense"),
        Err(FrameError::Undecodable(_))
    ));
    let mut reshaped = FrameBuilder::new(4, 1, 2);
    reshaped.push_row(0, 0, &run("no"));
    assert!(matches!(
        state.apply_frame(&reshaped.finish()),
        Err(FrameError::Unapplicable { seq: 2, .. })
    ));
    assert_eq!(row_text(&state, 0), "kept    ");
}

#[test]
fn the_frame_header_rather_than_the_client_decides_the_viewport() {
    let mut state = TerminalState::new(2, 8);
    let mut builder = FrameBuilder::new(20, 5, 0);
    builder.set_full_repaint(true);
    builder.push_row(4, 0, &run("wider"));
    state.apply_frame(&builder.finish()).unwrap();

    assert_eq!(state.size(), TermSize { rows: 5, cols: 20 });
    assert_eq!(row_text(&state, 4), "wider               ");
}

#[test]
fn a_frame_claiming_an_empty_viewport_is_dropped_rather_than_collapsing_the_grid() {
    let mut state = TerminalState::new(2, 8);
    let mut builder = FrameBuilder::new(0, 0, 4);
    builder.set_full_repaint(true);
    assert!(matches!(
        state.apply_frame(&builder.finish()),
        Err(FrameError::Unapplicable { seq: 4, .. })
    ));
    assert_eq!(state.size(), TermSize { rows: 2, cols: 8 });
}

#[test]
fn a_title_reaches_the_signals_through_the_sideband() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]0;yinz - fish\x07"))
        .unwrap();
    assert_eq!(state.take_title(), Some(Some("yinz - fish".to_owned())));
    assert_eq!(state.take_title(), None);
    assert_eq!(state.restore_title(), "yinz - fish");
    state
        .apply_frame(&frame_of(8, 2, 1, b"\x1b]2;changed\x07"))
        .unwrap();
    assert_eq!(state.restore_title(), "changed");
    assert_eq!(state.take_title(), None);
    state
        .apply_frame(&frame_of(8, 2, 2, b"\x1b]2;\x07"))
        .unwrap();
    assert_eq!(state.restore_title(), "Yinz");
}

/// Each of these characters has the byte 0x9C in its UTF-8 form.
const CARRY_9C: [&str; 6] = ["✳ Claude Code", "✓ done", "✨", "a ➜ b", "“quoted”", "末"];

#[test]
fn a_title_with_a_0x9c_byte_inside_a_character_arrives_whole_and_rings_no_bell() {
    for text in CARRY_9C {
        assert!(text.as_bytes().contains(&0x9c), "{text}");
        for code in ["0", "2"] {
            for terminator in ["\x07", "\x1b\\"] {
                let sideband = format!("\x1b]{code};box:main | {text}{terminator}");
                // A frame may end anywhere, also inside the character.
                for split in 0..=sideband.len() {
                    let (first, second) = sideband.as_bytes().split_at(split);
                    let mut state = TerminalState::new(2, 8);
                    state.apply_frame(&frame_of(8, 2, 0, first)).unwrap();
                    state.apply_frame(&frame_of(8, 2, 1, second)).unwrap();
                    assert_eq!(
                        state.take_title(),
                        Some(Some(format!("box:main | {text}"))),
                        "{sideband:?} split at {split}"
                    );
                    assert_eq!(state.take_bells(), 0, "{sideband:?} split at {split}");
                }
            }
        }
        // The next bell is still a bell.
        let mut state = TerminalState::new(2, 8);
        let sideband = format!("\x1b]0;{text}\x07\x07");
        state
            .apply_frame(&frame_of(8, 2, 0, sideband.as_bytes()))
            .unwrap();
        assert_eq!(state.take_title(), Some(Some(text.to_owned())));
        assert_eq!(state.take_bells(), 1);
    }
}

#[test]
fn notifications_with_a_0x9c_byte_inside_a_character_arrive_whole() {
    for text in CARRY_9C {
        for terminator in ["\x07", "\x1b\\"] {
            let mut state = TerminalState::new(2, 8);
            let sideband = format!(
                "\x1b]9;{text}{terminator}\
                 \x1b]99;i=7:d=0:p=title;{text}{terminator}\
                 \x1b]99;i=7:p=body;{text} body{terminator}"
            );
            state
                .apply_frame(&frame_of(8, 2, 0, sideband.as_bytes()))
                .unwrap();
            assert_eq!(
                state.take_notifications(),
                [
                    Notification {
                        title: None,
                        body: text.to_owned()
                    },
                    Notification {
                        title: Some(text.to_owned()),
                        body: format!("{text} body")
                    },
                ]
            );
            assert_eq!(state.take_bells(), 0, "{text}");
        }
    }
}

#[test]
fn an_empty_title_resets_it() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]2;\x1b\\"))
        .unwrap();
    assert_eq!(state.take_title(), Some(None));
}

#[test]
fn bells_are_counted_and_drained() {
    let mut state = TerminalState::new(2, 8);
    state.apply_frame(&frame_of(8, 2, 0, b"\x07\x07")).unwrap();
    assert_eq!(state.take_bells(), 2);
    assert_eq!(state.take_bells(), 0);
}

#[test]
fn osc_9_and_osc_99_notifications_are_captured_with_their_bodies() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]9;a job finished\x07"))
        .unwrap();
    state
        .apply_frame(&frame_of(8, 2, 1, b"\x1b]99;i=1:p=body;the body\x1b\\"))
        .unwrap();
    assert_eq!(
        state.take_notifications(),
        vec![
            Notification {
                title: None,
                body: "a job finished".to_owned()
            },
            Notification {
                title: None,
                body: "the body".to_owned()
            }
        ]
    );
    assert!(state.take_notifications().is_empty());
}

#[test]
fn an_osc_99_title_and_body_arrive_as_one_notification() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(
            8,
            2,
            0,
            b"\x1b]99;i=7:d=0:p=title;Build\x1b\\\x1b]99;i=7:p=body;finished\x1b\\",
        ))
        .unwrap();
    assert_eq!(
        state.take_notifications(),
        vec![Notification {
            title: Some("Build".to_owned()),
            body: "finished".to_owned()
        }],
        "the two chunks of one identifier are one notification, not two"
    );
}

#[test]
fn an_unfinished_osc_99_notification_waits_for_its_last_chunk() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]99;i=3:d=0:p=body;half \x1b\\"))
        .unwrap();
    assert!(
        state.take_notifications().is_empty(),
        "a chunk that says more is coming must not be shown on its own"
    );
    state
        .apply_frame(&frame_of(8, 2, 1, b"\x1b]99;i=3:p=body;done\x1b\\"))
        .unwrap();
    assert_eq!(
        state.take_notifications(),
        vec![Notification {
            title: None,
            body: "half done".to_owned()
        }]
    );
}

#[test]
fn an_osc_99_body_encoded_in_base64_is_decoded() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]99;i=1:e=1:p=body;ZG9uZQ==\x1b\\"))
        .unwrap();
    assert_eq!(
        state.take_notifications(),
        vec![Notification {
            title: None,
            body: "done".to_owned()
        }]
    );
}

#[test]
fn an_osc_99_notification_that_is_only_a_title_is_shown_as_a_body() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]99;;Build: finished\x1b\\"))
        .unwrap();
    assert_eq!(
        state.take_notifications(),
        vec![Notification {
            title: None,
            body: "Build: finished".to_owned()
        }],
        "the server joins title and body when it re-encodes, and there is nothing to split"
    );
}

#[test]
fn an_osc_99_control_request_is_not_a_notification() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]99;i=1:p=close;\x1b\\"))
        .unwrap();
    assert!(
        state.take_notifications().is_empty(),
        "a close or query is a protocol request, not something to show"
    );
}

#[test]
fn an_osc_52_store_reaches_the_clipboard_and_drains_once() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]52;c;Y29waWVk\x1b\\"))
        .unwrap();
    assert_eq!(
        state.take_copied_text(),
        vec![(ClipboardTarget::Regular, "copied".to_owned())]
    );
    assert_eq!(state.take_copied_text(), vec![]);
}

#[test]
fn osc_52_stores_in_one_frame_keep_the_last_write_per_target() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(
            8,
            2,
            0,
            b"\x1b]52;c;YQ==\x07\x1b]52;p;Yg==\x07\x1b]52;c;Yw==\x1b\\",
        ))
        .unwrap();
    assert_eq!(
        state.take_copied_text(),
        vec![
            (ClipboardTarget::Regular, "c".to_owned()),
            (ClipboardTarget::Primary, "b".to_owned())
        ]
    );
    assert_eq!(state.take_copied_text(), vec![]);
}

#[test]
fn an_osc_52_read_request_is_not_mistaken_for_a_store() {
    let mut state = TerminalState::new(2, 8);
    state
        .apply_frame(&frame_of(8, 2, 0, b"\x1b]52;c;?\x1b\\"))
        .unwrap();
    assert_eq!(state.take_copied_text(), vec![]);
}

fn rgba(pixel: [u8; 4], count: usize) -> Vec<u8> {
    pixel.repeat(count)
}

fn residency(id: u64, medium: GraphicsMedium, data: Vec<u8>) -> GraphicsRecord {
    GraphicsRecord::Residency {
        id,
        width: 2,
        height: 2,
        format: GRAPHICS_FORMAT_RGBA8,
        medium,
        byte_len: 16,
        data,
    }
}

fn placement(image_id: u64, placement_id: u64) -> GraphicsRecord {
    GraphicsRecord::Placement {
        image_id,
        placement_id,
        cell_x: 2,
        cell_y: 3,
        offset_x: 0,
        offset_y: 0,
        source_x: 0,
        source_y: 0,
        source_width: 2,
        source_height: 2,
        z: 0,
    }
}

fn apply_graphics(state: &mut TerminalState, records: &[GraphicsRecord]) {
    let size = state.size();
    let mut builder = FrameBuilder::new(size.cols as u16, size.rows as u16, 0);
    builder.extend_graphics(records.iter());
    state
        .apply_frame(&builder.finish())
        .expect("a usable frame");
}

#[test]
fn an_inline_residency_and_its_placement_reach_the_window_as_pixels() {
    let mut state = TerminalState::new(6, 12);
    let pixels = rgba([200, 10, 10, 255], 4);
    apply_graphics(
        &mut state,
        &[
            residency(7, GraphicsMedium::Inline, pixels.clone()),
            placement(7, 1),
        ],
    );

    let image = state.graphics().image(7).expect("no resident image");
    assert_eq!((image.width, image.height), (2, 2));
    assert_eq!(image.pixels, pixels);
    let placed = *state.graphics().placements().next().expect("no placement");
    assert_eq!((placed.cell_y, placed.cell_x), (3, 2));
    assert_eq!((placed.source_width, placed.source_height), (2, 2));
}

#[test]
fn a_shared_file_residency_is_read_from_the_path_it_names() {
    let directory = std::env::temp_dir();
    let path = directory.join(format!("yinz-terminal-test-{}", std::process::id()));
    let pixels = rgba([0, 0, 255, 255], 4);
    std::fs::write(&path, &pixels).unwrap();

    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[
            residency(
                9,
                GraphicsMedium::SharedFile,
                path.to_string_lossy().into_owned().into_bytes(),
            ),
            placement(9, 1),
        ],
    );
    let _ = std::fs::remove_file(&path);

    assert_eq!(state.graphics().image(9).unwrap().pixels, pixels);
    assert_eq!(state.graphics().placements().count(), 1);
}

#[test]
fn a_shared_file_residency_is_refused_when_shared_media_is_off() {
    let directory = std::env::temp_dir();
    let path = directory.join(format!("yinz-terminal-remote-test-{}", std::process::id()));
    let pixels = rgba([0, 0, 255, 255], 4);
    std::fs::write(&path, &pixels).unwrap();

    let mut state = TerminalState::new(6, 12);
    state.set_shared_media(false);
    apply_graphics(
        &mut state,
        &[
            residency(
                9,
                GraphicsMedium::SharedFile,
                path.to_string_lossy().into_owned().into_bytes(),
            ),
            placement(9, 1),
        ],
    );
    let _ = std::fs::remove_file(&path);

    assert!(state.graphics().image(9).is_none());
}

#[test]
fn a_residency_naming_a_path_outside_the_media_directories_is_refused() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[residency(
            9,
            GraphicsMedium::SharedFile,
            b"/etc/passwd".to_vec(),
        )],
    );
    assert!(state.graphics().image(9).is_none());
}

#[test]
fn a_placement_of_an_image_that_never_arrived_is_dropped() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(&mut state, &[placement(3, 1)]);
    assert_eq!(state.graphics().placements().count(), 0);
}

#[test]
fn deletions_retire_placements_and_images_independently() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[
            residency(1, GraphicsMedium::Inline, rgba([1, 2, 3, 255], 4)),
            placement(1, 1),
            placement(1, 2),
        ],
    );
    assert_eq!(state.graphics().placements().count(), 2);

    apply_graphics(
        &mut state,
        &[GraphicsRecord::DeletePlacement {
            image_id: 1,
            placement_id: 2,
        }],
    );
    assert_eq!(state.graphics().placements().count(), 1);
    assert!(state.graphics().image(1).is_some());

    apply_graphics(&mut state, &[GraphicsRecord::DeleteImage { id: 1 }]);
    assert_eq!(state.graphics().placements().count(), 0);
    assert!(state.graphics().image(1).is_none());
}

#[test]
fn a_clear_record_retires_every_image_and_placement() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[
            residency(1, GraphicsMedium::Inline, rgba([1, 2, 3, 255], 4)),
            placement(1, 1),
        ],
    );
    apply_graphics(&mut state, &[GraphicsRecord::Clear]);
    assert!(state.graphics().resident_ids().is_empty());
    assert_eq!(state.graphics().placements().count(), 0);
}

#[test]
fn a_typed_sixel_chunk_lands_at_the_cell_its_record_names() {
    let mut state = TerminalState::new(6, 12);
    state.set_cell_size(8, 20);
    apply_graphics(
        &mut state,
        &[GraphicsRecord::SixelChunk {
            cell_x: 3,
            cell_y: 2,
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 16,
            pixel_height: 6,
            payload: sixel_image(16, 1),
        }],
    );

    let chunk = state.sixels().chunks().next().expect("no chunk");
    assert_eq!((chunk.cell_y, chunk.cell_x), (2, 3));
    assert_eq!((chunk.width, chunk.height), (16, 6));
}

#[test]
fn a_residency_whose_pixels_fall_short_of_its_dimensions_is_refused() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[GraphicsRecord::Residency {
            id: 5,
            width: 8,
            height: 8,
            format: GRAPHICS_FORMAT_RGBA8,
            medium: GraphicsMedium::Inline,
            byte_len: 16,
            data: rgba([1, 2, 3, 255], 4),
        }],
    );
    assert!(state.graphics().image(5).is_none());
}

fn sixel_at(cell_y: u32, cell_x: u32, width: u32, bands: u32) -> GraphicsRecord {
    GraphicsRecord::SixelChunk {
        cell_x,
        cell_y,
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: width,
        pixel_height: bands * 6,
        payload: sixel_image(width as usize, bands as usize),
    }
}

#[test]
fn a_full_repaint_retires_the_graphics_the_server_stopped_referencing() {
    let mut state = TerminalState::new(6, 12);
    apply_graphics(
        &mut state,
        &[
            residency(1, GraphicsMedium::Inline, rgba([1, 2, 3, 255], 4)),
            placement(1, 1),
        ],
    );
    assert_eq!(state.graphics().resident_ids(), vec![1]);

    let mut second = FrameBuilder::new(12, 6, 1);
    second.set_full_repaint(true);
    second.extend_graphics(
        [
            residency(2, GraphicsMedium::Inline, rgba([4, 5, 6, 255], 4)),
            placement(2, 1),
        ]
        .iter(),
    );
    state.apply_frame(&second.finish()).unwrap();

    assert_eq!(state.graphics().resident_ids(), vec![2]);
    let placements: Vec<_> = state.graphics().placements().collect();
    assert_eq!(placements.len(), 1);
    assert_eq!((placements[0].cell_y, placements[0].cell_x), (3, 2));
}

#[test]
fn a_row_record_erases_the_part_of_a_sixel_it_covers() {
    let mut state = TerminalState::new(6, 12);
    state.set_cell_size(8, 20);
    apply_graphics(&mut state, &[sixel_at(0, 0, 16, 7)]);
    let before = state.sixels().chunks().next().unwrap().revision;

    let mut builder = FrameBuilder::new(12, 6, 1);
    builder.push_row(1, 0, &run("covered"));
    state.apply_frame(&builder.finish()).unwrap();

    let chunk = state.sixels().chunks().next().expect("the chunk vanished");
    assert!(chunk.revision > before, "the band was not erased");
    let stride = (chunk.width * 4) as usize;
    assert_eq!(&chunk.image.pixels[..4], &[255, 0, 0, 255]);
    assert_eq!(&chunk.image.pixels[stride * 20..stride * 20 + 4], &[0; 4]);
}

#[test]
fn a_row_record_beside_a_sixel_leaves_it_alone() {
    let mut state = TerminalState::new(6, 20);
    state.set_cell_size(8, 20);
    apply_graphics(&mut state, &[sixel_at(0, 0, 16, 7)]);
    let before = state.sixels().chunks().next().unwrap().revision;

    let mut builder = FrameBuilder::new(20, 6, 1);
    builder.push_row(1, 4, &run("neighbour"));
    state.apply_frame(&builder.finish()).unwrap();

    assert_eq!(
        state.sixels().chunks().next().unwrap().revision,
        before,
        "a write in the next pane's columns erased the image"
    );
}

#[test]
fn a_sixel_carried_by_the_frame_that_repaints_around_it_survives() {
    let mut state = TerminalState::new(6, 20);
    state.set_cell_size(8, 20);
    let mut builder = FrameBuilder::new(20, 6, 0);
    builder.push_row(0, 0, &run("status"));
    builder.extend_graphics([sixel_at(0, 0, 16, 2)].iter());
    state.apply_frame(&builder.finish()).unwrap();

    assert_eq!(state.sixels().chunks().count(), 1);
}

#[test]
fn a_reshaping_frame_retires_the_sixel_positioned_against_the_old_grid() {
    let mut state = TerminalState::new(6, 12);
    state.set_cell_size(8, 20);
    apply_graphics(&mut state, &[sixel_at(1, 0, 16, 1)]);
    assert_eq!(state.sixels().chunks().count(), 1);

    let mut reshaped = FrameBuilder::new(20, 8, 1);
    reshaped.set_full_repaint(true);
    state.apply_frame(&reshaped.finish()).unwrap();
    assert!(state.sixels().chunks().next().is_none());
    assert_eq!(state.size(), TermSize { rows: 8, cols: 20 });
}

#[test]
fn a_clear_from_a_smaller_client_attaching_leaves_nothing_outside_the_new_area() {
    let mut state = TerminalState::new(4, 10);
    let mut before = FrameBuilder::new(10, 4, 0);
    before.set_full_repaint(true);
    for row in 0..4 {
        before.push_row(row, 0, &run("wide-pane!"));
    }
    state.apply_frame(&before.finish()).unwrap();

    let mut shrunk = FrameBuilder::new(10, 4, 1);
    shrunk.set_clear(true);
    shrunk.push_row(0, 0, &run("small"));
    shrunk.push_row(1, 0, &run("small"));
    state.apply_frame(&shrunk.finish()).unwrap();

    let text = |row: usize| -> String {
        (0..10)
            .map(|col| state.screen().cell(row, col).character())
            .collect()
    };
    assert_eq!(text(0), "small     ");
    assert_eq!(text(1), "small     ");
    assert_eq!(text(2), "          ");
    assert_eq!(text(3), "          ");
}

#[test]
fn degenerate_dimensions_are_clamped_rather_than_panicking() {
    let state = TerminalState::new(0, 0);
    assert_eq!(state.size(), TermSize { rows: 1, cols: 1 });
}

#[test]
fn large_clipboard_updates_survive_fragmented_frame_sidebands() {
    use base64::Engine as _;
    for text in ["a".repeat(7000), "界\n".repeat(7000)] {
        for terminator in ["\x07", "\x1b\\"] {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&text);
            let content = format!("\x1b]52;c;{encoded}{terminator}");
            let mut state = TerminalState::new(2, 8);
            let split = content.len() - terminator.len();
            state
                .apply_frame(&frame_of(8, 2, 0, &content.as_bytes()[..split]))
                .unwrap();
            assert_eq!(state.take_copied_text(), vec![]);
            state
                .apply_frame(&frame_of(8, 2, 1, &content.as_bytes()[split..]))
                .unwrap();
            assert_eq!(
                state.take_copied_text(),
                vec![(ClipboardTarget::Regular, text.clone())]
            );
        }
    }
}

#[test]
fn render_negotiation_commits_only_consumed_media_with_full_width_ids() {
    let mut state = TerminalState::new(6, 12);
    state.negotiate(caps::Agreement::default(), None);
    let high = (1u64 << 40) + 7;
    let mut baseline = FrameBuilder::new(12, 6, 5);
    baseline.set_full_repaint(true);
    baseline.push_geometry(&GeometryRecord {
        panes: vec![structured_render::PaneRect {
            cols: 12,
            rows: 6,
            ..Default::default()
        }],
    });
    baseline.extend_graphics(&[
        residency(7, GraphicsMedium::Inline, rgba([1, 2, 3, 255], 4)),
        placement(7, 9),
        residency(high, GraphicsMedium::Inline, rgba([9, 8, 7, 255], 4)),
        placement(high, 9 + (1 << 40)),
    ]);
    let frame = baseline.finish();
    let first = state.apply_frame(&frame).unwrap();
    assert_eq!(first.seq, 5);
    assert!(first.cleared);
    assert_eq!(state.graphics().resident_ids(), vec![7, high]);
    use crate::render::scene::{resident_images, ImageKey};
    assert_eq!(
        resident_images(&state),
        vec![ImageKey::Kitty(7), ImageKey::Kitty(high)]
    );
    assert_eq!(
        state.graphics().image(high).unwrap().pixels,
        rgba([9, 8, 7, 255], 4)
    );
    assert_eq!(state.graphics().placements().count(), 2);
    let stamp = state.graphics_stamp();
    let duplicate = state.apply_frame(&frame).unwrap();
    assert_eq!(duplicate.seq, 5);
    assert!(!duplicate.cleared);
    assert_eq!(duplicate.damage, Damage::Rows(vec![]));
    assert_eq!(stamp, state.graphics_stamp());

    let mut remove = FrameBuilder::new(12, 6, 6);
    remove.extend_graphics(&[
        GraphicsRecord::DeletePlacement {
            image_id: high,
            placement_id: 9 + (1 << 40),
        },
        GraphicsRecord::DeleteImage { id: high },
    ]);
    state.apply_frame(&remove.finish()).unwrap();
    for broken in [
        placement(high, 9),
        GraphicsRecord::SixelChunk {
            cell_x: 0,
            cell_y: 0,
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 1,
            pixel_height: 1,
            payload: vec![],
        },
        residency(8, GraphicsMedium::SharedFile, b"/tmp/unproven".to_vec()),
    ] {
        let mut frame = FrameBuilder::new(12, 6, 7);
        frame.push_geometry(&GeometryRecord::default());
        frame.push_row(0, 0, &run("bad"));
        frame.sideband_mut().push(7);
        frame.extend_graphics(&[GraphicsRecord::DeleteImage { id: 7 }, broken]);
        assert!(state.apply_frame(&frame.finish()).is_err());
        assert_eq!(state.applied_seq, Some(6));
        assert_eq!(state.take_bells(), 0);
        assert_eq!(state.graphics().resident_ids(), vec![7]);
        assert_eq!(state.graphics().placements().count(), 1);
        assert!(!row_text(&state, 0).contains("bad"));
    }
    assert!(state.apply_frame(&frame_of(12, 6, 8, b"")).is_err());
}

#[test]
fn render_negotiation_rejects_cancelling_scroll_records_before_apply() {
    let mut state = TerminalState::new(2, 8);
    state.negotiate(caps::Agreement::default(), None);
    let mut frame = FrameBuilder::new(8, 2, 1);
    frame.set_full_repaint(true);
    frame.push_row(0, 0, &run("changed"));
    for lines in [1, -1] {
        let mut scroll = structured_render::ScrollRecord::default();
        scroll.add(0, lines);
        frame.push_scroll(&scroll);
    }
    let frame = frame.finish();
    let view = structured_render::decode(&frame).unwrap();
    assert!(view.scroll().is_empty());
    assert!(view.has_scroll_record());
    assert!(
        matches!(state.apply_frame(&frame), Err(FrameError::Protocol(1, reason)) if reason.contains("unnegotiated structured section"))
    );
    assert_eq!(state.applied_seq, None);
    assert!(!row_text(&state, 0).contains("changed"));
    // Under a scroll agreement the same frame applies, cancelling entries included.
    let mut negotiated = TerminalState::new(2, 8);
    let mut agreement = caps::Agreement::default();
    agreement.features |= caps::SCROLL;
    negotiated.negotiate(agreement.clone(), None);
    negotiated.apply_frame(&frame).unwrap();
    assert_eq!(negotiated.applied_seq, Some(1));
    assert!(row_text(&negotiated, 0).contains("changed"));
    // A non-cancelling record on an incremental frame applies and leaves the cells alone.
    let mut next = FrameBuilder::new(8, 2, 2);
    let mut scroll = structured_render::ScrollRecord::default();
    scroll.add(0, 3);
    next.push_scroll(&scroll);
    let next = next.finish();
    assert_eq!(
        structured_render::decode(&next)
            .unwrap()
            .scroll()
            .entries
            .len(),
        1
    );
    negotiated.apply_frame(&next).unwrap();
    assert_eq!(negotiated.applied_seq, Some(2));
    assert!(row_text(&negotiated, 0).contains("changed"));
}

#[test]
fn render_negotiation_row_shifts_require_an_incremental_fitting_rectangle() {
    use structured_render::{ShiftEntry, ShiftRecord};
    let mut state = TerminalState::new(3, 6);
    let mut agreement = caps::Agreement::default();
    agreement.features |= caps::SHIFTS;
    state.negotiate(agreement, None);
    let mut base = FrameBuilder::new(6, 3, 1);
    base.set_full_repaint(true);
    for (i, row) in ["abcdef", "ghijkl", "mnopqr"].into_iter().enumerate() {
        base.push_row(i as u16, 0, &run(row));
    }
    state.apply_frame(&base.finish()).unwrap();
    let shift = ShiftEntry {
        x: 1,
        y: 0,
        cols: 3,
        rows: 2,
        lines: 1,
    };
    for (full, clear, width, entries) in [
        (true, false, 6, vec![shift]),
        (false, true, 6, vec![shift]),
        (false, false, 7, vec![shift]),
        (false, false, 6, vec![shift, ShiftEntry { x: 5, ..shift }]),
    ] {
        let mut frame = FrameBuilder::new(width, 3, 2);
        frame.set_full_repaint(full);
        frame.set_clear(clear);
        frame.push_shifts(&ShiftRecord { entries });
        assert!(state.apply_frame(&frame.finish()).is_err());
        assert_eq!(row_text(&state, 0), "abcdef");
    }
    let mut valid = FrameBuilder::new(6, 3, 2);
    valid.push_shifts(&ShiftRecord {
        entries: vec![shift],
    });
    valid.push_row(1, 2, &run("X"));
    let applied = state.apply_frame(&valid.finish()).unwrap();
    assert_eq!(applied.seq, 2);
    assert!(
        matches!(applied.damage, Damage::Rows(ref rows) if rows.contains(&0) && rows.contains(&1))
    );
    assert_eq!(row_text(&state, 0), "ahijef");
    assert_eq!(row_text(&state, 1), "g X kl");
    assert_eq!(row_text(&state, 2), "mnopqr");
}

mod transfers {
    use super::*;
    use yinz_runtime::native_media::{
        MAX_SHARED_IMAGE_BYTES, VIEWER_MEDIA_BYTES, VIEWER_MEDIA_ENTRIES,
    };

    fn chunked() -> caps::Agreement {
        caps::Agreement {
            media: caps::INLINE | caps::CHUNKED,
            ..caps::Agreement::default()
        }
    }

    fn chunk(transfer_id: u64, total: u32, offset: u32, data: &[u8]) -> GraphicsRecord {
        GraphicsRecord::TransferChunk {
            transfer_id,
            total,
            offset,
            data: data.to_vec(),
        }
    }

    /// A 2x2 RGBA residency naming transfer `transfer_id`.
    fn resident(id: u64, transfer_id: u64) -> GraphicsRecord {
        residency(
            id,
            GraphicsMedium::Transfer,
            transfer_id.to_le_bytes().to_vec(),
        )
    }

    /// A live client and the next frame sequence it expects.
    struct Live {
        state: TerminalState,
        seq: u64,
    }

    impl Live {
        fn new(agreement: caps::Agreement) -> Self {
            let mut state = TerminalState::new(6, 12);
            state.negotiate(agreement, None);
            let mut live = Self { state, seq: 0 };
            live.apply(true, &[]).unwrap();
            live
        }

        fn apply(&mut self, repaint: bool, records: &[GraphicsRecord]) -> Result<(), String> {
            self.seq += 1;
            let mut frame = FrameBuilder::new(12, 6, self.seq);
            frame.set_full_repaint(repaint);
            frame.extend_graphics(records.iter());
            self.state
                .apply_frame(&frame.finish())
                .map(drop)
                .map_err(|error| error.to_string())
        }

        /// A refused frame leaves the applied sequence where it was.
        fn rejects(&mut self, records: &[GraphicsRecord], reason: &str) {
            let error = self.apply(false, records).unwrap_err();
            self.seq -= 1;
            assert!(error.contains(reason), "{error} lacks {reason:?}");
        }

        fn pixels(&self, id: u64) -> Vec<u8> {
            self.state.graphics().image(id).unwrap().pixels.clone()
        }
    }

    #[test]
    fn render_negotiation_transfer_assembles_the_interleavings_a_server_produces() {
        let mut live = Live::new(chunked());
        let a = rgba([1, 2, 3, 255], 4);
        let b = rgba([4, 5, 6, 255], 4);
        // Two transfers start in one frame, with an id gap between them.
        live.apply(false, &[chunk(3, 16, 0, &a[..5]), chunk(9, 16, 0, &b[..7])])
            .unwrap();
        // A lower id continues after a higher one started, and both complete apart.
        live.apply(false, &[chunk(3, 16, 5, &a[5..]), resident(1, 3)])
            .unwrap();
        assert_eq!(live.pixels(1), a);
        live.apply(false, &[chunk(9, 16, 7, &b[7..12])]).unwrap();
        live.apply(false, &[chunk(9, 16, 12, &b[12..]), resident(2, 9)])
            .unwrap();
        assert_eq!(live.pixels(2), b);
        // A completed transfer is consumed, so its id cannot be named again.
        live.rejects(&[resident(3, 9)], "not complete");
    }

    #[test]
    fn render_negotiation_transfer_rejects_every_rule_violation() {
        let pixels = rgba([7, 7, 7, 255], 4);
        let cases: Vec<(&str, Vec<GraphicsRecord>, &str)> = vec![
            (
                "continuation of an unknown id",
                vec![chunk(1, 16, 4, &pixels[4..])],
                "starts at offset",
            ),
            (
                "empty chunk",
                vec![chunk(1, 16, 0, &[])],
                "empty transfer chunk",
            ),
            ("zero total", vec![chunk(1, 0, 0, &[1])], "declares 0 bytes"),
            (
                "total above the decode limit",
                vec![chunk(1, MAX_SHARED_IMAGE_BYTES as u32 + 1, 0, &[1])],
                "declares",
            ),
            (
                "chunk past its total",
                vec![chunk(1, 2, 0, &[1, 2, 3])],
                "overruns",
            ),
            (
                "out-of-order offset",
                vec![chunk(1, 16, 0, &pixels[..4]), chunk(1, 16, 8, &pixels[8..])],
                "out of sequence",
            ),
            (
                "changed total",
                vec![
                    chunk(1, 16, 0, &pixels[..4]),
                    chunk(1, 15, 4, &pixels[4..15]),
                ],
                "out of sequence",
            ),
            (
                "cancel of an unstarted id",
                vec![GraphicsRecord::TransferCancel { transfer_id: 1 }],
                "cancel of unknown",
            ),
            (
                "residency of an unstarted id",
                vec![resident(1, 1)],
                "not complete",
            ),
            (
                "residency of an incomplete transfer",
                vec![chunk(1, 16, 0, &pixels[..4]), resident(1, 1)],
                "not complete",
            ),
            (
                "residency with a short id",
                vec![
                    chunk(1, 16, 0, &pixels),
                    residency(1, GraphicsMedium::Transfer, vec![1, 0, 0]),
                ],
                "8-byte id",
            ),
            (
                "length differing from the dimensions",
                vec![chunk(1, 12, 0, &pixels[..12]), resident(1, 1)],
                "differs from RGBA",
            ),
            (
                "completed without a residency",
                vec![chunk(1, 16, 0, &pixels)],
                "without a residency",
            ),
        ];
        for (case, records, reason) in cases {
            let mut live = Live::new(chunked());
            let error = live.apply(false, &records).unwrap_err();
            assert!(error.contains(reason), "{case}: {error}");
        }
        // Ids only increase: a late or reused id is refused.
        let mut live = Live::new(chunked());
        live.apply(false, &[chunk(5, 16, 0, &pixels[..4])]).unwrap();
        live.rejects(&[chunk(4, 16, 0, &pixels[..4])], "late or unknown");
        live.rejects(&[chunk(5, 16, 0, &pixels[..4])], "out of sequence");
        // Without the chunked bit every transfer record fails the frame.
        for record in [
            chunk(1, 16, 0, &pixels),
            GraphicsRecord::TransferCancel { transfer_id: 1 },
            resident(1, 1),
        ] {
            let mut live = Live::new(caps::Agreement::default());
            live.rejects(&[record], "chunked media was not agreed");
        }
        let mut text = Live::new(caps::Agreement {
            features: 0,
            media: 0,
            ..chunked()
        });
        text.rejects(&[chunk(1, 16, 0, &pixels)], "unnegotiated graphics record");
    }

    #[test]
    fn render_negotiation_transfer_bounds_concurrent_assemblies() {
        let mut live = Live::new(chunked());
        let starts: Vec<_> = (1..=VIEWER_MEDIA_ENTRIES as u64)
            .map(|id| chunk(id, 16, 0, &[0]))
            .collect();
        live.apply(false, &starts).unwrap();
        live.rejects(
            &[chunk(VIEWER_MEDIA_ENTRIES as u64 + 1, 16, 0, &[0])],
            "too many or too large",
        );
        // Declared totals are bounded before anything is allocated for them.
        let mut live = Live::new(chunked());
        let max = MAX_SHARED_IMAGE_BYTES as u32;
        live.apply(false, &[chunk(1, max, 0, &[0])]).unwrap();
        let rest = (VIEWER_MEDIA_BYTES - MAX_SHARED_IMAGE_BYTES) as u32;
        live.apply(false, &[chunk(2, rest, 0, &[0])]).unwrap();
        live.rejects(&[chunk(3, 1, 0, &[0])], "too many or too large");
        // A cancel returns its share.
        let mut live = Live::new(chunked());
        live.apply(false, &[chunk(1, max, 0, &[0])]).unwrap();
        live.apply(false, &[GraphicsRecord::TransferCancel { transfer_id: 1 }])
            .unwrap();
        live.apply(false, &[chunk(2, max, 0, &[0])]).unwrap();
        live.apply(false, &[chunk(3, rest, 0, &[0])]).unwrap();
    }

    #[test]
    fn render_negotiation_transfer_is_discarded_on_clear_repaint_and_negotiate() {
        let pixels = rgba([9, 9, 9, 255], 4);
        for discard in ["full repaint", "clear", "negotiate"] {
            let mut live = Live::new(chunked());
            live.apply(false, &[chunk(4, 16, 0, &pixels[..8])]).unwrap();
            match discard {
                "full repaint" => live.apply(true, &[]).unwrap(),
                "clear" => {
                    live.seq += 1;
                    let mut frame = FrameBuilder::new(12, 6, live.seq);
                    frame.set_clear(true);
                    live.state.apply_frame(&frame.finish()).unwrap();
                },
                _ => {
                    live.state.negotiate(chunked(), None);
                    live.seq = 0;
                    live.apply(true, &[]).unwrap();
                },
            }
            live.rejects(&[chunk(4, 16, 8, &pixels[8..])], "");
            // A new transfer starts fresh in the same frame as the discard.
            let mut live = Live::new(chunked());
            live.apply(false, &[chunk(4, 16, 0, &pixels[..8])]).unwrap();
            live.apply(true, &[chunk(5, 16, 0, &pixels), resident(1, 5)])
                .unwrap();
            assert_eq!(live.pixels(1), pixels, "{discard}");
        }
        // After negotiate, ids restart for the new attachment.
        let mut live = Live::new(chunked());
        live.apply(false, &[chunk(8, 16, 0, &pixels[..8])]).unwrap();
        live.state.negotiate(chunked(), None);
        live.seq = 0;
        live.apply(true, &[chunk(1, 16, 0, &pixels), resident(1, 1)])
            .unwrap();
    }

    #[test]
    fn render_negotiation_transfer_replays_from_a_recording() {
        let pixels = rgba([3, 1, 4, 255], 4);
        let mut state = TerminalState::new(6, 12);
        let frames: Vec<Vec<GraphicsRecord>> = vec![
            vec![chunk(2, 16, 0, &pixels[..6])],
            vec![
                chunk(2, 16, 6, &pixels[6..]),
                resident(7, 2),
                placement(7, 1),
            ],
            // Replay reports and skips what a live client would refuse.
            vec![
                GraphicsRecord::TransferCancel { transfer_id: 9 },
                resident(8, 9),
            ],
        ];
        for (seq, records) in frames.iter().enumerate() {
            let mut frame = FrameBuilder::new(12, 6, seq as u64 + 1);
            frame.set_full_repaint(seq == 0);
            frame.extend_graphics(records.iter());
            state.apply_frame(&frame.finish()).unwrap();
        }
        assert_eq!(state.graphics().image(7).unwrap().pixels, pixels);
        assert!(state.graphics().image(8).is_none());
        assert_eq!(state.graphics().placements().count(), 1);
    }
}

#[test]
fn an_invalid_orphan_sixel_rejects_the_live_frame() {
    let mut state = TerminalState::new(2, 8);
    state.negotiate(caps::Agreement::default(), None);
    let mut first = FrameBuilder::new(8, 2, 1);
    first.set_full_repaint(true);
    first.extend_graphics(&[sixel_at(0, 0, 1, 1)]);
    first.push_row(0, 0, &run("before"));
    state.apply_frame(&first.finish()).unwrap();
    assert!(state.sixels().is_empty());

    let mut next = FrameBuilder::new(8, 2, 2);
    next.extend_graphics(&[GraphicsRecord::SixelChunk {
        cell_x: 0,
        cell_y: 0,
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: 1,
        pixel_height: 1,
        payload: b"\x1bP0;1q\x1b\\".to_vec(),
    }]);
    next.push_row(0, 0, &run("after"));
    assert!(
        matches!(state.apply_frame(&next.finish()), Err(FrameError::Protocol(2, reason)) if reason == "invalid Sixel raster")
    );
    assert_eq!(state.applied_seq, Some(1));
    assert!(row_text(&state, 0).starts_with("before"));
}

#[test]
fn replacement_geometry_prunes_orphaned_sixels_before_budget_eviction() {
    let pane = structured_render::PaneRect {
        cols: 256,
        rows: 2,
        ..Default::default()
    };
    let mut state = TerminalState::new(2, 256);
    state.negotiate(caps::Agreement::default(), None);
    let mut first = FrameBuilder::new(256, 2, 1);
    first.set_full_repaint(true);
    first.push_geometry(&GeometryRecord { panes: vec![pane] });
    let residents: Vec<_> = (0..256).map(|x| sixel_at(0, x, 1, 1)).collect();
    first.extend_graphics(&residents);
    state.apply_frame(&first.finish()).unwrap();
    assert_eq!(state.sixels().chunks().count(), 256);

    // Narrow the pane by one column and add a chunk on the otherwise empty second row.
    let mut next = FrameBuilder::new(256, 2, 2);
    next.push_geometry(&GeometryRecord {
        panes: vec![structured_render::PaneRect { cols: 255, ..pane }],
    });
    next.extend_graphics(&[sixel_at(1, 0, 1, 1)]);
    state.apply_frame(&next.finish()).unwrap();

    let anchors: Vec<_> = state
        .sixels()
        .chunks()
        .map(|c| (c.cell_x, c.cell_y))
        .collect();
    assert!(
        anchors.contains(&(0, 0)),
        "the oldest visible chunk was evicted"
    );
    assert!(anchors.contains(&(0, 1)), "the incoming chunk is missing");
    assert!(!anchors.contains(&(255, 0)), "the orphan is still resident");
    assert_eq!(anchors.len(), 256);
}

#[test]
fn live_images_beneath_a_popup_stay_owned_by_their_pane() {
    use structured_render::{PaneRect, PANE_FOCUSED, PANE_POPUP};
    let pane = PaneRect {
        left: 1,
        cols: 12,
        rows: 6,
        ..Default::default()
    };
    // Covers both the Kitty placement at (2, 3) and the Sixel anchor at (3, 2).
    let palette = PaneRect {
        x: 1,
        y: 1,
        cols: 6,
        rows: 4,
        flags: PANE_POPUP | PANE_FOCUSED,
        ..Default::default()
    };
    let mut state = TerminalState::new(6, 12);
    state.set_cell_size(8, 20);
    state.negotiate(caps::Agreement::default(), None);
    let mut first = FrameBuilder::new(12, 6, 1);
    first.set_full_repaint(true);
    first.push_geometry(&GeometryRecord {
        panes: vec![pane, palette],
    });
    first.extend_graphics(&[
        residency(7, GraphicsMedium::Inline, rgba([1, 2, 3, 255], 4)),
        placement(7, 1),
        sixel_at(2, 3, 16, 1),
    ]);
    state.apply_frame(&first.finish()).unwrap();
    assert_eq!(state.graphics().placements().count(), 1);
    assert_eq!(state.sixels().chunks().count(), 1);
    assert_eq!(state.geometry().content_pane_at(2, 3), Some(&palette));
    assert_eq!(state.geometry().image_owner_at(2, 3), Some(&pane));
    assert_eq!(state.geometry().image_owner_at(3, 2), Some(&pane));

    // The popup closes: the pane still owns both images.
    let mut closed = FrameBuilder::new(12, 6, 2);
    closed.push_geometry(&GeometryRecord { panes: vec![pane] });
    state.apply_frame(&closed.finish()).unwrap();
    assert_eq!(state.graphics().placements().count(), 1);
    assert_eq!(state.sixels().chunks().count(), 1);

    // Moving one of two placements of the same raster onto a frame removes just that
    // placement. An ownerless Sixel overlapping an owned one must not erase its pixels.
    let mut moved = FrameBuilder::new(12, 6, 3);
    let mut outside = placement(7, 1);
    if let GraphicsRecord::Placement { cell_x, .. } = &mut outside {
        *cell_x = 0;
    }
    moved.extend_graphics(&[placement(7, 2), outside, sixel_at(2, 0, 40, 1)]);
    moved.push_row(0, 0, &run("still here"));
    assert_eq!(state.apply_frame(&moved.finish()).unwrap().seq, 3);
    assert!(row_text(&state, 0).starts_with("still here"));
    let placements: Vec<_> = state
        .graphics()
        .placements()
        .map(|p| p.placement_id)
        .collect();
    assert_eq!(placements, vec![2]);
    let chunks: Vec<_> = state.sixels().chunks().collect();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].cell_x, 3);
    assert!(chunks[0]
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 255));

    // The pane goes away without any graphics or text records to retire its images.
    let mut orphaned = FrameBuilder::new(12, 6, 4);
    orphaned.push_geometry(&GeometryRecord {
        panes: vec![palette],
    });
    assert_eq!(state.apply_frame(&orphaned.finish()).unwrap().seq, 4);
    assert_eq!(state.graphics().placements().count(), 0);
    assert_eq!(state.sixels().chunks().count(), 0);
    assert!(row_text(&state, 0).starts_with("still here"));

    let mut restored = FrameBuilder::new(12, 6, 5);
    restored.push_geometry(&GeometryRecord { panes: vec![pane] });
    restored.extend_graphics(&[placement(7, 1), sixel_at(2, 3, 16, 1)]);
    assert_eq!(state.apply_frame(&restored.finish()).unwrap().seq, 5);
    assert_eq!(state.applied_seq, Some(5));
    assert_eq!(state.graphics().placements().count(), 1);
    assert_eq!(state.sixels().chunks().count(), 1);
}

#[test]
fn compact_pane_surface_lives_as_long_as_its_grid() {
    use yinz_types::render_negotiation as caps;
    use yinz_types::structured_render::{
        GeometryRecord, PaneGrid, PaneGrids, PaneMetrics, PaneRect,
    };
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    let mut state = TerminalState::new(2, 4);
    state.negotiate(offer.select(None).unwrap(), None);
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 4,
            rows: 2,
            ..Default::default()
        }],
    };
    let grid = |lines: [&str; 4]| PaneGrid {
        token: 7,
        scale: TextScale::COMPACT,
        changeable: true,
        size: (8, 4),
        cells: lines.iter().flat_map(|line| run(line)).collect(),
        ..Default::default()
    };
    let mut seq = 0;
    let mut show = |state: &mut TerminalState, epoch: u64, pane: PaneGrid| {
        seq += 1;
        let mut builder = FrameBuilder::new(4, 2, seq);
        builder.set_full_repaint(seq == 1);
        builder.push_geometry(&geometry);
        builder.push_pane_grids(&PaneGrids {
            metrics: PaneMetrics {
                epoch,
                revision: 1,
                normal: (8, 16),
                scaled: ScaledCells::compact((4, 8)),
            },
            panes: vec![pane],
        });
        state.apply_frame(&builder.finish())
    };
    let first = grid(["aaaaaaaa", "bbbbbbbb", "cccccccc", "dddddddd"]);
    show(&mut state, 1, first.clone()).unwrap();
    let id = state.pane_surfaces()[0].id();
    let surface = state.surfaces_mut().next().unwrap();
    assert!(matches!(surface.take_damage(), Damage::Everything));
    assert_eq!(row_text(surface.state(), 3), "dddddddd");

    // One changed row, under a new epoch.
    let second = grid(["aaaaaaaa", "bbbbbbbb", "cccccccX", "dddddddd"]);
    show(&mut state, 2, second.clone()).unwrap();
    // Unchanged entries carry no cells and change nothing.
    show(&mut state, 2, second.unchanged()).unwrap();
    let surface = state.surfaces_mut().next().unwrap();
    assert_eq!(surface.id(), id);
    assert_eq!(row_text(surface.state(), 2), "cccccccX");
    match surface.take_damage() {
        Damage::Rows(rows) => assert_eq!(rows, [2]),
        Damage::Everything => panic!("only one row changed"),
    }
    assert!(state.take_ended_pane_surfaces().is_empty());

    // An ended surface is handed over once, with the last cells it showed.
    show(&mut state, 3, second.token_only()).unwrap();
    assert!(state.pane_surfaces().is_empty());
    let ended = state.take_ended_pane_surfaces();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].id(), id);
    assert_eq!(row_text(ended[0].state(), 2), "cccccccX");
    assert!(state.take_ended_pane_surfaces().is_empty());

    show(&mut state, 4, first.clone()).unwrap();
    let returned = state.pane_surfaces()[0].id();
    assert_ne!(returned, id);
    assert!(state.pane_grids.is_some());
    // A frame that ends nothing forgets what an earlier one ended.
    show(&mut state, 5, second.token_only()).unwrap();
    show(&mut state, 6, first).unwrap();
    assert!(state.take_ended_pane_surfaces().is_empty());
    let dropped = state.drop_pane_surfaces(|scale| scale == TextScale::COMPACT);
    assert_eq!(dropped.len(), 1);
    assert!(state.pane_surfaces().is_empty());
}

#[test]
fn pane_grids_of_every_text_size_need_the_feature_that_carries_them() {
    use yinz_types::render_negotiation as caps;
    use yinz_types::structured_render::{GeometryRecord, PaneGrids, PaneMetrics};
    let frame = |seq, scaled| {
        let mut builder = FrameBuilder::new(4, 2, seq);
        builder.set_full_repaint(seq == 1);
        builder.push_geometry(&GeometryRecord::default());
        builder.push_pane_grids(&PaneGrids {
            metrics: PaneMetrics {
                epoch: seq,
                revision: seq,
                normal: (8, 16),
                scaled,
            },
            panes: vec![],
        });
        builder.finish()
    };
    let compact = ScaledCells::compact((4, 8));
    let every = ScaledCells::measure(|scale| (scale.percent() / 10, scale.percent() / 5));
    let state = |features| {
        let mut offer = caps::Offer::reader(None);
        offer.features |= features;
        let mut state = TerminalState::new(2, 4);
        state.negotiate(offer.select(None).unwrap(), None);
        state
    };

    let mut old = state(caps::PANE_GRIDS);
    assert!(matches!(
        old.apply_frame(&frame(1, every)),
        Err(FrameError::Protocol(1, _))
    ));
    assert!(old.pane_grids.is_none());
    old.apply_frame(&frame(1, compact)).unwrap();
    assert!(matches!(
        old.apply_frame(&frame(2, every)),
        Err(FrameError::Protocol(2, _))
    ));
    assert_eq!(old.pane_grids.as_ref().unwrap().metrics.scaled, compact);
    old.apply_frame(&frame(2, compact)).unwrap();

    let mut new = state(caps::PANE_GRIDS | caps::PANE_TEXT_SCALES);
    new.apply_frame(&frame(1, every)).unwrap();
    new.apply_frame(&frame(2, every)).unwrap();
    assert_eq!(new.pane_grids.as_ref().unwrap().metrics.scaled, every);
}

#[test]
fn navigation_metadata_uses_only_current_hits_and_never_acknowledges_clicks_as_keys() {
    use yinz_types::{
        mouse::MouseEvent,
        position::Position,
        structured_render::{Navigation, PaneGrid, PaneGrids, PaneMetrics, PaneMouse},
        tab_bar::TabHit,
    };
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::NAVIGATION | caps::INPUT_ACKS | caps::PANE_GRIDS;
    let mut state = TerminalState::new(2, 4);
    state.negotiate(offer.select(None).unwrap(), None);
    let frame = |seq, ack: Option<u64>, active: &str| {
        let mut builder = FrameBuilder::new(4, 2, seq);
        builder.set_full_repaint(seq == 1);
        builder.push_geometry(&GeometryRecord {
            panes: vec![PaneRect {
                cols: 4,
                rows: 2,
                ..Default::default()
            }],
        });
        builder.push_pane_grids(&PaneGrids {
            metrics: PaneMetrics {
                epoch: 1,
                revision: 1,
                normal: (8, 16),
                scaled: ScaledCells::compact((4, 8)),
            },
            panes: vec![PaneGrid {
                token: 7,
                ..Default::default()
            }],
        });
        if let Some(count) = ack {
            builder.push_input_ack(count);
        }
        let mut bytes = builder.finish();
        if !active.is_empty() {
            Navigation {
                quic_tooltip: false,
                active: active.into(),
                order: vec!["a".into(), "b".into()],
                shortcuts: vec![],
                redirects: None,
                held_prefix: false,
                non_navigation_plugins: vec![],
                bars: vec![(
                    7,
                    vec![TabHit {
                        row: 0,
                        columns: 1..3,
                        target: "b".into(),
                    }],
                )],
            }
            .append(&mut bytes);
        }
        bytes
    };
    state.apply_frame(&frame(1, None, "a")).unwrap();
    let press = PaneMouse {
        epoch: 1,
        revision: 1,
        token: 7,
        dx: 0,
        dy: 0,
        event: MouseEvent::new_left_press_event(Position::new(0, 1)),
    };
    assert_eq!(state.navigation_click(1, press), Some("b"));
    assert_eq!(
        state.navigation_click(1, PaneMouse { epoch: 2, ..press }),
        None
    );
    assert_eq!(
        state.navigation_click(
            1,
            PaneMouse {
                event: MouseEvent::new_right_press_event(press.event.position),
                ..press
            }
        ),
        None
    );
    let key = state.navigation_boundary(Some(1)).unwrap();

    use NavigationProgress::*;
    // A repaint changes nothing, and cannot prove a refusal.
    state.apply_frame(&frame(2, None, "a")).unwrap();
    assert_eq!(state.navigation_click(1, press), None);
    assert_eq!(state.navigation_progress(&key), Waiting);
    let next_click = state.navigation_boundary(None).unwrap();
    assert_eq!(state.navigation_progress(&key), Discard);
    assert_eq!(state.navigation_progress(&next_click), Waiting);
    state.apply_frame(&frame(3, Some(1), "a")).unwrap();
    assert_eq!(state.navigation_progress(&next_click), Discard);
    let later = state.navigation_boundary(Some(2)).unwrap();
    assert_eq!(state.navigation_progress(&later), Waiting);
    state.apply_frame(&frame(4, Some(2), "b")).unwrap();
    assert_eq!(state.navigation_progress(&later), Handled);
    assert_eq!(state.navigation().unwrap().active, "b");
    let noop = state.navigation_boundary(Some(3)).unwrap();
    state.apply_frame(&frame(5, Some(3), "b")).unwrap();
    assert_eq!(state.navigation_progress(&noop), Handled);
    assert_eq!(state.navigation().unwrap().active, "b");
    state.apply_frame(&frame(6, None, "")).unwrap();
    assert!(state.navigation().is_none());
    state.apply_frame(&frame(7, None, "a")).unwrap();
    let retired = state.navigation_boundary(Some(4)).unwrap();
    state.negotiate(offer.select(None).unwrap(), None);
    state.apply_frame(&frame(1, Some(4), "a")).unwrap();
    assert_eq!(state.navigation_progress(&retired), Discard);
    state.negotiate(caps::Agreement::default(), None);
    assert!(state.navigation().is_none());
}

#[test]
fn a_report_of_locked_mode_lasts_until_the_next_one_or_attachment() {
    let frame = |seq, full, locked: Option<bool>| {
        let mut frame = FrameBuilder::new(8, 2, seq);
        frame.set_full_repaint(full);
        if let Some(locked) = locked {
            frame.push_locked(locked);
        }
        frame.finish()
    };
    let defaults = caps::Agreement::default();
    let mut state = TerminalState::new(2, 8);
    state.negotiate(defaults.clone(), None);
    assert!(
        matches!(state.apply_frame(&frame(1, true, Some(true))), Err(FrameError::Protocol(1, reason)) if reason.contains("unnegotiated report of Locked mode"))
    );
    state.apply_frame(&frame(1, true, None)).unwrap();
    assert!(!state.locked(), "an older server");

    let agreement = caps::Agreement {
        features: defaults.features | caps::LOCKED_MODE,
        ..defaults
    };
    state.negotiate(agreement.clone(), None);
    for (seq, full, said, locked) in [
        (1, true, Some(true), true),
        (2, false, None, true),
        (3, true, None, true),
        (4, false, Some(false), false),
        (5, false, None, false),
        (6, false, Some(true), true),
    ] {
        state.apply_frame(&frame(seq, full, said)).unwrap();
        assert_eq!(state.locked(), locked, "frame {seq}");
    }
    state.negotiate(agreement, None);
    assert!(!state.locked(), "a new attachment");
}

#[test]
fn a_report_of_the_keys_for_apps_lasts_until_the_next_one_or_attachment() {
    use yinz_types::structured_render::{AppKeys, KeySet};
    let report = |handled, same_keys, keys| AppKeys {
        handled,
        same_keys,
        keys,
        ..AppKeys::default()
    };
    let frame = |seq, full, report: Option<&AppKeys>| {
        let mut frame = FrameBuilder::new(8, 2, seq);
        frame.set_full_repaint(full);
        if let Some(report) = report {
            frame.push_app_keys(report);
        }
        frame.finish()
    };
    let keys = Some(KeySet {
        text: true,
        ..KeySet::default()
    });
    let first = report(1, false, keys.clone());
    let defaults = caps::Agreement::default();
    let mut state = TerminalState::new(2, 8);
    state.negotiate(defaults.clone(), None);
    assert!(
        matches!(state.apply_frame(&frame(1, true, Some(&first))), Err(FrameError::Protocol(1, reason)) if reason.contains("unnegotiated report of the keys"))
    );
    state.apply_frame(&frame(1, true, None)).unwrap();
    assert_eq!(state.app_keys(), None, "an older server");

    let agreement = caps::Agreement {
        features: defaults.features | caps::APP_PANES | caps::APP_KEYS,
        ..defaults
    };
    state.negotiate(agreement.clone(), None);
    for (seq, full, said, known) in [
        (1, true, Some(first.clone()), first.clone()),
        (2, false, None, first.clone()),
        (3, true, None, first),
        (
            4,
            false,
            Some(report(2, true, None)),
            report(2, false, keys),
        ),
        (
            5,
            false,
            Some(report(3, false, None)),
            report(3, false, None),
        ),
    ] {
        state.apply_frame(&frame(seq, full, said.as_ref())).unwrap();
        assert_eq!(state.app_keys(), Some(&known), "frame {seq}");
    }
    state.negotiate(agreement, None);
    assert_eq!(state.app_keys(), None, "a new attachment");
}

#[test]
fn pane_headers_belong_to_their_frame_and_need_an_agreement() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect};
    let frame = |seq, headers: &[u16]| {
        let mut frame = FrameBuilder::new(8, 2, seq);
        frame.set_full_repaint(true);
        frame.push_geometry(&GeometryRecord {
            panes: vec![PaneRect::default(); 2],
        });
        frame.push_pane_headers(headers);
        frame.finish()
    };
    let headers = |state: &TerminalState| [0, 1].map(|pane| state.pane_has_header(pane));
    let mut state = TerminalState::new(2, 8);
    assert_eq!(headers(&state), [None, None], "no server said so");
    let defaults = caps::Agreement::default();
    state.negotiate(defaults.clone(), None);
    assert!(
        matches!(state.apply_frame(&frame(1, &[1])), Err(FrameError::Protocol(1, reason)) if reason.contains("unnegotiated structured section"))
    );
    state.apply_frame(&frame(1, &[])).unwrap();
    assert_eq!(headers(&state), [None, None], "an older server");

    state.negotiate(
        caps::Agreement {
            features: defaults.features | caps::PANE_HEADERS,
            ..defaults
        },
        None,
    );
    state.apply_frame(&frame(1, &[1])).unwrap();
    assert_eq!(headers(&state), [Some(false), Some(true)]);
    state.apply_frame(&frame(2, &[])).unwrap();
    assert_eq!(headers(&state), [Some(false), Some(false)]);
}

/// An answer belongs to its attachment. The next session can have other panes for the same apps.
#[test]
fn app_pane_answers_need_an_agreement_and_end_with_it() {
    use yinz_types::{
        app_pane::AppPaneId,
        internal_ids::TerminalId,
        structured_render::{AppPanePlace, AppPanes, GeometryRecord, PaneRect},
    };
    let answer = |pane| AppPanes {
        question: 3,
        apps: [(
            AppPaneId::new(7),
            AppPanePlace::Visible {
                pane,
                terminal: TerminalId::new(4),
            },
        )]
        .into(),
    };
    let frame = |seq, flags, panes: Option<&AppPanes>| {
        let mut frame = FrameBuilder::new(8, 2, seq);
        frame.set_full_repaint(seq == 1);
        frame.push_geometry(&GeometryRecord {
            panes: vec![
                PaneRect {
                    rows: 2,
                    cols: 8,
                    flags,
                    ..Default::default()
                };
                2
            ],
        });
        if let Some(panes) = panes {
            frame.push_app_panes(panes);
        }
        frame.finish()
    };
    let selectable = yinz_types::structured_render::PANE_SELECTABLE;
    let defaults = caps::Agreement::default();
    let mut state = TerminalState::new(2, 8);
    state.negotiate(defaults.clone(), None);
    assert!(
        matches!(state.apply_frame(&frame(1, selectable, Some(&answer(1)))), Err(FrameError::Protocol(1, reason)) if reason.contains("unnegotiated structured section"))
    );

    let agreement = caps::Agreement {
        features: defaults.features | caps::APP_PANES,
        ..defaults
    };
    state.negotiate(agreement.clone(), None);
    assert!(
        state.apply_frame(&frame(1, 0, Some(&answer(1)))).is_err(),
        "no pane that an app can be in"
    );
    state
        .apply_frame(&frame(1, selectable, Some(&answer(1))))
        .unwrap();
    assert_eq!(state.app_panes(), Some(&answer(1)));
    state.negotiate(agreement, None);
    assert_eq!(state.app_panes(), None);
}
