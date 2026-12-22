//! Kitty placements and Sixel chunks under screen popups (toasts, menus, the palette and the
//! permission modal) in native frames. The writer cuts them for the client that sees each popup,
//! re-cuts a pane that did not render when its client's popups change, and leaves ANSI output
//! as it was.
use super::super::output_tests::{create_test_kitty_parts, kitty_chunk, store_test_kitty_image};
use super::*;
use crate::panes::kitty_graphics::store::InternalImageId;
use crate::panes::sixel::{SixelGrid, SixelImageStore};
use crate::ui::damage::CellRect;
use std::collections::BTreeMap;
use yinz_types::internal_ids::TerminalId;
use yinz_types::structured_render::GraphicsRecord;

const A: ClientId = ClientId::new(1);
const B: ClientId = ClientId::new(2);
const CELL: SizeInPixels = SizeInPixels {
    width: 10,
    height: 20,
};
/// The image's anchor and size: 60x60 pixels is 6 x 3 cells of `CELL`.
const ANCHOR: (usize, usize) = (2, 1);
const IMAGE_PX: usize = 60;

fn pane() -> PaneId {
    PaneId::Terminal(TerminalId::new(1))
}

fn rect(x: usize, y: usize, cols: usize, rows: usize) -> CellRect {
    CellRect { x, y, cols, rows }
}

fn intersects(a: CellRect, b: CellRect) -> bool {
    a.x < b.x + b.cols && b.x < a.x + a.cols && a.y < b.y + b.rows && b.y < a.y + a.rows
}

/// The cells a placement or Sixel chunk of `width` x `height` pixels at a cell covers.
fn footprint(x: u32, y: u32, width: u32, height: u32, cell: SizeInPixels) -> CellRect {
    rect(
        x as usize,
        y as usize,
        (width as usize).div_ceil(cell.width),
        (height as usize).div_ceil(cell.height),
    )
}

/// A placement as the client holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Live {
    cell_x: u32,
    cell_y: u32,
    source: (u32, u32, u32, u32),
}

/// What one native client holds after applying each frame's records in wire order.
#[derive(Default)]
struct Viewer {
    placements: BTreeMap<(u64, u64), Live>,
    /// Host image id to its width, from residencies.
    images: BTreeMap<u64, u32>,
}

impl Viewer {
    fn apply(&mut self, records: &[GraphicsRecord]) {
        for record in records {
            match record {
                GraphicsRecord::Residency { id, width, .. } => {
                    self.images.insert(*id, *width);
                },
                GraphicsRecord::DeleteImage { id } => {
                    self.images.remove(id);
                    self.placements.retain(|(image, _), _| image != id);
                },
                GraphicsRecord::DeletePlacement {
                    image_id,
                    placement_id,
                } => {
                    self.placements.remove(&(*image_id, *placement_id));
                },
                GraphicsRecord::Placement {
                    image_id,
                    placement_id,
                    cell_x,
                    cell_y,
                    source_x,
                    source_y,
                    source_width,
                    source_height,
                    ..
                } => {
                    self.placements.insert(
                        (*image_id, *placement_id),
                        Live {
                            cell_x: *cell_x,
                            cell_y: *cell_y,
                            source: (*source_x, *source_y, *source_width, *source_height),
                        },
                    );
                },
                _ => {},
            }
        }
    }

    /// Placements of the host image whose raster is `width` pixels wide.
    fn of_width(&self, width: u32) -> Vec<Live> {
        self.placements
            .iter()
            .filter(|((image, _), _)| self.images.get(image) == Some(&width))
            .map(|(_, live)| *live)
            .collect()
    }

    fn footprints(&self, cell: SizeInPixels) -> Vec<CellRect> {
        self.placements
            .values()
            .map(|live| footprint(live.cell_x, live.cell_y, live.source.2, live.source.3, cell))
            .collect()
    }
}

fn whole_image() -> Live {
    Live {
        cell_x: ANCHOR.0 as u32,
        cell_y: ANCHOR.1 as u32,
        source: (0, 0, IMAGE_PX as u32, IMAGE_PX as u32),
    }
}

