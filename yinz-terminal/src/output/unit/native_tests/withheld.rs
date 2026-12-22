//! Frames composed for a native client but never sent, because its window is full.
use super::super::output_tests::{create_test_kitty_parts, kitty_chunk, store_test_kitty_image};
use super::*;
use crate::ui::damage::CellRect;

const CLIENT: ClientId = ClientId::new(1);
const OTHER: ClientId = ClientId::new(2);
const SIZE: Size = Size { cols: 12, rows: 4 };

fn pass(clients: &[ClientId]) -> Output {
    let mut output = Output::default();
    output.add_clients(
        &clients.iter().copied().collect(),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    for client in clients {
        output.set_native_geometry(*client, tiled_geometry(), Vec::new());
    }
    output
}

fn row(text: &str) -> Vec<CharacterChunk> {
    vec![CharacterChunk::new(
        text.chars().map(TerminalCharacter::new).collect(),
        2,
        1,
    )]
}

fn send(
    output: &mut Output,
    states: &mut HashMap<ClientId, NativeRenderState>,
) -> HashMap<ClientId, Vec<u8>> {
    let sizes = states.keys().map(|client| (*client, SIZE)).collect();
    output.serialize_native(states, &sizes, &HashMap::new())
}

/// Viewers that were sent one whole frame, with the cursor shown at the origin.
fn viewers(clients: &[ClientId]) -> HashMap<ClientId, NativeRenderState> {
    let mut states = clients
        .iter()
        .map(|client| (*client, NativeRenderState::default()))
        .collect();
    let mut output = pass(clients);
    for client in clients {
        output
            .add_character_chunks_to_client(*client, row("first"), None)
            .unwrap();
        output.add_post_vte_instruction_to_client(*client, "\x1b[?25h\x1b[1;1H\x1b[m");
    }
    assert_eq!(send(&mut output, &mut states).len(), clients.len());
    states
}

fn withhold(output: &mut Output, state: &mut NativeRenderState) -> bool {
    output.withhold_client(CLIENT, state, Some(SIZE), None, false)
}

#[test]
fn a_withheld_pass_is_a_change_only_if_the_client_would_see_one() {
    let post = |text: &'static str| {
        move |output: &mut Output| output.add_post_vte_instruction_to_client(CLIENT, text)
    };
    let popup = CellRect {
        x: 1,
        y: 1,
        cols: 3,
        rows: 2,
    };
    type Compose = Box<dyn Fn(&mut Output)>;
    let cases: Vec<(&str, Compose, bool)> = vec![
        ("nothing", Box::new(|_| {}), false),
        (
            "hide and show",
            Box::new(post("\x1b[?25l\x1b[?25h\x1b[1;1H\x1b[m")),
            false,
        ),
        (
            "cells",
            Box::new(|output| {
                output
                    .add_character_chunks_to_client(CLIENT, row("later"), None)
                    .unwrap();
            }),
            true,
        ),
        ("cursor move", Box::new(post("\x1b[2;3H")), true),
        ("cursor shape", Box::new(post("\x1b[4 q")), true),
        ("cursor hide", Box::new(post("\x1b[?25l")), true),
        ("title", Box::new(post("\x1b]0;title\x07")), true),
        ("bell", Box::new(post("\x07")), true),
        ("clear", Box::new(post("\x1b[2J")), true),
        (
            "marked clear",
            Box::new(|output| output.mark_host_display_cleared_for_client(CLIENT)),
            true,
        ),
        (
            "geometry",
            Box::new(|output| {
                output.set_native_geometry(CLIENT, Default::default(), Vec::new());
            }),
            true,
        ),
        (
            "popup",
            Box::new(move |output| output.add_native_popup(CLIENT, popup, false)),
            true,
        ),
    ];
    for (name, compose, stale) in cases {
        let mut states = viewers(&[CLIENT]);
        let state = states.get_mut(&CLIENT).unwrap();
        let mut output = pass(&[CLIENT]);
        compose(&mut output);
        assert_eq!(withhold(&mut output, state), stale, "{name}");
        assert_eq!(state.skipped_frames().is_some(), stale, "{name}");
        let cleared = state
            .skipped_frames()
            .is_some_and(|skipped| skipped.cleared);
        assert_eq!(cleared, name.contains("clear"), "{name}");
        // Nothing of it is left to send.
        assert!(send(&mut output, &mut states).is_empty(), "{name}");
    }
}

