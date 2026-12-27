//! Reader controls and literal search of the source, including folded sections and tool output.
//! Keep this independent of the run filter: finding text must never requery the archive.
use super::*;

/// Match ranges cover the byte indices of character starts in the original UTF-8 text.
/// They survive a reflow and can span multiple rows. Only visible rows need styled copies.
pub(super) struct Find {
    pub(super) original_offset: usize,
    input: TextInput,
    lowercase: String,
    source_bytes: Vec<usize>,
    matches: Vec<Range<usize>>,
    current: usize,
    reveal: bool,
    size: (usize, usize),
    rows: Vec<Range<usize>>,
}

impl Find {
    pub(super) fn new(source: &str, original_offset: usize) -> Self {
        // Lowercasing can change both byte and character counts, e.g. İ → i + combining dot.
        let (lowercase, source_bytes) = if source.is_ascii() {
            (source.to_ascii_lowercase(), Vec::new())
        } else {
            let mut lowercase = String::with_capacity(source.len());
            let mut source_bytes = Vec::with_capacity(source.len());
            for (byte, ch) in source.char_indices() {
                lowercase.extend(ch.to_lowercase());
                source_bytes.resize(lowercase.len(), byte);
            }
            (lowercase, source_bytes)
        };
        Self {
            original_offset,
            input: TextInput::default(),
            lowercase,
            source_bytes,
            matches: vec![],
            current: 0,
            reveal: false,
            size: (0, 0),
            rows: vec![],
        }
    }

    pub(super) fn on_source(self, source: &str) -> Self {
        let mut find = Self::new(source, 0);
        find.input = self.input;
        find.search();
        find
    }

    pub(super) fn insert_text(&mut self, text: &str) {
        self.input.insert_text(&one_line(text));
        self.search();
    }

    fn label(width: usize) -> Option<&'static str> {
        match width {
            0..14 => None,
            14..28 => Some("Find"),
            _ => Some("Find source"),
        }
    }

    pub(super) fn field(&self, width: usize) -> (MdLine, Option<usize>) {
        if let Some(label) = Self::label(width) {
            input_line(label, &self.input, "Type to find…", width)
        } else {
            let (text, cursor) = viewport(
                "/",
                self.input.get_text(),
                self.input.get_cursor_position(),
                width,
            );
            (MdLine::plain(text), Some(cursor))
        }
    }

    pub(super) fn place_cursor(&mut self, width: usize, column: usize) {
        let (prefix, cols) = if let Some(label) = Self::label(width) {
            (format!("{label}: [ "), width - 2)
        } else {
            ("/".into(), width)
        };
        self.input.set_cursor_position(column_to_cursor(
            &prefix,
            self.input.get_text(),
            self.input.get_cursor_position(),
            cols,
            column,
        ));
    }

    fn key(&mut self, key: &KeyWithModifier, bare: BareKey) {
        let count = self.matches.len();
        match bare {
            BareKey::Enter | BareKey::Down | BareKey::Up => {
                if count != 0 {
                    let previous = bare == BareKey::Up
                        || (bare == BareKey::Enter && key.has_modifiers(&[KeyModifier::Shift]));
                    self.current = (self.current + if previous { count - 1 } else { 1 }) % count;
                    self.reveal = true;
                }
            },
            _ => {
                let before = self.input.get_text().to_owned();
                self.input.handle_key(key.clone());
                if self.input.get_text() != before {
                    self.search();
                }
            },
        }
    }

    fn search(&mut self) {
        self.current = 0;
        self.reveal = true;
        self.matches.clear();
        if self.input.is_empty() {
            return;
        }
        let query: String = self
            .input
            .get_text()
            .chars()
            .flat_map(char::to_lowercase)
            .collect();
        self.matches
            .extend(self.lowercase.match_indices(&query).map(|(byte, needle)| {
                if self.source_bytes.is_empty() {
                    byte..byte + needle.len()
                } else {
                    self.source_bytes[byte]..self.source_bytes[byte + needle.len() - 1] + 1
                }
            }));
    }

    fn draw(
        &mut self,
        source: &str,
        width: usize,
        page: usize,
        offset: &mut usize,
        layout: &mut AgentLayout,
    ) -> usize {
        if self.size.0 != width {
            self.rows.clear();
            let (mut start, mut col) = (0, 0);
            for (byte, ch) in source.char_indices() {
                let cells = ch.width().unwrap_or(0);
                if ch == '\n' || (col > 0 && col + cells > width) {
                    self.rows.push(start..byte);
                    start = byte + usize::from(ch == '\n');
                    col = 0;
                }
                col += cells;
            }
            self.rows.push(start..source.len());
        }
        if self.size != (width, page) {
            self.size = (width, page);
            self.reveal = true;
        }
        if self.reveal {
            if let Some(hit) = self.matches.get(self.current) {
                let row = self.rows.partition_point(|r| r.end <= hit.start);
                *offset = row.saturating_sub(page / 3);
            } else {
                *offset = self.original_offset;
            }
            self.reveal = false;
        }
        *offset = (*offset).min(self.rows.len().saturating_sub(page));
        for row in self.rows.iter().skip(*offset).take(page) {
            let text = &source[row.clone()];
            let mut index = self.matches.partition_point(|m| m.end <= row.start);
            let mut selected = false;
            let styles = text
                .char_indices()
                .map(|(byte, _)| {
                    let at = row.start + byte;
                    while self.matches.get(index).is_some_and(|m| m.end <= at) {
                        index += 1;
                    }
                    if self.matches.get(index).is_some_and(|m| m.contains(&at)) {
                        selected |= self.current == index;
                        MdStyle {
                            bold: true,
                            color: Some(if self.current == index { 0 } else { 2 }),
                            ..Default::default()
                        }
                    } else {
                        MdStyle::default()
                    }
                })
                .collect();
            layout.lines.push(MdLine {
                text: text.into(),
                styles,
            });
            layout.hits.push(None);
            layout.selected.push(selected);
        }
        self.rows.len()
    }
}

