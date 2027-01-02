//! A native client that stops acknowledging beside viewers that keep up: they get every frame,
//! and it gets one repaint, composed for it alone, once its window reopens.
use super::super::super::capabilities::kitty_rgba_upload;
use super::*;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use yinz_runtime::native_media::{
    PORTABLE_FRAME_MEDIA_MAX_BYTES, PORTABLE_FRAME_MEDIA_MIN_BYTES,
    PORTABLE_FRAME_MEDIA_START_BYTES,
};
use yinz_types::data::{OverlayPlacement, PaletteColor};
use yinz_types::geometry::{FloatingPaneCoordinates, PercentOrFixed};
use yinz_types::internal_ids::NotificationId;
use yinz_types::structured_render::{
    decode, CursorState, GraphicsMedium, GraphicsRecord, PaneRect, WireCell,
};

const THIRD_CLIENT: ClientId = ClientId::new(3);
const WATCHER: ClientId = ClientId::new(9);
const TOAST: &str = "build finished";

/// Everything a native terminal keeps between frames, with links and images resolved, so that
/// pictures of different attachments compare.
#[derive(Clone, Default)]
pub(super) struct Picture {
    cols: usize,
    rows: usize,
    cells: Vec<WireCell>,
    /// The text of each cell that shows a cluster. Its ID means something only in its own frame.
    clusters: HashMap<usize, String>,
    links: HashMap<u8, String>,
    cursor: Option<CursorState>,
    panes: Vec<PaneRect>,
    /// Each image's first pixel byte and size in bytes.
    images: HashMap<u64, (u8, usize)>,
    transfers: HashMap<u64, Vec<u8>>,
    placements: BTreeMap<(u64, u64), GraphicsRecord>,
    /// Sideband bytes of every frame so far.
    sideband: Vec<u8>,
}

impl Picture {
    pub(super) fn apply(&mut self, bytes: &[u8]) {
        let frame = decode(bytes).unwrap();
        let header = frame.header();
        if header.full_repaint() || header.clear() {
            (self.cols, self.rows) = (header.cols as usize, header.rows as usize);
            self.cells = vec![WireCell::BLANK; self.cols * self.rows];
            self.clusters.clear();
            self.images.clear();
            self.transfers.clear();
            self.placements.clear();
        }
        for shift in frame.shifts().entries {
            shift.apply(&mut self.cells, self.cols, self.rows);
            self.clusters = std::mem::take(&mut self.clusters)
                .into_iter()
                .filter_map(|(at, text)| {
                    let at = shift.moved_position(at, self.cols).unwrap_or(Some(at))?;
                    Some((at, text))
                })
                .collect();
        }
        frame.apply(&mut self.cells, self.cols, self.rows);
        let clusters = frame.clusters();
        for (row, cells) in frame.rows() {
            let start = usize::from(row.y) * self.cols + usize::from(row.x0);
            for (at, cell) in (start..).zip(cells.iter()) {
                self.clusters.remove(&at);
                if let Some(id) = cell.cluster_id() {
                    let text = clusters.get(id).expect("a cluster of this frame");
                    self.clusters.insert(at, text.to_owned());
                }
            }
        }
        for entry in frame.links().entries {
            self.links.insert(entry.id, entry.uri);
        }
        for record in frame.graphics() {
            self.apply_graphics(record);
        }
        if let Some(geometry) = frame.geometry() {
            self.panes = geometry.panes;
        }
        let cursor = frame.cursor();
        self.cursor = cursor.visible.then_some(cursor);
        self.sideband.extend_from_slice(frame.sideband());
    }

    fn apply_graphics(&mut self, record: GraphicsRecord) {
        match record {
            GraphicsRecord::Residency {
                id, medium, data, ..
            } => {
                let pixels = match medium {
                    GraphicsMedium::Transfer => {
                        let id = u64::from_le_bytes(data.try_into().unwrap());
                        self.transfers.remove(&id).expect("a complete transfer")
                    },
                    _ => data,
                };
                self.images.insert(id, (pixels[0], pixels.len()));
            },
            GraphicsRecord::DisplaySize { id, .. } => {
                assert!(
                    self.images.contains_key(&id),
                    "display size follows residency"
                );
            },
            GraphicsRecord::Placement {
                image_id,
                placement_id,
                ..
            } => {
                assert!(self.images.contains_key(&image_id), "a resident image");
                self.placements.insert((image_id, placement_id), record);
            },
            GraphicsRecord::DeleteImage { id } => {
                self.images.remove(&id);
                self.placements.retain(|(image, _), _| *image != id);
            },
            GraphicsRecord::DeletePlacement {
                image_id,
                placement_id,
            } => {
                self.placements.remove(&(image_id, placement_id));
            },
            GraphicsRecord::Clear => {
                self.images.clear();
                self.placements.clear();
            },
            GraphicsRecord::TransferChunk {
                transfer_id,
                offset,
                data,
                ..
            } => {
                let transfer = self.transfers.entry(transfer_id).or_default();
                assert_eq!(transfer.len(), offset as usize);
                transfer.extend(data);
            },
            GraphicsRecord::TransferCancel { transfer_id } => {
                self.transfers.remove(&transfer_id);
            },
            GraphicsRecord::SixelChunk { .. } => {},
        }
    }

    pub(super) fn text(&self) -> String {
        self.cells
            .chunks(self.cols.max(1))
            .map(|row| row.iter().map(WireCell::character).collect::<String>() + "\n")
            .collect()
    }

    /// Each cell's text, style and link.
    fn cells(&self) -> Vec<(String, WireCell, Option<&str>)> {
        self.cells
            .iter()
            .enumerate()
            .map(|(at, cell)| {
                let text = match cell.cluster_id() {
                    Some(_) => self.clusters[&at].clone(),
                    None => cell.character().to_string(),
                };
                let link = (cell.link != 0).then(|| self.links[&cell.link].as_str());
                let style = WireCell {
                    ch: 0,
                    link: 0,
                    ..*cell
                };
                (text, style, link)
            })
            .collect()
    }

    fn uris(&self) -> Vec<&str> {
        let mut uris: Vec<_> = self.cells().iter().filter_map(|cell| cell.2).collect();
        uris.dedup();
        uris
    }

    /// Where each placed image is and what it shows.
    fn placed(&self) -> Vec<([u32; 4], (u8, usize))> {
        self.placements
            .values()
            .map(|record| match record {
                GraphicsRecord::Placement {
                    image_id,
                    cell_x,
                    cell_y,
                    source_width,
                    source_height,
                    ..
                } => (
                    [*cell_x, *cell_y, *source_width, *source_height],
                    self.images[image_id],
                ),
                _ => unreachable!(),
            })
            .collect()
    }

    #[track_caller]
    pub(super) fn assert_same(&self, other: &Picture, what: &str) {
        assert_eq!(self.text(), other.text(), "{what}");
        assert_eq!(self.cursor, other.cursor, "{what}");
        assert_eq!(self.panes, other.panes, "{what}");
        assert_eq!(self.placed(), other.placed(), "{what}");
        assert_eq!(self.cols, other.cols, "{what}");
        for (at, (a, b)) in self.cells().iter().zip(other.cells()).enumerate() {
            let at = (at / self.cols, at % self.cols);
            assert_eq!(a, &b, "{what}: the cell at {at:?}");
        }
    }

    /// Bells outside operating system commands, which may end in the same byte.
    fn bells(&self) -> usize {
        let mut rest = self.sideband.as_slice();
        let mut bells = 0;
        while let [byte, tail @ ..] = rest {
            rest = tail;
            if *byte == 7 {
                bells += 1;
            } else if *byte == 0x1b && tail.first() == Some(&b']') {
                let end = tail.iter().position(|byte| [7, 0x1b].contains(byte));
                rest = &tail[end.map_or(tail.len(), |end| end + 1)..];
            }
        }
        bells
    }

    fn sideband_count(&self, text: &str) -> usize {
        String::from_utf8_lossy(&self.sideband)
            .matches(text)
            .count()
    }
}

/// A layer that every ordinary pass composes again, also on an idle tab.
#[derive(Clone, Copy, Debug)]
enum Layer {
    Toast,
    TranslucentOverlay,
    /// The clients focus different panes, so each is drawn the others' cursors.
    OtherCursors,
}