#[test]
fn a_withheld_resize_or_change_outside_the_output_is_a_change() {
    let presentation = Presentation {
        terminal: SIZE,
        content: SIZE,
        background: yinz_types::data::PaletteColor::EightBit(0),
    };
    let larger = Size {
        cols: SIZE.cols + 1,
        ..SIZE
    };
    for (size, presentation, changed, cleared) in [
        (larger, None, false, true),
        (SIZE, Some(presentation), false, true),
        (SIZE, None, true, false),
    ] {
        let mut states = viewers(&[CLIENT]);
        let state = states.get_mut(&CLIENT).unwrap();
        let mut output = pass(&[CLIENT]);
        assert!(output.withhold_client(CLIENT, state, Some(size), presentation, changed));
        assert_eq!(state.skipped_frames().unwrap().cleared, cleared);
    }
}

#[test]
fn a_withheld_image_or_its_removal_is_a_change() {
    let parts = create_test_kitty_parts();
    let image = store_test_kitty_image(&parts.0, 30, 40);
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    let compose = |images: usize| {
        let mut output = Output {
            kitty_image_store: parts.0.clone(),
            kitty_host_state: parts.2.clone(),
            ..Default::default()
        };
        output.add_clients(
            &HashSet::from([CLIENT]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 10,
            height: 20,
        });
        set_image_pane(&mut output, CLIENT, pane, 12, 4);
        let chunks = (0..images).map(|_| kitty_chunk(image, 1, 2, 1)).collect();
        output.add_kitty_image_chunks_to_client(CLIENT, pane, chunks, None);
        output
    };
    // Before the image was sent, then after.
    for shown in [false, true] {
        let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
        send(&mut compose(shown.into()), &mut states);
        let state = states.get_mut(&CLIENT).unwrap();
        assert!(withhold(&mut compose((!shown).into()), state));
        // The next frame is still built on the one the client has.
        let frames = send(&mut compose((!shown).into()), &mut states);
        assert!(!decode(&frames[&CLIENT]).unwrap().graphics().is_empty());
    }
}

/// A skipped frame leaves no trace in the sequence, the links or the other client's frame, and
/// what it cleared or rang is remembered however many more are skipped.
#[test]
fn withheld_passes_keep_the_last_frame_as_the_baseline() {
    let mut states = viewers(&[CLIENT, OTHER]);
    for (step, instruction) in ["\x07", "\x1b[2J", "\x1b[2;2H"].into_iter().enumerate() {
        let mut output = pass(&[CLIENT, OTHER]);
        for client in [CLIENT, OTHER] {
            output
                .add_character_chunks_to_client(client, row("later"), None)
                .unwrap();
        }
        output.add_post_vte_instruction_to_client(CLIENT, instruction);
        assert!(withhold(&mut output, states.get_mut(&CLIENT).unwrap()));
        let frames = send(&mut output, &mut states);
        assert!(!frames.contains_key(&CLIENT));
        let other = decode(&frames[&OTHER]).unwrap();
        assert_eq!(other.header().seq, step as u64 + 2);
    }
    // An empty pass does not make what the client shows current again.
    let mut output = pass(&[CLIENT]);
    let state = states.get_mut(&CLIENT).unwrap();
    assert!(withhold(&mut output, state));
    assert!(state.skipped_frames().unwrap().cleared);

    let mut output = pass(&[CLIENT]);
    output
        .add_character_chunks_to_client(CLIENT, row("whole"), None)
        .unwrap();
    // The held bell comes before what this pass itself says.
    output.add_post_vte_instruction_to_client(CLIENT, "\x1b]0;title\x07");
    let frames = send(&mut output, &mut states);
    let frame = decode(&frames[&CLIENT]).unwrap();
    assert_eq!(frame.header().seq, 2);
    assert_eq!(frame.sideband(), b"\x07\x1b]0;title\x07");
    assert_eq!(states[&CLIENT].skipped_frames(), None);
}

/// What a viewer shows, with links and clusters resolved: each cell's text, style and link.
struct Reader {
    cells: Vec<WireCell>,
    clusters: HashMap<usize, String>,
    links: HashMap<u8, String>,
}

impl Reader {
    fn new() -> Self {
        Self {
            cells: vec![WireCell::BLANK; SIZE.cols * SIZE.rows],
            clusters: HashMap::new(),
            links: HashMap::new(),
        }
    }

    /// Returns the rows of cells the frame carries.
    fn apply(&mut self, bytes: &[u8]) -> Vec<usize> {
        let frame = decode(bytes).unwrap();
        if frame.header().full_repaint() || frame.header().clear() {
            *self = Self::new();
        }
        for entry in frame.links().entries {
            self.links.insert(entry.id, entry.uri);
        }
        for shift in frame.shifts().entries {
            shift.apply(&mut self.cells, SIZE.cols, SIZE.rows);
            self.clusters = std::mem::take(&mut self.clusters)
                .into_iter()
                .filter_map(|(at, text)| {
                    let at = shift.moved_position(at, SIZE.cols).unwrap_or(Some(at))?;
                    Some((at, text))
                })
                .collect();
        }
        let clusters = frame.clusters();
        let mut rows = vec![];
        for (record, cells) in frame.rows() {
            rows.push(usize::from(record.y));
            let start = usize::from(record.y) * SIZE.cols + usize::from(record.x0);
            for (at, cell) in (start..).zip(cells.iter()) {
                self.clusters.remove(&at);
                self.cells[at] = *cell;
                if let Some(text) = cell.cluster_id().and_then(|id| clusters.get(id)) {
                    self.cells[at].ch = 0;
                    self.clusters.insert(at, text.to_owned());
                }
            }
        }
        rows
    }