pub(super) struct BlockStart {
    line: usize,
    cells: Vec<md::TableCellLine>,
}

// Keep block boundaries alongside the cached rows. Match md::wrap spacing,
// with compact blocks inside folded sections. Separators get their own anchor.
pub(super) fn wrap_blocks(
    blocks: &[MdBlock],
    width: usize,
    compact: bool,
    lines: &mut Vec<MdLine>,
    starts: &mut Vec<BlockStart>,
) {
    fn blank(lines: &mut Vec<MdLine>, starts: &mut Vec<BlockStart>) {
        starts.push(BlockStart {
            line: lines.len(),
            cells: vec![],
        });
        lines.push(MdLine::blank());
    }
    if blocks.is_empty() {
        blank(lines, starts);
    }
    for (i, block) in blocks.iter().enumerate() {
        if !compact && i > 0 && !(blocks[i - 1].compact && block.compact) {
            blank(lines, starts);
        }
        let (wrapped, cells) = md::render_block_with_cells(block, width);
        starts.push(BlockStart {
            line: lines.len(),
            cells,
        });
        lines.extend(wrapped);
    }
}

// Find renders its own rows. The original cache still describes the pre-find
// width on Esc. Map within a single source block, ignoring soft-wrap spaces
// and the dim prefixes and borders the Markdown renderer adds.
struct Passage {
    block: usize,
    position: PositionInBlock,
}

enum PositionInBlock {
    Text(usize),
    Cell(md::TableCellLine),
}

impl Passage {
    fn length(line: &MdLine) -> usize {
        line.text
            .chars()
            .zip(&line.styles)
            .filter(|(c, style)| !c.is_whitespace() && !style.dim)
            .count()
            .max(1)
    }

