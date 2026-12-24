//! Panes with their own compact grid: what a frame carries for them, and what makes it fall back
//! to the frame's cells.
use super::super::*;
use std::time::{Duration, Instant};
use yinz_types::data::PaletteColor;
use yinz_types::internal_ids::PluginId;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::*;

const CLIENT: ClientId = ClientId::new(1);
const CELL: SizeInPixels = SizeInPixels {
    width: 8,
    height: 16,
};

fn pane(id: u32) -> PaneId {
    PaneId::Plugin(PluginId::new(id))
}

/// A tab as it renders for one native client. Compact cells are half as wide and high.
struct Scene {
    states: HashMap<ClientId, NativeRenderState>,
    size: Size,
    presentation: Option<Presentation>,
    panes: Vec<(PaneId, PaneRect, u8)>,
    scales: HashMap<PaneId, TextScale>,
    popup: Option<PaneRect>,
    cursor: Option<(PaneId, (usize, usize))>,
    title_scale: Option<TextScale>,
    titles: Vec<PaneTitle>,
    last_titles: Option<TitleRows>,
    links: Rc<RefCell<LinkHandler>>,
    /// When frames are sent and acknowledged.
    now: Instant,
    /// The link table a window has after the last frame.
    shown_links: HashMap<u8, String>,
}

impl Scene {
    fn new(size: Size, panes: Vec<(PaneId, PaneRect, u8)>) -> Self {
        let now = Instant::now();
        let mut state = NativeRenderState::default();
        state.set_test_now(now);
        state.agreement.features |= caps::PANE_GRIDS | caps::LINKS | caps::GEOMETRY;
        let mut scene = Self {
            states: HashMap::from([(CLIENT, state)]),
            size,
            presentation: None,
            scales: panes
                .iter()
                .map(|(id, ..)| (*id, TextScale::COMPACT))
                .collect(),
            panes,
            popup: None,
            cursor: None,
            title_scale: None,
            titles: vec![],
            last_titles: None,
            links: Rc::new(RefCell::new(LinkHandler::new())),
            now,
            shown_links: HashMap::new(),
        };
        let first = scene.frame(&[]);
        assert!(scene.state().accept_metrics(
            PaneMetrics {
                epoch: first.metrics.epoch,
                revision: 1,
                normal: (8, 16),
                scaled: ScaledCells::compact((4, 8)),
            },
            Some(CELL),
        ));
        scene
    }

    fn state(&mut self) -> &mut NativeRenderState {
        self.states.get_mut(&CLIENT).unwrap()
    }

    /// Acknowledges every frame after ten seconds, which leaves the frame window's byte limit
    /// at its floor.
    fn ack_slowly(&mut self) {
        self.now += Duration::from_secs(10);
        let now = self.now;
        let state = self.state();
        state.set_test_now(now);
        state.acknowledge(state.seq);
    }

    /// One pass that submits these chunks, given in each pane's own cells.
    fn output(&mut self, rows: &[(PaneId, usize, usize, Vec<TerminalCharacter>)]) -> Output {
        let mut output = Output::default();
        output.add_clients(&HashSet::from([CLIENT]), self.links.clone(), None);
        let inputs = PaneGridInputs {
            metrics: self.state().pane_metrics(),
            clip: native_clip(self.size, self.presentation),
            scales: self.scales.clone(),
            bars: HashSet::new(),
            title_scale: self.title_scale,
        };
        let sizes = self
            .panes
            .iter()
            .filter_map(|(id, rect, header)| {
                let scale = *self.scales.get(id)?;
                Some((*id, inputs.scaled_size(scale, rect, usize::from(*header))?))
            })
            .collect();
        self.submit(output, inputs, sizes, rows)
    }