fn sixel_footprints(records: &[GraphicsRecord]) -> Vec<CellRect> {
    records
        .iter()
        .inspect(|record| {
            if let GraphicsRecord::SixelChunk {
                pixel_width,
                pixel_height,
                ..
            } = record
            {
                assert!(
                    *pixel_width > 0 && *pixel_height > 0,
                    "an empty Sixel slice is never sent: {record:?}"
                );
            }
        })
        .filter_map(|record| match record {
            GraphicsRecord::SixelChunk {
                cell_x,
                cell_y,
                pixel_width,
                pixel_height,
                ..
            } => Some(footprint(
                *cell_x,
                *cell_y,
                *pixel_width,
                *pixel_height,
                CELL,
            )),
            _ => None,
        })
        .collect()
}

/// One pane holding a Kitty image and a Sixel of the same size at `ANCHOR`, shown to native
/// clients A and B through production `Output` passes.
struct Scene {
    kitty: super::super::output_tests::KittyTestParts,
    sixels: Rc<RefCell<SixelImageStore>>,
    image: InternalImageId,
    sixel: usize,
    /// Owns the Sixel image in the store; dropping it reaps the image.
    _sixel_grid: SixelGrid,
    states: HashMap<ClientId, NativeRenderState>,
    viewers: HashMap<ClientId, Viewer>,
}

/// What one pass draws for each client beyond the pane.
#[derive(Default)]
struct Pass {
    /// Whether the image pane renders this pass.
    render: bool,
    popups: Vec<(ClientId, CellRect)>,
    /// Overlay images: client, chunk and the cell size it was built with, added after the
    /// popups recorded before it in `popups_before` entries of `popups`.
    overlays: Vec<(ClientId, usize, KittyImageChunk, SizeInPixels)>,
    /// Panes each client's tab shows; `None` shows the image pane.
    visible: Option<HashSet<PaneId>>,
}

impl Scene {
    fn new() -> Self {
        let kitty = create_test_kitty_parts();
        let image = store_test_kitty_image(&kitty.0, IMAGE_PX as u32, IMAGE_PX as u32);
        let sixels = Rc::new(RefCell::new(SixelImageStore::default()));
        let mut grid = SixelGrid::new(Rc::new(RefCell::new(Some(CELL))), sixels.clone());
        grid.start_image(None, vec![], vec![]);
        // Ten bands of six rows, each 60 columns wide.
        for byte in "#1;2;100;0;0#1".bytes().chain(
            std::iter::repeat_n("!60~-", IMAGE_PX / 6)
                .collect::<String>()
                .into_bytes(),
        ) {
            grid.handle_byte(byte);
        }
        assert!(grid.end_image(0, 0).is_some());
        let sixel = grid.image_coordinates().next().unwrap().0;
        Scene {
            kitty,
            sixels,
            image,
            sixel,
            _sixel_grid: grid,
            states: HashMap::from([
                (A, NativeRenderState::default()),
                (B, NativeRenderState::default()),
            ]),
            viewers: HashMap::from([(A, Viewer::default()), (B, Viewer::default())]),
        }
    }

