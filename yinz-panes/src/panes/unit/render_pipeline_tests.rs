//! Semantic checks across PTY ingestion, pane diffs, and host serialization.
use super::TerminalPane;
use crate::pane::PaneGeometry;
use crate::pane::TerminalPaneOps;
use crate::pane::{Pane, TerminalPaneIo};
use crate::panes::PaneEnvironment;
use crate::panes::{KittyImageStore, LinkHandler, SixelImageStore};
use hegel::generators;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};
use yinz_terminal::{
    output::{pan_to_rect, HostKittyState, Output},
    panes::{terminal_character::AnsiCode, TerminalCharacter},
    ui::damage::CellRect,
};
use yinz_types::{
    internal_ids::{ClientId, TerminalId},
    pane_size::{Dimension, PaneGeom, SizeInPixels},
    style::Style,
};

const CLIENT: ClientId = ClientId::new(1);

pub(super) fn geom(x: usize, y: usize, cols: usize, rows: usize) -> PaneGeom {
    PaneGeom {
        x,
        y,
        cols: Dimension::fixed(cols),
        rows: Dimension::fixed(rows),
        ..Default::default()
    }
}

pub(super) struct Surface {
    pub(super) panes: Vec<TerminalPane>,
    sixel: Rc<RefCell<SixelImageStore>>,
    kitty: Rc<RefCell<KittyImageStore>>,
    links: Rc<RefCell<LinkHandler>>,
    cell: Rc<RefCell<Option<SizeInPixels>>>,
    host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
}

impl Surface {
    pub(super) fn new(geometries: &[PaneGeom]) -> Self {
        let mut surface = Self {
            panes: vec![],
            sixel: Rc::new(RefCell::new(SixelImageStore::default())),
            kitty: Rc::new(RefCell::new(KittyImageStore::default())),
            links: Rc::new(RefCell::new(LinkHandler::new())),
            cell: Rc::new(RefCell::new(Some(SizeInPixels {
                width: 8,
                height: 16,
            }))),
            host_state: Rc::new(RefCell::new(HashMap::new())),
        };
        for (index, geometry) in geometries.iter().enumerate() {
            surface.panes.push(TerminalPane::new(
                TerminalId::new(index as u32 + 1),
                *geometry,
                Style::default(),
                index,
                String::new(),
                None,
                None,
                None,
                &PaneEnvironment {
                    link_handler: surface.links.clone(),
                    character_cell_size: surface.cell.clone(),
                    sixel_image_store: surface.sixel.clone(),
                    kitty_image_store: surface.kitty.clone(),
                    arrow_fonts: true,
                    styled_underlines: true,
                    osc8_hyperlinks: true,
                    ..PaneEnvironment::default()
                },
            ));
        }
        surface
    }

    pub(super) fn output(&self, clients: &[ClientId], graphics: bool) -> Output {
        let mut output = Output::new(
            self.sixel.clone(),
            self.cell.clone(),
            true,
            true,
            self.kitty.clone(),
            Rc::new(RefCell::new(
                clients.iter().map(|client| (*client, graphics)).collect(),
            )),
            self.host_state.clone(),
            Rc::new(RefCell::new(HashMap::new())),
            Rc::new(RefCell::new(HashMap::new())),
        );
        output.add_clients(&clients.iter().copied().collect(), self.links.clone(), None);
        output
    }

    fn frame(&mut self, full: bool, graphics: bool) -> String {
        let mut output = self.output(&[CLIENT], graphics);
        for pane in &mut self.panes {
            if full {
                pane.render_full_viewport();
                pane.set_should_render(true);
            }
            if let Some((mut text, raw, mut sixel, mut kitty)) = pane.render(Some(CLIENT)).unwrap()
            {
                if let Some(view) = pane.client_view(CLIENT) {
                    let bounds = CellRect {
                        x: pane.get_content_x(),
                        y: pane.get_content_y(),
                        cols: view.frame_size.0,
                        rows: view.frame_size.1,
                    };
                    let cell = *self.cell.borrow();
                    pan_to_rect(&mut text, &mut sixel, &mut kitty, bounds, view.frame, cell);
                }
                output
                    .add_character_chunks_to_client(CLIENT, text, None)
                    .unwrap();
                output.add_sixel_image_chunks_to_client(CLIENT, pane.pid(), sixel, None);
                output.add_kitty_image_chunks_to_client(CLIENT, pane.pid(), kitty, None);
                if let Some(raw) = raw.filter(|raw| !raw.is_empty()) {
                    output.add_post_vte_instruction_to_client(
                        CLIENT,
                        &format!("\x1b[{};{}H\x1b[m{raw}", pane.y() + 1, pane.x() + 1),
                    );
                }
            }
        }
        output
            .serialize()
            .unwrap()
            .remove(&CLIENT)
            .unwrap_or_default()
    }
}

pub(super) fn cells(pane: &mut TerminalPane) -> Vec<Vec<TerminalCharacter>> {
    pane.grid.render_full_viewport();
    pane.grid
        .read_changes(0, 0)
        .0
        .into_iter()
        .map(|chunk| chunk.terminal_characters)
        .collect()
}

fn number(tc: &hegel::TestCase, min: usize, max: usize) -> usize {
    tc.draw(
        generators::integers::<usize>()
            .min_value(min)
            .max_value(max),
    )
}