    /// The same with the sizes given, as a pass whose layout changed after it sized the panes.
    fn submit(
        &mut self,
        mut output: Output,
        inputs: PaneGridInputs,
        sizes: HashMap<PaneId, (u16, u16)>,
        rows: &[(PaneId, usize, usize, Vec<TerminalCharacter>)],
    ) -> Output {
        output.set_pane_grid_inputs(HashMap::from([(CLIENT, inputs)]), true);
        output.set_pane_grid_sizes(CLIENT, sizes);
        for (id, x, y, characters) in rows {
            let (_, rect, header) = self.panes.iter().find(|(at, ..)| at == id).unwrap();
            let origin = (
                usize::from(rect.content_x()),
                usize::from(rect.content_y()) + usize::from(*header),
            );
            let chunk = CharacterChunk::new(characters.clone(), origin.0 + x, origin.1 + y);
            output.add_pane_local_content(CLIENT, *id, origin, vec![chunk]);
        }
        for title in &self.titles {
            output.add_pane_title(CLIENT, title.clone());
        }
        if let Some((id, at)) = self.cursor {
            output.set_pane_local_cursor(CLIENT, id, at, "\u{1b}[5 q");
        }
        let mut geometry = GeometryRecord {
            panes: self.panes.iter().map(|(_, rect, _)| *rect).collect(),
        };
        let scroll = self
            .panes
            .iter()
            .map(|(id, _, header)| NativePaneScroll {
                pane: *id,
                header_rows: *header,
                supervisor: None,
                state: None,
            })
            .collect();
        geometry.panes.retain(|rect| !rect.popup());
        output.set_native_geometry(CLIENT, geometry, scroll);
        output.set_changeable_panes(CLIENT, self.panes.iter().map(|(id, ..)| *id).collect());
        if let Some(popup) = self.popup {
            output.add_native_popup(
                CLIENT,
                CellRect {
                    x: popup.x.into(),
                    y: popup.y.into(),
                    cols: popup.cols.into(),
                    rows: popup.rows.into(),
                },
                false,
            );
        }
        output
    }

    fn serialize(&mut self, mut output: Output) -> PaneGrids {
        let presentations = self
            .presentation
            .iter()
            .map(|presentation| (CLIENT, *presentation))
            .collect();
        let frames = output.serialize_native(
            &mut self.states,
            &HashMap::from([(CLIENT, self.size)]),
            &presentations,
        );
        assert!(!output.is_dirty());
        // A frame that does not decode closes the window.
        let view = decode(&frames[&CLIENT]).unwrap();
        if view.header().full_repaint() {
            self.shown_links.clear();
        }
        let links = view.links().entries.into_iter();
        self.shown_links
            .extend(links.map(|entry| (entry.id, entry.uri)));
        self.last_titles = view.title_rows;
        view.pane_grids.unwrap()
    }

    fn frame(&mut self, rows: &[(PaneId, usize, usize, Vec<TerminalCharacter>)]) -> PaneGrids {
        let output = self.output(rows);
        self.serialize(output)
    }

    fn ack(&mut self) -> bool {
        let seq = self.state().seq;
        self.state().acknowledge(seq);
        self.state().retry_grid(seq)
    }
}

fn text(line: &str) -> Vec<TerminalCharacter> {
    line.chars().map(TerminalCharacter::new).collect()
}

fn full(
    id: PaneId,
    size: (usize, usize),
    fill: char,
) -> Vec<(PaneId, usize, usize, Vec<TerminalCharacter>)> {
    (0..size.1)
        .map(|y| (id, 0, y, vec![TerminalCharacter::new(fill); size.0]))
        .collect()
}

fn line(grid: &PaneGrid, row: usize) -> String {
    let cols = usize::from(grid.size.0);
    grid.cells[row * cols..(row + 1) * cols]
        .iter()
        .map(|cell| cell.text(&grid.clusters))
        .collect()
}

fn bare(x: u16, y: u16, cols: u16, rows: u16) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        ..Default::default()
    }
}

fn two_panes() -> Scene {
    Scene::new(
        Size { cols: 8, rows: 2 },
        vec![
            (pane(1), bare(0, 0, 4, 2), 0),
            (pane(2), bare(4, 0, 4, 2), 0),
        ],
    )
}

