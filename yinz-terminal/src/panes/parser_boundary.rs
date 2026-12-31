//! Conservative boundary tracking for vte 0.15. The parser has no public state accessor.
//! A migration is refused while a sequence or UTF-8 character is incomplete.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ParserBoundary {
    state: State,
    utf8: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) paused_launch: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) paused_interceptor: bool,
    // A short suffix can span reads. Keep it until we know whether to feed
    // the interrupted command or replay the bytes as ordinary shell output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) paused_bytes: Vec<u8>,
    // Reuse the short command prefix buffer for CSI reports and OSC colors.
    #[serde(rename = "osc_prefix", default, skip_serializing_if = "Vec::is_empty")]
    command_prefix: Vec<u8>,
    // Restore the count from the parser so legacy snapshots get the same limit.
    #[serde(skip)]
    osc_limit: vte::OscLimit,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    Dcs,
    Sixel,
    String,
}

impl ParserBoundary {
    pub fn restore_osc_limit(&mut self, parser: &mut vte::Parser) {
        self.osc_limit = parser.restore_osc_limit();
    }

    pub fn is_ground(&self) -> bool {
        matches!(self.state, State::Ground) && self.utf8.is_empty()
    }

    /// A Kitty upload can contain a full 4096-byte base64 chunk after
    /// its control fields. Extend the window only for an APC with a payload.
    pub(super) fn continuation_limit(
        &self,
        bytes: &[u8],
        interceptor: &super::kitty_graphics::KittyApcInterceptor,
    ) -> usize {
        const KITTY_CHUNK: usize = 4096;
        if bytes.len() < MAX_CONTINUATION {
            return MAX_CONTINUATION;
        }
        let start = &bytes[..MAX_CONTINUATION];
        if let Some(prefix) = interceptor.partial_capture() {
            if prefix[..prefix.len().min(MAX_CONTINUATION)].contains(&b';') {
                return KITTY_CHUNK + 2;
            }
        } else if !self.is_ground()
            || !matches!(
                (interceptor.pending_prefix(), start),
                (b"\x1b", [b'_', b'G', ..]) | (b"\x1b_", [b'G', ..])
            )
        {
            return MAX_CONTINUATION;
        }
        start
            .iter()
            .position(|&b| b == b';')
            .map_or(MAX_CONTINUATION, |i| i + 1 + KITTY_CHUNK + 2)
    }

    pub(super) fn continuation(
        &self,
        bytes: &[u8],
        interceptor: &super::kitty_graphics::KittyApcInterceptor,
        xtgettcap: bool,
    ) -> Continuation {
        use Continuation::*;
        let held = interceptor.pending_prefix();
        if let Some(payload) = interceptor.partial_capture() {
            if held == b"\x1b" {
                return if bytes.starts_with(b"\\") {
                    Complete
                } else {
                    Abandon
                };
            }
            return kitty_suffix(bytes, payload);
        }
        // The interceptor can hold either the first ESC or the ESC of ST.
        // Neither byte has reached the VTE boundary tracker yet.
        if !held.is_empty() {
            return match self.state {
                State::Osc => color_query(&self.command_prefix, &[held, bytes].concat()),
                State::Dcs | State::Sixel if held == b"\x1b" && bytes.starts_with(b"\\") => {
                    Complete
                },
                State::Ground => match [held, bytes].concat().as_slice() {
                    [0x1b, b']', rest @ ..] => color_query(&[], rest),
                    [0x1b, b'[', rest @ ..] => csi_suffix(&[], rest),
                    [0x1b, b'P', rest @ ..] => dcs_entry(rest),
                    [0x1b, b'_'] => More,
                    [0x1b, b'_', b'G', rest @ ..] => kitty_suffix(rest, &[]),
                    _ => Abandon,
                },
                _ => Abandon,
            };
        }
        match self.state {
            State::Osc => color_query(&self.command_prefix, bytes),
            State::Csi => csi_suffix(&self.command_prefix, bytes),
            State::DcsEntry => dcs_entry(bytes),
            State::DcsParam => sixel_header(bytes),
            State::Sixel => sixel_suffix(bytes),
            State::DcsIntermediate => capability_suffix(bytes, b"q"),
            State::Dcs if xtgettcap => capability_suffix(bytes, b""),
            State::Dcs => string_suffix(bytes, |_| false),
            State::Ground if !self.utf8.is_empty() && matches!(bytes[0], 0x80..=0xbf) => Complete,
            _ => Abandon,
        }
    }

    /// Kitty commands bypass `advance`. If VTE is between commands,
    /// the only suspended input was the intercepted command itself.
    pub fn finish_kitty_command(&mut self) {
        if self.is_ground() {
            self.paused_launch = None;
        }
    }

