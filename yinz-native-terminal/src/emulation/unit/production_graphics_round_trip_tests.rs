//! Production graphics round trips: real pty bytes (Kitty APCs, Sixel DCS, text) go through the
//! server's `Grid`, an `Output` composed like a tab and the screen (floating panes, popups,
//! visible panes, geometry, presentations), `Output::serialize_native`, and this crate's live
//! `TerminalState` and scene image quads. Nothing builds wire records by hand, and every frame
//! goes through the reader's validation, so a frame the consumer rejects fails the test.
use crate::emulation::terminal::TerminalState;
use crate::render::scene::{images_of, ImageKey, ImageQuad};
use crate::text::font::CellMetrics;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use yinz_runtime::native_media::{self, MediaBudget, MediaRoot, Probe};
use yinz_terminal::output::{
    CharacterChunk, FloatingPanesStack, HostKittyState, NativePaneScroll, NativeRenderState,
    Output, Presentation,
};
use yinz_terminal::panes::kitty_graphics::{InterceptorResult, KittyApcInterceptor};
use yinz_terminal::panes::sixel::SixelImageStore;
use yinz_terminal::panes::{kitty_graphics::KittyImageStore, Grid, LinkHandler, PaneId};
use yinz_terminal::panes::{TerminalCharacter, PLACEHOLDER};
use yinz_terminal::ui::damage::CellRect;
use yinz_terminal::ClientId;
use yinz_types::data::PaletteColor;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::{Dimension, PaneGeom, Size, SizeInPixels};
use yinz_types::render_negotiation::{self as caps, Agreement, Offer};
use yinz_types::structured_render::{
    GeometryRecord, GraphicsMedium, GraphicsRecord, PaneRect, PANE_FLOATING, PANE_FRAMED,
    PANE_SELECTABLE,
};
use yinz_types::style::{Palette, Style};

/// The session cell size, which the consumer shares unless a case says otherwise.
const CELL: SizeInPixels = SizeInPixels {
    width: 10,
    height: 20,
};
const TAB: Size = Size { cols: 40, rows: 10 };

fn metrics(width: u32, height: u32) -> CellMetrics {
    CellMetrics {
        width,
        height,
        baseline: 0,
        underline_top: 0,
        strikeout_top: 0,
        stroke: 1,
    }
}

fn rect(x: usize, y: usize, cols: usize, rows: usize) -> CellRect {
    CellRect { x, y, cols, rows }
}

/// A pixel rectangle as (left, top, right, bottom).
type Pixels = (i64, i64, i64, i64);

fn pixels_of(cells: CellRect, metrics: CellMetrics) -> Pixels {
    let (w, h) = (i64::from(metrics.width), i64::from(metrics.height));
    (
        cells.x as i64 * w,
        cells.y as i64 * h,
        (cells.x + cells.cols) as i64 * w,
        (cells.y + cells.rows) as i64 * h,
    )
}

fn quad_pixels(quad: &ImageQuad) -> Pixels {
    (
        i64::from(quad.x),
        i64::from(quad.y),
        i64::from(quad.x) + i64::from(quad.width),
        i64::from(quad.y) + i64::from(quad.height),
    )
}

fn overlaps(a: Pixels, b: Pixels) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// The painted pixels of a quad, in absolute consumer pixels.
fn painted(quad: &ImageQuad) -> impl Iterator<Item = (i64, i64)> + '_ {
    let stride = quad.image.width as usize;
    (0..quad.height).flat_map(move |dy| {
        (0..quad.width).filter_map(move |dx| {
            let sx = (quad.source_x + dx) as usize;
            let sy = (quad.source_y + dy) as usize;
            let alpha = quad.image.pixels.get((sy * stride + sx) * 4 + 3)?;
            (*alpha != 0).then_some((
                i64::from(quad.x) + i64::from(dx),
                i64::from(quad.y) + i64::from(dy),
            ))
        })
    })
}

fn kitty_apc(control: &str, payload: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    // Chunked as the protocol asks for payloads over 4096 bytes of base64.
    let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(4096).collect();
    let mut out = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        out.extend_from_slice(b"\x1b_G");
        if index == 0 {
            out.extend_from_slice(control.as_bytes());
            out.push(b',');
        }
        out.extend_from_slice(if index + 1 == chunks.len() {
            b"m=0;"
        } else {
            b"m=1;"
        });
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    if chunks.is_empty() {
        out.extend_from_slice(b"\x1b_G");
        out.extend_from_slice(control.as_bytes());
        out.extend_from_slice(b";\x1b\\");
    }
    out
}

fn rgb(width: usize, height: usize, value: u8) -> Vec<u8> {
    vec![value; width * height * 3]
}

/// A Sixel of `width` x `6 * bands` pixels in register 1's colour, on a transparent background
/// (P2=1), so pixels the server erases under text stay unpainted when a slice is re-sent.
fn sixel(width: usize, bands: usize, color: (u8, u8, u8)) -> Vec<u8> {
    let rows = vec![format!("!{width}~"); bands].join("-");
    format!(
        "\x1bP0;1q#1;2;{};{};{}#1{rows}\x1b\\",
        color.0, color.1, color.2
    )
    .into_bytes()
}

fn cup(row: usize, col: usize) -> Vec<u8> {
    format!("\x1b[{};{}H", row + 1, col + 1).into_bytes()
}

/// A Kitty placement's cell and source rect.
type Placement = ((usize, usize), (u32, u32, u32, u32));

struct Pane {
    id: PaneId,
    grid: Grid,
    /// A layout can expose a smaller content area than the grid that produced the chunks.
    geometry: Option<PaneRect>,
    rect: CellRect,
    shown: bool,
}

struct Float {
    rect: CellRect,
    /// Opacity below 100 composes the float translucently over the panes beneath it.
    opacity: u8,
}

/// A local attachment's proven shared-media directory: a private temporary directory, never
/// the system one live sessions use, kept until the scene drops the writer's staged files.
struct SharedMedia {
    dir: tempfile::TempDir,
    /// The server's pinned root, as the screen opens it for an offer with a proof.
    root: MediaRoot,
}

impl SharedMedia {
    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// Image files the writer staged here and has not yet removed.
    fn staged(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(native_media::IMAGE_PREFIX))
            .collect()
    }
}

struct Viewer {
    client: ClientId,
    agreement: Agreement,
    size: Size,
    presentation: Option<Presentation>,
    state: TerminalState,
    metrics: CellMetrics,
    media: Option<SharedMedia>,
}

impl Viewer {
    fn new(client: u32, size: Size, agreement: Agreement) -> Self {
        let mut state = TerminalState::new(size.rows, size.cols);
        state.set_cell_size(CELL.width as u32, CELL.height as u32);
        state.negotiate(agreement.clone(), None);
        Viewer {
            client: ClientId::new(client),
            agreement,
            size,
            presentation: None,
            state,
            metrics: metrics(CELL.width as u32, CELL.height as u32),
            media: None,
        }
    }

    /// A local viewer that proved a shared directory, negotiated as the production reader and
    /// screen do: the probe answered under the server's pinned root, the agreement accepted
    /// against the probe's expected token, and the reader reading beneath the probe's root.
    fn shared(client: u32, size: Size) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let probe = Probe::create(dir.path()).unwrap();
        let root = MediaRoot::open(dir.path()).unwrap();
        let response = root.answer(&probe.offer).unwrap();
        let mut offer = Offer::reader(Some(probe.offer.clone()));
        offer.features |= caps::SHARED_PARTS;
        let agreement = offer.select(Some(response)).unwrap();
        assert_eq!(
            agreement.media & (caps::SHARED | caps::CHUNKED),
            caps::SHARED | caps::CHUNKED
        );
        assert!(offer.accepts(&agreement, Some(&probe.expected)));
        let mut state = TerminalState::new(size.rows, size.cols);
        state.set_cell_size(CELL.width as u32, CELL.height as u32);
        state.negotiate(agreement.clone(), Some(Arc::new(probe.root.clone())));
        Viewer {
            client: ClientId::new(client),
            agreement,
            size,
            presentation: None,
            state,
            metrics: metrics(CELL.width as u32, CELL.height as u32),
            media: Some(SharedMedia { dir, root }),
        }
    }

    fn offset(&self) -> (usize, usize) {
        self.presentation.map_or((0, 0), |p| p.offset())
    }

    fn quads(&self) -> Vec<ImageQuad> {
        images_of(&self.state, self.metrics)
    }

    fn kitty_quads(&self) -> Vec<ImageQuad> {
        self.quads()
            .into_iter()
            .filter(|quad| matches!(quad.key, ImageKey::Kitty(_)))
            .collect()
    }

    fn sixel_quads(&self) -> Vec<ImageQuad> {
        self.quads()
            .into_iter()
            .filter(|quad| matches!(quad.key, ImageKey::Sixel(_)))
            .collect()
    }

    /// Tab cells as this viewer's pixels, after its presentation offset.
    fn pixels(&self, cells: CellRect) -> Pixels {
        let (dx, dy) = self.offset();
        pixels_of(
            rect(cells.x + dx, cells.y + dy, cells.cols, cells.rows),
            self.metrics,
        )
    }

    /// Placements as (cell, source) relative to the viewer's presentation, sorted.
    fn placements(&self) -> Vec<Placement> {
        let (dx, dy) = self.offset();
        let mut placements: Vec<_> = self
            .state
            .graphics()
            .placements()
            .map(|p| {
                (
                    (p.cell_x - dx, p.cell_y - dy),
                    (p.source_x, p.source_y, p.source_width, p.source_height),
                )
            })
            .collect();
        placements.sort();
        placements
    }

    /// Painted Sixel pixels relative to the presentation, later chunks over earlier ones.
    fn sixel_canvas(&self) -> BTreeMap<(i64, i64), [u8; 4]> {
        let (dx, dy) = self.offset();
        let (ox, oy) = (
            dx as i64 * i64::from(self.metrics.width),
            dy as i64 * i64::from(self.metrics.height),
        );
        let mut canvas = BTreeMap::new();
        for quad in self.sixel_quads() {
            let stride = quad.image.width as usize;
            for (x, y) in painted(&quad) {
                let sx = (quad.source_x as i64 + x - i64::from(quad.x)) as usize;
                let sy = (quad.source_y as i64 + y - i64::from(quad.y)) as usize;
                let at = (sy * stride + sx) * 4;
                let mut rgba = [0; 4];
                rgba.copy_from_slice(&quad.image.pixels[at..at + 4]);
                canvas.insert((x - ox, y - oy), rgba);
            }
        }
        canvas
    }

    fn text(&self, row: usize) -> String {
        (0..self.state.size().cols)
            .map(|col| self.state.screen().cell(row, col).character())
            .collect()
    }
}

