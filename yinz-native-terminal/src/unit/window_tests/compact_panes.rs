//! A window whose right pane is drawn from its own compact cells.
use super::*;
use crate::render::cursor_trail::TRAIL_DURATION;
use crate::render::scene::{centred, row_places};
use crate::window::compact_panes::PointerTarget;
use yinz_types::input::native_terminal::ButtonDepth;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::*;

#[path = "momentum.rs"]
mod momentum;

const URI: &str = "https://example.org/compact";
const TOKEN: u64 = 7;
/// The compact pane's entry; the pane beside it is entry 0.
const PANE: usize = 1;

struct Fixture {
    app: App,
    peer: Peer,
    seq: u64,
    geometry: GeometryRecord,
    grids: PaneGrids,
    /// Sent with the next frame.
    titles: Option<TitleRows>,
    /// The text size of the pane's grid.
    scale: TextScale,
}

impl Fixture {
    /// A session whose server knows compact text alone.
    fn new() -> Self {
        Self::open(caps::PANE_GRIDS, TextScale::COMPACT)
    }

    /// A session with every text size, and the pane at one of them.
    fn scaled(percent: u16) -> Self {
        Self::open(
            caps::PANE_GRIDS | caps::PANE_TEXT_SCALES,
            TextScale::from_percent(percent).unwrap(),
        )
    }

    /// A session whose server scrolls three lines for every wheel event.
    fn without_wheel_lines() -> Self {
        let mut offer = caps::Offer::reader(None);
        offer.features = (offer.features | caps::PANE_GRIDS) & !caps::WHEEL_LINES;
        Self::offered(&offer, TextScale::COMPACT)
    }

    fn open(features: u32, scale: TextScale) -> Self {
        let mut offer = caps::Offer::reader(None);
        offer.features |= features;
        Self::offered(&offer, scale)
    }

    fn offered(offer: &caps::Offer, scale: TextScale) -> Self {
        let (mut app, peer) = open_local(CliArgs::default(), cli_window);
        app.state.negotiate(offer.select(None).unwrap(), None);
        let metrics = PaneMetrics {
            epoch: 1,
            revision: 1,
            ..app.measured_metrics()
        };
        let panes = vec![
            PaneRect {
                cols: 10,
                rows: 6,
                ..Default::default()
            },
            PaneRect {
                x: 10,
                cols: 10,
                rows: 6,
                top: 1,
                bottom: 1,
                left: 1,
                right: 1,
                flags: PANE_FOCUSED,
                ..Default::default()
            },
        ];
        let mut fixture = Fixture {
            app,
            peer,
            seq: 0,
            geometry: GeometryRecord { panes },
            grids: PaneGrids {
                metrics,
                panes: vec![
                    PaneGrid {
                        token: 6,
                        ..Default::default()
                    },
                    PaneGrid::default(),
                ],
            },
            titles: None,
            scale,
        };
        fixture.fill(0);
        fixture.frame();
        fixture
    }

    /// Give the pane a grid of `c` cells whose last row ends in a linked `ab界`.
    fn fill(&mut self, header: u8) {
        let rect = self.geometry.panes[PANE].below_header(header).unwrap();
        let size = self.grids.metrics.capacity(&rect, self.scale).unwrap();
        let (cols, rows) = (usize::from(size.0), usize::from(size.1));
        assert_eq!(
            cols > usize::from(rect.content_cols()),
            self.scale < TextScale::NORMAL
        );
        let cell = |character: char| WireCell {
            ch: character as u32,
            ..WireCell::BLANK
        };
        let mut cells = vec![cell('c'); cols * rows];
        let end = cells.len();
        cells[end - 4] = cell('a');
        cells[end - 3] = cell('b');
        cells[end - 2] = WireCell {
            width: 2,
            ..cell('界')
        };
        cells[end - 1] = WireCell {
            width: 0,
            ..cell(' ')
        };
        for cell in &mut cells[end - 4..] {
            cell.link = 1;
        }
        self.grids.panes[PANE] = PaneGrid {
            token: TOKEN,
            scale: self.scale,
            changeable: true,
            header,
            size,
            cells,
            cursor: Some(CursorState {
                x: size.0 - 1,
                y: 0,
                visible: true,
                ..Default::default()
            }),
            ..Default::default()
        };
    }

    /// Apply the next frame. Its own cells are `b`, and it shows no cursor.
    fn frame(&mut self) {
        self.frame_with_cursor(CursorState::default());
    }

    fn frame_with_cursor(&mut self, cursor: CursorState) {
        self.frame_with_width(20, cursor);
    }

    fn frame_with_width(&mut self, cols: u16, cursor: CursorState) {
        self.seq += 1;
        // Any change to the entries comes under a new epoch.
        self.grids.metrics.epoch = self.seq;
        let mut builder = FrameBuilder::new(cols, 6, self.seq);
        builder.set_cursor(cursor);
        let repaint = self.seq == 1 || self.app.state.size().cols != usize::from(cols);
        builder.set_full_repaint(repaint);
        if repaint {
            let row = vec![
                WireCell {
                    ch: 'b' as u32,
                    ..WireCell::BLANK
                };
                usize::from(cols)
            ];
            for y in 0..6 {
                builder.push_row(y, 0, &row);
            }
        }
        builder.push_links(&crate::testing::painter::link_record(&[(1, URI)]));
        builder.push_geometry(&self.geometry);
        builder.push_pane_grids(&self.grids);
        let mut frame = builder.finish();
        if let Some(titles) = self.titles.take() {
            assert!(titles.append(&mut frame));
        }
        self.apply(&frame);
        self.app.sync_pane_surfaces();
    }

    fn bottom_bar(&mut self, cols: u16, rows: u16) {
        self.geometry.panes = vec![
            PaneRect {
                cols,
                rows: 6 - rows,
                flags: PANE_FOCUSED,
                ..Default::default()
            },
            PaneRect {
                y: 6 - rows,
                cols,
                rows,
                flags: PANE_PLUGIN_UI,
                ..Default::default()
            },
        ];
        self.fill(0);
        self.grids.panes[PANE].bar = true;
        self.grids.panes[PANE].cursor = None;
    }

    fn move_split_right(&mut self, cols: u16) {
        self.geometry.panes[0].cols += cols;
        self.geometry.panes[PANE].x += cols;
        self.geometry.panes[PANE].cols -= cols;
    }

    fn cover_first_row(&mut self) {
        self.geometry.panes.push(PaneRect {
            x: 11,
            y: 1,
            cols: 8,
            rows: 1,
            flags: PANE_POPUP,
            ..Default::default()
        });
        self.grids.panes.push(PaneGrid::default());
    }

    /// Start a sweep to the left edge and return its start time.
    fn start_cursor_trail(&mut self) -> Instant {
        self.app.connection_geometry.received_frame = true;
        self.app.focused = true;
        self.app.prepare_pane_glyphs();
        let now = Instant::now();
        assert!(!self.app.sample_cursor_trail(now, None));
        self.grids.panes[PANE].cursor.as_mut().unwrap().x = 0;
        self.frame();
        assert!(self.app.sample_cursor_trail(now, None));
        now
    }

    /// Apply a frame through the window's selection, as the window does.
    fn apply(&mut self, frame: &[u8]) {
        self.app
            .selection
            .apply_frame(&mut self.app.state, frame)
            .unwrap();
    }

    fn end_grid(&mut self) {
        self.grids.panes[PANE] = self.grids.panes[PANE].token_only();
        self.frame();
    }

    /// Show a compact grid for the window's current measurements.
    fn measure_again(&mut self) {
        self.grids.metrics = PaneMetrics {
            epoch: self.seq,
            revision: self.grids.metrics.revision + 1,
            ..self.app.measured_metrics()
        };
        self.fill(0);
        self.frame();
    }

    /// The text Copy has, which nothing on screen highlights.
    #[track_caller]
    fn assert_retained(&self, text: Option<&str>) {
        assert_eq!(self.app.selected_text().as_deref(), text);
        assert_eq!(self.app.selection.range(), None);
        assert!(!self.app.selection_dragging());
    }

    fn size(&self) -> (usize, usize) {
        let size = self.grids.panes[PANE].size;
        (size.0.into(), size.1.into())
    }

    /// Point at a pixel of the pane's content, from the first one below its header.
    fn point(&mut self, x: i32, y: i32) {
        let header = self.grids.panes[PANE].header;
        let rect = self.geometry.panes[PANE].below_header(header).unwrap();
        let normal = self.grids.metrics.normal;
        point_at_pixel(
            &mut self.app,
            f64::from(i32::from(rect.content_x() * normal.0) + x) + 0.5,
            f64::from(i32::from(rect.content_y() * normal.1) + y) + 0.5,
        );
    }

    fn point_at_cell(&mut self, row: usize, col: usize) {
        let cell = self.grids.metrics.cell(self.scale);
        self.point(
            col as i32 * i32::from(cell.0),
            row as i32 * i32::from(cell.1),
        );
    }

    fn surface(&self) -> u64 {
        let surfaces = self.app.state.pane_surfaces();
        assert_eq!(surfaces.len(), 1);
        surfaces[0].id()
    }

    fn select(&mut self, from: (usize, usize), to: (usize, usize)) {
        self.point_at_cell(from.0, from.1);
        self.app.modifiers = ModifiersState::SHIFT;
        left_button(&mut self.app, ElementState::Pressed);
        self.point_at_cell(to.0, to.1);
        left_button(&mut self.app, ElementState::Released);
        self.app.modifiers = ModifiersState::empty();
    }

    /// Only the frame's cells are left, and `text` for Copy.
    #[track_caller]
    fn assert_frame_only(&mut self, text: Option<&str>) {
        assert!(self.app.state.pane_surfaces().is_empty());
        assert!(self.app.cursor_surface().is_none());
        self.assert_retained(text);
        assert!(self
            .app
            .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now())
            .is_empty());
        point_at(&mut self.app, 2, 12);
        assert!(matches!(self.app.pointer_target(), PointerTarget::Base(..)));
        let screen = self.app.state.screen();
        assert_eq!(screen.cell(2, 12).character(), 'b');
    }
}

/// Everything the window sent so far. See [`sent_mouse`].
fn sent(fixture: &mut Fixture) -> Vec<ClientToServerMsg> {
    let request = ServerToClientMsg::UpdateRequest(Request {
        token: MOUSE_SENTINEL.into(),
        request: poll("no-such-update-job"),
    });
    fixture.peer.message(&mut fixture.app, request);
    let mut messages = Vec::new();
    loop {
        match fixture.peer.receive() {
            ClientToServerMsg::UpdateReply(reply) if reply.token == MOUSE_SENTINEL => {
                return messages;
            },
            message => messages.push(message),
        }
    }
}

fn press(key: &str, modifiers: ModifiersState) -> keyboard::Press {
    keyboard::Press::new(Key::Character(key.into()), modifiers)
}

#[test]
fn cursor_trail_resets_when_a_split_resize_replaces_the_surface() {
    let mut fixture = Fixture::new();
    let old = fixture.surface();
    let at = fixture.start_cursor_trail() + TRAIL_DURATION / 2;
    fixture.move_split_right(3);
    fixture.fill(0);
    fixture.frame();
    assert_ne!(fixture.surface(), old);
    assert!(!fixture.app.sample_cursor_trail(at, None));
}

#[test]
fn cursor_trail_resets_when_the_pane_changes_text_scale() {
    let mut fixture = Fixture::scaled(150);
    let at = fixture.start_cursor_trail() + TRAIL_DURATION / 2;
    fixture.scale = TextScale::from_percent(50).unwrap();
    fixture.fill(0);
    fixture.frame();
    fixture.app.prepare_pane_glyphs();
    assert!(fixture.app.pane_cursor_area().is_some());
    assert!(!fixture.app.sample_cursor_trail(at, None));
}

#[test]
fn cursor_trail_resets_when_the_pane_returns_to_normal_text() {
    let mut fixture = Fixture::scaled(150);
    let at = fixture.start_cursor_trail() + TRAIL_DURATION / 2;
    fixture.grids.panes[PANE] = fixture.grids.panes[PANE].token_only();
    fixture.frame_with_cursor(CursorState {
        x: 17,
        y: 2,
        visible: true,
        ..Default::default()
    });
    assert!(!fixture.app.sample_cursor_trail(at, None));
}

#[test]
fn cursor_trail_resets_when_a_normal_pane_resizes_inside_the_frame() {
    let mut fixture = Fixture::new();
    fixture.app.connection_geometry.received_frame = true;
    fixture.app.focused = true;
    fixture.grids.panes[PANE] = fixture.grids.panes[PANE].token_only();
    let cursor = CursorState {
        x: 12,
        y: 2,
        visible: true,
        ..Default::default()
    };
    fixture.frame_with_cursor(cursor);
    let now = Instant::now();
    assert!(!fixture.app.sample_cursor_trail(now, None));
    fixture.move_split_right(3);
    fixture.frame_with_cursor(CursorState { x: 15, ..cursor });
    assert!(!fixture.app.sample_cursor_trail(now, None));

    // A jump to the other pane on the same frame grid still animates.
    fixture.frame_with_cursor(CursorState { x: 2, ..cursor });
    assert!(fixture.app.sample_cursor_trail(now, None));
}