// Each draw exercises the five benchmark workloads, plus erasure and scroll boundaries.
fn operation(tc: &hegel::TestCase, kind: usize, cols: usize, rows: usize) -> String {
    match kind {
        0 => format!("text {}\r\n", number(tc, 0, 99)),
        1 => format!(
            "\x1b[38;5;{};48;2;{};20;30mstyled \x1b[m",
            number(tc, 0, 255),
            number(tc, 0, 255)
        ),
        2 => format!(
            "\x1b[{};{}Hx\x1b[K",
            number(tc, 1, rows),
            number(tc, 1, cols)
        ),
        3 => match number(tc, 0, 2) {
            0 => "\x1b[?1049h\x1b[H\x1b[2Jalternate",
            1 => "\x1b[H\x1b[2Jredrawn alternate screen",
            _ => "\x1b[?1049l",
        }
        .into(),
        4 => "界🙂👩\u{200d}💻e\u{301}✈\u{fe0f}".into(),
        5 => "\r\x1b[44m\x1b[2K \x1b[m".into(),
        _ => format!("\x1b[1;{}r\x1b[{};1H\n\n\x1b[r", rows, rows),
    }
}

fn feed_partitioned(pane: &mut TerminalPane, bytes: &[u8], sizes: &[usize]) {
    let mut offset = 0;
    for size in sizes.iter().cycle() {
        pane.handle_pty_bytes(vec![]);
        let end = (offset + size).min(bytes.len());
        pane.handle_pty_bytes(bytes[offset..end].to_vec());
        offset = end;
        if offset == bytes.len() {
            break;
        }
    }
}

#[hegel::test]
fn pty_partitions_preserve_styled_state_and_replies(tc: hegel::TestCase) {
    let (cols, rows) = (number(&tc, 1, 16), number(&tc, 1, 6));
    let mut whole = Surface::new(&[geom(0, 0, cols, rows)]);
    let mut split = Surface::new(&[geom(0, 0, cols, rows)]);
    let sizes: Vec<_> = (0..8).map(|_| number(&tc, 1, 13)).collect();
    let mut stream = Vec::new();
    for step in 0..number(&tc, 7, 21) {
        stream.extend(
            operation(
                &tc,
                if step < 7 { step } else { number(&tc, 0, 6) },
                cols,
                rows,
            )
            .into_bytes(),
        );
        stream.extend_from_slice(b"\x1b[6n");
    }
    whole.panes[0].handle_pty_bytes(stream.clone());
    feed_partitioned(&mut split.panes[0], &stream, &sizes);
    let (a, b) = (&mut whole.panes[0], &mut split.panes[0]);
    assert_eq!(
        cells(a),
        cells(b),
        "stream {stream:?}, partitions {sizes:?}"
    );
    assert_eq!(a.cursor_coordinates(), b.cursor_coordinates());
    let replies = a.drain_messages_to_pty();
    assert!(!replies.is_empty());
    assert_eq!(replies, b.drain_messages_to_pty());
    assert_eq!(a.pending_pty_input, b.pending_pty_input);
    // A partial parser token must also survive the partitioning into the next read.
    for bytes in [
        b"\x1b[38;2;1;".as_slice(),
        b"2;3m",
        "界".as_bytes(),
        b"\x1b[6n",
    ] {
        whole.panes[0].handle_pty_bytes(bytes.to_vec());
        feed_partitioned(&mut split.panes[0], bytes, &[1]);
    }
    // The host-query pause must retain exactly the bytes that will be replayed later.
    whole.panes[0].arm_forward_pause();
    split.panes[0].arm_forward_pause();
    whole.panes[0].handle_pty_bytes(stream.clone());
    feed_partitioned(&mut split.panes[0], &stream, &sizes);
    assert_eq!(whole.panes[0].drain_pending_pty_input(), stream);
    assert_eq!(split.panes[0].drain_pending_pty_input(), stream);
    assert_eq!(cells(&mut whole.panes[0]), cells(&mut split.panes[0]));
    assert_eq!(
        whole.panes[0].drain_messages_to_pty(),
        split.panes[0].drain_messages_to_pty()
    );
}

/// Parser batches end at Kitty capture starts and read boundaries. Splitting a stream with APCs,
/// other escapes and doubled ESCs changes those batches without changing the resulting pane, and
/// the pane is the one byte-at-a-time ingest builds.
#[hegel::test]
fn bulk_and_intercepted_ingest_leave_identical_panes(tc: hegel::TestCase) {
    let (cols, rows) = (number(&tc, 1, 16), number(&tc, 1, 6));
    let mut whole = Surface::new(&[geom(0, 0, cols, rows)]);
    let mut split = Surface::new(&[geom(0, 0, cols, rows)]);
    let mut per_byte = Surface::new(&[geom(0, 0, cols, rows)]);
    let sizes: Vec<_> = (0..8).map(|_| number(&tc, 1, 13)).collect();
    let mut stream = Vec::new();
    for _ in 0..number(&tc, 1, 20) {
        let piece = match number(&tc, 0, 10) {
            7 => format!(
                "\x1b_Ga=T,f=24,s=1,v=1,i={},q=2;AAAA\x1b\\",
                number(&tc, 1, 3)
            ),
            // An APC that is not Kitty graphics, and a doubled ESC.
            8 => "\x1b_other\x1b\\".into(),
            9 => "\x1b\x1b[1mbold\x1b[m".into(),
            10 => "\x1b_\x1b[2mdim\x1b[m".into(),
            kind => operation(&tc, kind, cols, rows),
        };
        stream.extend(piece.into_bytes());
    }
    whole.panes[0].handle_pty_bytes(stream.clone());
    feed_partitioned(&mut split.panes[0], &stream, &sizes);
    per_byte.panes[0].ingest_per_byte(&stream);
    let (a, b, c) = (
        &mut whole.panes[0],
        &mut split.panes[0],
        &mut per_byte.panes[0],
    );
    assert_eq!(
        cells(a),
        cells(b),
        "stream {stream:?}, partitions {sizes:?}"
    );
    assert_eq!(cells(a), cells(c), "stream {stream:?}");
    assert_eq!(a.cursor_coordinates(), b.cursor_coordinates());
    assert_eq!(a.cursor_coordinates(), c.cursor_coordinates());
    assert_eq!(a.pending_pty_input, b.pending_pty_input);
    assert!(
        a.pending_pty_input.is_empty(),
        "the stream asks the host nothing"
    );
    let replies = a.drain_messages_to_pty();
    assert_eq!(replies, b.drain_messages_to_pty());
    assert_eq!(replies, c.drain_messages_to_pty());
    let frame = whole.frame(true, true);
    assert_eq!(frame, split.frame(true, true));
    assert_eq!(frame, per_byte.frame(true, true));
}

