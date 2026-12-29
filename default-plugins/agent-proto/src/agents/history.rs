//! Render conversation entries for the agent picker.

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
        let mut rows = cap_rows(
            labelled_blocks(
                &self.blocks,
                kind,
                gutter.width(),
                width,
                if kind == "summary" {
                    SUMMARY_LABEL_STYLE
                } else {
                    LABEL_STYLE
                },
            ),
            gutter.width(),
            self.complete,
        );
        if let Some(first) = rows.first_mut() {
            *first = first.clone().prepend(gutter, AGE_STYLE);
        }
        self.rows = Some((width, gutter.to_owned(), rows.clone()));
        rows
    }
}

/// Maximum preview height, including the overflow marker.
pub const MAX_ENTRY_ROWS: usize = 4;

/// A partial parse always needs a marker, even if the parsed head fits.
fn cap_rows(mut rows: Vec<MdLine>, indent: usize, complete: bool) -> Vec<MdLine> {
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

/// One extra block lets the renderer detect overflow without parsing the full entry.
const ENTRY_HEAD_BLOCKS: usize = MAX_ENTRY_ROWS + 1;

/// Bound the parse even for a single large code fence or table.
pub(super) const ENTRY_HEAD_BYTES: usize = 16 * 1024;

/// Stop after the first row that would overflow the preview.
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

/// Add the label after parsing so headings and lists keep their Markdown structure.
/// A list marker or quote bar gets its own line below the label. Leave space for
/// the age gutter on continuation lines.
fn labelled_blocks(
    blocks: &[crate::markdown::MdBlock],
    label: &str,
    indent: usize,
    width: usize,
    style: MdStyle,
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
            *row = row
                .clone()
                .indent(offset + if index == 0 { 0 } else { indent });
        }
        return rows;
    }
    let label = format!("{label}: ");
    let inline = blocks
        .first()
        .is_some_and(|block| block.prefix.is_empty() && !block.chars.is_empty());
    if inline {
        let body = width
            .saturating_sub(indent)
            .saturating_sub(label.width())
            .max(1);
        let mut lines = wrap_head(blocks, body, MAX_ENTRY_ROWS);
        let first = lines.remove(0);
        let mut rows = vec![first.prepend(&label, style)];
        rows.extend(lines.into_iter().map(|line| line.indent(indent)));
        return rows;
    }
    // Nothing shares the label's row in this branch, so the body gets the width back - all
    // but the gutter, which every row of an entry leaves clear.
    let mut lines = wrap_head(
        blocks,
        width.saturating_sub(indent).max(1),
        MAX_ENTRY_ROWS - 1,
    );
    let mut labelled = vec![MdLine::plain("").prepend(label.trim_end(), style)];
    labelled.extend(lines.drain(..).map(|line| line.indent(indent)));
    labelled
}

const LABEL_STYLE: MdStyle = MdStyle {
    bold: false,
    dim: true,
    color: None,
    error: false,
    strike: false,
};

/// Three columns for the age and a space before the entry.
pub const AGE_WIDTH: usize = 4;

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

/// Current time in epoch milliseconds.
pub fn now_ms() -> i64 {
    yinz_tile::prelude::now_ms().get()
}

/// Whole minutes, hours or days, bounded to fit the age gutter.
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
