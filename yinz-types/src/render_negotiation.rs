//! Revision 1 of the per-attachment structured render handshake.
use serde::{Deserialize, Serialize};

pub use crate::internal_ids::AttachmentGeneration;

pub const REVISION: u32 = 1;
pub const PANE_GRIDS: u32 = 256;
pub const GEOMETRY: u32 = 1;
pub const LINKS: u32 = 2;
pub const KITTY: u32 = 4;
pub const SIXEL: u32 = 8;
pub const SHIFTS: u32 = 16;
pub const SCROLL: u32 = 32;
pub const PANE_ASSOCIATIONS: u32 = 64;
/// The server accepts `ClientToServerMsg::TopRowCutout` from a native window. It
/// marks no frame content; an older server leaves it out, so the window never
/// sends it a message it cannot decode.
pub const DISPLAY_CUTOUT: u32 = 128;
/// The server lays its tab bar out over every row of a cutout, so the window may put
/// several rows beside it. Without this the window keeps one row there.
pub const DISPLAY_CUTOUT_ROWS: u32 = 512;
/// The window places the rows of a compact tab bar itself, so the bar can be compact by
/// default and under a cutout. Selected only with [`PANE_GRIDS`], whose entries mark the bar.
pub const COMPACT_TAB_BAR: u32 = 1024;
/// With `PANE_GRIDS`: the server steps a pane through every `structured_render::TextScale`. A
/// server without it knows compact and normal text alone, and rejects a request for a step.
pub const PANE_TEXT_SCALES: u32 = 2048;
/// With `PANE_GRIDS`: the window draws pane titles from `structured_render::TitleRows`, in cells
/// of the tab bar's text size.
pub const PANE_TITLES: u32 = 4096;
/// The server reports handled input with `structured_render::FrameView::input_ack`, so that a
/// window which draws typed text early learns when the program ignored a key. Needs frame
/// version 4.
pub const INPUT_ACKS: u32 = 8192;
/// With `PANE_GRIDS`: the server takes a cutout without columns, the top rows that a window without
/// a notch draws as a tall tab bar, and says with `structured_render::PaneGrid::tab_groups` that it
/// needs one more for the groups.
pub const TALL_TABS: u32 = 16384;
/// With [`INPUT_ACKS`]: the server accepts `ClientToServerMsg::PredictiveEcho`, to tell plugins
/// whether the window draws typed text early.
pub const ECHO_REPORTS: u32 = 32768;
/// The server accepts `ClientToServerMsg::PointerLeft` from a native window, to end the hover of a
/// pointer that is no longer over it. It marks no frame content.
pub const POINTER_LEAVE: u32 = 65536;
/// Independent checksummed Zstandard frames on a known QUIC forward.
pub const QUIC_ZSTD: u32 = 1 << 17;
/// A complete viewer navigation snapshot on native pane-grid frames.
pub const NAVIGATION: u32 = 1 << 18;
/// The window reserves Ctrl+wheel for text sizing even without pane grids. Omit it
/// from pane resize hints.
pub const CTRL_WHEEL_TEXT_SIZE: u32 = 1 << 19;
/// The server accepts `ClientToServerMsg::WindowVisibility` from a native window. It marks no frame
/// content.
pub const WINDOW_VISIBILITY: u32 = 1 << 20;
/// Each frame lists the panes with header rows, see `structured_render::FrameView::pane_headers`.
/// Without this a window cannot tell which panes have them. Needs frame version 4.
pub const PANE_HEADERS: u32 = 1 << 21;
/// The server scrolls by `mouse::MouseEvent::wheel_lines`. An older server would scroll three lines
/// for any count. It marks no frame content.
pub const WHEEL_LINES: u32 = 1 << 22;
/// The server accepts `ClientToServerMsg::AppPane` from a native window, and answers in each frame
/// with `structured_render::FrameView::app_panes`. Needs frame version 4.
pub const APP_PANES: u32 = 1 << 23;
/// The server says with `structured_render::FrameView::locked` whether the client is in Locked
/// mode, so that the window can leave its shortcuts to an app in a pane. Needs frame version 4.
pub const LOCKED_MODE: u32 = 1 << 24;
/// With [`APP_PANES`]: the server says with `structured_render::FrameView::app_keys` which keys Yinz
/// takes, so that the window can give every other key to its own app. It accepts
/// `ClientToServerMsg::AppKeys` from the window.
pub const APP_KEYS: u32 = 1 << 25;
pub const INLINE: u32 = 1;
pub const SHARED: u32 = 2;
/// Portable Kitty images split into ACK-paced transfer chunks. Selected only with Kitty,
/// and optional on acceptance so a reader still accepts an older server's agreement.
pub const CHUNKED: u32 = 4;
/// What a server selected before row shifts and scroll metadata were produced. The legacy
/// boolean profile and older shipped readers reject scroll records, so they keep this set.
const LEGACY: u32 = GEOMETRY | LINKS | KITTY | SIXEL;
const PRODUCED: u32 = LEGACY
    | SHIFTS
    | SCROLL
    | PANE_ASSOCIATIONS
    | DISPLAY_CUTOUT
    | DISPLAY_CUTOUT_ROWS
    | POINTER_LEAVE
    | WINDOW_VISIBILITY
    | WHEEL_LINES;
