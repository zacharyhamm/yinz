//! A shell can foreground a running job between any two bytes, even inside
//! a CSI, a UTF-8 character or a graphics command. Consume the launcher's
//! ownership and resolution OSCs in stream order, outside the application parsers.
use super::Grid;
use crate::panes::kitty_graphics::KittyApcInterceptor;
use crate::panes::parser_boundary::{Continuation, ParserBoundary};
use std::borrow::Cow;
use yinz_types::agent::theme::{AgentThemeEvent, MAX_SNAPSHOT_BYTES};

const START_OR_END: &[u8] = b"\x1b]777;yinz-agent-theme;";
const PAUSE: &[u8] = b"\x1b]777;yinz-agent-theme-pause;";
const RESOLVED: &[u8] = b"\x1b]777;yinz-agent-theme-resolved;";
const ST: &[u8] = b"\x1b\\";
// Pending markers only carry a launch ID and a provider name. Leave large
// legacy snapshots and other OSCs to the ordinary parser.
const MAX_MARKER: usize = 1024;
const MAX_REPLY: usize = RESOLVED.len() + MAX_SNAPSHOT_BYTES.div_ceil(3) * 4 + ST.len();

fn base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
}

/// A fragmented reply can span many reads. Scan only the new payload
/// until the terminator or an invalid byte requires a full parse.
pub fn extend_reply(partial: &mut Vec<u8>, bytes: &[u8]) -> bool {
    if partial.starts_with(RESOLVED)
        && !partial.ends_with(b"\x1b")
        && partial.len() + bytes.len() + ST.len() <= MAX_REPLY
        && bytes.iter().copied().all(base64_byte)
    {
        partial.extend_from_slice(bytes);
        return true;
    }
    false
}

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
        if [START_OR_END, PAUSE, RESOLVED]
            .iter()
            .any(|prefix| prefix.starts_with(tail))
        {
            return Some(partial());
        }
        let Some((payload, limit)) = tail
            .strip_prefix(START_OR_END)
            .or_else(|| tail.strip_prefix(PAUSE))
            .map(|payload| (payload, MAX_MARKER))
            .or_else(|| {
                tail.strip_prefix(RESOLVED)
                    .map(|payload| (payload, MAX_REPLY))
            })
        else {
            continue;
        };
        let n = payload
            .iter()
            .take(limit)
            .take_while(|&&b| base64_byte(b))
            .count();
        let suffix = &payload[n..];
        let len = tail.len() - suffix.len() + ST.len();
        if len > limit {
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

pub(super) fn decode_event(encoded: &[u8]) -> Option<AgentThemeEvent> {
    use base64::Engine;
    if encoded.len() > MAX_SNAPSHOT_BYTES * 2 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let event: AgentThemeEvent = serde_json::from_slice(&bytes).ok()?;
    event.valid().then_some(event)
}

impl Marker<'_> {
    /// A paused job can still own an unfinished sequence after its palette
    /// has left the foreground. Only its own end may discard that sequence.
    pub fn apply(
        &self,
        grid: &mut Grid,
        parser: &mut vte::Parser,
        interceptor: &mut KittyApcInterceptor,
        boundary: &mut ParserBoundary,
    ) -> bool {
        if parser.is_discarding_osc() {
            // The frame's ST ends the oversized OSC, including any pending APC prefix.
            interceptor.reset();
            parser.advance(grid, self.frame);
            boundary.advance(self.frame);
            // Only the foreground launch can hand control back to the shell here.
            let pause = self.frame.strip_prefix(PAUSE);
            if let Some(active) = &grid.agent_theme.launch
                && let Some(encoded) = pause.or_else(|| self.frame.strip_prefix(START_OR_END))
                && let Some(event) = encoded.strip_suffix(ST).and_then(decode_event)
                && event.launch_id == active.launch_id
            {
                if pause.is_some() {
                    grid.agent_theme.pause(&event.launch_id, grid.style);
                } else if event.snapshot.is_none() {
                    grid.apply_agent_theme_event(event);
                }
            }
            return true;
        }
        let Some(encoded) = self.frame.strip_prefix(START_OR_END) else {
            let active = grid.agent_theme.launch.is_some();
            vte::Parser::new().advance(grid, self.frame);
            if active
                && grid.agent_theme.launch.is_none()
                && (!boundary.is_ground() || !interceptor.is_in_ground_state())
            {
                boundary.paused_interceptor = !interceptor.is_in_ground_state();
                boundary.paused_launch = grid
                    .agent_theme
                    .paused
                    .last()
                    .map(|(a, _)| a.launch_id.clone());
            }
            return false;
        };
        let Some(event) = encoded.strip_suffix(ST).and_then(decode_event) else {
            return false;
        };
        if event.snapshot.is_some() {
            // A different job cannot continue the suspended job's command.
            let refresh = boundary
                .paused_launch
                .as_ref()
                .is_some_and(|id| id != &event.launch_id)
                && grid.discard_partial_input(parser, interceptor, boundary, true);
            boundary.paused_launch = None;
            grid.apply_agent_theme_event(event);
            return refresh;
        }
        let owns_input = grid
            .agent_theme
            .launch
            .as_ref()
            .map(|a| &a.launch_id)
            .or(boundary.paused_launch.as_ref())
            == Some(&event.launch_id);
        let paused_end = grid.agent_theme.launch.is_none();
        grid.apply_agent_theme_event(event);
        if !owns_input {
            return false;
        }

        // An ESC held back by the interceptor since the pause belongs
        // to the next command. VTE has not seen it yet.
        let shell_escape = paused_end && boundary.paused_bytes == b"\x1b";
        let refresh = grid.discard_partial_input(
            parser,
            interceptor,
            boundary,
            !paused_end || boundary.paused_interceptor,
        );
        if shell_escape {
            interceptor.advance(0x1b);
        }
        refresh
    }
}