    pub fn advance(&mut self, bytes: &[u8]) {
        // An overflowing OSC ignores embedded escapes until BEL or ST.
        // Only skip ahead if no OSC can overflow before the last escape.
        let start = if matches!(self.state, State::Osc) || bytes.len() > vte::MAX_OSC_BYTES {
            0
        } else {
            bytes.iter().rposition(|&byte| byte == 0x1b).unwrap_or(0)
        };
        for &byte in &bytes[start..] {
            self.byte(byte);
            // Finishing the paused sequence or starting a fresh escape
            // releases its owner, even if this batch ends mid-command too.
            if self.paused_launch.is_some() && (self.is_ground() || byte == 0x1b) {
                self.paused_launch = None;
            }
        }
    }

    fn byte(&mut self, byte: u8) {
        if !self.utf8.is_empty() {
            self.utf8.push(byte);
            match std::str::from_utf8(&self.utf8) {
                Ok(_) => self.utf8.clear(),
                Err(error) if error.error_len().is_none() => {},
                Err(error) => {
                    let remainder = self.utf8
                        [error.valid_up_to() + error.error_len().unwrap_or_default()..]
                        .to_vec();
                    self.utf8.clear();
                    self.advance(&remainder);
                },
            }
            return;
        }
        if matches!(self.state, State::Osc) {
            match self.osc_limit.advance(byte) {
                vte::OscAction::Parse => {},
                vte::OscAction::Overflow | vte::OscAction::Ignore => return,
                vte::OscAction::EndDiscard => {
                    self.command_prefix.clear();
                    self.state = State::Ground;
                    return;
                },
            }
        }
        if byte == 0x1b {
            self.command_prefix.clear();
            self.state = State::Escape;
            return;
        }
        if matches!(byte, 0x18 | 0x1a) {
            self.command_prefix.clear();
            self.state = State::Ground;
            return;
        }
        self.state = match self.state {
            State::Ground => {
                if (0xc2..=0xf4).contains(&byte) {
                    self.utf8.push(byte);
                }
                State::Ground
            },
            State::Escape => match byte {
                b'[' => State::Csi,
                b']' => {
                    self.command_prefix.clear();
                    State::Osc
                },
                b'P' => State::DcsEntry,
                b'X' | b'^' | b'_' => State::String,
                0x20..=0x2f => State::EscapeIntermediate,
                0x30..=0x7e => State::Ground,
                _ => State::Escape,
            },
            State::EscapeIntermediate => match byte {
                0x30..=0x7e => State::Ground,
                _ => State::EscapeIntermediate,
            },
            State::Csi => match byte {
                0x40..=0x7e => {
                    self.command_prefix.clear();
                    State::Ground
                },
                _ => {
                    // A longer prefix cannot be one of the supported reports.
                    if self.command_prefix.len() <= b"?996".len() {
                        self.command_prefix.push(byte);
                    }
                    State::Csi
                },
            },
            State::Osc if byte == 7 => {
                self.command_prefix.clear();
                State::Ground
            },
            State::Osc => {
                if self.command_prefix.len() <= MAX_CONTINUATION {
                    self.command_prefix.push(byte);
                }
                State::Osc
            },
            State::DcsEntry => match byte {
                0x20..=0x2f => State::DcsIntermediate,
                0x30..=0x3f => State::DcsParam,
                b'q' => State::Sixel,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsEntry,
            },
            State::DcsParam => match byte {
                0x20..=0x2f => State::DcsIntermediate,
                0x3c..=0x3f => State::DcsIgnore,
                b'q' => State::Sixel,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsParam,
            },
            State::DcsIntermediate => match byte {
                0x30..=0x3f => State::DcsIgnore,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsIntermediate,
            },
            State::DcsIgnore => State::DcsIgnore,
            State::Dcs | State::Sixel if byte == 0x9c => State::Ground,
            State::Sixel => State::Sixel,
            State::Dcs => State::Dcs,
            State::String => State::String,
        };
    }
}

// PTY bytes carry no writer ID. Only continue recognizable commands, with
// bounded lookahead, so an open string cannot swallow a subsequent prompt.
const MAX_CONTINUATION: usize = 256;

pub(super) enum Continuation {
    More,
    Complete,
    ColorQuery,
    Abandon,
}

fn csi_suffix(prefix: &[u8], bytes: &[u8]) -> Continuation {
    let n = bytes
        .iter()
        .take_while(|&&b| matches!(b, b'0'..=b'9' | b';' | b':' | b'?'))
        .count();
    let params = [prefix, &bytes[..n]].concat();
    let report = [b"5".as_slice(), b"6", b"?996"].contains(&params.as_slice());
    match bytes.get(n) {
        Some(b'n') if report => Continuation::Complete,
        Some(b'm') if !params.contains(&b'?') => Continuation::Complete,
        None if !params.contains(&b'?') || b"?996".starts_with(&params) => Continuation::More,
        _ => Continuation::Abandon,
    }
}

