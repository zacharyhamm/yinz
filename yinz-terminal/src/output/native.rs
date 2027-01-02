//! Structured counterpart of the ANSI serializer. Both consume the same composed chunks.
use super::*;
use crate::panes::terminal_character::{AnsiStyledUnderline, NamedColor};
use std::collections::{BTreeSet, BinaryHeap, VecDeque};
use std::time::{Duration, Instant};
use yinz_runtime::native_media::{
    MediaBudget, MediaFile, MediaLease, MediaRoot, MediaUsage, Refusal, MAX_SHARED_IMAGE_BYTES,
    PORTABLE_FRAME_MEDIA_BYTES, PORTABLE_FRAME_MEDIA_MAX_BYTES, PORTABLE_FRAME_MEDIA_MIN_BYTES,
    PORTABLE_FRAME_MEDIA_START_BYTES, SHARED_MEDIA_MIN_BYTES,
};
use yinz_terminal_graphics::parallel;
use yinz_types::render_negotiation as caps;
use yinz_types::{data::PaletteColor, structured_render::*};

use input_ack::InputAck;
pub use input_ack::INPUT_ACK_DELAY;
mod input_ack;
use pane_grid::PaneLocalContent;
pub(super) use pane_grid::PaneLocalPass;
pub use pane_grid::{native_clip, PaneGridInputs, PaneHit, PaneTitle};
mod pane_grid;
use shown::{EncodedRow, Repaint, ShownCells};
mod shown;
pub use withheld::SkippedFrames;
mod withheld;

/// The size assumed for a client that has not reported one.
const DEFAULT_CLIENT_SIZE: Size = Size {
    cols: 120,
    rows: 40,
};

/// A client with this many frames it has not acknowledged gets no more until it does.
pub(super) const MAX_UNACKED_FRAMES: usize = 4;

/// A client may have at least this many encoded frame bytes unacknowledged, however slow its
/// ACKs are. Its limit starts here.
pub(super) const MIN_WINDOW_BYTES: usize = 32 * 1024;

/// And at most this many, however fast they are. A frame that carries the whole of a Kitty
/// image of this size or more fills the window by itself. A smaller image, or one chunk of an
/// image on a slow link, may not.
pub(super) const MAX_WINDOW_BYTES: usize = 256 * 1024;
const _: () = assert!(MAX_WINDOW_BYTES == SHARED_MEDIA_MIN_BYTES);

/// How long the unacknowledged bytes should take to reach the client and be acknowledged. New
/// content, such as the prompt after a Ctrl-C, waits behind them.
const WINDOW_TARGET: Duration = Duration::from_millis(200);

/// How long a frame with media should take to reach the client and be acknowledged. Everything
/// sent after it waits behind it.
const MEDIA_TARGET: Duration = Duration::from_millis(500);

/// The bytes acknowledged in `target` at the rate just seen. Whatever was `outstanding` when a
/// frame was sent is acknowledged by the time that frame is, `elapsed` later.
fn acknowledged_in(target: Duration, outstanding: usize, elapsed: Duration) -> usize {
    (outstanding as u128)
        .saturating_mul(target.as_nanos())
        .checked_div(elapsed.as_nanos())
        .and_then(|bytes| usize::try_from(bytes).ok())
        .unwrap_or(usize::MAX)
}

/// A frame the client has not acknowledged.
struct UnackedFrame {
    seq: u64,
    len: usize,
    /// Encoded bytes unacknowledged once this frame was sent, its own included.
    outstanding: usize,
    sent: Instant,
    /// Whether the frame used any of its media allowance.
    media: bool,
}

/// How many encoded frame bytes a client may have unacknowledged.
pub(super) struct WindowBytes(pub(super) usize);

impl Default for WindowBytes {
    fn default() -> Self {
        Self(MIN_WINDOW_BYTES)
    }
}

impl WindowBytes {
    fn acknowledged(outstanding: usize, elapsed: Duration) -> Self {
        Self(
            acknowledged_in(WINDOW_TARGET, outstanding, elapsed)
                .clamp(MIN_WINDOW_BYTES, MAX_WINDOW_BYTES),
        )
    }
}

/// How many media bytes one frame may carry to a viewer with chunked media and no shared root.
struct FrameMediaBytes(usize);

impl Default for FrameMediaBytes {
    fn default() -> Self {
        Self(PORTABLE_FRAME_MEDIA_START_BYTES)
    }
}

impl FrameMediaBytes {
    /// Follow the ACK of a frame with media. One within `MEDIA_TARGET` never lowers the
    /// allowance: the ACK time of a small frame is mostly round trip, and says little about
    /// what a larger one would take.
    fn acknowledged(&mut self, outstanding: usize, elapsed: Duration) {
        let proven = acknowledged_in(MEDIA_TARGET, outstanding, elapsed).clamp(
            PORTABLE_FRAME_MEDIA_MIN_BYTES,
            PORTABLE_FRAME_MEDIA_MAX_BYTES,
        );
        self.0 = if elapsed > MEDIA_TARGET && proven < PORTABLE_FRAME_MEDIA_START_BYTES {
            // On a slow transfer the chunk itself can occupy most of the round trip.
            // Leave room for an echo behind it. A quick ACK can grow the budget again.
            acknowledged_in(WINDOW_TARGET, outstanding, elapsed).max(PORTABLE_FRAME_MEDIA_MIN_BYTES)
        } else if elapsed > MEDIA_TARGET {
            proven
        } else {
            proven.max(self.0)
        };
    }
}

/// The screen's snapshot, before the serializer assigns this viewer's pane tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationFrame {
    pub snapshot: Navigation,
    pub non_navigation_plugins: Vec<PaneId>,
    pub bars: Vec<(PaneId, yinz_types::tab_bar::BarLayout)>,
}

#[derive(Default)]
pub struct NativeRenderState {
    pub shortcuts: Shortcuts,
    pub navigation: Option<NavigationFrame>,
    grid: pane_grid::GridState,
    pub agreement: caps::Agreement,
    pub negotiated: bool,
    root: Option<MediaRoot>,
    budget: Option<MediaBudget>,
    pub seq: u64,
    pub acknowledged: u64,
    /// The frames the client has not acknowledged, in frame order. `MAX_UNACKED_FRAMES` of them
    /// fill the window whatever their size, and the screen sends nothing past a full window, so
    /// every outstanding frame stays here until its ACK.
    unacked_frames: VecDeque<UnackedFrame>,
    /// A client with this many encoded frame bytes it has not acknowledged gets no more until
    /// it does. Checked before a frame is built, so the frame that crosses it is still sent.
    /// Set by each ACK that covers a recorded frame, from the newest one it covers.
    pub(super) window_bytes: WindowBytes,
    /// The adaptive media allowance. Set by each ACK that covers a recorded frame with media,
    /// from the newest one it covers.
    media_bytes: FrameMediaBytes,
    /// The time frames are sent and acknowledged at, instead of the clock.
    #[cfg(any(test, feature = "native-update-test-support"))]
    test_now: Option<Instant>,
    /// Media the client may still be using, each released by the ACK of its frame.
    media: Vec<(u64, Retained)>,
    /// Panes whose image this viewer's budget refused, retried after a releasing ACK.
    deferred_panes: BTreeSet<PaneId>,
    /// Set by the first refusal of an overload episode. The episode ends when the budget has
    /// drained: the first reservation after that clears it.
    overloaded: bool,
    /// Chunked transfers not yet completed or abandoned, in creation order.
    transfers: Vec<PendingTransfer>,
    /// The last wire id assigned. Ids are taken at a transfer's first chunk, so first
    /// chunks carry strictly increasing ids on this attachment.
    last_transfer_id: u64,
    /// The last frame that carried chunk bytes, or had no allowance left for some. New
    /// chunk bytes wait until the client acknowledges it, unless a whole transfer fits
    /// what remains of the frame's allowance and the whole-transfer allowance.
    chunk_frame: Option<u64>,
    /// Chunk bytes per frame the client has not acknowledged, in frame order.
    unacked_chunks: Vec<(u64, usize)>,
    /// An unstarted transfer returned its lease without an ACK-keyed entry. The next
    /// accepted ACK retries deferred panes as if it had released media.
    released_unretained: bool,
    /// Media bytes one frame may carry to a chunked viewer, set by tests; `None` is the
    /// production rule.
    frame_media: Option<usize>,
    /// What remains of the current frame's media allowance.
    frame_media_left: usize,
    cursor: CursorState,
    /// Wire hyperlink ID `index + 1` stands for this link identity on the client.
    links: Vec<LinkKey>,
    /// IDs allocated or retargeted this frame: the only entries a delta frame carries.
    fresh_links: Vec<u8>,
    /// The ID each client cell shows, row-major over the client's terminal.
    viewport_links: Vec<u8>,
    /// The cells the client shows, which its next repaint need not carry.
    shown: ShownCells,
    size: Option<Size>,
    presentation: Option<Presentation>,
    /// The text size this attachment chose for a pane, kept while the pane lives.
    text_sizes: HashMap<PaneId, TextScale>,
    /// The geometry the last frame carried, after the presentation offset.
    last_geometry: Option<GeometryRecord>,
    /// Full source pane content in tab coordinates and paint order, before viewport clipping.
    pane_content: Vec<(PaneId, CellRect)>,
    /// Each pane's scrollback viewing offset as of the last frame with geometry.
    scroll_offsets: HashMap<PaneId, TrackedScroll>,
    /// Each visible pane's Kitty chunks from its last render, before the popup cut, so a
    /// popup that appears, moves or leaves re-cuts a pane that did not render.
    retained_kitty: HashMap<PaneId, RetainedPaneKitty>,
    /// The popup rects the last frame cut images with, in tab coordinates.
    last_popups: Vec<CellRect>,
    /// Set while frames withheld from the client leave what it shows out of date. Its next
    /// frame is one repaint that replaces them all.
    skipped: Option<SkippedFrames>,
    input_ack: InputAck,
}

struct RetainedPaneKitty {
    chunks: Vec<RetainedKittyChunk>,
    cell_size: Option<SizeInPixels>,
}

/// A pane's Kitty chunk as it last rendered, with the raster it showed.
struct RetainedKittyChunk {
    chunk: KittyImageChunk,
    raster_revision: Option<u64>,
}

/// `items` without exact repeats, in order. A client that one pass renders and then repaints
/// for itself (an attachment's targeted repaint into the same output) receives each shown
/// pane's images twice, as identical chunks; a native frame carries each once.
fn without_repeats<T: Copy + Eq + std::hash::Hash, K: Ord>(
    mut items: Vec<T>,
    id: impl Fn(&T) -> K,
) -> Vec<T> {
    // A single pass often supplies whole images in order. Only allocate a set
    // when an id might repeat, and keep distinct slices of the same image.
    if !items.is_sorted_by(|a, b| id(a) < id(b)) {
        let mut seen = HashSet::with_capacity(items.len());
        items.retain(|item| seen.insert(*item));
    }
    items
}

struct ClippedAxis {
    cell: usize,
    offset: u32,
    skip: usize,
    len: usize,
}

/// Intersect one axis in destination pixels. Every pixel skipped at the left or top
/// advances the source by one pixel, including for a slice of a scaled Kitty raster.
fn clip_axis(
    cell: usize,
    offset: u32,
    len: usize,
    pixels_per_cell: usize,
    first: usize,
    cells: usize,
) -> Option<ClippedAxis> {
    let start = cell
        .checked_mul(pixels_per_cell)?
        .checked_add(offset as usize)?;
    let visible = start.max(first.checked_mul(pixels_per_cell)?);
    let end = start
        .saturating_add(len)
        .min((first + cells).checked_mul(pixels_per_cell)?);
    if visible >= end {
        return None;
    }
    // Cell anchors and pixel offsets scale independently on a viewer with different
    // metrics. Only re-anchor if the anchor cell or the leading pixels were clipped.
    let (cell, offset) = if cell >= first && visible == start {
        (cell, offset)
    } else {
        (
            visible / pixels_per_cell,
            (visible % pixels_per_cell) as u32,
        )
    };
    Some(ClippedAxis {
        cell,
        offset,
        skip: visible - start,
        len: end - visible,
    })
}

pub(super) fn clip_sixel(
    chunk: SixelImageChunk,
    bounds: CellRect,
    cell: SizeInPixels,
) -> Option<SixelImageChunk> {
    let x = clip_axis(
        chunk.cell_x,
        0,
        chunk.sixel_image_pixel_width,
        cell.width,
        bounds.x,
        bounds.cols,
    )?;
    let y = clip_axis(
        chunk.cell_y,
        0,
        chunk.sixel_image_pixel_height,
        cell.height,
        bounds.y,
        bounds.rows,
    )?;
    Some(SixelImageChunk {
        cell_x: x.cell,
        cell_y: y.cell,
        sixel_image_pixel_x: chunk.sixel_image_pixel_x + x.skip,
        sixel_image_pixel_y: chunk.sixel_image_pixel_y + y.skip,
        sixel_image_pixel_width: x.len,
        sixel_image_pixel_height: y.len,
        ..chunk
    })
}

fn sixel_crop_size(chunk: &SixelImageChunk, image: SizeInPixels) -> Option<SizeInPixels> {
    let image = chunk.drawn_size.unwrap_or(image);
    // Every damage slice intersects the same top-left region of the drawn raster.
    let stored_width = image.width.min(MAX_SIXEL_DIMENSION);
    let stored_height = image
        .height
        .min(MAX_SIXEL_DIMENSION)
        .min(MAX_SIXEL_RGBA_BYTES.checked_div(stored_width * 4)?);
    let width = chunk
        .sixel_image_pixel_width
        .min(stored_width.saturating_sub(chunk.sixel_image_pixel_x));
    let height = chunk
        .sixel_image_pixel_height
        .min(stored_height.saturating_sub(chunk.sixel_image_pixel_y));
    (width > 0 && height > 0).then_some(SizeInPixels { width, height })
}

