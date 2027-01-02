use super::*;

#[test]
fn native_sixel_damage_intersects_the_same_source_crop_as_a_full_repaint() {
    let crop = |(image_width, image_height), x, y, width, height| {
        sixel_crop_size(
            &SixelImageChunk {
                sixel_image_pixel_x: x,
                sixel_image_pixel_y: y,
                sixel_image_pixel_width: width,
                sixel_image_pixel_height: height,
                ..Default::default()
            },
            SizeInPixels {
                width: image_width,
                height: image_height,
            },
        )
        .map(|size| (size.width, size.height))
    };
    let square = (6000, 6000);
    let (width, height) = crop(square, 0, 0, 6000, 6000).unwrap();
    assert_eq!((width, height), (6000, 4369));
    assert_eq!(crop(square, 0, height - 9, width, 20), Some((width, 9)));
    assert_eq!(crop(square, 0, height, width, 20), None);
    assert_eq!(crop(square, 250, height + 1, 10, 20), None);

    let wide = (12_000, 4000);
    let (width, height) = crop(wide, 0, 0, 12_000, 4000).unwrap();
    assert_eq!((width, height), (10_000, 2621));
    assert_eq!(crop(wide, width - 8, height - 5, 40, 12), Some((8, 5)));
    assert_eq!(crop(wide, width, 0, 40, 12), None);

    assert_eq!(crop((10, 12_000), 0, 9999, 10, 20), Some((10, 1)));
}

#[test]
fn native_disabled_styled_underlines_keep_default_color() {
    let mut palette = [None; 256];
    palette[1] = Some(AnsiCode::RgbCode((10, 20, 30)));
    let styles = CharacterStyles {
        underline_color: Some(AnsiCode::NamedColor(NamedColor::Red)),
        ..DEFAULT_STYLES
    };
    let cell = wire_style(styles, Some(&palette), false);
    assert_eq!(WireColor::unpack(cell.underline_color), WireColor::Default);
}

#[test]
fn shared_uploads_survive_until_the_frame_is_acknowledged() {
    let directory = tempfile::tempdir().unwrap();
    let root = MediaRoot::open(directory.path()).unwrap();
    let budget = MediaBudget::viewer();
    let first = root
        .write_image(&[1], budget.try_reserve(1).unwrap())
        .unwrap();
    let second = root
        .write_image(&[2], budget.try_reserve(1).unwrap())
        .unwrap();
    let first_path = first.path();
    let second_path = second.path();
    let mut state = NativeRenderState {
        seq: 2,
        media: vec![(1, Retained::File(first)), (2, Retained::File(second))],
        ..Default::default()
    };
    assert!(state.acknowledge(1));
    assert!(!first_path.exists());
    assert!(second_path.exists());
    assert!(!state.acknowledge(3));
    assert!(second_path.exists());
    assert!(state.acknowledge(2));
    assert!(!second_path.exists());
    assert_eq!(budget.usage(), MediaUsage::default());
}