const LAYERS: [Layer; 3] = [Layer::Toast, Layer::TranslucentOverlay, Layer::OtherCursors];

impl Session {
    /// Native clients on one tab: the first and `others`, all caught up.
    fn with(others: &[ClientId]) -> Self {
        let mut session = Session::new(true);
        for client in others {
            session.join(*client);
        }
        session.settle();
        session
    }

    fn join(&mut self, client: ClientId) {
        self.paced.screen.add_client(client).unwrap();
        self.paced.screen.set_client_size(client, SIZE).unwrap();
        self.negotiate(client);
    }

    fn natives(&self) -> Vec<ClientId> {
        let clients = &self.paced.screen.core.native_render_clients;
        clients.keys().copied().collect()
    }

    /// Acknowledges the last frame a client received.
    fn ack_all(&mut self, client: ClientId) {
        if let Some(viewer) = self.viewers.get(&client) {
            let seq = viewer.seq;
            self.ack(client, seq);
        }
    }

    /// Renders and acknowledges for every client until no pass is requested.
    fn settle(&mut self) {
        let clients = self.natives();
        self.render();
        for client in &clients {
            self.ack_all(*client);
        }
        self.quiet_with(&clients);
    }

    /// Runs each requested pass, with `clients` acknowledging what they get, until none is.
    /// Returns the frames sent to them. Nothing else changes, so it has to end.
    #[track_caller]
    fn quiet_with(&mut self, clients: &[ClientId]) -> Rendered {
        let mut all = Rendered::default();
        for _ in 0..12 {
            if self.renders_requested() == 0 {
                return all;
            }
            let rendered = self.pass(clients);
            for (client, sent) in rendered.native {
                all.native.entry(client).or_default().extend(sent);
            }
        }
        panic!("the session never went quiet: {all:?}");
    }

    /// One pass, whose frames only `healthy` acknowledge.
    fn pass(&mut self, healthy: &[ClientId]) -> Rendered {
        let rendered = self.render();
        for client in healthy {
            if let Some(last) = rendered.native(*client).last() {
                self.ack(*client, last.seq);
            }
        }
        rendered
    }

    /// Fills the windows of `slow`, which are on the tab of `terminal`, with frames that
    /// `healthy` acknowledge. What the slow clients show is still current.
    #[track_caller]
    fn hold(&mut self, terminal: u32, slow: &[ClientId], healthy: &[ClientId]) {
        let full = |session: &Session, client: &ClientId| {
            session.paced.screen.native_window_is_full(*client)
        };
        // A pane under a translucent overlay is redrawn whole, which one frame is enough for.
        for n in 0..WINDOW_FRAMES {
            self.print_to(
                TerminalId::new(terminal),
                &format!("\x1b[{};1Hsent-{n}", n + 1),
            );
            let rendered = self.pass(healthy);
            for client in slow {
                assert_eq!(rendered.native(*client).len(), 1, "{rendered:?}");
            }
            if slow.iter().any(|client| full(self, client)) {
                break;
            }
        }
        self.quiet_with(healthy);
        for client in slow {
            assert!(full(self, client) && !self.is_stale(*client), "{client:?}");
        }
    }

    /// `hold`, then output that the slow clients miss.
    #[track_caller]
    fn hold_back(&mut self, terminal: u32, slow: &[ClientId], healthy: &[ClientId]) {
        self.hold(terminal, slow, healthy);
        for n in 0..3 {
            self.print_to(TerminalId::new(terminal), &format!("\x1b[6;1Hmissed-{n}"));
            let rendered = self.pass(healthy);
            for client in slow {
                assert!(rendered.native(*client).is_empty(), "{rendered:?}");
            }
        }
    }

    fn is_stale(&self, client: ClientId) -> bool {
        self.paced.screen.core.native_render_clients[&client]
            .skipped_frames()
            .is_some()
    }

    fn tab_mut(&mut self, tab: u64) -> &mut crate::tab::Tab {
        let tabs = &mut self.paced.screen.core.tabs;
        tabs.values_mut()
            .find(|candidate| candidate.id().get() as u64 == tab)
            .unwrap()
    }

    fn deferred(&self) -> Vec<TabId> {
        let mut tabs: Vec<_> = self
            .paced
            .screen
            .core
            .deferred_render_tabs
            .iter()
            .copied()
            .collect();
        tabs.sort_unstable();
        tabs
    }

    /// What `client` shows is what a fresh repaint, which starts by clearing, gives it.
    #[track_caller]
    fn assert_current(&mut self, client: ClientId, what: &str) {
        let before = self.pictures[&client].clone();
        self.ack_all(client);
        self.paced.screen.request_client_repaint(client).unwrap();
        let repaint = self.render();
        assert!(
            matches!(repaint.native(client), [sent] if sent.cleared),
            "{what}: {repaint:?}"
        );
        before.assert_same(&self.pictures[&client], what);
        self.settle();
    }