fn check_frame(surface: &mut Surface, host: &mut Surface, cols: usize, rows: usize) {
    host.panes[0].handle_pty_bytes(surface.frame(false, false).into_bytes());
    let mut fresh = Surface::new(&[geom(0, 0, cols, rows)]);
    fresh.panes[0].handle_pty_bytes(surface.frame(true, false).into_bytes());
    assert_eq!(cells(&mut host.panes[0]), cells(&mut fresh.panes[0]));
}

#[hegel::test]
fn incremental_frames_match_full_repaint(tc: hegel::TestCase) {
    let (cols, rows) = (number(&tc, 1, 18), number(&tc, 1, 6));
    let mut surface = Surface::new(&[geom(0, 0, cols, rows)]);
    let mut host = Surface::new(&[geom(0, 0, cols, rows)]);
    check_frame(&mut surface, &mut host, cols, rows);
    let interval = number(&tc, 1, 4);
    for step in 0..number(&tc, 14, 28) {
        let bytes = operation(
            &tc,
            if step < 7 { step } else { number(&tc, 0, 6) },
            cols,
            rows,
        );
        surface.panes[0].handle_pty_bytes(bytes.into_bytes());
        if step % interval == 0 {
            check_frame(&mut surface, &mut host, cols, rows);
        }
    }
    check_frame(&mut surface, &mut host, cols, rows);
    check_frame(&mut surface, &mut host, cols, rows);
}

#[test]
fn fixed_frames_preserve_short_lines_styled_blanks_and_alternate_screen() {
    let mut surface = Surface::new(&[geom(0, 0, 6, 3)]);
    let mut host = Surface::new(&[geom(0, 0, 6, 3)]);
    for bytes in [
        "abcdef",
        "\rxy\x1b[K",
        "\x1b[2;1H\x1b[48;2;1;2;3m\x1b[2K\x1b[m",
        "\x1b[?1049h\x1b[Hother",
        "\x1b[H\x1b[2Jnew",
        "\x1b[?1049l",
    ] {
        surface.panes[0].handle_pty_bytes(bytes.as_bytes().to_vec());
        check_frame(&mut surface, &mut host, 6, 3);
    }
    let actual = cells(&mut host.panes[0]);
    assert_eq!(
        actual[0].iter().map(|c| c.character).collect::<String>(),
        "xy    "
    );
    for cell in &actual[1] {
        assert_eq!(cell.character, ' ');
        assert_eq!(cell.styles.background, Some(AnsiCode::RgbCode((1, 2, 3))));
    }
    for (cols, rows) in [(1, 1), (6, 3)] {
        surface.panes[0].set_geom(geom(0, 0, cols, rows));
        host.panes[0].set_geom(geom(0, 0, cols, rows));
        check_frame(&mut surface, &mut host, cols, rows);
    }
}

#[test]
fn uneven_pane_fleets_keep_offsets_styles_and_neighbors() {
    for count in [1, 2, 4, 8, 16] {
        let (cols, rows) = (37, 17);
        let across = if count >= 4 { 4 } else { count };
        let down = count / across;
        let geometries: Vec<_> = (0..count)
            .map(|i| {
                let (x, y) = (i % across * cols / across, i / across * rows / down);
                geom(
                    x,
                    y,
                    (i % across + 1) * cols / across - x,
                    (i / across + 1) * rows / down - y,
                )
            })
            .collect();
        let mut surface = Surface::new(&geometries);
        let mut host = Surface::new(&[geom(0, 0, cols, rows)]);
        for (i, pane) in surface.panes.iter_mut().enumerate() {
            pane.handle_pty_bytes(
                format!("\x1b[38;5;{}m{}\x1b[m", i + 16, (b'A' + i as u8) as char).into_bytes(),
            );
        }
        check_frame(&mut surface, &mut host, cols, rows);
        let before = cells(&mut host.panes[0]);
        for (i, g) in geometries.iter().enumerate() {
            assert_eq!(before[g.y][g.x].character, (b'A' + i as u8) as char);
            assert_eq!(
                before[g.y][g.x].styles.foreground,
                Some(AnsiCode::ColorIndex(i as u8 + 16))
            );
            assert_eq!(before[g.y][g.x + 1].character, ' ');
        }
        surface.panes[0].handle_pty_bytes(b"\x1b[H\x1b[48;2;9;8;7mZ\x1b[K".to_vec());
        check_frame(&mut surface, &mut host, cols, rows);
        let after = cells(&mut host.panes[0]);
        for g in &geometries[1..] {
            for y in g.y..g.y + g.rows.as_usize() {
                assert_eq!(
                    after[y][g.x..g.x + g.cols.as_usize()],
                    before[y][g.x..g.x + g.cols.as_usize()]
                );
            }
        }
        check_frame(&mut surface, &mut host, cols, rows);
        assert_eq!(cells(&mut host.panes[0]), after);
        for bytes in [
            "\r\nplain text that wraps and scrolls\r\n",
            "\x1b[38;5;43mindexed\x1b[48;2;7;8;9m RGB \x1b[m",
            "\x1b[2;2Hx\x1b[K",
            "\x1b[?1049h\x1b[2Jalt",
            "\x1b[H\x1b[2Jredraw",
            "\x1b[?1049l",
            "界🙂👩\u{200d}💻e\u{301}✈\u{fe0f}",
        ] {
            for pane in &mut surface.panes {
                feed_partitioned(pane, bytes.as_bytes(), &[1, 3, 2]);
            }
            check_frame(&mut surface, &mut host, cols, rows);
            check_frame(&mut surface, &mut host, cols, rows);
        }
    }
}

