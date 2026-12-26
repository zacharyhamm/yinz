//! The draft uses TextInput's character indices throughout, including on soft wraps.
use super::{append, dim, fit, take_columns, terminal_width, MdLine, Range, TextInput};
use unicode_width::UnicodeWidthChar;

pub(super) struct PromptLayout {
    text: String,
    rows: Vec<PromptRow>,
    width: usize,
    indent: usize,
    cursor_row: usize,
    cursor_col: usize,
}

struct PromptRow {
    bytes: Range<usize>,
    start: usize, // Character index, including preceding newlines.
}

// Keep spaces, empty lines and a trailing cursor cell. Use the same per-character
// widths as the terminal painter. A joined emoji can occupy more cells here than
// UnicodeWidthStr reports for the sequence as a whole.
fn wrap(text: &str, width: usize) -> Vec<PromptRow> {
    let mut rows = Vec::new();
    let (mut byte, mut start) = (0, 0);
    for source in text.split('\n') {
        let mut rest = source;
        loop {
            let mut cells = 0;
            let mut split = rest.len();
            let mut word_break = None;
            for (i, c) in rest.char_indices() {
                cells += c.width().unwrap_or(0);
                if i > 0 && cells > width {
                    split = word_break.unwrap_or(i);
                    break;
                }
                if c == ' ' {
                    word_break = Some(i + 1);
                }
            }
            rows.push(PromptRow {
                bytes: byte..byte + split,
                start,
            });
            start += rest[..split].chars().count();
            byte += split;
            rest = &rest[split..];
            if rest.is_empty() {
                break;
            }
        }
        if byte == text.len() {
            if rows
                .last()
                .is_some_and(|row| terminal_width(&text[row.bytes.clone()]) >= width)
            {
                rows.push(PromptRow {
                    bytes: byte..byte,
                    start,
                });
            }
            break;
        }
        byte += 1;
        start += 1;
    }
    rows
}

impl PromptLayout {
    pub(super) fn new(input: &TextInput, width: usize) -> Self {
        // Sacrifice the label, then the brackets, before obscuring the draft.
        let indent = match width {
            0..=5 => 0,
            6..=17 => 2,
            _ => 10,
        };
        let room = width - indent - if indent > 0 { 2 } else { 0 };
        let text = input.get_text().replace('\t', "⇥");
        let rows = wrap(&text, room.max(1));
        let pos = input.get_cursor_position();
        let cursor_row = rows.partition_point(|row| row.start <= pos) - 1;
        let row = &rows[cursor_row];
        let cursor_col = indent
            + text[row.bytes.clone()]
                .chars()
                .take(pos - row.start)
                .filter_map(UnicodeWidthChar::width)
                .sum::<usize>();
        Self {
            text,
            rows,
            width,
            indent,
            cursor_row,
            cursor_col,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn visible(&self, count: usize) -> Range<usize> {
        let first = self
            .cursor_row
            .saturating_sub(count / 2)
            .min(self.len() - count);
        first..first + count
    }

    pub(super) fn cursor(&self, row: usize) -> Option<usize> {
        (self.cursor_row == row).then_some(self.cursor_col.min(self.width.saturating_sub(1)))
    }

    pub(super) fn move_vertical(
        &self,
        input: &mut TextInput,
        down: bool,
        column: &mut Option<usize>,
    ) {
        let next = if down {
            self.cursor_row + 1
        } else if self.cursor_row > 0 {
            self.cursor_row - 1
        } else {
            return;
        };
        self.place_cursor(input, next, *column.get_or_insert(self.cursor_col));
    }

    pub(super) fn place_cursor(&self, input: &mut TextInput, index: usize, column: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let mut x = self.indent;
        let mut pos = row.start;
        for c in self.text[row.bytes.clone()].chars() {
            x += c.width().unwrap_or(0);
            if x > column {
                break;
            }
            pos += 1;
        }
        // At a soft wrap the next position belongs to the next visual row.
        if let Some(next) = self.rows.get(index + 1) {
            pos = pos.min(next.start.saturating_sub(1));
        }
        // Stop coalescing typed text across the jump.
        input.move_to_start();
        input.set_cursor_position(pos);
    }

    pub(super) fn line(&self, index: usize, visible: &Range<usize>) -> MdLine {
        let first = index == visible.start;
        let mut line = if self.indent > 0 {
            let label = if first { "Prompt: " } else { "" };
            let mut prefix = fit(label, self.indent - 2, ' ');
            prefix.push_str(if first && index > 0 { "↑ " } else { "[ " });
            MdLine::plain(prefix)
        } else {
            MdLine::blank()
        };
        let row = &self.rows[index];
        let framed = self.indent > 0;
        // The gap before the closing bracket accommodates a hard break even
        // when the editable text fills every cell.
        let end = self.width - usize::from(framed);
        if self.text.is_empty() {
            let hint = take_columns(
                "Type a message… (Ctrl r: past prompts)",
                end - self.indent - usize::from(framed),
            );
            append(&mut line, &dim(hint));
        } else {
            append(&mut line, &MdLine::plain(&self.text[row.bytes.clone()]));
            if self.text.as_bytes().get(row.bytes.end) == Some(&b'\n') {
                append(&mut line, &dim("↵"));
            }
        }
        line.text = fit(&line.text, end, ' ');
        line.styles
            .resize(line.text.chars().count(), Default::default());
        if framed {
            let below = index + 1 == visible.end && visible.end < self.len();
            append(&mut line, &MdLine::plain(if below { "↓" } else { "]" }));
        }
        line
    }
}