#[test]
fn compact_pane_rows_past_the_rect_survive_partial_updates() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 2 },
        vec![(pane(1), bare(0, 0, 4, 2), 0)],
    );
    let grids = scene.frame(&full(pane(1), (8, 4), 'a'));
    let grid = &grids.panes[0];
    assert_eq!((grid.size, grid.scale), ((8, 4), TextScale::COMPACT));
    assert_eq!(line(grid, 3), "aaaaaaaa");

    // Only rows outside the frame's crop change: the output still has something to send.
    let output = scene.output(&[(pane(1), 6, 3, text("zz"))]);
    assert!(output.is_dirty());
    let next = scene.serialize(output);
    assert_eq!(next.metrics, grids.metrics);
    assert_eq!(line(&next.panes[0], 3), "aaaaaazz");
    assert_eq!(line(&next.panes[0], 0), "aaaaaaaa");

    // Nothing new: the window keeps what it has.
    let same = scene.frame(&[]);
    assert_eq!(same.panes[0], next.panes[0].unchanged());

    // A row reaching past the grid is cut at its edge, whole characters only.
    let cut = scene.frame(&[(pane(1), 0, 1, text("bbbbbbb界"))]);
    assert_eq!(line(&cut.panes[0], 1), "bbbbbbb ");
}

#[test]
fn compact_pane_grid_waits_for_every_cell_and_asks_once() {
    let mut scene = two_panes();
    let mut rows = full(pane(1), (8, 4), 'a');
    rows.extend(full(pane(2), (8, 3), 'b'));
    let grids = scene.frame(&rows);
    assert!(grids.panes[0].has_grid());
    assert_eq!(grids.panes[1], grids.panes[1].token_only());
    assert!(grids.panes[1].changeable);
    assert!(scene.ack());
    // The repaint brought nothing more, so it is not asked for again.
    scene.frame(&rows);
    assert!(!scene.ack());
    // Another pane's first loss still asks.
    scene.scales.remove(&pane(1));
    scene.frame(&[]);
    scene.scales.insert(pane(1), TextScale::COMPACT);
    scene.frame(&[]);
    assert!(scene.ack());
    let whole = scene.frame(&[
        (pane(2), 0, 3, text("bbbbbbbb")),
        (pane(1), 0, 0, text("aaaaaaaa")),
        (pane(2), 0, 0, text("bbbbbbbb")),
        (pane(2), 0, 1, text("bbbbbbbb")),
        (pane(2), 0, 2, text("bbbbbbbb")),
    ]);
    assert!(!whole.panes[0].has_grid() && whole.panes[1].has_grid());
    assert_eq!(whole.panes[1].token, grids.panes[1].token);
}

#[test]
fn compact_pane_cut_by_the_window_is_sent_without_its_grid() {
    let presentation = |size| Presentation {
        content: size,
        terminal: Size { cols: 12, rows: 4 },
        background: PaletteColor::default(),
    };
    // The second pane loses its right side, its bottom, or its right side to an offset that
    // centers the content.
    for (size, second, shifted) in [
        (Size { cols: 7, rows: 2 }, bare(4, 0, 4, 2), false),
        (Size { cols: 8, rows: 2 }, bare(4, 0, 4, 3), false),
        (Size { cols: 9, rows: 4 }, bare(4, 0, 4, 2), true),
    ] {
        let mut scene = Scene::new(
            Size { cols: 12, rows: 4 },
            vec![(pane(1), bare(0, 0, 4, 2), 0), (pane(2), second, 0)],
        );
        let height = usize::from(second.rows) * 2;
        let mut rows = full(pane(1), (8, 4), 'a');
        rows.extend(full(pane(2), (8, height), 'b'));
        let before = scene.frame(&rows);
        assert!(before.panes.iter().all(PaneGrid::has_grid));
        assert!(!scene.ack());

        // The layout still has the pane's old size when the window is already smaller.
        let output = scene.output(&[]);
        scene.size = size;
        if shifted {
            scene.presentation = Some(presentation(Size { cols: 5, rows: 2 }));
        }
        let cut = scene.serialize(output);
        // A window of another size starts from a full repaint, and both panes return after it.
        assert!(!cut.panes[1].has_grid(), "{size:?}");
        assert_eq!(cut.panes[1].token, before.panes[1].token);
        assert!(cut.panes[1].changeable);
        assert!(scene.ack());
        let output = scene.output(&[]);
        let inputs = output.pane_grid_inputs()[&CLIENT].clone();
        let sizes = HashMap::from([(pane(1), (8, 4)), (pane(2), (8, height as u16))]);
        let output = scene.submit(output, inputs, sizes.clone(), &rows);
        let still = scene.serialize(output);
        assert!(!still.panes[1].has_grid());
        if !shifted {
            assert!(still.panes[0].has_grid(), "{size:?}");
        }
        assert!(!scene.ack(), "{size:?}");

        // Once the window shows the whole pane, its recorded cells are enough.
        scene.size = Size { cols: 12, rows: 4 };
        scene.presentation = None;
        let grown = scene.frame(&rows);
        assert!(grown.panes.iter().all(PaneGrid::has_grid));
    }
}