#[test]
fn cursor_trail_keeps_the_frame_anchor_when_a_popup_has_no_token() {
    let mut fixture = Fixture::new();
    fixture.app.connection_geometry.received_frame = true;
    fixture.app.focused = true;
    fixture.grids.panes[PANE].cursor = None;
    let cursor = CursorState {
        visible: true,
        ..Default::default()
    };
    fixture.frame_with_cursor(cursor);
    let now = Instant::now();
    assert!(!fixture.app.sample_cursor_trail(now, None));

    fixture.geometry.panes.push(PaneRect {
        x: 4,
        cols: 6,
        rows: 2,
        flags: PANE_POPUP,
        ..Default::default()
    });
    fixture.grids.panes.push(PaneGrid::default());
    fixture.frame_with_cursor(CursorState { x: 5, ..cursor });
    assert!(fixture.app.cursor_grid().unwrap().grid.pane.is_none());
    assert!(fixture.app.sample_cursor_trail(now, None));
}

#[test]
fn cursor_trail_ignores_jumps_under_a_popup_and_resumes_after_uncover() {
    let mut fixture = Fixture::new();
    fixture.app.connection_geometry.received_frame = true;
    fixture.app.focused = true;
    fixture.app.prepare_pane_glyphs();
    let now = Instant::now();
    fixture.cover_first_row();
    fixture.frame();
    assert!(!fixture.app.sample_cursor_trail(now, None));
    fixture.grids.panes[PANE].cursor.as_mut().unwrap().x = 0;
    fixture.frame();
    assert!(!fixture.app.sample_cursor_trail(now, None));
    assert!(fixture.app.trail_mesh.is_empty());

    fixture.geometry.panes.pop();
    fixture.grids.panes.pop();
    fixture.frame();
    assert!(!fixture.app.sample_cursor_trail(now, None));

    // Brief coverage hides an existing sweep without discarding its anchor.
    fixture.fill(0);
    fixture.frame();
    assert!(fixture.app.sample_cursor_trail(now, None));
    fixture.cover_first_row();
    fixture.frame();
    assert!(!fixture.app.sample_cursor_trail(now, None));
    assert!(fixture.app.trail_mesh.is_empty());
    fixture.geometry.panes.pop();
    fixture.grids.panes.pop();
    fixture.frame();
    assert!(fixture
        .app
        .sample_cursor_trail(now + TRAIL_DURATION / 2, None));
}

#[test]
fn cursor_trail_tracks_a_partially_covered_enlarged_cursor() {
    let mut fixture = Fixture::scaled(150);
    fixture.cover_first_row();
    fixture.frame();
    fixture.start_cursor_trail();
}

#[test]
fn cursor_trail_bridges_a_hidden_scaled_cursor_with_only_the_frame_grid() {
    let mut fixture = Fixture::new();
    let now = fixture.start_cursor_trail();
    fixture.grids.panes[PANE].cursor = None;
    // The hidden frame position can still fall inside the scaled pane.
    fixture.frame_with_cursor(CursorState {
        x: 12,
        y: 2,
        ..Default::default()
    });
    assert!(!fixture.app.sample_cursor_trail(now, None));
    fixture.fill(0);
    fixture.frame();
    assert!(fixture
        .app
        .sample_cursor_trail(now + TRAIL_DURATION / 2, None));
}

#[test]
fn cursor_trail_tracks_scaled_cells_and_crosses_to_the_frame_grid() {
    for mut fixture in [Fixture::new(), Fixture::scaled(150)] {
        let at = fixture.start_cursor_trail() + TRAIL_DURATION;
        let area = fixture.app.pane_cursor_area().unwrap();
        let vertices = &fixture.app.trail_mesh.vertices;
        assert!(vertices
            .iter()
            .any(|v| v.x == area.place.0 as f32 && v.y == area.place.1 as f32));
        assert!(vertices
            .iter()
            .any(|v| v.x == area.place.0 as f32 + area.cell.0 as f32
                && v.y == area.place.1 as f32 + area.cell.1 as f32));

        // Both cursors are at local (0, 0), separated by the pane's frame offset.
        fixture.grids.panes[PANE].cursor = None;
        fixture.frame_with_cursor(CursorState {
            visible: true,
            ..Default::default()
        });
        assert!(fixture.app.sample_cursor_trail(at, None));
        let vertices = &fixture.app.trail_mesh.vertices;
        assert!(vertices.iter().any(|v| v.x == 0.0 && v.y == 0.0));
        assert!(vertices.iter().any(|v| v.x > area.place.0 as f32));
    }
}

#[test]
fn compact_pane_pointer_resolves_to_what_is_drawn_there() {
    for fixture in [Fixture::new(), Fixture::scaled(50), Fixture::scaled(175)] {
        pointer_resolves_to_what_is_drawn(fixture);
    }
}

fn pointer_resolves_to_what_is_drawn(mut fixture: Fixture) {
    for header in [0, 1] {
        fixture.fill(header);
        fixture.frame();
        let id = fixture.surface();
        let (cols, rows) = fixture.size();
        for (row, col) in [(0, 0), (0, cols - 1), (rows - 1, 0), (rows - 1, cols - 1)] {
            fixture.point_at_cell(row, col);
            assert_eq!(
                fixture.app.pointer_target(),
                PointerTarget::Pane(id, row, col)
            );
        }
        // The frame, and the header row under it, are the base grid's.
        fixture.point(0, -1);
        assert_eq!(
            fixture.app.pointer_target(),
            PointerTarget::Base(usize::from(header), 11)
        );
        point_at(&mut fixture.app, 2, 4);
        assert_eq!(fixture.app.pointer_target(), PointerTarget::Base(2, 4));
        // Pixels past the last whole cell belong to the pane but to no cell.
        let rect = fixture.geometry.panes[PANE].below_header(header).unwrap();
        let metrics = fixture.grids.metrics;
        let width = i32::from(rect.content_cols() * metrics.normal.0);
        let height = i32::from(rect.content_rows() * metrics.normal.1);
        if width > cols as i32 * i32::from(metrics.cell(fixture.scale).0) {
            fixture.point(width - 1, 0);
            assert_eq!(fixture.app.pointer_target(), PointerTarget::Padding);
        }
        if height > rows as i32 * i32::from(metrics.cell(fixture.scale).1) {
            fixture.point(0, height - 1);
            assert_eq!(fixture.app.pointer_target(), PointerTarget::Padding);
            fixture.app.modifiers = ModifiersState::SHIFT;
            left_button(&mut fixture.app, ElementState::Pressed);
            assert!(!fixture.app.selection_dragging());
            left_button(&mut fixture.app, ElementState::Released);
            fixture.app.modifiers = ModifiersState::empty();
        }
    }
    // A popup covers the pane.
    fixture.geometry.panes.push(PaneRect {
        x: 11,
        y: 2,
        cols: 3,
        rows: 1,
        flags: PANE_POPUP,
        ..Default::default()
    });
    fixture.grids.panes.push(PaneGrid::default());
    fixture.frame();
    fixture.point(0, 0);
    assert_eq!(fixture.app.pointer_target(), PointerTarget::Base(2, 11));
}

#[test]
fn compact_pane_links_open_from_its_own_cells() {
    for fixture in [Fixture::new(), Fixture::scaled(150)] {
        links_open_from_own_cells(fixture);
    }
}

fn links_open_from_own_cells(mut fixture: Fixture) {
    let (cols, rows) = fixture.size();
    fixture.point_at_cell(rows - 1, cols - 3);
    assert_eq!(fixture.app.link_under_pointer().unwrap().uri, URI);
    links::launch::forget_opened();
    fixture.app.modifiers = ModifiersState::CONTROL;
    left_button(&mut fixture.app, ElementState::Pressed);
    left_button(&mut fixture.app, ElementState::Released);
    assert_eq!(links::launch::opened()[0].1, URI);
    fixture.point_at_cell(0, 0);
    assert!(fixture.app.link_under_pointer().is_none());
}

#[test]
fn compact_pane_selection_copies_past_the_frames_edge_and_survives_a_toast() {
    for fixture in [Fixture::new(), Fixture::scaled(125)] {
        selection_copies_and_survives_a_toast(fixture);
    }
}

fn selection_copies_and_survives_a_toast(mut fixture: Fixture) {
    let (cols, rows) = fixture.size();
    fixture.select((rows - 1, cols - 5), (rows - 1, cols + 6));
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));
    assert!(fixture.app.selection.range().is_none());
    let copy = |app: &mut App| {
        let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
        app.key_pressed(&press("c", chord), false).unwrap();
        app.clipboard.lock().unwrap().get()
    };
    assert_eq!(copy(&mut fixture.app).as_deref(), Some("cab界"));

    // A toast changes the epoch and the entries, but not this pane's grid.
    fixture.geometry.panes.push(PaneRect {
        x: 12,
        y: 0,
        cols: 8,
        rows: 2,
        flags: PANE_POPUP,
        ..Default::default()
    });
    fixture.grids.panes.push(PaneGrid::default());
    let id = fixture.surface();
    fixture.frame();
    assert_eq!(fixture.surface(), id);
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));
    fixture.geometry.panes.pop();
    fixture.grids.panes.pop();
    fixture.frame();
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));

    // One selection at a time: a new one in the frame's cells replaces it.
    point_at(&mut fixture.app, 1, 2);
    fixture.app.modifiers = ModifiersState::SHIFT;
    left_button(&mut fixture.app, ElementState::Pressed);
    // It stays in the frame's cells, whatever is drawn under the pointer.
    fixture.point_at_cell(0, 0);
    left_button(&mut fixture.app, ElementState::Released);
    let text = fixture.app.selected_text().unwrap();
    assert!(text.chars().all(|c| c == 'b'), "{text}");
}

#[test]
fn compact_pane_leaves_only_its_selected_text_when_its_grid_ends() {
    type End = fn(&mut Fixture);
    let ends: [(&str, End); 7] = [
        ("a token-only frame", Fixture::end_grid),
        ("a closed pane", |fixture| {
            fixture.geometry.panes.pop();
            fixture.grids.panes.pop();
            fixture.frame();
        }),
        ("a zoom", |fixture| {
            fixture.app.change_scale(1.5, 1.0).unwrap();
            fixture.app.sync_pane_metrics().unwrap();
        }),
        ("a display scale", |fixture| {
            fixture.app.change_scale(1.0, 2.0).unwrap();
            fixture.app.sync_pane_metrics().unwrap();
        }),
        ("a replaced session", |fixture| {
            fixture.app.state = TerminalState::new(6, 20);
            let mut row = FrameBuilder::new(20, 6, 1);
            row.set_full_repaint(true);
            let cell = WireCell {
                ch: 'b' as u32,
                ..WireCell::BLANK
            };
            for y in 0..6 {
                row.push_row(y, 0, &[cell; 20]);
            }
            fixture.app.state.apply_frame(&row.finish()).unwrap();
            fixture.app.clear_selection();
        }),
        ("a pane replaced in place", |fixture| {
            fixture.grids.panes[PANE] = PaneGrid {
                token: TOKEN + 1,
                ..Default::default()
            };
            fixture.frame();
        }),
        ("a frame without grids", |fixture| {
            fixture.seq += 1;
            let mut builder = FrameBuilder::new(20, 6, fixture.seq);
            builder.push_geometry(&fixture.geometry);
            fixture.apply(&builder.finish());
            fixture.app.sync_pane_metrics().unwrap();
        }),
    ];
    for (name, end) in ends {
        for held in [false, true] {
            let mut fixture = Fixture::new();
            let areas =
                fixture
                    .app
                    .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
            assert_eq!(areas.len(), 1, "{name}");
            assert!(fixture.app.cursor_surface().is_some(), "{name}");
            fixture.select((0, 0), (0, 3));
            assert_eq!(
                fixture.app.selected_text().as_deref(),
                Some("cccc"),
                "{name}"
            );
            // A press that has not moved replaces the selection and selects nothing.
            if held {
                fixture.app.modifiers = ModifiersState::SHIFT;
                left_button(&mut fixture.app, ElementState::Pressed);
            }
            end(&mut fixture);
            let kept = (!held && name != "a replaced session").then_some("cccc");
            fixture.assert_frame_only(kept);
            if held {
                // The rest of the drag selects nothing in the frame.
                point_at(&mut fixture.app, 1, 1);
                point_at(&mut fixture.app, 2, 2);
                left_button(&mut fixture.app, ElementState::Released);
                assert_eq!(fixture.app.selected_text(), None, "{name}");
            }
        }
    }
}