    fn cell_size(&mut self) {
        *self.paced.screen.core.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 8,
            height: 16,
        });
    }

    fn add_layer(&mut self, layer: Layer, tab: u64) {
        let screen = &mut self.paced.screen;
        match layer {
            Layer::Toast => {
                if screen.notices.notifications.is_empty() {
                    show_toast(screen);
                }
            },
            Layer::TranslucentOverlay => {
                let mut config = test_screen_config();
                config.background_opacity = 50;
                config.theme.text_unselected.background = PaletteColor::Rgb((0, 0, 0));
                screen
                    .reconfigure(config, Keybinds::default(), CLIENT)
                    .unwrap();
                let fixed = |value| Some(PercentOrFixed::Fixed(value));
                self.tab_mut(tab)
                    .new_pane(
                        PaneId::Terminal(TerminalId::new(70 + tab as u32)),
                        None,
                        None,
                        false,
                        false,
                        NewPanePlacement::Overlay(OverlayPlacement {
                            background_opacity: Some(50),
                            coordinates: Some(FloatingPaneCoordinates {
                                x: fixed(20),
                                y: fixed(2),
                                width: fixed(40),
                                height: fixed(6),
                                borderless: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                        Some(CLIENT),
                        None,
                    )
                    .unwrap();
            },
            Layer::OtherCursors => {
                let pane = PaneId::Terminal(TerminalId::new(70 + tab as u32));
                add_pane_to_tab(screen, TabId::new(tab as usize), pane, false);
                let viewers: Vec<_> = screen
                    .core
                    .active_tab_ids
                    .iter()
                    .filter(|(_, active)| **active == TabId::new(tab as usize))
                    .map(|(client, _)| *client)
                    .collect();
                for (n, client) in viewers.into_iter().enumerate() {
                    let focus = if n % 2 == 0 {
                        pane
                    } else {
                        PaneId::Terminal(TerminalId::new(1 + tab as u32))
                    };
                    self.tab_mut(tab)
                        .focus_pane_with_id(focus, false, false, client)
                        .unwrap();
                }
            },
        }
        self.settle();
    }

    fn watch(&mut self, followed: ClientId) {
        let screen = &mut self.paced.screen;
        screen.add_watcher_client(WATCHER).unwrap();
        screen.set_watcher_size(WATCHER, SIZE);
        screen.set_followed_client(followed).unwrap();
        self.settle();
    }

    /// A second tab with terminal 2, which the first client switches to.
    fn second_tab(&mut self) {
        new_tab(&mut self.paced.screen, 2, TabId::new(1));
        assert_eq!(self.active_tab(CLIENT), TabId::new(1));
        self.settle();
    }

    fn active_tab(&self, client: ClientId) -> TabId {
        self.paced.screen.core.active_tab_ids[&client]
    }

    fn print_rich(&mut self) {
        let bytes = [
            b"\x1b[8;3H\x1b]8;;https://example.com/a\x1b\\first\x1b]8;;\x1b\\ \
              \x1b]8;;https://example.com/b\x1b\\second\x1b]8;;\x1b\\ e\xcc\x81\x1b[31;4mred\x1b[m\
              \x1b[10;5H"
                .to_vec(),
            kitty_rgba_upload(1, 32, 9),
            b"\x1b[12;7H\x1b[4 q".to_vec(),
        ]
        .concat();
        self.print(&String::from_utf8(bytes).unwrap());
    }
}

#[test]
fn the_repaint_matches_the_healthy_viewer_and_a_fresh_clearing_repaint() {
    let mut session = Session::with(&[OTHER_CLIENT]);
    session.cell_size();
    session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
    session.print_rich();
    session.pass(&[OTHER_CLIENT]);
    session.quiet_with(&[OTHER_CLIENT]);
    let before = session.pictures[&OTHER_CLIENT].clone();

    session.ack_all(CLIENT);
    assert_eq!(session.renders_requested(), 1);
    let recovery = session.render().only(CLIENT);
    assert!(!recovery.cleared, "nothing cleared the display");
    let picture = &session.pictures[&CLIENT];
    assert_eq!(
        picture.uris(),
        ["https://example.com/a", "https://example.com/b"]
    );
    assert_eq!(picture.placed().len(), 1);
    assert_eq!(picture.placed()[0].1 .0, 9);
    let cursor = picture.cursor.expect("a visible cursor");
    assert_eq!((cursor.x, cursor.y), (6, 11));
    picture.assert_same(&before, "the healthy viewer");
    session.pictures[&OTHER_CLIENT].assert_same(&before, "the healthy viewer is left alone");
    session.ack_all(CLIENT);
    assert_eq!(session.renders_requested(), 0);
    session.assert_current(CLIENT, "a fresh repaint");
}

#[test]
fn encoded_bytes_hold_a_client_back_beside_a_healthy_one() {
    let mut session = Session::with(&[OTHER_CLIENT]);
    let mut len = 0;
    for ch in ['a', 'b'] {
        assert!(len < WINDOW_BYTES);
        session.print_rows(9, ch);
        len += session.pass(&[OTHER_CLIENT]).native(CLIENT)[0].len;
    }
    assert!(len >= WINDOW_BYTES);
    for n in 0..3 {
        session.print(&format!("\x1b[12;1Hpast-{n}"));
        let rendered = session.pass(&[OTHER_CLIENT]);
        assert!(rendered.native(CLIENT).is_empty());
        assert_eq!(rendered.native(OTHER_CLIENT).len(), 1);
    }
    session.ack_all(CLIENT);
    session.render().only(CLIENT);
    assert!(session.text(CLIENT).contains("past-2"));
    session.assert_current(CLIENT, "after the byte limit");
}

/// New output in the pass that recovers a client reaches the healthy one as the delta it would
/// have been anyway.
#[test]
fn a_repaint_does_not_enlarge_the_healthy_viewers_delta() {
    let mut lengths = vec![];
    for recovers in [false, true] {
        let mut session = Session::with(&[OTHER_CLIENT]);
        session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
        session.print("\x1b[7;1Hnew output");
        if recovers {
            session.ack_all(CLIENT);
        }
        let rendered = session.pass(&[OTHER_CLIENT]);
        assert_eq!(rendered.native(CLIENT).len(), usize::from(recovers));
        let [sent] = rendered.native(OTHER_CLIENT) else {
            panic!("{rendered:?}")
        };
        lengths.push(sent.len);
        if recovers {
            assert_eq!(session.text(CLIENT), session.text(OTHER_CLIENT));
            assert!(session.text(CLIENT).contains("new output"));
            session.assert_current(CLIENT, "recovered with new output");
        }
    }
    assert_eq!(lengths[0], lengths[1]);
}

#[test]
fn a_layer_is_recovered_without_a_frame_for_anyone_else() {
    for layer in LAYERS {
        for followed in [CLIENT, OTHER_CLIENT] {
            let mut session = Session::with(&[OTHER_CLIENT]);
            session.add_layer(layer, 0);
            session.watch(followed);
            session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
            session.ack_all(CLIENT);
            assert_eq!(session.renders_requested(), 1, "{layer:?}");
            session.render().only(CLIENT);
            let text = session.text(CLIENT);
            assert!(text.contains("missed-2"), "{layer:?}: {text}");
            assert_eq!(text.contains(TOAST), matches!(layer, Layer::Toast));
            // The debouncer can deliver a pass that nothing asked for.
            for _ in 0..2 {
                assert_eq!(session.render(), Rendered::default(), "{layer:?}");
            }
            session.ack_all(CLIENT);
            assert_eq!(session.renders_requested(), 0, "{layer:?}");
            assert_eq!(session.render(), Rendered::default(), "{layer:?}");
            session.assert_current(CLIENT, "recovered");
            session.assert_current(OTHER_CLIENT, "healthy");
        }
    }
}

#[test]
fn two_slow_viewers_recover_in_either_order_or_together() {
    for layer in LAYERS {
        for order in [
            vec![vec![CLIENT], vec![THIRD_CLIENT]],
            vec![vec![THIRD_CLIENT], vec![CLIENT]],
            vec![vec![CLIENT, THIRD_CLIENT]],
        ] {
            let mut session = Session::with(&[OTHER_CLIENT, THIRD_CLIENT]);
            session.add_layer(layer, 0);
            session.hold_back(1, &[CLIENT, THIRD_CLIENT], &[OTHER_CLIENT]);
            for together in &order {
                for client in together {
                    session.ack_all(*client);
                }
                assert!(session.renders_requested() > 0);
                let rendered = session.render();
                assert_eq!(rendered.native.len(), together.len(), "{rendered:?}");
                for client in together {
                    assert_eq!(rendered.native(*client).len(), 1, "{layer:?} {order:?}");
                    session.ack_all(*client);
                }
                assert_eq!(session.renders_requested(), 0, "{layer:?} {order:?}");
                for _ in 0..2 {
                    assert_eq!(session.render(), Rendered::default());
                }
            }
            for client in [CLIENT, THIRD_CLIENT, OTHER_CLIENT] {
                session.assert_current(client, "after both recovered");
            }
        }
    }
}

/// Every viewer of the tab is behind, so the tab is deferred. Both ACKs share one debounced
/// pass, and the debouncer delivers a second.
#[test]
fn a_duplicate_pass_after_a_deferred_tab_resumes_sends_nothing() {
    for layer in LAYERS {
        for order in [[CLIENT, OTHER_CLIENT], [OTHER_CLIENT, CLIENT]] {
            let mut session = Session::with(&[OTHER_CLIENT]);
            session.add_layer(layer, 0);
            session.hold(1, &order, &[]);
            session.print_deferred("both are behind");
            for client in order {
                session.ack_all(client);
            }
            assert!(session.renders_requested() > 0);
            let resumed = session.render();
            for client in order {
                assert_eq!(resumed.native(client).len(), 1, "{layer:?}: {resumed:?}");
                assert!(session.text(client).contains("both are behind"));
            }
            assert_eq!(session.render(), Rendered::default(), "{layer:?}");
            assert_eq!(session.deferred(), []);
            for client in order {
                session.ack_all(client);
            }
            session.quiet_with(&order);
            assert_eq!(session.deferred(), []);
            session.assert_current(CLIENT, "resumed");
        }
    }
}

/// The first client on the second tab, whose window is full and whose tab is deferred, with
/// `others` on the first tab, their windows full as well.
fn two_held_tabs(layer: Layer, others: &[ClientId]) -> Session {
    let mut session = Session::with(others);
    session.second_tab();
    for tab in [0, 1] {
        session.add_layer(layer, tab);
    }
    session.hold(2, &[CLIENT], others);
    session.print_to(TerminalId::new(2), "\x1b[7;1Hdeferred output");
    let rendered = session.pass(others);
    assert!(rendered.native(CLIENT).is_empty(), "{rendered:?}");
    session.quiet_with(others);
    assert_eq!(session.deferred(), [TabId::new(1)]);
    session.hold(1, others, &[]);
    assert_eq!(session.deferred(), [TabId::new(1)]);
    session
}

#[test]
fn two_idle_tabs_with_slow_viewers_go_quiet() {
    for layer in LAYERS {
        for order in [[CLIENT, OTHER_CLIENT], [OTHER_CLIENT, CLIENT]] {
            let mut session = two_held_tabs(layer, &[OTHER_CLIENT]);
            for client in order {
                session.ack_all(client);
            }
            session.quiet_with(&order);
            assert_eq!(session.deferred(), [], "{layer:?}");
            for client in order {
                assert!(!session.is_stale(client), "{layer:?}");
            }
            assert!(session.text(CLIENT).contains("deferred output"));
            for client in order {
                session.assert_current(client, "after both tabs went quiet");
            }
        }
    }
}

#[test]
fn a_viewer_that_never_acknowledges_leaves_another_tab_quiet() {
    for layer in LAYERS {
        let others = [OTHER_CLIENT, THIRD_CLIENT];
        let mut session = two_held_tabs(layer, &others);
        for client in others {
            session.ack_all(client);
        }
        session.quiet_with(&others);
        assert_eq!(session.deferred(), [TabId::new(1)], "{layer:?}");
        assert!(!session.text(CLIENT).contains("deferred output"));
        session.ack_all(CLIENT);
        assert_eq!(session.renders_requested(), 1);
        assert_eq!(session.pass(&others).native(CLIENT).len(), 1);
        assert!(session.text(CLIENT).contains("deferred output"));
        session.ack_all(CLIENT);
        session.quiet_with(&[CLIENT, OTHER_CLIENT, THIRD_CLIENT]);
        assert_eq!(session.deferred(), []);
        for client in others {
            session.assert_current(client, "the other tab");
        }
    }
}

/// State that ends at an instant, with nothing to announce it but the animation clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timed {
    Notice,
    Toast,
    Fade,
}

const TIMED: [Timed; 3] = [Timed::Notice, Timed::Toast, Timed::Fade];

impl Session {
    fn jobs(&self) -> Vec<BackgroundJob> {
        let jobs = self.paced.to_background_jobs.try_iter();
        jobs.map(|(job, _)| job).collect()
    }

    /// Starts `timed` for `client` on the first tab, runs the animation clock for it and pins
    /// the time. Returns an instant when it has ended.
    fn start_timed(&mut self, timed: Timed, client: ClientId) -> Instant {
        let start = Instant::now();
        self.paced.screen.core.pinned_now = Some(start);
        let end = match timed {
            Timed::Notice => {
                let id = crate::PluginId::new(17);
                let screen = &mut self.paced.screen;
                screen.plugin_resolving(id, Default::default(), None);
                screen.show_build_notice(id, client).unwrap();
                let (_, until) = screen.notices.build_notices.get_mut(&client).unwrap();
                *until = start + Duration::from_secs(5);
                *until
            },
            Timed::Toast => {
                show_toast(&mut self.paced.screen);
                self.settle();
                self.paced
                    .screen
                    .dismiss_notification(NotificationId::new(0), start)
                    .unwrap();
                start + Duration::from_secs(5)
            },
            Timed::Fade => {
                self.tab_mut(0).set_pane_frames(PaneFrameStyle::Full);
                self.settle();
                self.instruct(ScreenInstruction::FlashPaneFrameColor(vec![
                    PaneId::Terminal(TerminalId::new(1)),
                ]));
                start + Duration::from_secs(60)
            },
        };
        self.settle();
        let screen = &mut self.paced.screen;
        screen.sync_animation_clock(start).unwrap();
        assert!(screen.core.animation_clock.is_some(), "{timed:?}");
        self.renders_requested();
        end
    }

    fn shows_timed(&self, timed: Timed, client: ClientId) -> bool {
        let text = self.text(client);
        match timed {
            Timed::Notice => text.contains("Build queued"),
            Timed::Toast => text.contains(TOAST),
            Timed::Fade => {
                let fading = &self.paced.screen.core.fading_frame_panes;
                !fading.is_empty()
            },
        }
    }
}

/// A slow viewer's ACK resumes its own tab while something of another tab's viewer has expired
/// and the clock has not ticked: that pass paints it out before the clock stops.
#[test]
fn a_resumed_pass_paints_out_what_expired_on_another_tab() {
    for timed in TIMED {
        for other_is_held in [false, true] {
            let mut session = Session::with(&[OTHER_CLIENT]);
            session.second_tab();
            let end = session.start_timed(timed, OTHER_CLIENT);
            assert!(session.shows_timed(timed, OTHER_CLIENT), "{timed:?}");
            session.hold(2, &[CLIENT], &[OTHER_CLIENT]);
            session.print_to(TerminalId::new(2), "\x1b[7;1Hdeferred output");
            session.pass(&[OTHER_CLIENT]);
            assert_eq!(session.deferred(), [TabId::new(1)]);
            if other_is_held {
                session.hold(1, &[OTHER_CLIENT], &[]);
            }
            session.renders_requested();

            session.paced.screen.core.pinned_now = Some(end);
            session.ack_all(CLIENT);
            assert_eq!(session.renders_requested(), 1);
            session.pass(&[]);
            assert!(session.text(CLIENT).contains("deferred output"));
            if other_is_held {
                assert_eq!(session.deferred(), [TabId::new(0)], "{timed:?}");
                session.renders_requested();
                session.ack_all(OTHER_CLIENT);
                assert_eq!(session.renders_requested(), 1, "{timed:?}");
                session.pass(&[]);
            }
            assert!(!session.shows_timed(timed, OTHER_CLIENT), "{timed:?}");
            session.paced.screen.sync_animation_clock(end).unwrap();
            assert!(session.paced.screen.core.animation_clock.is_none());
            session.ack_all(CLIENT);
            session.ack_all(OTHER_CLIENT);
            session.quiet_with(&[CLIENT, OTHER_CLIENT]);
            session.assert_current(OTHER_CLIENT, "after it expired");
        }
    }
}

/// A pass that only recovers a client leaves everything that ends by the clock to the next tick.
#[test]
fn a_recovery_alone_does_not_consume_what_expired() {
    for timed in TIMED {
        let mut session = Session::with(&[OTHER_CLIENT, THIRD_CLIENT]);
        session.second_tab();
        // The third client keeps the second tab rendering beside the slow one.
        session
            .paced
            .screen
            .go_to_tab(yinz_types::internal_ids::TabNumber::new(2), THIRD_CLIENT)
            .unwrap();
        session.settle();
        assert_eq!(session.active_tab(THIRD_CLIENT), TabId::new(1));
        let end = session.start_timed(timed, OTHER_CLIENT);
        if timed == Timed::Notice {
            let id = crate::PluginId::new(17);
            session.paced.screen.show_build_notice(id, CLIENT).unwrap();
            let notices = &mut session.paced.screen.notices.build_notices;
            notices.get_mut(&CLIENT).unwrap().1 = end;
            session.settle();
        }
        let healthy = [OTHER_CLIENT, THIRD_CLIENT];
        session.hold_back(2, &[CLIENT], &healthy);
        session.jobs();
        let kept = |session: &Session| {
            let screen = &session.paced.screen;
            (
                screen.notices.build_notices.len(),
                screen.notices.notifications.len(),
                screen.notices.last_notification_fill.len(),
                screen.core.fading_frame_panes.clone(),
                screen.core.animation_clock,
            )
        };
        let before = kept(&session);

        session.paced.screen.core.pinned_now = Some(end);
        session.ack_all(CLIENT);
        let requested = session.jobs();
        assert!(matches!(*requested, [BackgroundJob::RenderToClients]));
        session.render().only(CLIENT);
        assert_eq!(kept(&session), before, "{timed:?}");
        assert!(session.jobs().is_empty(), "{timed:?}");

        session.paced.screen.on_animation_tick(end).unwrap();
        session.ack_all(CLIENT);
        session.pass(&healthy);
        for client in [CLIENT, OTHER_CLIENT] {
            assert!(!session.shows_timed(timed, client), "{timed:?}");
        }
        session.settle();
        for client in [CLIENT, OTHER_CLIENT, THIRD_CLIENT] {
            session.assert_current(client, "after the tick");
        }
    }
}

/// Recovery restores the held client's title. The other window still receives
/// each new title exactly once, regardless of which client renders first.
#[test]
fn a_title_is_restated_once_and_not_repeated_to_the_healthy_viewer() {
    // The title changes while the client is held, or in the pass that recovers it.
    for in_recovery in [false, true] {
        let mut session = Session::with(&[OTHER_CLIENT]);
        let count = |session: &Session, client: ClientId, title| {
            session.pictures[&client].sideband_count(title)
        };
        session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
        if in_recovery {
            session.ack_all(CLIENT);
            session.print("\x1b]2;first-title\x1b\\");
        } else {
            session.print("\x1b]2;first-title\x1b\\");
            session.pass(&[OTHER_CLIENT]);
            session.ack_all(CLIENT);
        }
        let before = count(&session, OTHER_CLIENT, "first-title");
        session.pass(&[CLIENT, OTHER_CLIENT]);
        session.print("\x1b[7;1Hlater");
        session.pass(&[CLIENT, OTHER_CLIENT]);
        assert_eq!(count(&session, CLIENT, "first-title"), 1, "{in_recovery}");
        let after = count(&session, OTHER_CLIENT, "first-title");
        assert_eq!(after, 1, "{in_recovery}");
        assert!(in_recovery || after == before);
        session.print("\x1b]2;second-title\x1b\\");
        session.pass(&[CLIENT, OTHER_CLIENT]);
        let sent = [CLIENT, OTHER_CLIENT].map(|client| count(&session, client, "second-title"));
        assert_eq!(sent, [1, 1], "{in_recovery}");
    }
}

/// Recovering a client draws it the others' cursors. The viewers that saw them elsewhere still
/// get the old cells repaired when those cursors move.
#[test]
fn another_users_cursor_leaves_no_trail_after_a_recovery() {
    let mut session = Session::with(&[OTHER_CLIENT, THIRD_CLIENT]);
    session.add_layer(Layer::OtherCursors, 0);
    let healthy = [OTHER_CLIENT, THIRD_CLIENT];
    session.hold_back(1, &[CLIENT], &healthy);
    for (n, terminal) in [1, 70, 1, 70].into_iter().enumerate() {
        session.ack_all(CLIENT);
        session.quiet_with(&healthy);
        session.print_to(
            TerminalId::new(terminal),
            &format!("\x1b[{};{}H", n + 9, 10 * (n + 1)),
        );
        session.pass(&healthy);
    }
    session.settle();
    for client in [CLIENT, OTHER_CLIENT, THIRD_CLIENT] {
        session.assert_current(client, "after the cursors moved");
    }
}

/// A recovery during a synchronized update shows the last complete frame and leaves the
/// update's rows for everyone.
#[test]
fn a_recovery_inside_a_synchronized_update_keeps_its_changes_for_the_others() {
    let mut session = Session::with(&[OTHER_CLIENT]);
    session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
    session.print("\x1b[?2026h\x1b[8;1Hhalf a frame");
    session.pass(&[OTHER_CLIENT]);
    session.ack_all(CLIENT);
    session.quiet_with(&[CLIENT, OTHER_CLIENT]);
    for client in [CLIENT, OTHER_CLIENT] {
        let text = session.text(client);
        assert!(text.contains("missed-2"), "{text}");
        assert!(!text.contains("half a frame"), "{text}");
    }
    session.print("\x1b[9;1Hthe rest\x1b[?2026l");
    let rendered = session.pass(&[CLIENT, OTHER_CLIENT]);
    for client in [CLIENT, OTHER_CLIENT] {
        let [sent] = rendered.native(client) else {
            panic!("{rendered:?}")
        };
        // Two of the pane's rows, not all of them.
        assert!(sent.len < WINDOW_BYTES / 4, "{client:?}: {sent:?}");
        let text = session.text(client);
        assert!(text.contains("half a frame"), "{text}");
        assert!(text.contains("the rest"), "{text}");
    }
    session.assert_current(CLIENT, "after the update");
    session.assert_current(OTHER_CLIENT, "after the update");
}

#[test]
fn bells_and_messages_survive_skipped_frames() {
    let mut session = Session::with(&[OTHER_CLIENT]);
    session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
    let bells = |session: &Session, client| session.pictures[&client].bells();
    let before = [CLIENT, OTHER_CLIENT].map(|client| bells(&session, client));
    session.messages.clear();
    session.print("\x07");
    session.pass(&[OTHER_CLIENT]);
    session.print("\x1b]52;c;Y29waWVk\x1b\\\x1b]9;a notification\x1b\\");
    // The pane reports the notification to the screen thread.
    let reported: Vec<_> = session.paced.to_screen.try_iter().collect();
    for (instruction, _) in reported {
        session.instruct(instruction);
    }
    session.pass(&[OTHER_CLIENT]);
    // Neither message waits for the window.
    for kind in ["clipboard", "notification"] {
        let reached = session
            .messages
            .iter()
            .any(|(sent, clients)| *sent == kind && clients.contains(&CLIENT));
        assert!(reached, "{kind}: {:?}", session.messages);
    }
    assert_eq!(bells(&session, CLIENT), before[0]);
    session.ack_all(CLIENT);
    session.quiet_with(&[CLIENT, OTHER_CLIENT]);
    session.print("\x1b[7;1Hlater");
    session.pass(&[CLIENT, OTHER_CLIENT]);
    let after = [CLIENT, OTHER_CLIENT].map(|client| bells(&session, client));
    assert_eq!(after, before.map(|bells| bells + 1));
}

/// Whatever happens to the session while a client is held, it recovers in one frame.
#[test]
fn a_held_client_recovers_from_every_change_in_one_frame() {
    type Change = fn(&mut Session);
    let changes: [(&str, Change); 11] = [
        ("layout clear", |session| {
            session
                .tab_mut(0)
                .set_should_clear_display_before_rendering();
        }),
        ("resize", |session| {
            let size = Size { cols: 90, rows: 16 };
            let screen = &mut session.paced.screen;
            screen.set_client_size(CLIENT, size).unwrap();
        }),
        ("another viewer's resize", |session| {
            let size = Size { cols: 90, rows: 16 };
            let screen = &mut session.paced.screen;
            screen.set_client_size(OTHER_CLIENT, size).unwrap();
        }),
        ("tab switch", |session| {
            let screen = &mut session.paced.screen;
            new_tab(screen, 2, TabId::new(1));
            session.print_to(TerminalId::new(2), "on the second tab");
        }),
        ("split", |session| split(session, false)),
        ("split and close", |session| {
            split(session, false);
            session.pass(&[OTHER_CLIENT]);
            session
                .tab_mut(0)
                .close_pane(PaneId::Terminal(TerminalId::new(5)), false, None);
        }),
        ("floating pane", |session| split(session, true)),
        ("toast", |session| show_toast(&mut session.paced.screen)),
        ("context menu", |session| {
            open_menu(&mut session.paced.screen, CLIENT)
        }),
        ("palette", |session| {
            session.paced.screen.toggle_command_palette(CLIENT)
        }),
        ("palette opened and closed", |session| {
            session.paced.screen.toggle_command_palette(CLIENT);
            session.pass(&[OTHER_CLIENT]);
            session.paced.screen.toggle_command_palette(CLIENT);
        }),
    ];
    for (name, change) in changes {
        let mut session = Session::with(&[OTHER_CLIENT]);
        session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
        change(&mut session);
        session.paced.screen.render().unwrap();
        for _ in 0..2 {
            let rendered = session.pass(&[OTHER_CLIENT]);
            assert!(rendered.native(CLIENT).is_empty(), "{name}: {rendered:?}");
        }
        session.quiet_with(&[OTHER_CLIENT]);
        session.ack_all(CLIENT);
        assert_eq!(session.renders_requested(), 1, "{name}");
        let recovery = session.render();
        assert_eq!(recovery.native(CLIENT).len(), 1, "{name}: {recovery:?}");
        // Alone on its tab, the client held that tab back, and an ordinary pass resumes it.
        if session.active_tab(CLIENT) == session.active_tab(OTHER_CLIENT) {
            assert_eq!(recovery.native.len(), 1, "{name}: {recovery:?}");
        }
        session.ack_all(CLIENT);
        assert_eq!(session.renders_requested(), 0, "{name}");
        session.assert_current(CLIENT, name);
        session.assert_current(OTHER_CLIENT, name);
    }
}

/// The pane `split` adds.
const SPLIT: TerminalId = TerminalId::new(5);

fn split(session: &mut Session, floating: bool) {
    let pane = PaneId::Terminal(SPLIT);
    add_pane_to_tab(&mut session.paced.screen, TabId::new(0), pane, floating);
    session.print_to(SPLIT, "in the new pane");
}

#[test]
fn a_held_client_can_leave_or_stop_being_native() {
    for end in ["detach", "withdraw", "seal"] {
        let mut session = Session::with(&[OTHER_CLIENT]);
        session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
        let last = session.viewers[&CLIENT].seq;
        match end {
            "detach" => session.paced.screen.remove_client(CLIENT).unwrap(),
            "withdraw" => session.instruct(ScreenInstruction::NativeRenderRequest(
                CLIENT,
                Request::Withdraw,
            )),
            _ => session.instruct(ScreenInstruction::SealNativePrefix(CLIENT, last)),
        }
        session.pass(&[OTHER_CLIENT]);
        session.quiet_with(&[OTHER_CLIENT]);
        session.ack(CLIENT, last);
        assert_eq!(session.renders_requested(), 0, "{end}");
        session.print("\x1b[7;1Hafterwards");
        let rendered = session.pass(&[OTHER_CLIENT]);
        assert!(rendered.native(CLIENT).is_empty(), "{end}: {rendered:?}");
        assert_eq!(rendered.native(OTHER_CLIENT).len(), 1, "{end}");
        assert_eq!(rendered.ansi.contains_key(&CLIENT), end == "withdraw");
        session.assert_current(OTHER_CLIENT, end);
        if end == "detach" {
            session.viewers.remove(&CLIENT);
            session.pictures.remove(&CLIENT);
            session.join(CLIENT);
            session.settle();
            assert!(session.text(CLIENT).contains("afterwards"));
        }
    }
}

/// A fast ACK raises the byte limit past the repaint that is still outstanding. That reopens the
/// window of a client that missed frames, as it does for a deferred tab.
#[test]
fn an_ack_that_raises_the_byte_limit_recovers_a_held_client_once() {
    for (round_trip, recovers) in [
        (Duration::from_millis(10), true),
        (Duration::from_secs(10), false),
    ] {
        let mut session = Session::with(&[OTHER_CLIENT]);
        session.round_trip = round_trip;
        session.print_rows(9, 'a');
        let first = session.pass(&[OTHER_CLIENT]).native(CLIENT)[0].seq;
        session.paced.screen.force_client_repaint(CLIENT);
        let repaint = session.pass(&[OTHER_CLIENT]).native(CLIENT)[0].len;
        assert!(repaint >= WINDOW_BYTES);
        session.print("\x1b[10;1Hbehind the repaint");
        let missed = session.pass(&[OTHER_CLIENT]);
        assert!(missed.native(CLIENT).is_empty(), "{missed:?}");
        assert_eq!(missed.native(OTHER_CLIENT).len(), 1);
        assert_eq!(session.renders_requested(), 0);

        session.ack(CLIENT, first);
        let sent = usize::from(recovers);
        assert_eq!(session.renders_requested(), sent, "{round_trip:?}");
        let rendered = session.render();
        assert_eq!(rendered.native(CLIENT).len(), sent, "{round_trip:?}");
        assert!(rendered.native(OTHER_CLIENT).is_empty(), "{rendered:?}");
        assert_eq!(session.is_stale(CLIENT), !recovers, "{round_trip:?}");
        // The same ACK again brings nothing more.
        session.ack(CLIENT, first);
        assert_eq!(session.renders_requested(), 0, "{round_trip:?}");
        session.settle();
        session.assert_current(CLIENT, "after the last ACK");
    }
}

/// An image that spans frames keeps its transfer across skips: each repaint continues it, by
/// the smallest chunk after slow ACKs and by the largest after fast ones.
#[test]
fn an_image_larger_than_a_frame_completes_across_skipped_frames() {
    large_image_across_skipped_frames(Duration::from_secs(10), 180, PORTABLE_FRAME_MEDIA_MIN_BYTES);
    large_image_across_skipped_frames(
        Duration::from_millis(1),
        1152,
        PORTABLE_FRAME_MEDIA_MAX_BYTES,
    );
}

/// Loads a square image whose first frame carries a new viewer's allowance, and each later one
/// `chunk` bytes.
#[track_caller]
fn large_image_across_skipped_frames(round_trip: Duration, side: u32, chunk: usize) {
    let bytes = (side * side * 4) as usize;
    let repaints = (bytes - PORTABLE_FRAME_MEDIA_START_BYTES).div_ceil(chunk);
    assert!(repaints > 2, "several repaints continue the transfer");
    let mut session = Session::with(&[OTHER_CLIENT]);
    session.cell_size();
    let upload = kitty_rgba_upload(1, side, 9);
    session.print(&String::from_utf8([b"\x1b[8;1H".to_vec(), upload].concat()).unwrap());
    session.round_trip = round_trip;
    session.pass(&[OTHER_CLIENT]);
    session.quiet_with(&[OTHER_CLIENT]);
    let complete = [(9, bytes)];
    let images = |session: &Session, client: ClientId| -> Vec<_> {
        let placed = session.pictures[&client].placed();
        placed.iter().map(|placed| placed.1).collect()
    };
    assert_eq!(images(&session, OTHER_CLIENT), complete);
    let mut frames = 0;
    while images(&session, CLIENT).is_empty() {
        // A small chunk leaves room in the window for a few frames of text.
        if !session.paced.screen.native_window_is_full(CLIENT) {
            session.hold(1, &[CLIENT], &[OTHER_CLIENT]);
        }
        // The window is full, so this output is skipped.
        for n in 0..2 {
            session.print(&format!("\x1b[1;1Hround-{frames}-{n}"));
            let rendered = session.pass(&[OTHER_CLIENT]);
            assert!(rendered.native(CLIENT).is_empty(), "{rendered:?}");
        }
        session.quiet_with(&[OTHER_CLIENT]);
        session.ack_all(CLIENT);
        session.render().only(CLIENT);
        frames += 1;
        assert!(frames <= repaints, "a repaint restarted the transfer");
    }
    assert_eq!(frames, repaints);
    assert_eq!(images(&session, CLIENT), complete);
    session.ack_all(CLIENT);
    session.quiet_with(&[CLIENT, OTHER_CLIENT]);
    let healthy = session.pictures[&OTHER_CLIENT].clone();
    session.pictures[&CLIENT].assert_same(&healthy, "the completed image");
}

/// The shade of each image a client shows.
fn shades(session: &Session, client: ClientId) -> Vec<u8> {
    let placed = session.pictures[&client].placed();
    placed.iter().map(|placed| placed.1 .0).collect()
}

/// A program that transmits its image again deletes the old one. A viewer that receives the new
/// one over several frames keeps the old picture until the last of them.
#[test]
fn an_updated_image_stays_in_view_until_its_replacement_is_complete() {
    let mut session = Session::with(&[]);
    session.cell_size();
    let draw = |session: &mut Session, shade| {
        let upload = kitty_rgba_upload(1, 128, shade);
        session.print(&String::from_utf8([b"\x1b[8;1H".to_vec(), upload].concat()).unwrap());
    };
    draw(&mut session, 1);
    session.settle();
    assert_eq!(shades(&session, CLIENT), [1]);
    for shade in 2..=4 {
        draw(&mut session, shade);
        let mut frames = 1;
        session.pass(&[CLIENT]);
        while shades(&session, CLIENT) != [shade] {
            assert_eq!(shades(&session, CLIENT), [shade - 1], "frame {frames}");
            assert!(frames < 10, "{shade} never completes");
            session.pass(&[CLIENT]);
            frames += 1;
        }
        assert!(frames > 2, "{shade} took {frames} frames");
        session.settle();
        assert_eq!(session.pictures[&CLIENT].images.len(), 1, "{shade}");
    }
}

/// An image redrawn faster than it loads in one pane does not keep a still one in the next pane
/// from loading.
#[test]
fn a_still_image_loads_beside_one_that_is_always_redrawn() {
    let mut session = Session::with(&[]);
    session.cell_size();
    let second = TerminalId::new(2);
    add_pane_to_tab(
        &mut session.paced.screen,
        TabId::new(0),
        PaneId::Terminal(second),
        false,
    );
    session.settle();
    let upload = |shade| {
        let upload = kitty_rgba_upload(1, 128, shade);
        String::from_utf8([b"\x1b[2;1H".to_vec(), upload].concat()).unwrap()
    };
    // The late ACK of the first version leaves the allowance at its floor.
    session.print(&upload(1));
    session.settle();
    session.print_to(second, &upload(200));
    for shade in 2..=20 {
        session.print(&upload(shade));
        session.pass(&[CLIENT]);
        let shown = shades(&session, CLIENT);
        assert!(shown.contains(&1), "the last complete version: {shown:?}");
        if shown.contains(&200) {
            return;
        }
    }
    panic!("the still image never appears");
}

/// A change that adds no cells also makes a held client stale.
#[test]
fn a_change_without_content_is_recovered() {
    let upload = kitty_rgba_upload(1, 32, 9);
    let image = String::from_utf8([b"\x1b[8;1H".to_vec(), upload].concat()).unwrap();
    for (name, before, change) in [
        ("cursor move", "", "\x1b[D"),
        ("cursor shape", "", "\x1b[4 q"),
        ("cursor hide", "", "\x1b[?25l"),
        ("cursor show", "\x1b[?25l", "\x1b[?25h"),
        ("freed image", image.as_str(), "\x1b_Ga=d,d=I,i=1,q=2\x1b\\"),
        ("directory", "", "\x1b]7;file://host/elsewhere\x1b\\"),
    ] {
        let mut session = Session::with(&[OTHER_CLIENT]);
        session.cell_size();
        session.print(before);
        session.settle();
        session.hold(1, &[CLIENT], &[OTHER_CLIENT]);
        session.print(change);
        let rendered = session.pass(&[OTHER_CLIENT]);
        assert!(rendered.native(CLIENT).is_empty(), "{name}: {rendered:?}");
        assert!(session.is_stale(CLIENT), "{name}");
        session.quiet_with(&[OTHER_CLIENT]);
        session.ack_all(CLIENT);
        assert_eq!(session.renders_requested(), 1, "{name}");
        session.render().only(CLIENT);
        let healthy = session.pictures[&OTHER_CLIENT].clone();
        session.pictures[&CLIENT].assert_same(&healthy, name);
        assert_eq!(
            session.pictures[&CLIENT].sideband_count("]7;file://host/elsewhere"),
            usize::from(name == "directory"),
        );
        session.ack_all(CLIENT);
        assert_eq!(session.renders_requested(), 0, "{name}");
        session.assert_current(CLIENT, name);
    }
}

/// A host without atomic frames is told to hide and show its cursor around every frame, also
/// around another tab's output. That changes nothing it shows.
#[test]
fn output_on_another_tab_does_not_make_an_idle_held_client_stale() {
    let mut session = Session::with(&[OTHER_CLIENT]);
    session.second_tab();
    session.hold(2, &[CLIENT], &[OTHER_CLIENT]);
    for n in 0..3 {
        session.print(&format!("\x1b[1;1Hother-tab-{n}"));
        let rendered = session.pass(&[OTHER_CLIENT]);
        assert_eq!(rendered.native(OTHER_CLIENT).len(), 1, "{rendered:?}");
        assert!(!session.is_stale(CLIENT));
    }
    session.ack_all(CLIENT);
    // Its tab was deferred while its window was full, so one pass looks at it again.
    let resumed = session.quiet_with(&[CLIENT, OTHER_CLIENT]);
    assert!(resumed.native(OTHER_CLIENT).is_empty(), "{resumed:?}");
    session.assert_current(CLIENT, "the idle tab");
}

/// Watchers mirror the client they follow. Holding it back and repainting it must not add,
/// drop or change a byte of their stream.
#[test]
fn watchers_of_a_held_client_receive_the_same_bytes() {
    let run = |held: bool| {
        let mut session = Session::with(&[OTHER_CLIENT]);
        let plugin = crate::PluginId::new(5);
        let (sender, _plugins) = channels::unbounded();
        session.tab_mut(0).senders_mut().to_plugin = Some(SenderWithContext::new(sender));
        let pane = PaneId::Plugin(plugin);
        add_pane_to_tab(&mut session.paced.screen, TabId::new(0), pane, false);
        session.settle();
        session.watch(CLIENT);
        let mut watched = vec![];
        let step = |session: &mut Session, watched: &mut Vec<String>, recovers: bool| {
            let rendered = session.pass(&[OTHER_CLIENT]);
            assert_eq!(rendered.native(OTHER_CLIENT).len(), 1, "{rendered:?}");
            let expected = usize::from(!held || recovers);
            assert_eq!(rendered.native(CLIENT).len(), expected, "{rendered:?}");
            watched.push(rendered.ansi.get(&WATCHER).cloned().unwrap_or_default());
            if !held {
                session.ack_all(CLIENT);
            }
            session.renders_requested();
        };
        let ack = |session: &mut Session| {
            if held {
                session.ack_all(CLIENT);
                session.renders_requested();
            }
        };
        for round in 0..3 {
            for n in 0..WINDOW_FRAMES {
                session.print(&format!("\x1b[{};1Hround-{round}-{n}", n + 1));
                step(&mut session, &mut watched, true);
            }
            // New output while held, in the terminal and in the plugin pane.
            session.print("\x1b[6;1Hwhile held");
            step(&mut session, &mut watched, false);
            for client in [CLIENT, OTHER_CLIENT] {
                let bytes = format!("\x1b[2J\x1b[Hplugin round {round}").into_bytes();
                session
                    .tab_mut(0)
                    .handle_plugin_bytes(plugin, client, bytes)
                    .unwrap();
            }
            session.paced.screen.render().unwrap();
            step(&mut session, &mut watched, false);
            match round {
                // New output in the pass that recovers it.
                0 => {
                    ack(&mut session);
                    session.print("\x1b[7;1Hwith the recovery");
                    step(&mut session, &mut watched, true);
                },
                // Nothing new: the watcher gets no frame.
                1 => {},
                // A clear that it skipped.
                _ => {
                    session
                        .tab_mut(0)
                        .set_should_clear_display_before_rendering();
                    session.paced.screen.render().unwrap();
                    step(&mut session, &mut watched, false);
                },
            }
            if held {
                session.ack_all(CLIENT);
                if session.renders_requested() > 0 {
                    session.render().only(CLIENT);
                    session.ack_all(CLIENT);
                }
                assert_eq!(session.renders_requested(), 0);
            }
        }
        // An ordinary repaint of the followed client still reaches them.
        session.paced.screen.request_client_repaint(CLIENT).unwrap();
        let rendered = session.pass(&[CLIENT, OTHER_CLIENT]);
        watched.push(rendered.ansi.get(&WATCHER).cloned().unwrap_or_default());
        session.print("\x1b[8;1Hthe end");
        let rendered = session.pass(&[CLIENT, OTHER_CLIENT]);
        watched.push(rendered.ansi[&WATCHER].clone());
        watched
    };
    let (healthy, held) = (run(false), run(true));
    assert!(healthy.iter().all(|bytes| !bytes.is_empty()), "{healthy:?}");
    assert!(healthy.iter().any(|bytes| bytes.contains("\x1b[2J")));
    for (step, (healthy, held)) in healthy.iter().zip(&held).enumerate() {
        assert_eq!(in_order(healthy), in_order(held), "step {step}");
    }
    assert_eq!(healthy.len(), held.len());
}

/// `bytes` cut before each cursor move, cursor visibility and the title. Boundary glyphs come out of a hash map, so
/// runs of them are sorted; everything else keeps its place.
fn in_order(bytes: &str) -> Vec<&str> {
    let mut starts: Vec<_> = bytes
        .match_indices('\x1b')
        .map(|(at, _)| at)
        .filter(|at| {
            if ["\x1b]0;", "\x1b[?25"]
                .iter()
                .any(|start| bytes[*at..].starts_with(start))
            {
                return true;
            }
            let Some(rest) = bytes[*at..].strip_prefix("\x1b[") else {
                return false;
            };
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ';'));
            end.is_some_and(|end| rest[end..].starts_with('H'))
        })
        .collect();
    starts.insert(0, 0);
    starts.push(bytes.len());
    let mut segments: Vec<_> = starts.windows(2).map(|at| &bytes[at[0]..at[1]]).collect();
    let boundary = |segment: &str| segment.ends_with(['│', '─', '┬', '┴', '├', '┤', '┼']);
    for run in segments.chunk_by_mut(|a, b| boundary(a) && boundary(b)) {
        run.sort_unstable();
    }
    segments
}

