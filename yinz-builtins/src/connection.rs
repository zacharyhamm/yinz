//! The icon that both bars show after the host name to a client over SSH, and what they say about its
//! connection while the pointer is on it.

use std::ops::Range;

use yinz_plugin_sdk::types::data::ModeInfo;

pub(crate) const ICON: &str = "🌐";
/// The icon with the blank after it. The pointer can be on either.
pub(crate) const MARK: &str = "🌐 ";
pub(crate) const ICON_COLS: usize = 2;
pub(crate) const MARK_COLS: usize = ICON_COLS + 1;

/// How a client over SSH is connected. A part that the client did not report is `None`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Connection {
    over_quic: Option<bool>,
    predictive_echo: Option<bool>,
}

impl Connection {
    /// Moves the connection out of a client's mode. A shared bar keeps one mode for all its clients,
    /// so that cannot hold it. There is none for a local client, or for one that did not say.
    pub(crate) fn take(mode: &mut ModeInfo) -> Option<Self> {
        let connection = Self {
            over_quic: mode.over_quic.take(),
            predictive_echo: mode.predictive_echo.take(),
        };
        (mode.over_ssh.take() == Some(true)).then_some(connection)
    }

    /// The text of the tooltip, with a blank on both sides.
    pub(crate) fn tooltip(self) -> String {
        let transport = match self.over_quic {
            Some(true) => "QUIC",
            Some(false) => "SSH only",
            None => "SSH",
        };
        match self.predictive_echo {
            Some(true) => format!(" {transport} · echo prediction on "),
            Some(false) => format!(" {transport} · echo prediction off "),
            None => format!(" {transport} "),
        }
    }
}

/// The first column of a tooltip this wide: right after the mark, or as far before that as it must be
/// to end within these columns.
pub(crate) fn tooltip_start(mark: &Range<usize>, width: usize, within: &Range<usize>) -> usize {
    mark.end
        .min(within.end.saturating_sub(width))
        .max(within.start)
}

/// Moves the cursor to a cell of the bar, counted from 0.
pub(crate) fn move_to(row: usize, column: usize) -> String {
    format!("\x1b[{};{}H", row + 1, column + 1)
}