#[test]
fn compact_pane_selection_keeps_its_text_when_a_resized_grid_replaces_it() {
    let mut fixture = Fixture::new();
    let old = fixture.surface();
    fixture.select((0, 0), (0, 3));
    fixture.geometry.panes[PANE].cols -= 2;
    fixture.fill(0);
    fixture.frame();
    assert_ne!(fixture.surface(), old);
    fixture.assert_retained(Some("cccc"));
}

#[test]
fn compact_pane_selection_keeps_its_text_when_its_glyphs_are_unusable() {
    let mut fixture = Fixture::new();
    // The window measures with a font its compact glyphs are not made from.
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let discovery = crate::text::discovery::Discovery::synthetic(&directory).unwrap();
    let options = FontOptions {
        family: Some("Noto Sans Mono CJK SC".into()),
        ..fixture.app.active_fonts.clone()
    };
    fixture.app.cache = GlyphCache::new(
        crate::text::font::FontStack::build_with(&options, Some(discovery)).unwrap(),
    );
    // As `update_fonts` does with every replacement.
    fixture.app.forget_pane_glyphs();
    fixture.measure_again();
    fixture.select((0, 0), (0, 3));
    assert_eq!(fixture.app.state.pane_surfaces().len(), 1);
    assert!(fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now())
        .is_empty());
    fixture.assert_frame_only(Some("cccc"));
}

#[test]
fn compact_pane_selection_is_copied_after_a_zoom_and_a_new_grid() {
    let mut fixture = Fixture::new();
    let (cols, rows) = fixture.size();
    fixture.select((rows - 1, cols - 5), (rows - 1, cols - 1));
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));
    fixture.app.change_scale(1.5, 1.0).unwrap();
    fixture.app.sync_pane_metrics().unwrap();
    fixture.assert_retained(Some("cab界"));
    fixture.frame();
    fixture.assert_retained(Some("cab界"));
    // The new grid shows the same text, which is not highlighted again.
    fixture.measure_again();
    fixture.surface();
    fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    fixture.assert_retained(Some("cab界"));

    sent(&mut fixture);
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    fixture.app.key_pressed(&press("c", chord), false).unwrap();
    assert_eq!(fixture.app.get_clipboard().as_deref(), Some("cab界"));
    // The pane never sees the shortcut.
    assert_eq!(sent(&mut fixture), []);
}

#[test]
fn compact_pane_drag_keeps_the_text_it_covered_when_its_grid_ends() {
    let ends: [fn(&mut Fixture); 2] = [Fixture::end_grid, |fixture| {
        fixture.app.change_scale(1.5, 1.0).unwrap();
        fixture.app.sync_pane_metrics().unwrap();
    }];
    for end in ends {
        let mut fixture = Fixture::new();
        fixture.point_at_cell(0, 0);
        fixture.app.modifiers = ModifiersState::SHIFT;
        left_button(&mut fixture.app, ElementState::Pressed);
        fixture.point_at_cell(0, 3);
        assert!(fixture.app.selection_dragging());
        end(&mut fixture);
        fixture.assert_retained(Some("cccc"));
        point_at(&mut fixture.app, 1, 1);
        point_at(&mut fixture.app, 2, 2);
        fixture.assert_retained(Some("cccc"));
        left_button(&mut fixture.app, ElementState::Released);
        fixture.assert_retained(Some("cccc"));
    }
}

/// Output in a pane with its own cells changes what Copy has only while the drag goes on.
#[test]
fn compact_pane_output_leaves_a_finished_selection_its_text() {
    let write = |fixture: &mut Fixture, col: usize, character: char| {
        fixture.grids.panes[PANE].cells[col].ch = character as u32;
        fixture.frame();
    };
    let mut fixture = Fixture::new();
    fixture.point_at_cell(0, 0);
    fixture.app.modifiers = ModifiersState::SHIFT;
    left_button(&mut fixture.app, ElementState::Pressed);
    fixture.point_at_cell(0, 3);
    write(&mut fixture, 1, 'x');
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cxcc"));
    left_button(&mut fixture.app, ElementState::Released);
    fixture.app.modifiers = ModifiersState::empty();

    write(&mut fixture, 5, 'y');
    assert!(fixture.app.has_local_selection());
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cxcc"));
    write(&mut fixture, 1, 'z');
    assert!(!fixture.app.has_local_selection());
    fixture.assert_retained(Some("cxcc"));
    // The text that was selected comes back, but not its highlight.
    write(&mut fixture, 1, 'x');
    assert!(!fixture.app.has_local_selection());
    fixture.assert_retained(Some("cxcc"));
    fixture.end_grid();
    fixture.assert_frame_only(Some("cxcc"));
    fixture.app.clear_selection();
    fixture.assert_retained(None);
}

/// Losing the focus ends a drag without its release.
#[test]
fn compact_pane_output_leaves_a_cancelled_selection_its_text() {
    let mut fixture = Fixture::new();
    fixture.point_at_cell(0, 0);
    fixture.app.modifiers = ModifiersState::SHIFT;
    left_button(&mut fixture.app, ElementState::Pressed);
    fixture.point_at_cell(0, 3);
    fixture.app.cancel_selection_drag();
    fixture.grids.panes[PANE].cells[1].ch = 'x' as u32;
    fixture.frame();
    assert!(!fixture.app.has_local_selection());
    fixture.assert_retained(Some("cccc"));
}

/// After a press in the session, Copy has a local selection only while it is highlighted. The
/// text that the press selects there is then the only highlight, and Copy is the session's.
#[test]
fn a_press_in_the_session_leaves_copy_no_text_without_a_highlight() {
    fn output(fixture: &mut Fixture, in_pane: bool) {
        if in_pane {
            fixture.grids.panes[PANE].cells[1].ch = 'x' as u32;
            return fixture.frame();
        }
        fixture.seq += 1;
        fixture.grids.metrics.epoch = fixture.seq;
        let mut builder = FrameBuilder::new(20, 6, fixture.seq);
        let cell = WireCell {
            ch: 'x' as u32,
            ..WireCell::BLANK
        };
        builder.push_row(1, 3, &[cell]);
        builder.push_geometry(&fixture.geometry);
        builder.push_pane_grids(&fixture.grids);
        fixture.apply(&builder.finish());
        fixture.app.sync_pane_surfaces();
    }
    fn click(fixture: &mut Fixture) {
        point_at(&mut fixture.app, 4, 4);
        left_button(&mut fixture.app, ElementState::Pressed);
        left_button(&mut fixture.app, ElementState::Released);
    }
    let select = |in_pane: bool| {
        let mut fixture = Fixture::new();
        if in_pane {
            fixture.select((0, 0), (0, 2));
        } else {
            point_at(&mut fixture.app, 1, 2);
            fixture.app.modifiers = ModifiersState::SHIFT;
            left_button(&mut fixture.app, ElementState::Pressed);
            point_at(&mut fixture.app, 1, 4);
            left_button(&mut fixture.app, ElementState::Released);
            fixture.app.modifiers = ModifiersState::empty();
        }
        fixture.app.set_clipboard("copied in the session".into());
        fixture
    };
    for (in_pane, text) in [(true, "ccc"), (false, "bbb")] {
        for output_first in [true, false] {
            let mut fixture = select(in_pane);
            if output_first {
                output(&mut fixture, in_pane);
                fixture.assert_retained(Some(text));
                click(&mut fixture);
            } else {
                click(&mut fixture);
                assert!(fixture.app.has_local_selection());
                assert_eq!(fixture.app.selected_text().as_deref(), Some(text));
                output(&mut fixture, in_pane);
            }
            assert!(!fixture.app.has_local_selection());
            fixture.assert_retained(None);
            sent(&mut fixture);
            let copy = press("c", ModifiersState::CONTROL | ModifiersState::SHIFT);
            fixture.app.key_pressed(&copy, false).unwrap();
            let clipboard = fixture.app.clipboard.lock().unwrap().get();
            assert_eq!(clipboard.as_deref(), Some("copied in the session"));
            assert_eq!(sent(&mut fixture).len(), 1, "the session gets the key");
        }
    }
    // The highlight also goes with the grid that the selection was made in.
    let mut fixture = select(true);
    click(&mut fixture);
    fixture.end_grid();
    fixture.assert_frame_only(None);
}

#[test]
fn compact_pane_retained_text_is_cleared_like_a_normal_panes() {
    type Clear = fn(&mut Fixture);
    let clears: [(&str, Clear, Option<&str>); 4] = [
        (
            "Escape",
            |fixture| {
                let escape =
                    keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
                fixture.app.key_pressed(&escape, false).unwrap();
            },
            None,
        ),
        (
            "a typed key",
            |fixture| {
                let key = press("x", ModifiersState::empty());
                fixture.app.key_pressed(&key, false).unwrap();
            },
            None,
        ),
        (
            "a paste",
            |fixture| {
                fixture.app.set_clipboard("pasted".into());
                let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
                fixture.app.key_pressed(&press("v", chord), false).unwrap();
            },
            None,
        ),
        (
            "a new selection",
            |fixture| {
                fixture.app.modifiers = ModifiersState::SHIFT;
                point_at(&mut fixture.app, 1, 2);
                left_button(&mut fixture.app, ElementState::Pressed);
                point_at(&mut fixture.app, 1, 4);
                left_button(&mut fixture.app, ElementState::Released);
            },
            Some("bbb"),
        ),
    ];
    for (name, clear, left) in clears {
        let mut fixture = Fixture::new();
        fixture.select((0, 0), (0, 3));
        fixture.end_grid();
        fixture.assert_retained(Some("cccc"));
        clear(&mut fixture);
        assert_eq!(fixture.app.selected_text().as_deref(), left, "{name}");
    }
}

#[test]
fn compact_pane_returns_with_grids_for_the_new_measurements() {
    let mut fixture = Fixture::new();
    let old = fixture.surface();
    fixture.app.change_scale(1.5, 1.0).unwrap();
    // A frame for the previous measurements keeps the frame's cells on screen.
    fixture.frame();
    assert!(fixture.app.state.pane_surfaces().is_empty());
    fixture.measure_again();
    assert_ne!(fixture.surface(), old);
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    let pass = fixture.app.pane_pass(&areas, (0, 0), (0, 0), None).unwrap();
    assert_eq!(pass.layers[0].rows.len(), fixture.size().1);
}

#[test]
fn compact_pane_layer_covers_the_content_below_its_header() {
    let mut fixture = Fixture::new();
    for (header, popup) in [(0, false), (1, false), (0, true)] {
        fixture.fill(header);
        fixture.geometry.panes.truncate(2);
        fixture.grids.panes.truncate(2);
        if popup {
            fixture.cover_first_row();
        }
        fixture.frame();
        let areas =
            fixture
                .app
                .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
        let pass = fixture.app.pane_pass(&areas, (0, 0), (0, 0), None).unwrap();
        let layer = &pass.layers[0];
        let (width, height) = fixture.grids.metrics.normal;
        let (width, height) = (i32::from(width), i32::from(height));
        let top = (1 + i32::from(header)) * height;
        assert_eq!(layer.origin, (11 * width, top));
        assert_eq!(layer.regions.len(), 1);
        let region = layer.regions[0];
        let covered = if popup { height } else { 0 };
        assert_eq!(
            (region.left, region.top, region.right, region.bottom),
            (11 * width, top + covered, 19 * width, 5 * height)
        );
    }
}

/// The colours of the last row and column fill the pixels beyond the last whole compact cell. A
/// button there ends where its colour does.
#[test]
fn compact_pane_button_edges_reach_the_end_of_the_pane() {
    let mut fixture = Fixture::new();
    // Three rows of the frame are not a whole number of compact ones.
    fixture.fill(1);
    let (cols, rows) = fixture.size();
    for cell in &mut fixture.grids.panes[PANE].cells[(rows - 1) * cols..] {
        cell.bg = WireColor::Rgb(100, 120, 140).pack();
        cell.attrs |= ButtonCell::default().attrs();
    }
    fixture.frame();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    let pass = fixture.app.pane_pass(&areas, (0, 0), (0, 0), None).unwrap();
    let layer = &pass.layers[0];
    let region = layer.regions[0];
    let (width, height) = (region.right - region.left, region.bottom - region.top);
    let compact = fixture.grids.metrics.cell(TextScale::COMPACT);
    let cells = (rows as u16 * compact.1).into();
    assert!(height > cells, "the pane has pixels below its cells");
    let dark = Some([60, 72, 84]);
    assert_eq!(padding_painted(&layer.fill, 1, height - 1), dark);
    assert_eq!(padding_painted(&layer.fill, width - 1, height - 1), dark);
    assert_eq!(padding_painted(&layer.fill, width - 1, cells - 2), dark);
    // The row itself has no bottom edge.
    let bottom = layer.rows[rows - 1].rects.iter().filter(|rect| {
        rect.color == [60, 72, 84] && rect.width > compact.0.into() && rect.y < cells
    });
    assert_eq!(bottom.count(), 0);
}