#[test]
fn compact_pane_losing_only_its_bottom_frame_row_keeps_its_grid() {
    let framed = PaneRect {
        top: 1,
        bottom: 1,
        left: 1,
        right: 1,
        ..bare(0, 0, 6, 4)
    };
    let mut scene = Scene::new(Size { cols: 6, rows: 3 }, vec![(pane(1), framed, 0)]);
    let grids = scene.frame(&full(pane(1), (8, 4), 'a'));
    assert_eq!(grids.panes[0].size, (8, 4));
}

#[test]
fn compact_pane_header_rows_stay_out_of_the_grid() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 4 },
        vec![(pane(1), bare(0, 0, 4, 4), 1)],
    );
    let one = scene.frame(&full(pane(1), (8, 6), 'a'));
    assert_eq!((one.panes[0].header, one.panes[0].size), (1, (8, 6)));
    // Another header row moves and resizes the grid, under a new epoch.
    scene.panes[0].2 = 2;
    let two = scene.frame(&full(pane(1), (8, 4), 'b'));
    assert_eq!((two.panes[0].header, two.panes[0].size), (2, (8, 4)));
    assert!(two.metrics.epoch > one.metrics.epoch);
    assert_eq!(two.panes[0].token, one.panes[0].token);
}

#[test]
fn compact_pane_stays_through_a_popup_and_keeps_its_token() {
    let mut scene = two_panes();
    let mut rows = full(pane(1), (8, 4), 'a');
    rows.extend(full(pane(2), (8, 4), 'b'));
    let before = scene.frame(&rows);
    scene.popup = Some(bare(2, 0, 4, 1));
    let covered = scene.frame(&[(pane(1), 0, 0, text("popup up"))]);
    assert_eq!(covered.panes.len(), 3);
    assert_eq!(covered.panes[2], PaneGrid::default());
    assert_eq!(covered.panes[0].token, before.panes[0].token);
    assert_eq!(line(&covered.panes[0], 0), "popup up");
    scene.popup = None;
    let after = scene.frame(&[]);
    assert_eq!(after.panes[1].token, before.panes[1].token);
    let first = if after.panes[0].cells.is_empty() {
        &covered.panes[0]
    } else {
        &after.panes[0]
    };
    assert_eq!(line(first, 0), "popup up");
}

#[test]
fn compact_pane_cursor_and_size_are_changes_without_rows() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 2 },
        vec![(pane(1), bare(0, 0, 4, 2), 0)],
    );
    scene.cursor = Some((pane(1), (7, 3)));
    let grids = scene.frame(&full(pane(1), (8, 4), 'a'));
    let cursor = grids.panes[0].cursor.unwrap();
    assert_eq!((cursor.x, cursor.y, cursor.visible), (7, 3, true));
    assert_eq!(cursor.shape_kind(), CURSOR_SHAPE_BEAM);
    let differs = |scene: &mut Scene| {
        let output = scene.output(&[]);
        assert!(!output.is_dirty());
        output.pane_grids_differ(CLIENT, scene.state())
    };
    assert!(!differs(&mut scene));
    scene.cursor = Some((pane(1), (6, 3)));
    assert!(differs(&mut scene));
    let moved = scene.frame(&[]);
    assert_eq!(moved.panes[0].cursor.unwrap().x, 6);
    assert_eq!(line(&moved.panes[0], 0), "aaaaaaaa");
    assert!(!differs(&mut scene));
    scene.scales.clear();
    assert!(differs(&mut scene));
}