fn sixel_record(
    store: &mut SixelImageStore,
    chunk: SixelImageChunk,
    (dx, dy): (usize, usize),
) -> Option<GraphicsRecord> {
    let SizeInPixels { width, height } =
        sixel_crop_size(&chunk, store.image_size(chunk.sixel_image_id)?)?;
    let mut payload = store.serialize_chunk(&SixelImageChunk {
        sixel_image_pixel_width: width,
        sixel_image_pixel_height: height,
        ..chunk
    })?;
    // serialize_image preserves optional raster attributes. When the source omitted
    // them, a transparent crop can have no painted pixels from which to infer its size.
    let body = payload.find('q')? + 1;
    if !payload[body..].starts_with('"') {
        payload.insert_str(body, &format!("\"1;1;{width};{height}"));
    }
    Some(GraphicsRecord::SixelChunk {
        cell_x: (chunk.cell_x + dx) as u32,
        cell_y: (chunk.cell_y + dy) as u32,
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: width as u32,
        pixel_height: height as u32,
        payload: payload.into_bytes(),
    })
}

pub(super) fn clip_kitty(
    chunk: KittyImageChunk,
    bounds: CellRect,
    cell: SizeInPixels,
) -> Option<KittyImageChunk> {
    let x = clip_axis(
        chunk.cell_x,
        chunk.cell_offset_x,
        chunk.source_px_width,
        cell.width,
        bounds.x,
        bounds.cols,
    )?;
    let y = clip_axis(
        chunk.cell_y,
        chunk.cell_offset_y,
        chunk.source_px_height,
        cell.height,
        bounds.y,
        bounds.rows,
    )?;
    Some(KittyImageChunk {
        cell_x: x.cell,
        cell_y: y.cell,
        cell_offset_x: x.offset,
        cell_offset_y: y.offset,
        source_px_x: chunk.source_px_x + x.skip,
        source_px_y: chunk.source_px_y + y.skip,
        source_px_width: x.len,
        source_px_height: y.len,
        ..chunk
    })
}

/// Cut image chunks under `rects`, painted above them in cells of `cell_size`. Without a
/// cell size nothing is cut, as with the floating-pane cut.
fn cut_kitty_under(
    chunks: Vec<KittyImageChunk>,
    rects: &[CellRect],
    cell_size: Option<SizeInPixels>,
) -> Vec<KittyImageChunk> {
    match cell_size {
        Some(cell_size) if !rects.is_empty() && !chunks.is_empty() => {
            FloatingPanesStack::occluding(rects.iter().copied())
                .visible_kitty_image_chunks(chunks, None, &cell_size)
        },
        _ => chunks,
    }
}

/// One native client's Kitty chunks this frame, before the popup cut.
struct PopupCut<'a> {
    chunks_by_pane: &'a mut HashMap<PaneId, Vec<KittyImageChunk>>,
    rendered_panes: &'a mut HashSet<PaneId>,
    visible_panes: Option<&'a HashSet<PaneId>>,
    popups: &'a [CellRect],
    overlay_tags: &'a [OverlayKittyTag],
    cell_size: Option<SizeInPixels>,
    cleared: bool,
    content_changed: bool,
}

impl NativeRenderState {
    /// Cut this frame's Kitty chunks under the client's popups, in paint order. Pane chunks
    /// are cut by every popup at the session cell size they were built with. An overlay image
    /// is cut only by the popups painted after it, at its own cell size. A pane that did not
    /// render is re-cut from its retained chunks when the popups changed, so its placements
    /// follow a popup that opens, moves or closes over it.
    fn cut_kitty_under_popups(&mut self, cut: PopupCut<'_>, store: &KittyImageStore) {
        let PopupCut {
            chunks_by_pane,
            rendered_panes,
            visible_panes,
            popups,
            overlay_tags,
            cell_size,
            cleared,
            content_changed,
        } = cut;
        let tag_of = |pane: PaneId, chunk: &KittyImageChunk| {
            overlay_tags
                .iter()
                .find(|tag| tag.pane == pane && tag.placement_uid == chunk.placement_uid)
        };
        let pane_chunks = |pane, chunks: Vec<KittyImageChunk>, cell_size| {
            if chunks.is_empty() {
                return chunks;
            }
            let content = self.pane_content.iter().find(|(id, _)| *id == pane);
            let (Some((_, bounds)), Some(cell)) = (content, cell_size) else {
                return Vec::new();
            };
            cut_kitty_under(chunks, popups, cell_size)
                .into_iter()
                .filter_map(|chunk| clip_kitty(chunk, *bounds, cell))
                .collect()
        };
        // A clear erases every placement, so only panes that render again keep chunks.
        self.retained_kitty.retain(|pane, _| {
            visible_panes.is_none_or(|visible| visible.contains(pane))
                && (!cleared || rendered_panes.contains(pane))
        });
        for pane in rendered_panes.iter() {
            let retained = chunks_by_pane
                .get(pane)
                .into_iter()
                .flatten()
                .filter(|chunk| tag_of(*pane, chunk).is_none())
                .map(|chunk| RetainedKittyChunk {
                    chunk: *chunk,
                    raster_revision: store.raster_revision(chunk.internal_image_id),
                })
                .collect();
            self.retained_kitty.insert(
                *pane,
                RetainedPaneKitty {
                    chunks: retained,
                    cell_size,
                },
            );
        }
        for (pane, chunks) in chunks_by_pane.iter_mut() {
            let (tagged, untagged): (Vec<_>, Vec<_>) = std::mem::take(chunks)
                .into_iter()
                .partition(|chunk| tag_of(*pane, chunk).is_some());
            *chunks = pane_chunks(*pane, untagged, cell_size);
            for chunk in tagged {
                let Some(tag) = tag_of(*pane, &chunk) else {
                    continue;
                };
                // The palette is keyed by its launching pane, but draws over the pane
                // beneath its image at the palette's own cell size.
                let Some((_, bounds)) = self
                    .pane_content
                    .iter()
                    .rfind(|(_, rect)| rect.contains(chunk.cell_x, chunk.cell_y))
                else {
                    continue;
                };
                let above = &popups[tag.popups_before.min(popups.len())..];
                chunks.extend(
                    cut_kitty_under(vec![chunk], above, Some(tag.cell_size))
                        .into_iter()
                        .filter_map(|chunk| clip_kitty(chunk, *bounds, tag.cell_size)),
                );
            }
        }
        let changed = content_changed || self.last_popups.as_slice() != popups;
        self.last_popups = popups.to_vec();
        if !changed {
            return;
        }
        let mut clean: Vec<PaneId> = self
            .retained_kitty
            .keys()
            .filter(|pane| !rendered_panes.contains(pane))
            .copied()
            .collect();
        clean.sort_by_key(|pane| pane_sort_key(*pane));
        for pane in clean {
            // A chunk of a replaced or freed raster is not re-placed: the pane renders again
            // when its raster changes.
            let retained = &self.retained_kitty[&pane];
            let live: Vec<KittyImageChunk> = retained
                .chunks
                .iter()
                .filter(|retained| {
                    retained.raster_revision.is_some()
                        && store.raster_revision(retained.chunk.internal_image_id)
                            == retained.raster_revision
                })
                .map(|retained| retained.chunk)
                .collect();
            if live.is_empty() {
                continue;
            }
            // Merged with this frame's overlay images of the pane, which stay placed.
            chunks_by_pane.entry(pane).or_default().extend(pane_chunks(
                pane,
                live,
                retained.cell_size,
            ));
            rendered_panes.insert(pane);
        }
    }
}

/// A pane's scrollback viewing state, listed in the order of the geometry record's panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativePaneScroll {
    pub pane: PaneId,
    pub supervisor: Option<[u8; 12]>,
    /// Rows between the rect's content top and the pane's own content: its subtitle and tab bar.
    pub header_rows: u8,
    /// Lines scrolled back into the scrollback and the epoch the count belongs to; `None`
    /// for a pane without scrollback.
    pub state: Option<(usize, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackedScroll {
    offset: usize,
    epoch: u64,
    content_cols: u16,
    content_rows: u16,
}

/// The signed change of each pane's viewing offset since the last frame, keyed by geometry
/// index. Tracking always moves to the current state; `suppressed` frames (baselines, changed
/// geometry) report nothing, and so does a pane whose epoch or content size changed.
fn scroll_hints(
    tracked: &mut HashMap<PaneId, TrackedScroll>,
    panes: &[PaneRect],
    scroll: &[NativePaneScroll],
    suppressed: bool,
) -> ScrollRecord {
    let mut record = ScrollRecord::default();
    let mut seen = HashMap::with_capacity(scroll.len());
    for (index, (rect, pane)) in panes.iter().zip(scroll).enumerate() {
        let Some((offset, epoch)) = pane.state else {
            continue;
        };
        let current = TrackedScroll {
            offset,
            epoch,
            content_cols: rect.content_cols(),
            content_rows: rect.content_rows(),
        };
        if let (false, Some(previous), Ok(index)) =
            (suppressed, tracked.get(&pane.pane), u16::try_from(index))
            && previous.epoch == current.epoch
            && previous.content_cols == current.content_cols
            && previous.content_rows == current.content_rows
        {
            let lines = offset as i64 - previous.offset as i64;
            record.add(index, lines.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
        }
        seen.insert(pane.pane, current);
    }
    *tracked = seen;
    record
}

/// A hyperlink as native viewers distinguish it: the program's explicit OSC 8 `id=`, if any,
/// and the URI.
#[derive(Debug, PartialEq, Eq)]
struct LinkKey {
    id: Option<String>,
    uri: String,
}

impl LinkKey {
    fn matches(&self, identity: &crate::panes::LinkIdentity<'_>) -> bool {
        self.id.as_deref() == identity.id && self.uri == identity.uri
    }
}

/// One unit of a chunk in a native frame: a cell, or a group of cells forming one cluster.
struct NativeUnit {
    start: usize,
    end: usize,
    column: usize,
}

/// The blanks written where a unit does not fit before the viewport's right edge.
struct EdgeFill {
    column: usize,
    count: usize,
    /// The first member of the unit that did not fit, whose background the blanks take.
    clipped: usize,
}

/// How one chunk lands in a native frame. The hyperlink release pre-pass and emission share it,
/// so the shadow releases exactly the cells the frame writes.
struct NativeLayout<'a> {
    /// The chunk's cells with width-0 entries folded into the glyph before them.
    cells: Cow<'a, [TerminalCharacter]>,
    /// The units that fit, in order; clipping is per whole unit.
    units: Vec<NativeUnit>,
    fill: Option<EdgeFill>,
}

impl NativeLayout<'_> {
    /// Every client cell the frame writes for this chunk, as (start column, width) spans in
    /// the chunk's logical columns.
    fn spans(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.units
            .iter()
            .flat_map(|unit| {
                let mut column = unit.column;
                self.cells[unit.start..unit.end].iter().map(move |cell| {
                    let span = (column, cell.width());
                    column += cell.width();
                    span
                })
            })
            .chain(self.fill.iter().map(|fill| (fill.column, fill.count)))
    }
}