#[test]
fn compact_pane_chord_chooses_a_size_or_zooms() {
    let control = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
    let command = ModifiersState::SUPER | ModifiersState::ALT;
    let mut fixture = Fixture::new();
    let zoom = fixture.app.zoom;
    let reset = |modifiers| keyboard::Press {
        unmodified: Some(Key::Character("0".into())),
        ..press(")", modifiers)
    };
    // Compact, then Reset before any frame answers: both are sent, in order.
    for (key, modifiers, choice) in [
        ("_", control, PaneTextSize::Compact),
        (")", control, PaneTextSize::Reset),
        ("-", command, PaneTextSize::Compact),
        ("0", command, PaneTextSize::Reset),
        ("+", control, PaneTextSize::Normal),
        ("=", command, PaneTextSize::Normal),
    ] {
        let chord = if key == ")" {
            reset(modifiers)
        } else {
            press(key, modifiers)
        };
        fixture.app.key_pressed(&chord, false).unwrap();
        assert_eq!(
            fixture.peer.receive(),
            ClientToServerMsg::PaneTextSize(choice)
        );
    }
    // Option composes another character; the key itself still counts.
    let composed = keyboard::Press {
        unmodified: Some(Key::Character("-".into())),
        ..press("–", command)
    };
    fixture.app.key_pressed(&composed, false).unwrap();
    assert_eq!(
        fixture.peer.receive(),
        ClientToServerMsg::PaneTextSize(PaneTextSize::Compact)
    );
    assert_eq!(fixture.app.zoom, zoom);

    // The keys without Alt always zoom.
    let shortcut = ModifiersState::CONTROL | ModifiersState::SHIFT;
    fixture
        .app
        .key_pressed(&press("_", shortcut), false)
        .unwrap();
    assert!(fixture.app.zoom < zoom);

    fixture.app.key_pressed(&reset(shortcut), false).unwrap();
    assert_eq!(fixture.app.zoom, 1.0);

    // A focused pane without a choice, a focused popup, and a session without pane grids.
    let unsupported: [fn(&mut Fixture); 3] = [
        |fixture| {
            fixture.grids.panes[PANE] = PaneGrid {
                token: TOKEN,
                ..Default::default()
            };
            fixture.frame();
        },
        |fixture| {
            fixture.geometry.panes.push(PaneRect {
                x: 2,
                y: 2,
                cols: 4,
                rows: 2,
                flags: PANE_POPUP | PANE_FOCUSED,
                ..Default::default()
            });
            fixture.grids.panes.push(PaneGrid::default());
            fixture.frame();
        },
        |fixture| {
            fixture.app.state = TerminalState::new(6, 20);
            fixture.app.sync_pane_surfaces();
        },
    ];
    for setup in unsupported {
        let mut fixture = Fixture::new();
        setup(&mut fixture);
        fixture
            .app
            .key_pressed(&press("_", control), false)
            .unwrap();
        assert!(fixture.app.zoom < zoom);
        fixture.app.key_pressed(&reset(control), false).unwrap();
        assert_eq!(fixture.app.zoom, 1.0);
        let sent = sent(&mut fixture);
        assert!(
            sent.iter()
                .all(|message| !matches!(message, ClientToServerMsg::PaneTextSize(_))),
            "{sent:?}"
        );
    }
}

/// Each tab bar row takes its whole frame row unless extra compact rows share the space.
#[test]
fn compact_tab_bar_takes_the_pointer_over_its_whole_height() {
    let mut fixture = Fixture::new();
    // Five frame rows leave room for an extra compact row at the default size.
    for rows in [1, 2, 5] {
        fixture.geometry.panes = vec![
            PaneRect {
                cols: 20,
                rows,
                ..Default::default()
            },
            PaneRect {
                y: rows,
                cols: 20,
                rows: 6 - rows,
                flags: PANE_FOCUSED,
                ..Default::default()
            },
        ];
        fixture.geometry.panes.swap(0, PANE);
        fixture.fill(0);
        fixture.grids.panes[PANE].bar = true;
        fixture.grids.panes[PANE].cursor = None;
        fixture.frame();
        let id = fixture.surface();
        // The first refresh makes the glyphs that say where the rows go.
        let areas =
            fixture
                .app
                .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
        let origin = fixture.app.content_origin((0, 0));
        let pass = fixture
            .app
            .pane_pass(&areas, (900, 600), origin, None)
            .unwrap();
        let bar = pass.layers[0].bar.clone().unwrap();
        // The draw says which band there is, and the bar covers it from the window's top.
        let cell = u32::from(fixture.grids.metrics.normal.1);
        let band = Band {
            origin: (origin.0, 2),
            height: u32::from(rows) * cell + 4,
            rows: rows.into(),
            cell,
            pitch: cell,
            crop: 0,
        };
        let pass = fixture
            .app
            .pane_pass(&areas, (900, 600), (origin.0, 4), Some(band))
            .unwrap();
        let region = pass.layers[0].bar.as_ref().unwrap().parts[0].regions[0];
        assert_eq!((region.top, region.bottom), (0, band.height as i32));
        let part = &bar.parts[0];
        let (first, pitch) = (part.first - origin.1, part.pitch as i32);
        let count = fixture.size().1 as i32;
        let frame_height = i32::from(fixture.grids.metrics.normal.1);
        let height = i32::from(rows) * frame_height;
        assert!(frame_height > pitch, "compact cells are shorter");
        if rows == 5 {
            assert!(count > i32::from(rows));
        }
        for y in 0..height {
            fixture.point(0, y);
            let row = if count == i32::from(rows) {
                y / frame_height
            } else {
                (y - first).div_euclid(pitch).clamp(0, count - 1)
            };
            assert_eq!(
                fixture.app.pointer_target(),
                PointerTarget::Pane(id, row as usize, 0),
                "{rows} {y}"
            );
        }
        fixture.point(0, height);
        assert_eq!(
            fixture.app.pointer_target(),
            PointerTarget::Base(rows.into(), 0)
        );
        // Presses reach the session with a position that finds the same cell there.
        sent(&mut fixture);
        fixture.point(0, height - 1);
        left_button(&mut fixture.app, ElementState::Pressed);
        let found = sent(&mut fixture).into_iter().find_map(|message| {
            let ClientToServerMsg::PaneMouse(mouse) = message else {
                return None;
            };
            mouse
                .event
                .left
                .then(|| fixture.grids.local(&fixture.geometry, mouse))
        });
        assert_eq!(found, Some(Some(Some((0, count as u16 - 1)))));
        left_button(&mut fixture.app, ElementState::Released);
    }
}

/// Beside a notch, the one line of a title is between the two rows of its button. Its lower half is
/// over the second row, which has no text.
#[test]
fn selections_take_a_title_from_where_the_window_moved_it() {
    let button = |cols: usize, rows: usize| -> Vec<WireCell> {
        (0..rows * cols)
            .map(|index| WireCell {
                ch: " title".chars().nth(index).unwrap_or(' ') as u32,
                attrs: ButtonCell {
                    joined: index >= cols,
                    ..Default::default()
                }
                .attrs(),
                ..WireCell::BLANK
            })
            .collect()
    };
    let select = |fixture: &mut Fixture, y: i32, width: u16| {
        fixture.app.modifiers = ModifiersState::SHIFT;
        fixture.point(i32::from(width), y);
        left_button(&mut fixture.app, ElementState::Pressed);
        fixture.point(5 * i32::from(width), y);
        left_button(&mut fixture.app, ElementState::Released);
        fixture.app.modifiers = ModifiersState::empty();
        fixture.app.selected_text()
    };

    // The bar draws its own compact rows.
    let mut fixture = Fixture::new();
    fixture.geometry.panes = vec![
        PaneRect {
            y: 2,
            cols: 20,
            rows: 4,
            ..Default::default()
        },
        PaneRect {
            cols: 20,
            rows: 2,
            ..Default::default()
        },
    ];
    fixture.fill(0);
    let (cols, rows) = fixture.size();
    fixture.grids.panes[PANE].bar = true;
    fixture.grids.panes[PANE].cursor = None;
    fixture.grids.panes[PANE].cells = button(cols, rows);
    fixture.frame();
    let metrics = &fixture.grids.metrics;
    let (normal, compact) = (metrics.normal, metrics.cell(TextScale::COMPACT));
    let origin = fixture.app.content_origin((0, 0));
    let height = 2 * i32::from(normal.1);
    // The rows are where they would be without a band.
    let band = Band {
        origin,
        height: (height + 2 * origin.1) as u32,
        rows: 2,
        cell: normal.1.into(),
        pitch: normal.1.into(),
        crop: 0,
    };
    for (band, text) in [(None, ""), (Some(band), "title")] {
        let now = Instant::now();
        let areas = fixture
            .app
            .refresh_pane_surfaces(None, (900, 600), origin, band, now);
        assert_eq!(areas.len(), 1);
        let first = (height - rows as i32 * i32::from(compact.1)) / 2;
        let second = first + i32::from(compact.1);
        let selected = select(&mut fixture, second + 1, compact.0);
        assert_eq!(selected.as_deref(), Some(text));
    }

    // The frame has the bar.
    let mut fixture = Fixture::new();
    fixture.geometry.panes.swap(0, PANE);
    fixture.end_grid();
    fixture.grids.metrics.epoch += 1;
    let mut bar = FrameBuilder::new(20, 6, fixture.seq + 1);
    for (row, cells) in button(10, 2).chunks(10).enumerate() {
        bar.push_row(row as u16, 0, cells);
    }
    bar.push_geometry(&fixture.geometry);
    bar.push_pane_grids(&fixture.grids);
    fixture.apply(&bar.finish());
    let (width, cell) = (normal.0, u32::from(normal.1));
    let whole = (cell, 0);
    let places = row_places(0..2, 0, whole, 0..height, (0, 0));
    for (places, text) in [(vec![], ""), (centred(places, whole, cell), "title")] {
        fixture.app.retained.set_buttons(None, places);
        let selected = select(&mut fixture, cell as i32 + 1, width);
        assert_eq!(selected.as_deref(), Some(text));
    }
}

/// The two names beside the tabs are between three rows if the band has that many, and each has a
/// target of its own. The session hears of the row whose text is under the pointer. A tab takes the
/// pointer in all its rows, so there it is the row of the bar.
#[test]
fn a_press_beside_the_tabs_takes_the_line_that_the_window_moved_there() {
    // Two lines in three rows, and a button beside them.
    let names = |cols: usize| -> Vec<WireCell> {
        let lines = [" host ", " name ", "      "].iter().enumerate();
        lines
            .flat_map(|(row, line)| {
                let line = line.chars().chain(std::iter::repeat(' ')).take(cols);
                line.enumerate().map(move |(col, character)| {
                    let button = ButtonCell {
                        joined: row > 0,
                        ..Default::default()
                    };
                    WireCell {
                        ch: character as u32,
                        attrs: if col < 6 { 0 } else { button.attrs() },
                        ..WireCell::BLANK
                    }
                })
            })
            .collect()
    };
    let pressed = |fixture: &mut Fixture, x: i32, y: i32| {
        fixture.point(x, y);
        sent(fixture);
        left_button(&mut fixture.app, ElementState::Pressed);
        let messages = sent(fixture);
        left_button(&mut fixture.app, ElementState::Released);
        let mouse = messages.into_iter().find_map(|message| match message {
            ClientToServerMsg::PaneMouse(mouse) if mouse.event.left => Some(mouse),
            _ => None,
        });
        mouse.unwrap()
    };

    // The bar draws its own compact rows.
    let mut fixture = Fixture::new();
    fixture.geometry.panes = vec![
        PaneRect {
            y: 3,
            cols: 20,
            rows: 3,
            ..Default::default()
        },
        PaneRect {
            cols: 20,
            rows: 3,
            ..Default::default()
        },
    ];
    fixture.fill(0);
    let (cols, rows) = fixture.size();
    assert_eq!(rows, 3);
    fixture.grids.panes[PANE].bar = true;
    fixture.grids.panes[PANE].cursor = None;
    fixture.grids.panes[PANE].cells = names(cols);
    fixture.frame();
    let metrics = &fixture.grids.metrics;
    let (normal, compact) = (metrics.normal, metrics.cell(TextScale::COMPACT));
    let origin = fixture.app.content_origin((0, 0));
    let height = 3 * i32::from(normal.1);
    let band = Band {
        origin,
        height: (height + 2 * origin.1) as u32,
        rows: 3,
        cell: normal.1.into(),
        pitch: normal.1.into(),
        crop: 0,
    };
    fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), origin, Some(band), Instant::now());
    // The lines meet in the middle of the band, which is the middle of the second row.
    let middle = height / 2;
    for (y, line) in [(middle - 2, 0), (middle + 2, 1)] {
        for (col, row) in [(2, line), (8, 1)] {
            let mouse = pressed(&mut fixture, col * i32::from(compact.0), y);
            let found = fixture.grids.local(&fixture.geometry, mouse);
            assert_eq!(found, Some(Some((col as u16, row))), "{col} {y}");
        }
    }

    // The frame has the bar.
    let mut fixture = Fixture::new();
    fixture.geometry.panes.swap(0, PANE);
    fixture.end_grid();
    fixture.grids.metrics.epoch += 1;
    let mut bar = FrameBuilder::new(20, 6, fixture.seq + 1);
    for (row, cells) in names(10).chunks(10).enumerate() {
        bar.push_row(row as u16, 0, cells);
    }
    bar.push_geometry(&fixture.geometry);
    bar.push_pane_grids(&fixture.grids);
    fixture.apply(&bar.finish());
    let (width, cell) = (i32::from(normal.0), u32::from(normal.1));
    let whole = (cell, 0);
    let height = 3 * cell as i32;
    let places = row_places(0..3, 0, whole, 0..height, (0, 0));
    fixture
        .app
        .retained
        .set_buttons(None, centred(places, whole, cell));
    for (y, line) in [(height / 2 - 2, 0), (height / 2 + 2, 1)] {
        for (col, row) in [(2, line), (8, 1)] {
            let mouse = pressed(&mut fixture, col * width, y);
            assert_eq!(
                mouse.event.position,
                Position::new(row, col as u16),
                "{col} {y}"
            );
        }
    }
}