#[test]
fn compact_pane_partial_rows_keep_links_and_clusters() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 2 },
        vec![(pane(1), bare(0, 0, 4, 2), 0)],
    );
    let linked = |scene: &Scene, uri: &str| {
        let anchor = scene
            .links
            .borrow_mut()
            .link_to_detected_url(uri.to_owned());
        TerminalCharacter::new_styled(
            'l',
            CharacterStyles {
                link_anchor: Some(anchor),
                ..DEFAULT_STYLES
            }
            .into(),
        )
    };
    let mut accented = TerminalCharacter::new('e');
    accented.attach('\u{301}');
    let mut rows = full(pane(1), (8, 4), ' ');
    rows.push((pane(1), 7, 3, vec![linked(&scene, "kept")]));
    rows.push((pane(1), 0, 3, vec![accented]));
    let first = scene.frame(&rows);
    let kept = first.panes[0].cells[31].link;
    assert_ne!(kept, 0);
    // More links than there are IDs pass through another cell. The kept one is never reused.
    let mut shown = first.panes[0].clone();
    for index in 0..520 {
        let uri = format!("other-{index}");
        let character = linked(&scene, &uri);
        let mut grids = scene.frame(&[(pane(1), 0, 0, vec![character])]);
        // An ID can take a new address while its cells stay the same.
        if !grids.panes[0].cells.is_empty() {
            shown = grids.panes.remove(0);
        }
        assert_eq!(shown.cells[31].link, kept, "{index}");
        assert_eq!(scene.shown_links[&kept], "kept");
        assert_eq!(scene.shown_links[&shown.cells[0].link], uri);
        assert_eq!(shown.cells[24].text(&shown.clusters), "e\u{301}");
        assert_eq!(shown.clusters.entries.len(), 1);
    }
    let grids = scene.frame(&[(pane(1), 0, 3, text("x"))]);
    assert!(grids.panes[0].clusters.entries.is_empty());
}

#[test]
fn compact_pane_full_repaint_replacement_and_close_start_over() {
    let mut scene = two_panes();
    let mut rows = full(pane(1), (8, 4), 'a');
    rows.extend(full(pane(2), (8, 4), 'b'));
    let before = scene.frame(&rows);
    // A repaint that clears the window also resets its links, so old cells cannot be resent.
    let mut output = scene.output(&[]);
    output.mark_host_display_cleared_for_client(CLIENT);
    let cleared = scene.serialize(output);
    assert!(cleared.panes.iter().all(|pane| !pane.has_grid()));
    assert!(scene.ack());
    assert!(scene.frame(&rows).panes.iter().all(PaneGrid::has_grid));

    scene.panes[1].0 = pane(3);
    scene.scales.insert(pane(3), TextScale::COMPACT);
    let replaced = scene.frame(&[]);
    assert_eq!(replaced.panes[0].token, before.panes[0].token);
    assert_ne!(replaced.panes[1].token, before.panes[1].token);
    assert!(!replaced.panes[1].has_grid());

    scene.panes.pop();
    let closed = scene.frame(&full(pane(1), (8, 4), 'c'));
    assert_eq!(closed.panes.len(), 1);
    assert_eq!(line(&closed.panes[0], 3), "cccccccc");
}

#[test]
fn compact_pane_replacement_alone_can_fill_the_frame_window() {
    let mut scene = Scene::new(
        Size { cols: 80, rows: 24 },
        vec![(pane(1), bare(0, 0, 80, 24), 0)],
    );
    scene.ack_slowly();
    assert!(!scene.state().window_is_full());
    let grids = scene.frame(&full(pane(1), (160, 48), 'a'));
    assert_eq!(grids.panes[0].cells.len(), 160 * 48);
    assert!(scene.state().window_is_full());
    scene.ack_slowly();
    assert!(!scene.state().window_is_full());
}

#[test]
fn compact_pane_choice_is_one_per_pane() {
    let mut state = NativeRenderState::default();
    assert!(state.set_text_size(pane(1), Some(TextScale::COMPACT)));
    assert!(!state.set_text_size(pane(1), Some(TextScale::COMPACT)));
    assert!(state.set_text_size(pane(2), Some(TextScale::NORMAL)));
    let chosen: HashMap<_, _> = state.text_sizes().collect();
    assert_eq!(
        chosen,
        HashMap::from([(pane(1), TextScale::COMPACT), (pane(2), TextScale::NORMAL)])
    );
    assert!(state.set_text_size(pane(1), None));
    assert_eq!(state.text_size(pane(1)), None);
    assert_eq!(state.text_size(pane(2)), Some(TextScale::NORMAL));
}