fn kitty_commands(frame: &str) -> Vec<(HashMap<&str, &str>, &str)> {
    frame
        .split("\x1b_G")
        .skip(1)
        .map(|tail| {
            let body = tail.split_once("\x1b\\").expect("terminated APC").0;
            let (control, payload) = body.split_once(';').unwrap_or((body, ""));
            (
                control
                    .split(',')
                    .map(|pair| pair.split_once('=').unwrap())
                    .collect(),
                payload,
            )
        })
        .collect()
}

fn kitty_replacements(
    dimensions: &[(usize, usize)],
    seed: u8,
    partitions: &[usize],
    upload_bytes: usize,
) {
    use crate::panes::kitty_graphics::test_support::{apc, apc_b64};
    let mut surface = Surface::new(&[geom(2, 1, 132, 4)]);
    let mut unsupported = Surface::new(&[geom(2, 1, 132, 4)]);
    let mut host = Surface::new(&[geom(0, 0, 134, 5)]);
    for (step, &(width, height)) in dimensions.iter().enumerate() {
        let mut noise = 0x9e3779b9u32 ^ ((seed as u32) << 16) ^ step as u32;
        let rgb: Vec<_> = (0..width * height * 3)
            .map(|_| {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                noise as u8
            })
            .collect();
        let expected: Vec<_> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        // Same delete-and-retransmit lifecycle as the benchmark, with a moving placement.
        let mut bytes = apc("a=d,d=I,i=1,q=2");
        let column = step % 2 + 1;
        bytes.extend_from_slice(format!("\x1b[2;{column}H").as_bytes());
        let chunks: Vec<_> = rgb.chunks(upload_bytes).collect();
        for (index, chunk) in chunks.iter().enumerate() {
            let more = usize::from(index + 1 < chunks.len());
            let control = if index == 0 {
                format!("a=T,f=24,t=d,i=1,s={width},v={height},C=1,q=2,m={more}")
            } else {
                format!("m={more},q=2")
            };
            bytes.extend(apc_b64(&control, chunk));
        }
        feed_partitioned(&mut surface.panes[0], &bytes, partitions);
        feed_partitioned(&mut unsupported.panes[0], &bytes, partitions);
        assert!(kitty_commands(&unsupported.frame(false, false)).is_empty());
        assert_eq!(surface.kitty.borrow().image_count(), 1);
        assert_eq!(surface.kitty.borrow().total_bytes(), expected.len());
        assert_eq!(surface.panes[0].grid.kitty_placement_count(), 1);
        assert!(surface.panes[0].drain_messages_to_pty().is_empty());
        assert!(surface.panes[0].pending_pty_input.is_empty());
        let frame = surface.frame(false, true);
        let commands = kitty_commands(&frame);
        let transmits: Vec<_> = commands
            .iter()
            .filter(|(c, _)| c.get("a").copied().unwrap_or("t") == "t")
            .collect();
        assert!(!transmits.is_empty());
        if width >= 1024 {
            assert!(
                transmits.len() > 1,
                "noisy fixture must still chunk after compression"
            );
        }
        assert_eq!(transmits[0].0["s"], width.to_string());
        assert_eq!(transmits[0].0["v"], height.to_string());
        assert_eq!(transmits[0].0["f"], "32");
        assert_eq!(transmits[0].0["o"], "z");
        for (index, (control, payload)) in transmits.iter().enumerate() {
            // Spec: data is "chunked up into chunks no larger than 4096 bytes".
            assert!(payload.len() <= 4096);
            assert_eq!(
                control["m"],
                if index + 1 < transmits.len() {
                    "1"
                } else {
                    "0"
                }
            );
        }
        host.panes[0].handle_pty_bytes(frame.into_bytes());
        let placements = host.panes[0].grid.kitty_placements();
        assert_eq!(
            placements.len(),
            1,
            "replacement must withdraw the previous placement"
        );
        let placement = &placements[0];
        assert_eq!(
            (placement.display_rect.x, placement.display_rect.y),
            ((2 + column - 1) * 8, 2 * 16)
        );
        assert_eq!(
            (placement.display_rect.width, placement.display_rect.height),
            (width, height)
        );
        let store = host.kitty.borrow();
        assert_eq!(store.image_count(), 1, "old host image must be freed");
        let image = store.get(placement.internal_id).unwrap();
        assert_eq!(
            (image.width as usize, image.height as usize),
            (width, height)
        );
        assert_eq!(image.rgba, expected);
        assert_eq!(surface.host_state.borrow()[&CLIENT].transmitted.len(), 1);
        assert_eq!(
            surface.host_state.borrow()[&CLIENT].live_placements.len(),
            1
        );
        assert!(kitty_commands(&surface.frame(false, true)).is_empty());
        // Even a forced redraw reuses the upload and placement on an unchanged host.
        assert!(kitty_commands(&surface.frame(true, true)).is_empty());
    }
    surface.panes[0].handle_pty_bytes(apc("a=d,d=I,i=1,q=2"));
    host.panes[0].handle_pty_bytes(surface.frame(false, true).into_bytes());
    assert_eq!(surface.kitty.borrow().image_count(), 0);
    assert_eq!(host.kitty.borrow().image_count(), 0);
    assert_eq!(host.panes[0].grid.kitty_placement_count(), 0);
}

