//! Isolated KDL 4.5.0 scalars for manifest framing (#496).
//!
//! Pass the full original source and an absolute UTF-8 byte cursor. All returned
//! ranges are half-open in that source. A successful leaf's range ends at the
//! next cursor.
//!
//! Probe the identifier first in live and disabled entries. A match followed by
//! immediate `=` commits to a property. Parse its value starting just after
//! `=`, with framing checking for forbidden annotations there. A match without
//! `=` or a recoverable miss permits a positional value at the original cursor.
//! Propagate identifier errors before looking for `=`. For a declaration name,
//! use a miss to report the required name. Resume at the exact returned end.
//! Framing owns separators, trivia, document budgets, and AST and diagnostic context.

use kdl::{KdlEntry, KdlError, KdlErrorKind, KdlIdentifier, KdlValue};
use std::ops::Range;

pub(super) const MAX_SOURCE_BYTES: usize = 65_536;

pub(super) const VALUE_PREFIX: &str = "leaf=";

#[derive(Debug)]
pub(super) struct Leaf<T> {
    pub(super) value: T,
    pub(super) span: Range<usize>,
}

#[derive(Debug)]
pub(super) enum IdentifierProbe {
    Match(Leaf<KdlIdentifier>),
    Miss {
        offset: usize,
        reason: IdentifierMiss,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum IdentifierMiss {
    ExpectedIdentifier,
    ReservedKeyword,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LeafError {
    pub(super) span: Range<usize>,
    pub(super) kind: LeafErrorKind,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LeafErrorKind {
    SourceTooLong,
    InvalidCursor {
        cursor: usize,
    },
    ExpectedValue,
    Kdl {
        kind: KdlErrorKind,
        label: Option<&'static str>,
        help: Option<&'static str>,
    },
}

pub(super) fn identifier(source: &str, cursor: usize) -> Result<IdentifierProbe, LeafError> {
    let tail = checked_tail(source, cursor)?;
    let end = if tail.starts_with('"') {
        quoted_end(tail)
    } else if let Some(open_quote) = raw_open_quote(tail) {
        // An unmatched raw opener lets KDL's plain identifier branch take r and its hashes.
        raw_end(tail, open_quote).unwrap_or(open_quote)
    } else if tail
        .chars()
        .next()
        .is_some_and(|c| !c.is_numeric() && plain_char(c))
    {
        plain_end(tail)
    } else {
        return Ok(IdentifierProbe::Miss {
            offset: cursor,
            reason: IdentifierMiss::ExpectedIdentifier,
        });
    };
    let candidate = &tail[..end];
    // The pinned identifier parser's reserved-word error points past the name
    // while carrying the name's length. On an isolated word it panics building the span.
    if matches!(candidate, "true" | "false" | "null") {
        return Ok(IdentifierProbe::Miss {
            offset: cursor,
            reason: IdentifierMiss::ReservedKeyword,
        });
    }
    let span = cursor..cursor + end;
    let mut value = candidate
        .parse::<KdlIdentifier>()
        .map_err(|error| kdl_error(error, candidate, cursor, 0))?;
    value.set_span(span.clone());
    Ok(IdentifierProbe::Match(Leaf { value, span }))
}

pub(super) fn value(source: &str, cursor: usize) -> Result<Leaf<KdlValue>, LeafError> {
    value_with_parser(source, cursor, str::parse::<KdlEntry>)
}

pub(super) fn value_with_parser(
    source: &str,
    cursor: usize,
    mut parse: impl FnMut(&str) -> Result<KdlEntry, KdlError>,
) -> Result<Leaf<KdlValue>, LeafError> {
    let tail = checked_tail(source, cursor)?;
    let (end, confirm_prefix) = if tail.starts_with('"') {
        (quoted_end(tail), false)
    } else if let Some(open_quote) = raw_open_quote(tail) {
        (raw_end(tail, open_quote).unwrap_or(tail.len()), false)
    } else {
        // KdlEntry parses trailing node space even after setting its span.
        // Ending the candidate here keeps comments and continuations out of that parser.
        (plain_end(tail), true)
    };
    if end == 0 {
        return Err(LeafError {
            span: cursor..cursor,
            kind: LeafErrorKind::ExpectedValue,
        });
    }
    let candidate = &tail[..end];
    let mut input = String::with_capacity(VALUE_PREFIX.len() + end);
    input.push_str(VALUE_PREFIX);
    input.push_str(candidate);
    let (mut entry, end) = match parse(&input) {
        Ok(entry) => (entry, end),
        Err(error) => {
            // The pinned all-consuming parse reports leftover input as a bare
            // Other point. Verify that exact prefix once, preserving committed errors.
            let confirmed = leftover_prefix(&error, candidate)
                .filter(|_| confirm_prefix)
                .and_then(|end| {
                    input.truncate(VALUE_PREFIX.len() + end);
                    parse(&input).ok().map(|entry| (entry, end))
                });
            confirmed.ok_or_else(|| kdl_error(error, candidate, cursor, VALUE_PREFIX.len()))?
        },
    };
    Ok(Leaf {
        value: std::mem::replace(entry.value_mut(), KdlValue::Null),
        span: cursor..cursor + end,
    })
}

fn checked_tail(source: &str, cursor: usize) -> Result<&str, LeafError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(LeafError {
            span: 0..0,
            kind: LeafErrorKind::SourceTooLong,
        });
    }
    source.get(cursor..).ok_or(LeafError {
        span: source.len()..source.len(),
        kind: LeafErrorKind::InvalidCursor { cursor },
    })
}

fn leftover_prefix(error: &KdlError, candidate: &str) -> Option<usize> {
    if error.kind != KdlErrorKind::Other
        || error.label.is_some()
        || error.help.is_some()
        || !error.span.is_empty()
    {
        return None;
    }
    // Only plain numeric or keyword values can succeed with input left over here.
    let end = error.span.offset().checked_sub(VALUE_PREFIX.len())?;
    (end > 0 && end < candidate.len() && candidate.is_char_boundary(end)).then_some(end)
}

fn kdl_error(error: KdlError, candidate: &str, cursor: usize, prefix: usize) -> LeafError {
    let relative = error.span.offset().checked_sub(prefix).and_then(|start| {
        let end = start.checked_add(error.span.len())?;
        candidate.get(start..end).map(|_| start..end)
    });
    let span = relative.map_or(cursor..cursor, |range| {
        cursor + range.start..cursor + range.end
    });
    LeafError {
        span,
        kind: LeafErrorKind::Kdl {
            kind: error.kind,
            label: error.label,
            help: error.help,
        },
    }
}

fn quoted_end(tail: &str) -> usize {
    let mut chars = tail.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return i + 1,
            '\\' => {
                // Pair the backslash for delimiter discovery. KDL decodes the escape.
                chars.next();
            },
            _ => {},
        }
    }
    tail.len()
}