/// Panes of a tab, composed into native frames for every viewer, as a tab and the screen do.
struct Scene {
    panes: Vec<Pane>,
    kitty: Rc<RefCell<KittyImageStore>>,
    sixels: Rc<RefCell<SixelImageStore>>,
    cell: Rc<RefCell<Option<SizeInPixels>>>,
    links: Rc<RefCell<LinkHandler>>,
    host: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
    states: HashMap<ClientId, NativeRenderState>,
    viewers: Vec<Viewer>,
    floats: Vec<Float>,
    /// Screen popups, each for one client, painted with their own cells.
    popups: Vec<(ClientId, CellRect)>,
    /// Viewers whose window is full: what is composed for them is dropped.
    held: HashSet<ClientId>,
    /// The row shifts and rows of cells each viewer's last frame carried.
    carried: HashMap<ClientId, (usize, usize)>,
    /// The graphics records each viewer's last frame carried.
    records: HashMap<ClientId, Vec<GraphicsRecord>>,
}

impl Scene {
    /// Two side-by-side panes of `TAB`, shown to one viewer with the production reader agreement.
    fn new() -> Self {
        let kitty = Rc::new(RefCell::new(KittyImageStore::default()));
        let sixels = Rc::new(RefCell::new(SixelImageStore::default()));
        let cell = Rc::new(RefCell::new(Some(CELL)));
        let links = Rc::new(RefCell::new(LinkHandler::new()));
        let half = TAB.cols / 2;
        let mut scene = Scene {
            panes: vec![],
            kitty,
            sixels,
            cell,
            links,
            host: Rc::new(RefCell::new(HashMap::new())),
            states: HashMap::new(),
            viewers: vec![],
            floats: vec![],
            popups: vec![],
            held: HashSet::new(),
            carried: HashMap::new(),
            records: HashMap::new(),
        };
        for (index, x) in [0, half].into_iter().enumerate() {
            let grid = scene.grid(TAB.rows, half);
            scene.panes.push(Pane {
                id: PaneId::Terminal(TerminalId::new(index as u32)),
                grid,
                geometry: None,
                rect: rect(x, 0, half, TAB.rows),
                shown: true,
            });
        }
        scene.attach(Viewer::new(1, TAB, portable()));
        scene
    }

    fn grid(&self, rows: usize, cols: usize) -> Grid {
        Grid::new(
            rows,
            cols,
            Rc::new(RefCell::new(Palette::default())),
            Rc::new(RefCell::new(HashMap::new())),
            self.links.clone(),
            self.cell.clone(),
            self.sixels.clone(),
            self.kitty.clone(),
            Style::default(),
            false,
            true,
            true,
            true,
            false,
        )
    }

    /// A new attachment: its own render state, first frame a full repaint.
    fn attach(&mut self, viewer: Viewer) {
        // A shared viewer gets the production writer state: its pinned root and own budget.
        let state = match &viewer.media {
            Some(media) => NativeRenderState::negotiated(
                viewer.agreement.clone(),
                Some(media.root.clone()),
                Some(MediaBudget::viewer()),
            ),
            None => NativeRenderState::negotiated(viewer.agreement.clone(), None, None),
        };
        self.states.insert(viewer.client, state);
        self.viewers.push(viewer);
        for pane in &mut self.panes {
            pane.grid.render_full_viewport();
        }
    }

    fn viewer(&self) -> &Viewer {
        &self.viewers[0]
    }

    fn feed(&mut self, pane: usize, bytes: &[u8]) {
        let mut parser = vte::Parser::new();
        let mut interceptor = KittyApcInterceptor::new();
        let grid = &mut self.panes[pane].grid;
        for byte in bytes {
            match interceptor.advance(*byte) {
                InterceptorResult::Forward(forward) => parser.advance(grid, forward.as_slice()),
                InterceptorResult::Captured(command) => {
                    grid.handle_kitty_apc(&command);
                },
                InterceptorResult::Swallow | InterceptorResult::CaptureStarted => {},
            }
        }
    }

    fn repaint(&mut self, pane: usize) {
        self.panes[pane].grid.render_full_viewport();
    }

    fn repaint_all(&mut self) {
        for pane in &mut self.panes {
            pane.grid.render_full_viewport();
        }
    }

    /// Move and size a pane, as a layout change does.
    fn place(&mut self, pane: usize, at: CellRect) {
        let pane = &mut self.panes[pane];
        if (pane.rect.cols, pane.rect.rows) != (at.cols, at.rows) {
            pane.grid.change_size(at.rows, at.cols);
        }
        pane.rect = at;
        pane.grid.render_full_viewport();
    }