    fn cells(&self) -> Vec<(WireCell, Option<&String>, Option<&String>)> {
        self.cells
            .iter()
            .enumerate()
            .map(|(at, cell)| {
                let link = (cell.link != 0).then(|| &self.links[&cell.link]);
                (WireCell { link: 0, ..*cell }, self.clusters.get(&at), link)
            })
            .collect()
    }
}

/// Viewers of a screen that changes at random, of which one misses frames at random. Whatever it
/// missed, one repaint without a clear leaves it showing what the other shows.
#[test]
fn a_repaint_of_only_what_differs_shows_what_every_frame_would_have() {
    // Fixed seeds: a failure names the one that reproduces it.
    for seed in 1..=40_u64 {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut below = |limit: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % limit) as usize
        };
        let links = Rc::new(RefCell::new(LinkHandler::new()));
        let mut uris = 0;
        let mut new_row = |below: &mut dyn FnMut(u64) -> usize| {
            // Each fills the row.
            let mut cells = grid_cells(
                [
                    "plain  text ",
                    "other  text ",
                    "e\u{301}e\u{301} \u{4e2d}\u{6587} a\u{302}bcx",
                    "e\u{300}e\u{301} \u{4e2d}\u{6587} abcd",
                    "            ",
                ][below(5)],
            );
            if below(3) == 0 {
                // Enough different links to use every id and reassign them.
                uris += 1;
                let uri = format!("https://example.com/{uris}");
                let at = below(3);
                cells[at] = linked_character(&mut links.borrow_mut(), &uri, 'l');
            }
            cells
        };
        let mut screen: Vec<_> = (0..SIZE.rows).map(|_| new_row(&mut below)).collect();
        let mut agreed = NativeRenderState::default();
        agreed.agreement.features |= yinz_types::render_negotiation::SHIFTS;
        let mut other = NativeRenderState::default();
        other.agreement = agreed.agreement.clone();
        let mut states = HashMap::from([(CLIENT, agreed), (OTHER, other)]);
        let mut readers = HashMap::from([(CLIENT, Reader::new()), (OTHER, Reader::new())]);
        let mut had_popup = false;
        let mut recoveries = 0;
        for step in 0..250 {
            let mut changed: Vec<usize> = vec![];
            let popup = below(3) == 0;
            let scrolls = step > 0 && !popup && !had_popup && below(4) == 0;
            if scrolls {
                screen.remove(0);
                screen.push(new_row(&mut below));
                changed.extend(0..SIZE.rows);
            } else {
                for _ in 0..below(3) {
                    let row = below(SIZE.rows as u64);
                    screen[row] = new_row(&mut below);
                    changed.push(row);
                }
                if step == 0 || had_popup {
                    changed.extend(0..SIZE.rows);
                }
            }
            had_popup = popup;
            let skipped = states[&CLIENT].skipped_frames().is_some();
            let mut output = Output::default();
            output.add_clients(&HashSet::from([CLIENT, OTHER]), links.clone(), None);
            for client in [CLIENT, OTHER] {
                let mut chunks: Vec<_> = (0..SIZE.rows)
                    .filter(|row| (client == CLIENT && skipped) || changed.contains(row))
                    .map(|row| {
                        let mut chunk = CharacterChunk::new(screen[row].clone(), 0, row);
                        chunk.row_shift = scrolls.then_some(RowShift {
                            x: 0,
                            top: 0,
                            width: SIZE.cols,
                            height: SIZE.rows,
                            lines: 1,
                            moved: row + 1 < SIZE.rows,
                        });
                        if client == CLIENT && skipped {
                            chunk.row_shift = None;
                        }
                        chunk
                    })
                    .collect();
                if popup {
                    // Painted over the rows, and the same on every pass.
                    chunks.push(CharacterChunk::new(grid_cells("popup"), 3, 2));
                }
                output
                    .add_character_chunks_to_client(client, chunks, None)
                    .unwrap();
            }
            if step > 0 && below(3) > 0 {
                withhold(&mut output, states.get_mut(&CLIENT).unwrap());
            }
            let frames = send(&mut output, &mut states);
            for (client, frame) in &frames {
                readers.get_mut(client).unwrap().apply(frame);
            }
            if frames.contains_key(&CLIENT) {
                recoveries += usize::from(skipped);
                assert_eq!(
                    readers[&CLIENT].cells(),
                    readers[&OTHER].cells(),
                    "seed {seed}, step {step}"
                );
            }
        }
        assert!(recoveries > 20, "seed {seed}: {recoveries}");
    }
}

