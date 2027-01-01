//! Visibility reports (DEC private mode 2033): a program learns whether anyone can see its pane.
//!
//! The grid parses the mode and keeps what the program was told. Only the screen knows which panes
//! the attached clients show, so it answers the query and sends the reports.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneVisibility {
    Visible,
    Hidden,
}

impl PaneVisibility {
    /// The answer to `CSI ? 998 n`, which is also the unsolicited report.
    pub fn report(self) -> Vec<u8> {
        match self {
            Self::Visible => b"\x1b[?999;1n".to_vec(),
            Self::Hidden => b"\x1b[?999;2n".to_vec(),
        }
    }
}

/// Mode 2033 of one terminal. Also what a live update or a pane move carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibilityReports {
    #[serde(default)]
    pub enabled: bool,
    /// What the program was last told, by an answer or a report. Kept while the mode is off: a
    /// program that read "hidden" before it set the mode must still hear that it is visible.
    #[serde(default)]
    pub last: Option<PaneVisibility>,
}

impl VisibilityReports {
    pub(super) fn is_unused(&self) -> bool {
        *self == Self::default()
    }
}
