//! Cached history entries for the command palette.

use crate::markdown::{MdLine, MdStyle};
use unicode_width::UnicodeWidthStr;

/// Tool payloads are literal terminal-safe text, never Markdown instructions.
fn tool_blocks(text: &str) -> Vec<crate::markdown::MdBlock> {
    crate::text::sanitize(text)
        .lines()
        .take(ENTRY_HEAD_BLOCKS)
        .map(|line| crate::markdown::MdBlock {
            chars: line
                .chars()
                .map(|ch| crate::markdown::StyledChar {
                    ch,
                    style: Default::default(),
                })
                .collect(),
            compact: true,
            ..Default::default()
        })
        .collect()
}

/// Cached presentation of a retained entry for native conversation viewers.
pub struct EntryPresentation {
    blocks: Vec<crate::markdown::MdBlock>,
    complete: bool,
    rows: Option<(usize, String, Vec<MdLine>)>,
}
impl EntryPresentation {
    pub fn new(kind: &str, text: &str, truncated: bool) -> Self {
        let digest = (kind == "prompt")
            .then(|| crate::envelope::digest(text))
            .flatten();
        let source = digest.as_deref().unwrap_or(text);
        let (blocks, complete) = if matches!(kind, "tool_call" | "tool_result") {
            let end = source.floor_char_boundary(ENTRY_HEAD_BYTES);
            (tool_blocks(&source[..end]), end == source.len())
        } else {
            crate::markdown::parse_head(source, ENTRY_HEAD_BLOCKS, ENTRY_HEAD_BYTES)
        };
        Self {
            blocks,
            complete: complete && !truncated,
            rows: None,
        }
    }
    pub fn lines(&mut self, kind: &str, width: usize, gutter: &str) -> Vec<MdLine> {
        if let Some((held_width, held_gutter, rows)) = &self.rows
            && *held_width == width
            && held_gutter == gutter
        {
            return rows.clone();
        }
        let indent = gutter.width();
        let mut rows = cap_rows(
            labelled_blocks(&self.blocks, kind, indent, width),
            indent,
            self.complete,
        );
        if let Some(first) = rows.first_mut() {
            *first = std::mem::take(first).prepend(gutter, AGE_STYLE);
        }
        self.rows = Some((width, gutter.to_owned(), rows.clone()));
        rows
    }

    #[cfg(test)]
    pub(super) fn parsed_chars(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| {
                let cells = block.table.as_ref().map_or(0, |table| {
                    table
                        .head
                        .iter()
                        .chain(table.rows.iter().flatten())
                        .map(Vec::len)
                        .sum()
                });
                block.chars.len() + cells
            })
            .sum()
    }
}

/// One event preview includes the overflow marker in its row budget.
pub(super) const MAX_ENTRY_ROWS: usize = 4;

/// A partially parsed event always gets a marker, even if its head fits.
pub(super) fn cap_rows(mut rows: Vec<MdLine>, indent: usize, complete: bool) -> Vec<MdLine> {
    if complete && rows.len() <= MAX_ENTRY_ROWS {
        return rows;
    }
    rows.truncate(MAX_ENTRY_ROWS - 1);
    rows.push(
        MdLine::plain("")
            .prepend(CAPPED_MARKER, LABEL_STYLE)
            .indent(indent),
    );
    rows
}

/// What the last row of a capped event says. See [`cap_rows`].
pub(super) const CAPPED_MARKER: &str = "… more";

/// One extra block tells us whether the event overflows.
pub(super) const ENTRY_HEAD_BLOCKS: usize = MAX_ENTRY_ROWS + 1;

/// A single code fence or table can exhaust the byte budget before the block limit.
pub(super) const ENTRY_HEAD_BYTES: usize = 16 * 1024;

/// [`crate::markdown::wrap`] with compact blocks, stopped once it has more than `limit` rows.
///
/// All [`cap_rows`] needs to know is whether an event overflows, and the first row past the
/// cap answers that; the rows after it would be wrapped only to be dropped. That holds inside a
/// block as well as between them, since one block can be the whole of a long event.
fn wrap_head(blocks: &[crate::markdown::MdBlock], cols: usize, limit: usize) -> Vec<MdLine> {
    if blocks.is_empty() {
        return vec![MdLine::blank()];
    }
    let mut lines = Vec::new();
    for block in blocks {
        let Some(wanted) = (limit + 1)
            .checked_sub(lines.len())
            .filter(|rows| *rows > 0)
        else {
            break;
        };
        lines.extend(crate::markdown::render_block_head(block, cols, wanted));
    }
    lines
}