mod budget {
    use super::*;
    use crate::panes::kitty_graphics::{
        parser::{DecodedImage, KittyFormat},
        store::{InternalImageId, ScaledImageKey},
    };
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation as caps,
        structured_render::{decode, GeometryRecord, GraphicsMedium, GraphicsRecord, PaneRect},
    };

    const IMAGE: usize = 256 * 256 * 4;

    /// An image shown at a placement uid, with its square side in pixels.
    type Shown = (InternalImageId, u64, u32);

    fn pane(id: u32) -> PaneId {
        PaneId::Terminal(TerminalId::new(id))
    }

    fn shared(root: &MediaRoot, budget: MediaBudget) -> NativeRenderState {
        NativeRenderState::negotiated(
            caps::Agreement {
                media: caps::INLINE | caps::SHARED,
                ..Default::default()
            },
            Some(root.clone()),
            Some(budget),
        )
    }

    fn image(side: u32, shade: u8) -> DecodedImage {
        DecodedImage {
            bytes: vec![shade; (side * side * 4) as usize],
            width: side,
            height: side,
            format: KittyFormat::Rgba32,
        }
    }

    fn chunk(internal_image_id: InternalImageId, placement_uid: u64, side: u32) -> KittyImageChunk {
        KittyImageChunk {
            // A uid 100 higher is a new placement at the same position.
            cell_x: (placement_uid % 100) as usize * 4,
            cell_y: 1,
            internal_image_id,
            source_px_x: 0,
            source_px_y: 0,
            source_px_width: side as usize,
            source_px_height: side as usize,
            cell_offset_x: 0,
            cell_offset_y: 0,
            z_index: 0,
            dest_cells: (3, 2),
            variant_key: ScaledImageKey {
                source: crate::panes::sixel::PixelRect::new(0, 0, side as usize, side as usize),
                size: (side as usize, side as usize),
            },
            scaled_px: None,
            placement_uid,
        }
    }

    #[test]
    fn repeated_passes_keep_distinct_slices_in_their_original_order() {
        let left = KittyImageChunk {
            source_px_width: 16,
            ..chunk(1, 1, 64)
        };
        let right = KittyImageChunk {
            source_px_x: 48,
            cell_x: left.cell_x + 3,
            ..left
        };
        let other = chunk(1, 2, 64);
        for parts in [vec![left, other], vec![right, other, left]] {
            for copies in 1..=2 {
                let frame = without_repeats(parts.repeat(copies), |chunk| chunk.placement_uid);
                assert_eq!(frame, parts);
            }
        }
    }

    struct Scene {
        output: Output,
        states: HashMap<ClientId, NativeRenderState>,
        _dir: tempfile::TempDir,
        root: MediaRoot,
        /// What each viewer's client has seen of its transfers, checked on every frame.
        wire: HashMap<ClientId, Wire>,
    }

    #[derive(Debug, Default)]
    struct Frame {
        shared: Vec<std::path::PathBuf>,
        inline: usize,
        placements: usize,
        cells: bool,
        seq: u64,
        /// The encoded length of the whole frame.
        bytes: usize,
        cleared: bool,
        /// (transfer id, offset, length) of every chunk.
        chunks: Vec<(u64, u32, usize)>,
        cancels: Vec<u64>,
        /// Wire ids named by transfer residencies.
        transfers: Vec<u64>,
        /// Inline residency and chunk bytes, the part bounded by the frame allowance.
        media: usize,
        /// Concatenated chunk data per transfer id.
        data: HashMap<u64, Vec<u8>>,
    }

    impl Frame {
        fn first_chunks(&self) -> Vec<u64> {
            self.chunks
                .iter()
                .filter(|(_, offset, _)| *offset == 0)
                .map(|(id, _, _)| *id)
                .collect()
        }
    }

    /// The wire rules a client enforces: first chunks carry strictly increasing ids,
    /// continuations and cancels name a started incomplete transfer, offsets follow
    /// each other, and a transfer residency names a transfer its frame completed.
    /// It also models what the viewer shows: each host image's first byte (its shade) and
    /// the image each live placement shows.
    #[derive(Default)]
    struct Wire {
        highest: u64,
        incomplete: HashMap<u64, (u32, u32)>,
        first_bytes: HashMap<u64, u8>,
        images: HashMap<u64, u8>,
        shown: HashMap<u64, u64>,
    }

    impl Wire {
        fn check(&mut self, cleared: bool, records: &[GraphicsRecord], root: &MediaRoot) {
            if cleared {
                self.incomplete.clear();
                self.shown.clear();
            }
            let mut completed = HashSet::new();
            for record in records {
                match record {
                    GraphicsRecord::TransferChunk {
                        transfer_id,
                        total,
                        offset,
                        data,
                    } => {
                        assert!(!data.is_empty(), "empty chunk of {transfer_id}");
                        if *offset == 0 {
                            self.first_bytes.insert(*transfer_id, data[0]);
                        }
                        let received = match self.incomplete.get(transfer_id) {
                            Some(&(declared, received)) => {
                                assert_eq!(declared, *total);
                                assert_eq!(
                                    received, *offset,
                                    "chunk of {transfer_id} out of order"
                                );
                                received
                            },
                            None => {
                                assert!(
                                    *transfer_id > self.highest,
                                    "first chunk of {transfer_id} after {}",
                                    self.highest
                                );
                                assert_eq!(*offset, 0);
                                self.highest = *transfer_id;
                                0
                            },
                        };
                        let received = received + data.len() as u32;
                        assert!(received <= *total);
                        if received == *total {
                            self.incomplete.remove(transfer_id);
                            completed.insert(*transfer_id);
                        } else {
                            self.incomplete.insert(*transfer_id, (*total, received));
                        }
                    },
                    GraphicsRecord::TransferCancel { transfer_id } => {
                        assert!(
                            self.incomplete.remove(transfer_id).is_some(),
                            "cancel of unstarted or complete transfer {transfer_id}"
                        );
                    },
                    GraphicsRecord::Residency {
                        id: host_id,
                        medium: GraphicsMedium::Transfer,
                        data,
                        ..
                    } => {
                        let id = u64::from_le_bytes(data.as_slice().try_into().unwrap());
                        assert!(completed.remove(&id), "residency of incomplete {id}");
                        self.images.insert(*host_id, self.first_bytes[&id]);
                    },
                    GraphicsRecord::Residency {
                        id,
                        medium: GraphicsMedium::SharedFile,
                        byte_len,
                        data,
                        ..
                    } => {
                        let pixels = root.read_image(data, *byte_len as usize).unwrap();
                        self.images.insert(*id, pixels[0]);
                    },
                    GraphicsRecord::Residency { id, data, .. } => {
                        self.images.insert(*id, data[0]);
                    },
                    GraphicsRecord::Placement {
                        image_id,
                        placement_id,
                        ..
                    } => {
                        self.shown.insert(*placement_id, *image_id);
                    },
                    GraphicsRecord::DeletePlacement { placement_id, .. } => {
                        self.shown.remove(placement_id);
                    },
                    GraphicsRecord::DeleteImage { id } => {
                        self.images.remove(id);
                        self.shown.retain(|_, image| image != id);
                    },
                    _ => {},
                }
            }
            assert!(completed.is_empty(), "unconsumed transfers {completed:?}");
        }

        /// The shades of the images the viewer's placements show, sorted.
        fn visible(&self) -> Vec<u8> {
            let mut shades: Vec<u8> = self
                .shown
                .values()
                .filter_map(|image| self.images.get(image).copied())
                .collect();
            shades.sort_unstable();
            shades
        }
    }

    impl Scene {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = MediaRoot::open(dir.path()).unwrap();
            let output = Output::default();
            *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
                width: 10,
                height: 20,
            });
            Self {
                output,
                states: HashMap::new(),
                _dir: dir,
                root,
                wire: HashMap::new(),
            }
        }

        fn viewer(&mut self, id: ClientId, budget: MediaBudget) {
            let state = shared(&self.root, budget);
            self.add(id, state);
        }

        /// A forwarded viewer: chunked media, no shared root, `allowance` bytes per frame.
        fn portable(&mut self, id: ClientId, budget: MediaBudget, allowance: usize) {
            let mut state = NativeRenderState::negotiated(
                caps::Agreement {
                    media: caps::INLINE | caps::CHUNKED,
                    ..Default::default()
                },
                None,
                Some(budget),
            );
            state.frame_media = Some(allowance);
            self.add(id, state);
        }

        fn add(&mut self, id: ClientId, state: NativeRenderState) {
            self.states.insert(id, state);
            self.output.add_clients(
                &HashSet::from([id]),
                Rc::new(RefCell::new(LinkHandler::new())),
                None,
            );
            self.output
                .kitty_host_capabilities
                .borrow_mut()
                .insert(id, true);
        }

        fn store(&self, side: u32, shade: u8) -> InternalImageId {
            self.output
                .kitty_image_store
                .borrow_mut()
                .store_image(image(side, shade))
                .unwrap()
        }

        fn replace(&self, old: InternalImageId, side: u32, shade: u8) -> InternalImageId {
            self.output
                .kitty_image_store
                .borrow_mut()
                .replace_image(old, image(side, shade))
                .unwrap()
        }

        /// One render of `pane` showing `placements` to every viewer.
        fn render(&mut self, pane_id: PaneId, placements: &[Shown]) -> HashMap<ClientId, Frame> {
            self.render_panes(&[(pane_id, placements)])
        }

        /// One frame in which each listed pane renders its placements.
        fn render_panes(&mut self, panes: &[(PaneId, &[Shown])]) -> HashMap<ClientId, Frame> {
            self.render_with(panes, |_, _| {})
        }

        /// Like `render_panes`, with `extra` adding more to each viewer's frame.
        fn render_with(
            &mut self,
            panes: &[(PaneId, &[Shown])],
            mut extra: impl FnMut(&mut Output, ClientId),
        ) -> HashMap<ClientId, Frame> {
            let ids: Vec<_> = self.states.keys().copied().collect();
            for id in ids {
                extra(&mut self.output, id);
                self.output.client_character_chunks.insert(
                    id,
                    vec![CharacterChunk::new(vec![TerminalCharacter::new('Z')], 0, 0)],
                );
                self.output.set_native_geometry(
                    id,
                    GeometryRecord {
                        panes: (0..3)
                            .map(|index| PaneRect {
                                y: index * 8,
                                cols: 120,
                                rows: 8,
                                ..Default::default()
                            })
                            .collect(),
                    },
                    (1..=3)
                        .map(|id| NativePaneScroll {
                            header_rows: 0,
                            pane: pane(id),
                            supervisor: None,
                            state: None,
                        })
                        .collect(),
                );
                for &(pane_id, placements) in panes {
                    self.output.add_kitty_image_chunks_to_client(
                        id,
                        pane_id,
                        placements
                            .iter()
                            .map(|&(image, uid, side)| KittyImageChunk {
                                cell_y: 1 + (pane_id.legacy_parts().0 as usize - 1) * 8,
                                ..chunk(image, uid, side)
                            })
                            .collect(),
                        None,
                    );
                }
            }
            self.output
                .serialize_native(&mut self.states, &HashMap::new(), &HashMap::new())
                .into_iter()
                .map(|(id, bytes)| {
                    assert!(bytes.len() <= yinz_ipc_frame_limit());
                    let view = decode(&bytes).unwrap();
                    let header = view.header();
                    let mut frame = Frame {
                        cells: view.rows().any(|(_, cells)| cells[0].character() == 'Z'),
                        seq: header.seq,
                        bytes: bytes.len(),
                        cleared: header.full_repaint() || header.clear(),
                        ..Default::default()
                    };
                    let records = view.graphics();
                    self.wire
                        .entry(id)
                        .or_default()
                        .check(frame.cleared, &records, &self.root);
                    for record in records {
                        match record {
                            GraphicsRecord::Residency {
                                medium: GraphicsMedium::SharedFile,
                                data,
                                ..
                            } => frame.shared.push(String::from_utf8(data).unwrap().into()),
                            GraphicsRecord::Residency {
                                medium: GraphicsMedium::Transfer,
                                data,
                                ..
                            } => frame
                                .transfers
                                .push(u64::from_le_bytes(data.as_slice().try_into().unwrap())),
                            GraphicsRecord::Residency { data, .. } => {
                                frame.inline += 1;
                                frame.media += data.len();
                            },
                            GraphicsRecord::Placement { .. } => frame.placements += 1,
                            GraphicsRecord::TransferChunk {
                                transfer_id,
                                offset,
                                data,
                                ..
                            } => {
                                frame.chunks.push((transfer_id, offset, data.len()));
                                frame.media += data.len();
                                frame.data.entry(transfer_id).or_default().extend(data);
                            },
                            GraphicsRecord::TransferCancel { transfer_id } => {
                                frame.cancels.push(transfer_id)
                            },
                            _ => {},
                        }
                    }
                    (id, frame)
                })
                .collect()
        }

        fn render_one(&mut self, viewer: ClientId, pane_id: PaneId, placements: &[Shown]) -> Frame {
            self.render(pane_id, placements).remove(&viewer).unwrap()
        }

        fn ack_last(&mut self, id: ClientId) -> BTreeSet<PaneId> {
            let seq = self.states[&id].seq;
            self.ack(id, seq)
        }

        fn ack(&mut self, id: ClientId, seq: u64) -> BTreeSet<PaneId> {
            NativeRenderState::acknowledge_recipient(&mut self.states, &mut HashMap::new(), id, seq)
        }
    }

    // Mirrors yinz_ipc::MAX_IPC_FRAME_LEN, which this crate does not depend on.
    fn yinz_ipc_frame_limit() -> usize {
        64 * 1024 * 1024
    }

    #[test]
    fn a_local_tiled_frame_stages_all_placements_together_and_releases_on_ack() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::shared_viewer();
        scene.viewer(viewer, budget.clone());
        // Several panes each contribute a grid of tiles in one controlled pass.
        let tiles: Vec<_> = (0..54)
            .map(|i| (scene.store(256, i + 1), u64::from(i % 18) + 1, 256))
            .collect();
        let frames = scene.render_panes(&[
            (pane(1), &tiles[..18]),
            (pane(2), &tiles[18..36]),
            (pane(3), &tiles[36..]),
        ]);
        let frame = &frames[&viewer];
        assert_eq!(frame.placements, tiles.len());
        assert_eq!(frame.shared.len(), tiles.len());
        assert_eq!(scene.wire[&viewer].visible(), (1..=54).collect::<Vec<_>>());
        assert_eq!(budget.usage().bytes, tiles.len() * IMAGE);
        assert!(scene.ack_last(viewer).is_empty());
        assert!(frame.shared.iter().all(|path| !path.exists()));
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn a_tiled_replacement_waits_for_the_previous_frames_slots_as_a_set() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(22, 22 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let mut tiles: Vec<_> = (1..=18).map(|i| (scene.store(256, 1), i, 256)).collect();
        tiles.push((scene.store(128, 1), 19, 128));
        let first = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(first.placements, tiles.len());
        for (image, uid, side) in &mut tiles {
            *image = scene.replace(*image, *side, 2);
            *uid += 100;
        }
        let waiting = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(
            (waiting.placements, waiting.inline, waiting.shared.len()),
            (0, 0, 0)
        );
        assert_eq!(scene.wire[&viewer].visible(), vec![1; tiles.len()]);
        // An intervening render without an ACK still has the same partial budget.
        let waiting = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(waiting.placements, 0);
        assert_eq!(scene.ack(viewer, first.seq), BTreeSet::from([pane(1)]));
        let complete = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(complete.placements, tiles.len());
        assert_eq!(scene.wire[&viewer].visible(), vec![2; tiles.len()]);
        scene.ack_last(viewer);
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn a_tiled_replacement_progresses_while_another_pane_keeps_files_in_flight() {
        for direct_ack in [false, true] {
            let mut scene = Scene::new();
            let viewer = ClientId::new(1);
            // Both 2.25 MiB tiles fit in 5 MiB, but only one fits alongside
            // the other pane's 1 MiB file. Keep one such file past each ACK.
            let budget = MediaBudget::new(8, 5 * 1024 * 1024);
            scene.viewer(viewer, budget.clone());
            let mut tiles = [(scene.store(768, 1), 1, 768), (scene.store(768, 1), 2, 768)];
            scene.render_one(viewer, pane(2), &tiles);
            scene.ack_last(viewer);
            let mut other = scene.store(512, 3);
            let first = scene.render_one(viewer, pane(1), &[(other, 1, 512)]);
            for (image, uid, side) in &mut tiles {
                *image = scene.replace(*image, *side, 2);
                *uid += 100;
            }
            let waiting = scene.render_one(viewer, pane(2), &tiles);
            assert_eq!(waiting.placements, 0);
            other = scene.replace(other, 512, 4);
            scene.render_one(viewer, pane(1), &[(other, 1, 512)]);
            if direct_ack {
                assert!(scene
                    .states
                    .get_mut(&viewer)
                    .unwrap()
                    .acknowledge(first.seq));
            } else {
                assert_eq!(scene.ack(viewer, first.seq), BTreeSet::from([pane(2)]));
            }
            let progress = scene.render_one(viewer, pane(2), &tiles);
            assert_eq!(progress.placements, 1);
            assert_eq!(scene.wire[&viewer].visible(), [1, 2, 4]);

            other = scene.replace(other, 512, 5);
            scene.render_one(viewer, pane(1), &[(other, 1, 512)]);
            assert_eq!(scene.ack(viewer, progress.seq), BTreeSet::from([pane(2)]));
            let complete = scene.render_one(viewer, pane(2), &tiles);
            assert_eq!(complete.placements, 1);
            assert_eq!(scene.wire[&viewer].visible(), [2, 2, 5]);
            assert!(scene.ack_last(viewer).is_empty());
            assert_eq!(budget.usage(), MediaUsage::default());
        }
    }

    #[test]
    fn deferred_placements_each_hold_one_matching_picture_in_reverse_key_order() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        scene.viewer(viewer, MediaBudget::new(3, 3 * IMAGE));
        // All the UIDs below place a picture at the same position. The
        // original 301 remains live until the replacement at that key waits.
        let original = [1, 101, 301].map(|uid| (scene.store(256, 1), uid, 256));
        scene.render_one(viewer, pane(1), &original);
        let new = [201, 301, 401, 501].map(|uid| (scene.store(256, 2), uid, 256));
        let frame = scene.render_one(viewer, pane(1), &new);
        assert_eq!(frame.placements, 0);
        assert_eq!(scene.wire[&viewer].visible(), [1, 1, 1]);
        let hosts = scene.output.kitty_host_state.borrow();
        let held = &hosts[&viewer].held;
        assert_eq!(held.len(), 3);
        for (placement_uid, previous) in [(201, 101), (301, 301), (401, 1)] {
            let key = KittyChunkKey {
                pane_id: pane(1),
                placement_uid,
                sub_index: 0,
            };
            assert_eq!(held[&key].shown.geometry.placement_uid, previous);
        }
    }

    #[test]
    fn new_tiles_fill_the_remaining_budget_without_waiting_for_unrelated_images() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(20, 20 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let other: Vec<_> = (1..=5).map(|i| (scene.store(256, 1), i, 256)).collect();
        let new: Vec<_> = (1..=18).map(|i| (scene.store(256, 2), i, 256)).collect();
        let first = scene.render_one(viewer, pane(1), &other);
        let second = scene.render_one(viewer, pane(2), &new);
        assert_eq!(second.placements, 15);
        assert_eq!(budget.usage().entries, 20);
        assert_eq!(scene.ack(viewer, first.seq), BTreeSet::from([pane(2)]));
        let retry = scene.render_one(viewer, pane(2), &new);
        assert_eq!(retry.placements, 3);
        scene.ack_last(viewer);
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn a_batch_that_cannot_fit_still_stages_in_order_and_shares_duplicate_tiles() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(17, IMAGE * 17);
        scene.viewer(viewer, budget.clone());
        let mut tiles: Vec<_> = (1..=18)
            .map(|i| (scene.store(256, i), u64::from(i), 256))
            .collect();
        tiles.push((tiles[0].0, 19, 256));
        let frame = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(frame.shared.len(), 17);
        assert_eq!(frame.placements, 18);
        assert_eq!(
            scene.wire[&viewer].visible(),
            [1].into_iter().chain(1..=17).collect::<Vec<_>>()
        );
        assert_eq!(scene.ack_last(viewer), BTreeSet::from([pane(1)]));
        assert_eq!(budget.usage(), MediaUsage::default());
        let retry = scene.render_one(viewer, pane(1), &tiles);
        assert_eq!(retry.shared.len(), 1);
        assert_eq!(
            scene.wire[&viewer].visible(),
            [1].into_iter().chain(1..=18).collect::<Vec<_>>()
        );
        assert!(scene.ack_last(viewer).is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_withheld_acks_defer_repeated_replacement_within_budget() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(32, 3 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let mut image = scene.store(256, 1);
        let mut staged = Vec::new();
        for shade in 2..=6u8 {
            let frame = scene
                .render(pane(1), &[(image, 1, 256)])
                .remove(&viewer)
                .unwrap();
            assert!(frame.cells && frame.inline == 0, "{frame:?}");
            let usage = budget.usage();
            assert!(usage.entries <= 3 && usage.bytes <= 3 * IMAGE, "{usage:?}");
            if staged.len() < 3 {
                assert_eq!((frame.shared.len(), frame.placements), (1, 1), "{frame:?}");
                staged.extend(frame.shared);
            } else {
                // Deferred: the cells still arrive, the image waits for an ACK.
                assert_eq!((frame.shared.len(), frame.placements), (0, 0), "{frame:?}");
                assert_eq!(scene.wire[&viewer].visible(), [3]);
            }
            image = scene.replace(image, 256, shade);
        }
        assert!(staged.iter().all(|path| path.is_file()));
        assert_eq!(
            budget.usage(),
            MediaUsage {
                entries: 3,
                bytes: 3 * IMAGE
            }
        );
        let state = &scene.states[&viewer];
        assert_eq!(state.deferred_panes, BTreeSet::from([pane(1)]));
        let seq = state.seq;
        assert_eq!(scene.ack(viewer, seq), BTreeSet::from([pane(1)]));
        assert!(staged.iter().all(|path| !path.exists()));
        assert_eq!(budget.usage(), MediaUsage::default());
        // Re-rendering the returned pane now carries the latest image as a shared file.
        let frame = scene
            .render(pane(1), &[(image, 1, 256)])
            .remove(&viewer)
            .unwrap();
        assert_eq!(
            (frame.shared.len(), frame.placements, frame.inline),
            (1, 1, 0)
        );
        assert!(scene.states[&viewer].deferred_panes.is_empty());
        assert_eq!(scene.wire[&viewer].visible(), [6]);
        assert_eq!(scene.wire[&viewer].images.len(), 1);
    }

    #[test]
    fn deferred_redraw_keeps_a_matching_picture_only_while_it_is_needed() {
        for change in ["ack", "hidden", "removed", "freed", "moved", "too large"] {
            let mut scene = Scene::new();
            let viewer = ClientId::new(1);
            scene.viewer(viewer, MediaBudget::new(1, IMAGE));
            let old = scene.store(256, 1);
            scene.render_one(viewer, pane(1), &[(old, 1, 256)]);
            let new = scene.replace(old, 256, 2);
            scene.render_one(viewer, pane(1), &[(new, 101, 256)]);
            // Neither an unrelated pane nor a new placement ID is a reason to flash blank.
            scene.render_one(viewer, pane(2), &[]);
            assert_eq!(scene.wire[&viewer].visible(), [1], "{change}");
            match change {
                "ack" => {
                    assert_eq!(scene.ack_last(viewer), BTreeSet::from([pane(1)]));
                    scene.render_one(viewer, pane(1), &[(new, 101, 256)]);
                    assert_eq!(scene.wire[&viewer].visible(), [2]);
                },
                "hidden" => {
                    scene.render_with(&[], |output, id| {
                        output.set_kitty_visible_panes(id, HashSet::from([pane(2)]));
                    });
                },
                "removed" => {
                    scene.render_one(viewer, pane(1), &[]);
                },
                "freed" => {
                    scene
                        .output
                        .kitty_image_store
                        .borrow_mut()
                        .remove_image(new);
                    scene.render_panes(&[]);
                },
                "moved" => {
                    scene.render_one(viewer, pane(1), &[(new, 102, 256)]);
                },
                "too large" => {
                    let larger = scene.replace(new, 512, 3);
                    scene.render_one(viewer, pane(1), &[(larger, 101, 512)]);
                },
                _ => unreachable!(),
            }
            if change != "ack" {
                assert!(scene.wire[&viewer].visible().is_empty(), "{change}");
            }
            let hosts = scene.output.kitty_host_state.borrow();
            assert!(hosts[&viewer].held.is_empty(), "{change}");
            assert!(hosts[&viewer].freed.is_empty(), "{change}");
        }
    }

    #[test]
    fn render_negotiation_large_replacement_within_one_round_trip_is_deferred_not_inline() {
        // PR1 scenario 1: replaced twice before the first ACK arrives.
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(32, 3 * 1024 * 1024 / 2);
        scene.viewer(viewer, budget.clone());
        let first = scene.store(512, 1);
        let frame = scene
            .render(pane(1), &[(first, 1, 512)])
            .remove(&viewer)
            .unwrap();
        assert_eq!(frame.shared.len(), 1);
        let second = scene.replace(first, 512, 2);
        let frame = scene
            .render(pane(1), &[(second, 1, 512)])
            .remove(&viewer)
            .unwrap();
        assert_eq!((frame.shared.len(), frame.inline), (0, 0), "{frame:?}");
        let third = scene.replace(second, 512, 3);
        let frame = scene
            .render(pane(1), &[(third, 1, 512)])
            .remove(&viewer)
            .unwrap();
        assert_eq!((frame.shared.len(), frame.inline), (0, 0), "{frame:?}");
        assert_eq!(budget.usage().entries, 1);
        let seq = scene.states[&viewer].seq;
        assert_eq!(scene.ack(viewer, seq), BTreeSet::from([pane(1)]));
        let frame = scene
            .render(pane(1), &[(third, 1, 512)])
            .remove(&viewer)
            .unwrap();
        assert_eq!(
            (frame.shared.len(), frame.inline, frame.placements),
            (1, 0, 1)
        );
    }

    #[test]
    fn render_negotiation_viewers_stage_one_image_from_their_own_budgets() {
        // PR1 scenarios 2 and 3: each viewer pays for its own copy, and one stalled
        // viewer at its limit cannot change another viewer's staging.
        let mut scene = Scene::new();
        let viewers = [1, 2, 3].map(ClientId::new);
        let budgets = viewers.map(|_| MediaBudget::new(32, 2 * IMAGE));
        for (viewer, budget) in viewers.iter().zip(&budgets) {
            scene.viewer(*viewer, budget.clone());
        }
        let first = scene.store(256, 1);
        let frames = scene.render(pane(1), &[(first, 1, 256)]);
        let mut paths = HashSet::new();
        for viewer in viewers {
            assert_eq!(frames[&viewer].shared.len(), 1);
            paths.insert(frames[&viewer].shared[0].clone());
        }
        assert_eq!(paths.len(), 3);
        let mut image = first;
        // Viewer 1 never ACKs; viewers 2 and 3 ACK every frame.
        for shade in 2..=5u8 {
            image = scene.replace(image, 256, shade);
            let frames = scene.render(pane(1), &[(image, 1, 256)]);
            assert_eq!(frames[&viewers[0]].shared.len(), usize::from(shade == 2));
            for viewer in &viewers[1..] {
                assert_eq!(frames[viewer].shared.len(), 1, "{shade}");
                let seq = scene.states[viewer].seq;
                scene.ack(*viewer, seq);
                assert_eq!(
                    budgets[viewer.get() as usize - 1].usage(),
                    MediaUsage::default()
                );
            }
            assert_eq!(budgets[0].usage().bytes, 2 * IMAGE);
        }
    }

    #[test]
    fn render_negotiation_ack_classification_releases_only_consumed_media() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(1, 4 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let first = scene.store(256, 1);
        let second = scene.store(256, 2);
        let frame = scene
            .render(pane(1), &[(first, 1, 256)])
            .remove(&viewer)
            .unwrap();
        let path = frame.shared[0].clone();
        let staged_at = scene.states[&viewer].seq;
        let frame = scene
            .render(pane(2), &[(second, 2, 256)])
            .remove(&viewer)
            .unwrap();
        assert!(frame.shared.is_empty());
        let high = scene.states[&viewer].seq;
        // Future, stale and unknown ACKs release nothing and return no panes.
        for (owner, seq) in [
            (viewer, high + 1),
            (viewer, staged_at - 1),
            (ClientId::new(9), high),
        ] {
            assert!(scene.ack(owner, seq).is_empty());
            assert!(path.is_file());
        }
        assert_eq!(scene.ack(viewer, staged_at), BTreeSet::from([pane(2)]));
        assert!(!path.exists());
        // A duplicate releases nothing more.
        assert!(scene.ack(viewer, staged_at).is_empty());
        assert!(scene.ack(viewer, high).is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_image_above_the_shared_limit_is_dropped_not_inline() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(4, 2 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let large = scene.store(512, 1);
        let frame = scene
            .render(pane(1), &[(large, 1, 512)])
            .remove(&viewer)
            .unwrap();
        assert_eq!(
            (frame.shared.len(), frame.inline, frame.placements),
            (0, 0, 0)
        );
        assert!(frame.cells);
        assert!(scene.states[&viewer].deferred_panes.is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
        // A portable viewer from before chunking keeps inline delivery, unbudgeted.
        let mut portable = NativeRenderState::negotiated(
            Default::default(),
            None,
            Some(MediaBudget::new(4, 2 * IMAGE)),
        );
        assert_eq!(
            portable.stage_image(transfer_image(1), &vec![0; 4 * IMAGE]),
            Staging::Inline
        );
        assert_eq!(portable.media_usage(), MediaUsage::default());
        // A chunked viewer sends what its budget can hold as a transfer and drops the rest.
        let mut chunked = NativeRenderState::negotiated(
            caps::Agreement {
                media: caps::INLINE | caps::CHUNKED,
                ..Default::default()
            },
            None,
            Some(MediaBudget::new(4, 2 * IMAGE)),
        );
        assert_eq!(
            chunked.stage_image(transfer_image(1), &vec![0; 4 * IMAGE]),
            Staging::Dropped
        );
        assert_eq!(
            chunked.stage_image(transfer_image(2), &vec![0; 2 * IMAGE]),
            Staging::Transfer
        );
        assert_eq!(
            chunked.media_usage(),
            MediaUsage {
                entries: 1,
                bytes: 2 * IMAGE
            }
        );
    }

    fn transfer_image(id: InternalImageId) -> TransferImage {
        TransferImage {
            key: (id, None),
            raster_revision: 0,
            width: 1,
            height: 1,
        }
    }

    #[test]
    fn render_negotiation_deferral_drops_a_stale_placement_at_the_key() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        scene.viewer(viewer, MediaBudget::new(1, 4 * IMAGE));
        let first = scene.store(256, 1);
        let second = scene.store(256, 2);
        scene.render(pane(1), &[(first, 1, 256)]);
        // The same placement now shows a different image that the budget defers.
        scene.render(pane(1), &[(second, 1, 256)]);
        let state = &scene.states[&viewer];
        assert_eq!(state.deferred_panes, BTreeSet::from([pane(1)]));
        assert!(scene.output.kitty_host_state.borrow()[&viewer]
            .live_placements
            .is_empty());
        // The same deferred image in a second pane of one frame retries with that pane too.
        scene.render_panes(&[
            (pane(1), &[(second, 1, 256)]),
            (pane(2), &[(second, 2, 256)]),
        ]);
        assert_eq!(
            scene.states[&viewer].deferred_panes,
            BTreeSet::from([pane(1), pane(2)])
        );
    }

    #[test]
    fn render_negotiation_seal_and_removal_interleavings_release_exactly_once() {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        let budget = MediaBudget::new(32, 4 * IMAGE);
        scene.viewer(viewer, budget.clone());
        let images: Vec<_> = (1..=4u8).map(|shade| scene.store(256, shade)).collect();
        let mut paths = Vec::new();
        for (uid, image) in images.iter().enumerate() {
            let frame = scene
                .render(pane(1), &[(*image, uid as u64, 256)])
                .remove(&viewer)
                .unwrap();
            paths.push((scene.states[&viewer].seq, frame.shared[0].clone()));
        }
        // The fifth image defers, then a seal trims the prefix to the second frame.
        let fifth = scene.store(256, 5);
        scene.render(pane(2), &[(fifth, 9, 256)]);
        let high = paths[1].0;
        let mut prefix = scene.states.remove(&viewer).unwrap();
        prefix.retain_prefix(high);
        assert!(prefix.deferred_panes.is_empty());
        assert!(paths[..2].iter().all(|(_, path)| path.is_file()));
        assert!(paths[2..].iter().all(|(_, path)| !path.exists()));
        let mut retired = HashMap::from([(viewer, prefix)]);
        let mut active = HashMap::new();
        // Above the sealed high mark: nothing. Inside it: exactly the covered file.
        for (seq, released) in [(high + 1, 0), (paths[0].0, 1), (paths[0].0, 1), (high, 2)] {
            assert!(NativeRenderState::acknowledge_recipient(
                &mut active,
                &mut retired,
                viewer,
                seq
            )
            .is_empty());
            assert_eq!(
                paths[..2].iter().filter(|(_, path)| !path.exists()).count(),
                released
            );
        }
        assert_eq!(budget.usage(), MediaUsage::default());
        // Removing a viewer with deferred images returns its whole budget.
        let other = ClientId::new(2);
        let other_budget = MediaBudget::new(1, 4 * IMAGE);
        scene.viewer(other, other_budget.clone());
        scene.render(pane(1), &[(images[0], 1, 256), (images[1], 2, 256)]);
        assert_eq!(other_budget.usage().entries, 1);
        assert!(!scene.states[&other].deferred_panes.is_empty());
        retired.remove(&viewer);
        scene.states.remove(&other);
        assert_eq!(other_budget.usage(), MediaUsage::default());
        // An ACK for a removed client is a no-op.
        assert!(scene.ack(other, 1).is_empty());
    }

    // Chunked portable delivery: transfers paced by ACKs under each viewer's budget.

    /// A 256 KiB image needs three frames at this allowance.
    const ALLOWANCE: usize = 100_000;

    fn portable_scene(budget: MediaBudget, allowance: usize) -> (Scene, ClientId) {
        let mut scene = Scene::new();
        let viewer = ClientId::new(1);
        scene.portable(viewer, budget, allowance);
        (scene, viewer)
    }

    fn assert_portable(frame: &Frame, allowance: usize) {
        assert!(frame.shared.is_empty(), "portable frames carry no paths");
        assert!(frame.media <= allowance, "{} > {allowance}", frame.media);
    }

    #[test]
    fn render_negotiation_portable_large_image_splits_into_acked_frames() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let image = scene.store(256, 7);
        let mut assembled: Vec<u8> = Vec::new();
        let mut frames = Vec::new();
        loop {
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
            assert_portable(&frame, ALLOWANCE);
            assert_eq!(frame.inline, 0);
            assert_eq!(frame.chunks.len(), 1, "{frame:?}");
            assembled.extend(frame.data.values().flatten());
            if let [id] = frame.transfers.as_slice() {
                assert_eq!(frame.placements, 1);
                assert_eq!(frame.chunks[0].0, *id);
                frames.push(frame);
                break;
            }
            assert_eq!(frame.placements, 0);
            frames.push(frame);
            // Without an ACK, a re-render carries no further chunk.
            let stalled = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
            assert!(stalled.chunks.is_empty() && stalled.transfers.is_empty());
            assert_eq!(scene.ack_last(viewer), BTreeSet::from([pane(1)]));
        }
        assert_eq!(frames.len(), IMAGE.div_ceil(ALLOWANCE));
        assert_eq!(assembled, vec![7; IMAGE]);
        // The completing frame's ACK returns the lease.
        assert_eq!(budget.usage().entries, 1);
        assert!(scene.ack_last(viewer).is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_100_mib_image_stays_within_the_frame_limit() {
        use yinz_runtime::native_media::{MAX_SHARED_IMAGE_BYTES, PORTABLE_FRAME_MEDIA_BYTES};
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), PORTABLE_FRAME_MEDIA_BYTES);
        let image = scene.store(5120, 3);
        let mut received = 0;
        let mut frames = 0;
        loop {
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, 5120)]);
            assert_portable(&frame, PORTABLE_FRAME_MEDIA_BYTES);
            frames += 1;
            received += frame.media;
            assert_eq!(
                budget.usage(),
                MediaUsage {
                    entries: 1,
                    bytes: MAX_SHARED_IMAGE_BYTES
                }
            );
            if !frame.transfers.is_empty() {
                assert_eq!(frame.placements, 1);
                break;
            }
            scene.ack_last(viewer);
        }
        assert_eq!(received, MAX_SHARED_IMAGE_BYTES);
        assert_eq!(frames, 13);
        scene.ack_last(viewer);
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_threshold_images_are_never_inline() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), 3 * 64 * 64 * 4);
        let large = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(1), &[(large, 1, 256)]);
        assert_eq!((frame.inline, frame.chunks.len()), (0, 1));
        scene.ack_last(viewer);
        // Small images ride inline while they fit the frame's allowance; the rest is chunked.
        let small: Vec<_> = (0..4u8).map(|shade| scene.store(64, 10 + shade)).collect();
        let shown: Vec<Shown> = small
            .iter()
            .enumerate()
            .map(|(uid, image)| (*image, 10 + uid as u64, 64))
            .collect();
        let frame = scene.render_one(viewer, pane(2), &shown);
        assert_eq!(frame.inline, 3, "{frame:?}");
        assert_eq!(frame.chunks.len(), 0, "the allowance is spent: {frame:?}");
        assert_eq!(frame.placements, 3);
        assert_eq!(frame.media, 3 * 64 * 64 * 4);
        // The fourth waits as a transfer for the ACK of the frame that spent the allowance.
        assert_eq!(scene.ack_last(viewer), BTreeSet::from([pane(1), pane(2)]));
        let frame = scene.render_one(viewer, pane(2), &shown);
        assert_eq!(
            (frame.inline, frame.chunks.len(), frame.transfers.len()),
            (0, 1, 1)
        );
    }

    #[test]
    fn render_negotiation_portable_non_acking_reader_gets_one_chunk_frame() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let image = scene.store(256, 1);
        let other = scene.store(256, 2);
        let mut chunk_frames = 0;
        for _ in 0..6 {
            let frames =
                scene.render_panes(&[(pane(1), &[(image, 1, 256)]), (pane(2), &[(other, 2, 256)])]);
            let frame = &frames[&viewer];
            assert!(frame.cells);
            chunk_frames += usize::from(!frame.chunks.is_empty());
        }
        assert_eq!(chunk_frames, 1);
        let usage = budget.usage();
        assert_eq!(usage.entries, 2, "both transfers hold leases while waiting");
        // A stale, duplicate or future ACK opens nothing.
        let seq = scene.states[&viewer].seq;
        assert!(scene.ack(viewer, seq + 1).is_empty());
        assert!(scene.ack(viewer, 0).is_empty());
    }

    #[test]
    fn render_negotiation_portable_withheld_acks_defer_replacement_within_budget() {
        let budget = MediaBudget::new(32, IMAGE);
        let (mut scene, viewer) = portable_scene(budget.clone(), PORTABLE_FRAME_MEDIA_BYTES_TEST);
        let mut image = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        assert_eq!((frame.transfers.len(), frame.placements), (1, 1));
        for shade in 2..=5u8 {
            image = scene.replace(image, 256, shade);
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
            assert!(frame.cells);
            assert_eq!(
                (
                    frame.inline,
                    frame.chunks.len(),
                    frame.transfers.len(),
                    frame.placements
                ),
                (0, 0, 0, 0),
                "deferred, never inline: {frame:?}"
            );
            let usage = budget.usage();
            assert!(usage.entries <= 1 && usage.bytes <= IMAGE, "{usage:?}");
        }
        assert_eq!(
            scene.states[&viewer].deferred_panes,
            BTreeSet::from([pane(1)])
        );
        // The completing frame's ACK releases its lease and retries the deferred pane.
        let completed = scene.states[&viewer].seq - 4;
        assert_eq!(scene.ack(viewer, completed), BTreeSet::from([pane(1)]));
        assert_eq!(budget.usage(), MediaUsage::default());
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        assert_eq!((frame.transfers.len(), frame.placements), (1, 1));
        assert_eq!(frame.data.values().next().unwrap()[0], 5);
    }

    /// Large enough for a 256 KiB image in one frame.
    const PORTABLE_FRAME_MEDIA_BYTES_TEST: usize = 2 * IMAGE;

    #[test]
    fn render_negotiation_shared_and_portable_viewers_keep_their_own_media_and_budgets() {
        let mut scene = Scene::new();
        let (local, remote) = (ClientId::new(1), ClientId::new(2));
        let budgets = [local, remote].map(|_| MediaBudget::new(32, IMAGE));
        scene.viewer(local, budgets[0].clone());
        scene.portable(remote, budgets[1].clone(), PORTABLE_FRAME_MEDIA_BYTES_TEST);
        let mut image = scene.store(256, 1);
        let frames = scene.render(pane(1), &[(image, 1, 256)]);
        let [file] = frames[&local].shared.as_slice() else {
            panic!("expected one shared file")
        };
        let file = file.clone();
        assert!(frames[&local].chunks.is_empty() && frames[&local].transfers.is_empty());
        assert!(frames[&remote].shared.is_empty());
        assert_eq!(frames[&remote].transfers, [1]);
        // Neither viewer's ACK releases the other's media.
        scene.ack_last(remote);
        assert_eq!(budgets[1].usage(), MediaUsage::default());
        assert!(file.is_file());
        assert_eq!(budgets[0].usage().bytes, IMAGE);
        scene.ack_last(local);
        assert!(!file.exists());
        // The remote viewer stalls; the local one keeps staging from its own budget.
        for shade in 2..=4u8 {
            image = scene.replace(image, 256, shade);
            let frames = scene.render(pane(1), &[(image, 1, 256)]);
            assert_eq!(frames[&local].shared.len(), 1, "{shade}");
            scene.ack_last(local);
            assert_eq!(budgets[0].usage(), MediaUsage::default());
            assert!(frames[&remote].shared.is_empty());
            assert_eq!(frames[&remote].transfers.len(), usize::from(shade == 2));
            assert_eq!(budgets[1].usage().bytes, IMAGE);
        }
        // Then the local viewer stalls and the remote one resumes with the latest image.
        image = scene.replace(image, 256, 5);
        let frames = scene.render(pane(1), &[(image, 1, 256)]);
        let [held] = frames[&local].shared.as_slice() else {
            panic!("expected the held file")
        };
        assert!(frames[&remote].transfers.is_empty());
        assert_eq!(scene.ack_last(remote), BTreeSet::from([pane(1)]));
        let frames = scene.render(pane(1), &[(image, 1, 256)]);
        assert!(frames[&remote].shared.is_empty());
        assert_eq!(frames[&remote].transfers.len(), 1);
        assert_eq!(scene.wire[&remote].visible(), [5]);
        scene.ack_last(remote);
        assert_eq!(budgets[1].usage(), MediaUsage::default());
        assert!(held.is_file());
        scene.ack_last(local);
        assert!(!held.exists());
        assert_eq!(budgets[0].usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_viewers_keep_separate_budgets() {
        let mut scene = Scene::new();
        let viewers = [ClientId::new(1), ClientId::new(2)];
        let budgets = viewers.map(|_| MediaBudget::new(32, IMAGE));
        for (viewer, budget) in viewers.iter().zip(&budgets) {
            scene.portable(*viewer, budget.clone(), PORTABLE_FRAME_MEDIA_BYTES_TEST);
        }
        let mut image = scene.store(256, 1);
        for shade in 2..=4u8 {
            let frames = scene.render(pane(1), &[(image, 1, 256)]);
            // Viewer 2 ACKs every frame; viewer 1 stalls after its first.
            assert_eq!(frames[&viewers[1]].transfers.len(), 1, "{shade}");
            assert_eq!(frames[&viewers[0]].transfers.len(), usize::from(shade == 2));
            scene.ack_last(viewers[1]);
            assert_eq!(budgets[1].usage(), MediaUsage::default());
            assert_eq!(budgets[0].usage().bytes, IMAGE);
            image = scene.replace(image, 256, shade);
        }
    }

    #[test]
    fn removing_an_image_mid_transfer_needs_a_frame_even_without_text_damage() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let image = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        let [started] = frame.first_chunks()[..] else {
            panic!("expected one started transfer: {frame:?}")
        };
        scene.ack_last(viewer);
        for id in [2, 1] {
            scene
                .output
                .add_kitty_image_chunks_to_client(viewer, pane(id), vec![], None);
            assert_eq!(
                scene
                    .output
                    .has_pending_kitty_cancels(viewer, &scene.states[&viewer]),
                id == 1
            );
        }
        assert_eq!(scene.render_one(viewer, pane(1), &[]).cancels, [started]);
        scene.ack_last(viewer);
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_replacement_mid_transfer_cancels_and_releases_on_ack() {
        // A large raster, resized placement or new placement at the same position
        // must still cancel the partial upload.
        for (side, next_side, uid) in [(256, 256, 1), (224, 200, 1), (224, 224, 101)] {
            let budget = MediaBudget::viewer();
            let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
            let first = scene.store(side, 1);
            let frame = scene.render_one(viewer, pane(1), &[(first, 1, side)]);
            let [started] = frame.first_chunks()[..] else {
                panic!("expected one started transfer: {frame:?}")
            };
            scene.ack_last(viewer);
            let second = scene.replace(first, next_side, 2);
            let frame = scene.render_one(viewer, pane(1), &[(second, uid, next_side)]);
            assert_eq!(frame.cancels, [started]);
            let [replacement] = frame.first_chunks()[..] else {
                panic!("expected the replacement to start: {frame:?}")
            };
            assert!(replacement > started);
            // The cancelled lease waits for this frame's ACK; the replacement keeps its own.
            assert_eq!(budget.usage().entries, 2);
            scene.ack_last(viewer);
            assert_eq!(budget.usage().entries, 1);
        }
    }

    #[test]
    fn render_negotiation_portable_cleared_frame_abandons_without_cancel() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let image = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        assert_eq!(frame.first_chunks().len(), 1);
        // A waiting, unstarted second transfer.
        let other = scene.store(256, 2);
        scene.render_one(viewer, pane(2), &[(other, 2, 256)]);
        assert_eq!(budget.usage().entries, 2);
        scene.states.get_mut(&viewer).unwrap().force_repaint();
        let frame = scene.render_panes(&[]).remove(&viewer).unwrap();
        assert!(frame.cleared);
        assert!(
            frame.cancels.is_empty() && frame.chunks.is_empty(),
            "{frame:?}"
        );
        // The unstarted lease is gone; the started one waits for the clearing frame's ACK.
        assert_eq!(budget.usage().entries, 1);
        scene.ack_last(viewer);
        assert_eq!(budget.usage(), MediaUsage::default());
        assert!(scene.states[&viewer].transfers.is_empty());
    }

    #[test]
    fn render_negotiation_portable_seal_and_removal_release_leases_once() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let started = scene.store(256, 1);
        scene.render_one(viewer, pane(1), &[(started, 1, 256)]);
        let high = scene.states[&viewer].seq;
        let unstarted = scene.store(256, 2);
        scene.render_one(viewer, pane(2), &[(unstarted, 2, 256)]);
        assert_eq!(budget.usage().entries, 2);
        let mut prefix = scene.states.remove(&viewer).unwrap();
        prefix.retain_prefix(high);
        assert!(prefix.transfers.is_empty());
        assert_eq!(
            budget.usage().entries,
            1,
            "the unstarted lease is released at once"
        );
        let mut retired = HashMap::from([(viewer, prefix)]);
        let mut active = HashMap::new();
        for (seq, entries) in [(high + 1, 1), (high - 1, 1), (high, 0), (high, 0)] {
            assert!(NativeRenderState::acknowledge_recipient(
                &mut active,
                &mut retired,
                viewer,
                seq
            )
            .is_empty());
            assert_eq!(budget.usage().entries, entries, "ACK {seq}");
        }
        // Removing a viewer mid-transfer returns its whole budget.
        let other = ClientId::new(2);
        let other_budget = MediaBudget::viewer();
        scene.portable(other, other_budget.clone(), ALLOWANCE);
        scene.render_one(other, pane(1), &[(started, 1, 256)]);
        scene.render_one(other, pane(2), &[(unstarted, 2, 256)]);
        assert_eq!(other_budget.usage().entries, 2);
        scene.states.remove(&other);
        assert_eq!(other_budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_waiting_transfers_start_in_increasing_id_order() {
        // Trigger A: a later-sorted pane stages first while the window is closed.
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), 3 * IMAGE);
        let opener = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(3), &[(opener, 3, 256)]);
        assert_eq!(frame.transfers.len(), 1);
        // Larger than a frame's allowance, so neither may start before the window opens.
        let late = scene.store(512, 2);
        let early = scene.store(512, 3);
        assert!(scene
            .render_one(viewer, pane(2), &[(late, 2, 512)])
            .chunks
            .is_empty());
        assert!(scene
            .render_one(viewer, pane(1), &[(early, 1, 512)])
            .chunks
            .is_empty());
        let retried = scene.ack(viewer, frame.seq);
        assert_eq!(retried, BTreeSet::from([pane(1), pane(2)]));
        let both: [(PaneId, &[Shown]); 2] =
            [(pane(2), &[(late, 2, 512)]), (pane(1), &[(early, 1, 512)])];
        let frame = scene.render_panes(&both).remove(&viewer).unwrap();
        // Pane 1 sorts first, but pane 2 has waited longer, so its transfer takes the lower id
        // and the whole allowance; the wire checker in `render_with` asserts the order across
        // every frame.
        let [first] = frame.first_chunks()[..] else {
            panic!("expected pane 2 to start: {frame:?}")
        };
        assert_eq!(frame.data[&first][0], 2);
        scene.ack_last(viewer);
        let frame = scene.render_panes(&both).remove(&viewer).unwrap();
        let [second] = frame.first_chunks()[..] else {
            panic!("expected pane 1 to start: {frame:?}")
        };
        assert!(first < second);
        assert_eq!(frame.data[&second][0], 3);
        assert_eq!(frame.transfers, [first]);
    }

    #[test]
    fn render_negotiation_portable_unstarted_replacement_cancels_silently() {
        // Trigger B: a transfer that never reached the wire is replaced.
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), 2 * IMAGE);
        let opener = scene.store(256, 1);
        let opened = scene.render_one(viewer, pane(2), &[(opener, 2, 256)]);
        let [opener_id] = opened.transfers[..] else {
            panic!("expected the opener to complete")
        };
        // Larger than a frame's allowance, so it waits for the window to open.
        let waiting = scene.store(512, 2);
        scene.render_one(viewer, pane(1), &[(waiting, 1, 512)]);
        assert_eq!(budget.usage().entries, 2);
        let replacement = scene.replace(waiting, 512, 3);
        let frame = scene.render_one(viewer, pane(1), &[(replacement, 1, 512)]);
        assert!(
            frame.cancels.is_empty() && frame.chunks.is_empty(),
            "{frame:?}"
        );
        // The unstarted lease went at once; the replacement holds its own.
        assert_eq!(budget.usage().entries, 2);
        assert_eq!(scene.ack(viewer, opened.seq), BTreeSet::from([pane(1)]));
        assert_eq!(budget.usage().entries, 1);
        let frame = scene.render_one(viewer, pane(1), &[(replacement, 1, 512)]);
        assert_eq!(frame.first_chunks(), [opener_id + 1]);
        assert_eq!(frame.data[&(opener_id + 1)][0], 3);
    }

    #[test]
    fn render_negotiation_portable_kitty_disable_cancels_pending_transfers() {
        for cleared in [false, true] {
            let budget = MediaBudget::viewer();
            let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
            let started = scene.store(256, 1);
            let frame = scene.render_one(viewer, pane(1), &[(started, 1, 256)]);
            let [started_id] = frame.first_chunks()[..] else {
                panic!("expected a started transfer")
            };
            let unstarted = scene.store(256, 2);
            scene.render_one(viewer, pane(2), &[(unstarted, 2, 256)]);
            assert_eq!(budget.usage().entries, 2);
            scene
                .output
                .kitty_host_capabilities
                .borrow_mut()
                .insert(viewer, false);
            if cleared {
                scene.states.get_mut(&viewer).unwrap().force_repaint();
            }
            let frame = scene.render_one(viewer, pane(1), &[(started, 1, 256)]);
            assert_eq!(frame.cleared, cleared);
            let expected: &[u64] = if cleared { &[] } else { &[started_id] };
            assert_eq!(frame.cancels, expected, "cleared={cleared}");
            assert!(frame.chunks.is_empty() && frame.placements == 0);
            assert_eq!(budget.usage().entries, 1, "cleared={cleared}");
            scene.ack_last(viewer);
            assert_eq!(budget.usage(), MediaUsage::default(), "cleared={cleared}");
        }
    }

    #[test]
    fn render_negotiation_portable_overlay_update_keeps_pending_transfer() {
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), ALLOWANCE);
        let image = scene.store(256, 1);
        let badge = scene.store(8, 9);
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        let [id] = frame.first_chunks()[..] else {
            panic!("expected a started transfer")
        };
        // An overlay placement of the same pane updates without the pane re-rendering.
        let cell = SizeInPixels {
            width: 8,
            height: 16,
        };
        let frame = scene
            .render_with(&[], |output, client| {
                output.add_overlay_kitty_image(client, pane(1), chunk(badge, 7, 8), cell)
            })
            .remove(&viewer)
            .unwrap();
        assert!(frame.cancels.is_empty(), "{frame:?}");
        assert_eq!(frame.inline, 1);
        assert_eq!(budget.usage().entries, 1);
        // The transfer continues and completes after the ACKs.
        loop {
            let retried = scene.ack_last(viewer);
            assert!(retried.contains(&pane(1)), "{retried:?}");
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
            assert!(frame.cancels.is_empty());
            assert!(frame.chunks.iter().all(|(chunk, _, _)| *chunk == id));
            if frame.transfers == [id] {
                break;
            }
        }
        // A real re-render without the image abandons a pending transfer.
        let next = scene.store(256, 2);
        scene.ack_last(viewer);
        let frame = scene.render_one(viewer, pane(1), &[(next, 1, 256)]);
        let [pending] = frame.first_chunks()[..] else {
            panic!("expected the next transfer to start")
        };
        let frame = scene.render_one(viewer, pane(1), &[]);
        assert_eq!(frame.cancels, [pending]);
    }

    #[test]
    fn render_negotiation_portable_replacement_before_ack_swaps_in_one_frame() {
        use yinz_runtime::native_media::{PORTABLE_FRAME_MEDIA_BYTES, VIEWER_MEDIA_ENTRIES};
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), PORTABLE_FRAME_MEDIA_BYTES);
        let mut image = scene.store(256, 1);
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
        assert_eq!((frame.transfers.len(), frame.placements), (1, 1));
        assert_eq!(scene.wire[&viewer].visible(), [1]);
        // Each replacement arrives before the previous chunk frame's ACK. It fits the
        // frame, so it replaces the old image in the frame that deletes it.
        for shade in 2..=6u8 {
            image = scene.replace(image, 256, shade);
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, 256)]);
            assert_eq!(
                (frame.inline, frame.transfers.len(), frame.placements),
                (0, 1, 1),
                "replacement {shade}: {frame:?}"
            );
            assert_eq!(
                scene.wire[&viewer].visible(),
                [shade],
                "replacement {shade}"
            );
            // Every completed transfer's lease waits for its own frame's ACK.
            assert_eq!(budget.usage().entries, usize::from(shade));
            assert!(budget.usage().entries <= VIEWER_MEDIA_ENTRIES);
        }
        assert!(scene.ack_last(viewer).is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
        // A transfer that spans frames still waits for the window.
        let large = scene.store(2048, 9);
        let frame = scene.render_one(viewer, pane(2), &[(large, 2, 2048)]);
        assert_eq!((frame.chunks.len(), frame.transfers.len()), (1, 0));
        let replaced = scene.replace(image, 256, 7);
        let frame = scene.render_panes(&[
            (pane(1), &[(replaced, 1, 256)]),
            (pane(2), &[(large, 2, 2048)]),
        ]);
        let frame = &frame[&viewer];
        assert_eq!(
            frame.first_chunks().len(),
            1,
            "only the whole replacement: {frame:?}"
        );
        assert_eq!(frame.transfers.len(), 1);
        assert_eq!(scene.wire[&viewer].visible(), [7]);
    }

    #[test]
    fn render_negotiation_portable_whole_replacements_without_acks_stay_within_two_allowances() {
        use yinz_runtime::native_media::{
            PORTABLE_FRAME_HEADROOM_BYTES, PORTABLE_FRAME_MEDIA_BYTES, VIEWER_MEDIA_BYTES,
        };
        // Mirrors SEND_QUEUE_RENDER_BYTE_CAPACITY in yinz-server-os.
        const WRITER_RENDER_BYTES: usize = 64 * 1024 * 1024;
        const SIDE: u32 = 1024;
        const BYTES: usize = (SIDE * SIDE * 4) as usize;
        // Each replacement fits a frame, and the budget alone would admit more un-ACKed
        // replacements than the writer queue holds.
        const { assert!(BYTES <= PORTABLE_FRAME_MEDIA_BYTES) };
        const { assert!(VIEWER_MEDIA_BYTES / BYTES * BYTES > WRITER_RENDER_BYTES) };
        let budget = MediaBudget::viewer();
        let (mut scene, viewer) = portable_scene(budget.clone(), PORTABLE_FRAME_MEDIA_BYTES);
        let mut image = scene.store(SIDE, 1);
        // A viewer behind its tab's other recipients keeps receiving frames without
        // ACKing any of them.
        let mut queued = 0;
        let mut carried = Vec::new();
        for shade in 1..=20u8 {
            if shade > 1 {
                image = scene.replace(image, SIDE, shade);
            }
            let frame = scene.render_one(viewer, pane(1), &[(image, 1, SIDE)]);
            queued += frame.media;
            carried.push(frame.transfers.len());
            assert!(
                queued <= 2 * PORTABLE_FRAME_MEDIA_BYTES,
                "replacement {shade}: {queued} un-ACKed media bytes"
            );
        }
        const {
            assert!(
                2 * PORTABLE_FRAME_MEDIA_BYTES + PORTABLE_FRAME_HEADROOM_BYTES
                    <= WRITER_RENDER_BYTES
            )
        };
        // The window's frame, then whole replacements up to one more allowance.
        let mut expected = vec![0; 20];
        expected[..3].fill(1);
        assert_eq!(carried, expected);
        assert_eq!(queued, 3 * BYTES);
        // Three completed leases and the latest pending replacement; stale ones were dropped.
        assert_eq!(budget.usage().entries, 4);
        // The last one that arrived stays in view meanwhile.
        assert_eq!(scene.wire[&viewer].visible(), [3]);
        // The window's ACK retries the pane, and the latest image arrives whole.
        assert!(scene.ack(viewer, 1).contains(&pane(1)));
        let frame = scene.render_one(viewer, pane(1), &[(image, 1, SIDE)]);
        assert_eq!(
            (frame.transfers.len(), frame.placements),
            (1, 1),
            "{frame:?}"
        );
        assert_eq!(frame.media, BYTES);
        assert_eq!(scene.wire[&viewer].visible(), [20]);
        assert!(scene.ack_last(viewer).is_empty());
        assert_eq!(budget.usage(), MediaUsage::default());
    }

    #[test]
    fn render_negotiation_portable_unstarted_abandonment_retries_deferred_panes() {
        let small = 64 * 64 * 4;
        let budget = MediaBudget::new(32, IMAGE);
        let (mut scene, viewer) = portable_scene(budget.clone(), 3 * small);
        let inline: Vec<Shown> = (0..3u8)
            .map(|n| (scene.store(64, 10 + n), 10 + n as u64, 64))
            .collect();
        let held = scene.store(256, 1);
        let refused = scene.store(256, 2);
        let mut first = inline.clone();
        first.push((held, 20, 256));
        // The inline images spend the allowance, so `held` reserves the budget but stays
        // unstarted and waits for this frame's ACK; `refused` is deferred behind it.
        let frame = scene
            .render_panes(&[(pane(1), &first), (pane(2), &[(refused, 2, 256)])])
            .remove(&viewer)
            .unwrap();
        assert_eq!((frame.inline, frame.chunks.len()), (3, 0), "{frame:?}");
        assert_eq!(
            scene.states[&viewer].deferred_panes,
            BTreeSet::from([pane(2)])
        );
        // Before that ACK, pane 1 re-renders without `held`, which drops its lease.
        let frame = scene.render_one(viewer, pane(1), &inline);
        assert!(
            frame.chunks.is_empty() && frame.cancels.is_empty(),
            "{frame:?}"
        );
        assert_eq!(budget.usage(), MediaUsage::default());
        // The chunk-window ACK releases no retained media and opens no transfer, yet the
        // deferred pane is retried and its image starts.
        assert_eq!(scene.ack(viewer, frame.seq - 1), BTreeSet::from([pane(2)]));
        let frame = scene.render_one(viewer, pane(2), &[(refused, 2, 256)]);
        assert_eq!(frame.first_chunks().len(), 1, "{frame:?}");
        assert_eq!(budget.usage().entries, 1);
    }

    /// The media allowance a portable viewer's ACK times give it, with a clock the test sets.
    mod allowance {
        use super::*;
        use std::time::{Duration, Instant};
        use yinz_runtime::native_media::{
            PORTABLE_FRAME_MEDIA_BYTES, PORTABLE_FRAME_MEDIA_MAX_BYTES,
            PORTABLE_FRAME_MEDIA_MIN_BYTES, PORTABLE_FRAME_MEDIA_START_BYTES,
        };

        const VIEWER: ClientId = ClientId::new(1);
        const KIB: usize = 1024;
        const MIB: usize = 1024 * KIB;
        const TARGET: Duration = Duration::from_millis(500);
        /// Late enough to leave any allowance at its floor.
        const VERY_LATE: Duration = Duration::from_secs(3600);

        fn ms(ms: u64) -> Duration {
            Duration::from_millis(ms)
        }

        /// One viewer whose frames are sent and acknowledged at `now`.
        struct Viewer {
            scene: Scene,
            now: Instant,
        }

        impl Viewer {
            /// A forwarded viewer under the production rule.
            fn portable() -> Self {
                let mut scene = Scene::new();
                scene.portable(VIEWER, MediaBudget::viewer(), 0);
                scene.states.get_mut(&VIEWER).unwrap().frame_media = None;
                Self::of(scene)
            }

            fn of(scene: Scene) -> Self {
                let mut viewer = Self {
                    scene,
                    now: Instant::now(),
                };
                viewer.wait(Duration::ZERO);
                viewer
            }

            fn state(&self) -> &NativeRenderState {
                &self.scene.states[&VIEWER]
            }

            fn allowance(&self) -> usize {
                self.state().frame_allowance()
            }

            fn wait(&mut self, time: Duration) {
                self.now += time;
                let state = self.scene.states.get_mut(&VIEWER).unwrap();
                state.set_test_now(self.now);
            }

            fn show(&mut self, placements: &[Shown]) -> Frame {
                self.scene.render_one(VIEWER, pane(1), placements)
            }

            /// A frame of text only.
            fn text(&mut self) -> Frame {
                let frame = self.scene.render_panes(&[]).remove(&VIEWER).unwrap();
                assert!(frame.cells && frame.media == 0, "{frame:?}");
                frame
            }

            fn ack_after(&mut self, time: Duration, seq: u64) {
                self.wait(time);
                self.scene.ack(VIEWER, seq);
            }
        }

        /// Pixels that differ along the image, so a lost or repeated chunk shows.
        fn patterned(viewer: &Viewer, side: u32) -> (InternalImageId, Vec<u8>) {
            let bytes: Vec<u8> = (0..side * side * 4)
                .map(|at| (at ^ (at >> 8) ^ (at >> 16)) as u8)
                .collect();
            let mut image = image(side, 0);
            image.bytes = bytes.clone();
            let id = viewer
                .scene
                .output
                .kitty_image_store
                .borrow_mut()
                .store_image(image)
                .unwrap();
            (id, bytes)
        }

        #[test]
        fn native_media_allowance_follows_how_long_media_acks_take() {
            let mut viewer = Viewer::portable();
            assert_eq!(viewer.allowance(), 64 * KIB);
            assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_START_BYTES);
            // Large enough for every frame below to use its whole allowance.
            let image = viewer.scene.store(2048, 1);
            let shown = [(image, 1, 2048)];
            let first = viewer.show(&shown);
            assert_eq!(first.media, 64 * KIB);
            // An ACK in a fifth of the target proves five times what was outstanding.
            viewer.ack_after(ms(100), first.seq);
            assert_eq!(viewer.allowance(), 5 * first.bytes);
            // One that takes no time proves no limit.
            let frame = viewer.show(&shown);
            assert_eq!(frame.media, 5 * first.bytes);
            viewer.ack_after(Duration::ZERO, frame.seq);
            assert_eq!(viewer.allowance(), 2 * MIB);
            assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_MAX_BYTES);
            // The ceiling holds, and an ACK after exactly the target does not lower it.
            for elapsed in [Duration::ZERO, ms(100), TARGET] {
                let frame = viewer.show(&shown);
                assert_eq!(frame.media, 2 * MIB);
                viewer.ack_after(elapsed, frame.seq);
                assert_eq!(viewer.allowance(), 2 * MIB, "{elapsed:?}");
            }
            // Just over the target lowers it to slightly less than was outstanding.
            let frame = viewer.show(&shown);
            viewer.ack_after(ms(501), frame.seq);
            assert_eq!(viewer.allowance(), frame.bytes * 500 / 501);
            assert!(viewer.allowance() < 2 * MIB);
            // The floor holds however late the ACK is, and is not a trap.
            for _ in 0..2 {
                let frame = viewer.show(&shown);
                viewer.ack_after(VERY_LATE, frame.seq);
                assert_eq!(viewer.allowance(), 16 * KIB);
                assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_MIN_BYTES);
            }
            let frame = viewer.show(&shown);
            assert_eq!(frame.media, 16 * KIB);
            viewer.ack_after(ms(100), frame.seq);
            assert_eq!(viewer.allowance(), 5 * frame.bytes);
        }

        #[test]
        fn native_media_allowance_falls_only_past_the_exact_target() {
            let mut viewer = Viewer::portable();
            let image = viewer.scene.store(1024, 1);
            let frame = viewer.show(&[(image, 1, 1024)]);
            viewer.ack_after(TARGET, frame.seq);
            // More than the allowance was outstanding: the frame's cells and records count.
            assert_eq!(viewer.allowance(), frame.bytes);
            let frame = viewer.show(&[(image, 1, 1024)]);
            viewer.ack_after(TARGET + Duration::from_nanos(1), frame.seq);
            assert_eq!(viewer.allowance(), frame.bytes - 1);
        }

        #[test]
        fn native_media_allowance_counts_everything_outstanding_and_the_newest_media_frame() {
            // Text sent before the media frame has to arrive before it.
            let mut viewer = Viewer::portable();
            let image = viewer.scene.store(1024, 1);
            let text = viewer.text();
            let media = viewer.show(&[(image, 1, 1024)]);
            viewer.ack_after(ms(100), media.seq);
            assert_eq!(viewer.allowance(), 5 * (text.bytes + media.bytes));

            // Text sent after it does not: the ACK that covers both measures the media frame.
            let mut viewer = Viewer::portable();
            let image = viewer.scene.store(1024, 1);
            let media = viewer.show(&[(image, 1, 1024)]);
            viewer.wait(ms(300));
            let text = viewer.text();
            viewer.ack_after(ms(100), text.seq);
            assert_eq!(viewer.allowance(), media.bytes * 500 / 400);

            // Of several media frames, the newest counts.
            let mut viewer = Viewer::portable();
            let images = [1, 2].map(|shade| viewer.scene.store(128, shade));
            let first = viewer.show(&[(images[0], 1, 128)]);
            viewer.wait(ms(600));
            let second = viewer.show(&[(images[0], 1, 128), (images[1], 2, 128)]);
            assert_eq!((first.inline, second.inline), (1, 1));
            viewer.ack_after(ms(100), second.seq);
            assert_eq!(viewer.allowance(), 5 * (first.bytes + second.bytes));
        }

        #[test]
        fn native_media_allowance_ignores_what_says_nothing_about_it() {
            // A small image, acknowledged within the target, proves less than the allowance.
            let mut viewer = Viewer::portable();
            let small = viewer.scene.store(64, 1);
            let frame = viewer.show(&[(small, 1, 64)]);
            assert_eq!(frame.inline, 1);
            viewer.ack_after(ms(400), frame.seq);
            assert_eq!(viewer.allowance(), 64 * KIB);
            // Text proves nothing, neither late nor at once.
            for elapsed in [VERY_LATE, Duration::ZERO] {
                let frame = viewer.text();
                viewer.ack_after(elapsed, frame.seq);
                assert_eq!(viewer.allowance(), 64 * KIB, "{elapsed:?}");
            }
            // Stale and future ACKs cover no frame, and a duplicate covers it no longer.
            let image = viewer.scene.store(1024, 2);
            let frame = viewer.show(&[(image, 2, 1024)]);
            for seq in [frame.seq - 1, frame.seq + 1] {
                viewer.ack_after(ms(200), seq);
                assert_eq!(viewer.allowance(), 64 * KIB, "{seq}");
            }
            viewer.ack_after(Duration::ZERO, frame.seq);
            let proven = frame.bytes * 500 / 400;
            assert_eq!(viewer.allowance(), proven);
            viewer.ack_after(VERY_LATE, frame.seq);
            assert_eq!(viewer.allowance(), proven);
        }

        /// Loads `shown` with ACKs after `elapsed` and returns the frames that carried it.
        fn load(viewer: &mut Viewer, shown: Shown, elapsed: Duration) -> Vec<Frame> {
            let mut frames = Vec::new();
            loop {
                let allowance = viewer.allowance();
                let frame = viewer.show(&[shown]);
                assert_portable(&frame, allowance);
                assert_eq!(frame.inline, 0);
                viewer.ack_after(elapsed, frame.seq);
                frames.push(frame);
                if frames.last().unwrap().placements == 1 {
                    return frames;
                }
                assert!(frames.len() < 1000, "the image never completes");
            }
        }

        fn pixels(frames: &[Frame]) -> Vec<u8> {
            frames
                .iter()
                .flat_map(|frame| frame.data.values().flatten().copied())
                .collect()
        }

        #[test]
        fn native_media_allowance_completes_larger_images_while_it_changes() {
            let sizes = |frames: &[Frame]| frames.iter().map(|f| f.media).collect::<Vec<_>>();
            let mut viewer = Viewer::portable();
            let (image, bytes) = patterned(&viewer, 1024);
            let growing = load(&mut viewer, (image, 1, 1024), ms(200));
            let carried = sizes(&growing);
            assert!(carried.len() > 2, "{carried:?}");
            assert!(
                carried[..carried.len() - 1].is_sorted_by(|a, b| a < b),
                "{carried:?}"
            );
            assert_eq!(pixels(&growing), bytes);

            let mut viewer = Viewer::portable();
            let (image, bytes) = patterned(&viewer, 1024);
            let shrinking = load(&mut viewer, (image, 1, 1024), ms(1000));
            let carried = sizes(&shrinking);
            assert_eq!(&carried[..2], &[64 * KIB, 16 * KIB]);
            assert!(carried[10..carried.len() - 1]
                .iter()
                .all(|carried| *carried == 16 * KIB));
            assert_eq!(pixels(&shrinking), bytes);

            // Under the size that is always a transfer, but over the allowance.
            let (image, bytes) = patterned(&viewer, 128);
            assert_eq!(viewer.allowance(), 16 * KIB);
            let small = load(&mut viewer, (image, 2, 128), ms(1000));
            assert_eq!(sizes(&small), [16 * KIB; 4]);
            assert_eq!(pixels(&small), bytes);
            assert_eq!(viewer.state().media_usage(), MediaUsage::default());
        }

        #[test]
        fn native_media_allowance_adapts_only_for_chunked_viewers_without_a_shared_root() {
            let negotiated = |scene: &mut Scene, media, root| {
                let agreement = caps::Agreement {
                    media,
                    ..Default::default()
                };
                let budget = Some(MediaBudget::viewer());
                scene.add(
                    VIEWER,
                    NativeRenderState::negotiated(agreement, root, budget),
                );
            };
            let all = caps::INLINE | caps::SHARED | caps::CHUNKED;

            let mut scene = Scene::new();
            let root = Some(scene.root.clone());
            negotiated(&mut scene, all, root);
            let mut viewer = Viewer::of(scene);
            // Small images stay inline, up to the constant, whatever the ACKs say.
            let images: Vec<Shown> = (0..20)
                .map(|n| (viewer.scene.store(128, n), u64::from(n), 128))
                .collect();
            for shown in images.chunks(5) {
                let frame = viewer.show(shown);
                assert_eq!((frame.inline, frame.shared.len()), (5, 0), "{frame:?}");
                viewer.ack_after(VERY_LATE, frame.seq);
                assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_BYTES);
            }

            // Nor does it adapt when its files cannot be written and images travel as chunks.
            let mut scene = Scene::new();
            let gone = tempfile::tempdir().unwrap();
            let root = MediaRoot::open(gone.path()).unwrap();
            drop(gone);
            negotiated(&mut scene, all, Some(root));
            let mut viewer = Viewer::of(scene);
            let image = viewer.scene.store(2048, 1);
            for _ in 0..2 {
                let frame = viewer.show(&[(image, 1, 2048)]);
                assert_eq!(frame.media, PORTABLE_FRAME_MEDIA_BYTES);
                viewer.ack_after(VERY_LATE, frame.seq);
                assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_BYTES);
            }

            // Without chunked media every image travels whole.
            let mut scene = Scene::new();
            scene.add(
                VIEWER,
                NativeRenderState::negotiated(Default::default(), None, None),
            );
            let mut viewer = Viewer::of(scene);
            for shade in 1..=2 {
                let image = viewer.scene.store(1024, shade);
                let frame = viewer.show(&[(image, 1, 1024)]);
                assert_eq!((frame.inline, frame.media), (1, 4 * MIB));
                viewer.ack_after(VERY_LATE, frame.seq);
                assert_eq!(viewer.allowance(), PORTABLE_FRAME_MEDIA_BYTES);
            }
        }

        /// A link compresses what it forwards, so an image that compresses well makes it look
        /// fast. The next image that does not compress may fill one frame of the ceiling, whose
        /// ACK then corrects the allowance.
        #[test]
        fn native_media_allowance_ceiling_bounds_an_image_after_one_that_compresses() {
            const RATE: u64 = 64_000;
            const ROUND_TRIP: Duration = Duration::from_millis(150);
            let mut viewer = Viewer::portable();
            let budget = viewer.state().media_budget().unwrap().clone();
            let load = |viewer: &mut Viewer, (image, uid, side): Shown, ratio: u64| {
                let total = (side * side * 4) as usize;
                let mut chunks = Vec::new();
                while chunks.iter().sum::<usize>() < total {
                    let frame = viewer.show(&[(image, uid, side)]);
                    // The literal: a higher ceiling lengthens the wait for text.
                    assert!(frame.media <= 2 * MIB, "{}", frame.media);
                    chunks.push(frame.media);
                    let elapsed =
                        Duration::from_nanos(frame.media as u64 * 1_000_000_000 / ratio / RATE);
                    viewer.ack_after(ROUND_TRIP + elapsed, frame.seq);
                    if chunks.iter().sum::<usize>() == total {
                        assert_eq!((frame.transfers.len(), frame.placements), (1, 1));
                    }
                }
                assert_eq!(chunks.iter().sum::<usize>(), total);
                assert_eq!(budget.usage(), MediaUsage::default());
                chunks
            };
            for round in 0..2u8 {
                let compressible = viewer.scene.store(2048, 1 + round);
                load(&mut viewer, (compressible, 1, 2048), 500);
                assert_eq!(viewer.allowance(), 2 * MIB, "round {round}");
                // Just under 8 MiB.
                let random = viewer.scene.store(1448, 101 + round);
                let chunks = load(&mut viewer, (random, 1, 1448), 1);
                assert_eq!(chunks[0], 2 * MIB, "round {round}");
                assert!(
                    chunks[1..].iter().all(|chunk| *chunk <= 32 * KIB),
                    "round {round}: {chunks:?}"
                );
            }
        }

        /// A link that carries `rate` bytes a second, one frame after the other, to a viewer
        /// that acknowledges each a round trip after it arrived.
        #[derive(Clone, Copy, Debug)]
        struct Link {
            rate: u64,
            round_trip: Duration,
        }

        impl Link {
            fn new(rate: u64, round_trip: u64) -> Self {
                Self {
                    rate,
                    round_trip: ms(round_trip),
                }
            }
        }

        /// 100 Mbit/s and 1 Gbit/s over a long distance, 512 kbit/s, and 10 Mbit/s.
        const LONG_DISTANCE: [(u64, u64); 2] = [(12_500_000, 150), (125_000_000, 300)];
        const SLOW: (u64, u64) = (64_000, 150);
        const MODERATE: (u64, u64) = (1_250_000, 150);

        struct InFlight {
            seq: u64,
            sent: Instant,
            acked: Instant,
            media: bool,
        }

        /// A viewer over a link, sent frames only while its window is open, as the screen does.
        struct Linked {
            viewer: Viewer,
            link: Link,
            idle_from: Instant,
            in_flight: std::collections::VecDeque<InFlight>,
            /// What every pane shows now, in render order.
            panes: Vec<(PaneId, Vec<Shown>)>,
            /// A render was withheld, or an ACK asked for one.
            stale: bool,
            /// How long the ACK of each frame with media took, in order.
            media_acks: Vec<Duration>,
            /// The shades each frame left visible.
            seen: BTreeSet<u8>,
            /// The shades visible after each frame, in order.
            history: Vec<Vec<u8>>,
            /// The most images one frame completed.
            most_completed: usize,
            /// How often the viewer entered an overload episode.
            overloads: usize,
        }

        impl Linked {
            fn new((rate, round_trip): (u64, u64)) -> Self {
                let viewer = Viewer::portable();
                Self {
                    idle_from: viewer.now,
                    viewer,
                    link: Link::new(rate, round_trip),
                    in_flight: Default::default(),
                    panes: Vec::new(),
                    stale: false,
                    media_acks: Vec::new(),
                    seen: BTreeSet::new(),
                    history: Vec::new(),
                    most_completed: 0,
                    overloads: 0,
                }
            }

            fn render(&mut self) {
                self.stale = self.viewer.state().window_is_full();
                if self.stale {
                    return;
                }
                let panes: Vec<(PaneId, &[Shown])> = self
                    .panes
                    .iter()
                    .map(|(pane, shown)| (*pane, shown.as_slice()))
                    .collect();
                let overloaded = self.viewer.state().overloaded;
                let mut frames = self.viewer.scene.render_panes(&panes);
                let frame = frames.remove(&VIEWER).unwrap();
                self.overloads += usize::from(!overloaded && self.viewer.state().overloaded);
                let sending =
                    Duration::from_nanos(frame.bytes as u64 * 1_000_000_000 / self.link.rate);
                self.idle_from = self.idle_from.max(self.viewer.now) + sending;
                self.in_flight.push_back(InFlight {
                    seq: frame.seq,
                    sent: self.viewer.now,
                    acked: self.idle_from + self.link.round_trip,
                    media: frame.media > 0,
                });
                self.seen.extend(self.visible());
                self.history.push(self.visible());
                self.most_completed = self
                    .most_completed
                    .max(frame.transfers.len() + frame.inline);
            }

            fn visible(&self) -> Vec<u8> {
                self.viewer.scene.wire[&VIEWER].visible()
            }

            /// Receives the next ACK, if one arrives by `until`, and renders what it asks for.
            fn receive_ack(&mut self, until: Option<Instant>) -> bool {
                if self
                    .in_flight
                    .front()
                    .is_none_or(|next| until.is_some_and(|until| next.acked > until))
                {
                    return false;
                }
                let next = self.in_flight.pop_front().unwrap();
                self.viewer.wait(next.acked - self.viewer.now);
                if next.media {
                    self.media_acks.push(next.acked - next.sent);
                }
                let retried = !self.viewer.scene.ack(VIEWER, next.seq).is_empty();
                if retried || self.stale {
                    self.render();
                }
                true
            }

            fn pass(&mut self, time: Duration) {
                let until = self.viewer.now + time;
                while self.receive_ack(Some(until)) {}
                self.viewer.wait(until - self.viewer.now);
            }

            /// Receives ACKs until none is outstanding and nothing is left to send.
            fn settle(&mut self) {
                for _ in 0..2000 {
                    if !self.receive_ack(None) {
                        return;
                    }
                }
                panic!("the viewer never goes quiet");
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Redraw {
            /// Each version replaces the image in place.
            Replace,
            /// The image is deleted, a frame without it is rendered, and the next one drawn.
            DeleteThenDraw,
        }

        /// An image redrawn over and over: its pane, side and first shade.
        type Redrawn = (u32, u32, u8);

        /// Redraws `images` together every 100 ms, `versions` times.
        fn redraw(linked: &mut Linked, images: &[Redrawn], versions: u8, how: Redraw) {
            let mut current: Vec<Option<InternalImageId>> = vec![None; images.len()];
            let mut panes: Vec<(PaneId, Vec<Shown>)> = Vec::new();
            for (id, ..) in images {
                if !panes.iter().any(|(shown, _)| *shown == pane(*id)) {
                    panes.push((pane(*id), Vec::new()));
                }
            }
            for version in 0..versions {
                if how == Redraw::DeleteThenDraw {
                    for id in current.iter_mut().filter_map(Option::take) {
                        let store = &linked.viewer.scene.output.kitty_image_store;
                        store.borrow_mut().remove_image(id);
                    }
                    linked.panes = panes.clone();
                    linked.render();
                    linked.pass(ms(20));
                }
                let mut shown = panes.clone();
                for (index, (id, side, shade)) in images.iter().enumerate() {
                    let scene = &linked.viewer.scene;
                    let image = match current[index] {
                        Some(old) => scene.replace(old, *side, shade + version),
                        None => scene.store(*side, shade + version),
                    };
                    current[index] = Some(image);
                    let (_, placements) =
                        shown.iter_mut().find(|(at, _)| *at == pane(*id)).unwrap();
                    placements.push((image, index as u64, *side));
                }
                linked.panes = shown;
                linked.render();
                linked.pass(ms(if how == Redraw::Replace { 100 } else { 80 }));
            }
        }

        const HOW: [Redraw; 2] = [Redraw::Replace, Redraw::DeleteThenDraw];

        /// How many versions of the image that started at shade `first` were seen, and how many
        /// of those in the second half of `versions`.
        fn shown(linked: &Linked, first: u8, versions: u8) -> (usize, usize) {
            let count = |from| linked.seen.range(from..first + versions).count();
            (count(first), count(first + versions / 2))
        }

        #[test]
        fn native_media_allowance_keeps_a_redrawn_image_on_long_distance_links() {
            const VERSIONS: u8 = 60;
            for link in LONG_DISTANCE {
                for how in HOW {
                    let mut linked = Linked::new(link);
                    redraw(&mut linked, &[(1, 512, 1)], VERSIONS, how);
                    let (all, late) = shown(&linked, 1, VERSIONS);
                    assert!(
                        all >= 10 && late >= 5,
                        "{link:?} {how:?}: {all} shown, {late} of them late"
                    );
                }
            }
        }

        #[test]
        fn native_media_allowance_keeps_two_images_redrawn_together() {
            const VERSIONS: u8 = 60;
            // 1 MiB with 256 KiB in both orders, and two of 1 MiB; in one pane and in two.
            for sides in [(512, 256), (256, 512), (512, 512)] {
                for panes in [(1, 1), (1, 2)] {
                    let images = [(panes.0, sides.0, 1), (panes.1, sides.1, 101)];
                    let mut linked = Linked::new(LONG_DISTANCE[0]);
                    redraw(&mut linked, &images, VERSIONS, Redraw::Replace);
                    let case = format!("{sides:?} in panes {panes:?}");
                    assert_eq!(linked.most_completed, 2, "{case}");
                    for first in [1, 101] {
                        let (all, late) = shown(&linked, first, VERSIONS);
                        assert!(
                            all >= 10 && late >= 5,
                            "{case}: {all} from {first} shown, {late} of them late"
                        );
                    }
                }
            }
        }

        #[test]
        fn native_media_allowance_limits_the_wait_behind_a_slow_image() {
            let mut linked = Linked::new(SLOW);
            let image = linked.viewer.scene.store(512, 1);
            linked.panes = vec![(pane(1), vec![(image, 1, 512)])];
            linked.render();
            linked.settle();
            // At 512 kbit/s and 150 ms RTT the original first chunk blocked for
            // over four seconds. The next should leave room for interactive text.
            assert!(linked.media_acks[0] < ms(1250));
            assert!(linked.media_acks[1] < ms(450));
            assert_eq!(linked.visible(), [1]);
            assert_no_leftovers(&linked);
        }

        #[test]
        fn native_media_allowance_keeps_acks_quick_while_an_image_is_redrawn() {
            const VERSIONS: u8 = 100;
            const LIMIT: Duration = Duration::from_millis(550);
            for how in HOW {
                // 196 KiB, larger than the initial probe.
                let mut linked = Linked::new(SLOW);
                redraw(&mut linked, &[(1, 224, 1)], VERSIONS, how);
                let acks = &linked.media_acks;
                assert!(acks.len() >= 3 + 10, "{how:?}: {acks:?}");
                assert!(acks[0] < Duration::from_millis(1250), "{how:?}: {acks:?}");
                assert!(
                    acks[3..].iter().all(|ack| *ack <= LIMIT),
                    "{how:?}: {acks:?}"
                );
                if how == Redraw::Replace {
                    assert!(!linked.visible().is_empty(), "no picture during redraws");
                }
                linked.settle();
                assert_eq!(linked.visible(), [VERSIONS]);
                assert_no_leftovers(&linked);
                let mut linked = Linked::new(MODERATE);
                redraw(&mut linked, &[(1, 512, 1)], VERSIONS, how);
                let acks = &linked.media_acks;
                assert!(acks.len() >= 10, "{how:?}: {acks:?}");
                assert!(acks.iter().all(|ack| *ack <= LIMIT), "{how:?}: {acks:?}");
            }
        }

        #[test]
        fn native_media_allowance_completes_the_last_versions_once_redraws_stop() {
            const VERSIONS: u8 = 30;
            for link in [LONG_DISTANCE[0], SLOW, MODERATE] {
                for how in HOW {
                    let mut linked = Linked::new(link);
                    redraw(&mut linked, &[(1, 512, 1), (2, 224, 101)], VERSIONS, how);
                    linked.settle();
                    let last = [VERSIONS, 100 + VERSIONS];
                    assert_eq!(linked.visible(), last, "{link:?} {how:?}");
                    assert_eq!(linked.viewer.state().media_usage(), MediaUsage::default());
                }
            }
        }

        /// Everything the viewer holds is shown and nothing waits to be deleted.
        fn assert_no_leftovers(linked: &Linked) {
            let scene = &linked.viewer.scene;
            let wire = &scene.wire[&VIEWER];
            let shown: BTreeSet<u64> = wire.shown.values().copied().collect();
            let resident: BTreeSet<u64> = wire.images.keys().copied().collect();
            assert_eq!(resident, shown);
            let hosts = scene.output.kitty_host_state.borrow();
            let host = &hosts[&VIEWER];
            assert!(
                host.held.is_empty() && host.freed.is_empty(),
                "{:?} {:?}",
                host.held,
                host.freed
            );
        }

        /// An image updated at a rate the link can carry, in more than one frame each time,
        /// gives way to its next version without a blank in between.
        #[test]
        fn native_media_allowance_keeps_a_picture_until_its_update_is_complete() {
            const VERSIONS: u8 = 10;
            for (link, side, every) in [
                (LONG_DISTANCE[0], 1024, 1000),
                (LONG_DISTANCE[1], 1400, 3000),
                (MODERATE, 512, 2000),
                (SLOW, 128, 3000),
            ] {
                // A program that names its placement keeps it; one that only transmits the
                // image again gets a new one.
                for uid_step in [0, 100] {
                    let case = format!("{side} over {link:?}, uids {uid_step} apart");
                    let mut linked = Linked::new(link);
                    let mut image = linked.viewer.scene.store(side, 1);
                    for version in 1..=VERSIONS {
                        if version > 1 {
                            image = linked.viewer.scene.replace(image, side, version);
                        }
                        let uid = 1 + uid_step * u64::from(version);
                        linked.panes = vec![(pane(1), vec![(image, uid, side)])];
                        linked.render();
                        linked.pass(ms(every));
                    }
                    linked.settle();
                    let loaded = linked.history.iter().skip_while(|seen| seen.is_empty());
                    let mut seen: Vec<_> = loaded.cloned().collect();
                    // Every update took more than one frame.
                    assert!(
                        seen.len() >= 2 * usize::from(VERSIONS) - 1,
                        "{case}: {seen:?}"
                    );
                    seen.dedup();
                    let versions: Vec<_> = (1..=VERSIONS).map(|version| vec![version]).collect();
                    assert_eq!(seen, versions, "{case}");
                    assert_no_leftovers(&linked);
                }
            }
        }

        /// The last complete version also stays while redraws outpace the link.
        #[test]
        fn native_media_allowance_keeps_a_picture_while_redraws_outpace_the_link() {
            let mut linked = Linked::new(MODERATE);
            let image = linked.viewer.scene.store(512, 1);
            linked.panes = vec![(pane(1), vec![(image, 0, 512)])];
            linked.render();
            linked.settle();
            assert_eq!(linked.visible(), [1]);
            linked.history.clear();
            let scene = &linked.viewer.scene;
            let mut image = scene.replace(image, 512, 2);
            for version in 3..=30 {
                linked.panes = vec![(pane(1), vec![(image, 0, 512)])];
                linked.render();
                linked.pass(ms(100));
                image = linked.viewer.scene.replace(image, 512, version);
            }
            assert!(linked.history.len() > 3, "{:?}", linked.history);
            assert!(linked.history.iter().all(|seen| seen[..] == [1]));
            linked.panes = vec![(pane(1), vec![(image, 0, 512)])];
            linked.render();
            linked.settle();
            assert_eq!(linked.visible(), [30]);
            assert_no_leftovers(&linked);
        }

        /// A replaced picture stays only for a replacement that is on its way to the same place.
        #[test]
        fn native_media_allowance_takes_down_a_picture_nothing_replaces_in_place() {
            type Change = fn(&mut Linked, InternalImageId);
            let changes: [(&str, Change, &[u8]); 6] = [
                ("nothing", |_, _| {}, &[1]),
                ("removed", |linked, _| linked.panes[0].1.clear(), &[]),
                ("moved", |linked, _| linked.panes[0].1[0].1 = 2, &[]),
                (
                    "resized",
                    |linked, new| {
                        let new = linked.viewer.scene.replace(new, 500, 3);
                        linked.panes[0].1[0] = (new, 1, 500);
                    },
                    &[],
                ),
                (
                    "freed",
                    |linked, new| {
                        let store = &linked.viewer.scene.output.kitty_image_store;
                        store.borrow_mut().remove_image(new);
                        linked.panes[0].1.clear();
                    },
                    &[],
                ),
                (
                    "freed without its pane",
                    |linked, new| {
                        let store = &linked.viewer.scene.output.kitty_image_store;
                        store.borrow_mut().remove_image(new);
                        linked.panes.clear();
                    },
                    &[],
                ),
            ];
            for (name, change, visible) in changes {
                let mut linked = Linked::new(MODERATE);
                let old = linked.viewer.scene.store(512, 1);
                linked.panes = vec![(pane(1), vec![(old, 1, 512)])];
                linked.render();
                linked.settle();
                let new = linked.viewer.scene.replace(old, 512, 2);
                linked.panes = vec![(pane(1), vec![(new, 1, 512)])];
                linked.render();
                assert_eq!(linked.visible(), [1], "{name}: the replacement is loading");
                change(&mut linked, new);
                assert!(linked.receive_ack(None), "{name}");
                if linked.in_flight.is_empty() {
                    linked.render();
                }
                assert_eq!(linked.visible(), visible, "{name}");
                linked.settle();
                assert_no_leftovers(&linked);
            }
        }

        /// Redraws the image in pane `redrawn` every 100 ms, shows a still one in pane `still`
        /// after a while, and returns how many redraws later the still one appeared.
        fn still_beside_redrawn(
            link: (u64, u64),
            (redrawn, side): (u32, u32),
            (still, still_side): (u32, u32),
        ) -> Option<usize> {
            const STILL: u8 = 250;
            let mut linked = Linked::new(link);
            let mut image = linked.viewer.scene.store(side, 0);
            let fixed = linked.viewer.scene.store(still_side, STILL);
            for version in 1..=200u8 {
                image = linked.viewer.scene.replace(image, side, version);
                linked.panes = vec![(pane(redrawn), vec![(image, 0, side)])];
                if version > 60 {
                    linked
                        .panes
                        .push((pane(still), vec![(fixed, 1, still_side)]));
                }
                linked.render();
                linked.pass(ms(100));
                if linked.visible().contains(&STILL) {
                    return Some(usize::from(version) - 60);
                }
            }
            None
        }

        /// An image redrawn faster than it loads does not keep others from loading, whichever
        /// pane comes first.
        #[test]
        fn native_media_allowance_loads_a_still_image_beside_a_redrawn_one() {
            for (link, redrawn, still, redraws) in [
                (MODERATE, 512, 32, 15),
                (MODERATE, 512, 128, 15),
                (MODERATE, 512, 512, 40),
                (LONG_DISTANCE[0], 1024, 128, 10),
                (LONG_DISTANCE[0], 732, 128, 10),
                (SLOW, 128, 32, 15),
                (SLOW, 128, 128, 60),
            ] {
                for panes in [(1, 2), (2, 1)] {
                    let took = still_beside_redrawn(link, (panes.0, redrawn), (panes.1, still));
                    assert!(
                        took.is_some_and(|took| took <= redraws),
                        "{still} beside {redrawn} over {link:?} in panes {panes:?}: {took:?}"
                    );
                }
            }
        }

        /// Nor does a large image that loads for long stop one that fits beside it.
        #[test]
        fn native_media_allowance_keeps_a_redrawn_image_beside_a_large_one() {
            let mut linked = Linked::new(LONG_DISTANCE[0]);
            let mut image = linked.viewer.scene.store(256, 0);
            let large = linked.viewer.scene.store(2048, 250);
            let mut beside = BTreeSet::new();
            for version in 1..=200u8 {
                image = linked.viewer.scene.replace(image, 256, version);
                linked.panes = vec![
                    (pane(1), vec![(image, 0, 256)]),
                    (pane(2), vec![(large, 1, 2048)]),
                ];
                linked.render();
                linked.pass(ms(100));
                if linked.visible().contains(&250) {
                    assert!(beside.len() >= 5, "{beside:?}");
                    return;
                }
                beside.extend(linked.visible());
            }
            panic!("the large image never completes: {beside:?}");
        }

        /// Many small images overload the budget again and again while they load. That is one
        /// episode, and one warning, until the budget has drained.
        #[test]
        fn native_media_overload_episode_lasts_until_the_budget_drains() {
            let mut linked = Linked::new(SLOW);
            let load = |linked: &mut Linked, sides: u32, count: u8| {
                linked.panes = (1..=3)
                    .map(|id| {
                        let shown = (0..count)
                            .map(|n| (linked.viewer.scene.store(sides, n), u64::from(n), sides))
                            .collect();
                        (pane(id), shown)
                    })
                    .collect();
                linked.render();
                linked.settle();
                assert_eq!(linked.visible().len(), 3 * usize::from(count));
                assert_eq!(linked.viewer.state().media_usage(), MediaUsage::default());
            };
            // 81 images of 64 KiB, against 32 budget entries.
            load(&mut linked, 128, 27);
            assert_eq!(linked.overloads, 1);
            assert!(linked.viewer.state().overloaded);
            // The first reservation after the budget drained ends the episode.
            let image = linked.viewer.scene.store(256, 200);
            linked.panes = vec![
                (pane(1), vec![(image, 0, 256)]),
                (pane(2), Vec::new()),
                (pane(3), Vec::new()),
            ];
            linked.render();
            linked.settle();
            assert_eq!(linked.visible(), [200]);
            assert!(!linked.viewer.state().overloaded);
            assert_eq!(linked.overloads, 1);
            load(&mut linked, 128, 27);
            assert_eq!(linked.overloads, 2);
        }
    }
}

