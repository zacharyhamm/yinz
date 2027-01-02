use std::sync::Arc;
use yinz_runtime::native_media::{
    MediaRoot, MAX_SHARED_IMAGE_BYTES, VIEWER_MEDIA_BYTES, VIEWER_MEDIA_ENTRIES,
};
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{
    self, DecodeError, GeometryRecord, GraphicsMedium, GraphicsRecord, PaneRect,
    GRAPHICS_FORMAT_RGBA8,
};

use std::collections::{BTreeMap, HashMap};

use crate::emulation::damage::Damage;
use crate::emulation::kitty::{
    self, ApcFilter, Graphics, Image, Kind, Notification, NotificationChunk, OscSignal, Placement,
};
use crate::emulation::pane_surface::{self, PaneSurface};
use crate::emulation::screen_buffer::TermSize;
use crate::emulation::screen_buffer::{ApplyError, Blink, CursorShape, Occupancy, ScreenBuffer};
use crate::emulation::sixel::{CellSize, Sixels};
use crate::input::clipboard::ClipboardTarget;

const DEFAULT_CELL: CellSize = CellSize {
    width: 10,
    height: 20,
};

#[derive(Debug)]
pub enum FrameError {
    Undecodable(DecodeError),
    Protocol(u64, String),
    Unapplicable { seq: u64, error: ApplyError },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Protocol(seq, reason) => write!(f, "native frame {seq}: {reason}"),
            FrameError::Undecodable(e) => write!(f, "{}", e),
            FrameError::Unapplicable { error, .. } => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for FrameError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameApplied {
    pub seq: u64,
    pub cleared: bool,
    pub damage: Damage,
    /// The newest input message the server had handled, see [`caps::INPUT_ACKS`].
    pub input_ack: Option<u64>,
}

const MAX_PENDING_NOTIFICATIONS: usize = 64;
const MAX_NOTIFICATION_BYTES: usize = 4096;

#[derive(Default)]
struct Signals {
    clipboard: super::kitty::ClipboardWrites,
    title: Option<String>,
    title_changed: bool,
    bells: usize,
    notifications: Vec<Notification>,
}

#[derive(Default)]
struct NotificationAssembly {
    pending: HashMap<String, (String, String)>,
    order: Vec<String>,
}

impl NotificationAssembly {
    fn feed(&mut self, chunk: NotificationChunk) -> Option<Notification> {
        let Some(id) = chunk.id else {
            return assembled(String::new(), chunk.text);
        };
        if !self.pending.contains_key(&id) {
            if self.order.len() >= MAX_PENDING_NOTIFICATIONS {
                let oldest = self.order.remove(0);
                self.pending.remove(&oldest);
            }
            self.order.push(id.clone());
        }
        let entry = self.pending.entry(id.clone()).or_default();
        let destination = match chunk.title {
            true => &mut entry.0,
            false => &mut entry.1,
        };
        let room = MAX_NOTIFICATION_BYTES.saturating_sub(destination.len());
        destination.push_str(&truncated(&chunk.text, room));
        if !chunk.done {
            return None;
        }
        let (title, body) = self.pending.remove(&id)?;
        self.order.retain(|pending| pending != &id);
        assembled(title, body)
    }
}

fn truncated(text: &str, room: usize) -> String {
    if text.len() <= room {
        return text.to_owned();
    }
    let mut end = room;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn assembled(title: String, body: String) -> Option<Notification> {
    match (title.is_empty(), body.is_empty()) {
        (true, true) => None,
        (false, true) => Some(Notification {
            title: None,
            body: title,
        }),
        (true, false) => Some(Notification { title: None, body }),
        (false, false) => Some(Notification {
            title: Some(title),
            body,
        }),
    }
}

/// One transfer's bytes so far, toward its declared total.
struct Assembly {
    total: usize,
    data: Vec<u8>,
}

/// Chunked transfers of the current attachment. Only incomplete transfers persist
/// between frames: a frame that completes one must consume it.
#[derive(Default)]
struct Transfers {
    incomplete: BTreeMap<u64, Assembly>,
    /// Completed by the frame being consumed, waiting for its residency.
    completed: HashMap<u64, Vec<u8>>,
    /// The highest id any chunk started. Ids increase but need not be contiguous.
    highest: u64,
    /// Declared totals of every incomplete and completed transfer.
    bytes: usize,
}

impl Transfers {
    fn discard(&mut self) {
        let highest = self.highest;
        *self = Self {
            highest,
            ..Self::default()
        };
    }

    fn chunk(
        &mut self,
        transfer_id: u64,
        total: u32,
        offset: u32,
        data: &[u8],
    ) -> Result<(), String> {
        let total = total as usize;
        let offset = offset as usize;
        if data.is_empty() {
            return Err("empty transfer chunk".into());
        }
        let assembly = match self.incomplete.get_mut(&transfer_id) {
            Some(assembly) => {
                if assembly.total != total || assembly.data.len() != offset {
                    return Err(format!("transfer {transfer_id} chunk out of sequence"));
                }
                assembly
            },
            None => {
                if transfer_id <= self.highest {
                    return Err(format!("late or unknown transfer {transfer_id}"));
                }
                if offset != 0 {
                    return Err(format!("transfer {transfer_id} starts at offset {offset}"));
                }
                if total == 0 || total > MAX_SHARED_IMAGE_BYTES {
                    return Err(format!("transfer {transfer_id} declares {total} bytes"));
                }
                // Refuse before reserving, so a refused chunk leaves no assembly behind.
                if data.len() > total {
                    return Err(format!("transfer {transfer_id} chunk overruns its total"));
                }
                if self.incomplete.len() + self.completed.len() >= VIEWER_MEDIA_ENTRIES
                    || total > VIEWER_MEDIA_BYTES - self.bytes
                {
                    return Err("too many or too large concurrent transfers".into());
                }
                self.highest = transfer_id;
                self.bytes += total;
                self.incomplete.entry(transfer_id).or_insert(Assembly {
                    total,
                    data: Vec::with_capacity(total),
                })
            },
        };
        if data.len() > assembly.total - assembly.data.len() {
            return Err(format!("transfer {transfer_id} chunk overruns its total"));
        }
        assembly.data.extend_from_slice(data);
        if assembly.data.len() == assembly.total
            && let Some(assembly) = self.incomplete.remove(&transfer_id)
        {
            self.completed.insert(transfer_id, assembly.data);
        }
        Ok(())
    }

    fn cancel(&mut self, transfer_id: u64) -> Result<(), String> {
        let assembly = self
            .incomplete
            .remove(&transfer_id)
            .ok_or_else(|| format!("cancel of unknown transfer {transfer_id}"))?;
        self.bytes -= assembly.total;
        Ok(())
    }

    fn take(&mut self, id: &[u8], expected: usize) -> Result<Vec<u8>, String> {
        let id = <[u8; 8]>::try_from(id)
            .map(u64::from_le_bytes)
            .map_err(|_| "transfer residency needs an 8-byte id".to_owned())?;
        let pixels = self
            .completed
            .remove(&id)
            .ok_or_else(|| format!("transfer {id} is not complete"))?;
        self.bytes -= pixels.len();
        if pixels.len() != expected {
            return Err(format!("transfer {id} length differs from RGBA dimensions"));
        }
        Ok(pixels)
    }

    /// End a frame. A completed transfer the frame did not consume is dropped and named.
    fn finish_frame(&mut self) -> Option<u64> {
        let unconsumed = self.completed.keys().min().copied();
        for (_, pixels) in self.completed.drain() {
            self.bytes -= pixels.len();
        }
        unconsumed
    }
}

/// An observation for the latest navigation input, scoped to the live attachment.
/// Replace it on subsequent input. No input is delayed while waiting.
pub struct NavigationBoundary {
    attachment: Arc<()>,
    frame: u64,
    counted: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationProgress {
    Waiting,
    /// The router has processed the key. Read the current destination from the frame.
    Handled,
    /// No causal answer. Discard the observation, including on attachment changes.
    Discard,
}

pub struct TerminalState {
    navigation_attachment: Arc<()>,
    handled: u64,
    screen: ScreenBuffer,
    filter: ApcFilter,
    graphics: Graphics,
    sixels: Sixels,
    signals: Signals,
    assembly: NotificationAssembly,
    geometry: GeometryRecord,
    negotiation_generation: u64,
    pub(crate) pane_grids: Option<structured_render::PaneGrids>,
    pane_surfaces: Vec<PaneSurface>,
    pub(crate) title_rows: Option<structured_render::TitleRows>,
    title_surfaces: Vec<PaneSurface>,
    /// The surfaces the last applied frame ended. Each frame replaces them, so they stay
    /// bounded when nothing takes them.
    ended_pane_surfaces: Vec<PaneSurface>,
    navigation: Option<structured_render::Navigation>,
    pane_associations: Vec<structured_render::PaneAssociation>,
    pane_headers: Vec<u16>,
    app_panes: Option<structured_render::AppPanes>,
    /// What the session's last report said, see [`Self::locked`].
    locked: bool,
    app_keys: Option<structured_render::AppKeys>,
    geometry_stamp: u64,
    shared_media: bool,
    live: Option<(caps::Agreement, Option<Arc<MediaRoot>>)>,
    applied_seq: Option<u64>,
    transfers: Transfers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsStamp {
    geometry: u64,
    sixels: u64,
    kitty: u64,
}

fn image_owner(geometry: &GeometryRecord, x: usize, y: usize) -> Option<&PaneRect> {
    geometry.image_owner_at(u16::try_from(x).ok()?, u16::try_from(y).ok()?)
}

impl TerminalState {
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            screen: ScreenBuffer::new(rows, cols),
            filter: ApcFilter::new(),
            graphics: Graphics::new(),
            sixels: Sixels::new(DEFAULT_CELL),
            signals: Signals::default(),
            assembly: NotificationAssembly::default(),
            geometry: GeometryRecord::default(),
            navigation_attachment: Arc::new(()),
            handled: 0,
            negotiation_generation: 0,
            pane_grids: None,
            pane_surfaces: Vec::new(),
            title_rows: None,
            title_surfaces: Vec::new(),
            ended_pane_surfaces: Vec::new(),
            navigation: None,
            pane_associations: Vec::new(),
            pane_headers: Vec::new(),
            app_panes: None,
            locked: false,
            app_keys: None,
            geometry_stamp: 0,
            shared_media: true,
            live: None,
            applied_seq: None,
            transfers: Transfers::default(),
        }
    }

    /// Install the validated attachment agreement before its first live frame.
    pub fn negotiate(&mut self, agreement: caps::Agreement, root: Option<Arc<MediaRoot>>) {
        self.negotiation_generation = self.negotiation_generation.wrapping_add(1);
        self.live = Some((agreement, root));
        self.applied_seq = None;
        self.pane_grids = None;
        self.pane_surfaces.clear();
        self.title_rows = None;
        self.title_surfaces.clear();
        self.ended_pane_surfaces.clear();
        self.navigation = None;
        self.navigation_attachment = Arc::new(());
        self.handled = 0;
        self.pane_associations.clear();
        self.pane_headers.clear();
        self.app_panes = None;
        self.locked = false;
        self.app_keys = None;
        // A new attachment starts its own transfers; nothing of the last one completes.
        self.transfers = Transfers::default();
    }

    pub fn set_shared_media(&mut self, allowed: bool) {
        self.shared_media = allowed;
    }

    pub(crate) fn applied_seq(&self) -> Option<u64> {
        self.applied_seq
    }

    /// After a successful write, pass the connection's counted input number for a key,
    /// or None for a click. A click can never reach Handled through a key acknowledgement.
    pub fn navigation_boundary(&mut self, counted: Option<u64>) -> Option<NavigationBoundary> {
        self.supersede_navigation();
        self.navigation.as_ref()?;
        if let Some(count) = counted
            && (!self.negotiated(caps::INPUT_ACKS) || count <= self.handled)
        {
            return None;
        }
        Some(NavigationBoundary {
            attachment: self.navigation_attachment.clone(),
            frame: self.applied_seq?,
            counted,
        })
    }

    /// Later input supersedes an outstanding observation even when it has no target.
    pub fn supersede_navigation(&mut self) {
        if Arc::strong_count(&self.navigation_attachment) > 1 {
            self.navigation_attachment = Arc::new(());
        }
    }

    pub fn navigation_progress(&self, pending: &NavigationBoundary) -> NavigationProgress {
        if !Arc::ptr_eq(&pending.attachment, &self.navigation_attachment)
            || self.navigation.is_none()
        {
            return NavigationProgress::Discard;
        }
        match pending.counted {
            Some(count) if self.handled >= count => NavigationProgress::Handled,
            None if self.applied_seq != Some(pending.frame) => NavigationProgress::Discard,
            _ => NavigationProgress::Waiting,
        }
    }

    /// Only resolve a fresh, unmodified left press against this frame's grid.
    pub fn navigation_click(&self, seq: u64, mouse: structured_render::PaneMouse) -> Option<&str> {
        let event = mouse.event;
        if self.applied_seq != Some(seq)
            || event != yinz_types::mouse::MouseEvent::new_left_press_event(event.position)
        {
            return None;
        }
        let grids = self.pane_grids.as_ref()?;
        let (column, row) = match grids.local(&self.geometry, mouse)? {
            Some(local) => local,
            None => {
                let index = grids
                    .panes
                    .iter()
                    .position(|grid| grid.token == mouse.token && !grid.has_grid())?;
                let rect = self.geometry.panes.get(index)?;
                let x = u16::try_from(event.position.column()).ok()?;
                let y = u16::try_from(event.position.line()).ok()?;
                if !rect.content_contains(x, y) {
                    return None;
                }
                (
                    x.checked_sub(rect.content_x())?,
                    y.checked_sub(rect.content_y())?,
                )
            },
        };
        self.navigation()?
            .destination(mouse.token, usize::from(row), usize::from(column))
    }

    pub(crate) fn handled_inputs(&self) -> u64 {
        self.handled
    }

    pub fn navigation(&self) -> Option<&structured_render::Navigation> {
        self.navigation.as_ref()
    }

    pub fn geometry(&self) -> &GeometryRecord {
        &self.geometry
    }

    pub(crate) fn negotiation_generation(&self) -> u64 {
        self.negotiation_generation
    }

    /// Whether the attachment's agreement selected `feature`.
    pub(crate) fn negotiated(&self, feature: u32) -> bool {
        self.live
            .as_ref()
            .is_some_and(|(agreement, _)| agreement.features & feature != 0)
    }

    /// The panes drawn from cells of their own size, in paint order.
    pub(crate) fn pane_surfaces(&self) -> &[PaneSurface] {
        &self.pane_surfaces
    }

    /// The pane titles drawn from cells of their own.
    pub(crate) fn title_surfaces(&self) -> &[PaneSurface] {
        &self.title_surfaces
    }

    /// Everything drawn from cells of its own: panes in paint order, then titles.
    pub(crate) fn surfaces(&self) -> impl Iterator<Item = &PaneSurface> {
        self.pane_surfaces.iter().chain(&self.title_surfaces)
    }

    pub(crate) fn surfaces_mut(&mut self) -> impl Iterator<Item = &mut PaneSurface> {
        self.pane_surfaces
            .iter_mut()
            .chain(&mut self.title_surfaces)
    }

    /// The surfaces the last applied frame ended, handed over once.
    pub(crate) fn take_ended_pane_surfaces(&mut self) -> Vec<PaneSurface> {
        std::mem::take(&mut self.ended_pane_surfaces)
    }

    /// Stop showing the own cells of panes whose text size `ends`, and return them. The next frame
    /// that carries their grids shows them again.
    #[must_use]
    pub(crate) fn drop_pane_surfaces(
        &mut self,
        mut ends: impl FnMut(structured_render::TextScale) -> bool,
    ) -> Vec<PaneSurface> {
        self.title_surfaces.retain(|surface| !ends(surface.scale()));
        self.pane_surfaces
            .extract_if(.., |surface| ends(surface.scale()))
            .collect()
    }

    /// Show a pane's own grid as this state's whole screen. Returns the changed rows.
    pub(super) fn show_grid(
        &mut self,
        grid: &structured_render::PaneGrid,
        links: &ScreenBuffer,
    ) -> Vec<usize> {
        self.screen.show_grid(grid, links)
    }

    pub(crate) fn pane_associations(&self) -> &[structured_render::PaneAssociation] {
        &self.pane_associations
    }

    /// Where the session has the panes of the apps that this window asked about.
    #[cfg_attr(
        not(any(target_os = "linux", test)),
        expect(dead_code, reason = "only Linux has apps in panes")
    )]
    pub(crate) fn app_panes(&self) -> Option<&structured_render::AppPanes> {
        self.app_panes.as_ref()
    }