fn native_layout(chunk: &CharacterChunk, cols: usize, dx: usize) -> NativeLayout<'_> {
    let (cells, grouped) = chunk_units(&chunk.terminal_characters);
    let styles_at = |cell: &TerminalCharacter, column: usize| {
        adjust_styles_for_custom_bg_fg(
            adjust_styles_for_possible_selection(
                chunk.selection_and_colors(),
                chunk.application_styles(*cell.styles),
                chunk.y,
                column,
            ),
            chunk.pane_default_fg,
            chunk.pane_default_bg,
        )
    };
    let column_starts: Vec<usize> = if grouped {
        cells
            .iter()
            .scan(chunk.x, |column, cell| {
                let start = *column;
                *column += cell.width();
                Some(start)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut units = Vec::with_capacity(cells.len().min(cols));
    let mut fill = None;
    let mut column = chunk.x;
    let mut index = 0;
    while index < cells.len() {
        // A width-0 entry with no glyph before it in the chunk has nothing to join.
        if cells[index].width() == 0 {
            index += 1;
            continue;
        }
        let end = if grouped {
            grapheme_join::group_end(&cells, index, |previous, next| {
                styles_at(&cells[previous], column_starts[previous])
                    == styles_at(&cells[next], column_starts[next])
            })
            .end
        } else {
            index + 1
        };
        let columns: usize = cells[index..end].iter().map(|cell| cell.width()).sum();
        if column + columns + dx > cols {
            if column + dx < cols {
                fill = Some(EdgeFill {
                    column,
                    count: cols - dx - column,
                    clipped: index,
                });
            }
            break;
        }
        units.push(NativeUnit {
            start: index,
            end,
            column,
        });
        column += columns;
        index = end;
    }
    NativeLayout { cells, units, fill }
}

/// Turns laid-out chunks into wire cells. The frame's rows and the panes' own grids share it,
/// so both show the same colors, wide cells, clusters and links.
struct CellEncoder<'a> {
    /// The table for chunks that do not name their own.
    handler: Option<&'a LinkHandler>,
    sends_links: bool,
    member_text: String,
    unit_text: String,
}

impl<'a> CellEncoder<'a> {
    fn new(handler: Option<&'a LinkHandler>, sends_links: bool) -> Self {
        Self {
            handler,
            sends_links,
            member_text: String::new(),
            unit_text: String::new(),
        }
    }

    /// The chunk's cells from its first column, one per column.
    fn encode<'cells>(
        &mut self,
        chunk: &CharacterChunk,
        layout: &'cells NativeLayout<'_>,
        cluster: &mut dyn FnMut(&str) -> Option<u32>,
        link: &mut dyn FnMut(&crate::panes::LinkIdentity<'_>) -> u8,
    ) -> Vec<WireCell> {
        let links = chunk.links.as_ref().map(|links| links.borrow());
        let handler = links
            .as_deref()
            .or(self.handler)
            .filter(|_| self.sends_links);
        let highlights = chunk.selection_and_colors();
        // Only a nonempty selection can change the same pen's colors between columns.
        let reuse = highlights.iter().all(|h| h.selection.is_empty());
        let mut previous: Option<(&RcCharacterStyles, WireCell)> = None;
        let mut style_at = |character: &'cells TerminalCharacter, column| {
            if let Some((last, style)) = previous
                && last.ptr_eq(&character.styles)
            {
                return style;
            }
            let selected = adjust_styles_for_possible_selection(
                highlights,
                chunk.application_styles(*character.styles),
                chunk.y,
                column,
            );
            let default_background = uses_default_background(chunk, character, &selected, column);
            let styles = adjust_styles_for_custom_bg_fg(
                selected,
                chunk.pane_default_fg,
                chunk.pane_default_bg,
            );
            let mut style = wire_style(styles, chunk.changed_colors.as_ref(), true);
            // A theme's default background arrives as a concrete color. Mark it
            // so a see-through native background still treats it as default.
            if default_background && WireColor::unpack(style.bg) != WireColor::Default {
                style.attrs |= ATTR_THEME_BACKGROUND;
            }
            if reuse {
                previous = Some((&character.styles, style));
            }
            style
        };
        let mut cells = Vec::with_capacity(layout.units.len());
        for unit in &layout.units {
            let members = &layout.cells[unit.start..unit.end];
            let columns: usize = members.iter().map(|cell| cell.width()).sum();
            let strip_vs16 = (members.len() > 1 || members[0].has_attached())
                && grapheme_join::prepare_unit_into(members, columns, &mut self.unit_text).0;
            let mut col = unit.column;
            for (offset, character) in members.iter().enumerate() {
                let width = character.width();
                let mut cell = WireCell {
                    ch: character.character as u32,
                    width: width.min(u8::MAX as usize) as u8,
                    ..style_at(character, col)
                };
                if character.character == PLACEHOLDER {
                    // Native clients take the image as placements; the cell, and its
                    // diacritics, would only draw a fallback glyph.
                    cell.ch = ' ' as u32;
                } else if character.has_attached() {
                    self.member_text.clear();
                    character.push_text_to(&mut self.member_text);
                    // A narrow cell keeps its text presentation, as on ANSI hosts.
                    if strip_vs16 {
                        self.member_text.retain(|c| c != '\u{FE0F}');
                    }
                    let mut chars = self.member_text.chars();
                    cell.ch = match (chars.next(), chars.next()) {
                        (Some(only), None) => only as u32,
                        // A cluster record is bounded; past its limits the cell falls back
                        // to its first code point.
                        (Some(first), Some(_)) => {
                            cluster(&self.member_text).unwrap_or(first as u32)
                        },
                        (None, _) => ' ' as u32,
                    };
                }
                if offset > 0 {
                    cell.attrs |= ATTR_GROUP_CONTINUE;
                }
                if let Some(identity) = handler
                    .and_then(|handler| handler.identity(character.styles.link_anchor))
                    .filter(|identity| identity.uri.len() <= MAX_LINK_URI_LEN)
                {
                    cell.link = link(&identity);
                }
                cells.push(cell);
                // Wide continuation cells never continue the group themselves.
                cells.extend((1..width).map(|_| WireCell {
                    ch: ' ' as u32,
                    width: 1,
                    attrs: cell.attrs & !ATTR_GROUP_CONTINUE,
                    ..cell
                }));
                col += width;
            }
        }
        if let Some(fill) = &layout.fill {
            // Blank the visible columns the unit that did not fit would have started
            // in, with only its background: the receiver rewrites only the cells in
            // row records, so these would otherwise keep an earlier frame's text,
            // clusters and links.
            let style = style_at(&layout.cells[fill.clipped], fill.column);
            let blank = WireCell {
                bg: style.bg,
                attrs: (style.attrs & ATTR_THEME_BACKGROUND)
                    | style.button().map_or(0, ButtonCell::attrs),
                ..WireCell::BLANK
            };
            cells.extend(std::iter::repeat_n(blank, fill.count));
        }
        cells
    }
}

/// A blank for a column of a cut glyph. It is still part of the glyph's button.
fn blank_of(cut: &TerminalCharacter) -> TerminalCharacter {
    let (background, button) = (cut.styles.background, cut.styles.button);
    let mut blank = EMPTY_TERMINAL_CHARACTER;
    blank.styles.update(|styles| {
        styles.background = background;
        styles.button = button;
    });
    blank
}

impl CharacterChunk {
    /// Cut this chunk before column `end`, on whole wide-character and cluster boundaries.
    /// A column whose glyph does not fit becomes a blank with that glyph's background and button.
    pub(crate) fn crop_columns(&mut self, end: usize) {
        let layout = native_layout(self, end, 0);
        let kept = layout.units.last().map_or(0, |unit| unit.end);
        let mut visible = layout.cells[..kept].to_vec();
        if let Some(fill) = &layout.fill {
            let pad = blank_of(&layout.cells[fill.clipped]);
            visible.extend(std::iter::repeat_n(pad, fill.count));
        }
        self.terminal_characters = visible;
    }

    /// Cut this chunk before column `start`, on the same boundaries as [`Self::crop_columns`].
    /// The visible rest of a cut glyph becomes blanks with that glyph's background and button.
    pub(super) fn crop_columns_before(&mut self, start: usize) {
        let layout = native_layout(self, usize::MAX, 0);
        let mut visible = Vec::new();
        for unit in &layout.units {
            let cells = &layout.cells[unit.start..unit.end];
            if unit.column >= start {
                visible.extend_from_slice(cells);
                continue;
            }
            let end = unit.column + cells.iter().map(TerminalCharacter::width).sum::<usize>();
            let pad = blank_of(&cells[0]);
            visible.extend(std::iter::repeat_n(pad, end.saturating_sub(start)));
        }
        self.x = start;
        self.terminal_characters = visible;
    }

    pub(crate) fn clip_provisional_columns(
        &mut self,
        columns: &std::ops::Range<usize>,
        right_background: Option<AnsiCode>,
    ) -> bool {
        let start = self.x.max(columns.start);
        let end = self.x
            + self
                .terminal_characters
                .iter()
                .map(TerminalCharacter::width)
                .sum::<usize>();
        if start >= end.min(columns.end) {
            return false;
        }
        if self.x >= columns.start && end <= columns.end {
            return true;
        }

        // Lay out the original cells before cutting either edge. The clip must
        // see the same grapheme units, with the same styles, as the native encoder.
        let layout = native_layout(self, columns.end, 0);
        let mut visible = Vec::new();
        for unit in layout.units {
            let cells = &layout.cells[unit.start..unit.end];
            if unit.column >= start {
                visible.extend_from_slice(cells);
            } else {
                let end = unit.column + cells.iter().map(TerminalCharacter::width).sum::<usize>();
                visible.extend(std::iter::repeat_n(
                    EMPTY_TERMINAL_CHARACTER,
                    end.saturating_sub(start),
                ));
            }
        }
        if let Some(fill) = layout.fill {
            let mut pad = EMPTY_TERMINAL_CHARACTER;
            pad.styles
                .update(|styles| styles.background = right_background);
            let count = columns.end - fill.column.max(start);
            visible.extend(std::iter::repeat_n(pad, count));
        }
        self.x = start;
        self.terminal_characters = visible;
        true
    }
}

/// Media retained for the client until the ACK of the frame that last referenced it.
enum Retained {
    /// A staged file the client reads, unlinked on release.
    File(MediaFile),
    /// The client's assembly of a transfer the frame completed, cancelled or cleared.
    Lease(MediaLease),
}

/// One image the server sends in chunks, with its copy of the pixels until the last one.
struct PendingTransfer {
    key: HostImageKey,
    raster_revision: u64,
    width: u32,
    height: u32,
    /// Assigned immediately before the first chunk; `None` means nothing reached the wire.
    wire_id: Option<u64>,
    rgba: Vec<u8>,
    sent: usize,
    lease: MediaLease,
    /// The frame being built shows a placement of this image and has not reached it yet.
    due: bool,
    /// Placements whose image this transfer withholds until it completes.
    waiting: BTreeSet<(PaneId, u64)>,
    /// Last placement geometry, used only while this transfer has a single waiter.
    snapshot: Option<(PaneId, KittyImageChunk)>,
}

/// The image a transfer carries, as the host state will record it once complete.
#[derive(Clone, Copy, Debug)]
pub struct TransferImage {
    pub key: HostImageKey,
    pub raster_revision: u64,
    pub width: u32,
    pub height: u32,
}

/// The file already contains this raster. Carry its dimensions along so the
/// placement pass doesn't have to look up every tile's pixels a second time.
struct StagedTile {
    key: HostImageKey,
    width: u32,
    height: u32,
    byte_len: u32,
    path: Vec<u8>,
}

/// What `advance_transfer` emitted for an image this frame.
struct Completed {
    raster_revision: u64,
    wire_id: u64,
    width: u32,
    height: u32,
    total: u32,
}

/// How a frame carries one image residency.
#[derive(Debug, PartialEq, Eq)]
pub enum Staging {
    /// A file staged under this viewer's budget, released by the consuming frame's ACK.
    Shared(std::path::PathBuf),
    /// Ordered paths for a split image.
    SharedParts(Vec<u8>),
    /// Bytes in this frame: a viewer without chunked media and without a shared root, a
    /// small image within the frame's allowance, or a failed write without chunking.
    Inline,
    /// Chunks under this viewer's budget, paced by its ACKs. The lease is released by
    /// the ACK of the frame that completes, cancels or clears the transfer.
    Transfer,
    /// The budget is exhausted; the image waits for a releasing ACK.
    Deferred,
    /// The image exceeds the shared limit and is never sent.
    Dropped,
}

/// Why a frame did not carry an image, for its other placements in the same frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Withheld {
    Deferred,
    Dropped,
    /// A transfer is still in progress.
    Waiting,
}

impl NativeRenderState {
    pub fn negotiated(
        agreement: caps::Agreement,
        root: Option<MediaRoot>,
        budget: Option<MediaBudget>,
    ) -> Self {
        let mut state = Self {
            agreement,
            root,
            budget,
            negotiated: true,
            ..Default::default()
        };
        state.begin_frame();
        state
    }

    pub fn force_repaint(&mut self) {
        self.size = None;
    }

    /// The wire ID for a hyperlink identity, allocating one when the identity has none. When
    /// all IDs are taken, an ID no client cell shows and no row of this frame has emitted
    /// (`used`) is retargeted; with none free the cell is sent without a link. New and
    /// retargeted IDs are fresh: the frame carries their entries.
    fn link_id(
        &mut self,
        identity: &crate::panes::LinkIdentity<'_>,
        used: &[bool; MAX_LINK_ID as usize + 1],
    ) -> u8 {
        if let Some(index) = self.links.iter().position(|key| key.matches(identity)) {
            return (index + 1) as u8;
        }
        let key = LinkKey {
            id: identity.id.map(str::to_owned),
            uri: identity.uri.to_owned(),
        };
        let index = if self.links.len() < MAX_LINK_ID as usize {
            self.links.push(key);
            self.links.len() - 1
        } else {
            let Some(index) = (0..self.links.len()).find(|index| !used[index + 1]) else {
                return LINK_NONE;
            };
            self.links[index] = key;
            index
        };
        let id = (index + 1) as u8;
        if !self.fresh_links.contains(&id) {
            self.fresh_links.push(id);
        }
        id
    }

    /// Whether the client must acknowledge a frame before it is sent another. Never true with
    /// nothing outstanding, so one frame of any size can always go.
    pub fn window_is_full(&self) -> bool {
        self.unacked_frames.len() >= MAX_UNACKED_FRAMES
            || self.unacked_frame_bytes() >= self.window_bytes.0
    }

    pub(super) fn unacked_frame_bytes(&self) -> usize {
        self.unacked_frames.iter().map(|frame| frame.len).sum()
    }

    /// The time a frame is sent or acknowledged at.
    fn now(&self) -> Instant {
        #[cfg(any(test, feature = "native-update-test-support"))]
        if let Some(now) = self.test_now {
            return now;
        }
        Instant::now()
    }

    /// Send and acknowledge frames at `now` until the next call, so a test decides how long an
    /// ACK took. Set it before the first frame and only move it forward.
    #[cfg(any(test, feature = "native-update-test-support"))]
    #[doc(hidden)]
    pub fn set_test_now(&mut self, now: Instant) {
        self.test_now = Some(now);
    }

    fn record_frame(&mut self, len: usize) {
        if self.unacked_frames.len() == MAX_UNACKED_FRAMES {
            self.unacked_frames.pop_front();
        }
        self.unacked_frames.push_back(UnackedFrame {
            seq: self.seq,
            len,
            outstanding: self.unacked_frame_bytes() + len,
            sent: self.now(),
            media: self.frame_media_left < self.frame_allowance(),
        });
    }

    fn chunked(&self) -> bool {
        self.agreement.media & caps::CHUNKED != 0
    }

    /// Keep only what the client can hold through `high`: frames above it never reach the
    /// client. Started transfers keep their leases until ACK(`high`) or removal, because
    /// the client may hold a partial assembly; unstarted ones are dropped at once.
    pub fn retain_prefix(&mut self, high: u64) {
        self.grid = Default::default();
        self.seq = self.seq.min(high);
        let media = std::mem::take(&mut self.media);
        self.media = media
            .into_iter()
            .filter_map(|(seq, retained)| match retained {
                Retained::File(_) if seq > high => None,
                Retained::Lease(lease) if seq > high => Some((high, Retained::Lease(lease))),
                retained => Some((seq, retained)),
            })
            .collect();
        for transfer in std::mem::take(&mut self.transfers) {
            if transfer.wire_id.is_some() {
                self.media.push((high, Retained::Lease(transfer.lease)));
            }
        }
        self.unacked_chunks.retain(|(seq, _)| *seq <= high);
        self.unacked_frames.retain(|frame| frame.seq <= high);
        self.chunk_frame = None;
        self.deferred_panes.clear();
        self.released_unretained = false;
        self.skipped = None;
        self.shown.forget_all();
    }

    /// The viewer's retained-media budget. Chunked transfer buffers and assembled images
    /// reserve from it under the same deferral rule as staged files.
    pub fn media_budget(&self) -> Option<&MediaBudget> {
        self.budget.as_ref()
    }

    pub fn media_usage(&self) -> MediaUsage {
        self.budget
            .as_ref()
            .map(MediaBudget::usage)
            .unwrap_or_default()
    }

