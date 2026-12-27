use super::TerminalPane;
pub(super) use crate::panes::grid::theme_input::valid_partial;
use crate::panes::grid::theme_input::{extend_reply, next_marker};

impl TerminalPane {
    pub(super) fn ingest_with_theme_markers(&mut self, bytes: Vec<u8>) {
        let bytes = if self.partial_theme_marker.is_empty() {
            bytes
        } else if extend_reply(&mut self.partial_theme_marker, &bytes) {
            return;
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
            if marker.apply(
                &mut self.grid,
                &mut self.vte_parser,
                &mut self.kitty_interceptor,
                &mut self.parser_boundary,
            ) {
                // An attached browser may already be inside the same sequence.
                // Resume from a fresh snapshot, without injecting terminal bytes.
                self.web_terminal = None;
            }
            rest = marker.after;
        }
        self.ingest_application_bytes(rest);
    }
}
