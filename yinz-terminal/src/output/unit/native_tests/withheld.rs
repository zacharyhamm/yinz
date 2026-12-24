//! Frames composed for a native client but never sent, because its window is full.
use super::super::output_tests::{create_test_kitty_parts, kitty_chunk, store_test_kitty_image};
use super::*;
use crate::panes::sixel::SixelGrid;
use crate::ui::damage::CellRect;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{PaneRect, ShiftEntry};

const CLIENT: ClientId = ClientId::new(1);
const OTHER: ClientId = ClientId::new(2);
const SIZE: Size = Size { cols: 12, rows: 4 };
const PANE: PaneId = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));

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

/// No cell or pane changes with the tab groups in a tab that shows no bar.
#[test]
fn a_withheld_pass_is_a_change_if_tab_groups_came_or_went() {
    for (features, told) in [(0, false), (caps::PANE_GRIDS | caps::TALL_TABS, true)] {
        for before in [false, true] {
            for after in [false, true] {
                let compose = |groups: bool| {
                    let mut output = pass(&[CLIENT]);
                    if groups {
                        output.set_tab_groups_shown(CLIENT);
                    }
                    output
                };
                let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
                let state = states.get_mut(&CLIENT).unwrap();
                state.agreement.version = 4;
                state.agreement.features |= caps::GEOMETRY | features;
                assert_eq!(send(&mut compose(before), &mut states).len(), 1);
                let state = states.get_mut(&CLIENT).unwrap();
                assert_eq!(
                    withhold(&mut compose(after), state),
                    told && before != after,
                    "{features}: {before} {after}"
                );
            }
        }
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
        set_image_pane(&mut output, CLIENT, PANE, 12, 4);
        let chunks = (0..images).map(|_| kitty_chunk(image, 1, 2, 1)).collect();
        output.add_kitty_image_chunks_to_client(CLIENT, PANE, chunks, None);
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
        agreed.agreement.features |= caps::SHIFTS;
        let mut other = NativeRenderState::default();
        other.agreement = agreed.agreement.clone();
        let mut states = HashMap::from([(CLIENT, agreed), (OTHER, other)]);
        let mut readers = HashMap::from([(CLIENT, Reader::new()), (OTHER, Reader::new())]);
        let mut had_popup = false;
        let (mut recoveries, mut shifted) = (0, 0);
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
                set_image_pane(&mut output, client, PANE, 12, 4);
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
                let shifts = decode(&frames[&CLIENT]).unwrap().shifts();
                shifted += usize::from(skipped && !shifts.is_empty());
                assert_eq!(
                    readers[&CLIENT].cells(),
                    readers[&OTHER].cells(),
                    "seed {seed}, step {step}"
                );
            }
        }
        assert!(recoveries > 20, "seed {seed}: {recoveries}");
        assert!(shifted > 5, "seed {seed}: {shifted}");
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