    /// Compose and send one frame to every viewer that is not held; each must accept it.
    fn frame(&mut self) {
        let mut output = Output::new(
            self.sixels.clone(),
            self.cell.clone(),
            true,
            true,
            self.kitty.clone(),
            Rc::new(RefCell::new(HashMap::new())),
            self.host.clone(),
            Rc::new(RefCell::new(HashMap::new())),
            Rc::new(RefCell::new(HashMap::new())),
        );
        let clients: HashSet<ClientId> = self.viewers.iter().map(|v| v.client).collect();
        let translucent: Vec<(usize, CellRect, u8)> = self
            .floats
            .iter()
            .enumerate()
            .filter(|(_, float)| float.opacity < 100)
            .map(|(index, float)| (index + 1, float.rect, float.opacity))
            .collect();
        output.begin_translucent_composition(
            &clients,
            translucent,
            PaletteColor::EightBit(7),
            PaletteColor::EightBit(0),
            PaletteColor::EightBit(0),
            &HashMap::new(),
        );
        let stack = (!self.floats.is_empty()).then(|| FloatingPanesStack {
            layers: self
                .floats
                .iter()
                .map(|float| PaneGeom {
                    x: float.rect.x,
                    y: float.rect.y,
                    cols: Dimension::fixed(float.rect.cols),
                    rows: Dimension::fixed(float.rect.rows),
                    ..Default::default()
                })
                .collect(),
        });
        output.add_clients(&clients, self.links.clone(), stack);
        for pane in self.panes.iter_mut().filter(|pane| pane.shown) {
            let Some((chunks, _, sixels, kitty)) = pane
                .grid
                .render(pane.rect.x, pane.rect.y, &Style::default())
                .unwrap()
            else {
                continue;
            };
            output
                .add_character_chunks_to_multiple_clients(chunks, clients.iter().copied(), None)
                .unwrap();
            output.add_sixel_image_chunks_to_multiple_clients(
                pane.id,
                sixels,
                clients.iter().copied(),
                None,
            );
            output.add_kitty_image_chunks_to_multiple_clients(
                pane.id,
                kitty,
                clients.iter().copied(),
                None,
            );
        }
        for (index, float) in self.floats.iter().enumerate() {
            output
                .add_character_chunks_to_multiple_clients(
                    filled(float.rect, '#'),
                    clients.iter().copied(),
                    Some(index + 1),
                )
                .unwrap();
        }
        output.finish_translucent_composition();
        // Popups paint over everything, their cells first, then their rects in paint order.
        for (client, popup) in &self.popups {
            output
                .add_character_chunks_to_client(
                    *client,
                    filled(*popup, '@'),
                    Some(self.floats.len()),
                )
                .unwrap();
            output.add_native_popup(*client, *popup, false);
        }
        let shown: HashSet<PaneId> = self
            .panes
            .iter()
            .filter(|pane| pane.shown)
            .map(|pane| pane.id)
            .collect();
        let tiled = self.panes.iter().filter(|pane| pane.shown).map(|pane| {
            (
                pane.id,
                pane.geometry
                    .unwrap_or_else(|| pane_rect(pane.rect, PANE_SELECTABLE)),
            )
        });
        let floats = self.floats.iter().enumerate().map(|(index, float)| {
            (
                PaneId::Terminal(TerminalId::new((self.panes.len() + index) as u32)),
                pane_rect(float.rect, PANE_FLOATING | PANE_SELECTABLE),
            )
        });
        let (panes, scroll): (Vec<_>, Vec<_>) = tiled
            .chain(floats)
            .map(|(pane, rect)| {
                (
                    rect,
                    NativePaneScroll {
                        header_rows: 0,
                        pane,
                        supervisor: None,
                        state: None,
                    },
                )
            })
            .unzip();
        let mut sizes = HashMap::new();
        let mut presentations = HashMap::new();
        for viewer in &self.viewers {
            // Every pass leaves a native client a frame, as the tab's cursor does.
            output.add_post_vte_instruction_to_client(viewer.client, "\x1b[?25l");
            output.set_kitty_visible_panes(viewer.client, shown.clone());
            output.set_native_geometry(
                viewer.client,
                GeometryRecord {
                    panes: panes.clone(),
                },
                scroll.clone(),
            );
            sizes.insert(
                viewer.client,
                viewer.presentation.map_or(viewer.size, |p| p.terminal),
            );
            if let Some(presentation) = viewer.presentation {
                presentations.insert(viewer.client, presentation);
            }
        }
        for client in &self.held {
            output.withhold_client(
                *client,
                self.states.get_mut(client).unwrap(),
                sizes.get(client).copied(),
                presentations.get(client).copied(),
                false,
            );
        }
        let mut frames = output.serialize_native(&mut self.states, &sizes, &presentations);
        for viewer in &mut self.viewers {
            if self.held.contains(&viewer.client) {
                assert!(!frames.contains_key(&viewer.client));
                continue;
            }
            let frame = frames
                .remove(&viewer.client)
                .expect("every viewer gets a frame");
            let view = yinz_types::structured_render::decode(&frame).unwrap();
            let records = view.graphics();
            let geometry = view.geometry().unwrap();
            for record in &records {
                if let GraphicsRecord::Placement { cell_x, cell_y, .. }
                | GraphicsRecord::SixelChunk { cell_x, cell_y, .. } = record
                {
                    assert!(
                        geometry
                            .image_owner_at(
                                (*cell_x).try_into().unwrap(),
                                (*cell_y).try_into().unwrap()
                            )
                            .is_some(),
                        "ownerless record at ({cell_x}, {cell_y}) in frame {}: {geometry:?}",
                        view.header().seq
                    );
                }
            }
            self.records.insert(viewer.client, records);
            self.carried.insert(
                viewer.client,
                (view.shifts().entries.len(), view.rows().count()),
            );
            let applied = viewer.state.apply_frame(&frame).unwrap_or_else(|error| {
                panic!("viewer {} rejected a frame: {error:?}", viewer.client)
            });
            // The reader acknowledges what it consumed, releasing media and chunk windows.
            self.states
                .get_mut(&viewer.client)
                .unwrap()
                .acknowledge(applied.seq);
        }
    }

    /// Send every viewer the whole scene: the repaint of one whose frames were withheld.
    fn recover(&mut self) {
        self.held.clear();
        self.repaint_all();
        self.frame();
    }
}

fn pane_rect(cells: CellRect, flags: u8) -> PaneRect {
    PaneRect {
        x: cells.x as u16,
        y: cells.y as u16,
        cols: cells.cols as u16,
        rows: cells.rows as u16,
        flags,
        ..Default::default()
    }
}

fn filled(cells: CellRect, character: char) -> Vec<CharacterChunk> {
    (cells.y..cells.y + cells.rows)
        .map(|y| {
            CharacterChunk::new(
                vec![TerminalCharacter::new(character); cells.cols],
                cells.x,
                y,
            )
        })
        .collect()
}

/// The production reader agreement: inline and chunked media, every feature.
fn portable() -> Agreement {
    Offer::reader(None).select(None).unwrap()
}

/// The shipped boolean client: inline media only.
fn inline() -> Agreement {
    Agreement::default()
}

/// A 60x40 Kitty image (6 x 2 cells) at pane cell (row, col), placed without moving the cursor.
fn kitty_image(id: u32, row: usize, col: usize, value: u8) -> Vec<u8> {
    let mut bytes = cup(row, col);
    bytes.extend(kitty_apc(
        &format!("a=T,f=24,s=60,v=40,i={id},C=1,q=2"),
        &rgb(60, 40, value),
    ));
    bytes
}

#[test]
fn kitty_upscaling_preserves_the_same_clips_for_old_and_new_readers() {
    // Spec: "The image will be scaled (enlarged/shrunk) as needed to fit the specified area."
    let mut scene = Scene::new();
    let mut offer = Offer::reader(None);
    offer.features |= caps::IMAGE_UPSCALING;
    let selected = offer.select(None).unwrap();
    assert!(offer.accepts(&selected, None));
    scene.attach(Viewer::new(2, TAB, selected));
    scene.feed(
        0,
        &kitty_apc("a=T,f=24,s=6,v=4,c=6,r=2,i=1,C=1,q=2", &rgb(6, 4, 90)),
    );
    scene.frame();
    for (index, viewer) in scene.viewers.iter().enumerate() {
        let quad = viewer.kitty_quads().pop().unwrap();
        assert_eq!(quad.display_size, (60, 40));
        assert_eq!((quad.width, quad.height), quad.display_size);
        let expected = if index == 0 { (60, 40) } else { (6, 4) };
        assert_eq!((quad.image.width, quad.image.height), expected);
        assert_eq!(
            scene.records[&viewer.client]
                .iter()
                .any(|r| matches!(r, GraphicsRecord::DisplaySize { .. })),
            index == 1
        );
    }
    for viewer in &scene.viewers {
        scene.popups.push((viewer.client, rect(0, 0, 2, 2)));
    }
    scene.frame();
    for viewer in &scene.viewers {
        let quad = viewer.kitty_quads().pop().unwrap();
        assert_eq!((quad.source_x, quad.width), (20, 40));
        assert_eq!(quad.display_size, (60, 40));
        assert!(!scene.records[&viewer.client]
            .iter()
            .any(|r| matches!(r, GraphicsRecord::Residency { .. })));
    }
}

#[test]
fn a_kitty_placement_and_a_sixel_follow_their_pane_when_it_moves_and_resizes() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 1, 1, 90));
    scene.feed(0, &cup(5, 1));
    scene.feed(0, &sixel(30, 4, (100, 0, 0)));
    scene.frame();
    let viewer = scene.viewer();
    assert_eq!(viewer.placements(), vec![((1, 1), (0, 0, 60, 40))]);
    let sixel_cells = viewer.sixel_quads();
    assert_eq!(sixel_cells.len(), 1);
    assert_eq!((sixel_cells[0].x, sixel_cells[0].y), (10, 100));

    // The panes swap places: both images move with their pane, and nothing stays behind.
    scene.place(0, rect(20, 0, 20, 10));
    scene.place(1, rect(0, 0, 20, 10));
    scene.frame();
    let viewer = scene.viewer();
    assert_eq!(viewer.placements(), vec![((21, 1), (0, 0, 60, 40))]);
    let sixels = viewer.sixel_quads();
    assert!(!sixels.is_empty());
    for quad in &sixels {
        assert!(overlaps(
            quad_pixels(quad),
            viewer.pixels(rect(20, 0, 20, 10))
        ));
        assert!(!overlaps(
            quad_pixels(quad),
            viewer.pixels(rect(0, 0, 20, 10))
        ));
    }

    // Narrower than the image: the placement stays anchored, clipped to the pane's content.
    scene.place(1, rect(0, 0, 36, 10));
    scene.place(0, rect(36, 0, 4, 10));
    scene.frame();
    let viewer = scene.viewer();
    let quads = viewer.kitty_quads();
    assert_eq!(quads.len(), 1, "{:?}", viewer.placements());
    let pane = viewer.pixels(rect(36, 0, 4, 10));
    let quad = quad_pixels(&quads[0]);
    assert!(
        quad.0 >= pane.0 && quad.2 <= pane.2,
        "{quad:?} within {pane:?}"
    );
}