#[test]
fn pane_grid_frame_pressure_revokes_and_recovers_once() {
    let mut state = NativeRenderState::default();
    state.agreement.features |= caps::PANE_GRIDS;
    let size = Size { cols: 80, rows: 24 };
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 80,
            rows: 24,
            ..Default::default()
        }],
    };
    let id = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    let scroll = [NativePaneScroll {
        header_rows: 0,
        pane: id,
        state: None,
        supervisor: None,
    }];
    let limit = yinz_runtime::consts::MAX_IPC_FRAME_LEN;
    let render = |s: &mut NativeRenderState, room: usize| {
        s.seq += 1;
        s.size = Some(size);
        let mut builder = FrameBuilder::new(80, 24, s.seq);
        builder.set_full_repaint(true);
        builder.push_geometry(&geometry);
        builder.sideband_mut().resize(limit - room, 42);
        let mut bytes = builder.finish();
        s.grid.source(&geometry, &scroll, size, None);
        s.grid.visible = vec![(id, 0)];
        s.grid.write(
            &mut bytes,
            Some(&geometry),
            s.seq,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &HashSet::new(),
        );
        assert!(bytes.len() + 128 < limit);
        let view = decode(&bytes).unwrap();
        assert_eq!(view.sideband().len(), limit - room);
        view.pane_grids
    };
    let initial = render(&mut state, limit).unwrap();
    assert!(state.accept_metrics(
        PaneMetrics {
            epoch: initial.metrics.epoch,
            revision: 1,
            normal: (8, 20),
            scaled: yinz_types::structured_render::ScaledCells::compact((6, 16))
        },
        Some(SizeInPixels {
            width: 8,
            height: 20
        })
    ));
    // The compact grid of 80 by 24 normal cells.
    let grid_size = (106, 30);
    state.grid.panes.insert(
        id,
        pane_grid::RetainedGrid {
            scale: TextScale::COMPACT,
            size: grid_size,
            cells: vec![WireCell::BLANK; 3180],
            ..Default::default()
        },
    );
    let full = render(&mut state, limit).unwrap();
    assert_eq!(full.panes[0].cells.len(), 3180);
    let bound = render(&mut state, 2048).unwrap();
    assert_eq!(bound.panes[0].size, (0, 0));
    assert_ne!(bound.metrics.epoch, full.metrics.epoch);
    state.acknowledge(3);
    assert!(state.retry_grid(3));
    assert!(render(&mut state, 512).is_none());
    assert!(!state.grid_bound());
    state.acknowledge(4);
    assert!(!state.retry_grid(4));
    let recovered = render(&mut state, limit).unwrap();
    assert_ne!(bound.metrics.epoch, recovered.metrics.epoch);
    assert_eq!(recovered.panes[0].cells.len(), 3180);
}

