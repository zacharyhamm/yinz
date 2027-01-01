use super::*;
use crate::pointer::PointerOffset;
use serde::{Deserialize, Serialize};

pub const MAX_GRID_CELLS: usize = 512 * 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Fixed bytes of one entry: token, size, cursor, then flags, cursor visibility, cursor shape,
/// cell presence and header rows.
const ENTRY_LEN: usize = 21;
/// The pane has a grid of cells that are not normal ones: compact ones, unless the tail says
/// otherwise.
const ENTRY_SCALED: u8 = 1;
const ENTRY_CHANGEABLE: u8 = 2;
const ENTRY_BAR: u8 = 4;
const ENTRY_TAB_GROUPS: u8 = 8;

/// How large a pane's text is, as a step of a fixed list of percentages of the window's font size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct TextScale(u8);

impl TextScale {
    /// Every step in percent, ascending. The steps are part of the wire format, by index.
    const PERCENT: [u16; 13] = [50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300];
    pub const COUNT: usize = Self::PERCENT.len();
    pub const COMPACT: Self = Self(3);
    pub const NORMAL: Self = Self(5);

    /// Every step, smallest first.
    pub fn all() -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator {
        (0..Self::COUNT as u8).map(Self)
    }
    pub fn from_percent(percent: u16) -> Option<Self> {
        Self::all().find(|scale| scale.percent() == percent)
    }
    pub fn percent(self) -> u16 {
        Self::PERCENT[self.index()]
    }
    pub fn factor(self) -> f32 {
        f32::from(self.percent()) / 100.0
    }
    fn index(self) -> usize {
        self.0.into()
    }
    fn from_index(index: u8) -> Option<Self> {
        (usize::from(index) < Self::COUNT).then_some(Self(index))
    }
    pub(super) fn wire_index(self) -> u8 {
        self.0
    }
    pub(super) fn from_wire_index(index: u8) -> Option<Self> {
        Self::from_index(index)
    }
}
impl Default for TextScale {
    fn default() -> Self {
        Self::NORMAL
    }
}
impl From<TextScale> for u16 {
    fn from(scale: TextScale) -> Self {
        scale.percent()
    }
}
impl TryFrom<u16> for TextScale {
    type Error = String;
    fn try_from(percent: u16) -> Result<Self, String> {
        Self::from_percent(percent).ok_or_else(|| format!("no text size of {percent}%"))
    }
}

/// A native window's text size choice for the pane it has focused. Like a key, it names no
/// pane: the server applies it to that attachment's focused pane when it processes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneTextSize {
    Normal,
    Compact,
    /// Forget the attachment's choice for the pane.
    Reset,
    /// The next size down or up that this window's cells can show. Needs
    /// `render_negotiation::PANE_TEXT_SCALES`.
    Smaller,
    Larger,
}

/// A window's cell at each text size other than normal. `(0, 0)` where it reported none, as an
/// older window does for everything but compact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaledCells([(u16, u16); TextScale::COUNT]);

