//! Measuring, truncating and wrapping text in terminal columns.
//!
//! Lived in `agent::ui` while the conversation was the only pane that wrapped anything. The
//! agents pane wraps too now - the idle-summary box under its list is drawn from these lines -
//! and one wrapper measuring one way is the whole point of moving it: a box whose rows disagree
//! about how wide a character is does not close.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use yinz_types::graphemes::{display_width, prefix_within};

pub use yinz_types::text::escape_literal;

/// Sum the display widths of whole grapheme clusters on a single line.
/// Use [`sanitize`] first for raw input, then measure each line separately.
pub fn width(line: &str) -> usize {
    display_width(line)
}

/// Fit a display-ready line into `columns`, marking truncation with an ellipsis.
pub fn truncate(line: &str, columns: usize) -> String {
    truncate_with_ellipsis(line, columns, "…")
}

/// Preserve a fitting line, or reserve space for `marker` and keep the longest
/// fitting grapheme prefix. An overwide marker is itself clipped to fit.
/// An empty marker simply clips the line. Zero columns always yields empty text.
pub fn truncate_with_ellipsis(line: &str, columns: usize, marker: &str) -> String {
    if columns == 0 {
        return String::new();
    }
    if width(line) <= columns {
        return line.to_owned();
    }
    let Some(room) = columns.checked_sub(width(marker)) else {
        return prefix_within(marker, columns).0.to_owned();
    };
    let (head, _) = prefix_within(line, room);
    format!("{head}{marker}")
}

/// Wrap `text` to `width` display columns.
///
/// Newlines are preserved (each one starts a new visual line, and blank lines
/// survive), widths are measured in terminal columns rather than bytes, and a
/// word too long to ever fit is hard-split at a column boundary rather than
/// truncated.
///
/// Control characters are dropped: model output is rendered as plain text, so an
/// escape sequence in a reply must not be able to repaint the pane. Tabs become
/// four spaces, since a tab measures zero columns here but eight on screen.
///
/// Never returns an empty `Vec` - empty input is one empty line.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let sanitized = sanitize(text);

    if width == 0 {
        // Nothing can fit; still honour the "one visual line per source line"
        // contract so callers can't divide by zero or loop forever.
        return sanitized.split('\n').map(|_| String::new()).collect();
    }

    let mut lines = Vec::new();
    for source_line in sanitized.split('\n') {
        wrap_line(source_line, width, &mut lines);
    }
    lines
}

/// Text as the wrapper will measure it: tabs expanded, control characters dropped.
///
/// Public because the markdown renderer in `yinz-tile-markdown` parses the sanitized string
/// rather than the raw one - an escape sequence in a reply must not reach the parser either.
pub fn sanitize(text: &str) -> String {
    // Append to one buffer to avoid a separate allocation for every character.
    let mut sanitized = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => sanitized.push_str("    "),
            '\n' => sanitized.push('\n'),
            ch if ch.is_control() => {},
            ch => sanitized.push(ch),
        }
    }
    sanitized
}

/// One row of the input box, and where in the source string it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedLine {
    pub text: String,
    /// Char index (not byte offset) of this row's first character in the string
    /// that was wrapped. The cursor is located by comparing against this.
    pub start: usize,
}

/// Wrap `text` to `width` columns for the input box: break between words, but
/// without losing a single character.
///
/// The input box cannot use [`wrap`]. That one discards the spaces that caused a
/// break, so trailing spaces would be invisible and the cursor would stall on
/// them, and it gives the caller no way back from a char index to a cell - which
/// the cursor needs, because word wrap is not prefix-stable: a word under the
/// cursor can be pushed onto the next row by characters typed *after* it, so the
/// cursor's row cannot be derived by wrapping the text before it in isolation.
///
/// So this wrapper is lossless: every character belongs to exactly one row (bar
/// the newlines, which separate rows), rows are contiguous in char order, and
/// each row records where it starts. A run of spaces stays on the row it was
/// typed on and fills to the edge, splitting only where it overflows.
///
/// A line that is exactly full is followed by an empty one so the cursor has a
/// row to land on: without it the cursor would sit at column `width`, one past
/// the last column, which yinz hides.
pub fn wrap_input(text: &str, width: usize) -> Vec<WrappedLine> {
    let mut lines = Vec::new();
    // Char index of the current source line, walked forward by its length plus
    // the newline that ended it.
    let mut line_start = 0;
    for source_line in text.split('\n') {
        if width == 0 {
            // Nothing can fit; still honour the "one visual line per source
            // line" contract so callers can't divide by zero or loop forever.
            lines.push(WrappedLine {
                text: String::new(),
                start: line_start,
            });
        } else {
            wrap_input_line(source_line, width, line_start, &mut lines);
        }
        line_start += source_line.chars().count() + 1;
    }
    if width > 0 && lines.last().is_some_and(|line| line.text.width() == width) {
        lines.push(WrappedLine {
            text: String::new(),
            start: text.chars().count(),
        });
    }
    lines
}