/// Leaves the client stale, then repaints it. Returns the rows of cells the repaint carries.
fn repainted_rows(
    states: &mut HashMap<ClientId, NativeRenderState>,
    compose: impl Fn() -> Output,
) -> Vec<usize> {
    let state = states.get_mut(&CLIENT).unwrap();
    assert!(compose().withhold_client(CLIENT, state, Some(SIZE), None, true));
    let frames = send(&mut compose(), states);
    assert!(!decode(&frames[&CLIENT]).unwrap().header().clear());
    Reader::new().apply(&frames[&CLIENT])
}

#[test]
fn a_repaint_leaves_out_rows_that_the_client_shows_or_never_sees() {
    let compose = |rows: [&'static str; 3], popup: bool| {
        move || {
            let mut output = pass(&[CLIENT]);
            let mut chunks: Vec<_> = rows
                .iter()
                .enumerate()
                .map(|(y, text)| CharacterChunk::new(grid_cells(text), 0, y))
                .collect();
            if popup {
                chunks.push(CharacterChunk::new(grid_cells("popup"), 1, 1));
            }
            output
                .add_character_chunks_to_client(CLIENT, chunks, None)
                .unwrap();
            output
        }
    };
    let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
    let first = ["first", "second", "e\u{301}"];
    send(&mut compose(first, true)(), &mut states);
    assert!(repainted_rows(&mut states, compose(first, true)).is_empty());
    // Only cells under the popup differ.
    let under = ["first", "sECOnd", "e\u{301}"];
    assert!(repainted_rows(&mut states, compose(under, true)).is_empty());
    // Without the popup they show. The row is sent once.
    assert_eq!(repainted_rows(&mut states, compose(under, false)), [1]);
    // A row that shows is sent whole, and what covers it is painted again.
    let beside = ["first", "SECOnd", "e\u{300}"];
    assert_eq!(
        repainted_rows(&mut states, compose(beside, true)),
        [1, 2, 1]
    );
    assert!(repainted_rows(&mut states, compose(beside, true)).is_empty());

    // A stream cut back to an earlier frame leaves nothing to rely on.
    states.get_mut(&CLIENT).unwrap().retain_prefix(1);
    assert_eq!(
        repainted_rows(&mut states, compose(beside, false)),
        [0, 1, 2]
    );
}

/// A viewer keeps a Sixel until the cells under it are written, whatever those cells say.
#[test]
fn a_repaint_writes_the_cells_under_a_sixel() {
    use crate::panes::sixel::SixelGrid;
    let template = Output::default();
    *template.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 10,
        height: 20,
    });
    let mut grid = SixelGrid::new(
        template.character_cell_size.clone(),
        template.sixel_image_store.clone(),
    );
    grid.start_image(None, vec![], vec![]);
    grid.handle_byte(b'~');
    assert!(grid.end_image(0, 0).is_some());
    let image = grid.image_coordinates().next().unwrap().0;
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    let compose = |shown: bool| {
        let template = &template;
        move || {
            let mut output = template.clone();
            output.add_clients(
                &HashSet::from([CLIENT]),
                Rc::new(RefCell::new(LinkHandler::new())),
                None,
            );
            // The pane has the first two rows.
            set_image_pane(&mut output, CLIENT, pane, 12, 2);
            let chunks = (0..SIZE.rows)
                .map(|y| CharacterChunk::new(grid_cells("            "), 0, y))
                .collect();
            output
                .add_character_chunks_to_client(CLIENT, chunks, None)
                .unwrap();
            let sixel = SixelImageChunk {
                cell_x: 1,
                cell_y: 1,
                sixel_image_pixel_x: 0,
                sixel_image_pixel_y: 0,
                sixel_image_pixel_width: 1,
                sixel_image_pixel_height: 6,
                sixel_image_id: image,
            };
            if shown {
                output.add_sixel_image_chunks_to_client(CLIENT, pane, vec![sixel], None);
            }
            output
        }
    };
    let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
    send(&mut compose(true)(), &mut states);
    assert_eq!(repainted_rows(&mut states, compose(true)), [0, 1]);
    // The image is gone, and the cells are as blank as they were under it.
    assert_eq!(repainted_rows(&mut states, compose(false)), [0, 1]);
    assert!(repainted_rows(&mut states, compose(false)).is_empty());
}