#[hegel::test]
fn kitty_replacement_survives_upload_and_pty_partitions(tc: hegel::TestCase) {
    let dimensions: Vec<_> = (0..number(&tc, 2, 5))
        .map(|_| (number(&tc, 1, 40), number(&tc, 1, 16)))
        .collect();
    let partitions: Vec<_> = (0..6).map(|_| number(&tc, 1, 31)).collect();
    kitty_replacements(
        &dimensions,
        number(&tc, 0, 255) as u8,
        &partitions,
        3 * number(&tc, 1, 64),
    );
}

#[test]
fn kitty_payloads_straddle_input_and_output_base64_chunk_boundaries() {
    // RGB input reaches 4096 base64 bytes at 1024 pixels. Noise keeps the larger
    // compressed RGBA fixtures above the host chunk limit too.
    kitty_replacements(
        &[
            (767, 1),
            (768, 1),
            (769, 1),
            (1023, 1),
            (1024, 1),
            (1025, 1),
            (1, 1),
        ],
        19,
        &[1, 7, 4095, 2],
        3072,
    );
}

#[test]
fn a_wide_character_in_a_one_column_pane_erases_the_previous_frame() {
    let mut surface = Surface::new(&[geom(0, 0, 1, 3)]);
    let mut host = Surface::new(&[geom(0, 0, 1, 3)]);
    surface.panes[0].handle_pty_bytes(b"x\r\nx\r\nx".to_vec());
    check_frame(&mut surface, &mut host, 1, 3);
    surface.panes[0].handle_pty_bytes("\x1b[H界".as_bytes().to_vec());
    check_frame(&mut surface, &mut host, 1, 3);
    assert_eq!(cells(&mut host.panes[0])[1][0].character, ' ');
}

#[test]
fn multiplayer_cursor_cells_reach_native_and_ansi_and_restore_after_moving() {
    use yinz_terminal::output::NativeRenderState;
    use yinz_types::{
        data::PaletteColor,
        structured_render::{decode, WireColor},
    };
    let mut surface = Surface::new(&[geom(3, 2, 8, 3)]);
    let pane = &mut surface.panes[0];
    pane.handle_pty_bytes(b"ab\x1b[1;1H".to_vec());
    pane.render(Some(CLIENT)).unwrap();
    let cursor = pane
        .render_fake_cursor(
            PaletteColor::Rgb((10, 20, 30)),
            PaletteColor::Rgb((40, 50, 60)),
        )
        .unwrap();
    assert_eq!((cursor.x, cursor.y), (3, 2));
    assert_eq!(cursor.terminal_characters[0].character, 'a');
    let ansi = ClientId::new(2);
    let mut output = Output::default();
    output.add_clients(&HashSet::from([CLIENT, ansi]), surface.links.clone(), None);
    for client in [CLIENT, ansi] {
        output
            .add_character_chunks_to_client(client, vec![cursor.clone()], None)
            .unwrap();
    }
    let frames = output.serialize_native(
        &mut HashMap::from([(CLIENT, NativeRenderState::default())]),
        &HashMap::new(),
        &HashMap::new(),
    );
    let frame = decode(&frames[&CLIENT]).unwrap();
    let (row, cells) = frame.rows().next().unwrap();
    assert_eq!((row.x0, row.y), (3, 2));
    assert_eq!(cells[0].ch, 'a' as u32);
    assert_eq!(WireColor::unpack(cells[0].bg), WireColor::Rgb(10, 20, 30));
    assert_eq!(WireColor::unpack(cells[0].fg), WireColor::Rgb(40, 50, 60));
    assert!(output.serialize().unwrap()[&ansi].contains('a'));
    assert_eq!(pane.drain_fake_cursors().unwrap(), HashSet::from([(0, 0)]));
    pane.handle_pty_bytes(b"\x1b[1;2H".to_vec());
    let (chunks, _, _, _) = pane.render(Some(CLIENT)).unwrap().unwrap();
    let restored = chunks
        .iter()
        .flat_map(|chunk| &chunk.terminal_characters)
        .find(|cell| cell.character == 'a')
        .unwrap();
    assert_ne!(
        restored.styles.background,
        Some(AnsiCode::RgbCode((10, 20, 30)))
    );
    let moved = pane
        .render_fake_cursor(
            PaletteColor::Rgb((10, 20, 30)),
            PaletteColor::Rgb((40, 50, 60)),
        )
        .unwrap();
    assert_eq!((moved.x, moved.y), (4, 2));
}