#[test]
fn framed_pane_clips_graphics_before_sending_placement_deltas() {
    let mut scene = Scene::new();
    scene.viewers[0].presentation = Some(Presentation {
        terminal: Size { cols: 50, rows: 14 },
        content: TAB,
        background: PaletteColor::EightBit(0),
    });
    // The grid still produces chunks across the frame and into the neighboring pane.
    scene.panes[0].geometry = Some(PaneRect {
        cols: 16,
        rows: 10,
        left: 1,
        top: 1,
        right: 1,
        bottom: 1,
        flags: PANE_FRAMED | PANE_SELECTABLE,
        ..Default::default()
    });
    scene.place(1, rect(16, 0, 24, 10));
    scene.feed(
        0,
        &kitty_apc(
            "a=T,f=24,s=60,v=40,i=1,p=1,C=1,X=3,Y=4,q=2",
            &rgb(60, 40, 90),
        ),
    );
    // Only the bottom-right green pixels fall inside the pane.
    let bands = "#1!40~-".repeat(3) + &"#1!10~#2!30~-".repeat(3);
    scene.feed(
        0,
        format!("\x1bP0;1q#1;2;100;0;0#2;2;0;100;0{bands}\x1b\\").as_bytes(),
    );
    scene.frame();
    let viewer = scene.viewer();
    let client = viewer.client;
    assert_eq!(viewer.offset(), (5, 2));
    assert_eq!(viewer.placements(), vec![((1, 1), (7, 16, 53, 24))]);
    assert!(scene.records[&client].iter().any(|r| matches!(
        r,
        GraphicsRecord::SixelChunk {
            cell_x: 6,
            cell_y: 3,
            pixel_width: 30,
            pixel_height: 16,
            ..
        }
    )));
    let visible = viewer.sixel_canvas();
    assert_eq!(visible.len(), 30 * 16);
    assert!(visible.values().all(|pixel| *pixel == [0, 255, 0, 255]));
    let first = *viewer.state.graphics().placements().next().unwrap();

    scene.feed(0, &cup(2, 17));
    scene.feed(0, &kitty_apc("a=p,i=1,p=1,C=1,q=2", &[]));
    scene.feed(0, &sixel(20, 3, (0, 100, 0)));
    scene.frame();
    assert!(scene.viewer().placements().is_empty());
    assert!(scene.records[&client].iter().any(|r| matches!(r,
        GraphicsRecord::DeletePlacement { image_id, placement_id }
        if (*image_id, *placement_id) == (first.image_id, first.placement_id)
    )));
    assert!(!scene.records[&client].iter().any(|r| matches!(
        r,
        GraphicsRecord::Placement { .. } | GraphicsRecord::SixelChunk { cell_x: 22, .. }
    )));

    scene.feed(0, &cup(8, 12));
    scene.feed(0, &kitty_apc("a=p,i=1,p=1,C=1,q=2", &[]));
    scene.frame();
    assert_eq!(scene.viewer().placements(), vec![((12, 8), (0, 0, 30, 20))]);
    assert!(!scene.records[&client]
        .iter()
        .any(|r| matches!(r, GraphicsRecord::Residency { .. })));
    // Geometry changes again while the grid is clean. Re-cut the retained raster so the
    // wire placement disappears and returns at its previous source crop.
    let framed = scene.panes[0].geometry.unwrap();
    scene.panes[0].geometry = Some(PaneRect { rows: 8, ..framed });
    scene.frame();
    assert!(scene.viewer().placements().is_empty());
    assert!(scene.records[&client]
        .iter()
        .any(|r| matches!(r, GraphicsRecord::DeletePlacement { .. })));
    scene.panes[0].geometry = Some(framed);
    scene.frame();
    assert_eq!(scene.viewer().placements(), vec![((12, 8), (0, 0, 30, 20))]);
}

#[test]
fn a_wide_sixel_is_cropped_to_the_readers_dimension_limit() {
    let mut scene = Scene::new();
    scene.viewers[0].size.cols = 1001;
    scene.panes[1].shown = false;
    scene.place(0, rect(0, 0, 1001, TAB.rows));
    scene.feed(0, &sixel(10_001, 1, (100, 0, 0)));
    scene.frame();

    let viewer = scene.viewer();
    let chunks: Vec<_> = viewer.state.sixels().chunks().collect();
    assert_eq!(chunks.len(), 1);
    assert_eq!((chunks[0].width, chunks[0].height), (10_000, 6));
    assert!(scene.records[&viewer.client].iter().any(|record| matches!(
        record,
        GraphicsRecord::SixelChunk {
            pixel_width: 10_000,
            pixel_height: 6,
            ..
        }
    )));
}

#[test]
fn a_partially_covered_opaque_sixel_paints_only_its_source_pixels() {
    let mut scene = Scene::new();
    scene.feed(0, b"\x1bP0;0q#1;2;100;0;0#1!13~\x1b\\");
    // Cover the second 10x20 cell. The first cell contains only six rows of pixels.
    scene.floats.push(Float {
        rect: rect(1, 0, 1, 1),
        opacity: 100,
    });
    scene.frame();

    let viewer = scene.viewer();
    assert!(scene.records[&viewer.client].iter().any(|record| matches!(
        record,
        GraphicsRecord::SixelChunk {
            cell_x: 0,
            cell_y: 0,
            pixel_width: 10,
            pixel_height: 6,
            payload,
            ..
        } if std::str::from_utf8(payload).unwrap().contains("q\"1;1;10;6#")
    )));
    let quads = viewer.sixel_quads();
    assert_eq!(quads.len(), 1);
    assert_eq!((quads[0].image.width, quads[0].image.height), (10, 6));
    assert_eq!(quad_pixels(&quads[0]), (0, 0, 10, 6));
    let canvas = viewer.sixel_canvas();
    assert_eq!(canvas.len(), 10 * 6);
    assert!(canvas.values().all(|pixel| *pixel == [255, 0, 0, 255]));
}

#[test]
fn a_sixel_with_only_transparent_pixels_inside_the_pane_remains_decodable() {
    let mut scene = Scene::new();
    scene.panes[0].geometry = Some(PaneRect {
        left: 1,
        flags: PANE_FRAMED,
        ..pane_rect(scene.panes[0].rect, PANE_SELECTABLE)
    });
    // No raster attributes. The opaque first ten pixels lie under the frame.
    scene.feed(0, b"\x1bP0;1q#1;2;100;0;0#1!10~!10?\x1b\\");
    scene.frame();
    let chunk = scene.viewer().state.sixels().chunks().next().unwrap();
    assert_eq!((chunk.width, chunk.height), (10, 6));
    assert!(scene.viewer().sixel_canvas().is_empty());
}

#[test]
fn a_floating_pane_cuts_images_until_it_moves_away_opaque_or_translucent() {
    for opacity in [100, 60] {
        let mut scene = Scene::new();
        scene.feed(0, &kitty_image(1, 1, 1, 90));
        scene.feed(0, &cup(5, 1));
        scene.feed(0, &sixel(60, 6, (0, 100, 0)));
        scene.frame();
        let float = rect(3, 0, 6, 9);
        scene.floats.push(Float {
            rect: float,
            opacity,
        });
        scene.repaint_all();
        scene.frame();
        let viewer = scene.viewer();
        let under = viewer.pixels(float);
        assert!(!viewer.kitty_quads().is_empty(), "opacity {opacity}");
        assert!(!viewer.sixel_quads().is_empty(), "opacity {opacity}");
        for quad in viewer.quads() {
            for pixel in painted(&quad) {
                assert!(
                    !overlaps((pixel.0, pixel.1, pixel.0 + 1, pixel.1 + 1), under),
                    "opacity {opacity}: {:?} shows through the float at {pixel:?}",
                    quad.key
                );
            }
        }

        scene.floats[0].rect = rect(24, 2, 6, 4);
        scene.repaint_all();
        scene.frame();
        let viewer = scene.viewer();
        assert_eq!(
            viewer.placements(),
            vec![((1, 1), (0, 0, 60, 40))],
            "opacity {opacity}: the float moved off the image"
        );
        let covered: usize = viewer
            .sixel_quads()
            .iter()
            .map(|q| painted(q).count())
            .sum();
        assert_eq!(covered, 60 * 36, "opacity {opacity}: the whole Sixel shows");
    }
}

#[test]
fn popups_hide_images_whether_or_not_their_pane_renders_and_restore_them() {
    let client = ClientId::new(1);
    for pane_renders in [true, false] {
        let mut scene = Scene::new();
        scene.feed(0, &kitty_image(1, 1, 1, 90));
        scene.feed(0, &cup(5, 1));
        scene.feed(0, &sixel(60, 6, (0, 0, 100)));
        scene.frame();
        let menu = rect(4, 2, 8, 5);
        scene.popups.push((client, menu));
        if pane_renders {
            scene.repaint(0);
        }
        scene.frame();
        let viewer = scene.viewer();
        assert!(viewer.text(2).contains("@@@@@@@@"));
        let under = viewer.pixels(menu);
        assert!(!viewer.kitty_quads().is_empty(), "renders {pane_renders}");
        for quad in viewer.quads() {
            for pixel in painted(&quad) {
                assert!(
                    !overlaps((pixel.0, pixel.1, pixel.0 + 1, pixel.1 + 1), under),
                    "renders {pane_renders}: {:?} shows through the popup at {pixel:?}",
                    quad.key
                );
            }
        }
        // Closing the popup repaints the cells it exposed.
        scene.popups.clear();
        scene.repaint(0);
        scene.frame();
        let viewer = scene.viewer();
        assert_eq!(viewer.placements(), vec![((1, 1), (0, 0, 60, 40))]);
        let covered: usize = viewer
            .sixel_quads()
            .iter()
            .map(|q| painted(q).count())
            .sum();
        assert_eq!(
            covered,
            60 * 36,
            "renders {pane_renders}: the Sixel is back"
        );
    }
}