#[test]
fn pane_grid_supplied_compact_content_uses_the_live_target_and_padding_checks() {
    use yinz_types::{mouse::MouseEvent, position::Position};
    let size = Size { cols: 2, rows: 1 };
    let cell = Some(SizeInPixels {
        width: 8,
        height: 20,
    });
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 2,
            rows: 1,
            ..Default::default()
        }],
    };
    let id = PaneId::Plugin(yinz_types::internal_ids::PluginId::new(1));
    let scroll = [NativePaneScroll {
        header_rows: 0,
        pane: id,
        state: None,
        supervisor: None,
    }];
    let mut state = NativeRenderState::default();
    state.agreement.features |= caps::PANE_GRIDS;
    state.size = Some(size);
    state.grid.source(&geometry, &scroll, size, None);
    state.grid.visible = vec![(id, 0)];
    let mut first = FrameBuilder::new(2, 1, 1);
    first.push_geometry(&geometry);
    state.grid.write(
        &mut first.finish(),
        Some(&geometry),
        1,
        &HashSet::new(),
        &HashSet::new(),
        false,
        &HashSet::new(),
    );
    let metrics = PaneMetrics {
        epoch: 1,
        revision: 1,
        normal: (8, 20),
        scaled: yinz_types::structured_render::ScaledCells::compact((6, 16)),
    };
    let mut b = FrameBuilder::new(2, 1, 2);
    b.push_geometry(&geometry);
    let mut frame = b.finish();
    let pane = PaneGrid {
        token: 1,
        scale: yinz_types::structured_render::TextScale::COMPACT,
        size: metrics
            .capacity(&geometry.panes[0], TextScale::COMPACT)
            .unwrap(),
        cells: vec![WireCell::BLANK; 2],
        ..Default::default()
    };
    state.grid.publish(
        &mut frame,
        PaneGrids {
            metrics,
            panes: vec![pane],
        },
        None,
        2,
        false,
        BTreeSet::new(),
    );
    let grids = decode(&frame).unwrap().pane_grids.unwrap();
    let hit = |x, dx| {
        state.pane_hit(
            PaneMouse {
                epoch: grids.metrics.epoch,
                revision: 1,
                token: grids.panes[0].token,
                dx,
                dy: 0,
                event: MouseEvent::new_left_press_event(Position::new(0, x)),
            },
            None,
            &geometry,
            &scroll,
            size,
            None,
            cell,
        )
    };
    assert_eq!(hit(0, 5).unwrap().local, Some((id, Position::new(0, 0))));
    assert_eq!(hit(0, 6).unwrap().local, Some((id, Position::new(0, 1))));
    // Past the last whole cell the pane is hit, but at a position outside its grid.
    let past = hit(1, 4).unwrap();
    assert_eq!(past.target, Some(id));
    assert_eq!(past.local, Some((id, Position::new(0, 2))));
}

