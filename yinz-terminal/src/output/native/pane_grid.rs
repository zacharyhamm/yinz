use super::*;
use yinz_types::pointer::PointerOffset;
use yinz_types::position::Position;

/// The columns and rows of tab space a native client's window shows.
pub fn native_clip(size: Size, presentation: Option<Presentation>) -> (u16, u16) {
    let (dx, dy) = presentation.map_or((0, 0), Presentation::offset);
    let shown = |cells: usize, offset| cells.min(u16::MAX.into()).saturating_sub(offset) as u16;
    (shown(size.cols, dx), shown(size.rows, dy))
}

/// What decides the size of each pane's own grid for one native client in one frame.
#[derive(Clone, Debug, Default)]
pub struct PaneGridInputs {
    pub metrics: PaneMetrics,
    /// See [`native_clip`].
    pub clip: (u16, u16),
    /// The text size of each pane this client shows with other text than normal, where policy
    /// allows it.
    pub scales: HashMap<PaneId, TextScale>,
    /// The builtin tab, status and compact bars, if this client's window places the rows of one
    /// with its own cells itself. Only then can one be compact under a display cutout.
    pub bars: HashSet<PaneId>,
    /// The text size of pane titles, for a window that draws them in cells of their own.
    pub title_scale: Option<TextScale>,
}

/// A pane's title or subtitle in the cells that one native client's window draws titles in.
#[derive(Clone, Debug)]
pub struct PaneTitle {
    /// The pane in the client's geometry that the title is painted with.
    pub pane: PaneId,
    /// The normal cells the title replaces, in tab space.
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    /// How many of its own cells it has.
    pub width: usize,
    /// Those cells, from column and line zero.
    pub chunk: CharacterChunk,
}

impl PaneGridInputs {
    /// The size of a pane's own grid with text of `scale`, when the pane's content starts
    /// `header` rows below its frame.
    /// `None` when the window cuts off any of that content: a grid for the visible part would
    /// be unrelated to the pane, and the window rejects one that does not fit its rect.
    pub fn scaled_size(
        &self,
        scale: TextScale,
        rect: &PaneRect,
        header: usize,
    ) -> Option<(u16, u16)> {
        let header = u8::try_from(header).ok()?;
        let whole = rect.below_header(header)?;
        let shown = rect
            .clip_to(self.clip.0, self.clip.1)?
            .below_header(header)?;
        ((whole.content_cols(), whole.content_rows())
            == (shown.content_cols(), shown.content_rows()))
            .then(|| self.metrics.capacity(&shown, scale))
            .flatten()
    }
}

/// What one frame says about a client's pane grids, taken before z-order clipping.
#[derive(Clone, Debug, Default)]
pub(in crate::output) struct PaneLocalPass {
    /// Every pane with its own grid for this client, whether or not it rendered.
    sizes: HashMap<PaneId, (TextScale, (u16, u16))>,
    pub(super) contents: Vec<PaneLocalContent>,
    cursor: Option<(PaneId, CursorState)>,
    titles: Vec<PaneTitle>,
    title_scale: Option<TextScale>,
}

impl PaneLocalPass {
    pub(in crate::output) fn has_rows(&self) -> bool {
        self.contents
            .iter()
            .any(|content| !content.chunks.is_empty())
    }
}

#[derive(Clone, Debug)]
pub(super) struct PaneLocalContent {
    pub(super) pane: PaneId,
    /// Where the grid's first cell is in the chunks' coordinates.
    origin: (usize, usize),
    size: (u16, u16),
    chunks: Vec<CharacterChunk>,
}

impl PaneLocalContent {
    pub(super) fn layouts(&self) -> Vec<Option<NativeLayout<'_>>> {
        let (x, y) = self.origin;
        let (cols, rows) = (usize::from(self.size.0), usize::from(self.size.1));
        self.chunks
            .iter()
            .map(|chunk| {
                let inside = (x..x + cols).contains(&chunk.x) && (y..y + rows).contains(&chunk.y);
                inside.then(|| native_layout(chunk, x + cols, 0))
            })
            .collect()
    }
}