/// Output scrolled by an amount nobody recorded. The repaint finds the rows the viewer has.
#[test]
fn a_repaint_moves_the_rows_that_scrolled() {
    // Two panes side by side, of 6 columns and 4 rows, and a popup over the first.
    let compose = |left: [&'static str; 4], right: [&'static str; 4], popup: Option<usize>| {
        move || {
            let mut output = Output::default();
            output.add_clients(
                &HashSet::from([CLIENT]),
                Rc::new(RefCell::new(LinkHandler::new())),
                None,
            );
            let mut geometry = tiled_geometry();
            let first = geometry.panes[1];
            geometry.panes[0] = PaneRect { x: 0, ..first };
            let scroll = [1, 2].map(|pane| NativePaneScroll {
                header_rows: 0,
                pane: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(pane)),
                supervisor: None,
                state: None,
            });
            output.set_native_geometry(CLIENT, geometry, scroll.to_vec());
            let rows = left.iter().enumerate().map(|(y, text)| (0, y, *text));
            let rows = rows.chain(right.iter().enumerate().map(|(y, text)| (6, y, *text)));
            let popup = popup.map(|y| (1, y, "pop"));
            let chunks = rows
                .chain(popup)
                .map(|(x, y, text)| CharacterChunk::new(grid_cells(&format!("{text:<3}")), x, y));
            // Rows of a pane fill its width.
            let chunks = chunks
                .map(|mut chunk| {
                    if chunk.width() < 6 && chunk.x != 1 {
                        let blank = vec![TerminalCharacter::new(' '); 6 - chunk.width()];
                        chunk.terminal_characters.extend(blank);
                    }
                    chunk
                })
                .collect();
            output
                .add_character_chunks_to_client(CLIENT, chunks, None)
                .unwrap();
            output
        }
    };
    let entry = |x, lines| ShiftEntry {
        x,
        y: 0,
        cols: 6,
        rows: 4,
        lines,
    };
    let repaint = |shifts: bool, next: &dyn Fn() -> Output| {
        let mut state = NativeRenderState::default();
        if shifts {
            state.agreement.features |= caps::SHIFTS;
        }
        let mut states = HashMap::from([(CLIENT, state)]);
        let first = ["a", "b", "c", "d"];
        send(
            &mut compose(first, ["1", "2", "3", "4"], None)(),
            &mut states,
        );
        let state = states.get_mut(&CLIENT).unwrap();
        assert!(withhold(&mut next(), state));
        let frames = send(&mut next(), &mut states);
        let frame = decode(&frames[&CLIENT]).unwrap();
        let rows = frame
            .rows()
            .map(|(row, _)| (row.x0, row.y))
            .collect::<Vec<_>>();
        (frame.shifts().entries, rows)
    };
    let still = ["1", "2", "3", "4"];
    let one = compose(["b", "c", "d", "e"], still, None);
    assert_eq!(repaint(true, &one), (vec![entry(0, 1)], vec![(0, 3)]));
    // Each pane moves by its own amount.
    let both = compose(["b", "c", "d", "e"], ["3", "4", "5", "6"], None);
    assert_eq!(
        repaint(true, &both),
        (vec![entry(0, 1), entry(6, 2)], vec![(0, 3), (6, 2), (6, 3)])
    );
    // A viewer that did not agree to shifts gets the rows.
    assert_eq!(
        repaint(false, &one),
        (vec![], (0..4).map(|y| (0, y)).collect())
    );
    // Nothing is moved for rows that are gone, or if more of them are still in place.
    let new = compose(["w", "x", "y", "z"], still, None);
    assert_eq!(repaint(true, &new).0, []);
    let edited = compose(["a", "c", "c", "d"], still, None);
    assert_eq!(repaint(true, &edited), (vec![], vec![(0, 1)]));
    // A popup's row is sent with what it covers, and the others still move.
    let under = compose(["b", "c", "d", "e"], still, Some(3));
    assert_eq!(
        repaint(true, &under),
        (vec![entry(0, 1)], vec![(0, 3), (1, 3)])
    );
}

/// A pane of two blank rows with these Sixels, in the order they are drawn, above blank rows.
fn blank_pane(template: &Output, sixels: &[SixelImageChunk]) -> Output {
    let mut output = template.clone();
    output.add_clients(
        &HashSet::from([CLIENT]),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    set_image_pane(&mut output, CLIENT, PANE, 12, 2);
    let chunks = (0..SIZE.rows)
        .map(|y| CharacterChunk::new(grid_cells("            "), 0, y))
        .collect();
    output
        .add_character_chunks_to_client(CLIENT, chunks, None)
        .unwrap();
    output.add_sixel_image_chunks_to_client(CLIENT, PANE, sixels.to_vec(), None);
    output
}

/// An output with images of these widths and numbers of six-pixel bands, all in one cell. The
/// grids keep them stored.
fn stored_sixels<const N: usize>(
    images: [(usize, usize); N],
) -> (Output, [(SixelGrid, SixelImageChunk); N]) {
    let template = Output::default();
    *template.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 10,
        height: 20,
    });
    let chunks = images.map(|(width, bands)| {
        let mut grid = SixelGrid::new(
            template.character_cell_size.clone(),
            template.sixel_image_store.clone(),
        );
        grid.start_image(None, vec![], vec![]);
        for byte in vec!["~".repeat(width); bands].join("-").bytes() {
            grid.handle_byte(byte);
        }
        assert_eq!(grid.end_image(0, 0), Some((6 * bands, width)));
        let id = grid.image_coordinates().next().unwrap().0;
        // As from a pane, the chunk covers the whole cell.
        let chunk = SixelImageChunk {
            drawn_size: None,
            cell_x: 1,
            cell_y: 1,
            sixel_image_pixel_x: 0,
            sixel_image_pixel_y: 0,
            sixel_image_pixel_width: 10,
            sixel_image_pixel_height: 20,
            sixel_image_id: id,
        };
        (grid, chunk)
    });
    (template, chunks)
}

