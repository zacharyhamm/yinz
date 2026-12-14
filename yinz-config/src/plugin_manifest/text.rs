//! Flat KDL framing. KDL itself only sees isolated leaves, never document trivia.

use super::leaf::{self, IdentifierMiss, IdentifierProbe, LeafError, LeafErrorKind};
use super::{expected_form, ManifestError, ManifestSpan, ManifestTextError};
use kdl::{KdlDocument, KdlEntry, KdlErrorKind, KdlIdentifier, KdlNode};
use std::ops::Range;
use std::path::Path;

const MAX_PENDING_TARGETS: usize = 16;
const MAX_OPEN_COMMENTS: usize = 16;
const DOCUMENT_FIELD: &str = "document";
const DOCUMENT_FORM: &str = "a top-level manifest declaration";

pub(super) fn parse_document(
    source_path: &Path,
    source: &str,
) -> Result<KdlDocument, ManifestTextError> {
    let mut framer = Framer {
        source_path,
        source,
        cursor: 0,
    };
    if source.len() > leaf::MAX_SOURCE_BYTES {
        let offset = source.floor_char_boundary(leaf::MAX_SOURCE_BYTES);
        return Err(framer.error(None, offset..offset, "manifest exceeds 65,536 bytes"));
    }
    framer.document()
}

struct Framer<'a> {
    source_path: &'a Path,
    source: &'a str,
    cursor: usize,
}