impl Grid {
    /// Live input and read-ahead must make the same decision before either
    /// the Kitty interceptor or VTE can consume bytes from the shell.
    pub fn prepare_application_input<'a>(
        &mut self,
        parser: &mut vte::Parser,
        interceptor: &mut KittyApcInterceptor,
        boundary: &mut ParserBoundary,
        bytes: &'a [u8],
    ) -> (Cow<'a, [u8]>, bool) {
        if bytes.is_empty() {
            return (Cow::Borrowed(bytes), false);
        }
        let input = if boundary.paused_bytes.is_empty() {
            Cow::Borrowed(bytes)
        } else {
            let mut joined = std::mem::take(&mut boundary.paused_bytes);
            joined.extend_from_slice(bytes);
            Cow::Owned(joined)
        };
        if boundary.paused_launch.is_none() {
            return (input, false);
        }
        let limit = boundary.continuation_limit(&input, interceptor);
        let lookahead = &input[..input.len().min(limit)];
        match boundary.continuation(lookahead, interceptor, self.xtgettcap_bytes.is_some()) {
            Continuation::More if input.len() < limit => {
                boundary.paused_bytes = input.into_owned();
                return (Cow::Borrowed(&[]), false);
            },
            Continuation::Abandon | Continuation::More => {
                let refresh = self.discard_partial_input(parser, interceptor, boundary, true);
                return (input, refresh);
            },
            Continuation::ColorQuery => {
                self.agent_theme.paused_query = boundary.paused_launch.take();
            },
            Continuation::Complete => {},
        }
        (input, false)
    }

    fn discard_partial_input(
        &mut self,
        parser: &mut vte::Parser,
        interceptor: &mut KittyApcInterceptor,
        boundary: &mut ParserBoundary,
        reset_interceptor: bool,
    ) -> bool {
        // A terminator would execute a partial OSC (e.g. clipboard access)
        // or dispatch a truncated DCS payload. Discard the unfinished input.
        *parser = vte::Parser::new();
        if reset_interceptor {
            if interceptor.partial_capture().is_some() {
                self.abandon_kitty_apc();
            }
            interceptor.reset();
        }
        self.ui_component_bytes = None;
        self.nested_frame_bytes = None;
        self.xtgettcap_bytes = None;
        if self.sixel_grid.is_parsing() {
            self.sixel_grid.cancel_image();
            // Sixel payload bytes suppress rendering until unhook, which cancellation skips.
            self.mark_for_rerender();
        }
        let refresh_web = !boundary.is_ground();
        *boundary = ParserBoundary::default();
        refresh_web
    }
}
