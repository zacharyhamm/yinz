//! A shell can foreground a running job between any two bytes, even inside
//! a CSI, a UTF-8 character or a graphics command. Consume the launcher's
//! small ownership OSCs in stream order, outside the application parsers.
use super::TerminalPane;
use std::borrow::Cow;

const START: &[u8] = b"\x1b]777;yinz-agent-theme;";
const PAUSE: &[u8] = b"\x1b]777;yinz-agent-theme-pause;";
const END: &[u8] = b"\x1b\\";
// Pending markers only carry a launch ID and a provider name. Leave large
// legacy snapshots and other OSCs to the ordinary parser.
const MAX_MARKER: usize = 1024;

struct Marker<'a> {
    before: &'a [u8],
    frame: &'a [u8],
    after: &'a [u8],
}

/// An empty frame leaves the incomplete candidate in the remaining input.
/// Only accept base64 followed by the launcher's ST.
fn next_marker(bytes: &[u8]) -> Option<Marker<'_>> {
    if !bytes.contains(&b']') && !bytes.ends_with(b"\x1b") {
        return None;
    }
    for (i, &byte) in bytes.iter().enumerate() {
        if byte != 0x1b {
            continue;
        }
        let tail = &bytes[i..];
        let partial = || Marker {
            before: &bytes[..i],
            frame: &[],
            after: tail,
        };
        if START.starts_with(tail) || PAUSE.starts_with(tail) {
            return Some(partial());
        }
        let Some(payload) = tail
            .strip_prefix(START)
            .or_else(|| tail.strip_prefix(PAUSE))
        else {
            continue;
        };
        let n = payload
            .iter()
            .take(MAX_MARKER)
            .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            .count();
        let suffix = &payload[n..];
        let len = tail.len() - suffix.len() + END.len();
        if len > MAX_MARKER {
            continue;
        }
        if suffix.starts_with(END) {
            return Some(Marker {
                before: &bytes[..i],
                frame: &tail[..len],
                after: &tail[len..],
            });
        }
        if END.starts_with(suffix) {
            return Some(partial());
        }
    }
    None
}

pub(super) fn valid_partial(bytes: &[u8]) -> bool {
    bytes.is_empty()
        || next_marker(bytes).is_some_and(|m| m.before.is_empty() && m.frame.is_empty())
}

impl TerminalPane {
    pub(super) fn ingest_with_theme_markers(&mut self, bytes: Vec<u8>) {
        let bytes = if self.partial_theme_marker.is_empty() {
            bytes
        } else {
            let mut joined = std::mem::take(&mut self.partial_theme_marker);
            joined.extend(bytes);
            joined
        };
        let mut rest = bytes.as_slice();
        while let Some(marker) = next_marker(rest) {
            self.ingest_application_bytes(marker.before);
            if self.grid.has_pending_forwarded_queries() {
                // The query must be answered before applying this change.
                self.pending_pty_input.extend(marker.frame);
                self.pending_pty_input.extend(marker.after);
                return;
            }
            if marker.frame.is_empty() {
                self.partial_theme_marker.extend(marker.after);
                return;
            }
            vte::Parser::new().advance(&mut self.grid, marker.frame);
            rest = marker.after;
        }
        self.ingest_application_bytes(rest);
    }
}

/// A dump reads ahead without changing the palette or consuming any output.
/// Borrow ordinary reads, which can account for the entire scrollback.
pub(super) fn application_output<'a>(output: impl Iterator<Item = &'a [u8]>) -> Vec<Cow<'a, [u8]>> {
    let mut partial = Vec::new();
    output
        .map(|bytes| {
            if partial.is_empty() && next_marker(bytes).is_none() {
                return Cow::Borrowed(bytes);
            }
            let mut joined = std::mem::take(&mut partial);
            joined.extend_from_slice(bytes);
            let mut rest = joined.as_slice();
            let mut application = Vec::new();
            while let Some(marker) = next_marker(rest) {
                application.extend_from_slice(marker.before);
                if marker.frame.is_empty() {
                    partial.extend_from_slice(marker.after);
                    return Cow::Owned(application);
                }
                rest = marker.after;
            }
            application.extend_from_slice(rest);
            Cow::Owned(application)
        })
        .collect()
}