impl Framer<'_> {
    fn document(&mut self) -> Result<KdlDocument, ManifestTextError> {
        let mut document = KdlDocument::new();
        let mut pending = 0;
        loop {
            self.inline_space(None)?;
            if self.consume_line_end() {
                continue;
            }
            if self.tail().starts_with("/-") {
                self.open_target(None, pending)?;
                pending += 1;
            } else if self.tail().is_empty() {
                if pending > 0 {
                    return Err(self.missing_target(None));
                }
                return Ok(document);
            } else if let Some(node) = self.node(pending)? {
                document.nodes_mut().push(node);
            } else {
                // The completed node consumes only the innermost document marker.
                pending -= 1;
            }
        }
    }

    fn node(&mut self, document_pending: usize) -> Result<Option<KdlNode>, ManifestTextError> {
        let start = self.cursor;
        let name = self.node_name()?;
        let mut live_end = self.cursor;
        let mut node = (document_pending == 0).then(|| KdlNode::new(name.clone()));
        let field = Some(name.value());
        let mut pending = 0;
        let mut separated = false;
        loop {
            separated |= self.inline_space(field)?;
            let tail = self.tail();
            if tail.starts_with('\\') {
                self.continuation(field)?;
                separated = true;
            } else if tail.starts_with("/-") {
                self.open_target(field, document_pending + pending)?;
                pending += 1;
            } else if tail.is_empty()
                || tail.starts_with(';')
                || tail.starts_with("//")
                || newline_len(tail) != 0
            {
                if pending > 0 {
                    return Err(self.missing_target(field));
                }
                if tail.starts_with(';') {
                    self.cursor += 1;
                } else {
                    self.consume_line_end();
                }
                if let Some(node) = &mut node {
                    node.set_span(start..live_end);
                }
                return Ok(node);
            } else if tail.starts_with('{') {
                return Err(self.error(
                    field,
                    self.cursor..self.cursor + 1,
                    "child blocks are forbidden",
                ));
            } else {
                if pending == 0 && !separated {
                    return Err(self.point(field, "expected node space or a terminator"));
                }
                let entry = self.entry(field, pending == 0 && node.is_some())?;
                if pending > 0 {
                    pending -= 1;
                    // A completed target supplies node space for the following entry.
                    separated = true;
                } else {
                    if let (Some(node), Some(entry)) = (&mut node, entry) {
                        node.entries_mut().push(entry);
                        live_end = self.cursor;
                    }
                    separated = false;
                }
            }
        }
    }

    fn node_name(&mut self) -> Result<KdlIdentifier, ManifestTextError> {
        if self.tail().starts_with('(') {
            let name = self.annotated_name();
            return Err(self.error(
                name.as_ref().map(KdlIdentifier::value),
                self.cursor..self.cursor + 1,
                "node type annotations are forbidden",
            ));
        }
        match leaf::identifier(self.source, self.cursor)
            .map_err(|error| self.leaf_error(None, error, "invalid identifier"))?
        {
            IdentifierProbe::Match(name) => {
                self.cursor = name.span.end;
                Ok(name.value)
            },
            IdentifierProbe::Miss { offset, reason } => Err(self.error(
                None,
                offset..offset,
                match reason {
                    IdentifierMiss::ExpectedIdentifier => "expected a declaration name",
                    IdentifierMiss::ReservedKeyword => {
                        "reserved keyword cannot be a declaration name"
                    },
                },
            )),
        }
    }

    fn annotated_name(&self) -> Option<KdlIdentifier> {
        let IdentifierProbe::Match(annotation) =
            leaf::identifier(self.source, self.cursor + 1).ok()?
        else {
            return None;
        };
        if !self.source[annotation.span.end..].starts_with(')') {
            return None;
        }
        match leaf::identifier(self.source, annotation.span.end + 1).ok()? {
            IdentifierProbe::Match(name) => Some(name.value),
            IdentifierProbe::Miss { .. } => None,
        }
    }

    fn entry(
        &mut self,
        field: Option<&str>,
        live: bool,
    ) -> Result<Option<KdlEntry>, ManifestTextError> {
        let start = self.cursor;
        let key = match leaf::identifier(self.source, start)
            .map_err(|error| self.entry_identifier_error(field, error))?
        {
            IdentifierProbe::Match(key) if self.source[key.span.end..].starts_with('=') => {
                self.cursor = key.span.end + 1;
                Some(key.value)
            },
            _ => None,
        };
        // In a property this cursor is the first byte after '='. Trivia here
        // belongs to the failed value, even when the property will be discarded.
        if self.tail().starts_with('(') {
            return Err(self.error(
                field,
                self.cursor..self.cursor + 1,
                "value type annotations are forbidden",
            ));
        }
        let value = leaf::value(self.source, self.cursor)
            .map_err(|error| self.leaf_error(field, error, "invalid value"))?;
        self.cursor = value.span.end;
        Ok(live.then(|| {
            let mut entry = match key {
                Some(key) => KdlEntry::new_prop(key, value.value),
                None => KdlEntry::new(value.value),
            };
            entry.set_span(start..self.cursor);
            entry
        }))
    }

    fn open_target(
        &mut self,
        field: Option<&str>,
        pending: usize,
    ) -> Result<(), ManifestTextError> {
        if pending == MAX_PENDING_TARGETS {
            return Err(self.error(
                field,
                self.cursor..self.cursor + 2,
                "more than 16 pending slashdash targets",
            ));
        }
        self.cursor += 2;
        Ok(())
    }

    fn missing_target(&self, field: Option<&str>) -> ManifestTextError {
        self.point(field, "expected a target after slashdash")
    }

    fn continuation(&mut self, field: Option<&str>) -> Result<(), ManifestTextError> {
        let start = self.cursor;
        self.cursor += 1;
        self.inline_space(field)?;
        if self.consume_line_end() {
            Ok(())
        } else {
            Err(self.error(
                field,
                start..self.cursor,
                "line escape requires a newline or line comment",
            ))
        }
    }

    fn inline_space(&mut self, field: Option<&str>) -> Result<bool, ManifestTextError> {
        let start = self.cursor;
        loop {
            self.cursor =
                self.source.len() - self.tail().trim_start_matches(horizontal_space).len();
            if !self.tail().starts_with("/*") {
                return Ok(self.cursor != start);
            }
            self.block_comment(field)?;
        }
    }

    fn block_comment(&mut self, field: Option<&str>) -> Result<(), ManifestTextError> {
        let start = self.cursor;
        let mut depth = 1;
        self.cursor += 2;
        while let Some(delimiter) = self.tail().find(['/', '*']) {
            self.cursor += delimiter;
            let tail = self.tail();
            if tail.starts_with("/*") {
                if depth == MAX_OPEN_COMMENTS {
                    return Err(self.error(
                        field,
                        self.cursor..self.cursor + 2,
                        "more than 16 open block comments",
                    ));
                }
                depth += 1;
                self.cursor += 2;
            } else if tail.starts_with("*/") {
                depth -= 1;
                self.cursor += 2;
                if depth == 0 {
                    return Ok(());
                }
            } else {
                self.cursor += 1;
            }
        }
        Err(self.error(field, start..start + 2, "unterminated block comment"))
    }

    // A line comment consumes its newline when present and can also end at EOF.
    fn consume_line_end(&mut self) -> bool {
        if self.tail().starts_with("//") {
            self.cursor += 2;
            self.cursor += self
                .tail()
                .find(is_newline_start)
                .unwrap_or(self.tail().len());
            self.cursor += newline_len(self.tail());
            true
        } else {
            let len = newline_len(self.tail());
            self.cursor += len;
            len != 0
        }
    }

    fn tail(&self) -> &str {
        &self.source[self.cursor..]
    }

    fn point(&self, field: Option<&str>, detail: &str) -> ManifestTextError {
        self.error(field, self.cursor..self.cursor, detail)
    }

    // A quoted argument is probed as a possible property key first. Keep that
    // committed failure and the original byte position from KDL.
    fn entry_identifier_error(&self, field: Option<&str>, error: LeafError) -> ManifestTextError {
        if field == Some("command")
            && self.tail().starts_with('"')
            && let LeafErrorKind::Kdl { label, .. } = error.kind
        {
            let point = error.span.start;
            // KDL labels the missing delimiter even after an escaped backslash.
            // An unsupported escape points just past the introducing backslash.
            if label == Some("string") && point == self.source.len() {
                return self.error(
                    field,
                    error.span,
                    "invalid identifier: missing closing double quote for string",
                );
            }
            if label.is_none()
                && point > self.cursor
                && point < self.source.len()
                && self.source.as_bytes()[point - 1] == b'\\'
            {
                return self.error(
                    field,
                    error.span,
                    "invalid identifier: unsupported escape, double a literal backslash",
                );
            }
        }
        self.leaf_error(field, error, "invalid identifier")
    }

    fn leaf_error(
        &self,
        field: Option<&str>,
        error: LeafError,
        fallback: &str,
    ) -> ManifestTextError {
        let detail = match error.kind {
            LeafErrorKind::Kdl {
                label: Some(label), ..
            } => label.to_owned(),
            LeafErrorKind::Kdl {
                kind: KdlErrorKind::Context(context),
                ..
            } => {
                format!("{fallback}: expected {context}")
            },
            _ => fallback.to_owned(),
        };
        self.error(field, error.span, detail)
    }

    fn error(
        &self,
        field: Option<&str>,
        span: Range<usize>,
        detail: impl Into<String>,
    ) -> ManifestTextError {
        let (line, column) = source_location(&self.source[..span.start]);
        ManifestTextError::Syntax {
            diagnostic: ManifestError {
                source_path: self.source_path.to_owned(),
                field: field.unwrap_or(DOCUMENT_FIELD).to_owned(),
                expected: field.map_or(DOCUMENT_FORM, expected_form),
                detail: detail.into(),
                admission_reason: None,
                span: Some(ManifestSpan {
                    byte_offset: span.start,
                    byte_len: span.len(),
                }),
            },
            line,
            column,
        }
    }
}

fn horizontal_space(c: char) -> bool {
    matches!(
        c,
        '\t' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn is_newline_start(c: char) -> bool {
    matches!(
        c,
        '\r' | '\n' | '\u{0085}' | '\u{000c}' | '\u{2028}' | '\u{2029}'
    )
}

fn newline_len(tail: &str) -> usize {
    if tail.starts_with("\r\n") {
        return 2;
    }
    tail.chars()
        .next()
        .filter(|&c| is_newline_start(c))
        .map_or(0, char::len_utf8)
}

pub(super) fn source_location(mut prefix: &str) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    while let Some(c) = prefix.chars().next() {
        let newline = newline_len(prefix);
        if newline != 0 {
            prefix = &prefix[newline..];
            line += 1;
            column = 1;
        } else {
            prefix = &prefix[c.len_utf8()..];
            column += 1;
        }
    }
    (line, column)
}