#[test]
fn a_hidden_pane_retires_its_images_and_shows_them_again() {
    let mut scene = Scene::new();
    scene.feed(1, &kitty_image(1, 1, 1, 90));
    scene.feed(1, &cup(5, 1));
    scene.feed(1, &sixel(30, 3, (100, 100, 0)));
    scene.feed(0, b"LEFT");
    scene.frame();
    assert_eq!(scene.viewer().placements().len(), 1);
    assert_eq!(scene.viewer().sixel_quads().len(), 1);

    // The other pane goes fullscreen; this one is hidden and its cells repainted over.
    scene.panes[1].shown = false;
    scene.place(0, rect(0, 0, 40, 10));
    scene.frame();
    let viewer = scene.viewer();
    assert!(viewer.placements().is_empty(), "{:?}", viewer.placements());
    assert!(viewer.sixel_quads().is_empty());

    scene.place(0, rect(0, 0, 20, 10));
    scene.panes[1].shown = true;
    scene.repaint(1);
    scene.frame();
    let viewer = scene.viewer();
    assert_eq!(viewer.placements(), vec![((21, 1), (0, 0, 60, 40))]);
    assert_eq!(viewer.sixel_quads().len(), 1);
}

#[test]
fn retransmitting_an_image_replaces_its_raster_and_its_placement() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 1, 1, 90));
    scene.frame();
    scene.feed(0, &kitty_image(1, 3, 2, 200));
    scene.frame();
    let viewer = scene.viewer();
    assert_eq!(
        viewer.placements(),
        vec![((2, 3), (0, 0, 60, 40))],
        "the stale placement is gone"
    );
    let graphics = viewer.state.graphics();
    assert_eq!(
        graphics.resident_ids().len(),
        1,
        "the old raster is deleted"
    );
    let image = graphics.image(graphics.resident_ids()[0]).unwrap();
    assert_eq!(&image.pixels[..4], &[200, 200, 200, 255]);
}

#[test]
fn a_client_driven_frame_switch_replaces_the_raster_and_playback_alone_changes_nothing() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 1, 1, 10));
    scene.feed(
        0,
        &kitty_apc("a=f,f=24,s=60,v=40,i=1,q=2", &rgb(60, 40, 250)),
    );
    scene.frame();
    let first = scene.viewer().state.graphics().resident_ids();
    let pixel = |scene: &Scene| {
        let graphics = scene.viewer().state.graphics();
        let placement = graphics.placements().next().expect("one placement");
        graphics.image(placement.image_id).unwrap().pixels[..3].to_vec()
    };
    assert_eq!(pixel(&scene), vec![10, 10, 10]);

    // No playback clock: starting the animation changes nothing on the wire or the screen.
    scene.feed(0, &kitty_apc("a=a,i=1,s=3,q=2", &[]));
    scene.frame();
    assert_eq!(scene.viewer().state.graphics().resident_ids(), first);
    assert_eq!(pixel(&scene), vec![10, 10, 10]);

    // The client makes frame 2 current: a replacement, with no orphaned placement.
    scene.feed(0, &kitty_apc("a=a,i=1,c=2,q=2", &[]));
    scene.frame();
    let viewer = scene.viewer();
    assert_eq!(viewer.placements(), vec![((1, 1), (0, 0, 60, 40))]);
    assert_eq!(viewer.state.graphics().resident_ids().len(), 1);
    assert_ne!(viewer.state.graphics().resident_ids(), first);
    assert_eq!(pixel(&scene), vec![250, 250, 250]);
}

#[test]
fn scrolling_moves_explicit_placements_and_placeholder_runs_resolve_from_the_viewport() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 4, 1, 90));
    scene.frame();
    assert_eq!(scene.viewer().placements(), vec![((1, 4), (0, 0, 60, 40))]);
    // Two lines of output scroll the pane: the placement follows its line.
    scene.feed(0, &cup(9, 0));
    scene.feed(0, b"\n\n");
    scene.frame();
    assert_eq!(scene.viewer().placements(), vec![((1, 2), (0, 0, 60, 40))]);
    // Further output scrolls it out of the viewport.
    scene.feed(0, b"\n\n\n\n\n\n");
    scene.frame();
    assert!(scene.viewer().placements().is_empty());

    // A placeholder run in the other pane: it draws while in the viewport...
    use yinz_terminal::panes::kitty_graphics::test_support::{
        placeholder_cells, PlaceholderCell, PlaceholderColor,
    };
    let mut bytes = kitty_apc("a=T,f=24,s=40,v=40,i=9,U=1,c=4,r=2,q=2", &rgb(40, 40, 60));
    for row in 0..2 {
        bytes.extend(cup(row, 1));
        bytes.extend(
            placeholder_cells(
                PlaceholderColor::Indexed(9),
                None,
                &(0..4)
                    .map(|column| PlaceholderCell::at(row, column))
                    .collect::<Vec<_>>(),
            )
            .into_bytes(),
        );
    }
    scene.feed(1, &bytes);
    scene.frame();
    let run = scene.viewer().placements();
    assert!(!run.is_empty());
    assert!(run.iter().all(|((x, y), _)| *x >= 21 && *y < 2), "{run:?}");
    // ...stops drawing once scrolled into the scrollback...
    scene.feed(1, &cup(9, 0));
    scene.feed(1, b"\n\n\n");
    scene.frame();
    assert!(scene.viewer().placements().is_empty());
    // ...and returns when the viewport scrolls back to it.
    scene.panes[1].grid.move_viewport_up(3);
    scene.frame();
    assert_eq!(scene.viewer().placements(), run);
}

#[test]
fn text_cuts_a_sixel_a_new_sixel_replaces_it_and_scrolling_resends_it() {
    let mut scene = Scene::new();
    scene.feed(0, &cup(1, 1));
    scene.feed(0, &sixel(60, 6, (100, 0, 0)));
    scene.frame();
    let full: usize = 60 * 36;
    let painted_now = |scene: &Scene| -> usize {
        scene
            .viewer()
            .sixel_quads()
            .iter()
            .map(|q| painted(q).count())
            .sum()
    };
    assert_eq!(painted_now(&scene), full);

    // Text over one cell erases exactly that cell's pixels.
    scene.feed(0, &cup(2, 2));
    scene.feed(0, b"X");
    scene.frame();
    // The image has 16 of its 36 rows in that cell row.
    assert_eq!(painted_now(&scene), full - 10 * 16);
    let hole = scene.viewer().pixels(rect(2, 2, 1, 1));
    for quad in scene.viewer().sixel_quads() {
        assert!(painted(&quad).all(|(x, y)| !overlaps((x, y, x + 1, y + 1), hole)));
    }

    // A new Sixel over the whole old one replaces it.
    scene.feed(0, &cup(1, 1));
    scene.feed(0, &sixel(60, 6, (0, 0, 100)));
    scene.frame();
    let canvas = scene.viewer().sixel_canvas();
    assert_eq!(canvas.len(), full);
    assert!(
        canvas.values().all(|rgba| rgba[2] > rgba[0]),
        "only the new colour shows"
    );

    // Scrolling re-sends the Sixel at its new row; the old position is cut.
    scene.feed(0, &cup(9, 0));
    scene.feed(0, b"\n");
    scene.frame();
    let viewer = scene.viewer();
    let canvas = viewer.sixel_canvas();
    assert_eq!(canvas.len(), full, "the whole image moved up a row");
    let top = canvas.keys().map(|(_, y)| *y).min().unwrap();
    assert_eq!(top, 0, "it starts on row 0 now");
}

#[test]
fn centered_and_cropped_recipients_offset_or_crop_anchors_without_rejecting_frames() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 1, 1, 90));
    scene.feed(1, &kitty_image(2, 1, 14, 120));
    scene.feed(0, &cup(5, 1));
    scene.feed(0, &sixel(30, 3, (100, 0, 0)));
    // A larger client sees the tab centered; a smaller one sees it cropped.
    let mut centered = Viewer::new(2, Size { cols: 50, rows: 14 }, portable());
    centered.presentation = Some(Presentation {
        terminal: Size { cols: 50, rows: 14 },
        content: TAB,
        background: PaletteColor::EightBit(0),
    });
    scene.attach(centered);
    scene.attach(Viewer::new(3, Size { cols: 30, rows: 6 }, inline()));
    scene.frame();
    let [first, centered, cropped] = &scene.viewers[..] else {
        unreachable!()
    };
    assert_eq!(centered.offset(), (5, 2));
    assert_eq!(centered.placements(), first.placements());
    assert_eq!(centered.sixel_canvas(), first.sixel_canvas());
    for quad in centered.quads() {
        assert!(
            quad.x >= 50 && quad.y >= 40,
            "offset by the presentation: {quad:?}"
        );
    }
    // The right pane ends at the recipient's edge. Only the left placement is visible.
    assert_eq!(cropped.state.geometry().panes[1].x, 20);
    assert_eq!(cropped.state.geometry().panes[1].cols, 10);
    assert_eq!(cropped.placements(), vec![((1, 1), (0, 0, 60, 40))]);
}

