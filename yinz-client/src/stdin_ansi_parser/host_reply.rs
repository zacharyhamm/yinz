//! Classifying host-terminal replies.
//!
//! Purely functional: each constructor takes the raw bytes of one reply and
//! decides whether it is something the client knows how to consume. Nothing
//! here touches parser state.

use crate::stdin_ansi_parser::SyncOutput;
use lazy_static::lazy_static;
use regex::Regex;
use serde::{Deserialize, Serialize};
use yinz_types::pane_size::SizeInPixels;
use {yinz_ipc::ipc::PixelDimensions, yinz_types::data::HostTerminalThemeMode};

/// A classified host-terminal reply received on stdin.
///
/// The variants track the reply types Yinz consumes for its own
/// synchronous render hot-path (pixel dims, bg/fg, palette registers,
/// sync-output support). Accumulated forwarded-query byte streams take
/// a separate path: they ride `ParseOutput::completed_forward` through
/// a dedicated input-instruction channel so they don't get co-mingled
/// with semantically-typed state updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostReply {
    PixelDimensions(PixelDimensions),
    BackgroundColor(String),
    ForegroundColor(String),
    ColorRegisters(Vec<(usize, String)>),
    SynchronizedOutput(Option<SyncOutput>),
    /// DSR 997 reply / unsolicited notification reporting the host
    /// terminal's color-palette theme mode (CSI 2031).
    HostTerminalThemeChanged(HostTerminalThemeMode),
    KittyGraphicsSupport(bool),
    /// Whether the keyboard flags this client pushed took effect.
    KittyKeyboardSupport(bool),
    SixelSupport(bool),
    /// DECRPM reply for SGR-Pixels mouse reports (mode 1016).
    PixelMouse {
        supported: bool,
        active: bool,
    },
    /// Whether the terminal reports its own visibility (DECRPM reply for mode 2033).
    VisibilityReportsSupport(bool),
    /// Whether the terminal's window is on screen (`CSI ? 999 ; 1|2 n`).
    WindowVisibility(bool),
}

impl HostReply {
    /// Replies about the client's own window. A forwarded query never asks for them, so a pane
    /// must not receive them.
    pub fn is_about_window_visibility(&self) -> bool {
        matches!(
            self,
            HostReply::VisibilityReportsSupport(_) | HostReply::WindowVisibility(_)
        )
    }
}

/// Retained alias for the pre-refactor type name used by other modules in
/// the client. New code should prefer `HostReply`; the alias keeps the
/// existing `InputInstruction::AnsiStdinInstructions(Vec<...>)` plumbing
/// stable during the migration.
pub type AnsiStdinInstruction = HostReply;

impl HostReply {
    /// Classify an OSC payload (the bytes between the `ESC ]` prefix and
    /// the ST/BEL terminator) into a known `HostReply`, if possible.
    pub fn from_osc_payload(payload: &[u8]) -> Option<HostReply> {
        lazy_static! {
            // OSC 10 (foreground) / OSC 11 (background) answer form:
            //   OSC 10 ; <color> ST        e.g. "10;rgb:ffff/ffff/ffff"
            //   OSC 11 ; <color> ST
            static ref FG_RE: Regex = Regex::new(r"^10;(.*)$").unwrap();
            static ref BG_RE: Regex = Regex::new(r"^11;(.*)$").unwrap();
            // OSC 4 ; N ; <color> — palette-register answer.
            static ref COLOR_REGISTER_RE: Regex = Regex::new(r"^4;(\d+);(.*)$").unwrap();
        }
        let s = std::str::from_utf8(payload).ok()?;
        if let Some(caps) = BG_RE.captures(s) {
            return Some(HostReply::BackgroundColor(caps[1].to_string()));
        }
        if let Some(caps) = FG_RE.captures(s) {
            return Some(HostReply::ForegroundColor(caps[1].to_string()));
        }
        if let Some(caps) = COLOR_REGISTER_RE.captures(s) {
            let index: usize = caps[1].parse().ok()?;
            let color = caps[2].to_string();
            return Some(HostReply::ColorRegisters(vec![(index, color)]));
        }
        None
    }

