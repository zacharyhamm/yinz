use super::pane_grid::{append_records, measurable};
use super::*;

const MAX_TITLES: usize = 4096;
/// The scale, a reserved byte, the normal cell, the titles' cell and the number of titles.
const HEAD_LEN: usize = 14;
/// Pane, place, own columns, cell presence and a reserved byte.
const ENTRY_LEN: usize = 12;

/// One row of a pane's title or subtitle in cells of its own, which the window draws over the
/// `cols` normal cells at `x` and `y`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleRow {
    /// The index in the frame's geometry of the pane this belongs to. Everything painted after
    /// that pane covers the title too.
    pub pane: u16,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    /// How many of its own cells the title has.
    pub width: u16,
    /// Empty when the window already has the cells of the title at this place.
    pub cells: Vec<WireCell>,
    pub clusters: ClusterRecord,
}

impl TitleRow {
    /// This title without its cells.
    pub fn unchanged(&self) -> Self {
        Self {
            cells: Vec::new(),
            clusters: ClusterRecord::default(),
            ..*self
        }
    }
    fn is_at(&self, other: &Self) -> bool {
        self.unchanged() == other.unchanged()
    }
}

/// Every title that a window shows in cells of its own. A frame without this record changes
/// none of them, except that a full repaint drops them all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleRows {
    pub scale: TextScale,
    /// The cells the titles were laid out for. A window that measures others shows none.
    pub normal: (u16, u16),
    pub cell: (u16, u16),
    pub rows: Vec<TitleRow>,
}

impl TitleRows {
    fn density(&self) -> CellDensity {
        CellDensity {
            normal: self.normal,
            cell: self.cell,
        }
    }

    /// Leave out the cells of every title that `base` has too.
    pub fn since(&self, base: &Self) -> Self {
        let mut delta = self.clone();
        if (base.scale, base.normal, base.cell) == (self.scale, self.normal, self.cell) {
            for row in &mut delta.rows {
                if base.rows.contains(row) {
                    *row = row.unchanged();
                }
            }
        }
        delta
    }

    /// Take the cells that this record leaves out from `base`. `None` when it has none for them.
    pub fn complete(mut self, base: Option<&Self>) -> Option<Self> {
        let base = base.filter(|base| {
            (base.scale, base.normal, base.cell) == (self.scale, self.normal, self.cell)
        });
        for row in &mut self.rows {
            if row.cells.is_empty() {
                *row = base?.rows.iter().find(|old| old.is_at(row))?.clone();
            }
        }
        Some(self)
    }

    /// Whether every title lies in the frame, belongs to a pane and fills its place.
    pub(super) fn fits(&self, g: &GeometryRecord, cols: u16, rows: u16) -> bool {
        let density = self.density();
        self.rows.iter().all(|row| {
            g.panes
                .get(usize::from(row.pane))
                .is_some_and(|pane| !pane.popup())
                && row.y < rows
                && row.x.checked_add(row.cols).is_some_and(|end| end <= cols)
                && density
                    .title_columns(row.cols)
                    .is_some_and(|(_, width)| width == row.width)
        })
    }

    /// Add this record to a finished frame. `false` leaves the frame as it was.
    pub fn append(&self, frame: &mut Vec<u8>) -> bool {
        append_records(frame, |builder| builder.push_title_rows(self))
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend([self.scale.wire_index(), 0]);
        for n in [self.normal.0, self.normal.1, self.cell.0, self.cell.1] {
            out.extend(n.to_le_bytes());
        }
        put_u32(out, self.rows.len() as u32);
        for row in &self.rows {
            for n in [row.pane, row.x, row.y, row.cols, row.width] {
                out.extend(n.to_le_bytes());
            }
            out.extend([u8::from(!row.cells.is_empty()), 0]);
            if row.cells.is_empty() {
                continue;
            }
            let at = out.len();
            put_u32(out, 0);
            row.clusters.encode_payload(out);
            let len = (out.len() - at - 4) as u32;
            out[at..at + 4].copy_from_slice(&len.to_le_bytes());
            for cell in &row.cells {
                out.extend(cell.to_bytes());
            }
        }
    }

    pub(super) fn decode(data: &[u8]) -> Option<Self> {
        let word = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let (head, mut data) = data.split_at_checked(HEAD_LEN)?;
        let mut titles = Self {
            scale: TextScale::from_wire_index(head[0])?,
            normal: (word(head, 2), word(head, 4)),
            cell: (word(head, 6), word(head, 8)),
            rows: Vec::new(),
        };
        let count = take_u32(head, 10)? as usize;
        if head[1] != 0
            || !measurable(titles.normal)
            || !measurable(titles.cell)
            || count > MAX_TITLES
            || count * ENTRY_LEN > data.len()
        {
            return None;
        }
        let mut cells_left = MAX_GRID_CELLS;
        let mut clusters_left = MAX_CLUSTER_RECORD_LEN;
        for _ in 0..count {
            let (entry, rest) = data.split_at_checked(ENTRY_LEN)?;
            data = rest;
            let mut row = TitleRow {
                pane: word(entry, 0),
                x: word(entry, 2),
                y: word(entry, 4),
                cols: word(entry, 6),
                width: word(entry, 8),
                ..Default::default()
            };
            if row.width == 0 || entry[10] > 1 || entry[11] != 0 {
                return None;
            }
            if entry[10] != 0 {
                cells_left = cells_left.checked_sub(row.width.into())?;
                let len = take_u32(data, 0)? as usize;
                let (table, rest) = data.get(4..)?.split_at_checked(len)?;
                clusters_left = clusters_left.checked_sub(len.checked_sub(CLUSTERS_HEADER_LEN)?)?;
                row.clusters = ClusterRecord::decode(table)?;
                if len != CLUSTERS_HEADER_LEN + row.clusters.entries_len() {
                    return None;
                }
                let (raw, rest) = rest.split_at_checked(usize::from(row.width) * CELL_LEN)?;
                data = rest;
                for bytes in raw.as_chunks::<CELL_LEN>().0 {
                    let cell = WireCell::from_bytes(bytes);
                    // A title has no hyperlinks, so it does not take part in the link table.
                    if cell.link != LINK_NONE {
                        return None;
                    }
                    if cell.ch >= CLUSTER_CH_BASE {
                        row.clusters.get(cell.cluster_id()?)?;
                    } else {
                        char::from_u32(cell.ch)?;
                    }
                    row.cells.push(cell);
                }
            }
            titles.rows.push(row);
        }
        data.is_empty().then_some(titles)
    }
}

impl FrameBuilder {
    pub fn push_title_rows(&mut self, titles: &TitleRows) {
        self.push_record(RECORD_KIND_TITLE_ROWS, GRAPHICS_MEDIUM_INLINE, |out| {
            titles.encode(out)
        })
    }
}