/// A pane's frame colour fades with the clock, so it can change between the pass that draws the
/// watchers and a recovery of the client they follow. They get it with the next pass, exactly as
/// they do when that client was never held.
#[test]
fn watchers_get_the_chrome_that_a_recovery_drew_first() {
    let pane = PaneId::Terminal(TerminalId::new(1));
    for style in [
        PaneFrameStyle::Full,
        PaneFrameStyle::Titles,
        PaneFrameStyle::None,
    ] {
        let run = |held: bool| {
            let mut session = Session::with(&[OTHER_CLIENT]);
            let mut config = test_screen_config();
            config.theme.frame_highlight.emphasis_0 = PaletteColor::Rgb((250, 0, 0));
            session
                .paced
                .screen
                .reconfigure(config, Keybinds::default(), CLIENT)
                .unwrap();
            session.tab_mut(0).set_pane_frames(style);
            split(&mut session, false);
            session.settle();
            session.watch(CLIENT);
            session.hold_back(1, &[CLIENT], &[OTHER_CLIENT]);
            if !held {
                session.settle();
            }
            let now = Instant::now();
            let far = Duration::from_secs(60);
            let mut watched = vec![];
            // At full strength until long after the test, then long settled.
            for start in [now + far, now.checked_sub(far).unwrap()] {
                assert!(session
                    .tab_mut(0)
                    .flash_pane_frame_color_override(pane, start));
                if held && start < now {
                    session.ack_all(CLIENT);
                    assert_eq!(session.renders_requested(), 1);
                    session.render().only(CLIENT);
                    session.ack_all(CLIENT);
                }
                // The animation clock asks for this pass.
                session.paced.screen.render().unwrap();
                let mut healthy = vec![OTHER_CLIENT];
                healthy.extend((!held).then_some(CLIENT));
                let rendered = session.pass(&healthy);
                watched.push(rendered.ansi.get(&WATCHER).cloned().unwrap_or_default());
                session.renders_requested();
            }
            session.settle();
            session.assert_current(CLIENT, "after the flash");
            watched
        };
        let (healthy, held) = (run(false), run(true));
        assert!(healthy[0].contains("250;0;0"), "{style:?}: no flash");
        assert!(!healthy[1].is_empty(), "{style:?}: the flash never ends");
        assert!(!healthy[1].contains("250;0;0"), "{style:?}: still flashing");
        for (healthy, held) in healthy.iter().zip(&held) {
            assert_eq!(in_order(healthy), in_order(held), "{style:?}");
        }
    }
}