impl ScaledCells {
    /// What a window without `render_negotiation::PANE_TEXT_SCALES` reports.
    pub const fn compact(cell: (u16, u16)) -> Self {
        let mut cells = [(0, 0); TextScale::COUNT];
        cells[TextScale::COMPACT.0 as usize] = cell;
        Self(cells)
    }
    pub fn measure(mut cell: impl FnMut(TextScale) -> (u16, u16)) -> Self {
        let mut cells = Self::default();
        for scale in TextScale::all().filter(|scale| *scale != TextScale::NORMAL) {
            cells.0[scale.index()] = cell(scale);
        }
        cells
    }
    pub fn get(&self, scale: TextScale) -> (u16, u16) {
        self.0[scale.index()]
    }
    /// Whether any size but compact has a cell.
    pub fn beyond_compact(&self) -> bool {
        *self != Self::compact(self.get(TextScale::COMPACT))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMetrics {
    pub epoch: u64,
    pub revision: u64,
    pub normal: (u16, u16),
    pub scaled: ScaledCells,
}
/// The cell pair that sizes a scaled pane: how many of its own cells fill the normal ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellDensity {
    pub normal: (u16, u16),
    pub cell: (u16, u16),
}
pub(super) fn measurable(cell: (u16, u16)) -> bool {
    [cell.0, cell.1].iter().all(|v| (1..=4096).contains(v))
}
/// Whether `a` differs from `b` and is no larger on either axis.
fn smaller(a: (u16, u16), b: (u16, u16)) -> bool {
    a != b && a.0 <= b.0 && a.1 <= b.1
}
impl CellDensity {
    /// Whether both cells are measurable and the pane's own is really smaller or larger.
    fn valid(self) -> bool {
        measurable(self.normal)
            && measurable(self.cell)
            && (smaller(self.cell, self.normal) || smaller(self.normal, self.cell))
    }
    /// The pane's own whole cells that fit a rectangle of `cols` by `rows` normal ones. `None`
    /// keeps the rectangle's own size: it is empty, too small for one larger cell, the cells do
    /// not differ, or the axis limit would leave smaller cells with less than what is visible.
    pub fn grid_size(self, cols: u16, rows: u16) -> Option<(u16, u16)> {
        if !self.valid() || cols == 0 || rows == 0 {
            return None;
        }
        let size = (
            cells_across(cols, self.normal.0, self.cell.0),
            cells_across(rows, self.normal.1, self.cell.1),
        );
        let fits = if smaller(self.cell, self.normal) {
            size.0 >= cols && size.1 >= rows
        } else {
            size.0 > 0 && size.1 > 0
        };
        fits.then_some(size)
    }
    /// How many of the pane's own rows that fill `rows` normal ones go in a notch band that holds
    /// the first `band` of these, and how many below it. No row can cross the band's
    /// edge, so `None` says that the two parts hold fewer than the whole.
    pub fn band_split(self, rows: u16, band: u16) -> Option<(u16, u16)> {
        if !self.valid() {
            return None;
        }
        let across = |rows| cells_across(rows, self.normal.1, self.cell.1);
        let band = band.min(rows);
        let split = (across(band), across(rows - band));
        (split.0 + split.1 == across(rows)).then_some(split)
    }
    /// How many title cells fit whole in `cols` normal ones, and how many it takes to fill them.
    /// A window cuts the last one off at the edge. `None` leaves the title in normal cells.
    pub fn title_columns(self, cols: u16) -> Option<(u16, u16)> {
        let (whole, _) = self.grid_size(cols, 1)?;
        let filled = self.columns(0, cols.into()).1.min(4096);
        Some((whole, u16::try_from(filled).ok()?.max(whole)))
    }
    /// The pane's own columns that the normal columns `start..end` touch.
    pub fn columns(self, start: usize, end: usize) -> (usize, usize) {
        let (normal, own) = (usize::from(self.normal.0), usize::from(self.cell.0.max(1)));
        (start * normal / own, (end * normal).div_ceil(own))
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
            && measurable(self.normal)
            && measurable(self.cell(TextScale::COMPACT))
            && TextScale::all().all(|scale| {
                let cell = self.cell(scale);
                cell == (0, 0) || measurable(cell)
            })
    }
    /// The window's cell at a text size, `(0, 0)` if it reported none.
    pub fn cell(self, scale: TextScale) -> (u16, u16) {
        if scale == TextScale::NORMAL {
            self.normal
        } else {
            self.scaled.get(scale)
        }
    }
    /// The measured cells alone. Epoch and revision change with each binding and must not
    /// resize a pane. `None` where text of this size has the normal cell or none, or a cell on the
    /// wrong side of normal, which an older window rejects for compact text.
    pub fn density(self, scale: TextScale) -> Option<CellDensity> {
        let density = CellDensity {
            normal: self.normal,
            cell: self.cell(scale),
        };
        let ordered = if scale < TextScale::NORMAL {
            smaller(density.cell, density.normal)
        } else {
            smaller(density.normal, density.cell)
        };
        (self.valid() && density.valid() && ordered).then_some(density)
    }
    /// The next text size after `from`, up or down, whose cell shows a difference. A size without
    /// a density is drawn with normal cells, so it counts as those and is never the next one.
    pub fn next_scale(self, from: TextScale, larger: bool) -> Option<TextScale> {
        if !self.valid() {
            return None;
        }
        let shown = self
            .density(from)
            .map_or(self.normal, |density| density.cell);
        let differs = |scale: &TextScale| {
            let cell = self.cell(*scale);
            (*scale == TextScale::NORMAL || self.density(*scale).is_some())
                && if larger {
                    smaller(shown, cell)
                } else {
                    smaller(cell, shown)
                }
        };
        if larger {
            TextScale::all().filter(|scale| *scale > from).find(differs)
        } else {
            TextScale::all()
                .rev()
                .filter(|scale| *scale < from)
                .find(differs)
        }
    }
    pub fn capacity(self, r: &PaneRect, scale: TextScale) -> Option<(u16, u16)> {
        let (cols, rows) = (r.content_cols(), r.content_rows());
        if scale != TextScale::NORMAL {
            return self.density(scale)?.grid_size(cols, rows);
        }
        let size = (cols.min(4096), rows.min(4096));
        (self.valid() && size.0 > 0 && size.1 > 0).then_some(size)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneGrid {
    pub token: u64,
    /// The text size of the grid's cells. Normal without a grid.
    pub scale: TextScale,
    /// The attachment can choose this pane's text size. Meaningful without a grid.
    pub changeable: bool,
    /// The tab bar in cells of its own. The window spreads its rows over the pane's height and beside a
    /// notch. Sent only to windows that negotiated `COMPACT_TAB_BAR`.
    pub bar: bool,
    /// There are several tab groups, for which a tab bar of two rows or more has a row. Every pane of
    /// the tab says so, whether or not it is a bar and the tab shows one. Meaningful without a grid.
    /// Sent only to windows that negotiated `TALL_TABS`.
    pub tab_groups: bool,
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
            tab_groups: self.tab_groups,
            ..Default::default()
        }
    }
    /// This entry without its cells and cursor: the receiver keeps the ones it has.
    pub fn unchanged(&self) -> Self {
        Self {
            token: self.token,
            scale: self.scale,
            changeable: self.changeable,
            bar: self.bar,
            tab_groups: self.tab_groups,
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
    /// The cell of a pane's own grid that a pointer is on, or `Some(None)` over the frame's cells.
    /// `None` if the pointer is not accepted, or is past the last whole cell of the grid.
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
        self.measure(g, m, token).map(|(at, _)| at)
    }
    /// Where in a cell of pane `token`'s own grid the pointer is, for the cell `project` names.
    pub fn offset(&self, g: &GeometryRecord, m: PaneMouse, token: u64) -> Option<PointerOffset> {
        self.measure(g, m, token).map(|(_, offset)| offset)
    }
    fn measure(
        &self,
        g: &GeometryRecord,
        m: PaneMouse,
        token: u64,
    ) -> Option<((i32, i32), PointerOffset)> {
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
        let cell = a.cell(p.scale);
        if !measurable(cell) {
            return None;
        }
        let axis = |n: i32, d: u16, w: u16, b: u16| {
            let pixel = n * i32::from(w) + i32::from(d);
            let b = i32::from(b);
            (pixel.div_euclid(b), pixel.rem_euclid(b) as u16)
        };
        let (column, dx) = axis(x - i32::from(r.content_x()), m.dx, a.normal.0, cell.0);
        let (line, dy) = axis(y - i32::from(r.content_y()), m.dy, a.normal.1, cell.1);
        Some(((column, line), PointerOffset::new((dx, dy), cell)?))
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
                            && p.rect(r).and_then(|r| self.metrics.capacity(&r, p.scale))
                                == Some(p.size))
            })
    }
    fn encode(&self, out: &mut Vec<u8>) {
        let a = self.metrics;
        put_u64(out, a.epoch);
        put_u64(out, a.revision);
        let compact = a.cell(TextScale::COMPACT);
        for n in [a.normal.0, a.normal.1, compact.0, compact.1] {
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
                ((p.scale != TextScale::NORMAL) as u8 * ENTRY_SCALED)
                    | (p.changeable as u8 * ENTRY_CHANGEABLE)
                    | (p.bar as u8 * ENTRY_BAR)
                    | (p.tab_groups as u8 * ENTRY_TAB_GROUPS),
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
        // Only a window that reported these sizes can read the tail.
        if a.scaled.beyond_compact() {
            out.push(TextScale::COUNT as u8);
            for scale in TextScale::all() {
                let (width, height) = a.cell(scale);
                out.extend(width.to_le_bytes());
                out.extend(height.to_le_bytes());
            }
            out.extend(self.panes.iter().map(|p| p.scale.0));
        }
    }
    /// Read the cells of every text size and then each pane's own size, which only a window that
    /// reported sizes beyond compact gets.
    fn decode_tail(&mut self, data: &[u8]) -> Option<()> {
        let (&count, data) = data.split_first()?;
        if usize::from(count) != TextScale::COUNT {
            return None;
        }
        let (cells, scales) = data.split_at_checked(TextScale::COUNT * 4)?;
        let cells: Vec<_> = cells
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| {
                (
                    u16::from_le_bytes([b[0], b[1]]),
                    u16::from_le_bytes([b[2], b[3]]),
                )
            })
            .collect();
        let head = self.metrics;
        self.metrics.scaled = ScaledCells::measure(|scale| cells[scale.index()]);
        if cells[TextScale::NORMAL.index()] != head.normal
            || self.metrics.cell(TextScale::COMPACT) != head.cell(TextScale::COMPACT)
            || !self.metrics.scaled.beyond_compact()
            || !self.metrics.valid()
            || scales.len() != self.panes.len()
        {
            return None;
        }
        for (pane, scale) in self.panes.iter_mut().zip(scales) {
            let scale = TextScale::from_index(*scale)?;
            if (scale == TextScale::NORMAL) != (pane.scale == TextScale::NORMAL) {
                return None;
            }
            pane.scale = scale;
        }
        Some(())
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
            scaled: ScaledCells::compact((word(h, 20), word(h, 22))),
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
                || h[16] & !(ENTRY_SCALED | ENTRY_CHANGEABLE | ENTRY_BAR | ENTRY_TAB_GROUPS) != 0
                || token == 0 && h[16] != 0
                || h[17] > 1
                || h[19] > 1
            {
                return None;
            }
            let mut p = PaneGrid {
                token,
                size: (word(h, 8), word(h, 10)),
                scale: if h[16] & ENTRY_SCALED != 0 {
                    TextScale::COMPACT
                } else {
                    TextScale::NORMAL
                },
                changeable: h[16] & ENTRY_CHANGEABLE != 0,
                bar: h[16] & ENTRY_BAR != 0,
                tab_groups: h[16] & ENTRY_TAB_GROUPS != 0,
                header: h[20],
                ..Default::default()
            };
            let (w, r) = p.size;
            if w > 4096
                || r > 4096
                || (w == 0) != (r == 0)
                || w == 0 && (h[16] & ENTRY_SCALED != 0 || h[19] != 0 || p.header != 0)
                || p.bar && h[16] & ENTRY_SCALED == 0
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
        let mut grids = Self { metrics, panes };
        if !data.is_empty() {
            grids.decode_tail(data)?;
        }
        Some(grids)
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
        append_records(frame, |builder| builder.push_pane_grids(self))
    }
}

/// Put the records that `push` builds after those of a finished frame.
pub(super) fn append_records(frame: &mut Vec<u8>, push: impl FnOnce(&mut FrameBuilder)) -> bool {
    let mut b = FrameBuilder::new(0, 0, 0);
    push(&mut b);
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