/// The padding below a tab bar at the bottom of the window belongs to its last row, as that beside
/// any other edge cell does. It is still past the grid, where held-button motion scrolls.
#[test]
fn compact_tab_bar_at_the_bottom_takes_the_pointer_below_it() {
    let mut fixture = Fixture::new();
    for rows in [1, 2] {
        fixture.bottom_bar(20, rows);
        fixture.frame();
        let id = fixture.surface();
        let cell = fixture.app.cache.metrics();
        let size = (20 * cell.width + 5, 6 * cell.height + 13);
        let origin = fixture.app.content_origin(size);
        let areas = fixture
            .app
            .refresh_pane_surfaces(None, size, origin, None, Instant::now());
        let pass = fixture.app.pane_pass(&areas, size, origin, None).unwrap();
        let bar = pass.layers[0].bar.as_ref().unwrap();
        let part = bar.parts.last().unwrap();
        assert_eq!(bar.left, 2);
        assert_eq!(part.span, (5 * cell.height) as i32..size.1 as i32);
        assert_eq!(
            part.first,
            part.span.start + (cell.height + 13 - bar.cell) as i32 / 2
        );
        let region = &part.regions[0];
        assert_eq!(
            (region.left, region.right, region.bottom),
            (0, size.0 as i32, size.1 as i32)
        );
        let last = fixture.size().1 - 1;
        assert_eq!(
            bar.pixel(f64::from(size.1 - 1), 5),
            Some(((last + 1) as u32 * bar.cell - 1) as f64)
        );
        drop(pass);
        let bottom = i32::from(rows * fixture.grids.metrics.normal.1);
        for y in [bottom - 1, bottom, bottom + 3, bottom + 200] {
            fixture.point(0, y);
            assert_eq!(
                fixture.app.pointer_target(),
                PointerTarget::Pane(id, last, 0),
                "{rows} {}",
                y - bottom
            );
            assert_eq!(fixture.app.pointer_past_grid(), y >= bottom);
            sent(&mut fixture);
            left_button(&mut fixture.app, ElementState::Pressed);
            assert!(
                sent(&mut fixture)
                    .iter()
                    .any(|message| matches!(message, ClientToServerMsg::PaneMouse(mouse) if mouse.event.left)),
                "{rows} {}",
                y - bottom
            );
            left_button(&mut fixture.app, ElementState::Released);
        }
    }
}

#[test]
fn compact_tab_bar_right_fill_reports_the_last_column_for_hover_and_press() {
    for (cols, width, last) in [(19, 195, 22), (20, 205, 24)] {
        let mut fixture = Fixture::new();
        fixture.app.update_fonts(1.25, 1.0);
        fixture.measure_again();
        let metrics = fixture.grids.metrics;
        assert_eq!((metrics.normal.0, metrics.cell(fixture.scale).0), (10, 8));
        fixture.bottom_bar(cols, 1);
        let grid = &mut fixture.grids.panes[PANE];
        grid.cells.fill(WireCell {
            attrs: ButtonCell::default().attrs(),
            ..WireCell::BLANK
        });
        let window = (width, 6 * u32::from(metrics.normal.1) + 13);
        let origin = fixture.app.content_origin(window);
        assert_eq!(origin, (2, 0));
        let report = |fixture: &mut Fixture, x, expected| {
            fixture.app.pointer = (f64::from(x) + 0.5, f64::from(window.1) - 0.5);
            for kind in [
                MouseEventType::Motion,
                MouseEventType::Press,
                MouseEventType::Release,
            ] {
                fixture.app.buttons.0 = kind == MouseEventType::Press;
                fixture
                    .app
                    .mouse_at(kind, (false, false, false, false), 0, window)
                    .unwrap();
            }
            let hits: Vec<_> = sent(fixture)
                .into_iter()
                .filter_map(|message| {
                    let ClientToServerMsg::PaneMouse(mouse) = message else {
                        return None;
                    };
                    Some((
                        mouse.event.event_type,
                        mouse.event.left,
                        fixture.grids.local(&fixture.geometry, mouse),
                    ))
                })
                .collect();
            assert_eq!(
                hits,
                [
                    (MouseEventType::Motion, false, Some(expected)),
                    (MouseEventType::Press, true, Some(expected)),
                    (MouseEventType::Release, false, Some(expected)),
                ],
                "width {width}, x {x}"
            );
        };
        fixture.frame_with_width(cols, CursorState::default());
        fixture
            .app
            .refresh_pane_surfaces(None, window, origin, None, Instant::now());
        // Last whole compact pixel, then all three pixels beyond the normal grid.
        report(
            &mut fixture,
            2 + 8 * (u32::from(last) + 1) - 1,
            Some((last, 0)),
        );
        for x in width - 3..width {
            report(&mut fixture, x, Some((last, 0)));
        }
        fixture.geometry.panes.push(PaneRect {
            x: cols - 1,
            y: 5,
            cols: 1,
            rows: 1,
            flags: PANE_POPUP,
            ..Default::default()
        });
        fixture.grids.panes.push(PaneGrid::default());
        fixture.frame_with_width(cols, CursorState::default());
        report(&mut fixture, width - 1, None);
    }
}

#[test]
fn scaled_pane_fills_its_outer_edges_only_where_a_popup_does_not_cover_it() {
    use crate::render::scene::Rect;

    let mut fixture = Fixture::new();
    fixture.geometry.panes[PANE] = PaneRect {
        x: 10,
        cols: 10,
        rows: 6,
        ..Default::default()
    };
    fixture.geometry.panes.push(PaneRect {
        x: 19,
        y: 5,
        cols: 1,
        rows: 1,
        flags: PANE_POPUP,
        ..Default::default()
    });
    fixture.grids.panes.push(PaneGrid::default());
    fixture.fill(0);
    fixture.grids.panes[PANE].cells.fill(WireCell {
        bg: WireColor::Rgb(20, 40, 60).pack(),
        ..WireCell::BLANK
    });
    fixture.frame();
    let app = &mut fixture.app;
    let cell = app.cache.metrics();
    let size = (20 * cell.width + 5, 6 * cell.height + 13);
    let origin = app.content_origin(size);
    let areas = app.refresh_pane_surfaces(None, size, origin, None, Instant::now());
    let pass = app.pane_pass(&areas, size, origin, None).unwrap();
    let layer = &pass.layers[0];
    let (right, bottom) = (size.0 as i32 - origin.0, size.1 as i32);
    let x = right - layer.origin.0 - 1;
    assert_eq!(padding_painted(&layer.fill, x, 0), Some([20, 40, 60]));
    assert_eq!(
        padding_painted(&layer.fill, 0, bottom - 1),
        Some([20, 40, 60])
    );
    assert_eq!(padding_painted(&layer.fill, -1, bottom - 1), None);
    // Only the popup's part of the base grid's right edge should remain.
    let mut margins = vec![Rect {
        x: right - 3,
        y: 0,
        width: 3,
        height: size.1,
        color: [200, 0, 0],
    }];
    app.cut_out_panes(&pass, &mut margins, origin);
    assert_eq!(padding_painted(&margins, right - 1, 0), None);
    assert_eq!(
        padding_painted(&margins, right - 1, bottom - 1),
        Some([200, 0, 0])
    );
}

/// The hidden base grid is red beneath a bar whose left half is transparent.
/// Both its cells and the spare pixels beside and below them must show the image.
#[test]
#[cfg(target_os = "linux")]
fn background_image_continues_through_side_fills_and_the_taller_status_bar() {
    use crate::render::image_io::Image;
    use crate::render::renderer::gpu_tests::{read_target, with_renderer};
    use yinz_types::input::native_terminal::OpacityMode;

    let mut fixture = Fixture::new();
    fixture.bottom_bar(20, 1);
    let red = WireCell {
        bg: WireColor::Rgb(200, 0, 0).pack(),
        ..WireCell::BLANK
    };
    let grid = &mut fixture.grids.panes[PANE];
    grid.cells.fill(WireCell::BLANK);
    grid.cells[usize::from(grid.size.0) / 2..].fill(red);
    fixture.grids.metrics.epoch += 1;
    let mut builder = FrameBuilder::new(20, 6, fixture.seq + 1);
    for row in 0..5 {
        builder.push_row(row, 0, &[WireCell::BLANK; 20]);
    }
    builder.push_row(5, 0, &[red; 20]);
    builder.push_geometry(&fixture.geometry);
    builder.push_pane_grids(&fixture.grids);
    fixture.apply(&builder.finish());
    let app = &mut fixture.app;
    app.paints.background = [0, 0, 0];
    app.transparency_available = false;
    app.set_background_visibility(true);
    app.settings.opacity = Some(0.5);
    let cell = app.cache.metrics();
    let size = (20 * cell.width + 5, 6 * cell.height + 13);
    let origin = app.content_origin(size);
    let image = Image {
        width: 8,
        height: 8,
        pixels: (0..64)
            .flat_map(|at| {
                if at % 8 < 4 {
                    [0, 200, 0, 255]
                } else {
                    [0, 0, 200, 255]
                }
            })
            .collect(),
    };
    with_renderer(|renderer| {
        renderer.set_background(Some(&image)).unwrap();
        for mode in [OpacityMode::Background, OpacityMode::Everything] {
            app.settings.opacity_mode = Some(mode);
            let refreshed = app.refresh_rows(Some(size)).unwrap().unwrap();
            let mut margins = app.padding_margins(size, origin);
            assert_eq!(
                padding_painted(&margins, -1, size.1 as i32 - 1),
                Some([200, 0, 0])
            );
            let pass = app.pane_pass(&refreshed.panes, size, origin, None).unwrap();
            app.cut_out_panes(&pass, &mut margins, origin);
            renderer.draw_retained(
                &app.retained,
                app.cache.atlases(),
                size,
                Frame {
                    origin,
                    margins: &margins,
                    background: app.background.shown(),
                    panes: Some(&pass),
                    ..Default::default()
                },
            );
            let pixels = read_target(renderer, size);
            let check = |x: u32, y: u32, expected: [u8; 4]| {
                let start = ((size.1 - 1 - y) * size.0 + x) as usize * 4;
                let actual = &pixels[start..start + 4];
                assert!(
                    actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
                    "{mode:?} ({x}, {y}): {actual:?}, expected {expected:?}"
                );
            };
            let right = match mode {
                OpacityMode::Background => [200, 0, 0, 255],
                OpacityMode::Everything => [100, 0, 100, 255],
            };
            for y in 0..size.1 {
                for x in 0..=cell.width {
                    check(x, y, [0, 100, 0, 255]);
                    check(
                        size.0 - 1 - x,
                        y,
                        if y < 5 * cell.height {
                            [0, 0, 100, 255]
                        } else {
                            right
                        },
                    );
                }
            }
        }
    });
}

/// A session keeps a new client's tab bar at its height until the window says whether it has a
/// cutout, so it hears that there is none, once. Older sessions hear only about cutouts.
#[test]
fn the_first_cutout_report_is_sent_even_without_a_cutout() {
    for features in [0, caps::DISPLAY_CUTOUT_ROWS] {
        let mut fixture = Fixture::new();
        let mut offer = caps::Offer::reader(None);
        offer.features = offer.features & !caps::DISPLAY_CUTOUT_ROWS | features;
        let agreement = offer.select(None).unwrap();
        fixture.app.state.negotiate(agreement, None);
        fixture.app.connection_geometry.cutout_reported = false;
        sent(&mut fixture);
        let mut reports = 0;
        for _ in 0..3 {
            fixture.app.sync_cutout().unwrap();
            fixture.app.follow_notch_band().unwrap();
            for message in sent(&mut fixture) {
                if let ClientToServerMsg::TopRowCutout { columns } = message {
                    assert_eq!(columns, None);
                    reports += 1;
                }
            }
        }
        assert_eq!(reports, usize::from(features != 0));
    }
}