/// A viewer's connection, in simulated milliseconds. Frames wait for the ones before them.
struct Link {
    bytes_per_ms: usize,
    round_trip: u64,
    free_at: u64,
    acks: std::collections::VecDeque<(u64, u64)>,
}

impl Link {
    /// Returns when the viewer has the frame. Its ACK takes the other half of the round trip.
    fn send(&mut self, now: u64, sent: &Sent) -> u64 {
        self.free_at = self.free_at.max(now) + (sent.len / self.bytes_per_ms) as u64;
        let arrives = self.free_at + self.round_trip / 2;
        self.acks
            .push_back((arrives + self.round_trip / 2, sent.seq));
        arrives
    }
}

/// What a program prints every period while a viewer is slow.
#[derive(Clone, Copy, Debug)]
enum LightOutput {
    /// One line, rewritten in place.
    InPlace,
    /// A line at the bottom, which scrolls the pane.
    Scroll,
    /// A key echoed in one pane, while the one beside it scrolls.
    BesideScroll,
    /// One line, rewritten beside a Sixel.
    BesideSixel,
}

impl LightOutput {
    fn start(self, session: &mut Session) {
        // A full pane, so that every line scrolls it and every row then differs.
        let fill = |session: &mut Session, terminal| {
            for n in 0..50 {
                session.print_to(terminal, &Self::line("earlier", n));
            }
        };
        match self {
            Self::InPlace => {},
            Self::Scroll => fill(session, TerminalId::new(1)),
            Self::BesideScroll => {
                split(session, false);
                fill(session, SPLIT);
            },
            Self::BesideSixel => {
                session.cell_size();
                let band = "#1!320~";
                let bands = vec![band; 40].join("-");
                session.print(&format!("\x1b[5;1H\x1bPq#1;2;90;0;0{bands}\x1b\\"));
            },
        }
        session.settle();
    }