#[test]
fn compact_pane_crop_keeps_whole_characters_and_drops_the_row_shift() {
    let cropped = |line: &str, end: usize| {
        let mut chunks = vec![CharacterChunk::new(text(line), 2, 0)];
        let bounds = CellRect {
            x: 2,
            y: 0,
            cols: end - 2,
            rows: 1,
        };
        crop_to_rect(&mut chunks, &mut vec![], &mut vec![], bounds, None);
        chunks.pop().map(|chunk| {
            chunk
                .terminal_characters
                .iter()
                .map(|c| c.character)
                .collect::<String>()
        })
    };
    assert_eq!(cropped("abcd", 2), None);
    assert_eq!(cropped("abcd", 4).as_deref(), Some("ab"));
    assert_eq!(cropped("abcd", 6).as_deref(), Some("abcd"));
    // Half of the wide character would fit.
    assert_eq!(cropped("a界b", 4).as_deref(), Some("a "));
    assert_eq!(cropped("a界b", 5).as_deref(), Some("a界"));

    // The blank in place of the cut half still shows the character's background and button.
    let mut wide = TerminalCharacter::new('界');
    let background = Some(AnsiCode::ColorIndex(4));
    let button = Some(yinz_types::structured_render::ButtonCell::default());
    wide.styles.update(|styles| {
        styles.background = background;
        styles.button = button;
    });
    for x in [0, 1] {
        let mut chunks = vec![CharacterChunk::new(vec![wide.clone()], 0, 0)];
        let bounds = CellRect {
            x,
            y: 0,
            cols: 1,
            rows: 1,
        };
        crop_to_rect(&mut chunks, &mut vec![], &mut vec![], bounds, None);
        let [blank] = &chunks[0].terminal_characters[..] else {
            panic!("one column is left")
        };
        assert_eq!((blank.character, blank.width()), (' ', 1));
        assert_eq!(blank.styles.background, background);
        assert_eq!(blank.styles.button, button);
    }
}

#[test]
fn another_text_size_with_as_many_cells_is_sent_with_the_cells_it_has() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 2 },
        vec![(pane(1), bare(0, 0, 4, 2), 0)],
    );
    scene.state().agreement.features |= caps::PANE_TEXT_SCALES;
    let scale = |percent| TextScale::from_percent(percent).unwrap();
    let metrics = PaneMetrics {
        revision: 2,
        scaled: ScaledCells::measure(|scale| match scale.percent() {
            80 => (4, 8),
            // Both leave room for two by one cells.
            175 => (14, 28),
            200 => (16, 32),
            _ => (0, 0),
        }),
        ..scene.state().pane_metrics()
    };
    assert!(scene.state().accept_metrics(metrics, Some(CELL)));
    scene.scales.insert(pane(1), scale(175));
    let grids = scene.frame(&full(pane(1), (2, 1), 'a'));
    assert_eq!(
        (grids.panes[0].scale, grids.panes[0].size),
        (scale(175), (2, 1))
    );
    scene.scales.insert(pane(1), scale(200));
    let output = scene.output(&[]);
    assert!(output.pane_grids_differ(CLIENT, scene.state()));
    let grids = scene.serialize(output);
    assert_eq!(
        (grids.panes[0].scale, grids.panes[0].size),
        (scale(200), (2, 1))
    );
    assert_eq!(line(&grids.panes[0], 0), "aa");
}

#[test]
fn cells_beyond_compact_need_the_feature_that_carries_them() {
    let mut scene = Scene::new(
        Size { cols: 4, rows: 2 },
        vec![(pane(1), bare(0, 0, 4, 2), 0)],
    );
    let double = TextScale::from_percent(200).unwrap();
    let before = scene.state().pane_metrics();
    let metrics = PaneMetrics {
        revision: before.revision + 1,
        scaled: ScaledCells::measure(|scale| match scale.percent() {
            80 => (4, 8),
            200 => (16, 32),
            _ => (0, 0),
        }),
        ..before
    };
    assert!(!scene.state().accept_metrics(metrics, Some(CELL)));
    assert_eq!(scene.state().pane_metrics(), before);
    assert_eq!(scene.state().cell_density(double), None);
    // The same revision still counts from a window that has the feature.
    scene.state().agreement.features |= caps::PANE_TEXT_SCALES;
    assert!(scene.state().accept_metrics(metrics, Some(CELL)));
    assert!(scene.state().cell_density(double).is_some());
}