/// One pane's own cells as this client last received them.
#[derive(Default)]
pub(super) struct RetainedGrid {
    pub(super) scale: TextScale,
    pub(super) size: (u16, u16),
    pub(super) cells: Vec<WireCell>,
    pub(super) clusters: ClusterRecord,
    /// Cells no render has written since the grid was created. A grid is sent only once
    /// it has none.
    pub(super) unwritten: Vec<bool>,
}

impl RetainedGrid {
    fn new(scale: TextScale, size: (u16, u16)) -> Self {
        let cells = usize::from(size.0) * usize::from(size.1);
        Self {
            scale,
            size,
            cells: vec![WireCell::BLANK; cells],
            clusters: ClusterRecord::default(),
            unwritten: vec![true; cells],
        }
    }

    fn complete(&self) -> bool {
        self.unwritten.is_empty()
    }

    pub(super) fn links(&self) -> impl Iterator<Item = u8> + '_ {
        self.cells.iter().map(|cell| cell.link)
    }

    fn row_start(&self, content: &PaneLocalContent, chunk: &CharacterChunk) -> usize {
        (chunk.y - content.origin.1) * usize::from(self.size.0)
    }

    /// Release the links of every cell `content` writes.
    pub(super) fn erase(
        &mut self,
        content: &PaneLocalContent,
        layouts: &[Option<NativeLayout<'_>>],
    ) {
        if content.size != self.size {
            return;
        }
        for (chunk, layout) in content.chunks.iter().zip(layouts) {
            let Some(layout) = layout else { continue };
            let row = self.row_start(content, chunk);
            for (column, width) in layout.spans() {
                let start = row + column - content.origin.0;
                self.cells[start..start + width].fill(WireCell::BLANK);
            }
        }
    }

    pub(super) fn write(
        &mut self,
        content: &PaneLocalContent,
        layouts: &[Option<NativeLayout<'_>>],
        encoder: &mut CellEncoder<'_>,
        link: &mut dyn FnMut(&crate::panes::LinkIdentity<'_>) -> u8,
    ) {
        if content.size != self.size {
            return;
        }
        // Interning again drops the clusters no remaining cell shows.
        let mut interner = ClusterInterner::default();
        for cell in &mut self.cells {
            if let Some(id) = cell.cluster_id() {
                let text = self.clusters.get(id).unwrap_or_default();
                let first = text.chars().next().unwrap_or(' ');
                cell.ch = interner.intern(text).unwrap_or(first as u32);
            }
        }
        for (chunk, layout) in content.chunks.iter().zip(layouts) {
            let Some(layout) = layout else { continue };
            let cells = encoder.encode(chunk, layout, &mut |text| interner.intern(text), link);
            let start = self.row_start(content, chunk) + chunk.x - content.origin.0;
            let end = start + cells.len();
            self.cells[start..end].copy_from_slice(&cells);
            if !self.unwritten.is_empty() {
                self.unwritten[start..end].fill(false);
            }
        }
        self.clusters = interner.take();
        if self.unwritten.iter().all(|unwritten| !unwritten) {
            self.unwritten = Vec::new();
        }
    }
}

#[derive(Default)]
pub(super) struct GridState {
    source: GeometryRecord,
    /// The source geometry's panes with their header rows.
    ids: Vec<(PaneId, u8)>,
    geometry: GeometryRecord,
    /// The panes the wire geometry lists, with their header rows.
    pub(super) visible: Vec<(PaneId, u8)>,
    size: Size,
    presentation: Option<Presentation>,
    metrics: PaneMetrics,
    binding: Option<PaneGrids>,
    /// Whether the last frame said that there are several tab groups.
    pub(super) tab_groups: bool,
    /// The panes' own cells, sizes and cursor as of the last pass, recorded before anything
    /// decides whether that frame can carry them.
    pub(super) panes: HashMap<PaneId, RetainedGrid>,
    cursor: Option<(PaneId, CursorState)>,
    /// The titles as of the last pass, each with the pane it belongs to. Its index in the geometry
    /// is filled in when a frame is written.
    titles: Vec<(PaneId, TitleRow)>,
    title_scale: Option<TextScale>,
    /// What the client shows.
    sent_titles: TitleRows,
    /// Tokens outlive the binding, so a client keeps a selection through a toast.
    tokens: HashMap<PaneId, u64>,
    next_token: u64,
    retry: Option<u64>,
    /// Panes missing from the frame that the pending retry answers.
    missing: BTreeSet<PaneId>,
    /// Panes a retry already asked for since a frame last had everything. A pane that stays
    /// missing never asks again, and does not keep another from asking.
    retried: Option<BTreeSet<PaneId>>,
}
pub struct PaneHit {
    pub target: Option<PaneId>,
    /// A pane with its own grid and the pointer's position in it: the pane under the pointer,
    /// or the one holding the client's gesture. The position can lie outside the grid, past the
    /// last whole cell or wherever a gesture goes.
    pub local: Option<(PaneId, Position)>,
    /// Where in its cell the pointer is: a cell of the pane in `local`, or else of the frame.
    pub offset: Option<PointerOffset>,
}

impl NativeRenderState {
    pub fn revoke_grid(&mut self) {
        self.grid.binding = None;
    }
    pub fn grid_bound(&self) -> bool {
        self.grid.binding.is_some()
    }
    /// The cell measurements this client last echoed, once it has.
    pub fn pane_metrics(&self) -> PaneMetrics {
        self.grid.metrics
    }
    pub fn text_size(&self, pane: PaneId) -> Option<TextScale> {
        self.text_sizes.get(&pane).copied()
    }
    /// The text size this client chose for each pane it made a choice for.
    pub fn text_sizes(&self) -> impl Iterator<Item = (PaneId, TextScale)> + '_ {
        self.text_sizes.iter().map(|(pane, size)| (*pane, *size))
    }
    /// Record this client's choice for a pane, or forget it. Returns whether it changed.
    pub fn set_text_size(&mut self, pane: PaneId, size: Option<TextScale>) -> bool {
        let previous = match size {
            Some(size) => self.text_sizes.insert(pane, size),
            None => self.text_sizes.remove(&pane),
        };
        previous != size
    }
    /// Cells beyond the compact one put a tail on every record that echoes them, so they need the
    /// feature that says the window can read it.
    pub fn accept_metrics(&mut self, m: PaneMetrics, cell: Option<SizeInPixels>) -> bool {
        let s = &mut self.grid;
        if !m.valid()
            || self.agreement.features & caps::PANE_GRIDS == 0
            || m.scaled.beyond_compact() && self.agreement.features & caps::PANE_TEXT_SCALES == 0
            || s.binding.is_none()
            || m.epoch != s.metrics.epoch
            || m.revision <= s.metrics.revision
            || !cell.is_some_and(|c| {
                c.width == usize::from(m.normal.0) && c.height == usize::from(m.normal.1)
            })
        {
            return false;
        }
        s.metrics = m;
        self.force_repaint();
        true
    }
    /// The cells this viewer measured for text of `scale`, while it can negotiate pane grids.
    pub fn cell_density(&self, scale: TextScale) -> Option<CellDensity> {
        (self.agreement.features & caps::PANE_GRIDS != 0)
            .then(|| self.grid.metrics.density(scale))
            .flatten()
    }
    pub fn retry_grid(&mut self, seq: u64) -> bool {
        let s = &mut self.grid;
        if seq <= self.acknowledged && s.retry.is_some_and(|n| n <= seq) {
            s.retry = None;
            let missing = std::mem::take(&mut s.missing);
            s.retried.get_or_insert_default().extend(missing);
            self.force_repaint();
            true
        } else {
            false
        }
    }
    /// `holder` is the pane that holds this client's press, for its motion and release. Its
    /// position is projected onto it wherever the pointer is.
    pub fn pane_hit(
        &self,
        m: PaneMouse,
        holder: Option<PaneId>,
        source: &GeometryRecord,
        scroll: &[NativePaneScroll],
        size: Size,
        presentation: Option<Presentation>,
        cell: Option<SizeInPixels>,
    ) -> Option<PaneHit> {
        let s = &self.grid;
        let grids = s.binding.as_ref()?;
        let x = m.event.position.column();
        let y = usize::try_from(m.event.position.line()).ok()?;
        if self.agreement.features & caps::PANE_GRIDS == 0
            || x >= size.cols
            || y >= size.rows
            || self.size != Some(size)
            || s.size != size
            || s.presentation != presentation
            || !s.has_source(source, scroll)
            || s.metrics != grids.metrics
        {
            return None;
        }
        if cell.is_none() && s.metrics.revision != 0 {
            return None;
        }
        if let Some(c) = cell
            && (usize::from(m.dx) >= c.width
                || usize::from(m.dy) >= c.height
                || s.metrics.revision != 0
                    && (c.width != usize::from(s.metrics.normal.0)
                        || c.height != usize::from(s.metrics.normal.1)))
        {
            return None;
        }
        // Popups follow panes in paint order and take the pointer first. Bind the pane
        // underneath in case the screen surface passes this event through.
        let target = s
            .geometry
            .panes
            .iter()
            .rposition(|r| !r.popup() && r.contains(x as u16, y as u16))
            .and_then(|i| s.visible.get(i))
            .map(|(pane, _)| *pane);
        if !grids.accepts(&s.geometry, m) {
            return None;
        }
        let local = if let Some(holder) = holder {
            s.tokens
                .get(&holder)
                .and_then(|token| grids.project(&s.geometry, m, *token))
                // A position has no negative columns: past the left edge is the first one.
                .map(|(column, line)| (holder, Position::new(line, column.max(0) as u16)))
        } else if let Some(cell) = grids.local(&s.geometry, m) {
            cell.and_then(|(column, line)| Some((target?, Position::new(line.into(), column))))
        } else {
            // Past the last whole cell. The pane takes the event at a position outside its grid.
            let (column, line) = grids.project(&s.geometry, m, m.token)?;
            Some((target?, Position::new(line, column.max(0) as u16)))
        };
        let offset = match &local {
            Some((pane, _)) => s
                .tokens
                .get(pane)
                .and_then(|token| grids.offset(&s.geometry, m, *token)),
            None => cell.and_then(|c| {
                let side = |n: usize| u16::try_from(n).ok();
                PointerOffset::new((m.dx, m.dy), (side(c.width)?, side(c.height)?))
            }),
        };
        Some(PaneHit {
            target,
            local,
            offset,
        })
    }
}
impl GridState {
    pub(super) fn append_navigation(&self, source: &NavigationFrame, frame: &mut Vec<u8>) {
        let Some(grids) = &self.binding else { return };
        let mut snapshot = source.snapshot.clone();
        for ((pane, _), grid) in self.visible.iter().zip(&grids.panes) {
            if grid.token != 0 && source.non_navigation_plugins.contains(pane) {
                snapshot.non_navigation_plugins.push(grid.token);
            }
        }
        for (pane, layout) in &source.bars {
            let Some(index) = self.visible.iter().position(|(id, _)| id == pane) else {
                continue;
            };
            let Some(grid) = grids.panes.get(index) else {
                continue;
            };
            let Some(rect) = self.geometry.panes.get(index) else {
                continue;
            };
            let size = if grid.size == (0, 0) {
                if self.panes.contains_key(pane) {
                    continue;
                }
                (rect.content_cols(), rect.content_rows())
            } else {
                grid.size
            };
            if grid.token != 0 && layout.size == (usize::from(size.0), usize::from(size.1)) {
                snapshot.bars.push((grid.token, layout.hits.clone()));
                snapshot.quic_tooltip |= layout.quic_tooltip;
            }
        }
        snapshot.append(frame);
    }

    pub(super) fn source(
        &mut self,
        g: &GeometryRecord,
        scroll: &[NativePaneScroll],
        size: Size,
        presentation: Option<Presentation>,
    ) {
        if !self.has_source(g, scroll) || self.size != size || self.presentation != presentation {
            self.binding = None;
            self.source = g.clone();
            self.ids = scroll.iter().map(|p| (p.pane, p.header_rows)).collect();
            self.size = size;
            self.presentation = presentation;
            self.tokens
                .retain(|pane, _| self.ids.iter().any(|(id, _)| id == pane));
        }
    }
    /// Whether the last frame was composed for these panes.
    fn has_source(&self, g: &GeometryRecord, scroll: &[NativePaneScroll]) -> bool {
        self.source == *g
            && self
                .ids
                .iter()
                .copied()
                .eq(scroll.iter().map(|p| (p.pane, p.header_rows)))
    }
    /// Whether this pass changes a pane grid without writing any of its rows.
    pub(super) fn differs(&self, pass: &PaneLocalPass) -> bool {
        self.cursor != pass.cursor
            || self.title_scale != pass.title_scale
            || self.titles != encode_titles(&pass.titles)
            || self.panes.len() != pass.sizes.len()
            || pass.sizes.iter().any(|(pane, shape)| {
                self.panes
                    .get(pane)
                    .is_none_or(|grid| (grid.scale, grid.size) != *shape)
            })
    }
    /// Take this pass's sizes and cursor, dropping the cells of every pane that lost its grid
    /// or changed its size. Another text size with as many cells keeps them. `cleared` also resets the client's links, which the cells name.
    pub(super) fn begin(&mut self, pass: Option<&PaneLocalPass>, cleared: bool) {
        if cleared {
            for grid in self.panes.values_mut() {
                *grid = RetainedGrid::new(grid.scale, grid.size);
            }
        }
        // Without a pass the client's tab did not render, and nothing about it changed.
        let Some(pass) = pass else { return };
        self.cursor = pass.cursor;
        self.titles = encode_titles(&pass.titles);
        self.title_scale = pass.title_scale;
        self.panes.retain(|pane, _| pass.sizes.contains_key(pane));
        for (pane, (scale, size)) in &pass.sizes {
            let grid = self.panes.entry(*pane).or_default();
            if grid.size != *size {
                *grid = RetainedGrid::new(*scale, *size);
            }
            grid.scale = *scale;
        }
    }
    /// Ask for a repaint once the client acknowledges `seq`, unless one already failed to
    /// bring back everything that is missing.
    fn arm_retry(&mut self, seq: u64, missing: BTreeSet<PaneId>) {
        if self
            .retried
            .as_ref()
            .is_none_or(|retried| !missing.is_subset(retried))
        {
            self.retry.get_or_insert(seq);
            self.missing.extend(missing);
        }
    }
    pub(super) fn write(
        &mut self,
        frame: &mut Vec<u8>,
        geometry: Option<&GeometryRecord>,
        seq: u64,
        image_panes: &HashSet<PaneId>,
        changeable: &HashSet<PaneId>,
        tab_groups: bool,
        bars: &HashSet<PaneId>,
    ) {
        self.tab_groups = tab_groups;
        let old = self.binding.take();
        let Some(g) = geometry.filter(|g| {
            g.panes.len() <= 4096
                && self.ids.len() == self.source.panes.len()
                && g.panes.len()
                    == self.visible.len() + g.panes.iter().filter(|r| r.popup()).count()
        }) else {
            self.arm_retry(seq, BTreeSet::new());
            return;
        };
        let same = self.geometry == *g && old.is_some();
        self.geometry = g.clone();
        let Ok(view) = decode(frame) else { return };
        let h = view.header();
        let full = h.full_repaint() || h.clear();
        let mut grids = PaneGrids {
            metrics: self.metrics,
            panes: Vec::new(),
        };
        let mut missing = BTreeSet::new();
        let mut cells_left = MAX_GRID_CELLS;
        let mut clusters_left = MAX_CLUSTER_RECORD_LEN;
        // Popups follow the panes, which `visible` lists in the same order.
        for (i, r) in g.panes.iter().enumerate() {
            let Some((pane, header)) = self.visible.get(i).copied().filter(|_| !r.popup()) else {
                grids.panes.push(PaneGrid::default());
                continue;
            };
            let token = *self.tokens.entry(pane).or_insert_with(|| {
                self.next_token += 1;
                self.next_token
            });
            let mut entry = PaneGrid {
                token,
                changeable: changeable.contains(&pane),
                tab_groups,
                ..Default::default()
            };
            if let Some(grid) = self.panes.get(&pane) {
                // The client decodes the frame only if the grid fits the rect it receives.
                let fits = r
                    .below_header(header)
                    .and_then(|r| self.metrics.capacity(&r, grid.scale))
                    == Some(grid.size);
                let clusters = grid.clusters.entries_len();
                if !fits || !grid.complete() {
                    missing.insert(pane);
                } else if !image_panes.contains(&pane)
                    && grid.cells.len() <= cells_left
                    && clusters <= clusters_left
                {
                    cells_left -= grid.cells.len();
                    clusters_left -= clusters;
                    entry = PaneGrid {
                        scale: grid.scale,
                        bar: bars.contains(&pane),
                        header,
                        size: grid.size,
                        cursor: self
                            .cursor
                            .filter(|(owner, _)| *owner == pane)
                            .map(|(_, cursor)| cursor)
                            .filter(|c| c.x < grid.size.0 && c.y < grid.size.1),
                        cells: grid.cells.clone(),
                        clusters: grid.clusters.clone(),
                        ..entry
                    };
                }
            }
            grids.panes.push(entry);
        }
        if !same {
            grids.metrics.epoch = seq;
        }
        self.publish(frame, grids, old.as_ref(), seq, full, missing);
    }

    pub(super) fn publish(
        &mut self,
        frame: &mut Vec<u8>,
        mut grids: PaneGrids,
        old: Option<&PaneGrids>,
        seq: u64,
        full: bool,
        missing: BTreeSet<PaneId>,
    ) {
        if old.is_none_or(|o| {
            o.metrics != grids.metrics
                || o.panes.len() != grids.panes.len()
                || o.panes
                    .iter()
                    .zip(&grids.panes)
                    .any(|(p, q)| !p.same_binding(q))
        }) {
            grids.metrics.epoch = seq;
        }
        let mut delta = grids.clone();
        if !full
            && let Some(base) = old
            && base.metrics == grids.metrics
        {
            for (p, b) in delta.panes.iter_mut().zip(&base.panes) {
                if p == b {
                    *p = p.unchanged();
                }
            }
        }
        if delta.append(frame) {
            if missing.is_empty() {
                self.retry = None;
                self.missing.clear();
                self.retried = None;
            } else {
                self.arm_retry(seq, missing);
            }
        } else {
            self.arm_retry(seq, missing);
            grids.metrics.epoch = seq;
            grids.discard_cells();
            if !grids.append(frame) {
                return;
            }
        }
        self.metrics = grids.metrics;
        self.binding = Some(grids);
        self.publish_titles(frame, full);
    }

    /// Bring the client's titles up to date. One that its window cuts off keeps normal text.
    fn publish_titles(&mut self, frame: &mut Vec<u8>, full: bool) {
        if full {
            self.sent_titles = TitleRows::default();
        }
        let titles = self.title_rows().unwrap_or_default();
        if titles == self.sent_titles || titles.rows.is_empty() && self.sent_titles.rows.is_empty()
        {
            return;
        }
        let mut titles = titles;
        if titles.rows.is_empty() {
            // Only the list is empty: the record still needs cells to name.
            (titles.scale, titles.normal, titles.cell) = (
                self.sent_titles.scale,
                self.sent_titles.normal,
                self.sent_titles.cell,
            );
        }
        if titles.since(&self.sent_titles).append(frame) {
            self.sent_titles = titles;
        }
    }

    fn title_rows(&self) -> Option<TitleRows> {
        let scale = self.title_scale?;
        let density = self.metrics.density(scale)?;
        let (dx, dy) = self.presentation.map_or((0, 0), Presentation::offset);
        let clip = native_clip(self.size, self.presentation);
        let rows = self.titles.iter().filter_map(|(pane, title)| {
            let index = self.visible.iter().position(|(id, _)| id == pane)?;
            let shown = title.y < clip.1 && title.x.checked_add(title.cols)? <= clip.0;
            // The pane can have rendered before the window measured these cells.
            let current = density
                .title_columns(title.cols)
                .is_some_and(|(_, width)| width == title.width);
            (shown && current).then(|| {
                Some(TitleRow {
                    pane: u16::try_from(index).ok()?,
                    x: title.x + u16::try_from(dx).ok()?,
                    y: title.y + u16::try_from(dy).ok()?,
                    ..title.clone()
                })
            })?
        });
        Some(TitleRows {
            scale,
            normal: density.normal,
            cell: density.cell,
            rows: rows.collect(),
        })
    }
}

/// The titles' cells as the wire has them, still in tab space.
fn encode_titles(titles: &[PaneTitle]) -> Vec<(PaneId, TitleRow)> {
    // Titles have no hyperlinks.
    let mut encoder = CellEncoder::new(None, false);
    titles
        .iter()
        .filter_map(|title| {
            let mut clusters = ClusterInterner::default();
            let layout = native_layout(&title.chunk, title.width, 0);
            let mut cells = encoder.encode(
                &title.chunk,
                &layout,
                &mut |text| clusters.intern(text),
                &mut |_| LINK_NONE,
            );
            cells.resize(title.width, WireCell::BLANK);
            let row = TitleRow {
                pane: 0,
                x: u16::try_from(title.x).ok()?,
                y: u16::try_from(title.y).ok()?,
                cols: u16::try_from(title.cols).ok()?,
                width: u16::try_from(title.width).ok()?,
                cells,
                clusters: clusters.take(),
            };
            Some((title.pane, row))
        })
        .collect()
}

impl Output {
    /// Give this output what decides each native client's pane grids. Only an output that
    /// `collect`s hands the grids' own content to `serialize_native`.
    pub fn set_pane_grid_inputs(
        &mut self,
        inputs: HashMap<ClientId, PaneGridInputs>,
        collect: bool,
    ) {
        self.pane_grid_inputs = inputs;
        self.collect_pane_local = collect;
    }
    pub fn pane_grid_inputs(&self) -> &HashMap<ClientId, PaneGridInputs> {
        &self.pane_grid_inputs
    }
    /// The panes with their own grid for `client`, from the pass that renders its tab. Their
    /// text sizes are in the client's inputs.
    pub fn set_pane_grid_sizes(&mut self, client: ClientId, sizes: HashMap<PaneId, (u16, u16)>) {
        if let Some(inputs) = self
            .pane_grid_inputs
            .get(&client)
            .filter(|_| self.collect_pane_local)
        {
            let local = self.pane_local.entry(client).or_default();
            local.title_scale = inputs.title_scale;
            local.sizes = sizes
                .into_iter()
                .filter_map(|(pane, size)| Some((pane, (*inputs.scales.get(&pane)?, size))))
                .collect();
        }
    }
    /// The cells `client`'s window draws pane titles in, when they are not normal ones.
    pub fn title_density(&self, client: ClientId) -> Option<CellDensity> {
        let inputs = self.pane_grid_inputs.get(&client)?;
        inputs.metrics.density(inputs.title_scale?)
    }
    /// A title that `client` shows in this pass, whether or not it changed.
    pub fn add_pane_title(&mut self, client: ClientId, title: PaneTitle) {
        if let Some(local) = self.pane_local.get_mut(&client) {
            // A subtitle can take the place of a blank title.
            local
                .titles
                .retain(|old| (old.pane, old.y) != (title.pane, title.y));
            local.titles.push(title);
        }
    }
    /// Drop the titles of `client` in this pass that `keep` refuses.
    pub fn retain_pane_titles(&mut self, client: ClientId, keep: impl FnMut(&PaneTitle) -> bool) {
        if let Some(local) = self.pane_local.get_mut(&client) {
            local.titles.retain(keep);
        }
    }
    /// Rows a pane rendered at its own grid size, before anything crops or covers them.
    /// `origin` is the pane's content position in the chunks' coordinates.
    pub fn add_pane_local_content(
        &mut self,
        client: ClientId,
        pane: PaneId,
        origin: (usize, usize),
        chunks: Vec<CharacterChunk>,
    ) {
        if chunks.is_empty() {
            return;
        }
        if let Some(local) = self.pane_local.get_mut(&client)
            && let Some((_, size)) = local.sizes.get(&pane).copied()
        {
            local.contents.push(PaneLocalContent {
                pane,
                origin,
                size,
                chunks,
            });
        }
    }
    /// The cursor of the client's focused pane in that pane's own grid. The frame's cursor can
    /// be hidden while this one is not: the client clips it to what it shows of the grid.
    pub fn set_pane_local_cursor(
        &mut self,
        client: ClientId,
        pane: PaneId,
        (x, y): (usize, usize),
        shape_csi: &str,
    ) {
        if self.input_overlay_clients.contains(&client) {
            return;
        }
        let Some(local) = self.pane_local.get_mut(&client) else {
            return;
        };
        let (Ok(x), Ok(y)) = (u16::try_from(x), u16::try_from(y)) else {
            return;
        };
        let mut cursor = CursorState::default();
        vte::Parser::new().advance(
            &mut CursorControl {
                cursor: &mut cursor,
                clear: false,
            },
            shape_csi.as_bytes(),
        );
        local.cursor = Some((
            pane,
            CursorState {
                x,
                y,
                visible: true,
                ..cursor
            },
        ));
    }
    /// Whether this pass moved a pane-local cursor or changed a grid's size for `client`.
    /// Neither has rows, so `is_dirty` cannot see them.
    pub fn pane_grids_differ(&self, client: ClientId, state: &NativeRenderState) -> bool {
        self.pane_local
            .get(&client)
            .is_some_and(|pass| state.grid.differs(pass))
    }
    /// Whether `client`'s panes are no longer the ones its last frame described, as after a
    /// program only turns mouse reporting on or off. That has no rows either, and `pane_hit`
    /// refuses the pointer until a frame brings it. `panes` is asked only for a client that this
    /// pass can send a frame.
    pub fn pane_source_differs(
        &self,
        client: ClientId,
        state: &NativeRenderState,
        panes: impl FnOnce() -> (GeometryRecord, Vec<NativePaneScroll>),
    ) -> bool {
        state.agreement.features & caps::GEOMETRY != 0
            && self.client_character_chunks.contains_key(&client)
            && {
                let (geometry, scroll) = panes();
                !state.grid.has_source(&geometry, &scroll)
            }
    }
    pub fn note_resized_pane_grid(&mut self, client: ClientId) {
        self.resized_pane_grids.insert(client);
    }
    pub fn take_resized_pane_grids(&mut self) -> HashSet<ClientId> {
        std::mem::take(&mut self.resized_pane_grids)
    }
    pub fn set_changeable_panes(&mut self, client: ClientId, panes: HashSet<PaneId>) {
        self.changeable_panes.insert(client, panes);
    }
    /// Tell `client`'s window that there are several tab groups.
    pub fn set_tab_groups_shown(&mut self, client: ClientId) {
        self.tab_groups_shown.insert(client);
    }
    /// Whether `client`'s window was last told otherwise about the tab groups. No row says so if the
    /// tab shows no tab bar. As in `pane_source_differs`, only a client that this pass can send a
    /// frame counts.
    pub fn tab_groups_differ(
        &self,
        client: ClientId,
        state: &NativeRenderState,
        shown: bool,
    ) -> bool {
        state.agreement.features & caps::TALL_TABS != 0
            && self.client_character_chunks.contains_key(&client)
            && state.grid.tab_groups != shown
    }
}