    /// Start a new frame's media allowance.
    fn begin_frame(&mut self) {
        self.frame_media_left = self.frame_allowance();
    }

    /// The media bytes one frame may carry. Only a viewer that receives chunked media and has
    /// no shared root adapts to its link. One with a shared root keeps the constant even if a
    /// file write fails: a smaller allowance would also move its small inline images to files.
    fn frame_allowance(&self) -> usize {
        self.frame_media
            .unwrap_or(if self.chunked() && self.root.is_none() {
                self.media_bytes.0
            } else {
                PORTABLE_FRAME_MEDIA_BYTES
            })
    }

    /// Un-ACKed chunk bytes outside the chunk window's frame, which whole transfers sent
    /// past a closed window may raise to one frame allowance. With the window's own frame,
    /// at most two allowances of chunk bytes wait in the writer queue.
    fn unacked_whole_bytes(&self) -> usize {
        self.unacked_chunks
            .iter()
            .filter(|(seq, _)| Some(*seq) != self.chunk_frame)
            .map(|(_, len)| len)
            .sum()
    }

    /// Reserve `len` bytes, or report the refusal once per overload episode and return
    /// how the image is withheld.
    fn reserve(
        &mut self,
        len: usize,
        shared_file: bool,
    ) -> std::result::Result<MediaLease, Staging> {
        let budget = self.budget.get_or_insert_with(MediaBudget::viewer);
        let reservation = if shared_file {
            budget.try_reserve(len)
        } else {
            budget.try_reserve_transfer(len)
        };
        match reservation {
            Ok(lease) => {
                if budget.usage().entries == 1 {
                    // Nothing else is retained, so the budget had drained.
                    self.overloaded = false;
                }
                Ok(lease)
            },
            Err(refusal) => {
                if !self.overloaded {
                    self.overloaded = true;
                    let action = match refusal {
                        Refusal::TooLarge => "dropping",
                        Refusal::Entries | Refusal::Bytes => "deferring",
                    };
                    log::warn!(
                        "native viewer media budget {refusal}: {action} a {len} byte image (retained {:?} of {:?})",
                        budget.usage(),
                        budget.limit()
                    );
                }
                Err(match refusal {
                    Refusal::TooLarge => Staging::Dropped,
                    Refusal::Entries | Refusal::Bytes => Staging::Deferred,
                })
            },
        }
    }

    /// Stage a shared file, or return `None` when this viewer has no shared root or the
    /// write failed.
    fn stage_file(&mut self, rgba: &[u8]) -> Option<Staging> {
        let root = self.root.clone()?;
        if self.agreement.features & caps::SHARED_PARTS != 0 && rgba.len() <= MAX_SHARED_IMAGE_BYTES
        {
            let workers =
                parallel::workers(rgba.len(), 8 * 1024 * 1024).min(caps::MAX_SHARED_PARTS);
            if workers > 1 {
                let parts: Vec<_> = rgba.chunks(rgba.len().div_ceil(workers)).collect();
                if let Some(files) = self.stage_files(&parts, 1, workers) {
                    let mut paths = Vec::new();
                    for file in files {
                        if !paths.is_empty() {
                            paths.push(0);
                        }
                        paths.extend_from_slice(file.path().as_os_str().as_encoded_bytes());
                        self.media.push((self.seq, Retained::File(file)));
                    }
                    return Some(Staging::SharedParts(paths));
                }
            }
        }
        let lease = match self.reserve(rgba.len(), true) {
            Ok(lease) => lease,
            Err(staging) => return Some(staging),
        };
        // A failed write is an environment fault, not overload.
        let file = root
            .write_image(rgba, lease)
            .context("stage shared native image")
            .to_log()
            .ok()?;
        Some(Staging::Shared(self.retain_file(file)))
    }

    fn retain_file(&mut self, file: MediaFile) -> std::path::PathBuf {
        let path = file.path();
        self.media.push((self.seq, Retained::File(file)));
        path
    }

    /// Stage independent tiles concurrently. Include small edge tiles when the whole
    /// frame fits so they need no copies through the frame encoder and IPC queue.
    fn stage_tiles(
        &mut self,
        store: &KittyImageStore,
        keys: impl Iterator<Item = HostImageKey>,
        withheld: &mut HashMap<HostImageKey, Withheld>,
        can_hold_previous: impl FnOnce() -> bool,
    ) -> Option<VecDeque<StagedTile>> {
        self.root.as_ref()?;
        let budget = self.budget.as_ref()?;
        if !self.transfers.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        let mut jobs = Vec::new();
        let mut total = 0;
        for key @ (id, variant) in keys {
            if !seen.insert(key) {
                continue;
            }
            let (width, height, rgba) = store.raster_for_output(
                id,
                variant,
                self.agreement.features & caps::IMAGE_UPSCALING != 0,
            )?;
            total += rgba.len();
            jobs.push((
                StagedTile {
                    key,
                    width,
                    height,
                    byte_len: rgba.len() as u32,
                    path: Vec::new(),
                },
                rgba,
            ));
        }
        if jobs.len() < 2 || total <= 4 * 1024 * 1024 {
            return None;
        }
        let workers = parallel::workers(total, 4 * 1024 * 1024).min(jobs.len());
        // Bound both file size and image count. A frame with more tiles than
        // slots otherwise spends every ACK on the first tiles, starving the rest.
        let mut per_file = 1;
        if self.agreement.features & caps::SHARED_PARTS != 0 {
            let largest = jobs.iter().map(|(_, pixels)| pixels.len()).max()?;
            per_file = jobs
                .len()
                .div_ceil(workers)
                .min(caps::MAX_IMAGES_PER_FILE)
                .min(MAX_SHARED_IMAGE_BYTES / largest.max(1))
                .max(1);
        }
        let entries = jobs.len().div_ceil(per_file);
        let limit = budget.limit();
        let usage = budget.usage();
        if entries > limit.entries || total > limit.bytes {
            // A batch too large for an empty budget must still make progress in order.
            per_file = 1;
            jobs.retain(|(_, rgba)| rgba.len() >= SHARED_MEDIA_MIN_BYTES);
        } else if (entries + usage.entries > limit.entries || total + usage.bytes > limit.bytes)
            && self.media.iter().any(|(seq, _)| *seq < self.seq)
            && can_hold_previous()
        {
            // Give the previous frame a chance to release enough space for a
            // complete replacement. On its retry, even a partial batch can go.
            withheld.extend(
                jobs.into_iter()
                    .map(|(tile, _)| (tile.key, Withheld::Deferred)),
            );
            return None;
        }
        let (mut staged, pixels): (VecDeque<_>, Vec<_>) = jobs.into_iter().unzip();
        let files = self.stage_files(&pixels, per_file, workers)?;
        // First occurrences follow the placement loop's order. Reused images
        // are already resident and contribute no bytes to a shared file.
        for (tile, file) in staged.iter_mut().step_by(per_file).zip(files) {
            tile.path = self.retain_file(file).into_os_string().into_encoded_bytes();
        }
        Some(staged)
    }