    fn line(word: &str, n: u64) -> String {
        format!("\x1b[999;1H\r\n{word}-{n:05} {}", "text ".repeat(12))
    }

    fn print(self, session: &mut Session, now: u64) {
        match self {
            Self::InPlace => session.print(&format!("\x1b[3;1Hat-{now:05}")),
            Self::Scroll => session.print(&Self::line("at", now)),
            Self::BesideScroll => {
                session.print(&format!("\x1b[3;1Hat-{now:05}"));
                session.print_to(SPLIT, &Self::line("log", now));
            },
            Self::BesideSixel => session.print(&format!("\x1b[10;60Hat-{now:05}")),
        }
    }
}

/// Runs `output` every `period` ms after the slow viewer was repainted whole. Returns the median
/// delay until it sees a change, and the bytes it was sent, both over the second half.
fn light_output(
    output: LightOutput,
    others: &[ClientId],
    bytes_per_ms: usize,
    period: u64,
) -> (u64, usize) {
    const END: u64 = 20_000;
    let mut session = Session::with(others);
    for client in session.natives() {
        // A pane of half this width is still too large for the window.
        let size = Size {
            cols: 160,
            rows: 45,
        };
        session.paced.screen.set_client_size(client, size).unwrap();
    }
    output.start(&mut session);
    let mut link = Link {
        bytes_per_ms,
        round_trip: 150,
        free_at: 0,
        acks: Default::default(),
    };
    let mut delays = vec![];
    let mut bytes = 0;
    let mut waiting = std::collections::VecDeque::new();
    session.paced.screen.request_client_repaint(CLIENT).unwrap();
    for now in (0..END).step_by(10) {
        while link.acks.front().is_some_and(|(at, _)| *at <= now) {
            let (_, seq) = link.acks.pop_front().unwrap();
            session.ack(CLIENT, seq);
        }
        let mut requested = session.renders_requested() > 0;
        if now % period == 0 {
            output.print(&mut session, now);
            waiting.push_back(now);
            requested = true;
        }
        if !requested {
            continue;
        }
        let rendered = session.pass(others);
        for sent in rendered.native(CLIENT) {
            let arrives = link.send(now, sent);
            let text = session.text(CLIENT);
            // The newest line is the lowest.
            let (_, shown) = text.rsplit_once("at-").unwrap_or(("", "00000"));
            let shown: u64 = shown[..5].parse().unwrap();
            while waiting.front().is_some_and(|at| *at <= shown) {
                let at = waiting.pop_front().unwrap();
                if at >= END / 2 {
                    delays.push(arrives - at);
                }
            }
            if now >= END / 2 {
                bytes += sent.len;
            }
        }
    }
    delays.sort_unstable();
    session.settle();
    session.assert_current(CLIENT, "after the output");
    (delays[delays.len() / 2], bytes)
}

