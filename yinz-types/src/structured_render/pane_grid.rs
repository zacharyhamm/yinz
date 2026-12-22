use super::*;
use serde::{Deserialize, Serialize};

pub const MAX_GRID_CELLS: usize = 512 * 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Fixed bytes of one entry: token, size, cursor, then flags, cursor visibility, cursor shape,
/// cell presence and header rows.
const ENTRY_LEN: usize = 21;
const ENTRY_COMPACT: u8 = 1;
const ENTRY_CHANGEABLE: u8 = 2;
const ENTRY_BAR: u8 = 4;

/// A native window's text size choice for the pane it has focused. Like a key, it names no
/// pane: the server applies it to that attachment's focused pane when it processes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneTextSize {
    Normal,
    Compact,
    /// Forget the attachment's choice for the pane.
    Reset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMetrics {
    pub epoch: u64,
    pub revision: u64,
    pub normal: (u16, u16),
    pub compact: (u16, u16),
}
/// The cell pair that sizes a compact pane: how many compact cells fill the normal ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellDensity {
    pub normal: (u16, u16),
    pub compact: (u16, u16),
}
impl CellDensity {
    /// Whether both cells are measurable and the compact one is really the smaller.
    fn valid(self) -> bool {
        [self.normal.0, self.normal.1, self.compact.0, self.compact.1]
            .into_iter()
            .all(|v| (1..=4096).contains(&v))
            && self.compact != self.normal
            && self.compact.0 <= self.normal.0
            && self.compact.1 <= self.normal.1
    }
    /// The whole compact cells that fit a rectangle of `cols` by `rows` normal ones. `None`
    /// keeps the rectangle's own size: it is empty, the cells give no gain, or the axis limit
    /// would leave the grid smaller than what is visible.
    pub fn grid_size(self, cols: u16, rows: u16) -> Option<(u16, u16)> {
        if !self.valid() || cols == 0 || rows == 0 {
            return None;
        }
        let size = (
            cells_across(cols, self.normal.0, self.compact.0),
            cells_across(rows, self.normal.1, self.compact.1),
        );
        (size.0 >= cols && size.1 >= rows).then_some(size)
    }
    /// How many of the compact rows that fill `rows` normal ones go in a notch band that holds
    /// the first `band` of these, and how many below it. No compact row can cross the band's
    /// edge, so `None` says that the two parts hold fewer than the whole.
    pub fn band_split(self, rows: u16, band: u16) -> Option<(u16, u16)> {
        if !self.valid() {
            return None;
        }
        let across = |rows| cells_across(rows, self.normal.1, self.compact.1);
        let band = band.min(rows);
        let split = (across(band), across(rows - band));
        (split.0 + split.1 == across(rows)).then_some(split)
    }
    /// The compact columns that the normal columns `start..end` touch.
    pub fn columns(self, start: usize, end: usize) -> (usize, usize) {
        let (normal, compact) = (
            usize::from(self.normal.0),
            usize::from(self.compact.0.max(1)),
        );
        (start * normal / compact, (end * normal).div_ceil(compact))
    }
}
fn cells_across(cells: u16, from: u16, to: u16) -> u16 {
    (u32::from(cells) * u32::from(from) / u32::from(to)).min(4096) as u16
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMouse {
    pub epoch: u64,
    pub revision: u64,
    pub token: u64,
    pub dx: u16,
    pub dy: u16,
    pub event: crate::mouse::MouseEvent,
}
impl PaneRect {
    /// The logical content rect of a pane whose content starts `header` rows below its frame:
    /// a subtitle or tab bar occupies those rows on the base grid. `None` when the header
    /// leaves no content row.
    pub fn below_header(&self, header: u8) -> Option<PaneRect> {
        let rect = PaneRect {
            top: self.top.checked_add(header)?,
            ..*self
        };
        (rect.content_rows() > 0).then_some(rect)
    }
}
impl PaneMetrics {
    pub fn valid(self) -> bool {
        self.epoch != 0
            && self.revision != 0
            && [self.normal.0, self.normal.1, self.compact.0, self.compact.1]
                .into_iter()
                .all(|v| (1..=4096).contains(&v))
    }
    /// The measured cells alone. Epoch and revision change with each binding and must not
    /// resize a pane.
    pub fn density(self) -> Option<CellDensity> {
        let density = CellDensity {
            normal: self.normal,
            compact: self.compact,
        };
        (self.valid() && density.valid()).then_some(density)
    }
    pub fn capacity(self, r: &PaneRect, compact: bool) -> Option<(u16, u16)> {
        let (cols, rows) = (r.content_cols(), r.content_rows());
        if compact {
            return self.density()?.grid_size(cols, rows);
        }
        let size = (cols.min(4096), rows.min(4096));
        (self.valid() && size.0 > 0 && size.1 > 0).then_some(size)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneGrid {
    pub token: u64,
    pub compact: bool,
    /// The attachment can choose this pane's text size. Meaningful without a grid.
    pub changeable: bool,
    /// The compact tab bar. The window spreads its rows over the pane's height and beside a
    /// notch. Sent only to windows that negotiated `COMPACT_TAB_BAR`.
    pub bar: bool,
    /// Rows of the pane's content rect above its grid, drawn on the base grid.
    pub header: u8,
    /// Zero dimensions mean outer routing. Empty cells with dimensions reuse a complete base.
    pub size: (u16, u16),
    pub cursor: Option<CursorState>,
    pub cells: Vec<WireCell>,
    pub clusters: ClusterRecord,
}
impl PaneGrid {
    /// This entry without a grid: input and drawing use the outer frame.
    pub fn token_only(&self) -> Self {
        Self {
            token: self.token,
            changeable: self.changeable,
            ..Default::default()
        }
    }
    /// This entry without its cells and cursor: the receiver keeps the ones it has.
    pub fn unchanged(&self) -> Self {
        Self {
            token: self.token,
            compact: self.compact,
            changeable: self.changeable,
            bar: self.bar,
            header: self.header,
            size: self.size,
            ..Default::default()
        }
    }
    /// Whether both entries describe the same pane, grid geometry and flags.
    pub fn same_binding(&self, other: &Self) -> bool {
        self.unchanged() == other.unchanged()
    }
    pub fn has_grid(&self) -> bool {
        self.size != (0, 0)
    }
    /// The rect this grid is drawn in, or `None` without a grid.
    pub fn rect(&self, r: &PaneRect) -> Option<PaneRect> {
        self.has_grid()
            .then(|| r.below_header(self.header))
            .flatten()
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneGrids {
    pub metrics: PaneMetrics,
    /// Indexed exactly like GeometryRecord, with token zero reserved for popups.
    pub panes: Vec<PaneGrid>,
}
impl PaneGrids {
    pub fn discard_cells(&mut self) {
        for p in &mut self.panes {
            *p = p.token_only();
        }
    }

    pub fn target(&self, g: &GeometryRecord, x: u16, y: u16) -> u64 {
        g.panes
            .iter()
            .rposition(|p| p.contains(x, y))
            .and_then(|i| self.panes.get(i))
            .map_or(0, |p| p.token)
    }
    /// Whether a pointer was measured against these grids and names the pane it is over.
    pub fn accepts(&self, g: &GeometryRecord, m: PaneMouse) -> bool {
        let a = self.metrics;
        let (Ok(x), Ok(y)) = (
            u16::try_from(m.event.position.column()),
            u16::try_from(m.event.position.line()),
        ) else {
            return false;
        };
        m.epoch == a.epoch
            && m.revision == a.revision
            && m.token == self.target(g, x, y)
            && (a.revision == 0 || m.dx < a.normal.0 && m.dy < a.normal.1)
    }
    pub fn local(&self, g: &GeometryRecord, m: PaneMouse) -> Option<Option<(u16, u16)>> {
        if !self.accepts(g, m) {
            return None;
        }
        let x = u16::try_from(m.event.position.column()).ok()?;
        let y = u16::try_from(m.event.position.line()).ok()?;
        if m.token == 0 {
            return Some(None);
        }
        let i = self.panes.iter().position(|p| p.token == m.token)?;
        let r = g.panes.get(i)?;
        let p = &self.panes[i];
        if !p.rect(r).is_some_and(|r| r.content_contains(x, y)) {
            return Some(None);
        }
        let (col, row) = self.project(g, m, m.token)?;
        (col < i32::from(p.size.0) && row < i32::from(p.size.1))
            .then_some(Some((col as u16, row as u16)))
    }
    /// The unclamped logical column and row of a pointer relative to the grid of pane `token`,
    /// wherever the pointer is. A drag held in a pane keeps projecting onto it past its edges;
    /// `local` decides whether a pointer is over the pane at all.
    pub fn project(&self, g: &GeometryRecord, m: PaneMouse, token: u64) -> Option<(i32, i32)> {
        let a = self.metrics;
        if token == 0
            || m.epoch != a.epoch
            || m.revision != a.revision
            || !a.valid()
            || m.dx >= a.normal.0
            || m.dy >= a.normal.1
        {
            return None;
        }
        let i = self.panes.iter().position(|p| p.token == token)?;
        let p = &self.panes[i];
        let r = p.rect(g.panes.get(i)?)?;
        let x = i32::from(u16::try_from(m.event.position.column()).ok()?);
        let y = i32::from(i16::try_from(m.event.position.line()).ok()?);
        let cell = if p.compact { a.compact } else { a.normal };
        let axis = |n: i32, d: u16, w: u16, b: u16| {
            (n * i32::from(w) + i32::from(d)).div_euclid(i32::from(b))
        };
        Some((
            axis(x - i32::from(r.content_x()), m.dx, a.normal.0, cell.0),
            axis(y - i32::from(r.content_y()), m.dy, a.normal.1, cell.1),
        ))
    }
    pub(super) fn fits(&self, g: &GeometryRecord, cols: u16, rows: u16) -> bool {
        self.panes.len() == g.panes.len()
            && self.panes.iter().zip(&g.panes).all(|(p, r)| {
                r.cols > 0
                    && r.rows > 0
                    && r.x.checked_add(r.cols).is_some_and(|v| v <= cols)
                    && r.y.checked_add(r.rows).is_some_and(|v| v <= rows)
                    && (p.token == 0) == r.popup()
                    && (!p.has_grid()
                        || p.token != 0
                            && p.rect(r).and_then(|r| self.metrics.capacity(&r, p.compact))
                                == Some(p.size))
            })
    }
    fn encode(&self, out: &mut Vec<u8>) {
        let a = self.metrics;
        put_u64(out, a.epoch);
        put_u64(out, a.revision);
        for n in [a.normal.0, a.normal.1, a.compact.0, a.compact.1] {
            out.extend(n.to_le_bytes())
        }
        put_u32(out, self.panes.len() as u32);
        for p in &self.panes {
            put_u64(out, p.token);
            let c = p.cursor.unwrap_or_default();
            for n in [p.size.0, p.size.1, c.x, c.y] {
                out.extend(n.to_le_bytes())
            }
            out.extend([
                (p.compact as u8 * ENTRY_COMPACT)
                    | (p.changeable as u8 * ENTRY_CHANGEABLE)
                    | (p.bar as u8 * ENTRY_BAR),
                p.cursor.is_some() as u8,
                c.shape,
                (!p.cells.is_empty()) as u8,
                p.header,
            ]);
            if !p.cells.is_empty() {
                let at = out.len();
                put_u32(out, 0);
                p.clusters.encode_payload(out);
                let len = (out.len() - at - 4) as u32;
                out[at..at + 4].copy_from_slice(&len.to_le_bytes());
                for c in &p.cells {
                    out.extend(c.to_bytes())
                }
            }
        }
    }
    pub(super) fn decode(mut data: &[u8]) -> Option<Self> {
        if data.len() > MAX_BYTES {
            return None;
        }
        let word = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let (h, rest) = data.split_at_checked(28)?;
        data = rest;
        let metrics = PaneMetrics {
            epoch: take_u64(h, 0)?,
            revision: take_u64(h, 8)?,
            normal: (word(h, 16), word(h, 18)),
            compact: (word(h, 20), word(h, 22)),
        };
        if !metrics.valid()
            && (metrics.epoch == 0
                || metrics
                    != (PaneMetrics {
                        epoch: metrics.epoch,
                        ..Default::default()
                    }))
        {
            return None;
        }
        let count = take_u32(h, 24)? as usize;
        if count > 4096 || count * ENTRY_LEN > data.len() {
            return None;
        }
        let mut panes = Vec::with_capacity(count);
        let mut tokens = std::collections::HashSet::new();
        let mut left = MAX_GRID_CELLS;
        let mut cluster_budget = MAX_CLUSTER_RECORD_LEN;
        for _ in 0..count {
            let (h, rest) = data.split_at_checked(ENTRY_LEN)?;
            data = rest;
            let token = take_u64(h, 0)?;
            if token != 0 && !tokens.insert(token)
                || h[16] & !(ENTRY_COMPACT | ENTRY_CHANGEABLE | ENTRY_BAR) != 0
                || token == 0 && h[16] != 0
                || h[17] > 1
                || h[19] > 1
            {
                return None;
            }
            let mut p = PaneGrid {
                token,
                size: (word(h, 8), word(h, 10)),
                compact: h[16] & ENTRY_COMPACT != 0,
                changeable: h[16] & ENTRY_CHANGEABLE != 0,
                bar: h[16] & ENTRY_BAR != 0,
                header: h[20],
                ..Default::default()
            };
            let (w, r) = p.size;
            if w > 4096
                || r > 4096
                || (w == 0) != (r == 0)
                || w == 0 && (p.compact || h[19] != 0 || p.header != 0)
                || p.bar && !p.compact
                || h[17] > h[19]
            {
                return None;
            }
            let n = usize::from(w) * usize::from(r);
            left = left.checked_sub(n)?;
            if h[17] != 0 {
                let c = CursorState {
                    x: word(h, 12),
                    y: word(h, 14),
                    visible: true,
                    shape: h[18],
                };
                if c.x >= w || c.y >= r || c.shape_kind() > CURSOR_SHAPE_DEFAULT {
                    return None;
                }
                p.cursor = Some(c);
            }
            if h[19] != 0 {
                let len = take_u32(data, 0)? as usize;
                let (table, rest) = data[4..].split_at_checked(len)?;
                cluster_budget =
                    cluster_budget.checked_sub(len.checked_sub(CLUSTERS_HEADER_LEN)?)?;
                p.clusters = ClusterRecord::decode(table)?;
                if len != CLUSTERS_HEADER_LEN + p.clusters.entries_len() {
                    return None;
                }
                let (raw, rest) = rest.split_at_checked(n * CELL_LEN)?;
                data = rest;
                for b in raw.as_chunks::<CELL_LEN>().0 {
                    let c = WireCell::from_bytes(b);
                    if c.ch >= CLUSTER_CH_BASE {
                        p.clusters
                            .entries
                            .binary_search_by_key(&c.cluster_id()?, |e| e.id)
                            .ok()?;
                    } else {
                        char::from_u32(c.ch)?;
                    }
                    p.cells.push(c)
                }
            }
            panes.push(p)
        }
        data.is_empty().then_some(Self { metrics, panes })
    }
}
impl FrameBuilder {
    pub fn push_pane_grids(&mut self, grids: &PaneGrids) {
        self.push_record(PANE_GRIDS, GRAPHICS_MEDIUM_INLINE, |out| grids.encode(out))
    }
}

impl PaneGrids {
    /// Add after finalizing all mandatory records. Reserve space for the tagged IPC envelope.
    pub fn append(&self, frame: &mut Vec<u8>) -> bool {
        let mut b = FrameBuilder::new(0, 0, 0);
        b.push_pane_grids(self);
        let len = b.graphics.len();
        if len > MAX_BYTES || frame.len() + len > 64 * 1024 * 1024 - 1024 {
            return false;
        }
        let graphics = take_u32(frame, 36).unwrap_or_default() as usize;
        let sideband = take_u32(frame, 40).unwrap_or_default() as usize;
        if sideband < HEADER_LEN || sideband > frame.len() || graphics > sideband {
            return false;
        }
        frame.splice(sideband..sideband, b.graphics);
        frame[36..40].copy_from_slice(&((graphics + len) as u32).to_le_bytes());
        frame[40..44].copy_from_slice(&((sideband + len) as u32).to_le_bytes());
        true
    }
}