    /// Reserve every file before starting work. On refusal or a failed write, drop
    /// the batch and let the ordinary path handle fallback and diagnostics.
    fn stage_files(
        &mut self,
        pixels: &[&[u8]],
        per_file: usize,
        workers: usize,
    ) -> Option<Vec<MediaFile>> {
        let groups = pixels.chunks(per_file);
        let workers = workers.min(groups.len());
        if workers < 2 && per_file == 1 {
            return None;
        }
        let root = self.root.as_ref()?;
        let budget = self.budget.as_ref()?;
        let drained = budget.usage().entries == 0;
        let leases = groups
            .clone()
            .map(|group| budget.try_reserve(group.iter().map(|bytes| bytes.len()).sum()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        let mut files: Vec<_> = (0..groups.len()).map(|_| None).collect();
        parallel::for_each(
            groups.zip(leases).zip(&mut files),
            workers,
            |((group, lease), result)| {
                *result = root
                    .write_images(group, lease)
                    .context("stage native image part")
                    .ok();
            },
        );
        let files = files.into_iter().collect::<Option<Vec<_>>>()?;
        if drained {
            self.overloaded = false;
        }
        Some(files)
    }

    /// Choose how this frame carries `rgba`, and keep a large image available until the
    /// recipient consumes it. A chunked image becomes a pending transfer for `image.key`.
    pub fn stage_image(&mut self, image: TransferImage, rgba: &[u8]) -> Staging {
        if !self.chunked() {
            if self.budget.is_none() || rgba.len() < SHARED_MEDIA_MIN_BYTES {
                return Staging::Inline;
            }
            // Without chunking, a failed write keeps the inline fallback.
            return self.stage_file(rgba).unwrap_or(Staging::Inline);
        }
        if rgba.len() < SHARED_MEDIA_MIN_BYTES
            && rgba.len() <= self.frame_share(self.transfers.len(), rgba.len())
        {
            self.frame_media_left -= rgba.len();
            return Staging::Inline;
        }
        if let Some(staging) = self.stage_file(rgba) {
            return staging;
        }
        let lease = match self.reserve(rgba.len(), false) {
            Ok(lease) => lease,
            Err(staging) => return staging,
        };
        self.transfers.push(PendingTransfer {
            key: image.key,
            raster_revision: image.raster_revision,
            width: image.width,
            height: image.height,
            wire_id: None,
            rgba: rgba.to_vec(),
            sent: 0,
            lease,
            due: false,
            waiting: BTreeSet::new(),
            snapshot: None,
        });
        Staging::Transfer
    }

    fn has_transfer(&self, key: &HostImageKey) -> bool {
        self.transfers.iter().any(|transfer| &transfer.key == key)
    }

    /// Record a placement that waits for the transfer of `key`.
    fn wait_for_transfer(&mut self, key: &HostImageKey, pane: PaneId, chunk: KittyImageChunk) {
        if let Some(transfer) = self.transfers.iter_mut().find(|t| &t.key == key) {
            transfer.waiting.insert((pane, chunk.placement_uid));
            transfer.snapshot = Some((pane, chunk));
        }
    }

    /// Whether this frame may continue transfers, or start ones that span frames.
    fn chunk_window_is_open(&self) -> bool {
        self.chunk_frame
            .is_none_or(|frame| frame <= self.acknowledged || frame == self.seq)
    }

    /// How much of an image's `len` unsent bytes this frame may carry, given that the
    /// due transfers before `index` have waited longer. Panes are visited in a fixed order, so
    /// without this an image redrawn in an early pane could take every frame's allowance from
    /// one that waits in a later pane. An image goes ahead of older ones only if all of it
    /// fits while half of the allowance stays for them; otherwise it gets what they leave.
    fn frame_share(&self, index: usize, len: usize) -> usize {
        // Behind a closed window the older ones send nothing. A viewer with a shared root has
        // transfers only when its files cannot be written, and keeps the order of its panes.
        let older = if self.chunk_window_is_open() && self.root.is_none() {
            self.transfers[..index]
                .iter()
                .filter(|transfer| transfer.due)
                .map(|transfer| transfer.rgba.len() - transfer.sent)
                .sum()
        } else {
            0
        };
        let kept = older.min(self.frame_allowance() / 2);
        if len <= self.frame_media_left.saturating_sub(kept) {
            len
        } else {
            len.min(self.frame_media_left.saturating_sub(older))
        }
    }

    /// Emit as much of the transfer for `key` as the chunk window and this frame's
    /// allowance permit. Returns the completed image when this frame carried its last byte.
    fn advance_transfer(
        &mut self,
        key: &HostImageKey,
        out: &mut Vec<GraphicsRecord>,
    ) -> Option<Completed> {
        let index = self.transfers.iter().position(|t| &t.key == key)?;
        self.transfers[index].due = false;
        let window_open = self.chunk_window_is_open();
        // An unstarted transfer that fits what remains of this frame's allowance starts
        // and completes here without waiting for the window, while un-ACKed whole
        // transfers stay within one more allowance. A replacement then arrives in the
        // frame that deletes the image it replaces, instead of leaving the position blank
        // for a round trip. Past that allowance it waits for the window's ACK, so a viewer
        // that falls behind its tab's other recipients cannot fill its writer queue.
        let transfer = &self.transfers[index];
        let len = transfer.rgba.len();
        let whole = transfer.sent == 0
            && len <= self.frame_media_left
            && self.unacked_whole_bytes() + len <= self.frame_allowance();
        if !window_open && !whole {
            return None;
        }
        let transfer = &self.transfers[index];
        let len = self.frame_share(index, transfer.rgba.len() - transfer.sent);
        if len == 0 {
            // The ACK of this frame retries the waiting placements.
            self.chunk_frame = Some(self.seq);
            return None;
        }
        let next_id = self.last_transfer_id + 1;
        let transfer = &mut self.transfers[index];
        let wire_id = *transfer.wire_id.get_or_insert(next_id);
        if wire_id == next_id {
            self.last_transfer_id = next_id;
        }
        let total = transfer.rgba.len();
        out.push(GraphicsRecord::TransferChunk {
            transfer_id: wire_id,
            total: total as u32,
            offset: transfer.sent as u32,
            data: transfer.rgba[transfer.sent..transfer.sent + len].to_vec(),
        });
        transfer.sent += len;
        self.frame_media_left -= len;
        match self.unacked_chunks.last_mut() {
            Some((seq, bytes)) if *seq == self.seq => *bytes += len,
            _ => self.unacked_chunks.push((self.seq, len)),
        }
        if window_open {
            // A whole transfer sent past a closed window leaves the window as it was.
            self.chunk_frame = Some(self.seq);
        }
        if transfer.sent < total {
            return None;
        }
        // The client now holds the whole image; only its lease remains until ACK.
        let transfer = self.transfers.remove(index);
        self.media.push((self.seq, Retained::Lease(transfer.lease)));
        Some(Completed {
            raster_revision: transfer.raster_revision,
            wire_id,
            width: transfer.width,
            height: transfer.height,
            total: total as u32,
        })
    }

    /// Abandon one transfer. An unstarted one leaves nothing on the wire and is dropped
    /// with its lease. A started one is cancelled unless this frame clears, which discards
    /// it at the client, and its lease waits for this frame's ACK.
    fn abandon(&mut self, transfer: PendingTransfer, cleared: bool, out: &mut Vec<GraphicsRecord>) {
        let Some(transfer_id) = transfer.wire_id else {
            // The lease drops here, so no ACK will report its release; the next one must
            // still retry images this lease deferred.
            self.released_unretained = true;
            return;
        };
        if !cleared {
            out.push(GraphicsRecord::TransferCancel { transfer_id });
        }
        self.media.push((self.seq, Retained::Lease(transfer.lease)));
    }

    fn abandon_where(
        &mut self,
        cleared: bool,
        out: &mut Vec<GraphicsRecord>,
        mut abandoned: impl FnMut(&PendingTransfer) -> bool,
    ) {
        let (gone, kept) = std::mem::take(&mut self.transfers)
            .into_iter()
            .partition::<Vec<_>, _>(|transfer| abandoned(transfer));
        self.transfers = kept;
        for transfer in gone {
            self.abandon(transfer, cleared, out);
        }
    }

    /// Abandon every pending transfer on a frame that clears the client's images, or
    /// when this viewer no longer shows Kitty graphics. Runs whether or not the frame
    /// flattens Kitty placements.
    pub(super) fn prune_frame_transfers(
        &mut self,
        cleared: bool,
        kitty: bool,
        out: &mut Vec<GraphicsRecord>,
    ) {
        if cleared || !kitty {
            self.abandon_where(cleared, out, |_| true);
        }
    }

    /// Route an accepted ACK to the owner's active or retired stream. Returns the panes to
    /// re-render when it released media that an active stream's deferred images need.
    pub fn acknowledge_recipient(
        active: &mut HashMap<ClientId, Self>,
        retired: &mut HashMap<ClientId, Self>,
        owner: ClientId,
        seq: u64,
    ) -> BTreeSet<PaneId> {
        if let Some(state) = active.get_mut(&owner) {
            return state.acknowledge_frames(seq).unwrap_or_default();
        } else if let Some(state) = retired.get_mut(&owner) {
            state.acknowledge(seq);
        }
        BTreeSet::new()
    }

    /// Release media consumed through `seq`. Duplicate, stale and future ACKs release
    /// nothing. Returns whether any media was released or the chunk window opened.
    pub fn acknowledge(&mut self, seq: u64) -> bool {
        self.acknowledge_frames(seq).is_some()
    }

    /// End the deferral for both direct and routed ACKs. Return the panes
    /// to retry, or None if neither media nor the chunk window was released.
    fn acknowledge_frames(&mut self, seq: u64) -> Option<BTreeSet<PaneId>> {
        if seq > self.seq {
            return None;
        }
        let previous = self.acknowledged;
        self.acknowledged = self.acknowledged.max(seq);
        let opened = !self.transfers.is_empty()
            && self
                .chunk_frame
                .is_some_and(|frame| previous < frame && frame <= self.acknowledged);
        self.unacked_chunks
            .retain(|(frame, _)| *frame > self.acknowledged);
        let covered = self
            .unacked_frames
            .partition_point(|frame| frame.seq <= self.acknowledged);
        let now = self.now();
        let covered: Vec<UnackedFrame> = self.unacked_frames.drain(..covered).collect();
        if let Some(newest) = covered.last() {
            let elapsed = now.saturating_duration_since(newest.sent);
            self.window_bytes = WindowBytes::acknowledged(newest.outstanding, elapsed);
        }
        if let Some(newest) = covered.iter().rfind(|frame| frame.media) {
            let elapsed = now.saturating_duration_since(newest.sent);
            self.media_bytes.acknowledged(newest.outstanding, elapsed);
        }
        // Files and completed transfers are appended in frame order. Freeing a
        // large group of temporary files can take as long as staging it. Join
        // before retrying deferred panes so the entire budget is available.
        let count = self
            .media
            .partition_point(|(frame, _)| *frame <= self.acknowledged);
        let released = std::mem::take(&mut self.released_unretained) || count != 0;
        let expired = self.media.drain(..count);
        if count > 1 {
            let bytes = expired
                .as_slice()
                .iter()
                .map(|(_, entry)| match entry {
                    Retained::File(file) => file.image_bytes(),
                    Retained::Lease(_) => 0,
                })
                .sum();
            parallel::for_each(
                expired,
                parallel::workers(bytes, 8 * 1024 * 1024).min(count),
                drop,
            );
        }
        if !released && !opened {
            return None;
        }
        let mut panes = std::mem::take(&mut self.deferred_panes);
        if opened {
            panes.extend(
                self.transfers
                    .iter()
                    .flat_map(|transfer| transfer.waiting.iter().map(|(pane, _)| *pane)),
            );
        }
        Some(panes)
    }
}

impl Output {
    /// Set the next frame's geometry. Each entry in `scroll` identifies the corresponding
    /// pane for image clipping, even when its scrollback state is `None`.
    pub fn set_native_geometry(
        &mut self,
        client: ClientId,
        geometry: GeometryRecord,
        scroll: Vec<NativePaneScroll>,
    ) {
        self.native_geometry.insert(client, geometry);
        self.native_scroll.insert(client, scroll);
    }

    /// Record a screen overlay (toast, menu, palette, modal) that paints `rect` for `client`.
    /// Call in paint order, from the layout that produced the overlay's chunks, in the same
    /// tab coordinates as the panes. Native clients that negotiated geometry receive these
    /// after the panes as `PANE_POPUP` rects whose insets are zero, so an overlay's border
    /// belongs to the overlay rather than to the pane beneath it. ANSI output ignores them.
    pub fn add_native_popup(&mut self, client: ClientId, rect: CellRect, focused: bool) {
        if rect.is_empty() {
            return;
        }
        let clamp = |value: usize| value.min(u16::MAX as usize) as u16;
        self.native_popups
            .entry(client)
            .or_default()
            .push(PaneRect {
                x: clamp(rect.x),
                y: clamp(rect.y),
                cols: clamp(rect.cols),
                rows: clamp(rect.rows),
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
                flags: PANE_POPUP | if focused { PANE_FOCUSED } else { 0 },
            });
    }

    /// Whether `serialize_native` will emit a frame for this native client, even if
    /// its character chunks are empty.
    pub fn has_native_frame(&self, client: ClientId) -> bool {
        self.client_character_chunks.contains_key(&client)
    }

    /// Drain just native clients, leaving the ordinary ANSI clients for `serialize`.
    pub fn serialize_native(
        &mut self,
        clients: &mut HashMap<ClientId, NativeRenderState>,
        sizes: &HashMap<ClientId, Size>,
        presentations: &HashMap<ClientId, Presentation>,
    ) -> HashMap<ClientId, Vec<u8>> {
        let mut frames = HashMap::new();
        for (client, state) in clients {
            let Some(chunks) = self.client_character_chunks.remove(client) else {
                // Nothing of this pass reaches the client, so nothing of it is compared later.
                self.native_popups.remove(client);
                self.overlay_kitty_tags.remove(client);
                self.pane_local.remove(client);
                continue;
            };
            let size = sizes.get(client).copied().unwrap_or(DEFAULT_CLIENT_SIZE);
            let kitty = self.sends_kitty(*client, state);
            let grids = state.agreement.features & caps::PANE_GRIDS != 0;
            let presentation = presentations.get(client).copied();
            let (dx, dy) = presentation.map_or((0, 0), Presentation::offset);
            state.seq += 1;
            state.begin_frame();
            let mut builder = FrameBuilder::new(
                size.cols.min(u16::MAX as usize) as u16,
                size.rows.min(u16::MAX as usize) as u16,
                state.seq,
            );
            let mut cleared = self.clients_with_cleared_host_display.remove(client)
                || state.size != Some(size)
                || state.presentation != presentation;
            if cleared {
                // Full repaints reset the receiver's cells and hyperlink table together, so
                // every ID this frame references is fresh and the frame carries the complete
                // mapping.
                state.links.clear();
            }
            state.fresh_links.clear();
            builder.set_full_repaint(cleared);
            builder.set_clear(cleared);
            state.size = Some(size);
            state.presentation = presentation;
            let skipped = state.skipped.take();
            let recovers = skipped.is_some();
            if skipped.is_some_and(|skipped| skipped.bell) {
                builder.sideband_mut().push(7);
            }
            for instructions in [
                self.pre_vte_instructions.remove(client),
                self.post_vte_instructions.get(client).cloned(),
            ] {
                for instruction in instructions.into_iter().flatten() {
                    let mut parser = vte::Parser::new();
                    let mut control = CursorControl {
                        cursor: &mut state.cursor,
                        clear: false,
                    };
                    parser.advance(&mut control, instruction.as_bytes());
                    if control.clear {
                        cleared = true;
                        builder.set_clear(true);
                    }
                    builder
                        .sideband_mut()
                        .extend_from_slice(instruction.as_bytes());
                }
            }
            if cleared {
                state.viewport_links = vec![LINK_NONE; size.cols * size.rows];
                state.shown.reset(size);
            }
            // The clear decision is final: a frame that clears is a baseline and never shifts.
            let shifts = if cleared || state.agreement.features & caps::SHIFTS == 0 {
                Vec::new()
            } else {
                accepted_row_shifts(
                    &chunks,
                    (builder.cols() as usize, builder.rows() as usize),
                    (dx, dy),
                    |shift| {
                        self.static_overlay_covers(
                            *client,
                            CellRect {
                                x: shift.x,
                                y: shift.top,
                                cols: shift.width,
                                rows: shift.height,
                            },
                        )
                    },
                )
            };
            if !shifts.is_empty() {
                let entries: Vec<ShiftEntry> = shifts
                    .iter()
                    .map(|shift| ShiftEntry {
                        x: (shift.x + dx) as u16,
                        y: (shift.top + dy) as u16,
                        cols: shift.width as u16,
                        rows: shift.height as u16,
                        lines: shift.lines as u16,
                    })
                    .collect();
                // The client moves each cell's link ID with it; so does the shadow, before
                // written cells are released, so a moved ID stays pinned.
                for entry in &entries {
                    entry.apply_links(&mut state.viewport_links, size.cols);
                    state.shown.shift(entry);
                }
                builder.push_shifts(&ShiftRecord { entries });
            }
            let layouts: Vec<Option<NativeLayout<'_>>> = chunks
                .iter()
                .map(|chunk| {
                    let moved = chunk
                        .row_shift
                        .is_some_and(|shift| shift.moved && shifts.contains(&shift.rect()));
                    (!moved && chunk.x + dx < size.cols && chunk.y + dy < size.rows)
                        .then(|| native_layout(chunk, size.cols, dx))
                })
                .collect();
            // Release every overwritten cell before assigning IDs, including cells later
            // in this frame. The spans are exactly the cells emission writes below.
            for (chunk, layout) in chunks.iter().zip(&layouts) {
                let Some(layout) = layout else { continue };
                for (column, width) in layout.spans() {
                    let start = (chunk.y + dy) * size.cols + column + dx;
                    state.viewport_links[start..start + width].fill(LINK_NONE);
                }
            }
            // Pane grids keep their own cells, which can lie outside the frame. Their links stay
            // pinned like the frame's, except where this pass overwrites them.
            let local = self.pane_local.remove(client);
            if grids {
                state.grid.begin(local.as_ref(), cleared);
            }
            let local_content = local.map(|local| local.contents).unwrap_or_default();
            let local_layouts: Vec<_> = local_content
                .iter()
                .map(PaneLocalContent::layouts)
                .collect();
            let mut pane_cells = std::mem::take(&mut state.grid.panes);
            for (content, layouts) in local_content.iter().zip(&local_layouts) {
                if let Some(grid) = pane_cells.get_mut(&content.pane) {
                    grid.erase(content, layouts);
                }
            }
            let mut used_links = [false; MAX_LINK_ID as usize + 1];
            let shown = pane_cells.values().flat_map(|grid| grid.links());
            for id in state.viewport_links.iter().copied().chain(shown) {
                used_links[id as usize] = true;
            }
            if cleared && let Some(presentation) = presentation {
                paint_native_margins(&mut builder, presentation);
            }
            let handler = self
                .client_link_handlers
                .get(client)
                .map(|handler| handler.borrow());
            let mut encoder = CellEncoder::new(
                handler.as_deref(),
                state.agreement.features & caps::LINKS != 0,
            );
            let mut clusters = ClusterInterner::default();
            let mut encoded = Vec::with_capacity(chunks.len());
            for (chunk, layout) in chunks.iter().zip(&layouts) {
                let Some(layout) = layout else { continue };
                let cells = encoder.encode(
                    chunk,
                    layout,
                    &mut |text| clusters.intern(text),
                    &mut |identity| {
                        let id = state.link_id(identity, &used_links);
                        // Pin IDs used by any emitted row until the next frame, even if a
                        // later overlapping chunk replaces that row's cells.
                        used_links[id as usize] = true;
                        id
                    },
                );
                let start = (chunk.y + dy) * size.cols + chunk.x + dx;
                for (shown, cell) in state.viewport_links[start..].iter_mut().zip(&cells) {
                    *shown = cell.link;
                }
                encoded.push(EncodedRow {
                    x: chunk.x + dx,
                    y: chunk.y + dy,
                    cells,
                });
            }
            let clusters = clusters.take();
            for (content, layouts) in local_content.iter().zip(&local_layouts) {
                let Some(mut grid) = pane_cells.remove(&content.pane) else {
                    continue;
                };
                grid.write(content, layouts, &mut encoder, &mut |identity| {
                    let id = state.link_id(identity, &used_links);
                    used_links[id as usize] = true;
                    id
                });
                pane_cells.insert(content.pane, grid);
            }
            state.grid.panes = pane_cells;
            builder.push_links(&LinkRecord {
                entries: state
                    .fresh_links
                    .iter()
                    .map(|id| LinkEntry {
                        id: *id,
                        uri: state.links[*id as usize - 1].uri.clone(),
                    })
                    .collect(),
            });
            let popups = self.native_popups.remove(client).unwrap_or_default();
            // Images are cut under the popups this client sees, in tab coordinates.
            let popup_rects: Vec<CellRect> = popups
                .iter()
                .map(|popup| CellRect {
                    x: popup.x.into(),
                    y: popup.y.into(),
                    cols: popup.cols.into(),
                    rows: popup.rows.into(),
                })
                .collect();
            let cell_size = *self.character_cell_size.borrow();
            // Chunks have tab-relative anchors until the presentation offset is applied.
            // Test the anchor here, leaving the pixel cut at the grid edge to the viewer.
            let (cols, rows) = native_clip(size, presentation);
            let anchor_visible =
                |x: usize, y: usize| x < usize::from(cols) && y < usize::from(rows);
            // A client without tab geometry this frame keeps the absent-geometry meaning, so
            // popups alone never stand in for the scene.
            let mut has_geometry = false;
            let mut content_changed = false;
            if let Some(geometry) = self
                .native_geometry
                .remove(client)
                .filter(|_| state.agreement.features & caps::GEOMETRY != 0)
            {
                // Scroll hints index the panes, which come before the popups.
                let pane_count = geometry.panes.len();
                let scroll = self.native_scroll.remove(client).unwrap_or_default();
                state.grid.source(&geometry, &scroll, size, presentation);
                has_geometry = grids;
                let content: Vec<_> = geometry
                    .panes
                    .iter()
                    .zip(&scroll)
                    .map(|(rect, pane)| {
                        (
                            pane.pane,
                            CellRect {
                                x: rect.content_x().into(),
                                y: rect.content_y().into(),
                                cols: rect.content_cols().into(),
                                rows: rect.content_rows().into(),
                            },
                        )
                    })
                    .collect();
                content_changed = content != state.pane_content;
                state.pane_content = content;
                let mut wire_geometry = GeometryRecord::default();
                let mut visible_scroll = Vec::new();
                let mut associations = Vec::new();
                let mut headers = Vec::new();
                let panes = geometry.panes.into_iter().chain(popups);
                for (index, rect) in place_geometry(panes, (cols, rows), (dx, dy)) {
                    if let Some(pane_scroll) = scroll.get(index) {
                        visible_scroll.push(*pane_scroll);
                        if state.agreement.features & caps::PANE_HEADERS != 0
                            && pane_scroll.header_rows > 0
                            && let Ok(pane) = u16::try_from(wire_geometry.panes.len())
                        {
                            headers.push(pane);
                        }
                        if state.agreement.features & caps::PANE_ASSOCIATIONS != 0
                            && scroll.len() == pane_count
                            && rect.selectable()
                            && !rect.popup()
                            && let Some(supervisor) = pane_scroll.supervisor
                            && let PaneId::Terminal(terminal) = pane_scroll.pane
                            && let Ok(pane) = u16::try_from(wire_geometry.panes.len())
                        {
                            associations.push(PaneAssociation {
                                pane,
                                terminal,
                                supervisor,
                            });
                        }
                    }
                    wire_geometry.panes.push(rect);
                }
                if grids {
                    state.grid.visible = visible_scroll
                        .iter()
                        .map(|scroll| (scroll.pane, scroll.header_rows))
                        .collect();
                }
                builder.push_geometry(&wire_geometry);
                builder.push_pane_associations(&associations);
                builder.push_pane_headers(&headers);
                if scroll.len() == pane_count {
                    // Hints index the geometry, so they mean nothing to a client whose geometry
                    // (popups included, as the reader compares it) just changed or whose cells
                    // were reset.
                    let suppressed = cleared
                        || content_changed
                        || state.agreement.features & caps::SCROLL == 0
                        || state.last_geometry.as_ref() != Some(&wire_geometry);
                    let record = scroll_hints(
                        &mut state.scroll_offsets,
                        &wire_geometry.panes,
                        &visible_scroll,
                        suppressed,
                    );
                    if !record.is_empty() {
                        builder.push_scroll(&record);
                    }
                }
                state.last_geometry = Some(wire_geometry);
            } else if cleared {
                state.last_geometry = None;
                content_changed = !state.pane_content.is_empty();
                state.pane_content.clear();
            }
            let mut cursor = state.cursor;
            cursor.x = cursor.x.saturating_add(dx.min(u16::MAX as usize) as u16);
            cursor.y = cursor.y.saturating_add(dy.min(u16::MAX as usize) as u16);
            // A recipient smaller than its tab cannot show a cursor past its grid, as with a
            // cropped watcher. Only the frame hides it: the state keeps the position and
            // shape, so the next frame inside the grid shows the cursor again.
            if usize::from(cursor.x) >= size.cols || usize::from(cursor.y) >= size.rows {
                cursor.visible = false;
            }
            builder.set_cursor(cursor);
            self.post_vte_instructions.remove(client);
            if content_changed {
                // The client drops the Sixels whose pane is gone and cuts the others anew.
                state.shown.forget_with_sixels();
            }
            let mut sixel_panes = HashSet::new();
            let mut sixels = Vec::new();
            // Sixel already has cropped slices, occluded by floating panes, at this stage. The
            // popups cut them here; a Sixel the frame does not re-send is cut by the client
            // under the popup's written cells.
            if let Some(groups) = self.sixel_chunks.remove(client)
                && state.agreement.features & caps::SIXEL != 0
                && let Some(cell) = cell_size
            {
                let popups = FloatingPanesStack::occluding(popup_rects.iter().copied());
                let mut visible = Vec::new();
                for PaneSixels { pane, chunks } in groups {
                    let Some((_, bounds)) = state.pane_content.iter().find(|(id, _)| *id == pane)
                    else {
                        continue;
                    };
                    let chunks = popups.visible_sixel_image_chunks(chunks, None, &cell);
                    if !chunks.is_empty() {
                        sixel_panes.insert(pane);
                    }
                    visible.extend(
                        chunks
                            .into_iter()
                            .filter_map(|chunk| clip_sixel(chunk, *bounds, cell))
                            .filter(|chunk| anchor_visible(chunk.cell_x, chunk.cell_y)),
                    );
                }
                let store = self.sixel_image_store.borrow();
                sixels = without_repeats(visible, |chunk| chunk.sixel_image_id)
                    .into_iter()
                    .filter_map(|chunk| {
                        // A slice of whole cells can reach past its image, where it draws nothing.
                        let image = store.image_size(chunk.sixel_image_id)?;
                        let SizeInPixels { width, height } = sixel_crop_size(&chunk, image)?;
                        let chunk = SixelImageChunk {
                            sixel_image_pixel_width: width,
                            sixel_image_pixel_height: height,
                            ..chunk
                        };
                        Some((chunk, store.revision(chunk.sixel_image_id), cell))
                    })
                    .collect();
            }
            // A repaint after withheld frames is composed whole. What the client already shows is
            // left out, or on a slow link each repaint would fill the window again, and the
            // smallest change meanwhile would need another.
            let repaint = (recovers && !cleared).then(|| {
                let mut repaint = Repaint::new(&encoded, &clusters, size);
                for (chunk, revision, cell) in &sixels {
                    repaint.draw_sixel(chunk, *revision, *cell, (dx, dy));
                }
                repaint
            });
            if let Some(repaint) = &repaint {
                let mut entries = Vec::new();
                for (_, bounds) in &state.pane_content {
                    let rect = CellRect {
                        x: bounds.x + dx,
                        y: bounds.y + dy,
                        ..*bounds
                    };
                    repaint.forget_changed_sixels(&mut state.shown, rect);
                    if shifts.is_empty()
                        && state.agreement.features & caps::SHIFTS != 0
                        && let Some(shift) = repaint.find_shift(&encoded, &state.shown, rect)
                    {
                        // The repaint writes a link ID to every cell this moves, so the link
                        // shadow already has them.
                        state.shown.shift(&shift);
                        entries.push(shift);
                    }
                }
                builder.push_shifts(&ShiftRecord { entries });
            }
            for (index, mut row) in encoded.into_iter().enumerate() {
                if repaint
                    .as_ref()
                    .is_some_and(|repaint| !repaint.needs(index, &row, &state.shown))
                {
                    continue;
                }
                state.shown.write(&row, &clusters);
                for cell in &mut row.cells {
                    if let Some(id) = cell.cluster_id() {
                        // Interns what `clusters` holds, in the same order, so it always fits.
                        cell.ch = clusters
                            .get(id)
                            .and_then(|text| builder.cluster(text))
                            .unwrap_or(' ' as u32);
                    }
                }
                builder.push_row(row.y as u16, row.x as u16, &row.cells);
            }
            for (chunk, revision, cell) in sixels {
                let parts = match &repaint {
                    Some(repaint) => {
                        repaint.missing_sixel_rows(&state.shown, &chunk, cell, (dx, dy))
                    },
                    None => vec![chunk],
                };
                let mut store = self.sixel_image_store.borrow_mut();
                for part in parts {
                    state.shown.draw_sixel(&part, revision, cell, (dx, dy));
                    if let Some(record) = sixel_record(&mut store, part, (dx, dy)) {
                        builder.extend_graphics(&[record]);
                    }
                }
            }
            let mut chunks_by_pane: HashMap<PaneId, Vec<KittyImageChunk>> = self
                .client_kitty_chunks
                .remove(client)
                .unwrap_or_default()
                .into_iter()
                .map(|(pane, chunks)| (pane, without_repeats(chunks, |chunk| chunk.placement_uid)))
                .collect();
            let mut rendered_panes = self
                .client_rendered_kitty_panes
                .remove(client)
                .unwrap_or_default();
            let overlay_tags = self.overlay_kitty_tags.remove(client).unwrap_or_default();
            let updated_placements = self
                .client_updated_kitty_placements
                .remove(client)
                .unwrap_or_default();
            let visible = self.client_kitty_visible_panes.remove(client);
            let mut records = Vec::new();
            // The frame's clear is final here, and the client discards incomplete transfers
            // on exactly the frames whose header clears.
            state.prune_frame_transfers(cleared, kitty, &mut records);
            if kitty {
                state.cut_kitty_under_popups(
                    PopupCut {
                        chunks_by_pane: &mut chunks_by_pane,
                        rendered_panes: &mut rendered_panes,
                        visible_panes: visible.as_ref(),
                        popups: &popup_rects,
                        overlay_tags: &overlay_tags,
                        cell_size,
                        cleared,
                        content_changed,
                    },
                    &self.kitty_image_store.borrow(),
                );
                for chunks in chunks_by_pane.values_mut() {
                    chunks.retain(|chunk| anchor_visible(chunk.cell_x, chunk.cell_y));
                }
            } else {
                state.retained_kitty.clear();
                state.last_popups = popup_rects;
            }
            if kitty {
                flatten_kitty_frame(
                    KittyFrameInput {
                        chunks_by_pane,
                        rendered_panes,
                        updated_placements,
                        visible_panes: visible.as_ref(),
                        kitty_image_store: &mut self.kitty_image_store.borrow_mut(),
                        host_state: self
                            .kitty_host_state
                            .borrow_mut()
                            .entry(*client)
                            .or_default(),
                        host_display_cleared: cleared,
                    },
                    &mut records,
                    state,
                )
                .context("flatten native graphics")
                .non_fatal();
            }
            for record in &mut records {
                if let GraphicsRecord::Placement { cell_x, cell_y, .. } = record {
                    *cell_x = cell_x.saturating_add(dx as u32);
                    *cell_y = cell_y.saturating_add(dy as u32);
                }
            }
            builder.extend_graphics(&records);
            if let Some(count) = state.input_ack.take_due() {
                builder.push_input_ack(count);
            }
            let mut frame = builder.finish();
            if grids {
                let image_panes = &mut sixel_panes;
                image_panes.extend(
                    state
                        .retained_kitty
                        .iter()
                        .filter(|(_, retained)| !retained.chunks.is_empty())
                        .map(|(pane, _)| *pane),
                );
                state.grid.write(
                    &mut frame,
                    state.last_geometry.as_ref().filter(|_| has_geometry),
                    state.seq,
                    image_panes,
                    &self.changeable_panes.remove(client).unwrap_or_default(),
                    self.tab_groups_shown.remove(client),
                    self.pane_grid_inputs
                        .get(client)
                        .map_or(&HashSet::new(), |inputs| &inputs.bars),
                );
            }
            if state.agreement.features & caps::NAVIGATION != 0
                && let Some(source) = &state.navigation
            {
                state.grid.append_navigation(source, &mut frame);
            }
            if state.agreement.features & caps::QUIC_ZSTD != 0 {
                yinz_runtime::render_compression::encode(&mut frame);
            }
            state.record_frame(frame.len());
            frames.insert(*client, frame);
        }
        frames
    }
}

impl Output {
    /// Whether this native client takes Kitty images.
    fn sends_kitty(&self, client: ClientId, state: &NativeRenderState) -> bool {
        state.agreement.features & caps::KITTY != 0
            && self
                .kitty_host_capabilities
                .borrow()
                .get(&client)
                .copied()
                .unwrap_or(true)
    }
}

/// The panes and popups a client's frame lists, each with its index in `panes`: clipped to the
/// `clip` columns and rows its window shows, and moved by the presentation offset.
fn place_geometry(
    panes: impl Iterator<Item = PaneRect>,
    (cols, rows): (u16, u16),
    (dx, dy): (usize, usize),
) -> impl Iterator<Item = (usize, PaneRect)> {
    panes.enumerate().filter_map(move |(index, pane)| {
        let mut rect = pane.clip_to(cols, rows)?;
        rect.x += dx as u16;
        rect.y += dy as u16;
        Some((index, rect))
    })
}

/// Whether the store still holds the raster a client was sent, in the variant it was sent as.
fn raster_is_current(store: &KittyImageStore, key: &HostImageKey, raster_revision: u64) -> bool {
    store.raster_revision(key.0) == Some(raster_revision)
        && key
            .1
            .is_none_or(|variant| store.has_scaled_variant(key.0, variant))
}

/// A chunk's (row, first column, end column) in chunk space.
type RowSpan = (usize, usize, usize);

/// Moves the IDs in a row-major link shadow the way `ShiftEntry::apply` moves the cells.
pub(super) trait ShiftLinks {
    fn apply_links(&self, shadow: &mut [u8], cols: usize);
}

impl ShiftLinks for ShiftEntry {
    fn apply_links(&self, shadow: &mut [u8], cols: usize) {
        if cols == 0 || !self.fits(cols, shadow.len() / cols) {
            return;
        }
        let (x, y) = (self.x as usize, self.y as usize);
        let (width, height, lines) = (self.cols as usize, self.rows as usize, self.lines as usize);
        for row in y..y + height {
            let target = row * cols + x;
            if row + lines < y + height {
                let source = (row + lines) * cols + x;
                shadow.copy_within(source..source + width, target);
            } else {
                shadow[target..target + width].fill(LINK_NONE);
            }
        }
    }
}

/// The row shifts this recipient can apply, as chunk-space rectangles (`moved` cleared). A
/// shift is kept only when its rectangle, moved by the presentation offset, fits the recipient
/// grid of `cols` x `rows`; when for every one of its rows the chunks that carry it cover its
/// whole width, so nothing cut into it (a floating or overlay pane, a translucent layer); and
/// when `covered` reports no static overlay over it. Overlay rectangles and shift rectangles
/// are both compared in session coordinates, before the offset.
fn accepted_row_shifts(
    chunks: &[CharacterChunk],
    (cols, rows): (usize, usize),
    (dx, dy): (usize, usize),
    covered: impl Fn(&RowShift) -> bool,
) -> Vec<RowShift> {
    let mut candidates: Vec<(RowShift, Vec<RowSpan>)> = Vec::new();
    for chunk in chunks {
        let Some(shift) = chunk.row_shift.map(|shift| shift.rect()) else {
            continue;
        };
        let span = (chunk.y, chunk.x, chunk.x + chunk.width());
        match candidates.iter_mut().find(|(rect, _)| *rect == shift) {
            Some((_, spans)) => spans.push(span),
            None => candidates.push((shift, vec![span])),
        }
    }
    let mut accepted: Vec<RowShift> = Vec::new();
    for (shift, mut spans) in candidates {
        let fits = shift.width > 0
            && shift.lines > 0
            && shift.lines < shift.height
            && shift.x + dx + shift.width <= cols
            && shift.top + dy + shift.height <= rows;
        if !fits || covered(&shift) || !spans_cover(&shift, &mut spans) {
            continue;
        }
        let overlaps = |other: &RowShift| {
            other.x < shift.x + shift.width
                && shift.x < other.x + other.width
                && other.top < shift.top + shift.height
                && shift.top < other.top + other.height
        };
        // Overlapping shifts would depend on their order; neither is needed for correctness.
        if accepted.iter().any(overlaps) {
            continue;
        }
        accepted.push(shift);
    }
    accepted
}

/// Whether the (row, start, end) spans cover every column of every row of the shift.
fn spans_cover(shift: &RowShift, spans: &mut [RowSpan]) -> bool {
    spans.sort_unstable();
    let mut spans = spans.iter().peekable();
    for row in shift.top..shift.top + shift.height {
        let mut reach = shift.x;
        while spans.next_if(|(y, _, _)| *y < row).is_some() {}
        while let Some(&(_, start, end)) = spans.next_if(|(y, _, _)| *y == row) {
            if start > reach {
                return false;
            }
            reach = reach.max(end);
        }
        if reach < shift.x + shift.width {
            return false;
        }
    }
    true
}

// Gutters use explicit cells because native clients do not interpret ANSI erases.
fn paint_native_margins(builder: &mut FrameBuilder, presentation: Presentation) {
    let (dx, dy) = presentation.offset();
    let bg = match presentation.background {
        PaletteColor::Rgb((r, g, b)) => WireColor::Rgb(r, g, b),
        PaletteColor::EightBit(n) => WireColor::Indexed(n),
    }
    .pack();
    let cell = WireCell {
        ch: ' ' as u32,
        bg,
        ..WireCell::default()
    };
    for y in 0..presentation.terminal.rows {
        let spans = if y < dy || y >= dy + presentation.content.rows {
            [(0, presentation.terminal.cols), (0, 0)]
        } else {
            [
                (0, dx),
                (
                    dx + presentation.content.cols,
                    presentation
                        .terminal
                        .cols
                        .saturating_sub(dx + presentation.content.cols),
                ),
            ]
        };
        for (x, width) in spans {
            if width > 0 {
                builder.push_row(y as u16, x as u16, &vec![cell; width]);
            }
        }
    }
}

struct CursorControl<'a> {
    cursor: &'a mut CursorState,
    clear: bool,
}
impl vte::Perform for CursorControl<'_> {
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        let args: Vec<u16> = params.iter().map(|p| p[0]).collect();
        match (action, intermediates) {
            ('H' | 'f', []) => {
                self.cursor.y = args.first().copied().unwrap_or(1).max(1) - 1;
                self.cursor.x = args.get(1).copied().unwrap_or(1).max(1) - 1;
            },
            ('h', [b'?']) if args.contains(&25) => self.cursor.visible = true,
            ('l', [b'?']) if args.contains(&25) => self.cursor.visible = false,
            ('J', []) if args.first() == Some(&2) => self.clear = true,
            ('q', [b' ']) => {
                let style = args.first().copied().unwrap_or(0);
                self.cursor.shape = match style {
                    0 => CURSOR_SHAPE_DEFAULT,
                    3 | 4 => CURSOR_SHAPE_UNDERLINE,
                    5 | 6 => CURSOR_SHAPE_BEAM,
                    _ => CURSOR_SHAPE_BLOCK,
                } | if style % 2 == 1 { CURSOR_BLINKING } else { 0 };
            },
            _ => {},
        }
    }
}

