//! XTGETTCAP (`DCS + q Pt ST`): report terminfo capabilities to the application.
//!
//! Panes run with a `TERM` that describes another terminal, so this is how a program learns what
//! Yinz itself supports, including over SSH. Only advertise what the parser implements.

use super::Grid;

enum Capability {
    /// Present, with no value.
    Flag,
    /// A string, or a number in decimal. Parameterized strings keep their `%` operators.
    Value(&'static str),
}

/// `TN` (the terminal's name) is deliberately unknown: the grid does not know the pane's `TERM`,
/// and any other name could send the program to a terminfo entry its host lacks.
fn capability(name: &str, styled_underlines: bool) -> Option<Capability> {
    use Capability::{Flag, Value};
    Some(match name {
        "Tc" => Flag,
        // Bits per color channel.
        "RGB" => Value("8"),
        "Co" | "colors" => Value("256"),
        "setrgbf" => Value("\u{1b}[38:2:%p1%d:%p2%d:%p3%dm"),
        "setrgbb" => Value("\u{1b}[48:2:%p1%d:%p2%d:%p3%dm"),
        "Su" if styled_underlines => Flag,
        "Smulx" if styled_underlines => Value("\u{1b}[4:%p1%dm"),
        "Setulc" if styled_underlines => {
            Value("\u{1b}[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm")
        },
        "smxx" => Value("\u{1b}[9m"),
        "rmxx" => Value("\u{1b}[29m"),
        "Ss" => Value("\u{1b}[%p1%d q"),
        // 0 restores the configured cursor shape.
        "Se" => Value("\u{1b}[0 q"),
        "Sync" => Value("\u{1b}[?2026%?%p1%{1}%-%tl%eh%;"),
        "indn" => Value("\u{1b}[%p1%dS"),
        "Ms" => Value("\u{1b}]52;%p1%s;%p2%s\u{7}"),
        _ => return None,
    })
}

impl Grid {
    /// Send one reply per requested name. Each repeats the name as the client wrote it, which
    /// is how clients match replies, failures included, to their requests.
    pub(super) fn answer_xtgettcap(&mut self, payload: &[u8]) {
        for name_hex in payload.split(|byte| *byte == b';') {
            let reply = match decode_hex_ascii(name_hex) {
                Some(name) => {
                    // Decoding succeeded, so this is only hex digits and safe to echo.
                    let name_hex = String::from_utf8_lossy(name_hex);
                    match capability(&name, self.styled_underlines) {
                        Some(Capability::Flag) => format!("\u{1b}P1+r{name_hex}\u{1b}\\"),
                        Some(Capability::Value(value)) => {
                            format!("\u{1b}P1+r{name_hex}={}\u{1b}\\", encode_hex_ascii(value))
                        },
                        None => format!("\u{1b}P0+r{name_hex}\u{1b}\\"),
                    }
                },
                // Echoing malformed input would let output type arbitrary bytes into the pane.
                None => "\u{1b}P0+r\u{1b}\\".to_owned(),
            };
            self.pending_messages_to_pty.push(reply.into_bytes());
        }
    }
}

fn decode_hex_ascii(hex: &[u8]) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = String::with_capacity(hex.len() / 2);
    for pair in hex.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        let byte = (high * 16 + low) as u8;
        if !byte.is_ascii_graphic() {
            return None;
        }
        out.push(byte as char);
    }
    Some(out)
}

fn encode_hex_ascii(value: &str) -> String {
    value
        .bytes()
        .map(|byte| format!("{:02X}", byte))
        .collect::<String>()
}
