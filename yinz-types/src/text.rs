use std::{iter, str::from_utf8};
use strip_ansi_escapes::strip;
use unicode_width::UnicodeWidthStr;

/// Escape literal palette display text, including block markers and HTML entities.
/// Newlines remain line breaks so callers can also protect plain text documents.
pub fn escape_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut leading = true;
    for ch in text.chars() {
        // Entities preserve indentation without opening a code block that ignores escapes.
        if leading && matches!(ch, ' ' | '\t') {
            escaped.push_str(if ch == ' ' { "&#32;" } else { "&#9;" });
            continue;
        }
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        if ch == '\n' {
            // Keep blank lines inside one paragraph so Markdown cannot collapse them.
            escaped.push_str("&#10;");
        } else {
            escaped.push(ch);
        }
        leading = ch == '\n';
    }
    escaped
}

/// Expand tabs to four spaces and strip ANSI sequences and controls except newlines.
pub fn sanitize(text: &str) -> String {
    String::from_utf8_lossy(&strip(text.replace('\t', "    ")))
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

pub fn clean_string_from_control_and_linebreak(input: &str) -> String {
    input
        .chars()
        .filter(|c| {
            !c.is_control() &&
            *c != '\n' &&      // line feed
            *c != '\r' &&      // carriage return
            *c != '\u{2028}' && // line separator
            *c != '\u{2029}' // paragraph separator
        })
        .collect()
}

pub fn ansi_len(s: &str) -> usize {
    from_utf8(&strip(s)).unwrap().width()
}

pub fn adjust_to_size(s: &str, rows: usize, columns: usize) -> String {
    s.lines()
        .map(|l| {
            let actual_len = ansi_len(l);
            if actual_len > columns {
                let mut line = String::from(l);
                line.truncate(columns);
                line
            } else {
                [l, &str::repeat(" ", columns - ansi_len(l))].concat()
            }
        })
        .chain(iter::repeat(str::repeat(" ", columns)))
        .take(rows)
        .collect::<Vec<_>>()
        .join("\n\r")
}