fn wire_color(code: Option<AnsiCode>) -> u32 {
    match code {
        Some(AnsiCode::NamedColor(named)) => WireColor::Named(named_color_index(named)).pack(),
        Some(AnsiCode::ColorIndex(index)) => WireColor::Indexed(index).pack(),
        Some(AnsiCode::RgbCode((r, g, b))) => WireColor::Rgb(r, g, b).pack(),
        _ => WireColor::Default.pack(),
    }
}

fn named_color_index(named: NamedColor) -> u8 {
    match named {
        NamedColor::Black => 0,
        NamedColor::Red => 1,
        NamedColor::Green => 2,
        NamedColor::Yellow => 3,
        NamedColor::Blue => 4,
        NamedColor::Magenta => 5,
        NamedColor::Cyan => 6,
        NamedColor::White => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
    }
}

fn substitute_changed_color(
    code: Option<AnsiCode>,
    changed_colors: Option<&[Option<AnsiCode>; 256]>,
) -> Option<AnsiCode> {
    match (code, changed_colors) {
        (Some(AnsiCode::ColorIndex(index)), Some(changed_colors)) => {
            changed_colors[index as usize].or(code)
        },
        (Some(AnsiCode::NamedColor(named)), Some(changed_colors)) => {
            changed_colors[named_color_index(named) as usize].or(code)
        },
        _ => code,
    }
}

