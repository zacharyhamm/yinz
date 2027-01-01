//! Classified representation of the host-terminal queries Yinz
//! forwards on behalf of apps running inside panes.
//!
//! The grid dispatcher already parses incoming OSC / CSI sequences
//! via `vte`; rather than stashing the raw bytes and re-parsing them
//! at the reply-synthesis stage, we capture the classification at
//! intercept time into a [`HostQuery`]. The pipeline from Grid →
//! Tab → Screen carries this enum; Screen's cache-fallback synthesis
//! matches on the variants directly (no byte-level regex). When we
//! have to actually send bytes on the wire (server → client → host
//! terminal), [`HostQuery::to_query_bytes`] re-derives them from the
//! enum.

/// The two OSC string terminators in common use. Apps that phrase
/// their query with one expect the reply to mirror it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscTerminator {
    /// `ESC \` (String Terminator, xterm-style).
    St,
    /// `BEL` (`\x07`).
    Bel,
}

impl OscTerminator {
    pub fn from_bell_terminated(bell_terminated: bool) -> Self {
        if bell_terminated {
            OscTerminator::Bel
        } else {
            OscTerminator::St
        }
    }

    pub fn as_bytes(self) -> &'static [u8] {
        match self {
            OscTerminator::St => b"\x1b\\",
            OscTerminator::Bel => b"\x07",
        }
    }
}

/// A whitelisted host-terminal query. Variants correspond one-to-one
/// with the entries Grid intercepts and pushes on
/// `pending_forwarded_queries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostQuery {
    /// `CSI 14 t` — text-area pixel dimensions.
    TextAreaPixelSize,
    /// `CSI 16 t` — character-cell pixel dimensions.
    CharacterCellPixelSize,
    /// `OSC 10 ; ? <term>` — default foreground colour. Pane grids answer the
    /// color queries themselves; the host-facing parsers still use them.
    DefaultForeground { terminator: OscTerminator },
    /// `OSC 11 ; ? <term>` — default background colour.
    DefaultBackground { terminator: OscTerminator },
    /// `OSC 4 ; N ; ? <term>` — palette register `N`.
    PaletteRegister {
        index: u8,
        terminator: OscTerminator,
    },
    ClipboardContent {
        selection: char,
        terminator: OscTerminator,
    },
    /// `CSI ? 996 n` — query the terminal's color-palette theme mode
    /// (light or dark). NOT forwarded to the host: shared applications
    /// are told the session's application baseline mode, never one
    /// viewer's report (see `docs/TERMINAL_COLORS.md`). The Screen
    /// handler short-circuits this variant: rather than writing to the
    /// wire it synthesises `\e[?997;{1|2}n` directly into the
    /// originating pane's pty.
    ColorPaletteMode,
    /// `CSI ? 998 n` — query whether anyone can see the pane. Like
    /// `ColorPaletteMode`, the Screen answers it and it never reaches the host.
    PaneVisibility,
}

impl HostQuery {
    /// Re-serialize this query as the byte sequence the host terminal
    /// expects. Used by the client when it writes the query to its
    /// stdout, and by tests that assert on wire shape.
    pub fn to_query_bytes(&self) -> Vec<u8> {
        match self {
            HostQuery::TextAreaPixelSize => b"\x1b[14t".to_vec(),
            HostQuery::CharacterCellPixelSize => b"\x1b[16t".to_vec(),
            HostQuery::DefaultForeground { terminator } => {
                let mut v = b"\x1b]10;?".to_vec();
                v.extend_from_slice(terminator.as_bytes());
                v
            },
            HostQuery::DefaultBackground { terminator } => {
                let mut v = b"\x1b]11;?".to_vec();
                v.extend_from_slice(terminator.as_bytes());
                v
            },
            HostQuery::PaletteRegister { index, terminator } => {
                let mut v = format!("\x1b]4;{};?", index).into_bytes();
                v.extend_from_slice(terminator.as_bytes());
                v
            },
            HostQuery::ClipboardContent {
                selection,
                terminator,
            } => {
                let mut v = format!("\x1b]52;{};?", selection).into_bytes();
                v.extend_from_slice(terminator.as_bytes());
                v
            },
            // These are answered locally by Yinz and never
            // sent on the wire. Returning empty bytes keeps the call
            // total without dirtying the wire format. Callers that
            // bypass `Screen::forward_host_query` for these variants
            // shouldn't be calling `to_query_bytes` on them at all.
            HostQuery::ColorPaletteMode | HostQuery::PaneVisibility => Vec::new(),
        }
    }

    pub fn empty_reply_bytes(&self) -> Vec<u8> {
        match self {
            HostQuery::ClipboardContent {
                selection,
                terminator,
            } => {
                let mut v = format!("\x1b]52;{};", selection).into_bytes();
                v.extend_from_slice(terminator.as_bytes());
                v
            },
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "unit/host_query_tests.rs"]
mod tests;