/// Keep list and quote markers intact by placing their label on a separate row.
/// The first row reserves space for the caller to prepend the age.
pub(super) fn labelled_blocks(
    blocks: &[crate::markdown::MdBlock],
    label: &str,
    indent: usize,
    width: usize,
) -> Vec<MdLine> {
    if matches!(label, "prompt" | "message") {
        let outgoing = label == "prompt";
        let body = width.saturating_sub(indent + 2).max(1);
        let mut rows = wrap_head(blocks, body, MAX_ENTRY_ROWS);
        let block_width = rows.iter().map(|row| row.text.width()).max().unwrap_or(0);
        let offset = if outgoing {
            width.saturating_sub(indent + block_width)
        } else {
            0
        };
        for (index, row) in rows.iter_mut().enumerate() {
            for style in &mut row.styles {
                style.color = Some(if outgoing { 0 } else { 2 });
            }
            *row = std::mem::take(row).indent(offset + if index == 0 { 0 } else { indent });
        }
        return rows;
    }
    let style = if label == "summary" {
        SUMMARY_LABEL_STYLE
    } else {
        LABEL_STYLE
    };
    let label = format!("{label}: ");
    let inline = blocks
        .first()
        .is_some_and(|block| block.prefix.is_empty() && !block.chars.is_empty());
    if inline {
        // Reserve the label width before wrapping, or the first row could be clipped.
        let body = width
            .saturating_sub(indent)
            .saturating_sub(label.width())
            .max(1);
        let mut lines = wrap_head(blocks, body, MAX_ENTRY_ROWS).into_iter();
        let mut rows = vec![lines.next().unwrap_or_default().prepend(&label, style)];
        rows.extend(lines.map(|line| line.indent(indent)));
        return rows;
    }
    let lines = wrap_head(
        blocks,
        width.saturating_sub(indent).max(1),
        MAX_ENTRY_ROWS - 1,
    );
    let mut labelled = vec![MdLine::plain("").prepend(label.trim_end(), style)];
    labelled.extend(lines.into_iter().map(|line| line.indent(indent)));
    labelled
}

const LABEL_STYLE: MdStyle = MdStyle {
    bold: false,
    dim: true,
    color: None,
    error: false,
    strike: false,
};

/// Three columns for the age and one separating space.
pub(super) const AGE_WIDTH: usize = 4;

const AGE_STYLE: MdStyle = MdStyle {
    bold: false,
    dim: false,
    color: Some(1),
    error: false,
    strike: false,
};

/// The left-hand column of a history row: how long ago the entry was made, right-aligned in
/// [`AGE_WIDTH`], or that much blank for an entry recorded before there was a time to record
/// - the space is kept either way so the labels stay in one column.
pub fn age_gutter(now_ms: i64, then_ms: Option<i64>) -> String {
    match then_ms {
        Some(then_ms) => format!(
            "{:>width$} ",
            short_age(now_ms, then_ms),
            width = AGE_WIDTH - 1
        ),
        None => " ".repeat(AGE_WIDTH),
    }
}

pub fn now_ms() -> i64 {
    yinz_tile::prelude::now_ms().get()
}

pub fn short_age(now_ms: i64, then_ms: i64) -> String {
    let seconds = now_ms.saturating_sub(then_ms).max(0) / 1000;
    match seconds {
        s if s < 60 => "now".to_owned(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s => format!("{}d", (s / 86400).min(MAX_AGE_DAYS)),
    }
}

/// The oldest age [`short_age`] will name, so its answer fits the gutter. See there.
const MAX_AGE_DAYS: i64 = 99;

const SUMMARY_LABEL_STYLE: MdStyle = MdStyle {
    bold: true,
    dim: false,
    color: None,
    error: false,
    strike: false,
};