/// A repaint that fills the window leaves a viewer stale at the next small change. It gets back
/// to small frames all the same, as it does when no healthy viewer shares its tab.
#[track_caller]
fn assert_returns_to_small_updates(output: LightOutput) {
    // 512 kbit/s, 5 Mbit/s and 20 Mbit/s.
    for (bytes_per_ms, period) in [(64, 1000), (625, 100), (2500, 30)] {
        let (alone, alone_bytes) = light_output(output, &[], bytes_per_ms, period);
        let (beside, bytes) = light_output(output, &[OTHER_CLIENT], bytes_per_ms, period);
        let measured = format!(
            "{output:?}, {bytes_per_ms} bytes/ms, every {period} ms: alone {alone} ms \
             {alone_bytes} bytes, beside a healthy viewer {beside} ms {bytes} bytes"
        );
        eprintln!("{measured}");
        assert!(beside <= alone + 20, "{measured}");
        assert!(bytes <= alone_bytes * 3 / 2, "{measured}");
    }
}

#[test]
fn a_slow_viewer_returns_to_small_updates_while_output_continues() {
    assert_returns_to_small_updates(LightOutput::InPlace);
}

#[test]
fn a_slow_viewer_returns_to_small_updates_while_a_pane_scrolls() {
    assert_returns_to_small_updates(LightOutput::Scroll);
}

#[test]
fn a_slow_viewer_returns_to_small_updates_beside_a_scrolling_pane() {
    assert_returns_to_small_updates(LightOutput::BesideScroll);
}

#[test]
fn a_slow_viewer_returns_to_small_updates_beside_a_sixel() {
    assert_returns_to_small_updates(LightOutput::BesideSixel);
}