#[test]
fn row_shift_moved_fake_cursor_cell_is_overwritten() {
    use yinz_terminal::output::{CharacterChunk, NativeRenderState};
    use yinz_types::{
        data::PaletteColor,
        pane_size::Size,
        render_negotiation as caps,
        structured_render::{decode, WireCell, WireColor},
    };
    const SIZE: Size = Size { cols: 4, rows: 3 };
    let fake = WireColor::Rgb(10, 20, 30);
    let shifting = || {
        let mut state = NativeRenderState::default();
        state.agreement.features |= caps::SHIFTS;
        HashMap::from([(CLIENT, state)])
    };
    let sizes = HashMap::from([(CLIENT, SIZE)]);
    // Serializes `chunks` and applies the frame the way a native reader does.
    let send = |links: &Rc<RefCell<LinkHandler>>,
                states: &mut HashMap<ClientId, NativeRenderState>,
                screen: &mut Vec<WireCell>,
                chunks: Vec<CharacterChunk>| {
        let mut output = Output::default();
        output.add_clients(&HashSet::from([CLIENT]), links.clone(), None);
        output
            .add_character_chunks_to_client(CLIENT, chunks, None)
            .unwrap();
        let bytes = output.serialize_native(states, &sizes, &HashMap::new())[&CLIENT].clone();
        let frame = decode(&bytes).unwrap();
        if frame.header().full_repaint() || frame.header().clear() {
            screen.fill(WireCell::BLANK);
        }
        for entry in &frame.shifts().entries {
            entry.apply(screen, SIZE.cols, SIZE.rows);
        }
        frame.apply(screen, SIZE.cols, SIZE.rows);
        frame.shifts().entries
    };
    let mut surface = Surface::new(&[geom(0, 0, SIZE.cols, SIZE.rows)]);
    let links = surface.links.clone();
    let pane = &mut surface.panes[0];
    let mut states = shifting();
    let mut screen = vec![WireCell::BLANK; SIZE.cols * SIZE.rows];
    pane.handle_pty_bytes(b"aa\r\nbb\r\ncc".to_vec());
    let (chunks, ..) = pane.render(Some(CLIENT)).unwrap().unwrap();
    send(&links, &mut states, &mut screen, chunks);
    let cursor = pane
        .render_fake_cursor(
            PaletteColor::Rgb((10, 20, 30)),
            PaletteColor::Rgb((40, 50, 60)),
        )
        .unwrap();
    assert_eq!((cursor.x, cursor.y), (2, 2));
    send(&links, &mut states, &mut screen, vec![cursor]);
    assert_eq!(WireColor::unpack(screen[2 * SIZE.cols + 2].bg), fake);
    // One bottom-row linefeed moves the painted cell up to row 1 on the viewer.
    pane.handle_pty_bytes(b"\r\n".to_vec());
    assert_eq!(pane.drain_fake_cursors().unwrap(), HashSet::from([(2, 2)]));
    let (chunks, ..) = pane.render(Some(CLIENT)).unwrap().unwrap();
    let shifts = send(&links, &mut states, &mut screen, chunks);
    assert_eq!(
        shifts.len(),
        1,
        "the frame must move rows, not resend them all"
    );
    assert_eq!((shifts[0].rows, shifts[0].lines), (3, 1));
    assert!(
        screen.iter().all(|cell| WireColor::unpack(cell.bg) != fake),
        "a moved fake cursor cell survived"
    );
    // The incremental result equals a fresh viewer's full repaint.
    pane.render_full_viewport();
    pane.set_should_render(true);
    let (chunks, ..) = pane.render(Some(CLIENT)).unwrap().unwrap();
    let mut fresh = vec![WireCell::BLANK; SIZE.cols * SIZE.rows];
    send(&links, &mut shifting(), &mut fresh, chunks);
    assert_eq!(screen, fresh);
}

#[test]
fn multiplayer_cursors_are_painted_after_shared_pane_contents() {
    use crate::ui::pane_contents_and_ui::PaneContentsAndUi;
    use yinz_terminal::output::NativeRenderState;
    use yinz_types::{
        data::PaletteColor,
        multiplayer::AttachedClients,
        structured_render::{decode, WireColor},
    };
    let viewer = ClientId::new(2);
    let ansi_client = ClientId::new(3);
    let clients = HashSet::from([CLIENT, viewer, ansi_client]);
    let attached: AttachedClients = clients.iter().copied().collect();
    let mut style = Style::default();
    style.colors.multiplayer_user_colors.player_1 = PaletteColor::Rgb((10, 20, 30));
    // The shared path is used by tiled panes and by elevated floating/overlay panes.
    for z_index in [None, Some(1)] {
        let mut surface = Surface::new(&[geom(3, 2, 8, 3)]);
        let mut pane: Box<dyn Pane> = Box::new(surface.panes.remove(0));
        let focus = HashMap::from([(CLIENT, pane.pid())]);
        pane.terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"ab\x1b[1;1H".to_vec());
        let mut native = HashMap::from([(viewer, NativeRenderState::default())]);
        let mut host = Surface::new(&[geom(0, 0, 16, 8)]);
        for column in [0, 1] {
            if column == 1 {
                pane.terminal_mut()
                    .unwrap()
                    .handle_pty_bytes(b"\x1b[1;2H".to_vec());
            }
            let mut output = Output::default();
            output.add_clients(&clients, surface.links.clone(), None);
            PaneContentsAndUi::new(
                &mut pane,
                &mut output,
                style,
                &focus,
                attached.snapshot(),
                z_index,
                false,
                false,
                false,
                crate::ui::pane_contents_and_ui::PaneHover {
                    panes: &HashMap::new(),
                    effects: yinz_types::input::options::Options::default()
                        .resolved_mouse_hover_effects(),
                },
                HashMap::new(),
                false,
                false,
                false,
                HashSet::new(),
            )
            .render_pane_contents_to_multiple_clients(clients.iter().copied())
            .unwrap();
            let frames = output.serialize_native(&mut native, &HashMap::new(), &HashMap::new());
            let frame = decode(&frames[&viewer]).unwrap();
            let mut painted = HashMap::new();
            for (row, cells) in frame.rows() {
                for (offset, cell) in cells.iter().enumerate() {
                    painted.insert((row.x0 as usize + offset, row.y as usize), *cell);
                }
            }
            let cursor = painted[&(3 + column, 2)];
            assert_eq!(WireColor::unpack(cursor.bg), WireColor::Rgb(10, 20, 30));
            if column == 1 {
                assert_ne!(
                    WireColor::unpack(painted[&(3, 2)].bg),
                    WireColor::Rgb(10, 20, 30)
                );
            }
            let ansi = output.serialize().unwrap();
            host.panes[0].handle_pty_bytes(ansi[&ansi_client].as_bytes().to_vec());
            let rendered = cells(&mut host.panes[0]);
            assert_eq!(
                rendered[2][3 + column].styles.background,
                Some(AnsiCode::RgbCode((10, 20, 30)))
            );
            if column == 1 {
                assert_ne!(
                    rendered[2][3].styles.background,
                    Some(AnsiCode::RgbCode((10, 20, 30)))
                );
            }
        }
    }
}