    fn at(lines: &[MdLine], starts: &[BlockStart], offset: usize) -> Self {
        let block = starts
            .partition_point(|start| start.line <= offset)
            .saturating_sub(1);
        let first = starts.get(block).map_or(0, |start| start.line);
        // Anchor the leftmost cell with content on this band of a grid.
        // Prefer the value on a shared "label: value" line so widening
        // back to a grid keeps the record. A standalone label also carries
        // the row using that heading.
        let cell = starts.get(block).and_then(|start| {
            start
                .cells
                .iter()
                .filter(|cell| first + cell.line >= offset)
                .min_by_key(|cell| (cell.line, cell.column, cell.label_for.is_some()))
        });
        let position = if let Some(cell) = cell {
            PositionInBlock::Cell(*cell)
        } else {
            PositionInBlock::Text(
                lines
                    .iter()
                    .take(offset)
                    .skip(first)
                    .map(Self::length)
                    .sum(),
            )
        };
        Self { block, position }
    }

    fn row(self, lines: &[MdLine], starts: &[BlockStart]) -> usize {
        let Some(start) = starts.get(self.block) else {
            return 0;
        };
        let mut characters = match self.position {
            PositionInBlock::Cell(saved) => {
                // The grid heading corresponds to the first record's label.
                // Later labels only exist in the record layout. If one disappears,
                // return to the start of its value, even for a wrapped label.
                let (row, offset) = match saved.label_for {
                    Some(row) if row > 1 && !start.cells.iter().any(|c| c.label_for.is_some()) => {
                        (row, 0)
                    },
                    _ => (saved.row, saved.offset),
                };
                return start.line
                    + start
                        .cells
                        .iter()
                        .filter(|cell| {
                            cell.row == row && cell.column == saved.column && cell.offset <= offset
                        })
                        .min_by_key(|cell| {
                            (
                                cell.label_for != saved.label_for,
                                cell.label_for,
                                offset - cell.offset,
                            )
                        })
                        .map_or(0, |cell| cell.line);
            },
            PositionInBlock::Text(count) => count,
        };
        let end = starts
            .get(self.block + 1)
            .map_or(lines.len(), |next| next.line);
        for (row, line) in lines.iter().enumerate().take(end).skip(start.line) {
            let len = Self::length(line);
            if characters < len {
                return row;
            }
            characters -= len;
        }
        end.saturating_sub(1)
    }
}

impl Reader {
    pub(super) fn key(&mut self, key: &KeyWithModifier, page: usize, total: usize) {
        let bare = match key.bare_key {
            BareKey::Char('p') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => BareKey::Up,
            BareKey::Char('n') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => BareKey::Down,
            _ => key.bare_key,
        };
        let end = total.saturating_sub(page);
        if let Some(find) = &mut self.find
            && !matches!(bare, BareKey::PageUp | BareKey::PageDown)
        {
            find.key(key, bare);
            return;
        }
        match bare {
            BareKey::PageUp | BareKey::PageDown => {
                self.offset = moved(self.offset, bare == BareKey::PageDown, page.max(1), end);
            },
            BareKey::Char('/') if key.has_no_modifiers() => {
                self.find = Some(Find::new(&self.source, self.offset));
            },
            BareKey::Up | BareKey::Left => self.offset = self.offset.saturating_sub(1),
            BareKey::Down | BareKey::Right => self.offset = moved(self.offset, true, 1, end),
            BareKey::Home => self.offset = 0,
            BareKey::End => self.offset = end,
            BareKey::Char('v') if key.has_no_modifiers() && !self.sections.is_empty() => {
                self.raw = !self.raw;
                std::mem::swap(&mut self.offset, &mut self.other_offset);
            },
            _ if key.has_no_modifiers() && !self.raw && !self.sections.is_empty() => {
                match bare {
                    BareKey::Char('j') => self.fold = (self.fold + 1).min(self.sections.len() - 1),
                    BareKey::Char('k') => self.fold = self.fold.saturating_sub(1),
                    BareKey::Enter if self.sections[self.fold].foldable() => {
                        self.toggle_fold(self.fold)
                    },
                    _ => return,
                }
                self.offset = self.starts.get(self.fold).copied().unwrap_or(0);
            },
            _ => {},
        }
    }