/// A title over whole normal cells, in cells half as wide.
fn title(id: PaneId, x: usize, y: usize, cols: usize, text: &str) -> PaneTitle {
    let characters = text.chars().map(TerminalCharacter::new).collect();
    PaneTitle {
        pane: id,
        x,
        y,
        cols,
        width: cols * 2,
        chunk: CharacterChunk::new(characters, 0, 0),
    }
}

fn title_texts(titles: &TitleRows) -> Vec<String> {
    let text = |row: &TitleRow| {
        row.cells
            .iter()
            .map(|cell| cell.text(&row.clusters))
            .collect()
    };
    titles.rows.iter().map(text).collect()
}

#[test]
fn pane_titles_are_sent_when_they_change() {
    let mut scene = two_panes();
    scene.title_scale = Some(TextScale::COMPACT);
    scene.titles = vec![
        title(pane(1), 0, 0, 4, "one"),
        title(pane(2), 4, 0, 4, "two界"),
    ];
    scene.frame(&[]);
    let sent = scene.last_titles.take().unwrap();
    assert_eq!((sent.normal, sent.cell), ((8, 16), (4, 8)));
    assert_eq!(title_texts(&sent), ["one     ", "two界    "]);
    assert_eq!((sent.rows[1].pane, sent.rows[1].x), (1, 4));

    // The window keeps them.
    scene.frame(&[]);
    assert_eq!(scene.last_titles, None);

    // The cells of the other title stay out of the record.
    scene.titles[1] = title(pane(2), 4, 0, 4, "2");
    let output = scene.output(&[]);
    assert!(output.pane_grids_differ(CLIENT, scene.state()));
    scene.serialize(output);
    let sent = scene.last_titles.take().unwrap();
    assert_eq!(title_texts(&sent), ["", "2       "]);

    // A repaint starts over.
    scene.state().force_repaint();
    scene.frame(&[]);
    let sent = scene.last_titles.take().unwrap();
    assert_eq!(title_texts(&sent), ["one     ", "2       "]);

    // Normal text again: the record drops them all, once.
    scene.title_scale = None;
    scene.titles.clear();
    scene.frame(&[]);
    assert_eq!(scene.last_titles.take().unwrap().rows, []);
    scene.frame(&[]);
    assert_eq!(scene.last_titles, None);
}

#[test]
fn pane_titles_that_the_window_cuts_off_stay_with_the_frame() {
    let mut scene = two_panes();
    scene.title_scale = Some(TextScale::COMPACT);
    scene.titles = vec![
        title(pane(1), 0, 0, 4, "one"),
        title(pane(2), 4, 0, 4, "two"),
        // Laid out before the window measured its cells again.
        PaneTitle {
            width: 5,
            ..title(pane(2), 4, 1, 4, "old")
        },
        title(pane(3), 0, 1, 4, "gone"),
    ];
    scene.size.cols = 7;
    scene.frame(&[]);
    let sent = scene.last_titles.take().unwrap();
    assert_eq!(title_texts(&sent), ["one     "]);
}

#[test]
fn a_bar_says_that_it_has_groups_with_and_without_its_own_grid() {
    let mut scene = two_panes();
    scene.frame(&full(pane(1), (8, 4), 'a'));
    let mut frame = |bar: Option<PaneId>, compact: bool| {
        if compact {
            scene.scales.insert(pane(1), TextScale::COMPACT);
        } else {
            scene.scales.remove(&pane(1));
        }
        let mut output = scene.output(&full(pane(1), (8, 4), 'a'));
        if let Some(bar) = bar {
            output.set_group_row_bar(CLIENT, bar);
        }
        scene.serialize(output)
    };
    let mut epoch = 0;
    for (bar, compact) in [
        (None, true),
        (Some(pane(1)), true),
        (Some(pane(1)), false),
        (None, false),
    ] {
        let grids = frame(bar, compact);
        assert_eq!(grids.panes[0].group_row, bar.is_some());
        assert!(!grids.panes[1].group_row);
        // A window takes a changed entry only in a new epoch.
        assert!(grids.metrics.epoch > epoch || bar.is_none() && compact);
        epoch = grids.metrics.epoch;
    }
}