fn raw_open_quote(tail: &str) -> Option<usize> {
    let after_r = tail.strip_prefix('r')?;
    let after_hashes = after_r.trim_start_matches('#');
    after_hashes
        .starts_with('"')
        .then_some(tail.len() - after_hashes.len())
}

fn raw_end(tail: &str, open_quote: usize) -> Option<usize> {
    let hashes = open_quote - 1;
    let body_start = open_quote + 1;
    for (i, _) in tail[body_start..].match_indices('"') {
        let after_quote = body_start + i + 1;
        let end = after_quote + hashes;
        if tail
            .as_bytes()
            .get(after_quote..end)
            .is_some_and(|bytes| bytes.iter().all(|&b| b == b'#'))
        {
            return Some(end);
        }
    }
    None
}

fn plain_end(tail: &str) -> usize {
    tail.char_indices()
        .find_map(|(i, c)| (!plain_char(c)).then_some(i))
        .unwrap_or(tail.len())
}

// KDL 4.5.0's identifier continuation set excludes every node-space and
// newline start, including U+FEFF.
fn plain_char(c: char) -> bool {
    !matches!(
        c,
        '\0'..='\u{1f}'
            | '\\' | '/' | '(' | ')' | '{' | '}' | '<' | '>' | '[' | ']'
            | ';' | '=' | ',' | '"'
            | ' ' | '\u{0085}' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}