/// Any pane says that there are groups: the tab may show no bar. Without a known height the band has
/// two whole rows.
#[test]
fn a_tall_band_has_a_row_more_while_the_session_shows_groups() {
    let mut fixture = Fixture::open(caps::PANE_GRIDS | caps::TALL_TABS, TextScale::COMPACT);
    let cell = fixture.app.cache.metrics().height;
    for groups in [false, true, false] {
        let grids = fixture.app.state.pane_grids.as_mut().unwrap();
        grids.panes.last_mut().unwrap().tab_groups = groups;
        let band = fixture.app.tall_band(None, 2560);
        assert_eq!(band.group_row, groups);
        let rows = 2 + u32::from(groups);
        assert_eq!(band.height(cell), rows * cell);
        assert_eq!((band.rows(cell), band.row_pitch(cell)), (rows, cell));
        let known = fixture.app.tall_band(Some(3 * cell), 2560);
        assert!(known.rows(cell) > rows);
    }
}

/// Before a fullscreen window knows its output, it cannot say that it has no notch.
#[test]
fn a_window_that_may_have_a_notch_does_not_report_that_it_has_none() {
    for (enabled, fullscreen, output, undecided) in [
        (true, true, false, true),
        (true, true, true, false),
        (true, false, false, false),
        (false, true, false, false),
    ] {
        assert_eq!(
            notch::undecided(enabled, fullscreen, output),
            undecided,
            "{enabled} {fullscreen} {output}"
        );
    }
}

#[test]
fn ctrl_wheel_steps_the_focused_panes_text_even_over_another_pane() {
    for (mut fixture, larger, smaller) in [
        (
            Fixture::scaled(150),
            PaneTextSize::Larger,
            PaneTextSize::Smaller,
        ),
        (Fixture::new(), PaneTextSize::Normal, PaneTextSize::Compact),
    ] {
        let zoom = fixture.app.zoom;
        fixture.app.modifiers = ModifiersState::CONTROL;
        // Only the right pane is focused and changeable. Point at the left one.
        point_at(&mut fixture.app, 2, 2);
        assert!(matches!(
            fixture.peer.receive(),
            ClientToServerMsg::PaneMouse(_)
        ));
        wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, 2.0));
        wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, -1.0));
        assert_eq!(
            sent(&mut fixture),
            [larger, larger, smaller].map(ClientToServerMsg::PaneTextSize)
        );
        assert_eq!(fixture.app.zoom, zoom);
    }
}

#[test]
fn ctrl_wheel_does_nothing_when_the_focused_pane_cannot_scale() {
    let mut fixture = Fixture::scaled(150);
    let zoom = fixture.app.zoom;
    fixture.app.modifiers = ModifiersState::CONTROL;
    fixture.cover_first_row();
    fixture.geometry.panes.last_mut().unwrap().flags |= PANE_FOCUSED;
    fixture.frame();
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, 1.0));
    // Without pane grids a forwarded Ctrl+wheel would still resize the layout.
    fixture.app.state = TerminalState::new(6, 20);
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, -1.0));
    assert!(sent(&mut fixture).is_empty());
    assert_eq!(fixture.app.zoom, zoom);
}

#[test]
fn ctrl_wheel_keeps_fractional_steps_separate_from_scrolling() {
    let mut fixture = Fixture::scaled(150);
    let half = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(
        0.0,
        f64::from(fixture.app.cache.metrics().height) / 2.0,
    ));
    wheel(&mut fixture.app, half);
    fixture
        .app
        .event(
            WindowEvent::ModifiersChanged(ModifiersState::CONTROL.into()),
            || panic!(),
        )
        .unwrap();
    wheel(&mut fixture.app, half);
    assert!(matches!(
        sent(&mut fixture).as_slice(),
        [ClientToServerMsg::ModifiersHeld { .. }]
    ));
    wheel(&mut fixture.app, half);
    assert_eq!(
        sent(&mut fixture),
        [ClientToServerMsg::PaneTextSize(PaneTextSize::Larger)]
    );
}

/// Scroll a trackpad by this many cells. Up is positive.
fn trackpad(fixture: &mut Fixture, cells: f64) {
    let height = f64::from(fixture.app.cache.metrics().height);
    let by = winit::dpi::PhysicalPosition::new(0.0, cells * height);
    wheel(&mut fixture.app, MouseScrollDelta::PixelDelta(by));
}

/// The direction and the line count of each wheel event that the session got.
fn wheel_events(fixture: &mut Fixture) -> Vec<(i32, u8)> {
    sent(fixture)
        .iter()
        .filter_map(|message| match message {
            ClientToServerMsg::PaneMouse(mouse) => Some(mouse.event),
            _ => None,
        })
        .filter(|event| event.wheel_up || event.wheel_down)
        .map(|event| (if event.wheel_up { 1 } else { -1 }, event.wheel_lines))
        .collect()
}

#[test]
fn a_trackpad_scroll_sends_the_lines_it_moved() {
    let mut fixture = Fixture::new();
    point_at(&mut fixture.app, 2, 2);
    for (cells, event) in [
        (5.0, Some((1, 5))),
        (0.5, None),
        (0.5, Some((1, 1))),
        (2.25, Some((1, 2))),
        (2.25, Some((1, 2))),
        (1.5, Some((1, 2))),
        // The fraction goes against the other direction.
        (0.5, None),
        (-1.0, None),
        (-1.0, Some((-1, 1))),
        (-0.5, Some((-1, 1))),
        // What is over the limit does not come later.
        (-50.0, Some((-1, 20))),
        (0.0, None),
    ] {
        trackpad(&mut fixture, cells);
        let events = wheel_events(&mut fixture);
        assert_eq!(events, Vec::from_iter(event), "{cells}");
    }
}

#[test]
fn only_a_plain_vertical_trackpad_scroll_has_a_line_count() {
    let mut fixture = Fixture::new();
    point_at(&mut fixture.app, 2, 2);
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, 2.0));
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, -1.0));
    assert_eq!(wheel_events(&mut fixture), [(1, 0), (1, 0), (-1, 0)]);
    for held in [
        ModifiersState::ALT,
        ModifiersState::ALT | ModifiersState::CONTROL,
    ] {
        fixture.app.modifiers = held;
        trackpad(&mut fixture, 2.0);
        assert_eq!(wheel_events(&mut fixture), [(1, 0), (1, 0)]);
    }
    fixture.app.modifiers = ModifiersState::SHIFT;
    trackpad(&mut fixture, 2.0);
    assert_eq!(wheel_events(&mut fixture), [(1, 2)]);
    fixture.app.modifiers = ModifiersState::empty();
    let width = f64::from(fixture.app.cache.metrics().width);
    let by = winit::dpi::PhysicalPosition::new(-2.0 * width, 0.0);
    wheel(&mut fixture.app, MouseScrollDelta::PixelDelta(by));
    let messages = sent(&mut fixture);
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|message| matches!(
        message,
        ClientToServerMsg::PaneMouse(mouse)
            if mouse.event.wheel_left && mouse.event.wheel_lines == 0
    )));
}

#[test]
fn an_older_server_gets_a_wheel_event_for_every_three_lines() {
    let mut fixture = Fixture::without_wheel_lines();
    point_at(&mut fixture.app, 2, 2);
    for (cells, direction, count) in [
        (1.0, 0, 0),
        (1.5, 0, 0),
        (0.5, 1, 1),
        (7.0, 1, 2),
        // One line is left. It goes against the other direction.
        (-3.0, 0, 0),
        (-1.0, -1, 1),
        (20.0, 1, 6),
        (1.0, 1, 1),
    ] {
        trackpad(&mut fixture, cells);
        let events = wheel_events(&mut fixture);
        assert_eq!(events, vec![(direction, 0); count], "{cells}");
    }

    // Lines that are left are no steps of a text size or to a prompt.
    trackpad(&mut fixture, 2.0);
    fixture.app.modifiers = ModifiersState::ALT;
    trackpad(&mut fixture, 1.0);
    assert_eq!(wheel_events(&mut fixture), [(1, 0)]);
    fixture.app.modifiers = ModifiersState::CONTROL;
    trackpad(&mut fixture, 1.0);
    assert_eq!(
        sent(&mut fixture),
        [ClientToServerMsg::PaneTextSize(PaneTextSize::Normal)]
    );
    fixture.app.modifiers = ModifiersState::empty();
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, 1.0));
    assert_eq!(wheel_events(&mut fixture), [(1, 0)]);
}

/// Less than a line can be left, or up to two lines and a fraction for an older server.
#[test]
fn what_is_left_of_a_scroll_never_moves_another_pane() {
    let device_id = winit::event::DeviceId::dummy();
    let event = |event: WindowEvent| {
        move |fixture: &mut Fixture| {
            let event = event.clone();
            fixture.app.event(event, || panic!()).unwrap();
        }
    };
    type Change = Box<dyn Fn(&mut Fixture)>;
    let changes: [(&str, bool, Change); 7] = [
        ("nothing", true, Box::new(|_| {})),
        (
            "a move in the pane",
            true,
            Box::new(|fixture| point_at(&mut fixture.app, 3, 4)),
        ),
        (
            "a new size",
            true,
            Box::new(|fixture| {
                fixture.move_split_right(1);
                fixture.fill(0);
                fixture.frame();
            }),
        ),
        (
            "another pane and back",
            false,
            Box::new(|fixture| {
                point_at(&mut fixture.app, 2, 14);
                point_at(&mut fixture.app, 2, 2);
            }),
        ),
        (
            "another tab under the pointer",
            false,
            Box::new(|fixture| {
                fixture.grids.panes[0].token = 99;
                fixture.frame();
            }),
        ),
        (
            "the pointer leaves",
            false,
            Box::new(event(WindowEvent::CursorLeft { device_id })),
        ),
        (
            "the focus goes",
            false,
            Box::new(event(WindowEvent::Focused(false))),
        ),
    ];
    for (name, kept, change) in &changes {
        for (mut fixture, cells) in [
            (Fixture::new(), 0.75),
            (Fixture::without_wheel_lines(), 2.75),
        ] {
            fixture.app.focused = true;
            point_at(&mut fixture.app, 2, 2);
            trackpad(&mut fixture, cells);
            assert_eq!(wheel_events(&mut fixture), [], "{name}");
            change(&mut fixture);
            trackpad(&mut fixture, cells);
            let moved = !wheel_events(&mut fixture).is_empty();
            assert_eq!(moved, *kept, "{name}, {cells}");
        }
    }
}

#[test]
fn ctrl_wheel_preserves_horizontal_scrolling_and_alt_prompt_navigation() {
    let mut fixture = Fixture::scaled(150);
    fixture.app.modifiers = ModifiersState::CONTROL;
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(-1.0, 1.0));
    fixture.app.modifiers |= ModifiersState::ALT;
    wheel(&mut fixture.app, MouseScrollDelta::LineDelta(0.0, -1.0));
    assert!(matches!(
        sent(&mut fixture).as_slice(),
        [
            ClientToServerMsg::PaneTextSize(PaneTextSize::Larger),
            ClientToServerMsg::PaneMouse(horizontal),
            ClientToServerMsg::PaneMouse(prompt),
        ] if horizontal.event.wheel_left && prompt.event.alt && prompt.event.wheel_down
    ));
}

#[test]
fn pane_text_chord_steps_with_a_server_that_knows_every_size() {
    let control = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
    let mut fixture = Fixture::scaled(150);
    let zoom = fixture.app.zoom;
    for (key, choice) in [
        ("_", PaneTextSize::Smaller),
        ("+", PaneTextSize::Larger),
        (")", PaneTextSize::Reset),
    ] {
        fixture
            .app
            .key_pressed(&press(key, control), false)
            .unwrap();
        assert_eq!(
            fixture.peer.receive(),
            ClientToServerMsg::PaneTextSize(choice)
        );
    }
    assert_eq!(fixture.app.zoom, zoom);
}