const DENSITY: yinz_types::structured_render::CellDensity =
    yinz_types::structured_render::CellDensity {
        normal: (8, 16),
        cell: (4, 8),
    };

/// The size the emulator reports, as an application would ask for it.
fn reported_size(pane: &mut TerminalPane) -> String {
    pane.handle_pty_bytes(b"\x1b[18t".to_vec());
    String::from_utf8(pane.drain_messages_to_pty().concat()).unwrap()
}

#[test]
fn density_sizes_the_grid_and_pty_without_moving_the_frame() {
    let shared = Some(SizeInPixels {
        width: 8,
        height: 16,
    });
    let mut surface = Surface::new(&[geom(2, 1, 10, 4)]);
    let pane = &mut surface.panes[0];
    let ordinary = pane.pty_size(shared);
    assert!(!pane.set_density(None));
    assert!(pane.set_density(Some(DENSITY)));
    assert!(!pane.set_density(Some(DENSITY)), "nothing left to change");
    assert_eq!(
        (pane.get_content_columns(), pane.get_content_rows()),
        (10, 4)
    );
    assert_eq!(pane.position_and_size(), geom(2, 1, 10, 4));
    let compact = pane.pty_size(shared);
    assert_eq!((compact.cols, compact.rows), (20, 8));
    assert_eq!(
        (compact.width_in_pixels, compact.height_in_pixels),
        (Some(80), Some(64))
    );
    assert_eq!(reported_size(pane), "\x1b[8;8;20t");

    // Every later layout derives the size from the rectangle it leaves behind.
    pane.set_geom(geom(0, 0, 6, 3));
    assert_eq!(pane.logical_size(), (12, 6));
    assert_eq!(reported_size(pane), "\x1b[8;6;12t");
    pane.set_geom(geom(2, 1, 10, 4));
    assert!(pane.set_density(None));
    assert_eq!(pane.pty_size(shared), ordinary);
    assert_eq!(reported_size(pane), "\x1b[8;4;10t");
}

#[test]
fn density_restores_foreign_state_and_banners_at_the_logical_size() {
    let mut surface = Surface::new(&[geom(0, 0, 10, 4), geom(0, 0, 40, 10), geom(0, 0, 40, 10)]);
    surface.panes[0].handle_pty_bytes(b"moved".to_vec());
    let state = surface.panes[0].terminal_state().unwrap();
    let pane = &mut surface.panes[1];
    pane.set_density(Some(DENSITY));
    pane.restore_terminal_state(&state).unwrap();
    assert_eq!(reported_size(pane), "\x1b[8;20;80t");

    let pane = &mut surface.panes[2];
    pane.set_density(Some(DENSITY));
    let command = yinz_types::input::command::RunCommand {
        command: "true".into(),
        ..Default::default()
    };
    pane.hold(None, true, command);
    let centre = |pane: &TerminalPane| {
        let rows = pane.grid.as_character_lines();
        rows.iter()
            .position(|row| row.iter().any(|cell| cell.character != ' '))
            .unwrap()
    };
    let compact = centre(pane);
    pane.set_density(None);
    assert!(
        compact > centre(pane),
        "the banner is laid out for the grid"
    );
}

#[test]
fn density_output_and_cursor_stay_inside_the_visible_rectangle() {
    let mut surface = Surface::new(&[geom(2, 1, 6, 3), geom(8, 1, 6, 3)]);
    let mut host = Surface::new(&[geom(0, 0, 16, 6)]);
    surface.panes[1].handle_pty_bytes(b"right1\r\nright2\r\nright3".to_vec());
    surface.panes[0].set_density(Some(DENSITY));
    let text = |host: &mut Surface| -> Vec<String> {
        cells(&mut host.panes[0])
            .iter()
            .map(|row| row.iter().map(|c| c.character).collect::<String>())
            .collect()
    };
    let cursors = |pane: &TerminalPane| Pane::cursor_coordinates(pane, Some(CLIENT)).is_some();
    // Twelve columns and six rows behind a window of six by three.
    for y in 1..=6 {
        let line = format!("\x1b[{y};1H{y}bcdefghijkl");
        surface.panes[0].handle_pty_bytes(line.into_bytes());
    }
    host.panes[0].handle_pty_bytes(surface.frame(false, true).into_bytes());
    assert_eq!(
        text(&mut host)[..5],
        [
            "                ",
            "  1bcdefright1  ",
            "  2bcdefright2  ",
            "  3bcdefright3  ",
            "                ",
        ]
    );
    assert!(!cursors(&surface.panes[0]));

    // Rows scroll in from below the visible edge, and must arrive whole.
    surface.panes[0].handle_pty_bytes(b"\x1b[6;1H\r\n\r\nnew".to_vec());
    host.panes[0].handle_pty_bytes(surface.frame(false, true).into_bytes());
    assert_eq!(
        text(&mut host)[1..4],
        ["  3bcdefright1  ", "  4bcdefright2  ", "  5bcdefright3  "]
    );
    for (position, shown) in [("3;6", true), ("3;7", false), ("4;6", false)] {
        surface.panes[0].handle_pty_bytes(format!("\x1b[{position}H").into_bytes());
        assert_eq!(cursors(&surface.panes[0]), shown, "{position}");
        assert!(Pane::cursor_coordinates(&surface.panes[0], None).is_some());
    }

    // An image reaching past both edges is cut to the pane, in the viewers' cells.
    use crate::panes::kitty_graphics::test_support::apc_b64;
    surface.panes[0].handle_pty_bytes(b"\x1b[2;5H".to_vec());
    surface.panes[0].handle_pty_bytes(apc_b64(
        "a=T,f=24,i=1,s=60,v=60,C=1,q=2",
        &vec![9; 60 * 60 * 3],
    ));
    host.panes[0].handle_pty_bytes(surface.frame(false, true).into_bytes());
    let placed = host.panes[0].grid.kitty_placements()[0].display_rect;
    assert_eq!((placed.x, placed.y), (6 * 8, 2 * 16));
    assert_eq!((placed.width, placed.height), (2 * 8, 2 * 16));
}

