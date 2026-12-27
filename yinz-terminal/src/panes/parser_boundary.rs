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
    // Only enough to recognize color queries across reads and migration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    osc_prefix: Vec<u8>,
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
    String,
}

impl ParserBoundary {
    pub fn is_ground(&self) -> bool {
        matches!(self.state, State::Ground) && self.utf8.is_empty()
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
            return kitty_suffix(bytes, payload.is_empty() || payload.ends_with(b","));
        }
        // The interceptor can hold either the first ESC or the ESC of ST.
        // Neither byte has reached the VTE boundary tracker yet.
        if !held.is_empty() {
            return match self.state {
                State::Osc => color_query(&self.osc_prefix, &[held, bytes].concat()),
                State::Dcs if held == b"\x1b" && bytes.starts_with(b"\\") => Complete,
                State::Ground => match [held, bytes].concat().as_slice() {
                    [0x1b, b']', rest @ ..] => color_query(&[], rest),
                    [0x1b, b'[', rest @ ..] => sgr_suffix(rest),
                    [0x1b, b'P', rest @ ..] => capability_suffix(rest, b"+q"),
                    [0x1b, b'_'] => More,
                    [0x1b, b'_', b'G', rest @ ..] => kitty_suffix(rest, true),
                    _ => Abandon,
                },
                _ => Abandon,
            };
        }
        match self.state {
            State::Osc => color_query(&self.osc_prefix, bytes),
            State::Csi => sgr_suffix(bytes),
            State::DcsEntry => capability_suffix(bytes, b"+q"),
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
        for &byte in bytes {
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
        if byte == 0x1b {
            self.osc_prefix.clear();
            self.state = State::Escape;
            return;
        }
        if matches!(byte, 0x18 | 0x1a) {
            self.osc_prefix.clear();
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
                    self.osc_prefix.clear();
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
                0x40..=0x7e => State::Ground,
                _ => State::Csi,
            },
            State::Osc if byte == 7 => {
                self.osc_prefix.clear();
                State::Ground
            },
            State::Osc => {
                if self.osc_prefix.len() <= MAX_CONTINUATION {
                    self.osc_prefix.push(byte);
                }
                State::Osc
            },
            State::DcsEntry => match byte {
                0x20..=0x2f => State::DcsIntermediate,
                0x30..=0x3f => State::DcsParam,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsEntry,
            },
            State::DcsParam => match byte {
                0x20..=0x2f => State::DcsIntermediate,
                0x3c..=0x3f => State::DcsIgnore,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsParam,
            },
            State::DcsIntermediate => match byte {
                0x30..=0x3f => State::DcsIgnore,
                0x40..=0x7e => State::Dcs,
                _ => State::DcsIntermediate,
            },
            State::DcsIgnore => State::DcsIgnore,
            State::Dcs if byte == 0x9c => State::Ground,
            State::Dcs => State::Dcs,
            State::String => State::String,
        };
    }
}

// PTY bytes carry no writer ID. Only continue recognizable commands, with
// bounded lookahead, so an open string cannot swallow a subsequent prompt.
pub(super) const MAX_CONTINUATION: usize = 256;

pub(super) enum Continuation {
    More,
    Complete,
    ColorQuery,
    Abandon,
}

fn sgr_suffix(bytes: &[u8]) -> Continuation {
    match bytes
        .iter()
        .find(|&&b| !matches!(b, b'0'..=b'9' | b';' | b':'))
    {
        None => Continuation::More,
        Some(b'm') => Continuation::Complete,
        _ => Continuation::Abandon,
    }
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

fn kitty_suffix(bytes: &[u8], at_key: bool) -> Continuation {
    // Kitty control keys are one letter followed by '='. Ordinary words
    // following a comma are shell output, even without a trailing space.
    if at_key
        && let [first, second, ..] = bytes
        && first.is_ascii_alphabetic()
        && *second != b'='
    {
        return Continuation::Abandon;
    }
    string_suffix(bytes, |b| {
        b.is_ascii_alphanumeric() || b",=;/+-".contains(&b)
    })
}

fn string_suffix(bytes: &[u8], accepts: impl Fn(u8) -> bool) -> Continuation {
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
    // OSC 4 accepts multiple index/query pairs in one command.
    let Some(mut rest) = body.strip_prefix(b"4") else {
        return Abandon;
    };
    loop {
        if rest.is_empty() {
            return if terminated { Abandon } else { More };
        }
        let Some(index) = rest.strip_prefix(b";") else {
            return Abandon;
        };
        if index.is_empty() && !terminated {
            return More;
        }
        let digits = index.iter().take_while(|b| b.is_ascii_digit()).count();
        if super::alacritty_functions::parse_number(&index[..digits]).is_none() {
            return Abandon;
        }
        let tail = &index[digits..];
        let Some(after) = tail.strip_prefix(b";?") else {
            return if !terminated && b";?".starts_with(tail) {
                More
            } else {
                Abandon
            };
        };
        if after.is_empty() && terminated {
            return Complete;
        }
        rest = after;
    }
}

#[cfg(test)]
#[path = "unit/parser_boundary.rs"]
mod tests;