#[test]
fn pane_text_sizes_scale_with_the_windows_zoom() {
    let mut fixture = Fixture::scaled(200);
    let settings = fixture.app.settings.clone();
    for zoom in [0.5, 1.0, 1.1, 2.0] {
        fixture.app.change_scale(zoom, 1.0).unwrap();
        for text in TextScale::all() {
            let raster = |text| super::super::pane_raster_size(&settings, text, zoom, 1.0);
            let ratio = raster(text) / raster(TextScale::NORMAL);
            assert!((ratio - text.factor()).abs() < 1e-5);
        }
        let metrics = fixture.app.measured_metrics();
        // Whole pixels round, by no more than one for each normal cell that fits.
        let double = metrics.cell(TextScale::from_percent(200).unwrap());
        assert!(double.0.abs_diff(metrics.normal.0 * 2) <= 1);
        assert!(double.1.abs_diff(metrics.normal.1 * 2) <= 2);
        let cells: Vec<_> = TextScale::all().map(|text| metrics.cell(text)).collect();
        assert!(cells.is_sorted_by_key(|cell| cell.0) && cells.is_sorted_by_key(|cell| cell.1));

        fixture.grids.metrics = PaneMetrics {
            epoch: fixture.seq,
            revision: fixture.grids.metrics.revision + 1,
            ..metrics
        };
        fixture.fill(0);
        fixture.frame();
        assert_eq!(fixture.app.state.pane_surfaces()[0].scale(), fixture.scale);
        let areas =
            fixture
                .app
                .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
        assert_eq!(areas.len(), 1);
    }
}

#[test]
fn label_sizes_follow_the_text_size_of_their_pane() {
    let mut fixture = Fixture::scaled(200);
    fixture.app.settings.button_font_size = Some(9.0);
    fixture.app.change_scale(1.5, 1.0).unwrap();
    for text in TextScale::all() {
        let options = fixture.app.pane_font_options(text);
        let expected = points_to_pixels(9.0) * 1.5 * text.factor();
        for font in [&options.buttons, &options.titles] {
            assert_eq!(font.as_ref().unwrap().size, Some(expected));
        }
    }
}

#[test]
fn panes_at_two_text_sizes_draw_from_their_own_glyphs() {
    let mut fixture = Fixture::scaled(200);
    let small = TextScale::from_percent(50).unwrap();
    let metrics = fixture.grids.metrics;
    let size = metrics.capacity(&fixture.geometry.panes[0], small).unwrap();
    fixture.grids.panes[0] = PaneGrid {
        token: 6,
        scale: small,
        size,
        cells: vec![
            WireCell {
                ch: 'M' as u32,
                ..WireCell::BLANK
            };
            usize::from(size.0) * usize::from(size.1)
        ],
        ..Default::default()
    };
    fixture.frame();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    let pass = fixture
        .app
        .pane_pass(&areas, (900, 600), (0, 0), None)
        .unwrap();
    assert_eq!((pass.layers.len(), pass.atlases.len()), (2, 2));
    assert_ne!(pass.layers[0].atlas, pass.layers[1].atlas);
    // Each layer has as many rows as its own cells give it.
    let rows: Vec<_> = pass.layers.iter().map(|layer| layer.rows.len()).collect();
    assert_eq!(rows, [usize::from(size.1), fixture.size().1]);

    // A jump from the 200% pane to the 50% pane spans both grid origins.
    fixture.app.connection_geometry.received_frame = true;
    let now = Instant::now();
    assert!(!fixture.app.sample_cursor_trail(now, None));
    fixture.grids.panes[PANE].cursor = None;
    fixture.grids.panes[0].cursor = Some(CursorState {
        visible: true,
        ..Default::default()
    });
    fixture.frame();
    assert!(fixture.app.sample_cursor_trail(now, None));
    let split = (10 * fixture.app.cache.metrics().width) as f32;
    let vertices = &fixture.app.trail_mesh.vertices;
    assert!(vertices.iter().any(|v| v.x == 0.0));
    assert!(vertices.iter().any(|v| v.x > split));

    // The glyphs of a size nobody shows any more go away.
    fixture.grids.panes[0] = PaneGrid {
        token: 6,
        ..Default::default()
    };
    fixture.frame();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    let pass = fixture
        .app
        .pane_pass(&areas, (900, 600), (0, 0), None)
        .unwrap();
    assert_eq!((pass.layers.len(), pass.atlases.len()), (1, 1));
}

/// A floating pane's cells cover those of the tiled pane under it, and the keys are about it.
#[test]
fn a_floating_pane_at_its_own_text_size_covers_a_scaled_pane_under_it() {
    let mut fixture = Fixture::scaled(200);
    let under = &mut fixture.geometry.panes[0];
    under.cols = 20;
    under.flags = PANE_UNDER_FLOATING;
    let small = TextScale::from_percent(50).unwrap();
    let size = fixture.grids.metrics.capacity(under, small).unwrap();
    fixture.grids.panes[0] = PaneGrid {
        token: 6,
        scale: small,
        changeable: true,
        size,
        cells: vec![WireCell::BLANK; usize::from(size.0) * usize::from(size.1)],
        ..Default::default()
    };
    fixture.geometry.panes[PANE].flags = PANE_FOCUSED | PANE_FLOATING;
    fixture.frame();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    let pass = fixture
        .app
        .pane_pass(&areas, (900, 600), (0, 0), None)
        .unwrap();
    let (width, height) = fixture.grids.metrics.normal;
    let (width, height) = (i32::from(width), i32::from(height));
    let regions = |layer: usize| -> Vec<_> {
        let regions = pass.layers[layer].regions.iter();
        regions
            .map(|r| (r.left, r.top, r.right, r.bottom))
            .collect()
    };
    // The frame of the floating pane is above the tiled one too.
    assert_eq!(regions(0), [(0, 0, 10 * width, 6 * height)]);
    assert_eq!(regions(1), [(11 * width, height, 19 * width, 5 * height)]);

    fixture.point_at_cell(0, 1);
    let floating = fixture.app.state.pane_surfaces()[1].id();
    assert_eq!(
        fixture.app.pointer_target(),
        PointerTarget::Pane(floating, 0, 1)
    );
    let keys = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
    fixture.app.key_pressed(&press("+", keys), false).unwrap();
    let larger = ClientToServerMsg::PaneTextSize(PaneTextSize::Larger);
    assert!(sent(&mut fixture).contains(&larger));
    assert_eq!(fixture.app.zoom, 1.0);
}

#[test]
fn pane_text_step_keeps_the_selected_text_for_copy() {
    let mut fixture = Fixture::scaled(125);
    let (cols, rows) = fixture.size();
    fixture.select((rows - 1, cols - 5), (rows - 1, cols + 6));
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));
    fixture.scale = TextScale::from_percent(150).unwrap();
    fixture.fill(0);
    fixture.frame();
    assert_eq!(fixture.app.state.pane_surfaces()[0].scale(), fixture.scale);
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cab界"));
    // The text alone is kept: nothing is highlighted in the new cells.
    assert!(fixture.app.selection.range().is_none());
}

#[test]
fn glyphs_go_with_the_last_pane_that_shows_them() {
    let mut fixture = Fixture::scaled(200);
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    assert_eq!((areas.len(), fixture.app.pane_glyph_sizes()), (1, 1));
    fixture.end_grid();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    assert_eq!((areas.len(), fixture.app.pane_glyph_sizes()), (0, 0));
    assert_eq!(fixture.app.pane_glyphs_retry_at(), None);
}

/// Two panes at two text sizes. The second has the fixture's selection, and the glyphs of the
/// first one's size do not have the cells the window measured. Returns that size and the id of
/// the second pane's surface.
fn one_unusable_text_size() -> (Fixture, TextScale, u64) {
    let mut fixture = Fixture::scaled(200);
    let id = fixture.surface();
    let small = TextScale::from_percent(50).unwrap();
    let (width, height) = fixture.app.measured_metrics().cell(small);
    fixture.app.mismeasure_pane_text(small, (width, height + 1));
    let metrics = PaneMetrics {
        epoch: fixture.seq,
        revision: fixture.grids.metrics.revision + 1,
        ..fixture.app.measured_metrics()
    };
    let size = metrics.capacity(&fixture.geometry.panes[0], small).unwrap();
    fixture.grids.panes[0] = PaneGrid {
        token: 6,
        scale: small,
        size,
        cells: vec![
            WireCell {
                ch: 'M' as u32,
                ..WireCell::BLANK
            };
            usize::from(size.0) * usize::from(size.1)
        ],
        ..Default::default()
    };
    fixture.measure_again();
    assert_eq!(fixture.app.state.pane_surfaces().len(), 2);
    fixture.select((0, 0), (0, 1));
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cc"));
    (fixture, small, id)
}

#[test]
fn unusable_glyphs_at_one_text_size_leave_the_other_panes_alone() {
    let (mut fixture, _, id) = one_unusable_text_size();
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    assert_eq!(fixture.surface(), id);
    assert_eq!(areas.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [id]);
    let pass = fixture
        .app
        .pane_pass(&areas, (900, 600), (0, 0), None)
        .unwrap();
    assert_eq!((pass.layers.len(), pass.atlases.len()), (1, 1));
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cc"));
    // The selection is still the surface's own, so it can be extended and is highlighted.
    assert_eq!(fixture.app.selection.text(fixture.app.state.screen()), None);
}

/// An app fills its whole pane, so all of a selection in the pane's own cells is behind it.
#[cfg(target_os = "linux")]
#[test]
fn a_selection_behind_an_app_is_forgotten() {
    let (mut fixture, ..) = one_unusable_text_size();
    fixture.app.drop_pane_selection(&[0]);
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cc"));
    fixture.app.drop_pane_selection(&[0, PANE]);
    assert_eq!(fixture.app.selected_text(), None);
    assert!(!fixture.app.has_local_selection());
}

#[test]
fn a_text_size_without_usable_glyphs_is_reported_as_normal_text() {
    let (mut fixture, small, id) = one_unusable_text_size();
    sent(&mut fixture);
    fixture.app.sync_pane_metrics().unwrap();
    assert_eq!(fixture.surface(), id);
    let sent_messages = sent(&mut fixture);
    let [ClientToServerMsg::PaneMetrics(reported)] = sent_messages[..] else {
        panic!("{sent_messages:?}")
    };
    let before = fixture.grids.metrics;
    assert_eq!(reported.cell(small), reported.normal);
    assert_eq!(reported.density(small), None);
    for scale in TextScale::all().filter(|scale| *scale != small) {
        assert_eq!(reported.cell(scale), before.cell(scale));
    }
    fixture.app.sync_pane_metrics().unwrap();
    assert_eq!(sent(&mut fixture), []);

    // The server answers with a pane that has no grid, and input goes to the frame's cells.
    fixture.grids.metrics = reported;
    fixture.grids.panes[0] = fixture.grids.panes[0].token_only();
    fixture.frame();
    fixture.app.sync_pane_metrics().unwrap();
    assert_eq!(fixture.surface(), id);
    assert_eq!(fixture.app.selected_text().as_deref(), Some("cc"));
    assert_eq!(sent(&mut fixture), []);
    point_at(&mut fixture.app, 2, 4);
    assert_eq!(fixture.app.pointer_target(), PointerTarget::Base(2, 4));
    left_button(&mut fixture.app, ElementState::Pressed);
    left_button(&mut fixture.app, ElementState::Released);
    let pointers = sent(&mut fixture);
    assert!(!pointers.is_empty());
    for message in pointers {
        let ClientToServerMsg::PaneMouse(pointer) = message else {
            panic!("{message:?}")
        };
        assert_eq!(pointer.token, 6);
        assert_eq!(
            fixture.grids.local(&fixture.geometry, pointer),
            Some(None),
            "the frame's own cells"
        );
    }

    // Other measurements give the size another try.
    fixture.app.change_scale(1.5, 1.0).unwrap();
    let again = fixture.app.measured_metrics();
    assert!(again.cell(small).1 < again.normal.1);
}

/// A session with pane titles, whose first pane has the title `t…` over its top row.
fn titled() -> Fixture {
    let mut fixture = Fixture::open(caps::PANE_GRIDS | caps::PANE_TITLES, TextScale::COMPACT);
    fixture.end_grid();
    fixture.titles = Some(title_rows(&fixture, 't'));
    fixture.frame();
    fixture
}

fn title_rows(fixture: &Fixture, letter: char) -> TitleRows {
    let metrics = &fixture.grids.metrics;
    let density = CellDensity {
        normal: metrics.normal,
        cell: metrics.cell(TextScale::COMPACT),
    };
    let (_, width) = density.title_columns(10).unwrap();
    let cell = WireCell {
        ch: letter as u32,
        ..WireCell::BLANK
    };
    TitleRows {
        scale: TextScale::COMPACT,
        normal: density.normal,
        cell: density.cell,
        rows: vec![TitleRow {
            pane: 0,
            x: 0,
            y: 0,
            cols: 10,
            width,
            cells: vec![cell; width.into()],
            clusters: Default::default(),
        }],
    }
}

fn shown_title(fixture: &Fixture) -> Option<char> {
    let [surface] = fixture.app.state.title_surfaces() else {
        assert!(fixture.app.state.title_surfaces().is_empty());
        return None;
    };
    Some(surface.state().screen().cell(0, 0).character())
}