#[test]
fn sixel_replacement_with_smaller_viewer_cells_preserves_the_neighbor() {
    let mut scene = Scene::new();
    scene.viewers[0].metrics = metrics(5, 20);
    scene.viewers[0].state.set_cell_size(5, 20);
    scene.feed(0, &sixel(100, 1, (100, 0, 0)));
    scene.feed(1, &sixel(10, 1, (0, 100, 0)));
    scene.frame();
    let canvas = scene.viewer().sixel_canvas();
    assert_eq!(canvas[&(99, 0)], [255, 0, 0, 255]);
    assert_eq!(canvas[&(100, 0)], [0, 255, 0, 255]);

    scene.feed(0, &cup(0, 0));
    scene.feed(0, b"\x1bP0;1q#1;2;0;0;100#1~!199?\x1b\\");
    scene.frame();
    let canvas = scene.viewer().sixel_canvas();
    assert_eq!(canvas[&(0, 0)], [0, 0, 255, 255]);
    assert!(!canvas.contains_key(&(99, 0)));
    assert_eq!(canvas.get(&(100, 0)), Some(&[0, 255, 0, 255]));
}

#[test]
fn kitty_anchor_survives_a_smaller_session_cell() {
    let mut scene = Scene::new();
    scene.feed(0, &cup(0, 2));
    scene.feed(
        0,
        &kitty_apc("a=T,f=24,s=10,v=6,i=1,p=1,C=1,X=8,q=2", &rgb(10, 6, 90)),
    );
    scene.frame();
    assert_eq!(scene.viewer().kitty_quads()[0].x, 28);

    *scene.cell.borrow_mut() = Some(SizeInPixels { width: 5, ..CELL });
    scene.repaint(0);
    scene.frame();
    assert_eq!(scene.viewer().kitty_quads()[0].x, 28);
}

#[test]
fn pending_reflow_clips_kitty_and_sixel_at_the_viewers_pixel_edge() {
    for (cell_width, pane_cols, source_width, visible_width) in
        [(20, 20, 60, 40), (5, 20, 60, 10), (20, 9, 10, 10)]
    {
        let mut scene = Scene::new();
        scene.panes[0].geometry = Some(pane_rect(rect(0, 0, pane_cols, TAB.rows), PANE_SELECTABLE));
        scene.feed(0, &kitty_image(1, 1, 8, 90));
        scene.feed(0, &cup(4, 8));
        scene.feed(0, &sixel(60, 1, (100, 0, 0)));
        scene.frame();

        // The tab still has 40 columns. The recipient has two columns starting
        // at the anchor, and a vertical presentation margin of two rows.
        let viewer = &mut scene.viewers[0];
        viewer.size = Size { cols: 10, rows: 14 };
        viewer.presentation = Some(Presentation {
            terminal: viewer.size,
            content: TAB,
            background: PaletteColor::EightBit(0),
        });
        viewer.metrics = metrics(cell_width, 20);
        viewer.state.set_cell_size(cell_width, 20);
        scene.repaint_all();
        scene.frame();

        let viewer = scene.viewer();
        let geometry = &viewer.state.geometry().panes;
        assert_eq!(geometry.len(), 1);
        assert_eq!(
            (geometry[0].cols, geometry[0].y),
            (pane_cols.min(10) as u16, 2)
        );
        assert_eq!(
            viewer.placements(),
            vec![((8, 1), (0, 0, source_width, 40))]
        );
        assert_eq!(
            viewer.state.sixels().chunks().next().unwrap().width,
            source_width
        );
        let kitty = viewer.kitty_quads();
        let sixel = viewer.sixel_quads();
        assert_eq!((kitty.len(), sixel.len()), (1, 1));
        for (quad, row) in [(&kitty[0], 1), (&sixel[0], 4)] {
            assert_eq!((quad.x, quad.y), ((8 * cell_width) as i32, (row + 2) * 20));
            assert_eq!(
                quad.width, visible_width,
                "cell width {cell_width}, pane columns {pane_cols}"
            );
        }
    }
}

#[test]
fn two_native_clients_of_different_sizes_show_one_image_at_their_own_offsets() {
    let mut scene = Scene::new();
    let mut large = Viewer::new(2, Size { cols: 60, rows: 20 }, inline());
    large.presentation = Some(Presentation {
        terminal: Size { cols: 60, rows: 20 },
        content: TAB,
        background: PaletteColor::EightBit(0),
    });
    scene.attach(large);
    scene.feed(0, &kitty_image(1, 2, 3, 77));
    scene.frame();
    let [portable, large] = &scene.viewers[..] else {
        unreachable!()
    };
    assert_eq!(portable.placements(), vec![((3, 2), (0, 0, 60, 40))]);
    assert_eq!(large.placements(), portable.placements());
    let (dx, dy) = large.offset();
    assert_eq!((dx, dy), (10, 5));
    let at = |viewer: &Viewer| {
        let quad = &viewer.kitty_quads()[0];
        (quad.x, quad.y)
    };
    assert_eq!(at(portable), (30, 40));
    assert_eq!(at(large), (30 + 100, 40 + 100));
}

/// The first frame has already been acknowledged. Repaint the image pane after each
/// partial upload, requiring progress until the portable viewer receives its residency.
fn finish_portable_image(scene: &mut Scene) {
    let mut received = 0;
    loop {
        let records = &scene.records[&scene.viewer().client];
        let mut complete = false;
        let before = received;
        for record in records {
            match record {
                GraphicsRecord::TransferChunk { offset, data, .. } => {
                    assert_eq!(*offset as usize, received);
                    received += data.len();
                },
                GraphicsRecord::Residency { medium, .. } => {
                    assert_eq!(*medium, GraphicsMedium::Transfer);
                    complete = true;
                },
                _ => {},
            }
        }
        assert!(received > before);
        if complete {
            assert!(
                before > 0,
                "the image exceeds the initial portable allowance"
            );
            assert_eq!(received, 256 * 256 * 4);
            return;
        }
        assert!(received < 256 * 256 * 4);
        assert!(scene.viewer().placements().is_empty());
        scene.repaint(0);
        shared_frame(scene);
    }
}

#[test]
fn a_large_image_reaches_a_portable_viewer_in_chunks_and_an_inline_viewer_whole() {
    let mut scene = Scene::new();
    scene.attach(Viewer::new(2, TAB, inline()));
    // 256x256 RGBA reaches the shared-media threshold: without a shared root the portable
    // viewer takes it in transfer chunks, the boolean client inline.
    let mut bytes = cup(1, 1);
    bytes.extend(kitty_apc(
        "a=T,f=32,s=256,v=256,i=4,C=1,q=2",
        &vec![33; 256 * 256 * 4],
    ));
    scene.feed(0, &bytes);
    scene.frame();
    assert!(scene.records[&ClientId::new(2)]
        .iter()
        .any(|record| matches!(
            record,
            GraphicsRecord::Residency {
                medium: GraphicsMedium::Inline,
                ..
            }
        )));
    finish_portable_image(&mut scene);
    for viewer in &scene.viewers {
        let placements = viewer.placements();
        assert_eq!(placements.len(), 1, "viewer {}", viewer.client);
        assert_eq!(placements[0].0, (1, 1));
        let quads = viewer.kitty_quads();
        assert_eq!(quads.len(), 1);
        // Clipped to the 20-column pane's content.
        assert_eq!(quad_pixels(&quads[0]).2, 200);
    }
}

#[test]
fn a_new_attachment_reconstructs_the_long_running_viewers_images() {
    let mut scene = Scene::new();
    scene.feed(0, &kitty_image(1, 1, 1, 90));
    scene.feed(0, &cup(5, 1));
    scene.feed(0, &sixel(60, 6, (100, 0, 0)));
    scene.frame();
    // History: a popup cut, a float, text over the Sixel, a replacement, all undone or kept.
    scene.popups.push((ClientId::new(1), rect(2, 1, 4, 4)));
    scene.frame();
    scene.popups.clear();
    scene.repaint(0);
    scene.frame();
    scene.floats.push(Float {
        rect: rect(10, 3, 8, 4),
        opacity: 100,
    });
    scene.repaint_all();
    scene.frame();
    scene.feed(0, &cup(6, 3));
    scene.feed(0, b"text");
    scene.feed(1, &kitty_image(3, 2, 2, 140));
    scene.frame();

    // A fresh attachment's first full repaint shows exactly what the long-running viewer shows.
    scene.attach(Viewer::new(9, TAB, portable()));
    scene.frame();
    let long_running = &scene.viewers[0];
    let fresh = scene.viewers.last().unwrap();
    assert_eq!(fresh.placements(), long_running.placements());
    assert_eq!(fresh.sixel_canvas(), long_running.sixel_canvas());
    assert!(!fresh.placements().is_empty());
    assert!(!fresh.sixel_canvas().is_empty());
}

#[test]
fn a_placeholder_run_shows_its_image_and_no_glyph() {
    use yinz_terminal::panes::kitty_graphics::test_support::{
        placeholder_cells, PlaceholderCell, PlaceholderColor,
    };
    let mut scene = Scene::new();
    let mut bytes = kitty_apc("a=T,f=24,s=40,v=40,i=5,U=1,c=4,r=2,q=2", &rgb(40, 40, 60));
    for row in 0..2 {
        bytes.extend(cup(row + 3, 2));
        bytes.extend(
            placeholder_cells(
                PlaceholderColor::Indexed(5),
                None,
                &(0..4)
                    .map(|column| PlaceholderCell::at(row, column))
                    .collect::<Vec<_>>(),
            )
            .into_bytes(),
        );
    }
    scene.feed(0, &bytes);
    scene.frame();
    let viewer = scene.viewer();
    assert!(!viewer.kitty_quads().is_empty(), "the run shows its image");
    for row in 3..5 {
        let text = viewer.text(row);
        assert!(!text.contains(PLACEHOLDER), "row {row}: {text:?}");
        assert_eq!(&text[2..6], "    ", "row {row}");
    }
}