const ENLARGED: yinz_types::structured_render::CellDensity =
    yinz_types::structured_render::CellDensity {
        normal: (8, 16),
        cell: (12, 24),
    };
const IMAGES: &str = "\x1b_Ga=T,f=24,s=1,v=1,i=5,q=2,c=4,r=2;AAAA\x1b\\\
     \x1b_Ga=T,f=24,s=2,v=1,i=6,q=2;AAAAAAAA\x1b\\\
     \x1b[5;8H\x1bPq#0;2;0;0;0#0!30~-#0!30~\x1b\\";

#[test]
fn an_enlarged_shell_sends_each_image_once() {
    let mut surface = Surface::new(&[geom(0, 0, 40, 20)]);
    surface.panes[0].set_density(Some(ENLARGED));
    surface.panes[0].handle_pty_bytes(IMAGES.as_bytes().to_vec());
    let sent = surface.frame(true, true);
    assert_eq!(sent.matches("\x1b_Ga=t,").count(), 2, "{sent:?}");
    assert!(sent.contains("s=32,v=32,"), "{sent:?}");
    for bytes in ["", "text", "\x1b[?2026htext", "\x1b[?2026l"] {
        surface.panes[0].handle_pty_bytes(bytes.as_bytes().to_vec());
        for full in [false, true] {
            let sent = surface.frame(full, true);
            assert!(!sent.contains("\x1b_G"), "{bytes:?}: {sent:?}");
        }
    }
}

#[test]
fn partial_sixel_does_not_block_completed_frames() {
    for (first_image, terminator, count) in [("", "", 0), ("\x1b[2;1H\x1bPq~", "\x1b\\", 1)] {
        let mut surface = Surface::new(&[geom(0, 0, 20, 8)]);
        let pane = &mut surface.panes[0];
        pane.handle_pty_bytes(b"old".to_vec());
        pane.render(None).unwrap().unwrap();
        pane.handle_pty_bytes(format!("\x1b[?2026h\x1b[HA{first_image}").into_bytes());
        assert!(pane.render(None).unwrap().is_none());
        for (end_image, finished, next, expected) in [
            (terminator, 'A', "B\x1b[3;1H", count),
            ("\x1b\\", 'B', "C\x1b[4;1H", count + 1),
        ] {
            pane.handle_pty_bytes(
                format!("{end_image}\x1b[?2026l\x1b[?2026h\x1b[H{next}\x1bPq~").into_bytes(),
            );
            let (text, _, images, _) = pane.render(None).unwrap().unwrap();
            assert_eq!(text[0].terminal_characters[0].character, finished);
            assert_eq!(images.len(), expected);
            assert!(pane.render(None).unwrap().is_none());
        }
        pane.handle_pty_bytes(b"\x1b\\\x1b[?2026l".to_vec());
        let (text, ..) = pane.render(None).unwrap().unwrap();
        assert_eq!(text[0].terminal_characters[0].character, 'C');

        pane.handle_pty_bytes(b"\x1b[5;1H\x1bPq~".to_vec());
        assert!(pane.render(None).unwrap().is_none());
        pane.handle_pty_bytes(b"\x1b\\".to_vec());
        assert!(!pane.render(None).unwrap().unwrap().2.is_empty());
    }
}

#[test]
fn a_repaint_during_synchronized_output_keeps_an_enlarged_shells_images() {
    let mut surface = Surface::new(&[geom(0, 0, 40, 20)]);
    let pane = &mut surface.panes[0];
    pane.set_density(Some(ENLARGED));
    pane.handle_pty_bytes(IMAGES.as_bytes().to_vec());
    let mut images = |bytes: &str| {
        pane.handle_pty_bytes(bytes.as_bytes().to_vec());
        pane.render_full_viewport();
        pane.set_should_render(true);
        let (_, _, sixel, kitty) = pane.render(None).unwrap().unwrap();
        // The completed frame keeps its own copy of a Sixel, under another ID.
        let sixel: Vec<_> = sixel
            .iter()
            .map(|chunk| {
                (
                    (chunk.cell_x, chunk.cell_y),
                    (chunk.sixel_image_pixel_x, chunk.sixel_image_pixel_y),
                    (
                        chunk.sixel_image_pixel_width,
                        chunk.sixel_image_pixel_height,
                    ),
                    chunk.drawn_size,
                )
            })
            .collect();
        (sixel, kitty)
    };
    let complete = images("");
    assert_eq!((complete.0.len(), complete.1.len()), (1, 2));
    assert_eq!(images("\x1b[?2026h"), complete);
}