fn dcs_entry(bytes: &[u8]) -> Continuation {
    if bytes.starts_with(b"+") {
        capability_suffix(bytes, b"+q")
    } else {
        sixel_header(bytes)
    }
}

fn sixel_header(bytes: &[u8]) -> Continuation {
    let n = bytes
        .iter()
        .take_while(|&&b| b.is_ascii_digit() || b == b';')
        .count();
    match &bytes[n..] {
        [] => Continuation::More,
        [b'q', payload @ ..] => sixel_suffix(payload),
        _ => Continuation::Abandon,
    }
}

fn sixel_suffix(bytes: &[u8]) -> Continuation {
    // Require the terminator as well as Sixel data, repeat, raster, color
    // and cursor commands. A prompt or a fresh escape abandons the image.
    string_suffix(
        bytes,
        |b| matches!(b, b'?'..=b'~' | b'0'..=b'9' | b';' | b'!'..=b'$' | b'-'),
    )
}

fn capability_suffix(bytes: &[u8], header: &[u8]) -> Continuation {
    if let Some(payload) = bytes.strip_prefix(header) {
        string_suffix(payload, |b| b.is_ascii_hexdigit() || b == b';')
    } else if header.starts_with(bytes) {
        Continuation::More
    } else {
        Continuation::Abandon
    }
}

fn kitty_suffix(bytes: &[u8], prefix: &[u8]) -> Continuation {
    // Kitty control keys are one letter followed by '='. Ordinary words
    // following a comma are shell output, even without a trailing space.
    if (prefix.is_empty() || prefix.ends_with(b","))
        && let [first, second, ..] = bytes
        && first.is_ascii_alphabetic()
        && *second != b'='
    {
        return Continuation::Abandon;
    }
    let mut payload = prefix[..prefix.len().min(MAX_CONTINUATION)].contains(&b';');
    string_suffix(bytes, |b| {
        if payload {
            return b.is_ascii_alphanumeric() || b"=+/".contains(&b);
        }
        payload = b == b';';
        b.is_ascii_alphanumeric() || b",=;+-".contains(&b)
    })
}

fn string_suffix(bytes: &[u8], mut accepts: impl FnMut(u8) -> bool) -> Continuation {
    let n = bytes.iter().take_while(|&&b| accepts(b)).count();
    match &bytes[n..] {
        [0x1b, b'\\', ..] | [0x9c, ..] => Continuation::Complete,
        [] | [0x1b] => Continuation::More,
        _ => Continuation::Abandon,
    }
}

fn color_query(prefix: &[u8], bytes: &[u8]) -> Continuation {
    use Continuation::*;
    if prefix.len() > MAX_CONTINUATION {
        return Abandon;
    }
    let n = bytes
        .iter()
        .position(|b| matches!(b, 7 | 0x1b))
        .unwrap_or(bytes.len());
    let body = [prefix, &bytes[..n]].concat();
    let terminated = match &bytes[n..] {
        [7, ..] | [0x1b, b'\\', ..] => true,
        [] | [0x1b] => false,
        _ => return Abandon,
    };
    for query in [b"10;?".as_slice(), b"11;?", b"10;?;?"] {
        if query.starts_with(&body) {
            return if !terminated {
                More
            } else if body == query {
                ColorQuery
            } else {
                Abandon
            };
        }
    }
    // OSC 4 can mix assignments with queries. Check completed pairs
    // with the same parsers as dispatch_osc, including the last pair at ST.
    use super::alacritty_functions::{parse_number, xparse_color};
    let Some(pairs) = body.strip_prefix(b"4;") else {
        return if !terminated && b"4;".starts_with(&body) {
            More
        } else {
            Abandon
        };
    };
    let mut fields = pairs.split(|&b| b == b';').peekable();
    while let Some(index) = fields.next() {
        if fields.peek().is_none() && !terminated && index.is_empty() {
            return More;
        }
        if parse_number(index).is_none() {
            return Abandon;
        }
        let Some(value) = fields.next() else {
            return if terminated { Abandon } else { More };
        };
        if !terminated && fields.peek().is_none() {
            return if b"?".starts_with(value)
                || b"rgb:".starts_with(value)
                || value
                    .strip_prefix(b"#")
                    .is_some_and(|v| v.len() <= 12 && v.iter().all(u8::is_ascii_hexdigit))
                || value.strip_prefix(b"rgb:").is_some_and(|v| {
                    v.len() <= 14 && v.iter().all(|b| b.is_ascii_hexdigit() || *b == b'/')
                }) {
                More
            } else {
                Abandon
            };
        }
        if value != b"?" && xparse_color(value).is_none() {
            return Abandon;
        }
    }
    Complete
}

#[cfg(test)]
#[path = "unit/parser_boundary.rs"]
mod tests;