#[test]
fn a_consumer_with_another_cell_size_draws_session_sized_images_clipped_to_their_pane() {
    let mut scene = Scene::new();
    // The window's font has 8x16 cells; the session cell size is 10x20.
    scene.viewers[0].metrics = metrics(8, 16);
    scene.feed(0, &kitty_image(1, 1, 16, 90));
    scene.frame();
    let viewer = scene.viewer();
    let quads = viewer.kitty_quads();
    assert_eq!(quads.len(), 1);
    let quad = quad_pixels(&quads[0]);
    // Anchored at the window's cell, extended by session-sized pixels, cut at the pane edge.
    let pane = pixels_of(rect(0, 0, 20, 10), viewer.metrics);
    assert_eq!((quad.0, quad.1), (16 * 8, 16));
    assert_eq!(quad.2, pane.2, "clipped to the owning pane: {quad:?}");
    assert_eq!(quads[0].width, (20 - 16) * 8);
    assert_eq!(quads[0].height, 40, "session-sized height");
}

#[test]
fn large_kitty_file_ranges_reach_a_shared_viewer_intact_and_release_on_ack() {
    use yinz_terminal::panes::kitty_graphics::test_support::{apc_b64, unmarked_temp_file};
    // Spec: S is "the size of data to read from the file" and O "the offset from which to read".
    let mut scene = Scene::new();
    scene.attach(Viewer::shared(2, TAB));
    let len = 1701 * 1301 * 4;
    let mut data = vec![0; len + 12];
    for (index, block) in data.chunks_mut(65537).enumerate() {
        block.fill(index as u8);
    }
    let file = unmarked_temp_file(&data);
    scene.feed(
        0,
        &apc_b64(
            &format!("a=T,i=1,f=32,t=f,s=1701,v=1301,O=7,S={len},C=1,q=2"),
            &file.payload(),
        ),
    );
    let sent = shared_frame(&mut scene);
    let viewer = &scene.viewers[1];
    let expected = if std::thread::available_parallelism().is_ok_and(|n| n.get() > 1) {
        2
    } else {
        1
    };
    assert_eq!(sent[&viewer.client].len(), expected);
    assert_eq!(viewer.kitty_quads()[0].image.pixels, &data[7..7 + len]);
}

#[test]
fn more_kitty_tiles_than_file_slots_arrive_complete_and_in_order() {
    use yinz_terminal::panes::kitty_graphics::test_support::{apc_b64, unmarked_temp_file};
    // Spec: S is "the size of data to read from the file" and O "the offset from which to read".
    // Each tile is a separate image in a single render, with its own recognizable pixels.
    const TILES: usize = native_media::VIEWER_SHARED_ENTRIES + 1;
    const BYTES: usize = 64 * 64 * 4;
    let mut data = vec![0; BYTES * TILES];
    for (index, tile) in data.as_chunks_mut::<BYTES>().0.iter_mut().enumerate() {
        let [lo, hi] = (index as u16).to_le_bytes();
        tile.as_chunks_mut::<4>().0.fill([lo, hi, 7, 255]);
    }
    let file = unmarked_temp_file(&data);
    let mut scene = Scene::new();
    scene.attach(Viewer::shared(2, TAB));
    for i in 0..TILES {
        let control = format!(
            "a=T,i={},f=32,t=f,s=64,v=64,O={},S={BYTES},C=1,q=2",
            i + 1,
            i * BYTES
        );
        scene.feed(0, &apc_b64(&control, &file.payload()));
    }
    let sent = shared_frame(&mut scene);
    let viewer = &scene.viewers[1];
    assert!((1..TILES).contains(&sent[&viewer.client].len()));
    let quads = viewer.kitty_quads();
    assert_eq!(quads.len(), TILES);
    for (quad, expected) in quads.iter().zip(data.as_chunks::<BYTES>().0) {
        assert!(quad.image.pixels == expected.as_slice());
    }
}

/// Send a frame, then check every shared viewer's media: each named file is
/// directly beneath that viewer's own directory, no transfer reaches it, and its
/// acknowledgement removed every staged file. Returns the paths each shared viewer was sent.
fn shared_frame(scene: &mut Scene) -> HashMap<ClientId, Vec<PathBuf>> {
    scene.frame();
    let mut sent = HashMap::new();
    for viewer in &scene.viewers {
        let Some(media) = &viewer.media else {
            continue;
        };
        let mut paths = Vec::new();
        for record in &scene.records[&viewer.client] {
            match record {
                GraphicsRecord::Residency { medium, data, .. } => {
                    assert_eq!(
                        *medium,
                        GraphicsMedium::SharedFile,
                        "viewer {}",
                        viewer.client
                    );
                    if data.is_empty() {
                        assert!(
                            !paths.is_empty()
                                && viewer.agreement.features & caps::SHARED_PARTS != 0
                        );
                        continue;
                    }
                    for path in data.split(|b| *b == 0) {
                        let path = PathBuf::from(std::str::from_utf8(path).unwrap());
                        assert_eq!(path.parent(), Some(media.path().as_path()));
                        paths.push(path);
                    }
                },
                GraphicsRecord::TransferChunk { .. } | GraphicsRecord::TransferCancel { .. } => {
                    panic!("viewer {} was sent a transfer: {record:?}", viewer.client)
                },
                _ => {},
            }
        }
        assert_eq!(
            media.staged(),
            Vec::<String>::new(),
            "viewer {} consumed its staged files",
            viewer.client
        );
        assert!(paths.iter().all(|path| !path.exists()));
        sent.insert(viewer.client, paths);
    }
    sent
}

/// Every viewer shows `expected`, and the same single Kitty quad within `pane`.
fn composed_alike(scene: &Scene, expected: &[Placement], pane: CellRect) -> Pixels {
    let first = scene.viewer();
    let quads = first.kitty_quads();
    assert_eq!(quads.len(), 1, "{:?}", first.placements());
    let first_quad = &quads[0];
    let quad = quad_pixels(first_quad);
    let bounds = first.pixels(pane);
    assert!(
        quad.0 >= bounds.0 && quad.1 >= bounds.1 && quad.2 <= bounds.2 && quad.3 <= bounds.3,
        "{quad:?} within {bounds:?}"
    );
    for viewer in &scene.viewers {
        assert_eq!(viewer.placements(), expected, "viewer {}", viewer.client);
        let quads = viewer.kitty_quads();
        assert_eq!(quads.len(), 1, "viewer {}", viewer.client);
        assert_eq!(quad_pixels(&quads[0]), quad, "viewer {}", viewer.client);
        assert_eq!(
            (quads[0].source_x, quads[0].source_y),
            (first_quad.source_x, first_quad.source_y),
            "viewer {}",
            viewer.client
        );
    }
    quad
}

