//! A shell can foreground a running job between any two bytes, even inside
//! a CSI, a UTF-8 character or a graphics command. Consume the launcher's
//! small ownership OSCs in stream order, outside the application parsers.
use super::Grid;
use crate::panes::kitty_graphics::KittyApcInterceptor;

const START_OR_END: &[u8] = b"\x1b]777;yinz-agent-theme;";
const PAUSE: &[u8] = b"\x1b]777;yinz-agent-theme-pause;";
const ST: &[u8] = b"\x1b\\";
// Pending markers only carry a launch ID and a provider name. Leave large
// legacy snapshots and other OSCs to the ordinary parser.
const MAX_MARKER: usize = 1024;

pub struct Marker<'a> {
    pub before: &'a [u8],
    pub frame: &'a [u8],
    pub after: &'a [u8],
}

/// An empty frame leaves the incomplete candidate in the remaining input.
/// Only accept base64 followed by the launcher's ST.
pub fn next_marker(bytes: &[u8]) -> Option<Marker<'_>> {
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
        if START_OR_END.starts_with(tail) || PAUSE.starts_with(tail) {
            return Some(partial());
        }
        let Some(payload) = tail
            .strip_prefix(START_OR_END)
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
        let len = tail.len() - suffix.len() + ST.len();
        if len > MAX_MARKER {
            continue;
        }
        if suffix.starts_with(ST) {
            return Some(Marker {
                before: &bytes[..i],
                frame: &tail[..len],
                after: &tail[len..],
            });
        }
        if ST.starts_with(suffix) {
            return Some(partial());
        }
    }
    None
}

pub fn valid_partial(bytes: &[u8]) -> bool {
    bytes.is_empty()
        || next_marker(bytes).is_some_and(|m| m.before.is_empty() && m.frame.is_empty())
}

impl Marker<'_> {
    /// Return true only when the active job ends and abandons its input.
    /// Let the grid validate the event and decide whether ownership changed.
    pub fn apply(
        &self,
        grid: &mut Grid,
        parser: &mut vte::Parser,
        interceptor: &mut KittyApcInterceptor,
    ) -> bool {
        let active = grid.agent_theme.launch.is_some();
        vte::Parser::new().advance(grid, self.frame);
        if !active || grid.agent_theme.launch.is_some() || !self.frame.starts_with(START_OR_END) {
            return false;
        }

        // A terminator would execute a partial OSC (e.g. clipboard access)
        // or dispatch a truncated DCS payload. Discard the unfinished input.
        *parser = vte::Parser::new();
        interceptor.reset();
        grid.ui_component_bytes = None;
        grid.nested_frame_bytes = None;
        grid.xtgettcap_bytes = None;
        if grid.sixel_grid.is_parsing() {
            grid.sixel_grid.cancel_image();
            // Sixel payload bytes suppress rendering until unhook, which cancellation skips.
            grid.mark_for_rerender();
        }
        true
    }
}