    /// Whether a subtitle or pane tabs take the first rows of this pane's content rect. `None` if
    /// the server cannot say.
    #[cfg_attr(
        not(any(target_os = "linux", test)),
        expect(dead_code, reason = "only Linux draws apps in panes")
    )]
    pub(crate) fn pane_has_header(&self, pane: usize) -> Option<bool> {
        self.negotiated(caps::PANE_HEADERS)
            .then(|| self.pane_headers.iter().any(|at| usize::from(*at) == pane))
    }

    /// Whether this window's client is in Locked mode. False if the server does not say.
    pub(crate) fn locked(&self) -> bool {
        self.locked
    }

    /// Which keys the session takes from a window with apps, as it said last.
    #[cfg_attr(
        not(any(target_os = "linux", test)),
        expect(dead_code, reason = "only Linux has apps in panes")
    )]
    pub(crate) fn app_keys(&self) -> Option<&structured_render::AppKeys> {
        self.app_keys.as_ref()
    }

    pub fn graphics_stamp(&self) -> GraphicsStamp {
        GraphicsStamp {
            geometry: self.geometry_stamp,
            sixels: self.sixels.stamp(),
            kitty: self.graphics.stamp(),
        }
    }

    /// The batch's last clipboard write per target, each drained once.
    pub fn take_copied_text(&mut self) -> Vec<(ClipboardTarget, String)> {
        self.signals.clipboard.take()
    }

    pub fn take_title(&mut self) -> Option<Option<String>> {
        std::mem::take(&mut self.signals.title_changed).then(|| self.signals.title.clone())
    }

    /// Adoption needs the last title even when the visible window already consumed its change.
    pub(crate) fn restore_title(&mut self) -> &str {
        self.signals.title_changed = false;
        self.signals.title.as_deref().unwrap_or("Yinz")
    }

    pub fn take_bells(&mut self) -> usize {
        std::mem::take(&mut self.signals.bells)
    }

    pub fn take_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.signals.notifications)
    }

    pub fn apply_frame(&mut self, frame: &[u8]) -> Result<FrameApplied, FrameError> {
        self.apply_frame_with(frame, |_, _| {})
    }

    pub fn apply_frame_with(
        &mut self,
        frame: &[u8],
        before: impl FnOnce(&TerminalState, &structured_render::FrameView<'_>),
    ) -> Result<FrameApplied, FrameError> {
        let view = structured_render::decode(frame).map_err(FrameError::Undecodable)?;
        let h = view.header();
        let records = view.graphics();
        let geometry = view.geometry();
        if view.pane_grids.is_some() && !self.negotiated(caps::PANE_GRIDS) {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated pane grids".into(),
            ));
        }
        if view
            .pane_grids
            .as_ref()
            .is_some_and(|grids| grids.metrics.scaled.beyond_compact())
            && !self.negotiated(caps::PANE_TEXT_SCALES)
        {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated pane text sizes".into(),
            ));
        }
        if view.title_rows.is_some() && !self.negotiated(caps::PANE_TITLES) {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated pane titles".into(),
            ));
        }
        if view.input_ack.is_some() && !self.negotiated(caps::INPUT_ACKS) {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated input acknowledgement".into(),
            ));
        }
        if view.locked.is_some() && !self.negotiated(caps::LOCKED_MODE) {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated report of Locked mode".into(),
            ));
        }
        if view.app_keys.is_some() && !self.negotiated(caps::APP_KEYS) {
            return Err(FrameError::Protocol(
                h.seq,
                "unnegotiated report of the keys for apps".into(),
            ));
        }
        // A frame without the record keeps the titles, unless it starts over.
        let kept_titles = self
            .title_rows
            .as_ref()
            .filter(|_| !h.full_repaint() && !h.clear());
        let titles = match view.title_rows.clone() {
            Some(titles) => Some(titles.complete(kept_titles).ok_or_else(|| {
                FrameError::Protocol(h.seq, "pane title without its cells".into())
            })?),
            None => kept_titles.cloned(),
        };
        let mut grids = view.pane_grids.clone();
        let mut staged = None;
        if let Some((agreement, root)) = &self.live {
            let invalid = |reason: &str| FrameError::Protocol(h.seq, reason.to_owned());
            if u32::from(h.version) != agreement.version {
                return Err(invalid("unselected codec version"));
            }
            if let Some(last) = self.applied_seq {
                if h.seq <= last {
                    return Ok(FrameApplied {
                        seq: last,
                        cleared: false,
                        damage: Damage::Rows(vec![]),
                        input_ack: None,
                    });
                }
                if last.checked_add(1) != Some(h.seq) {
                    return Err(invalid("missing predecessor"));
                }
            } else if !h.full_repaint() {
                return Err(invalid("first frame requires a full repaint"));
            }
            if let Some(next) = &mut grids {
                let invalid =
                    || FrameError::Protocol(h.seq, "invalid pane grid base or feature".into());
                let base = self.pane_grids.as_ref();
                if let Some(old) = base
                    && (next.metrics.epoch < old.metrics.epoch
                        || next.metrics.revision < old.metrics.revision
                        || next.metrics.revision == old.metrics.revision
                            && (next.metrics.normal != old.metrics.normal
                                || next.metrics.scaled != old.metrics.scaled)
                        || next.metrics.epoch == old.metrics.epoch
                            && (next.metrics != old.metrics
                                || geometry.as_ref() != Some(&self.geometry)
                                || next
                                    .panes
                                    .iter()
                                    .zip(&old.panes)
                                    .any(|(p, b)| !p.same_binding(b))))
                {
                    return Err(invalid());
                }
                let mut bytes = structured_render::MAX_CLUSTER_RECORD_LEN;
                let links = view.links();
                let mut known = [false; 256];
                for e in links.entries {
                    known[e.id as usize] = true;
                }
                for (i, p) in next.panes.iter_mut().enumerate() {
                    if p.cells.is_empty() && p.size != (0, 0) {
                        let old = base
                            .filter(|b| {
                                !h.full_repaint() && !h.clear() && next.metrics == b.metrics
                            })
                            .and_then(|b| b.panes.get(i))
                            .ok_or_else(invalid)?;
                        *p = old.clone();
                    }
                    for e in &p.clusters.entries {
                        bytes = bytes.checked_sub(6 + e.text.len()).ok_or_else(invalid)?
                    }
                    if p.cells.iter().any(|c| {
                        c.link != 0
                            && (!self.negotiated(caps::LINKS)
                                || !known[c.link as usize]
                                    && (h.full_repaint() || !self.screen.has_link(c.link)))
                    }) {
                        return Err(invalid());
                    }
                }
            }
            let features = agreement.features;
            let shifts = view.shifts();
            if !shifts.is_empty()
                && (features & caps::SHIFTS == 0
                    || self.applied_seq.is_none()
                    || h.full_repaint()
                    || h.clear()
                    || self.size().cols != h.cols as usize
                    || self.size().rows != h.rows as usize
                    || shifts.entries.iter().any(|s| {
                        s.cols == 0 || s.rows == 0 || !s.fits(self.size().cols, self.size().rows)
                    }))
            {
                return Err(invalid("invalid or unnegotiated row shift"));
            }
            // Scroll records carry no cells; the window's animation consumer reads them.
            if view.has_scroll_record() && features & caps::SCROLL == 0
                || !view.pane_associations().is_empty() && features & caps::PANE_ASSOCIATIONS == 0
                || !view.pane_headers().is_empty() && features & caps::PANE_HEADERS == 0
                || view.app_panes.is_some() && features & caps::APP_PANES == 0
                || geometry.is_some() && features & caps::GEOMETRY == 0
                || features & caps::LINKS == 0
                    && (!view.links().entries.is_empty()
                        || view
                            .rows()
                            .any(|(_, cells)| cells.iter().any(|cell| cell.link != 0)))
            {
                return Err(invalid("unnegotiated structured section"));
            }
            // The server abandons every pending transfer on the frames that clear.
            if h.full_repaint() || h.clear() {
                self.transfers.discard();
            }
            if !records.is_empty() {
                let mut graphics = self.graphics.clone();
                let mut sixels = self.sixels.clone();
                if h.full_repaint() || h.clear() {
                    graphics.clear();
                    sixels.clear();
                }
                let empty_geometry = GeometryRecord::default();
                let previous_geometry = if h.full_repaint() || h.clear() {
                    &empty_geometry
                } else {
                    &self.geometry
                };
                let geometry = geometry.as_ref().unwrap_or(previous_geometry);
                // Assemblies stay out of the cloned staging. A failed live frame ends the
                // stream, so a partial change to them is never observed.
                let mut transfers = std::mem::take(&mut self.transfers);
                let consumed = Self::consume_graphics(
                    &records,
                    &mut graphics,
                    &mut sixels,
                    &mut transfers,
                    false,
                    Some((agreement, root.as_deref(), geometry)),
                );
                self.transfers = transfers;
                consumed.map_err(|reason| FrameError::Protocol(h.seq, reason))?;
                staged = Some((graphics, sixels));
            }
        }
        let app_panes = view.app_panes.iter().flat_map(|panes| panes.visible());
        let terminals = view.pane_associations().iter().map(|entry| entry.pane);
        if terminals
            .chain(app_panes.map(|(_, pane, _)| pane))
            .any(|pane| {
                geometry
                    .as_ref()
                    .and_then(|geometry| geometry.panes.get(usize::from(pane)))
                    .is_none_or(|pane| !pane.selectable() || pane.popup() || pane.plugin_ui())
            })
        {
            return Err(FrameError::Protocol(
                h.seq,
                "pane association is outside the frame geometry".into(),
            ));
        }
        before(self, &view);
        let applied = self
            .screen
            .apply(&view)
            .map_err(|error| FrameError::Unapplicable {
                seq: view.header().seq,
                error,
            })?;
        self.pane_grids = grids;
        self.ended_pane_surfaces = pane_surface::sync(
            &mut self.pane_surfaces,
            self.pane_grids.as_ref(),
            &self.screen,
        );
        self.title_rows = titles;
        pane_surface::sync_titles(
            &mut self.title_surfaces,
            self.title_rows.as_ref(),
            &self.screen,
        );
        if applied.cleared {
            self.graphics.clear();
            self.sixels.clear();
        }
        self.pane_associations.clear();
        self.pane_headers.clear();
        if self.live.is_some() {
            self.pane_associations
                .extend_from_slice(view.pane_associations());
            self.pane_headers.extend_from_slice(view.pane_headers());
            self.app_panes.clone_from(&view.app_panes);
        }
        self.consume_sideband(view.sideband());
        if let Some((graphics, sixels)) = staged {
            self.graphics = graphics;
            self.sixels = sixels;
        } else if self.live.is_none() {
            if view.header().full_repaint() || view.header().clear() {
                self.transfers.discard();
            }
            let _ = Self::consume_graphics(
                &records,
                &mut self.graphics,
                &mut self.sixels,
                &mut self.transfers,
                self.shared_media,
                None,
            );
        }
        let mut everything = applied.cleared || applied.reshaped;
        if let Some(geometry) = geometry
            .or_else(|| (self.live.is_some() && applied.cleared).then(GeometryRecord::default))
        {
            if geometry != self.geometry {
                if self.live.is_some() && !applied.cleared {
                    let owned = |x, y| image_owner(&geometry, x, y).is_some();
                    self.graphics.retain_placements(owned);
                    self.sixels.retain_chunks(owned);
                }
                everything = true;
                self.geometry_stamp += 1;
            }
            self.geometry = geometry;
        }
        // Only surviving residents compete with incoming chunks for the chunk budget.
        self.sixels.cut_spans(&applied.written);
        self.sixels.commit(|x, y| image_owner(&self.geometry, x, y));
        if self.live.is_some() {
            self.applied_seq = Some(applied.seq);
        }

        if let Some(count) = view.input_ack {
            self.handled = self.handled.max(count);
        }
        self.locked = view.locked.unwrap_or(self.locked);
        if let Some(mut report) = view.app_keys {
            report.follow(self.app_keys.take());
            self.app_keys = Some(report);
        }
        self.navigation = view
            .navigation
            .filter(|_| self.negotiated(caps::NAVIGATION) && self.pane_grids.is_some());
        if self.navigation.is_none() {
            self.supersede_navigation();
        }
        let damage = if everything {
            Damage::Everything
        } else {
            let mut rows: Vec<usize> = applied.written.iter().map(|span| span.line).collect();
            if let Some((left, entered)) = applied.cursor_rows {
                rows.push(left);
                rows.push(entered);
            }
            Damage::Rows(rows)
        };
        Ok(FrameApplied {
            seq: applied.seq,
            cleared: applied.cleared,
            damage,
            input_ack: view.input_ack,
        })
    }

    fn consume_graphics(
        records: &[GraphicsRecord],
        graphics: &mut Graphics,
        sixels: &mut Sixels,
        transfers: &mut Transfers,
        shared_media: bool,
        live: Option<(&caps::Agreement, Option<&MediaRoot>, &GeometryRecord)>,
    ) -> Result<(), String> {
        let consumed =
            Self::consume_records(records, graphics, sixels, transfers, shared_media, live);
        // Incomplete transfers never become residencies, and only they persist.
        let unconsumed = transfers.finish_frame();
        consumed?;
        if let Some(id) = unconsumed {
            if live.is_some() {
                return Err(format!("transfer {id} completed without a residency"));
            }
            report!("transfer {} completed without a residency", id);
        }
        Ok(())
    }

    fn consume_records(
        records: &[GraphicsRecord],
        graphics: &mut Graphics,
        sixels: &mut Sixels,
        transfers: &mut Transfers,
        shared_media: bool,
        live: Option<(&caps::Agreement, Option<&MediaRoot>, &GeometryRecord)>,
    ) -> Result<(), String> {
        let owned = |x: u32, y: u32| {
            live.is_none_or(|(_, _, geometry)| {
                image_owner(geometry, x as usize, y as usize).is_some()
            })
        };
        for record in records {
            if let Some((agreement, _, _)) = live {
                let feature = match record {
                    GraphicsRecord::SixelChunk { .. } => caps::SIXEL,
                    GraphicsRecord::Clear => caps::KITTY | caps::SIXEL,
                    _ => caps::KITTY,
                };
                if agreement.features & feature == 0 {
                    return Err("unnegotiated graphics record".into());
                }
                let chunked = matches!(
                    record,
                    GraphicsRecord::TransferChunk { .. }
                        | GraphicsRecord::TransferCancel { .. }
                        | GraphicsRecord::Residency {
                            medium: GraphicsMedium::Transfer,
                            ..
                        }
                );
                if chunked && agreement.media & caps::CHUNKED == 0 {
                    return Err("chunked media was not agreed".into());
                }
            }
            match record {
                GraphicsRecord::Clear => {
                    graphics.clear();
                    sixels.clear();
                },
                GraphicsRecord::Residency {
                    id,
                    width,
                    height,
                    format,
                    medium,
                    byte_len,
                    data,
                } => {
                    if *format != GRAPHICS_FORMAT_RGBA8 {
                        if live.is_some() {
                            return Err("unknown image format".into());
                        }
                        report!("image {} arrived in unknown format {}", id, format);
                        continue;
                    }
                    let expected = *byte_len as usize;
                    let size = (*width as usize)
                        .checked_mul(*height as usize)
                        .and_then(|n| n.checked_mul(4));
                    if live.is_some() && (size != Some(expected) || expected == 0) {
                        return Err("invalid RGBA dimensions".into());
                    }
                    let pixels = match medium {
                        GraphicsMedium::Inline => {
                            if live.is_some() && data.len() != expected {
                                return Err(
                                    "inline image length differs from RGBA dimensions".into()
                                );
                            }
                            (data.len() >= expected).then(|| data[..expected].to_vec())
                        },
                        GraphicsMedium::SharedFile if live.is_some() => {
                            let root = live
                                .and_then(|(agreement, root, _)| {
                                    root.filter(|_| agreement.media & caps::SHARED != 0)
                                })
                                .ok_or("shared media was not agreed")?;
                            Some(
                                root.read_image(data, expected)
                                    .map_err(|e| format!("read shared image: {e:#}"))?,
                            )
                        },
                        GraphicsMedium::SharedFile if !shared_media => {
                            report!("refusing image {} carried in a local file", id);
                            None
                        },
                        GraphicsMedium::SharedFile => match std::str::from_utf8(data) {
                            Ok(path) => kitty::read_shared_media(path, expected),
                            Err(_) => None,
                        },
                        GraphicsMedium::Transfer => match transfers.take(data, expected) {
                            Ok(pixels) => Some(pixels),
                            Err(reason) if live.is_some() => return Err(reason),
                            Err(reason) => {
                                report!("image {}: {}", id, reason);
                                None
                            },
                        },
                    };
                    let Some(pixels) = pixels else {
                        if live.is_some() {
                            return Err("incomplete native image".into());
                        }
                        continue;
                    };
                    if size.is_none_or(|len| pixels.len() < len) {
                        report!(
                            "image {} carried {} bytes for {}x{}",
                            id,
                            pixels.len(),
                            width,
                            height
                        );
                        continue;
                    }
                    graphics.insert_image(
                        *id,
                        Image {
                            width: *width,
                            height: *height,
                            pixels,
                        },
                    );
                },
                GraphicsRecord::Placement {
                    image_id,
                    placement_id,
                    cell_x,
                    cell_y,
                    offset_x,
                    offset_y,
                    source_x,
                    source_y,
                    source_width,
                    source_height,
                    z,
                } => {
                    if live.is_some() && graphics.image(*image_id).is_none() {
                        return Err(format!(
                            "missing image {image_id} for placement {placement_id}"
                        ));
                    }
                    if !owned(*cell_x, *cell_y) {
                        graphics.remove_placement(*image_id, *placement_id);
                        continue;
                    }
                    graphics.insert_placement(Placement {
                        image_id: *image_id,
                        placement_id: *placement_id,
                        cell_x: *cell_x as usize,
                        cell_y: *cell_y as usize,
                        offset_x: *offset_x,
                        offset_y: *offset_y,
                        source_x: *source_x,
                        source_y: *source_y,
                        source_width: *source_width,
                        source_height: *source_height,
                        z: *z,
                    });
                },
                GraphicsRecord::DeleteImage { id } => graphics.remove_image(*id),
                GraphicsRecord::DeletePlacement {
                    image_id,
                    placement_id,
                } => graphics.remove_placement(*image_id, *placement_id),
                GraphicsRecord::SixelChunk {
                    cell_x,
                    cell_y,
                    payload,
                    ..
                } => {
                    let anchor =
                        owned(*cell_x, *cell_y).then_some((*cell_x as usize, *cell_y as usize));
                    if !sixels.decode_chunk(payload, anchor) && live.is_some() {
                        return Err("invalid Sixel raster".into());
                    }
                },
                GraphicsRecord::TransferChunk {
                    transfer_id,
                    total,
                    offset,
                    data,
                } => {
                    if let Err(reason) = transfers.chunk(*transfer_id, *total, *offset, data) {
                        if live.is_some() {
                            return Err(reason);
                        }
                        report!("{}", reason);
                    }
                },
                GraphicsRecord::TransferCancel { transfer_id } => {
                    if let Err(reason) = transfers.cancel(*transfer_id) {
                        if live.is_some() {
                            return Err(reason);
                        }
                        report!("{}", reason);
                    }
                },
            }
        }
        Ok(())
    }

    fn consume_sideband(&mut self, sideband: &[u8]) {
        for byte in sideband {
            let step = self.filter.advance(*byte);
            match step.kind {
                Kind::Forward | Kind::Cleared => {},
                Kind::Boundary => {
                    if step.bytes.as_slice() == [0x07] {
                        self.signals.bells += 1;
                    }
                },
                Kind::Signal(signal) => match signal {
                    OscSignal::Notification(chunk) => {
                        if let Some(notification) = self.assembly.feed(chunk) {
                            self.signals.notifications.push(notification);
                        }
                    },
                    OscSignal::Title(title) => {
                        self.signals.title = title;
                        self.signals.title_changed = true;
                    },
                    OscSignal::Clipboard(target, text) => {
                        self.signals.clipboard.record(target, text)
                    },
                },
            }
        }
    }

    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.sixels.set_cell_size(CellSize::new(width, height));
    }

    pub fn size(&self) -> TermSize {
        self.screen.size()
    }

    pub fn screen(&self) -> &ScreenBuffer {
        &self.screen
    }

    pub fn cursor_is_visible(&self) -> bool {
        self.screen.cursor_is_visible()
    }

    pub fn cursor_position(&self) -> (usize, usize) {
        self.screen.cursor_position()
    }

    pub fn cursor_shape(&self) -> CursorShape {
        self.screen.cursor_shape()
    }

    pub fn cursor_is_blinking(&self) -> bool {
        self.screen.cursor_is_blinking()
    }

    pub fn occupancy(&self, row: usize, col: usize) -> Occupancy {
        self.screen.occupancy(row, col)
    }

    pub fn graphics(&self) -> &Graphics {
        &self.graphics
    }

    pub fn sixels(&self) -> &Sixels {
        &self.sixels
    }

    pub fn blink_at(&self, row: usize, col: usize) -> Blink {
        self.screen.blink_at(row, col)
    }

    pub fn has_blinking_cells(&self) -> bool {
        self.screen.has_blinking_cells()
    }
}

pub fn clamped(rows: usize, cols: usize) -> TermSize {
    TermSize {
        rows: rows.max(1),
        cols: cols.max(1),
    }
}

#[cfg(test)]
#[path = "unit/terminal_tests.rs"]
mod tests;