fn wrap_input_line(line: &str, width: usize, base: usize, out: &mut Vec<WrappedLine>) {
    // `current` always holds exactly the characters `start..at` of the source,
    // which is what makes the recorded starts line up with the text.
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut start = base;
    let mut at = base;

    for token in tokenize(line) {
        match token {
            // Spaces stay on the row that was being typed when they arrived:
            // in an input the cursor has to move as they are typed, so they
            // can't be held back the way `wrap` holds and drops them. Only the
            // ones that overflow the row break, and they break at the edge.
            Token::Spaces(spaces) => {
                for ch in spaces.chars() {
                    let ch_width = ch.width().unwrap_or(0);
                    if current_width + ch_width > width {
                        out.push(WrappedLine {
                            text: std::mem::take(&mut current),
                            start,
                        });
                        start = at;
                        current_width = 0;
                    }
                    current.push(ch);
                    current_width += ch_width;
                    at += 1;
                }
            },
            Token::Word(word) => {
                let word_width = word.width();
                if current_width + word_width <= width {
                    current.push_str(word);
                    current_width += word_width;
                    at += word.chars().count();
                } else if word_width <= width {
                    // The word wrap: the whole word moves down together.
                    out.push(WrappedLine {
                        text: std::mem::take(&mut current),
                        start,
                    });
                    start = at;
                    current.push_str(word);
                    current_width = word_width;
                    at += word.chars().count();
                } else {
                    // Wider than a whole row however we break it: flush, then
                    // split at column boundaries. No hyphenation - this is a
                    // terminal.
                    if !current.is_empty() {
                        out.push(WrappedLine {
                            text: std::mem::take(&mut current),
                            start,
                        });
                        start = at;
                    }
                    let mut pieces = hard_split(word, width);
                    let last = pieces.pop().unwrap_or_default();
                    for piece in pieces {
                        let chars = piece.chars().count();
                        out.push(WrappedLine { text: piece, start });
                        start += chars;
                        at += chars;
                    }
                    at += last.chars().count();
                    current_width = last.width();
                    current = last;
                }
            },
        }
    }

    // Always push, even when empty: a blank source line is a blank visual line.
    out.push(WrappedLine {
        text: current,
        start,
    });
}

fn wrap_line(line: &str, width: usize, out: &mut Vec<String>) {
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut pending_spaces = String::new();

    for token in tokenize(line) {
        let word = match token {
            // Spaces are held back so a break can discard them: a wrapped line
            // should not start with the space that caused the wrap. Held rather
            // than collapsed so leading indentation survives, which matters for
            // code in model output.
            Token::Spaces(spaces) => {
                pending_spaces.push_str(spaces);
                continue;
            },
            Token::Word(word) => word,
        };

        let spaces_width = pending_spaces.width();
        let word_width = word.width();

        if current_width + spaces_width + word_width <= width {
            current.push_str(&pending_spaces);
            current.push_str(word);
            current_width += spaces_width + word_width;
        } else if word_width <= width {
            out.push(std::mem::take(&mut current));
            current.push_str(word);
            current_width = word_width;
        } else {
            // Wider than the whole line however we break it: flush, then split
            // at column boundaries. No hyphenation - this is a terminal.
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            let mut pieces = hard_split(word, width);
            let last = pieces.pop().unwrap_or_default();
            out.extend(pieces);
            current_width = last.width();
            current = last;
        }
        pending_spaces.clear();
    }

    // Always push, even when empty: a blank source line is a blank visual line.
    out.push(current);
}

fn hard_split(word: &str, width: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut piece_width = 0usize;
    for ch in word.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if piece_width + ch_width > width && !piece.is_empty() {
            pieces.push(std::mem::take(&mut piece));
            piece_width = 0;
        }
        piece.push(ch);
        piece_width += ch_width;
    }
    pieces.push(piece);
    pieces
}

enum Token<'a> {
    Spaces(&'a str),
    Word(&'a str),
}

/// Split into alternating runs of spaces and non-spaces.
fn tokenize(line: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut rest = line;
    while !rest.is_empty() {
        let is_space = rest.starts_with(' ');
        let end = rest
            .find(|ch: char| (ch == ' ') != is_space)
            .unwrap_or(rest.len());
        let (head, tail) = rest.split_at(end);
        tokens.push(if is_space {
            Token::Spaces(head)
        } else {
            Token::Word(head)
        });
        rest = tail;
    }
    tokens
}

#[cfg(test)]
#[path = "unit/text.rs"]
mod tests;