const READABLE: u32 = PRODUCED
    | PANE_GRIDS
    | COMPACT_TAB_BAR
    | PANE_TEXT_SCALES
    | PANE_TITLES
    | INPUT_ACKS
    | TALL_TABS
    | ECHO_REPORTS
    | QUIC_ZSTD
    | NAVIGATION
    | CTRL_WHEEL_TEXT_SIZE
    | PANE_HEADERS
    | APP_PANES
    | LOCKED_MODE
    | APP_KEYS;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaProof {
    pub root: String,
    pub basename: String,
    pub challenge: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub versions: Vec<u32>,
    pub features: u32,
    pub media: u32,
    pub proof: Option<MediaProof>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Offer(Offer),
    Withdraw,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Selected(Agreement),
    Rejected(String),
    Withdrawn(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    pub version: u32,
    pub features: u32,
    pub media: u32,
    pub proof_response: Vec<u8>,
}

impl Default for Agreement {
    // The shipped boolean client expects the sections implemented before shifts and scroll
    // metadata, and cannot prove a shared root. It rejects scroll records, so it never gets them.
    fn default() -> Self {
        Self {
            version: crate::structured_render::WIRE_VERSION.into(),
            features: LEGACY,
            media: INLINE,
            proof_response: Vec::new(),
        }
    }
}

impl Offer {
    pub fn reader(proof: Option<MediaProof>) -> Self {
        Self {
            versions: vec![4, 3, 2],
            features: PRODUCED & !PANE_ASSOCIATIONS,
            media: INLINE | CHUNKED | if proof.is_some() { SHARED } else { 0 },
            proof,
        }
    }

    pub fn select(&self, response: Option<Vec<u8>>) -> Result<Agreement, String> {
        self.intersect(
            &[crate::structured_render::WIRE_VERSION.into()],
            READABLE,
            response,
            true,
        )
    }

    // `chunked` says whether the writer produces transfer chunks, as `response` says
    // whether it proved the shared root. Both are optional for a reader to accept.
    fn intersect(
        &self,
        writable: &[u32],
        supported: u32,
        response: Option<Vec<u8>>,
        chunked: bool,
    ) -> Result<Agreement, String> {
        let version = writable
            .iter()
            .copied()
            .filter(|v| self.versions.contains(v))
            .max()
            .ok_or_else(|| {
                const MAX_DISPLAYED: usize = 8;
                let shown = &self.versions[..self.versions.len().min(MAX_DISPLAYED)];
                let omitted = self.versions.len() - shown.len();
                let remainder = if omitted == 0 {
                    String::new()
                } else {
                    format!(" (+{omitted} more)")
                };
                format!(
                    "no common native frame version: offered {shown:?}{remainder}, writable {writable:?}"
                )
            })?;
        let mut features = self.features & supported;
        if features & GEOMETRY == 0 || self.media & INLINE == 0 {
            features &= !(KITTY | SIXEL);
        }
        if features & GEOMETRY == 0 || version < 3 {
            features &= !SCROLL;
        }
        if features & GEOMETRY == 0 || version < 4 {
            features &= !(PANE_ASSOCIATIONS | PANE_GRIDS | PANE_HEADERS | APP_PANES);
        }
        if version < 4 {
            features &= !(INPUT_ACKS | LOCKED_MODE);
        }
        if features & APP_PANES == 0 {
            features &= !APP_KEYS;
        }
        if features & INPUT_ACKS == 0 {
            features &= !ECHO_REPORTS;
        }
        if features & PANE_GRIDS == 0 {
            features &=
                !(COMPACT_TAB_BAR | PANE_TEXT_SCALES | PANE_TITLES | TALL_TABS | NAVIGATION);
        }
        let mut media = if features & (KITTY | SIXEL) != 0 {
            INLINE
        } else {
            0
        };
        let proof_response = response
            .filter(|_| features & KITTY != 0 && self.media & SHARED != 0 && self.proof.is_some())
            .unwrap_or_default();
        if !proof_response.is_empty() {
            media |= SHARED;
        }
        if chunked && features & KITTY != 0 && self.media & CHUNKED != 0 {
            media |= CHUNKED;
        }
        Ok(Agreement {
            version,
            features,
            media,
            proof_response,
        })
    }

    pub fn accepts(&self, agreement: &Agreement, expected: Option<&[u8]>) -> bool {
        if agreement.features & !READABLE != 0 || agreement.media & !self.media != 0 {
            return false;
        }
        let proof = if agreement.media & SHARED != 0 {
            if expected != Some(agreement.proof_response.as_slice())
                || agreement.proof_response.is_empty()
            {
                return false;
            }
            Some(agreement.proof_response.clone())
        } else {
            None
        };
        self.intersect(
            &[agreement.version],
            agreement.features,
            proof,
            agreement.media & CHUNKED != 0,
        )
        .as_ref()
            == Ok(agreement)
    }
}

#[cfg(test)]
#[path = "unit/render_negotiation.rs"]
mod tests;
