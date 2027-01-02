//! What a terminal sends for the keys that the user types, as keys.
use yinz_key_codec::{
    keyboard_parser::{KeyEventKind, KittyKeyboardParser, KittyParseOutcome},
    keys::{cast_termwiz_key, BareKey, KeyWithModifier},
    vendored::termwiz::input::{InputEvent, InputParser},
};

const ESC: u8 = 0x1b;
const PASTE: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Takes the sequences of keys apart, however they are split. Anything else that the terminal
/// sends, such as a paste, is no key and is dropped as a whole.
#[derive(Default)]
pub(crate) struct Decoder {
    /// What is not complete.
    bytes: Vec<u8>,
    pasting: bool,
    parser: InputParser,
}

impl Decoder {
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<KeyWithModifier> {
        self.bytes.extend_from_slice(bytes);
        let bytes = std::mem::take(&mut self.bytes);
        let (mut rest, mut keys) = (bytes.as_slice(), Vec::new());
        loop {
            if self.pasting {
                let end = rest.windows(PASTE_END.len()).position(|at| at == PASTE_END);
                let Some(end) = end else {
                    // The end can be split too.
                    rest = &rest[rest.len().saturating_sub(PASTE_END.len() - 1)..];
                    break;
                };
                rest = &rest[end + PASTE_END.len()..];
                self.pasting = false;
            }
            let Some(length) = length(rest) else { break };
            let (sequence, next) = rest.split_at(length);
            if sequence == PASTE {
                self.pasting = true;
            } else {
                keys.extend(self.key(sequence));
            }
            rest = next;
        }
        self.bytes = rest.to_vec();
        keys
    }

    /// Whether the last bytes are a key if nothing follows them soon. A terminal without the
    /// kitty keyboard protocol sends these for `Esc`, `Alt+[` and `Alt+O`.
    pub(crate) fn may_end(&self) -> bool {
        !self.pasting && matches!(self.bytes.as_slice(), [ESC] | [ESC, b'[' | b'O'])
    }

    /// Nothing followed.
    pub(crate) fn end(&mut self) -> Option<KeyWithModifier> {
        if !self.may_end() {
            return None;
        }
        let sequence = std::mem::take(&mut self.bytes);
        self.key(&sequence)
    }

    /// The key that a whole sequence stands for. None if it is none that Yinz knows.
    fn key(&mut self, sequence: &[u8]) -> Option<KeyWithModifier> {
        let kitty = match sequence {
            [ESC, b'[', _, ..] => KittyKeyboardParser::new().feed(sequence),
            // Cursor keys have this form in one mode of the terminal, and the other one elsewhere.
            [ESC, b'O', key] => KittyKeyboardParser::new().feed(&[ESC, b'[', *key]),
            _ => KittyParseOutcome::NoMatch,
        };
        match kitty {
            KittyParseOutcome::Complete(_, KeyEventKind::Release)
            | KittyParseOutcome::ModifierKey { .. } => return None,
            KittyParseOutcome::Complete(key, KeyEventKind::Press | KeyEventKind::Repeat) => {
                return Some(key)
            },
            KittyParseOutcome::Incomplete | KittyParseOutcome::NoMatch => {},
        }
        let mut events = Vec::new();
        self.parser.parse_with_consumed(
            sequence,
            |event, consumed| events.push((event, consumed)),
            false,
        );
        // This parser takes a sequence that it does not know for the characters in it.
        let whole = events.len() == 1;
        let (event, consumed) = events.pop()?;
        let Some(InputEvent::Key(event)) = event.filter(|_| whole && consumed == sequence.len())
        else {
            return None;
        };
        let key = cast_termwiz_key(event, sequence, |_| false)?;
        Some(match key.bare_key {
            // What Ctrl makes of the characters after Z.
            BareKey::Char(control @ '\x1c'..='\x1f') => {
                let character = char::from(control as u8 | 0x40);
                KeyWithModifier {
                    bare_key: BareKey::Char(character),
                    ..key
                }
                .with_ctrl_modifier()
            },
            _ => key,
        })
    }
}

/// How long the first sequence or character is. None if the rest of it has not come.
fn length(bytes: &[u8]) -> Option<usize> {
    match bytes {
        [] | [ESC] | [ESC, b'O'] => None,
        [ESC, b'[', rest @ ..] => {
            let end = rest.iter().position(|byte| !(0x20..0x40).contains(byte))?;
            // Anything but a final byte belongs to the next one.
            let final_byte = (0x40..0x7f).contains(&rest[end]);
            Some(2 + end + usize::from(final_byte))
        },
        [ESC, b'O', b'A'..=b'D' | b'F' | b'H' | b'P'..=b'S', ..] => Some(3),
        [ESC, ESC, ..] => Some(1),
        [ESC, rest @ ..] => Some(1 + character_length(rest)?),
        _ => character_length(bytes),
    }
}

/// A byte that starts no character counts as one.
fn character_length(bytes: &[u8]) -> Option<usize> {
    let start = &bytes[..bytes.len().min(4)];
    let valid = match std::str::from_utf8(start) {
        Ok(text) => text,
        Err(error) if error.valid_up_to() == 0 => return error.error_len().map(|_| 1),
        Err(error) => std::str::from_utf8(&start[..error.valid_up_to()]).unwrap_or_default(),
    };
    valid.chars().next().map(char::len_utf8)
}

#[cfg(test)]
#[path = "unit/decoder.rs"]
mod tests;