#[test]
fn pane_title_is_drawn_centred_from_its_own_cells() {
    let mut fixture = titled();
    assert_eq!(shown_title(&fixture), Some('t'));
    // The first refresh makes the glyphs.
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    assert_eq!(areas.len(), 1);
    let origin = fixture.app.content_origin((0, 0));
    let pass = fixture
        .app
        .pane_pass(&areas, (900, 600), origin, None)
        .unwrap();
    let bar = pass.layers[0].bar.as_ref().unwrap();
    let [part] = &bar.parts[..] else {
        panic!("one row")
    };
    let cell = i32::from(fixture.grids.metrics.normal.1);
    let above = part.first - origin.1;
    let below = cell - above - part.pitch as i32;
    assert!((above - below).abs() <= 1, "{above} {below}");

    // The title takes no pointer of its own, and its pane the rest.
    point_at(&mut fixture.app, 0, 4);
    assert_eq!(fixture.app.pointer_target(), PointerTarget::Padding);
    point_at(&mut fixture.app, 1, 4);
    assert_eq!(fixture.app.pointer_target(), PointerTarget::Base(1, 4));

    // A press there still reaches the session, for the pin and for moving a floating pane.
    sent(&mut fixture);
    point_at(&mut fixture.app, 0, 4);
    left_button(&mut fixture.app, ElementState::Pressed);
    let press = sent(&mut fixture).into_iter().find_map(|message| {
        let ClientToServerMsg::PaneMouse(mouse) = message else {
            return None;
        };
        mouse.event.left.then_some(mouse.event.position)
    });
    assert_eq!(press, Some(Position::new(0, 4)));
    left_button(&mut fixture.app, ElementState::Released);

    // The frame's text under it is not what the window shows, so none of it is selected.
    fixture.app.modifiers = ModifiersState::SHIFT;
    left_button(&mut fixture.app, ElementState::Pressed);
    point_at(&mut fixture.app, 0, 8);
    left_button(&mut fixture.app, ElementState::Released);
    assert_eq!(fixture.app.selected_text().as_deref(), None);
}

/// The lines of a title meet those of the frame beside it: same place, same thickness.
#[test]
fn pane_title_lines_continue_the_frames_borders() {
    for zoom in [1.0, 1.1, 1.3, 2.0] {
        let mut fixture = titled();
        fixture.app.change_scale(zoom, 1.0).unwrap();
        fixture.app.sync_pane_surfaces();
        fixture.measure_again();
        fixture.end_grid();
        let mut titles = title_rows(&fixture, 't');
        let row = &mut titles.rows[0];
        (row.x, row.y) = (2, 3);
        row.cells[1].ch = '─' as u32;
        row.cells[2].ch = '│' as u32;
        fixture.titles = Some(titles);
        fixture.frame();
        let areas =
            fixture
                .app
                .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
        let origin = (5, 7);
        let pass = fixture
            .app
            .pane_pass(&areas, (900, 600), origin, None)
            .unwrap();
        let normal = fixture.app.cache.metrics();
        let own = i32::from(fixture.grids.metrics.cell(TextScale::COMPACT).0);
        let layer = &pass.layers[0];
        assert_eq!(
            layer.bar.as_ref().unwrap().left,
            origin.0 + 2 * normal.width as i32
        );
        let [horizontal, vertical] = &layer.lines[..] else {
            panic!("two lines: {:?}", layer.lines)
        };
        let top = origin.1 + 3 * normal.height as i32;
        let stroke = normal.stroke;
        assert_eq!(
            (
                horizontal.x,
                horizontal.y,
                horizontal.width,
                horizontal.height
            ),
            (
                own,
                top + (normal.height as i32 - stroke as i32) / 2,
                own as u32,
                stroke
            ),
            "{zoom}"
        );
        assert_eq!(
            (vertical.y, vertical.width, vertical.height),
            (top, stroke, normal.height),
            "{zoom}"
        );
        // The glyphs leave their place free.
        let screen = fixture.app.state.title_surfaces()[0].state().screen();
        let text: String = (0..4)
            .map(|column| screen.cell(0, column).character())
            .collect();
        assert_eq!(text, "t  t");
    }
}

/// A title's last cell can go past the end of its pane. The button ends where the pane does.
#[test]
fn pane_title_button_has_its_right_edge_where_the_title_is_cut() {
    let dark = Some([60, 72, 84]);
    let mut cut = 0;
    for zoom in [1.0, 1.1, 1.3, 1.5, 2.0] {
        let mut fixture = titled();
        fixture.app.change_scale(zoom, 1.0).unwrap();
        fixture.app.sync_pane_surfaces();
        fixture.measure_again();
        fixture.end_grid();
        let mut titles = title_rows(&fixture, ' ');
        for cell in &mut titles.rows[0].cells {
            cell.bg = WireColor::Rgb(100, 120, 140).pack();
            cell.attrs |= ButtonCell::default().attrs();
        }
        let cells = i32::from(titles.rows[0].width * titles.cell.0);
        let end = i32::from(10 * titles.normal.0);
        cut += usize::from(cells > end);
        fixture.titles = Some(titles);
        fixture.frame();
        let areas =
            fixture
                .app
                .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
        let pass = fixture
            .app
            .pane_pass(&areas, (900, 600), (0, 0), None)
            .unwrap();
        let layer = &pass.layers[0];
        let part = &layer.bar.as_ref().unwrap().parts[0];
        let middle = i32::midpoint(part.span.start, part.span.end);
        assert_eq!(
            padding_painted(&layer.fill, end - 1, middle),
            dark,
            "{zoom}"
        );
        // The row paints over the fill.
        let within = middle - part.first + part.crop as i32;
        let row = padding_painted(&layer.rows[0].rects, end - 1, within);
        assert_eq!(row, dark, "{zoom}");
    }
    assert!(cut > 0, "no zoom cuts the last cell");
}

/// A title's label ends where the pane does too, instead of losing a part of its last letter.
#[test]
fn pane_title_label_fits_where_the_title_is_cut() {
    for depth in [None, Some(ButtonDepth::Lines(false))] {
        let mut cut = 0;
        for (zoom, scale) in [(1.0, 1.0), (2.1, 1.0), (2.9, 1.0), (1.4, 2.0)] {
            let mut fixture = titled();
            fixture.app.settings.title_font_size = Some(14.0);
            fixture.app.settings.button_depth = depth;
            fixture.app.change_scale(zoom, scale).unwrap();
            fixture.app.sync_pane_surfaces();
            fixture.measure_again();
            fixture.end_grid();
            let mut titles = title_rows(&fixture, 'm');
            let cell = i32::from(titles.cell.0);
            let end = i32::from(10 * titles.normal.0);
            // A blank, letters up to the last whole cell, and the blank that is cut.
            let whole = (end / cell) as usize;
            for (col, cell) in titles.rows[0].cells.iter_mut().enumerate() {
                if col == 0 || col >= whole {
                    cell.ch = ' ' as u32;
                }
                cell.bg = WireColor::Rgb(100, 120, 140).pack();
                cell.attrs |= ButtonCell::default().attrs();
            }
            cut += usize::from(i32::from(titles.rows[0].width) * cell > end);
            fixture.titles = Some(titles);
            fixture.frame();
            let areas =
                fixture
                    .app
                    .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
            let pass = fixture
                .app
                .pane_pass(&areas, (900, 600), (0, 0), None)
                .unwrap();
            let glyphs = &pass.layers[0].rows[0].glyphs;
            assert_eq!(glyphs.len(), whole - 1, "{zoom} {scale}");
            let last = glyphs.last().unwrap();
            let right = last.x + last.entry.width as i32;
            assert!(right <= end, "{zoom} {scale}: {right} > {end}");
            // The letters are placed at parts of a pixel, which can add one to their width.
            let widest = glyphs.iter().map(|glyph| glyph.entry.width).max();
            assert!(
                widest.unwrap() <= last.entry.width + 1,
                "{zoom} {scale}: {glyphs:?}"
            );
        }
        assert!(cut > 0, "no zoom cuts the last cell");
    }
}

#[test]
fn pane_title_leaves_room_for_what_is_painted_over_its_pane() {
    let mut fixture = titled();
    let rect = PaneRect {
        x: 4,
        cols: 2,
        rows: 2,
        ..Default::default()
    };
    for flags in [PANE_POPUP, 0] {
        fixture.geometry.panes.truncate(2);
        fixture.geometry.panes.push(PaneRect { flags, ..rect });
        fixture.grids.panes.truncate(2);
        fixture.grids.panes.push(PaneGrid {
            token: if flags == 0 { 8 } else { 0 },
            ..Default::default()
        });
        fixture.frame();
        for (col, target) in [
            (3, PointerTarget::Padding),
            (4, PointerTarget::Base(0, 4)),
            (5, PointerTarget::Base(0, 5)),
            (6, PointerTarget::Padding),
        ] {
            point_at(&mut fixture.app, 0, col);
            assert_eq!(fixture.app.pointer_target(), target, "{flags} {col}");
        }
    }
}

#[test]
fn pane_title_stays_until_a_frame_replaces_or_drops_it() {
    let mut fixture = titled();
    let id = fixture.app.state.title_surfaces()[0].id();
    fixture.frame();
    assert_eq!(shown_title(&fixture), Some('t'));
    let mut same = title_rows(&fixture, 't');
    same.rows[0] = same.rows[0].unchanged();
    fixture.titles = Some(same);
    fixture.frame();
    assert_eq!(shown_title(&fixture), Some('t'));
    fixture.titles = Some(title_rows(&fixture, 'u'));
    fixture.frame();
    assert_eq!(shown_title(&fixture), Some('u'));
    assert_eq!(fixture.app.state.title_surfaces()[0].id(), id);

    // The window's cells have another size: the frame's title shows until the server follows.
    fixture.app.change_scale(2.0, 1.0).unwrap();
    fixture.app.sync_pane_surfaces();
    assert_eq!(shown_title(&fixture), None);
    fixture.measure_again();
    fixture.titles = Some(title_rows(&fixture, 'v'));
    fixture.frame();
    assert_eq!(shown_title(&fixture), Some('v'));

    let mut none = title_rows(&fixture, 'v');
    none.rows.clear();
    fixture.titles = Some(none);
    fixture.frame();
    assert_eq!(shown_title(&fixture), None);
    let areas = fixture
        .app
        .refresh_pane_surfaces(None, (900, 600), (0, 0), None, Instant::now());
    assert!(areas.iter().all(|(id, ..)| fixture
        .app
        .state
        .pane_surfaces()
        .iter()
        .any(|surface| surface.id() == *id)));
}

#[test]
fn pane_titles_that_were_not_negotiated_end_the_session() {
    let fixture = Fixture::new();
    let mut frame = {
        let mut builder = FrameBuilder::new(20, 6, 2);
        builder.push_geometry(&fixture.geometry);
        builder.finish()
    };
    assert!(title_rows(&fixture, 't').append(&mut frame));
    let mut fixture = fixture;
    let applied = fixture
        .app
        .selection
        .apply_frame(&mut fixture.app.state, &frame);
    assert!(applied.is_err());
}

#[test]
fn an_input_ack_needs_the_agreement_and_changes_no_cells() {
    for negotiated in [false, true] {
        let features = if negotiated { caps::INPUT_ACKS } else { 0 };
        let mut fixture = Fixture::open(caps::PANE_GRIDS | features, TextScale::COMPACT);
        let shown = |fixture: &Fixture| {
            let screen = fixture.app.state.screen();
            let cells = (0..6).flat_map(|row| (0..20).map(move |col| (row, col)));
            cells
                .map(|(row, col)| screen.cell(row, col).character())
                .collect::<String>()
        };
        let before = shown(&fixture);
        let mut builder = FrameBuilder::new(20, 6, fixture.seq + 1);
        builder.push_input_ack(3);
        let applied = fixture
            .app
            .selection
            .apply_frame(&mut fixture.app.state, &builder.finish());
        assert_eq!(applied.is_ok(), negotiated);
        assert_eq!(
            applied.ok().and_then(|applied| applied.input_ack),
            negotiated.then_some(3)
        );
        assert_eq!(shown(&fixture), before);
    }
}

#[test]
fn unchanged_font_reload_keeps_warmed_main_and_scaled_glyphs() {
    let mut fixture = Fixture::scaled(200);
    let app = &mut fixture.app;
    app.prepare_pane_glyphs();
    assert_eq!(app.pane_glyph_sizes(), 1);
    app.cache
        .glyph(crate::text::font::FaceStyle::Regular, 'x', 1);
    assert!(app.cache.entries() > 0);
    let stamp = app.cache.atlases().mask.stamp();
    let config = Config {
        terminal: app.settings.clone(),
        ..Default::default()
    };
    app.apply_reload(config, Options::default(), FontRefresh::Skipped)
        .unwrap();
    assert_eq!(app.cache.atlases().mask.stamp(), stamp);
    assert_eq!(app.pane_glyph_sizes(), 1);
}