#[test]
fn compact_pane_images_fall_back_for_their_own_pane() {
    let rect = |x| PaneRect {
        x,
        cols: 4,
        rows: 1,
        ..Default::default()
    };
    let geometry = GeometryRecord {
        panes: vec![rect(0), rect(4)],
    };
    let ids = [1, 2].map(|id| PaneId::Plugin(yinz_types::internal_ids::PluginId::new(id)));
    let scroll = ids.map(|pane| NativePaneScroll {
        pane,
        header_rows: 0,
        state: None,
        supervisor: None,
    });
    let size = Size { cols: 8, rows: 1 };
    let mut state = NativeRenderState::default();
    state.agreement.features |= caps::PANE_GRIDS;
    let write = |state: &mut NativeRenderState, seq, images: &[PaneId]| {
        state.grid.source(&geometry, &scroll, size, None);
        state.grid.visible = ids.map(|id| (id, 0)).to_vec();
        let mut builder = FrameBuilder::new(8, 1, seq);
        builder.push_geometry(&geometry);
        let mut frame = builder.finish();
        state.grid.write(
            &mut frame,
            Some(&geometry),
            seq,
            &images.iter().copied().collect(),
            &HashSet::new(),
            false,
            &HashSet::new(),
        );
        decode(&frame).unwrap().pane_grids.unwrap().panes
    };
    write(&mut state, 1, &[]);
    let cell = SizeInPixels {
        width: 8,
        height: 16,
    };
    let metrics = PaneMetrics {
        epoch: 1,
        revision: 1,
        normal: (8, 16),
        scaled: yinz_types::structured_render::ScaledCells::compact((4, 8)),
    };
    assert!(state.accept_metrics(metrics, Some(cell)));
    for id in ids {
        state.grid.panes.insert(
            id,
            pane_grid::RetainedGrid {
                scale: TextScale::COMPACT,
                size: (8, 2),
                cells: vec![WireCell::BLANK; 16],
                ..Default::default()
            },
        );
    }
    let sized = |panes: Vec<PaneGrid>| panes.iter().map(|pane| pane.size).collect::<Vec<_>>();
    assert_eq!(sized(write(&mut state, 2, &[])), [(8, 2), (8, 2)]);
    assert_eq!(sized(write(&mut state, 3, &ids[..1])), [(0, 0), (8, 2)]);
    // An image is not a missing grid: no repaint would bring the grid back.
    state.acknowledge(3);
    assert!(!state.retry_grid(3));
    assert_eq!(sized(write(&mut state, 4, &[])), [(8, 2), (8, 2)]);
}