#[test]
fn a_large_image_reaches_a_shared_viewer_as_a_file_and_composes_like_the_portable_viewer() {
    let shared = ClientId::new(2);
    let mut scene = Scene::new();
    scene.attach(Viewer::shared(2, TAB));
    // 256x256 RGBA reaches the shared-media threshold, so the shared viewer gets a staged file
    // and the portable viewer a chunked transfer of the same upload.
    let mut bytes = cup(1, 1);
    bytes.extend(kitty_apc(
        "a=T,f=32,s=256,v=256,i=4,C=1,q=2",
        &vec![33; 256 * 256 * 4],
    ));
    scene.feed(0, &bytes);
    let sent = shared_frame(&mut scene);
    let first = sent[&shared].clone();
    assert_eq!(first.len(), 1, "one staged file");
    finish_portable_image(&mut scene);
    // Wider and taller than the 20x10 pane: the writer clips its source to the pane's content.
    let clipped = (0, 0, 190, 180);
    let quad = composed_alike(&scene, &[((1, 1), clipped)], rect(0, 0, 20, 10));
    assert_eq!(quad, (10, 20, 200, 200));

    // The panes swap places: the image moves with its pane, and nothing stays behind.
    scene.place(0, rect(20, 0, 20, 10));
    scene.place(1, rect(0, 0, 20, 10));
    shared_frame(&mut scene);
    let quad = composed_alike(&scene, &[((21, 1), clipped)], rect(20, 0, 20, 10));
    assert_eq!(quad, (210, 20, 400, 200));

    // The pane widens until the image fits across it, then narrows back.
    scene.place(1, rect(0, 0, 10, 10));
    scene.place(0, rect(10, 0, 30, 10));
    shared_frame(&mut scene);
    let quad = composed_alike(&scene, &[((11, 1), (0, 0, 256, 180))], rect(10, 0, 30, 10));
    assert_eq!(quad, (110, 20, 110 + 256, 200));
    scene.place(0, rect(20, 0, 20, 10));
    scene.place(1, rect(0, 0, 20, 10));
    shared_frame(&mut scene);
    let quad = composed_alike(&scene, &[((21, 1), clipped)], rect(20, 0, 20, 10));
    assert_eq!(quad, (210, 20, 400, 200));

    // A line of output at the bottom scrolls the pane: the placement follows its line up.
    scene.feed(0, &cup(9, 0));
    scene.feed(0, b"\n");
    shared_frame(&mut scene);
    let quad = composed_alike(&scene, &[((21, 0), (0, 0, 190, 200))], rect(20, 0, 20, 10));
    assert_eq!(quad, (210, 0, 400, 200));

    // The other pane goes fullscreen: the hidden pane's placement is retired everywhere...
    scene.panes[0].shown = false;
    scene.place(1, rect(0, 0, 40, 10));
    shared_frame(&mut scene);
    for viewer in &scene.viewers {
        assert!(viewer.placements().is_empty(), "viewer {}", viewer.client);
        assert!(viewer.kitty_quads().is_empty(), "viewer {}", viewer.client);
    }
    // ...and comes back, identically, when it shows again.
    scene.place(1, rect(0, 0, 20, 10));
    scene.panes[0].shown = true;
    scene.repaint(0);
    shared_frame(&mut scene);
    composed_alike(&scene, &[((21, 0), (0, 0, 190, 200))], rect(20, 0, 20, 10));

    // A fresh shared attachment gets its own file: the first one was removed once consumed.
    let fresh = ClientId::new(3);
    scene.attach(Viewer::shared(3, TAB));
    let sent = shared_frame(&mut scene);
    assert_eq!(sent[&fresh].len(), 1, "the image is staged again");
    assert_ne!(sent[&fresh], first);
    composed_alike(&scene, &[((21, 0), (0, 0, 190, 200))], rect(20, 0, 20, 10));

    // Deleting the image takes it down for every viewer, whatever medium carried it.
    scene.feed(0, &kitty_apc("a=d,d=I,i=4,q=2", &[]));
    shared_frame(&mut scene);
    for viewer in &scene.viewers {
        assert!(viewer.placements().is_empty(), "viewer {}", viewer.client);
        assert!(viewer.kitty_quads().is_empty(), "viewer {}", viewer.client);
        assert!(
            viewer.state.graphics().resident_ids().is_empty(),
            "viewer {} retired the image",
            viewer.client
        );
    }
}

const SLOW: ClientId = ClientId::new(2);

/// The scene's viewer and a second one, which is held after one frame.
fn beside_a_slow_viewer(output: &[&[u8]]) -> Scene {
    let mut scene = Scene::new();
    scene.attach(Viewer::new(2, TAB, portable()));
    for bytes in output {
        scene.feed(0, bytes);
    }
    scene.frame();
    scene.held.insert(SLOW);
    scene
}

#[track_caller]
fn assert_same_picture(scene: &Scene, what: &str) {
    let [healthy, slow] = &scene.viewers[..] else {
        unreachable!()
    };
    let screen = |viewer: &Viewer| -> Vec<_> {
        (0..TAB.rows)
            .flat_map(|row| (0..TAB.cols).map(move |col| (row, col)))
            .map(|(row, col)| viewer.state.screen().cell(row, col))
            .collect()
    };
    for row in 0..TAB.rows {
        assert_eq!(slow.text(row), healthy.text(row), "{what}: row {row}");
    }
    assert!(screen(slow) == screen(healthy), "{what}: styles");
    assert_eq!(slow.placements(), healthy.placements(), "{what}");
    assert!(slow.sixel_canvas() == healthy.sixel_canvas(), "{what}");
}

#[test]
fn a_recovery_moves_scrolled_rows_and_keeps_a_sixel_that_did_not_change() {
    // A Sixel over rows 1 to 3 of the left pane.
    let mut scene = beside_a_slow_viewer(&[&cup(1, 1), &sixel(60, 9, (100, 0, 0)), &cup(8, 0)]);
    let full = scene.viewers[1].sixel_canvas();
    assert_eq!(full.len(), 60 * 54);
    for (row, sixels) in [(6, 0), (2, 1)] {
        scene.held.insert(SLOW);
        scene.feed(0, &cup(row, 15));
        scene.feed(0, b"line");
        scene.frame();
        scene.recover();
        assert_same_picture(&scene, "text beside the Sixel");
        assert_eq!(scene.viewers[1].sixel_canvas(), full);
        // The changed row, and only the slice of the image that writing it erased.
        assert_eq!(scene.carried[&SLOW], (0, 1), "row {row}");
        assert_eq!(scene.records[&SLOW].len(), sixels, "row {row}");
    }

    // The other pane scrolls by three lines meanwhile.
    for n in 0..TAB.rows {
        scene.feed(1, format!("\r\nline {n}").as_bytes());
    }
    scene.frame();
    scene.held.insert(SLOW);
    for n in 0..3 {
        scene.feed(1, format!("\r\nmore {n}").as_bytes());
        scene.frame();
    }
    scene.recover();
    assert_same_picture(&scene, "output beside the Sixel's pane");
    assert_eq!(scene.carried[&SLOW], (1, 3));
    assert!(scene.records[&SLOW].is_empty());

    // Text erased pixels while the viewer was held, though the cells read the same.
    scene.held.insert(SLOW);
    scene.feed(0, &cup(1, 1));
    scene.feed(0, b" ");
    scene.frame();
    scene.recover();
    assert_same_picture(&scene, "a hole in the Sixel");
    assert_eq!(scene.viewers[1].sixel_canvas().len(), full.len() - 10 * 20);
}

/// The viewer draws a Sixel at its own cell size, here over more cells than the server knows of.
#[test]
fn a_recovery_removes_all_of_a_sixel_that_reaches_beyond_its_cells() {
    let mut scene = Scene::new();
    let mut slow = Viewer::new(2, TAB, portable());
    slow.metrics = metrics(5, 10);
    slow.state.set_cell_size(5, 10);
    scene.attach(slow);
    scene.feed(0, &sixel(60, 9, (100, 0, 0)));
    scene.frame();
    assert_eq!(scene.viewers[1].sixel_canvas().len(), 60 * 54);
    scene.held.insert(SLOW);
    scene.feed(0, b"\x1b[2J");
    scene.frame();
    scene.recover();
    assert!(scene.viewers[1].sixel_canvas().is_empty());
}

/// Two viewers of a scene that changes at random, of which one is held at random. Whatever it
/// missed, its repaint leaves it showing what the other shows.
#[test]
fn a_recovery_shows_what_every_frame_would_have() {
    let (mut shifted, mut kept_sixels) = (0, 0);
    // Fixed seeds: a failure names the one that reproduces it.
    // The last three let one Sixel cover most of another.
    for seed in (1..=24_u64).chain([229, 583, 754]) {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut below = |limit: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % limit) as usize
        };
        let mut scene = beside_a_slow_viewer(&[]);
        scene.held.clear();
        for step in 0..120 {
            let pane = below(2);
            let (row, col) = (below(10), below(14));
            let mut bytes = cup(row, col);
            match below(16) {
                0 => bytes.extend(sixel(
                    10 + below(90),
                    1 + below(12),
                    (100, 0, below(100) as u8),
                )),
                1 => bytes = kitty_image(1 + below(3) as u32, row.min(7), col, below(200) as u8),
                2 => bytes.extend(b"\x1b[2J"),
                3 => bytes.extend(b"\x1b[2;7r\x1b[7;1H\n\nregion\x1b[r"),
                4 => bytes.extend(b"\x1b[2L"),
                5 => bytes.extend(b"   "),
                6 => {
                    scene.popups = vec![];
                    scene.repaint_all();
                },
                7 => {
                    let popup = rect(below(30), below(7), 8, 2);
                    scene.popups = scene.viewers.iter().map(|v| (v.client, popup)).collect();
                    scene.repaint_all();
                },
                8 => {
                    scene.floats = match below(2) {
                        0 => vec![],
                        _ => vec![Float {
                            rect: rect(below(25), below(6), 10, 3),
                            opacity: 100,
                        }],
                    };
                    scene.repaint_all();
                },
                9..=11 => bytes.extend(format!("e\u{301}\u{4e2d}{step}").as_bytes()),
                _ => {
                    bytes = cup(9, 0);
                    for n in 0..=below(4) {
                        bytes.extend(format!("\n\r\x1b[3{}m{step} {n}\x1b[m", n + 1).as_bytes());
                    }
                },
            }
            scene.feed(pane, &bytes);
            if below(3) > 0 {
                scene.held.insert(SLOW);
                scene.frame();
                continue;
            }
            let recovers = scene.states[&SLOW].skipped_frames().is_some();
            scene.recover();
            assert_same_picture(&scene, &format!("seed {seed}, step {step}"));
            let (shifts, rows) = scene.carried[&SLOW];
            shifted += usize::from(shifts > 0);
            kept_sixels +=
                usize::from(recovers && rows < 6 && !scene.viewers[1].sixel_canvas().is_empty());
        }
    }
    assert!(shifted > 50 && kept_sixels > 50, "{shifted} {kept_sixels}");
}