    fn output(&self, session_cell: SizeInPixels) -> Output {
        let mut output = Output::new(
            self.sixels.clone(),
            Rc::new(RefCell::new(Some(session_cell))),
            true,
            true,
            self.kitty.0.clone(),
            Rc::new(RefCell::new(HashMap::new())),
            self.kitty.2.clone(),
            Rc::new(RefCell::new(HashMap::new())),
            Rc::new(RefCell::new(HashMap::new())),
        );
        output.add_clients(
            &HashSet::from([A, B]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        for client in [A, B] {
            set_image_pane(&mut output, client, pane(), 40, 12);
        }
        output
    }

    fn kitty_chunk(&self) -> KittyImageChunk {
        KittyImageChunk {
            source_px_width: IMAGE_PX,
            source_px_height: IMAGE_PX,
            dest_cells: (6, 3),
            ..kitty_chunk(self.image, 1, ANCHOR.0, ANCHOR.1)
        }
    }

    fn sixel_chunk(&self) -> SixelImageChunk {
        SixelImageChunk {
            drawn_size: None,
            cell_x: ANCHOR.0,
            cell_y: ANCHOR.1,
            sixel_image_pixel_x: 0,
            sixel_image_pixel_y: 0,
            sixel_image_pixel_width: IMAGE_PX,
            sixel_image_pixel_height: IMAGE_PX,
            sixel_image_id: self.sixel,
        }
    }

    /// Run one pass at the session cell size and return each client's graphics records.
    fn pass(&mut self, pass: Pass) -> HashMap<ClientId, Vec<GraphicsRecord>> {
        self.pass_at(pass, CELL)
    }

    fn pass_at(
        &mut self,
        pass: Pass,
        session_cell: SizeInPixels,
    ) -> HashMap<ClientId, Vec<GraphicsRecord>> {
        let mut output = self.output(session_cell);
        // Toasts, menus and the palette paint cells, so each client has a frame.
        output
            .add_character_chunks_to_multiple_clients(
                vec![CharacterChunk::new(vec![TerminalCharacter::new('x')], 0, 9)],
                [A, B].into_iter(),
                None,
            )
            .unwrap();
        if pass.render {
            output.add_sixel_image_chunks_to_multiple_clients(
                pane(),
                vec![self.sixel_chunk()],
                [A, B].into_iter(),
                None,
            );
            output.add_kitty_image_chunks_to_multiple_clients(
                pane(),
                vec![self.kitty_chunk()],
                [A, B].into_iter(),
                None,
            );
        }
        let mut overlays = pass.overlays.into_iter().peekable();
        for (index, (client, popup)) in pass.popups.iter().enumerate() {
            while let Some((_, _, chunk, cell)) =
                overlays.next_if(|(c, before, _, _)| *c == *client && *before == index)
            {
                output.add_overlay_kitty_image(*client, pane(), chunk, cell);
            }
            output.add_native_popup(*client, *popup, false);
        }
        for (client, _, chunk, cell) in overlays {
            output.add_overlay_kitty_image(client, pane(), chunk, cell);
        }
        let visible = pass.visible.unwrap_or_else(|| HashSet::from([pane()]));
        for client in [A, B] {
            output.set_kitty_visible_panes(client, visible.clone());
        }
        let size = Size { cols: 40, rows: 12 };
        let frames = output.serialize_native(
            &mut self.states,
            &HashMap::from([(A, size), (B, size)]),
            &HashMap::new(),
        );
        [A, B]
            .into_iter()
            .map(|client| {
                let records = decode(&frames[&client]).unwrap().graphics();
                self.viewers.get_mut(&client).unwrap().apply(&records);
                (client, records)
            })
            .collect()
    }
}

#[test]
fn native_graphics_popup_cuts_images_only_for_the_client_that_sees_it() {
    // A toast at the top right, a context menu in the middle, a permission modal over the left
    // half and a palette covering most of the image: each is only a popup rect to the writer.
    for (kind, popup) in [
        ("toast", rect(6, 0, 6, 2)),
        ("context menu", rect(3, 2, 3, 1)),
        ("permission modal", rect(0, 0, 5, 5)),
        ("palette", rect(3, 1, 10, 2)),
    ] {
        let mut scene = Scene::new();
        let records = scene.pass(Pass {
            render: true,
            popups: vec![(A, popup)],
            ..Default::default()
        });
        let a = &scene.viewers[&A];
        assert!(
            !a.placements.is_empty(),
            "{kind}: the uncovered part of the image stays placed"
        );
        for cells in a.footprints(CELL) {
            assert!(
                !intersects(cells, popup),
                "{kind}: placement {cells:?} shows through {popup:?}"
            );
        }
        let sixels = sixel_footprints(&records[&A]);
        assert!(!sixels.is_empty(), "{kind}: the uncovered Sixel is sent");
        for cells in sixels {
            assert!(
                !intersects(cells, popup),
                "{kind}: Sixel {cells:?} shows through {popup:?}"
            );
        }
        assert_eq!(
            scene.viewers[&B].of_width(IMAGE_PX as u32),
            vec![whole_image()],
            "{kind}: a client without the popup keeps the whole image"
        );
        assert_eq!(
            sixel_footprints(&records[&B]),
            vec![rect(ANCHOR.0, ANCHOR.1, 6, 3)],
            "{kind}: a client without the popup gets the whole Sixel"
        );
    }
}

#[test]
fn native_graphics_popup_recuts_clean_panes_and_restores_them_when_it_leaves() {
    let mut scene = Scene::new();
    let menu = rect(4, 2, 4, 3);
    scene.pass(Pass {
        render: true,
        ..Default::default()
    });
    assert_eq!(scene.viewers[&A].of_width(60), vec![whole_image()]);

    // A menu opens after the session cell size changes. The clean pane's retained
    // chunks still use the cell size of the original render.
    let records = scene.pass_at(
        Pass {
            popups: vec![(A, menu)],
            ..Default::default()
        },
        SMALL_CELL,
    );
    assert!(
        records[&A]
            .iter()
            .any(|record| matches!(record, GraphicsRecord::Placement { .. })),
        "the uncut placement is re-placed as fragments: {:?}",
        records[&A]
    );
    assert!(
        !records[&A]
            .iter()
            .any(|record| matches!(record, GraphicsRecord::Residency { .. })),
        "re-cutting re-places fragments without retransmitting pixels"
    );
    assert!(sixel_footprints(&records[&A]).is_empty());
    let a = &scene.viewers[&A];
    // The strip above the menu is one original 20-pixel row tall.
    assert!(a.placements.values().any(|p| p.source == (0, 0, 60, 20)));
    for cells in a.footprints(CELL) {
        assert!(!intersects(cells, menu), "{cells:?} shows through the menu");
    }
    assert!(
        records[&B].is_empty(),
        "B's popups did not change: {:?}",
        records[&B]
    );
    assert_eq!(scene.viewers[&B].of_width(60), vec![whole_image()]);

    // The same popup again changes nothing.
    let records = scene.pass(Pass {
        popups: vec![(A, menu)],
        ..Default::default()
    });
    assert!(records[&A].is_empty(), "{:?}", records[&A]);

    // The menu moves, then closes; the pane never renders.
    let moved = rect(2, 1, 2, 1);
    scene.pass(Pass {
        popups: vec![(A, moved)],
        ..Default::default()
    });
    for cells in scene.viewers[&A].footprints(CELL) {
        assert!(
            !intersects(cells, moved),
            "{cells:?} shows through {moved:?}"
        );
    }
    scene.pass(Pass::default());
    assert_eq!(
        scene.viewers[&A].of_width(60),
        vec![whole_image()],
        "the uncut placement returns when the popup leaves"
    );
}

#[test]
fn native_graphics_popup_does_not_recut_hidden_panes() {
    let mut scene = Scene::new();
    scene.pass(Pass {
        render: true,
        ..Default::default()
    });
    let records = scene.pass(Pass {
        visible: Some(HashSet::new()),
        ..Default::default()
    });
    assert!(records[&A]
        .iter()
        .any(|record| matches!(record, GraphicsRecord::DeletePlacement { .. })));
    assert!(scene.viewers[&A].placements.is_empty());
    // Shown again without rendering (its retained chunks went with it), a popup change places
    // nothing: a pane that is shown again renders.
    let records = scene.pass(Pass {
        popups: vec![(A, rect(0, 0, 3, 3))],
        ..Default::default()
    });
    assert!(records[&A].is_empty(), "{:?}", records[&A]);
    assert!(scene.viewers[&A].placements.is_empty());
}

#[test]
fn native_graphics_popup_recut_skips_a_freed_raster() {
    let mut scene = Scene::new();
    scene.pass(Pass {
        render: true,
        ..Default::default()
    });
    scene.kitty.0.borrow_mut().remove_image(scene.image);
    let records = scene.pass(Pass {
        popups: vec![(A, rect(3, 2, 2, 1))],
        ..Default::default()
    });
    assert!(
        records[&A]
            .iter()
            .any(|record| matches!(record, GraphicsRecord::DeleteImage { .. })),
        "{:?}",
        records[&A]
    );
    assert!(
        !records[&A]
            .iter()
            .any(|record| matches!(record, GraphicsRecord::Placement { .. })),
        "no fragment of a freed raster is placed: {:?}",
        records[&A]
    );
    assert!(scene.viewers[&A].placements.is_empty());
}

/// The palette's quota image: 80x32 pixels, 10 x 2 cells of 8x16 at (2, 2).
fn quota_chunk(image: InternalImageId) -> KittyImageChunk {
    KittyImageChunk {
        source_px_width: 80,
        source_px_height: 32,
        dest_cells: (10, 2),
        ..kitty_chunk(image, 99, 2, 2)
    }
}

const SMALL_CELL: SizeInPixels = SizeInPixels {
    width: 8,
    height: 16,
};

#[test]
fn native_graphics_popup_palette_quota_image_is_cut_only_by_later_popups() {
    let mut scene = Scene::new();
    let quota = store_test_kitty_image(&scene.kitty.0, 80, 32);
    let palette = rect(0, 0, 20, 8);
    // Recorded after the palette's own popup, the quota image is not cut by it.
    scene.pass(Pass {
        render: true,
        popups: vec![(A, palette)],
        overlays: vec![(A, 1, quota_chunk(quota), SMALL_CELL)],
        ..Default::default()
    });
    assert_eq!(
        scene.viewers[&A].of_width(80),
        vec![Live {
            cell_x: 2,
            cell_y: 2,
            source: (0, 0, 80, 32)
        }]
    );
    assert!(
        scene.viewers[&A].of_width(60).is_empty(),
        "the palette covers the pane image"
    );
}

#[test]
fn native_graphics_popup_overlay_cut_uses_its_own_cell_size() {
    // A's cells are 8x16; B reported 10x20 last, so the session cell size is B's. A permission
    // modal paints after A's palette and covers columns 7..17.
    let mut scene = Scene::new();
    let quota = store_test_kitty_image(&scene.kitty.0, 80, 32);
    let modal = rect(7, 0, 10, 8);
    scene.pass_at(
        Pass {
            render: true,
            popups: vec![(A, rect(0, 0, 20, 8)), (A, modal)],
            overlays: vec![(A, 1, quota_chunk(quota), SMALL_CELL)],
            ..Default::default()
        },
        CELL,
    );
    // Columns 2..7 stay at A's 8 pixels each, not the session's 10.
    assert_eq!(
        scene.viewers[&A].of_width(80),
        vec![Live {
            cell_x: 2,
            cell_y: 2,
            source: (0, 0, 40, 32)
        }]
    );
    for live in scene.viewers[&A].of_width(80) {
        let cells = footprint(
            live.cell_x,
            live.cell_y,
            live.source.2,
            live.source.3,
            SMALL_CELL,
        );
        assert!(!intersects(cells, modal), "{cells:?} under the modal");
    }
}

#[test]
fn native_graphics_popup_recut_keeps_this_frames_overlay_images() {
    let mut scene = Scene::new();
    let quota = store_test_kitty_image(&scene.kitty.0, 80, 32);
    // The pane image sits below the palette's bottom edge, where a toast later arrives.
    let palette = rect(0, 0, 20, 1);
    let overlay = || vec![(A, 1, quota_chunk(quota), SMALL_CELL)];
    scene.pass(Pass {
        render: true,
        popups: vec![(A, palette)],
        overlays: overlay(),
        ..Default::default()
    });
    let quota_live = scene.viewers[&A].of_width(80);
    assert_eq!(quota_live.len(), 1);
    // A toast slides in after the palette: the clean pane is re-cut while the palette, and its
    // quota image, are painted again.
    // The last toast covers part of the pane image's first row, above the quota image.
    for toast in [rect(30, 10, 5, 1), rect(28, 9, 7, 2), rect(5, 1, 3, 1)] {
        let records = scene.pass(Pass {
            popups: vec![(A, palette), (A, toast)],
            overlays: overlay(),
            ..Default::default()
        });
        assert_eq!(
            scene.viewers[&A].of_width(80),
            quota_live,
            "the quota image stays placed: {:?}",
            records[&A]
        );
        for cells in scene.viewers[&A].footprints(CELL) {
            assert!(!intersects(cells, toast), "{cells:?} under {toast:?}");
        }
    }
}

#[test]
fn native_graphics_popup_ansi_output_is_byte_identical() {
    // An ANSI Kitty and Sixel host holds pane images, a palette quota overlay and a toast.
    // Native clients with popups of their own, and the overlay bookkeeping, leave its bytes
    // and the output's dirtiness as they were.
    const ANSI: ClientId = ClientId::new(3);
    let render = |with_native: bool| {
        let scene = Scene::new();
        let quota = store_test_kitty_image(&scene.kitty.0, 80, 32);
        let mut output = Output::new(
            scene.sixels.clone(),
            Rc::new(RefCell::new(Some(CELL))),
            true,
            true,
            scene.kitty.0.clone(),
            Rc::new(RefCell::new(HashMap::from([(ANSI, true)]))),
            scene.kitty.2.clone(),
            Rc::new(RefCell::new(HashMap::from([(ANSI, true)]))),
            Rc::new(RefCell::new(HashMap::new())),
        );
        let clients: Vec<ClientId> = if with_native {
            vec![ANSI, A, B]
        } else {
            vec![ANSI]
        };
        output.add_clients(
            &clients.iter().copied().collect(),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        output
            .add_character_chunks_to_multiple_clients(
                vec![CharacterChunk::new(vec![TerminalCharacter::new('x')], 0, 9)],
                clients.iter().copied(),
                None,
            )
            .unwrap();
        output.add_sixel_image_chunks_to_multiple_clients(
            pane(),
            vec![scene.sixel_chunk()],
            clients.iter().copied(),
            None,
        );
        output.add_kitty_image_chunks_to_multiple_clients(
            pane(),
            vec![scene.kitty_chunk()],
            clients.iter().copied(),
            None,
        );
        for client in &clients {
            set_image_pane(&mut output, *client, pane(), 40, 12);
            output.add_native_popup(*client, rect(0, 0, 20, 8), true);
            output.add_overlay_kitty_image(*client, pane(), quota_chunk(quota), SMALL_CELL);
            output.add_native_popup(*client, rect(3, 1, 6, 2), false);
        }
        let dirty = output.is_dirty();
        let mut states: HashMap<ClientId, NativeRenderState> = clients
            .iter()
            .filter(|client| **client != ANSI)
            .map(|client| (*client, NativeRenderState::default()))
            .collect();
        let native = output.serialize_native(&mut states, &HashMap::new(), &HashMap::new());
        assert_eq!(native.len(), clients.len() - 1);
        (dirty, output.serialize().unwrap().remove(&ANSI).unwrap())
    };
    let (dirty, ansi) = render(false);
    assert!(dirty);
    assert!(
        ansi.contains("\u{1b}_G"),
        "the Kitty image reaches the ANSI host"
    );
    assert!(ansi.contains("\u{1b}P"), "the Sixel reaches the ANSI host");
    assert_eq!(render(true), (dirty, ansi));

    // The overlay image alone still makes the output dirty for the ANSI host.
    let scene = Scene::new();
    let quota = store_test_kitty_image(&scene.kitty.0, 80, 32);
    let mut output = scene.output(CELL);
    output.add_overlay_kitty_image(A, pane(), quota_chunk(quota), SMALL_CELL);
    assert!(output.is_dirty());
}

#[test]
fn native_graphics_placeholder_cells_are_blank_for_kitty_clients() {
    use crate::panes::grid::Grid;
    use crate::panes::kitty_graphics::KittyApcInterceptor;
    use crate::panes::kitty_test_support::{
        apc_b64, feed_bytes, placeholder_cells, PlaceholderCell, PlaceholderColor,
    };
    use yinz_types::data::{Palette, Style};
    let scene = Scene::new();
    let cell = Rc::new(RefCell::new(Some(CELL)));
    let mut grid = Grid::new(
        4,
        12,
        Rc::new(RefCell::new(Palette::default())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(LinkHandler::new())),
        cell,
        scene.sixels.clone(),
        scene.kitty.0.clone(),
        Style::default(),
        false,
        true,
        true,
        true,
        false,
    );
    // A virtual placement of 4 x 2 cells, materialised by placeholder cells with diacritics.
    let mut bytes = apc_b64(
        "a=T,f=24,s=40,v=40,i=7,U=1,c=4,r=2,q=2",
        &[200; 40 * 40 * 3],
    );
    for row in 0..2 {
        bytes.extend_from_slice(format!("\x1b[{};2H", row + 1).as_bytes());
        bytes.extend_from_slice(
            placeholder_cells(
                PlaceholderColor::Indexed(7),
                None,
                &(0..4)
                    .map(|column| PlaceholderCell::at(row, column))
                    .collect::<Vec<_>>(),
            )
            .as_bytes(),
        );
    }
    feed_bytes(
        &mut grid,
        &mut vte::Parser::new(),
        &mut KittyApcInterceptor::new(),
        &bytes,
    );
    let (chunks, _, _, kitty) = grid.render(0, 0, &Style::default()).unwrap().unwrap();
    assert!(!kitty.is_empty(), "the run resolves to placements");
    let mut output = scene.output(CELL);
    output
        .add_character_chunks_to_client(A, chunks, None)
        .unwrap();
    output.add_kitty_image_chunks_to_client(A, pane(), kitty, None);
    let mut states = HashMap::from([(A, NativeRenderState::default())]);
    let frames = output.serialize_native(
        &mut states,
        &HashMap::from([(A, Size { cols: 12, rows: 4 })]),
        &HashMap::new(),
    );
    let view = decode(&frames[&A]).unwrap();
    assert!(view.graphics().iter().any(|record| matches!(
        record,
        GraphicsRecord::Placement {
            cell_x: 1,
            cell_y: 0,
            ..
        }
    )));
    assert!(
        view.clusters().is_empty(),
        "no cluster entry is spent on placeholders"
    );
    let mut placeholders = 0;
    for (row, cells) in view.rows() {
        for (offset, cell) in cells.iter().enumerate() {
            let column = row.x0 as usize + offset;
            if row.y < 2 && (1..5).contains(&column) {
                placeholders += 1;
                assert_eq!(cell.character(), ' ', "row {} column {column}", row.y);
                assert_eq!(cell.cluster_id(), None);
            }
            assert_ne!(cell.character(), PLACEHOLDER);
        }
    }
    assert_eq!(placeholders, 8);
}

#[test]
fn native_graphics_a_repainted_attachment_gets_each_image_once() {
    // A new attachment's targeted repaint renders its panes again into the output that the
    // pass already rendered them into, so their image chunks arrive twice.
    let mut scene = Scene::new();
    let mut output = scene.output(CELL);
    output
        .add_character_chunks_to_multiple_clients(
            vec![CharacterChunk::new(vec![TerminalCharacter::new('x')], 0, 9)],
            [A].into_iter(),
            None,
        )
        .unwrap();
    for _ in 0..2 {
        output.add_sixel_image_chunks_to_client(A, pane(), vec![scene.sixel_chunk()], None);
        output.add_kitty_image_chunks_to_client(A, pane(), vec![scene.kitty_chunk()], None);
    }
    output.mark_host_display_cleared_for_client(A);
    let frames = output.serialize_native(
        &mut scene.states,
        &HashMap::from([(A, Size { cols: 40, rows: 12 })]),
        &HashMap::new(),
    );
    let records = decode(&frames[&A]).unwrap().graphics();
    let count = |kind: fn(&GraphicsRecord) -> bool| records.iter().filter(|r| kind(r)).count();
    assert_eq!(
        count(|r| matches!(r, GraphicsRecord::Placement { .. })),
        1,
        "{records:?}"
    );
    assert_eq!(
        count(|r| matches!(r, GraphicsRecord::SixelChunk { .. })),
        1,
        "{records:?}"
    );
}