fn wire_attrs(styles: &CharacterStyles, styled_underlines: bool) -> u16 {
    let mut attrs = 0u16;
    for (code, bit) in [
        (styles.bold, ATTR_BOLD),
        (styles.dim, ATTR_DIM),
        (styles.italic, ATTR_ITALIC),
        (styles.reverse, ATTR_REVERSE),
        (styles.hidden, ATTR_HIDDEN),
        (styles.strike, ATTR_STRIKE),
        (styles.slow_blink, ATTR_SLOW_BLINK),
        (styles.fast_blink, ATTR_FAST_BLINK),
    ] {
        if matches!(code, Some(AnsiCode::On)) {
            attrs |= bit;
        }
    }
    let underline = match styles.underline {
        Some(AnsiCode::Underline(None)) => UNDERLINE_STRAIGHT,
        Some(AnsiCode::Underline(Some(styled))) if styled_underlines => match styled {
            AnsiStyledUnderline::Double => UNDERLINE_DOUBLE,
            AnsiStyledUnderline::Undercurl => UNDERLINE_CURLY,
            AnsiStyledUnderline::Underdotted => UNDERLINE_DOTTED,
            AnsiStyledUnderline::Underdashed => UNDERLINE_DASHED,
        },
        Some(AnsiCode::Underline(Some(_))) => UNDERLINE_STRAIGHT,
        _ => UNDERLINE_NONE,
    };
    attrs |= underline << UNDERLINE_SHIFT;
    attrs | styles.button.map_or(0, ButtonCell::attrs)
}

#[inline]
fn wire_style(
    styles: CharacterStyles,
    chunk_changed_colors: Option<&[Option<AnsiCode>; 256]>,
    styled_underlines: bool,
) -> WireCell {
    WireCell {
        fg: wire_color(substitute_changed_color(
            styles.foreground,
            chunk_changed_colors,
        )),
        bg: wire_color(substitute_changed_color(
            styles.background,
            chunk_changed_colors,
        )),
        underline_color: if styled_underlines {
            wire_color(substitute_changed_color(
                styles.underline_color,
                chunk_changed_colors,
            ))
        } else {
            WireColor::Default.pack()
        },
        attrs: wire_attrs(&styles, styled_underlines),
        ..WireCell::BLANK
    }
}