/// A viewer keeps a Sixel until the cells under it are written, whatever those cells say.
#[test]
fn a_repaint_writes_the_cells_under_a_sixel_only_when_it_changes() {
    let (template, [(_grid, sixel)]) = stored_sixels([(1, 1)]);
    let shown = || blank_pane(&template, &[sixel]);
    let gone = || blank_pane(&template, &[]);
    let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
    send(&mut shown(), &mut states);
    assert!(repainted_rows(&mut states, shown).is_empty());
    // The image is gone, and the cells are as blank as they were under it.
    assert_eq!(repainted_rows(&mut states, gone), [0, 1]);
    assert!(repainted_rows(&mut states, gone).is_empty());
}

/// Sixels in one cell hide each other only where they overlap, so each that still shows counts.
#[test]
fn a_repaint_draws_a_sixel_that_another_one_covers_in_part() {
    let (template, stored) = stored_sixels([(8, 1), (4, 2), (4, 1)]);
    let [wide, tall, small] = [0, 1, 2].map(|at: usize| stored[at].1);
    let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
    send(&mut blank_pane(&template, &[wide]), &mut states);
    let mut repaint = |sixels: &[SixelImageChunk]| {
        let state = states.get_mut(&CLIENT).unwrap();
        let mut held = blank_pane(&template, sixels);
        assert!(held.withhold_client(CLIENT, state, Some(SIZE), None, true));
        let frames = send(&mut blank_pane(&template, sixels), &mut states);
        let frame = decode(&frames[&CLIENT]).unwrap();
        (frame.rows().count(), frame.graphics().len())
    };
    // The last Sixel over the cell is the one it showed before, but the other reaches below it.
    assert_eq!(repaint(&[tall, wide]), (2, 2));
    assert_eq!(repaint(&[tall, wide]), (0, 0));
    // The same images in the other order show other pixels.
    assert_eq!(repaint(&[wide, tall]), (2, 2));
    // One that is hidden whole changes nothing.
    assert_eq!(repaint(&[small, wide, tall]), (0, 0));
    assert_eq!(repaint(&[wide]), (2, 1));
}

/// The byte limit follows the ACKs of frames that were sent. One that was withheld in between
/// has none, and must not change it or the bytes counted as outstanding.
#[test]
fn a_withheld_pass_is_no_sample_for_the_byte_limit() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let limit = |withheld: bool| {
        let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
        let compose = |text: &str| {
            let mut output = pass(&[CLIENT]);
            let rows = (0..SIZE.rows)
                .map(|y| CharacterChunk::new(grid_cells(text), 0, y))
                .collect();
            output
                .add_character_chunks_to_client(CLIENT, rows, None)
                .unwrap();
            output
        };
        let at = |states: &mut HashMap<ClientId, NativeRenderState>, ms: u64| {
            let state = states.get_mut(&CLIENT).unwrap();
            state.set_test_now(start + Duration::from_millis(ms));
        };
        at(&mut states, 0);
        send(&mut compose("sent to them"), &mut states);
        at(&mut states, 3);
        if withheld {
            let state = states.get_mut(&CLIENT).unwrap();
            assert!(withhold(&mut compose("withheld now"), state));
        }
        let state = states.get_mut(&CLIENT).unwrap();
        assert_eq!(state.seq, 1);
        at(&mut states, 4);
        let state = states.get_mut(&CLIENT).unwrap();
        state.acknowledge(1);
        assert!(!state.window_is_full());
        state.window_bytes.0
    };
    let sampled = limit(false);
    assert!(sampled > NativeRenderState::default().window_bytes.0);
    assert_eq!(limit(true), sampled);
}
