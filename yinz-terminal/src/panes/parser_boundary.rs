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
    // Only enough to recognize OSC 10/11 queries across reads and migration.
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

    /// A background job can continue a query without a resume marker. Match
    /// only a query (possibly still fragmented), never a set or a title.
    fn continues_color_query(&self, bytes: &[u8]) -> bool {
        [b"10;?".as_slice(), b"11;?", b"10;?;?"]
            .iter()
            .any(|query| {
                let Some(rest) = query.strip_prefix(self.osc_prefix.as_slice()) else {
                    return false;
                };
                rest.starts_with(bytes)
                    || bytes
                        .strip_prefix(rest)
                        .is_some_and(|tail| tail.starts_with(b"\x07") || tail.starts_with(b"\x1b"))
            })
    }

    /// An immediate resume can finish an OSC. Intervening shell output
    /// must not become title or clipboard data, even before the job exits.
    pub fn abandon_paused_osc(&mut self, parser: &mut vte::Parser, next: &[u8]) -> bool {
        if self.paused_launch.is_some()
            && matches!(self.state, State::Osc)
            && (next.is_empty() || !self.continues_color_query(next))
        {
            *self = Self::default();
            *parser = vte::Parser::new();
            return true;
        }
        false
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
                // One byte longer than the longest recognized query.
                if self.osc_prefix.len() < 7 {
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

#[cfg(test)]
#[path = "unit/parser_boundary.rs"]
mod tests;