    pub(super) fn draw(&mut self, width: usize, page: usize, layout: &mut AgentLayout) -> usize {
        if let Some(find) = &mut self.find {
            return find.draw(&self.source, width, page, &mut self.offset, layout);
        }
        let sections = !self.raw && !self.sections.is_empty();
        let wrapped = if sections {
            if self.width != Some(width) {
                let passage = self
                    .width
                    .map(|_| Passage::at(&self.lines, &self.blocks_at, self.offset));
                let mut lines = Vec::new();
                let mut starts = Vec::with_capacity(self.sections.len());
                self.blocks_at.clear();
                for blocks in &self.section_blocks {
                    starts.push(lines.len());
                    wrap_blocks(blocks, width, true, &mut lines, &mut self.blocks_at);
                }
                self.lines = lines;
                self.starts = starts;
                self.width = Some(width);
                if let Some(passage) = passage {
                    self.offset = passage.row(&self.lines, &self.blocks_at);
                }
            }
            &self.lines
        } else {
            let passage =
                self.document.width.filter(|old| *old != width).map(|_| {
                    Passage::at(&self.document.lines, &self.document.blocks_at, self.offset)
                });
            self.document.lines(width);
            if let Some(passage) = passage {
                self.offset = passage.row(&self.document.lines, &self.document.blocks_at);
            }
            &self.document.lines
        };
        self.offset = self.offset.min(wrapped.len().saturating_sub(page));
        for (row, line) in wrapped.iter().enumerate().skip(self.offset).take(page) {
            let fold =
                sections.then(|| self.starts.partition_point(|s| *s <= row).saturating_sub(1));
            layout.lines.push(line.clone());
            layout.hits.push(fold.map(Hit::Fold));
            layout
                .selected
                .push(fold == Some(self.fold) && self.starts.get(self.fold) == Some(&row));
        }
        wrapped.len()
    }

    pub(super) fn footer(&self, width: usize, page: usize, total: usize) -> MdLine {
        let mut hints = vec![];
        let escape = if let Some(find) = &self.find {
            hints.push(if self.loading {
                "Loading…".into()
            } else if find.input.is_empty() {
                "Source".into()
            } else if find.matches.is_empty() && width < 15 {
                "0/0".into()
            } else if find.matches.is_empty() {
                "No matches".into()
            } else {
                format!("{}/{}", find.current + 1, find.matches.len())
            });
            if !find.matches.is_empty() {
                hints.push("↑↓ Match".into());
                hints.push("Enter Next".into());
            }
            if total > page {
                hints.push("PgUp/PgDn Scroll".into());
            }
            "Esc Restore"
        } else {
            if total > page {
                let position = format!(
                    "{}–{}/{}",
                    self.offset + 1,
                    (self.offset + page).min(total),
                    total
                );
                // Keep the find shortcut discoverable on a short line.
                if terminal_width(&position) + terminal_width("  / Find  Esc") <= width {
                    hints.push(position);
                }
            }
            hints.push("/ Find".into());
            if self.raw {
                hints.push("v Sections".into());
            } else if !self.sections.is_empty() {
                hints.push("v Raw".into());
                hints.push("j/k Section".into());
                if self.sections[self.fold].foldable() {
                    hints.push("Enter Toggle".into());
                }
            }
            if total > page {
                hints.push("↑↓ Scroll".into());
                hints.push("PgUp/PgDn Page".into());
                hints.push("Home/End".into());
            }
            "Esc Back"
        };
        let escape =
            if width >= 28 && terminal_width(escape) + 2 + terminal_width(&hints[0]) <= width {
                escape
            } else {
                "Esc"
            };
        dim(footer::fit_hints(&hints, escape, width))
    }
}
