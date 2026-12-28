use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use yinz_runtime::errors::prelude::*;
use yinz_terminal::output::{
    CharacterChunk, KittyImageChunk, NativePaneScroll, NativeRenderState, Output, RowShift,
};
use yinz_terminal::panes::{
    kitty_graphics::{
        parser::{DecodedImage, KittyFormat},
        store::{KittyImageStore, ScaledImageKey},
    },
    sixel::PixelRect,
    AnsiCode, CharacterStyles, LinkHandler, TerminalCharacter, DEFAULT_STYLES,
};
use yinz_terminal::{ClientId, PaneId, TerminalId};
use yinz_types::pane_size::{Size, SizeInPixels};
use yinz_types::render_negotiation::{Agreement, SHIFTS};
use yinz_types::structured_render::{
    decode, GeometryRecord, GraphicsMedium, GraphicsRecord, PaneRect,
};

const SIZE: Size = Size {
    cols: 100,
    rows: 30,
};
const SIDE: usize = 128;

struct Viewer {
    output: Output,
    states: HashMap<ClientId, NativeRenderState>,
    images: Rc<RefCell<KittyImageStore>>,
}

impl Viewer {
    fn new() -> Self {
        let images = Rc::new(RefCell::new(KittyImageStore::default()));
        let mut agreement = Agreement::default();
        agreement.features |= SHIFTS;
        let state = NativeRenderState::negotiated(agreement, None, None);
        Self {
            output: Output::new(
                Default::default(),
                Rc::new(RefCell::new(Some(SizeInPixels {
                    width: 8,
                    height: 16,
                }))),
                true,
                true,
                images.clone(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            ),
            states: HashMap::from([(ClientId::new(1), state)]),
            images,
        }
    }

    fn render(&mut self, chunks: Vec<CharacterChunk>, image: Option<Vec<u8>>) -> Result<Vec<u8>> {
        let client = ClientId::new(1);
        let pane = PaneId::Terminal(TerminalId::new(1));
        self.output.add_clients(
            &HashSet::from([client]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        self.output
            .add_character_chunks_to_client(client, chunks, None)
            .context("stage text")?;
        self.output.set_native_geometry(
            client,
            GeometryRecord {
                panes: vec![PaneRect {
                    cols: SIZE.cols as u16,
                    rows: SIZE.rows as u16,
                    ..Default::default()
                }],
            },
            vec![NativePaneScroll {
                pane,
                header_rows: 0,
                supervisor: None,
                state: None,
            }],
        );
        if let Some(bytes) = image {
            let mut store = self.images.borrow_mut();
            let id = store
                .store_image(DecodedImage {
                    bytes,
                    width: SIDE as u32,
                    height: SIDE as u32,
                    format: KittyFormat::Rgba32,
                })
                .map_err(|e| anyhow!("store synthetic image: {e:?}"))?;
            self.output.add_kitty_image_chunks_to_client(
                client,
                pane,
                vec![KittyImageChunk {
                    cell_x: 0,
                    cell_y: 0,
                    internal_image_id: id,
                    source_px_x: 0,
                    source_px_y: 0,
                    source_px_width: SIDE,
                    source_px_height: SIDE,
                    cell_offset_x: 0,
                    cell_offset_y: 0,
                    z_index: 0,
                    dest_cells: (16, 8),
                    variant_key: ScaledImageKey {
                        source: PixelRect::new(0, 0, SIDE, SIDE),
                        size: (SIDE, SIDE),
                    },
                    scaled_px: None,
                    placement_uid: store.next_placement_uid(),
                }],
                None,
            );
        }
        let bytes = self
            .output
            .serialize_native(
                &mut self.states,
                &HashMap::from([(client, SIZE)]),
                &HashMap::new(),
            )
            .remove(&client)
            .context("missing native frame")?;
        let frame = decode(&bytes).map_err(|e| anyhow!("invalid native frame: {e:?}"))?;
        self.states
            .get_mut(&client)
            .context("viewer state")?
            .acknowledge(frame.header().seq);
        Ok(bytes)
    }
}

fn line(x: usize, y: usize, text: &str, color: u8) -> CharacterChunk {
    let style = CharacterStyles {
        foreground: Some(AnsiCode::ColorIndex(color)),
        ..DEFAULT_STYLES
    };
    CharacterChunk::new(
        text.chars()
            .map(|c| TerminalCharacter::new_styled(c, style.into()))
            .collect(),
        x,
        y,
    )
}

fn logs(first: usize, shift: bool) -> Vec<CharacterChunk> {
    (0..SIZE.rows)
        .map(|y| {
            let id = first + y;
            let message = format!(
                "[{id:05}] test parser::case_{:03} ... ok  elapsed={} ms",
                id % 73,
                id * 37 % 109
            );
            let mut row = line(
                0,
                y,
                &format!("{message:100}"),
                if id.is_multiple_of(7) { 3 } else { 7 },
            );
            row.row_shift = shift.then_some(RowShift {
                x: 0,
                top: 0,
                width: SIZE.cols,
                height: SIZE.rows,
                lines: 1,
                moved: y + 1 < SIZE.rows,
            });
            row
        })
        .collect()
}

fn shell_frame(shell: &mut Viewer, chunk: CharacterChunk, cursor_x: usize) -> Result<Vec<u8>> {
    let client = ClientId::new(1);
    // Tab sets crop coordinates separately from the visible cursor move and style reset.
    shell.output.set_cursor_coordinates(client, cursor_x, 0);
    let movement = format!("\x1b[1;{}H\x1b[m", cursor_x + 1);
    shell
        .output
        .add_post_vte_instruction_to_client(client, &movement);
    let bytes = shell
        .render(vec![chunk], None)
        .context("render shell frame")?;
    let frame = decode(&bytes).map_err(|e| anyhow!("invalid shell frame: {e:?}"))?;
    let header = frame.header();
    assert!(header.cursor_visible);
    assert_eq!(
        (usize::from(header.cursor_x), header.cursor_y),
        (cursor_x, 0)
    );
    assert!(frame.sideband().ends_with(movement.as_bytes()));
    Ok(bytes)
}

pub fn corpus() -> Result<Vec<(&'static str, Vec<u8>)>> {
    let mut frames = Vec::new();
    let mut shell = Viewer::new();
    shell
        .output
        .add_post_vte_instruction_to_client(ClientId::new(1), "\x1b[?25h");
    shell_frame(&mut shell, line(0, 0, "$ ", 2), 2).context("show prompt")?;
    for (x, c) in "cargo test -p yinz-terminal --lib".chars().enumerate() {
        let bytes = shell_frame(&mut shell, line(x + 2, 0, &c.to_string(), 7), x + 3)
            .context("echo character")?;
        assert!(bytes.len() < 256);
        frames.push(("typing", bytes));
    }

    for name in ["codex", "claude"] {
        let mut viewer = Viewer::new();
        viewer.render(vec![line(0, 0, "Review the parser changes", 7)], None)?;
        for step in 0..24 {
            let chunks = if name == "codex" {
                let mut rows = vec![line(0, 2, &format!("• Working ({step}s)"), 6)];
                if step % 4 == 0 {
                    rows.push(line(
                        0,
                        3,
                        &format!(
                            "  └ Read src/parser.rs lines {}..{}",
                            step * 10,
                            step * 10 + 40
                        ),
                        7,
                    ));
                }
                rows
            } else {
                let mut rows = vec![line(
                    0,
                    2,
                    &format!("✻ Editing… ({step}s · {} tokens)", step * 113),
                    3,
                )];
                if step % 3 == 0 {
                    for y in 0..8 {
                        let sign = if y % 2 == 0 { "-" } else { "+" };
                        rows.push(line(
                            0,
                            y + 3,
                            &format!(
                                "  {} {sign}    let item = parse(input[{}]);",
                                step * 8 + y,
                                step + y
                            ),
                            1 + (y % 2) as u8,
                        ));
                    }
                }
                rows
            };
            frames.push((name, viewer.render(chunks, None)?));
        }
    }

    let mut viewer = Viewer::new();
    viewer.render(logs(0, false), None)?;
    for i in 1..=24 {
        let bytes = viewer.render(logs(i, true), None)?;
        assert!(!decode(&bytes).expect("validated frame").shifts().is_empty());
        frames.push(("scroll", bytes));
    }
    for i in 0..8 {
        viewer
            .output
            .mark_host_display_cleared_for_client(ClientId::new(1));
        let bytes = viewer.render(logs(i * SIZE.rows, false), None)?;
        assert!(decode(&bytes).expect("validated frame").header().clear());
        frames.push(("repaint", bytes));
    }

    let mut seed = 42u32;
    for name in ["tiles", "noise"] {
        let mut viewer = Viewer::new();
        viewer.render(vec![], None)?;
        for i in 0..8 {
            let mut pixels = Vec::new();
            for p in 0..SIDE * SIDE {
                if name == "tiles" {
                    pixels.extend([
                        ((p % SIDE) / 16 * 32) as u8,
                        (p / SIDE / 16 * 32) as u8,
                        i,
                        255,
                    ]);
                } else {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    pixels.extend(seed.to_le_bytes());
                }
            }
            let bytes = viewer.render(vec![], Some(pixels))?;
            let records = decode(&bytes).expect("validated frame").graphics();
            assert!(records.iter().any(|record| matches!(
                record,
                GraphicsRecord::Residency {
                    medium: GraphicsMedium::Inline,
                    data,
                    ..
                } if data.len() == SIDE * SIDE * 4
            )));
            frames.push((name, bytes));
        }
    }
    Ok(frames)
}