    /// Classify a CSI-based report (the full raw sequence including the
    /// leading `ESC [`) into a `HostReply`, if possible.
    ///
    /// Recognised final bytes: `t` (pixel-dims reply, `CSI 4/6 ; H ; W t`),
    /// `y` (DECRPM reply to `CSI ?2026$p` — sync-output support
    /// advertisement — or to `CSI ?1016$p`, pixel mouse reports), `u` (reply to `CSI ? u`, with the keyboard flags in effect).
    pub fn from_csi_report(raw: &[u8]) -> Option<HostReply> {
        let s = std::str::from_utf8(raw).ok()?;
        lazy_static! {
            // <ESC>[4;H;Wt or <ESC>[6;H;Wt
            static ref PIX_RE: Regex = Regex::new(r"^\u{1b}\[(\d+);(\d+);(\d+)t$").unwrap();
            // <ESC>[?2026;Ny — DECRPM reply for sync-output (VT mode 2026)
            static ref SYNC_RE: Regex = Regex::new(r"^\u{1b}\[\?2026;([0-4])\$y$").unwrap();
            // <ESC>[?1016;N$y — DECRPM reply for SGR-Pixels mouse reports
            static ref PIXEL_MOUSE_RE: Regex = Regex::new(r"^\u{1b}\[\?1016;([0-4])\$y$").unwrap();
            // <ESC>[?997;1n (dark) / <ESC>[?997;2n (light) — DSR 997 reply
            // to CSI ?996n, or unsolicited host-theme notification when
            // CSI ?2031h is enabled.
            static ref THEME_RE: Regex = Regex::new(r"^\u{1b}\[\?997;([12])n$").unwrap();
            // <ESC>[?2033;Ny, DECRPM reply for visibility reports (mode 2033)
            static ref VISIBILITY_MODE_RE: Regex =
                Regex::new(r"^\u{1b}\[\?2033;([0-4])\$y$").unwrap();
            // <ESC>[?999;1n (visible) / <ESC>[?999;2n (hidden), reply to CSI ?998n or a change
            // while mode 2033 is enabled.
            static ref VISIBILITY_RE: Regex = Regex::new(r"^\u{1b}\[\?999;([12])n$").unwrap();
        }
        if let Some(flags) = s.strip_prefix("\u{1b}[?").and_then(|s| s.strip_suffix('u')) {
            // Bit 1 is "disambiguate escape codes", which the client always asks for. A terminal
            // that knows the query but refused the flag answers without it.
            let flags: u32 = flags.parse().ok()?;
            return Some(HostReply::KittyKeyboardSupport(flags & 1 != 0));
        }
        if let Some(caps) = PIX_RE.captures(s) {
            let which: usize = caps[1].parse().ok()?;
            let first: usize = caps[2].parse().ok()?;
            let second: usize = caps[3].parse().ok()?;
            return match which {
                4 => Some(HostReply::PixelDimensions(PixelDimensions {
                    text_area_grid_size: None,
                    character_cell_size: None,
                    text_area_size: Some(SizeInPixels {
                        height: first,
                        width: second,
                    }),
                })),
                6 => Some(HostReply::PixelDimensions(PixelDimensions {
                    text_area_grid_size: None,
                    character_cell_size: Some(SizeInPixels {
                        height: first,
                        width: second,
                    }),
                    text_area_size: None,
                })),
                _ => None,
            };
        }
        if let Some(caps) = SYNC_RE.captures(s) {
            let code: usize = caps[1].parse().ok()?;
            return match code {
                1..=3 => Some(HostReply::SynchronizedOutput(Some(SyncOutput::Csi))),
                _ => Some(HostReply::SynchronizedOutput(None)),
            };
        }
        if let Some(caps) = PIXEL_MOUSE_RE.captures(s) {
            // 1 is set, 2 reset and 3 permanently set. 0 is unknown and 4 permanently reset.
            return Some(HostReply::PixelMouse {
                supported: matches!(&caps[1], "1" | "2" | "3"),
                active: matches!(&caps[1], "1" | "3"),
            });
        }
        if let Some(caps) = THEME_RE.captures(s) {
            let mode = match &caps[1] {
                "1" => HostTerminalThemeMode::Dark,
                "2" => HostTerminalThemeMode::Light,
                _ => return None,
            };
            return Some(HostReply::HostTerminalThemeChanged(mode));
        }
        if let Some(caps) = VISIBILITY_MODE_RE.captures(s) {
            let supported = matches!(&caps[1], "1" | "2" | "3");
            return Some(HostReply::VisibilityReportsSupport(supported));
        }
        if let Some(caps) = VISIBILITY_RE.captures(s) {
            return Some(HostReply::WindowVisibility(&caps[1] == "1"));
        }
        None
    }

    /// Classify a Primary Device Attributes reply (`CSI ? Ps ; Ps ... c`)
    /// into a Sixel-capability advertisement. Attribute `4` in the reply
    /// means the host terminal supports Sixel graphics.
    ///
    /// Replies that are not a primary-DA form (eg. secondary-DA `CSI > ... c`)
    /// yield `None` so they do not clobber the host capability state.
    pub fn sixel_support_from_primary_da(raw: &[u8]) -> Option<HostReply> {
        lazy_static! {
            static ref PRIMARY_DA_RE: Regex = Regex::new(r"^\u{1b}\[\?([0-9;]*)c$").unwrap();
        }
        let s = std::str::from_utf8(raw).ok()?;
        let caps = PRIMARY_DA_RE.captures(s)?;
        let supports_sixel = caps[1].split(';').any(|attribute| attribute == "4");
        Some(HostReply::SixelSupport(supports_sixel))
    }
}