fn flatten_kitty_frame(
    kitty_input: KittyFrameInput,
    out: &mut Vec<GraphicsRecord>,
    state: &mut NativeRenderState,
) -> Result<()> {
    let KittyFrameInput {
        mut chunks_by_pane,
        rendered_panes,
        updated_placements,
        visible_panes,
        kitty_image_store,
        host_state,
        host_display_cleared,
    } = kitty_input;
    // Deletes go before everything else, but which there are is known only at the end.
    let start = out.len();
    if host_display_cleared {
        host_state.live_placements.clear();
        host_state.held.clear();
    }
    // Placements the client shows that this frame takes down, unless one is held for the
    // placement that replaces it.
    let mut outgoing: BTreeMap<KittyChunkKey, HostPlacementRecord> = BTreeMap::new();
    // A full repaint may erase placements without freeing host image data. Retire our old
    // IDs before transmitting replacements. Scan placements once even for a whole grid of tiles.
    host_state.transmitted.retain(|image_key, record| {
        if host_display_cleared
            || !raster_is_current(kitty_image_store, image_key, record.raster_revision)
        {
            host_state.freed.insert(record.host_image_id);
            return false;
        }
        true
    });
    if !host_state.freed.is_empty() {
        outgoing.extend(
            host_state
                .live_placements
                .extract_if(|_, record| host_state.freed.contains(&record.host_image_id)),
        );
    }
    // A slow portable viewer may need many frames even for a formerly inline image.
    // Finish its already budgeted pixels while the same placement is redrawn in place.
    // Keep the original image ID so the next render retires it and stages the latest.
    let portable = state.root.is_none();
    state.abandon_where(false, out, |transfer| {
        if raster_is_current(kitty_image_store, &transfer.key, transfer.raster_revision) {
            return false;
        }
        if !portable
            || transfer.sent == 0
            || transfer.rgba.len() >= SHARED_MEDIA_MIN_BYTES
            || transfer.waiting.len() != 1
            || kitty_image_store.get(transfer.key.0).is_some()
        {
            return true;
        }
        let Some((pane, snapshot)) = transfer.snapshot else {
            return true;
        };
        if !transfer.waiting.contains(&(pane, snapshot.placement_uid))
            || visible_panes.is_some_and(|visible| !visible.contains(&pane))
        {
            return true;
        }
        let Some(chunks) = chunks_by_pane.get_mut(&pane) else {
            return true;
        };
        let mut matching = chunks
            .iter_mut()
            .filter(|chunk| chunk.placement_uid == snapshot.placement_uid);
        let Some(chunk) = matching.next() else {
            return true;
        };
        let mut replacement = *chunk;
        replacement.internal_image_id = snapshot.internal_image_id;
        if matching.next().is_some() || replacement != snapshot {
            return true;
        }
        *chunk = snapshot;
        false
    });
    if let Some(visible_panes) = visible_panes {
        outgoing.extend(
            host_state
                .live_placements
                .extract_if(|key, _| !visible_panes.contains(&key.pane_id)),
        );
    }
    // A releasing ACK takes the pane out of deferred_panes. If its old picture
    // is still held, use whatever space is available on this retry: another
    // pane could keep the budget partly occupied across every ACK.
    let mut retrying = HashSet::new();
    // A placement that renders again is held anew, or by the one that now replaces it.
    outgoing.extend(
        host_state
            .held
            .extract_if(|key, _| {
                rendered_panes.contains(&key.pane_id)
                    || updated_placements.contains(&(key.pane_id, key.placement_uid))
                    || chunks_by_pane.get(&key.pane_id).is_some_and(|chunks| {
                        chunks
                            .iter()
                            .any(|chunk| chunk.placement_uid == key.placement_uid)
                    })
            })
            .map(|(key, held)| {
                if held.deferred.is_some() && !state.deferred_panes.contains(&key.pane_id) {
                    retrying.insert(key.pane_id);
                }
                (key, held.shown)
            }),
    );
    // Overlay placements update independently of their owning pane, even when fully covered.
    let mut rendered: Vec<PaneId> = rendered_panes
        .iter()
        .copied()
        .chain(chunks_by_pane.keys().copied())
        .chain(updated_placements.iter().map(|(pane, _)| *pane))
        .collect();
    rendered.sort_unstable();
    rendered.dedup();
    rendered.sort_by_key(|pane_id| pane_sort_key(*pane_id));
    for transfer in &mut state.transfers {
        transfer.due = transfer.waiting.iter().any(|(pane, uid)| {
            chunks_by_pane
                .get(pane)
                .is_some_and(|chunks| chunks.iter().any(|chunk| chunk.placement_uid == *uid))
        });
    }
    // Images this frame could not carry, and why, so their other placements skip a second
    // attempt but still retry with their pane.
    let mut withheld: HashMap<HostImageKey, Withheld> = HashMap::new();
    // Record only images with a pending transfer. One pane can wait for an
    // image under a different placement id from the one seen last frame.
    let mut referenced: HashSet<(PaneId, HostImageKey)> = HashSet::new();
    for pane_id in rendered {
        // Stable ordering also determines sub-indices when a placement is split by a
        // popup. Keep it in one vector instead of building a tree and a Vec per tile.
        let mut chunks = chunks_by_pane.remove(&pane_id).unwrap_or_default();
        chunks.sort_by_key(|chunk| (chunk.placement_uid, chunk.cell_y, chunk.cell_x));
        outgoing.extend(host_state.live_placements.extract_if(|key, _| {
            if key.pane_id != pane_id
                || !(rendered_panes.contains(&pane_id)
                    || updated_placements.contains(&(pane_id, key.placement_uid)))
            {
                return false;
            }
            let first = chunks.partition_point(|chunk| chunk.placement_uid < key.placement_uid);
            chunks
                .get(first + key.sub_index as usize)
                .is_none_or(|chunk| chunk.placement_uid != key.placement_uid)
        }));
        let mut previous = PreviousPlacements {
            pane: pane_id,
            outgoing: &mut outgoing,
            by_area: None,
        };
        let mut tiles = if chunks.len() > 1 && withheld.is_empty() {
            let missing = chunks
                .iter()
                .filter(|chunk| !host_state.transmitted.contains_key(&host_image_key(chunk)));
            state.stage_tiles(
                kitty_image_store,
                missing.clone().map(host_image_key),
                &mut withheld,
                || !retrying.contains(&pane_id) && previous.can_hold(missing),
            )
        } else {
            None
        };
        let indexed = chunks
            .chunk_by(|a, b| a.placement_uid == b.placement_uid)
            .flat_map(|group| group.iter().copied().enumerate());
        for (sub_index, chunk) in indexed {
            let key = KittyChunkKey {
                pane_id,
                placement_uid: chunk.placement_uid,
                sub_index: sub_index as u32,
            };
            let image_key @ (_, variant) = host_image_key(&chunk);
            let host_image_id = match host_state.transmitted.get(&image_key) {
                Some(record) => record.host_image_id,
                None => {
                    if let Some(&reason) = withheld.get(&image_key) {
                        match reason {
                            Withheld::Deferred => {
                                state.deferred_panes.insert(pane_id);
                            },
                            Withheld::Waiting => {
                                referenced.insert((pane_id, image_key));
                                state.wait_for_transfer(&image_key, pane_id, chunk)
                            },
                            Withheld::Dropped => {},
                        }
                        previous.withhold(host_state, &key, &chunk, reason);
                        continue;
                    }
                    let mut revision = kitty_image_store.raster_revision(chunk.internal_image_id);
                    let mut carried = None;
                    if let Some(tile) = tiles
                        .as_mut()
                        .and_then(|queue| queue.pop_front_if(|tile| tile.key == image_key))
                    {
                        carried = Some((
                            GraphicsMedium::SharedFile,
                            tile.path,
                            tile.width,
                            tile.height,
                            tile.byte_len,
                        ));
                    } else if !state.has_transfer(&image_key) {
                        if let Some(variant) = variant {
                            kitty_image_store
                                .ensure_scaled_variant(chunk.internal_image_id, variant);
                        }
                        let Some((width, height, rgba)) = kitty_image_store.raster_for_output(
                            chunk.internal_image_id,
                            variant,
                            state.agreement.features & caps::IMAGE_UPSCALING != 0,
                        ) else {
                            continue;
                        };
                        let transfer = TransferImage {
                            key: image_key,
                            raster_revision: revision.context("staged kitty image is missing")?,
                            width,
                            height,
                        };
                        let staging = state.stage_image(transfer, rgba);
                        let (medium, data) = match staging {
                            Staging::Shared(path) => (
                                GraphicsMedium::SharedFile,
                                path.to_string_lossy().into_owned().into_bytes(),
                            ),
                            Staging::SharedParts(paths) => (GraphicsMedium::SharedFile, paths),
                            Staging::Inline => (GraphicsMedium::Inline, rgba.to_vec()),
                            Staging::Transfer => (GraphicsMedium::Transfer, Vec::new()),
                            staging @ (Staging::Deferred | Staging::Dropped) => {
                                // Everything else in the frame proceeds in order; only this
                                // image waits. Nothing is recorded as transmitted, so the
                                // next render of the pane tries again.
                                let reason = if staging == Staging::Deferred {
                                    state.deferred_panes.insert(pane_id);
                                    Withheld::Deferred
                                } else {
                                    Withheld::Dropped
                                };
                                withheld.insert(image_key, reason);
                                previous.withhold(host_state, &key, &chunk, reason);
                                continue;
                            },
                        };
                        if medium != GraphicsMedium::Transfer {
                            carried = Some((medium, data, width, height, rgba.len() as u32));
                        }
                    }
                    let (medium, data, width, height, byte_len) = match carried {
                        Some(carried) => carried,
                        None => match state.advance_transfer(&image_key, out) {
                            // The residency names the transfer right after its last chunk.
                            Some(done) => {
                                if revision.is_none() {
                                    // Retry the coalesced update when this lease is released.
                                    state.deferred_panes.insert(pane_id);
                                }
                                revision = Some(done.raster_revision);
                                (
                                    GraphicsMedium::Transfer,
                                    done.wire_id.to_le_bytes().to_vec(),
                                    done.width,
                                    done.height,
                                    done.total,
                                )
                            },
                            None => {
                                // Like a deferral, without a warning: the ACK that opens the
                                // chunk window renders this pane again.
                                referenced.insert((pane_id, image_key));
                                state.wait_for_transfer(&image_key, pane_id, chunk);
                                let reason = Withheld::Waiting;
                                withheld.insert(image_key, reason);
                                previous.withhold(host_state, &key, &chunk, reason);
                                continue;
                            },
                        },
                    };
                    let host_image_id = host_state.next_host_image_id;
                    host_state.next_host_image_id += 1;
                    out.push(GraphicsRecord::Residency {
                        id: host_image_id as u64,
                        width,
                        height,
                        format: GRAPHICS_FORMAT_RGBA8,
                        medium,
                        byte_len,
                        data,
                    });
                    if let Some(variant) = variant
                        && (width as usize, height as usize) != variant.size
                    {
                        out.push(GraphicsRecord::DisplaySize {
                            id: host_image_id as u64,
                            width: variant.size.0 as u32,
                            height: variant.size.1 as u32,
                        });
                    }
                    host_state.transmitted.insert(
                        image_key,
                        HostImageRecord {
                            host_image_id,
                            raster_revision: revision
                                .context("transmitted kitty image is missing")?,
                        },
                    );
                    host_image_id
                },
            };
            let existing = host_state.live_placements.get(&key).map(|record| {
                (
                    record.host_placement_id,
                    record.geometry,
                    record.host_image_id,
                )
            });
            let host_placement_id = match existing {
                Some((_, geometry, existing_host_image_id))
                    if geometry == chunk && existing_host_image_id == host_image_id =>
                {
                    continue;
                },
                Some((host_placement_id, _, existing_host_image_id)) => {
                    if existing_host_image_id != host_image_id {
                        out.push(GraphicsRecord::DeletePlacement {
                            image_id: existing_host_image_id as u64,
                            placement_id: host_placement_id as u64,
                        });
                    }
                    host_placement_id
                },
                None => {
                    let host_placement_id = host_state.next_host_placement_id;
                    host_state.next_host_placement_id += 1;
                    host_placement_id
                },
            };
            out.push(GraphicsRecord::Placement {
                image_id: host_image_id as u64,
                placement_id: host_placement_id as u64,
                cell_x: chunk.cell_x as u32,
                cell_y: chunk.cell_y as u32,
                offset_x: chunk.cell_offset_x,
                offset_y: chunk.cell_offset_y,
                source_x: chunk.source_px_x as u32,
                source_y: chunk.source_px_y as u32,
                source_width: chunk.source_px_width as u32,
                source_height: chunk.source_px_height as u32,
                z: chunk.z_index,
            });
            host_state.live_placements.insert(
                key,
                HostPlacementRecord {
                    host_image_id,
                    host_placement_id,
                    image_key,
                    geometry: chunk,
                },
            );
        }
    }
    // A waiting placement is gone when its pane is hidden, or when the pane or placement
    // re-rendered (the stale-placement rule above) without showing the image. A transfer
    // that no placement waits for any longer is abandoned. An overlay update of another
    // placement leaves a pane's waiting placements alone.
    for transfer in &mut state.transfers {
        let image_key = transfer.key;
        transfer.waiting.retain(|&(pane, uid)| {
            let shown = visible_panes.is_none_or(|visible| visible.contains(&pane));
            let rerendered =
                rendered_panes.contains(&pane) || updated_placements.contains(&(pane, uid));
            shown && (!rerendered || referenced.contains(&(pane, image_key)))
        });
    }
    state.abandon_where(false, out, |transfer| transfer.waiting.is_empty());
    // Nothing is held for a placement that no longer waits.
    outgoing.extend(
        host_state
            .held
            .extract_if(|key, held| {
                if let Some(id) = held.deferred {
                    return visible_panes.is_some_and(|visible| !visible.contains(&key.pane_id))
                        || kitty_image_store.raster_revision(id).is_none();
                }
                !state
                    .transfers
                    .iter()
                    .any(|transfer| transfer.waiting.contains(&(key.pane_id, key.placement_uid)))
            })
            .map(|(key, held)| (key, held.shown)),
    );
    let held_images: HashSet<_> = host_state
        .held
        .values()
        .map(|held| held.shown.host_image_id)
        .collect();
    let deleted: BTreeSet<u32> = host_state
        .freed
        .extract_if(.., |id| !held_images.contains(id))
        .collect();
    let deletes: Vec<GraphicsRecord> = deleted
        .iter()
        .map(|id| GraphicsRecord::DeleteImage { id: *id as u64 })
        .chain(
            outgoing
                .values()
                // The client drops an image's placements with it.
                .filter(|record| !deleted.contains(&record.host_image_id))
                .map(|record| GraphicsRecord::DeletePlacement {
                    image_id: record.host_image_id as u64,
                    placement_id: record.host_placement_id as u64,
                }),
        )
        .collect();
    out.splice(start..start, deletes);
    Ok(())
}

type PlacementArea = ((usize, usize), (u32, u32), (usize, usize), i32);

fn placement_area(chunk: &KittyImageChunk) -> PlacementArea {
    (
        (chunk.cell_x, chunk.cell_y),
        (chunk.cell_offset_x, chunk.cell_offset_y),
        (chunk.source_px_width, chunk.source_px_height),
        chunk.z_index,
    )
}

/// Index only a pane that needs to hold pictures. Keep deletes in their original
/// key order, and pick the greatest matching key even as more placements leave.
struct PreviousPlacements<'a> {
    pane: PaneId,
    outgoing: &'a mut BTreeMap<KittyChunkKey, HostPlacementRecord>,
    by_area: Option<HashMap<PlacementArea, AreaPlacements>>,
}

#[derive(Default)]
struct AreaPlacements {
    keys: BinaryHeap<KittyChunkKey>,
    needed: usize,
}

impl PreviousPlacements<'_> {
    fn areas(&mut self) -> &mut HashMap<PlacementArea, AreaPlacements> {
        self.by_area.get_or_insert_with(|| {
            let first = KittyChunkKey {
                pane_id: self.pane,
                placement_uid: 0,
                sub_index: 0,
            };
            let mut areas = HashMap::<_, AreaPlacements>::new();
            for (key, record) in self.outgoing.range(first..) {
                if key.pane_id != self.pane {
                    break;
                }
                areas
                    .entry(placement_area(&record.geometry))
                    .or_default()
                    .keys
                    .push(key.clone());
            }
            areas
        })
    }

    /// Check the batch once, without consuming the matches. A new placement
    /// without its own previous picture must not wait for a complete batch.
    fn can_hold<'a>(&mut self, mut missing: impl Iterator<Item = &'a KittyImageChunk>) -> bool {
        let areas = self.areas();
        missing.all(|chunk| {
            let Some(area) = areas.get_mut(&placement_area(chunk)) else {
                return false;
            };
            area.needed += 1;
            area.needed <= area.keys.len()
        })
    }

    /// Take down any stale geometry at this key. Keep one outgoing picture
    /// in exactly the same place until the replacement can be shown.
    fn withhold(
        &mut self,
        host_state: &mut HostKittyState,
        key: &KittyChunkKey,
        chunk: &KittyImageChunk,
        reason: Withheld,
    ) {
        if let Some(record) = host_state.live_placements.remove(key) {
            if let Some(areas) = &mut self.by_area {
                areas
                    .entry(placement_area(&record.geometry))
                    .or_default()
                    .keys
                    .push(key.clone());
            }
            self.outgoing.insert(key.clone(), record);
        }
        if reason == Withheld::Dropped {
            return;
        }
        let replaced = self
            .areas()
            .get_mut(&placement_area(chunk))
            .and_then(|area| area.keys.pop());
        if let Some(record) = replaced.and_then(|old| self.outgoing.remove(&old)) {
            host_state.held.insert(
                key.clone(),
                HeldPlacement {
                    shown: record,
                    deferred: (reason == Withheld::Deferred).then_some(chunk.internal_image_id),
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "unit/native_media_tests.rs"]
mod tests;

/// Provisional snapshots carry cell text and pane geometry only.
pub fn provisional_agreement() -> caps::Agreement {
    caps::Agreement {
        version: yinz_types::structured_render::WIRE_VERSION.into(),
        features: caps::GEOMETRY,
        media: caps::INLINE,
        proof_response: Vec::new(),
    }
}

pub fn serialize_provisional_snapshot(
    size: Size,
    geometry: GeometryRecord,
    chunks: Vec<CharacterChunk>,
) -> yinz_runtime::errors::prelude::Result<Vec<u8>> {
    use yinz_runtime::errors::prelude::*;
    let client = ClientId::new(0);
    let mut output = Output::default();
    output.client_character_chunks.insert(client, chunks);
    output.set_native_geometry(client, geometry, vec![]);
    let mut state = HashMap::from([(
        client,
        NativeRenderState::negotiated(provisional_agreement(), None, None),
    )]);
    let mut frames = output.serialize_native(
        &mut state,
        &HashMap::from([(client, size)]),
        &HashMap::new(),
    );
    frames
        .remove(&client)
        .context("serialize provisional snapshot")
}
