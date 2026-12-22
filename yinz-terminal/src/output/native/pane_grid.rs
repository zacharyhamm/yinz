use super::*;

#[derive(Default)]
pub(super) struct GridState {
    source: GeometryRecord,
    ids: Vec<PaneId>,
    geometry: GeometryRecord,
    pub(super) visible: Vec<PaneId>,
    size: Size,
    presentation: Option<Presentation>,
    metrics: PaneMetrics,
    binding: Option<PaneGrids>,
    shadow: Vec<WireCell>,
    clusters: ClusterRecord,
    next_token: u64,
    retry: Option<u64>,
    retried: bool,
}
pub struct PaneHit {
    pub target: Option<PaneId>,
    pub local: Option<(u16, u16)>,
}

impl NativeRenderState {
    pub fn revoke_grid(&mut self) {
        self.grid.binding = None;
    }
    pub fn grid_bound(&self) -> bool {
        self.grid.binding.is_some()
    }
    pub fn accept_metrics(&mut self, m: PaneMetrics, cell: Option<SizeInPixels>) -> bool {
        let s = &mut self.grid;
        if !m.valid()
            || self.agreement.features & caps::PANE_GRIDS == 0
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
    /// The cells this viewer measured, while it can negotiate compact panes.
    pub fn compact_density(&self) -> Option<CellDensity> {
        (self.agreement.features & caps::PANE_GRIDS != 0)
            .then(|| self.grid.metrics.density())
            .flatten()
    }
    pub fn retry_grid(&mut self, seq: u64) -> bool {
        let s = &mut self.grid;
        if seq <= self.acknowledged && s.retry.is_some_and(|n| n <= seq) {
            s.retry = None;
            s.retried = true;
            self.force_repaint();
            true
        } else {
            false
        }
    }
    pub fn pane_hit(
        &self,
        m: PaneMouse,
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
            || &s.source != source
            || s.ids.iter().copied().ne(scroll.iter().map(|v| v.pane))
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
        let local = grids.local(&s.geometry, m)?;
        // Popups follow panes in paint order and force outer-only content. Bind the
        // pane underneath in case the screen surface passes this event through.
        let target = s
            .geometry
            .panes
            .iter()
            .rposition(|r| !r.popup() && r.contains(x as u16, y as u16))
            .and_then(|i| s.visible.get(i))
            .copied();
        Some(PaneHit { target, local })
    }
}
impl GridState {
    pub(super) fn source(
        &mut self,
        g: &GeometryRecord,
        scroll: &[NativePaneScroll],
        size: Size,
        presentation: Option<Presentation>,
    ) {
        let ids: Vec<_> = scroll.iter().map(|p| p.pane).collect();
        if self.source != *g
            || self.ids != ids
            || self.size != size
            || self.presentation != presentation
        {
            self.binding = None;
            self.source = g.clone();
            self.ids = ids;
            self.size = size;
            self.presentation = presentation;
        }
    }
    pub(super) fn write(
        &mut self,
        frame: &mut Vec<u8>,
        geometry: Option<&GeometryRecord>,
        seq: u64,
        images: bool,
    ) {
        let old = self.binding.take();
        let Some(g) = geometry.filter(|g| {
            g.panes.len() <= 4096
                && self.ids.len() == self.source.panes.len()
                && g.panes.len()
                    == self.visible.len() + g.panes.iter().filter(|r| r.popup()).count()
        }) else {
            self.shadow.clear();
            self.clusters = ClusterRecord::default();
            if !self.retried {
                self.retry.get_or_insert(seq);
            }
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
        for (i, r) in g.panes.iter().enumerate() {
            let token = if r.popup() {
                0
            } else if same {
                old.as_ref().map_or(0, |o| o.panes[i].token)
            } else {
                self.next_token += 1;
                self.next_token
            };
            grids.panes.push(PaneGrid {
                token,
                ..Default::default()
            });
        }
        // Keep the outer shadow current even while a popup temporarily covers it.
        let composed = self.metrics.revision != 0 && self.compose(&view, &mut grids).is_some();
        let missing_shadow = self.metrics.revision != 0
            && !composed
            && !full
            && usize::from(h.cols) * usize::from(h.rows) <= MAX_GRID_CELLS;
        if !composed {
            self.shadow.clear();
            self.clusters = ClusterRecord::default();
        }
        let local = composed && !images && !g.panes.iter().any(|r| r.popup() || r.floating());
        if !local {
            grids.discard_cells();
        }
        if !same {
            grids.metrics.epoch = seq;
        }
        self.publish(frame, grids, old.as_ref(), seq, full, missing_shadow);
    }

    pub(super) fn publish(
        &mut self,
        frame: &mut Vec<u8>,
        mut grids: PaneGrids,
        old: Option<&PaneGrids>,
        seq: u64,
        full: bool,
        missing_shadow: bool,
    ) {
        if old.is_none_or(|o| {
            o.metrics != grids.metrics
                || o.panes.len() != grids.panes.len()
                || o.panes
                    .iter()
                    .zip(&grids.panes)
                    .any(|(p, q)| p.token != q.token || p.size != q.size || p.compact != q.compact)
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
                    *p = PaneGrid {
                        token: p.token,
                        size: p.size,
                        compact: p.compact,
                        ..Default::default()
                    }
                }
            }
        }
        if delta.append(frame) {
            if !missing_shadow {
                self.retry = None;
                self.retried = false;
            } else if !self.retried {
                self.retry.get_or_insert(seq);
            }
        } else {
            if !self.retried {
                self.retry.get_or_insert(seq);
            }
            grids.metrics.epoch = seq;
            grids.discard_cells();
            if !grids.append(frame) {
                self.shadow.clear();
                return;
            }
        }
        self.metrics = grids.metrics;
        self.binding = Some(grids);
    }
    fn compose(&mut self, view: &FrameView<'_>, grids: &mut PaneGrids) -> Option<()> {
        let h = view.header();
        let (cols, rows) = (usize::from(h.cols), usize::from(h.rows));
        let n = cols.checked_mul(rows)?;
        if n > MAX_GRID_CELLS {
            return None;
        }
        if h.full_repaint() || h.clear() {
            self.shadow = vec![WireCell::BLANK; n];
            self.clusters = ClusterRecord::default()
        }
        if self.shadow.len() != n {
            return None;
        }
        for shift in view.shifts().entries {
            shift.apply(&mut self.shadow, cols, rows)
        }
        let fresh = view.clusters();
        let mut interner = ClusterInterner::default();
        let mut intern = |c: &mut WireCell, t: &ClusterRecord| -> Option<()> {
            if let Some(id) = c.cluster_id() {
                c.ch = interner.intern(t.get(id)?)?
            }
            Some(())
        };
        for c in &mut self.shadow {
            intern(c, &self.clusters)?
        }
        for (row, mut cells) in view.rows() {
            for c in &mut cells {
                intern(c, &fresh)?
            }
            let start = usize::from(row.y) * cols + usize::from(row.x0);
            self.shadow[start..start + cells.len()].copy_from_slice(&cells);
        }
        self.clusters = interner.take();
        let mut left = MAX_GRID_CELLS;
        let mut bytes = MAX_CLUSTER_RECORD_LEN;
        for (p, r) in grids.panes.iter_mut().zip(&self.geometry.panes) {
            let Some(size) = grids.metrics.capacity(r, false) else {
                continue;
            };
            if size != (r.content_cols(), r.content_rows()) {
                continue;
            }
            p.size = size;
            left = left.checked_sub(usize::from(size.0) * usize::from(size.1))?;
            let mut cursor = view.cursor();
            if cursor.visible && r.content_contains(cursor.x, cursor.y) {
                cursor.x -= r.content_x();
                cursor.y -= r.content_y();
                p.cursor = Some(cursor);
            }
            for y in r.content_y()..r.content_y() + size.1 {
                let start = usize::from(y) * cols + usize::from(r.content_x());
                for mut c in self.shadow[start..start + usize::from(size.0)]
                    .iter()
                    .copied()
                {
                    if let Some(id) = c.cluster_id() {
                        c.ch = interner.intern(self.clusters.get(id)?)?
                    }
                    p.cells.push(c);
                }
            }
            p.clusters = interner.take();
            for e in &p.clusters.entries {
                bytes = bytes.checked_sub(e.text.len() + 6)?
            }
        }
        Some(())
    }
}
