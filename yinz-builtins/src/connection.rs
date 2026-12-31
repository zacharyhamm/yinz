//! The icon that both bars show after the host name to a client over SSH, and what they say about its
//! connection while the pointer is on it.

use std::{collections::BTreeMap, ops::Range};

use yinz_plugin_sdk::types::{
    data::{CutoutColumns, ModeInfo},
    tab_bar::{cell_width, QuicStats},
};

use crate::tab_bar::Viewer;

pub(crate) const ICON: &str = "🌐";
/// The icon with the blank after it. The pointer can be on either.
pub(crate) const MARK: &str = "🌐 ";
pub(crate) const ICON_COLS: usize = 2;
pub(crate) const MARK_COLS: usize = ICON_COLS + 1;

/// How a client over SSH is connected. A part that the client did not report is `None`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Connection {
    pub(crate) top_cutout: Option<CutoutColumns>,
    over_quic: Option<bool>,
    predictive_echo: Option<bool>,
    showing_stats: bool,
    stats: Option<QuicStats>,
}

impl Connection {
    /// A shared bar keeps one mode for all its clients. Keep the viewer's cutout with
    /// the connection and preserve live measurements across mode and prediction changes.
    pub(crate) fn update(
        connections: &mut BTreeMap<Viewer, Self>,
        viewer: Viewer,
        mode: &mut ModeInfo,
    ) -> bool {
        let over_quic = mode.over_quic.take();
        let predictive_echo = mode.predictive_echo.take();
        if mode.over_ssh.take() != Some(true) {
            return connections.remove(&viewer).is_some();
        }
        let live = connections.get(&viewer).filter(|_| over_quic == Some(true));
        let next = Self {
            top_cutout: mode.top_cutout,
            over_quic,
            predictive_echo,
            showing_stats: live.is_some_and(|c| c.showing_stats),
            stats: live.and_then(|c| c.stats),
        };
        connections.insert(viewer, next) != Some(next)
    }

    /// Let the window know when to send measurements. A new hover starts with no stale sample.
    pub(crate) fn request_stats(&mut self, tooltip: bool) -> bool {
        self.showing_stats = tooltip && self.over_quic == Some(true);
        if !self.showing_stats {
            self.stats = None;
        }
        self.showing_stats
    }

    pub(crate) fn receive_stats(&mut self, payload: &str) -> bool {
        if !self.showing_stats {
            return false;
        }
        let Ok(stats) = serde_json::from_str::<QuicStats>(payload) else {
            return false;
        };
        self.stats.replace(stats) != Some(stats)
    }

    /// The uninterrupted columns on the mark's side of this viewer's cutout.
    pub(crate) fn tooltip_columns(&self, mark: &Range<usize>, cols: usize) -> Option<Range<usize>> {
        let gap = self.top_cutout.and_then(|gap| gap.within(0, cols));
        match gap.filter(|gap| !gap.hides_nothing()) {
            Some(gap) if mark.start < gap.start => Some(0..gap.start),
            Some(gap) if mark.end > gap.end => Some(gap.end..cols),
            Some(_) => None,
            None => Some(0..cols),
        }
    }

    /// The text of the tooltip, with a blank on both sides.
    pub(crate) fn tooltip(self, cols: usize) -> String {
        let transport = match self.over_quic {
            Some(true) => "QUIC",
            Some(false) => "SSH only",
            None => "SSH",
        };
        let (echo, brief) = match self.predictive_echo {
            Some(true) => (" · echo prediction on", " · echo on"),
            Some(false) => (" · echo prediction off", " · echo off"),
            None => ("", ""),
        };
        let Some(stats) = self.stats else {
            return format!(" {transport}{echo} ");
        };
        let ms = millis(stats.rtt_us);
        let rtt = format!(" QUIC · RTT {ms} ms");
        let minimum = format!(" (min {} ms)", millis(stats.min_rtt_us));
        let (loss, counts) = packet_loss(stats);
        // Keep the RTT and prediction status together. Omit whole details as space runs out.
        for (min, rate, packets) in [
            (minimum.as_str(), loss.as_str(), counts.as_str()),
            (&minimum, &loss, ""),
            ("", &loss, ""),
            ("", "", ""),
        ] {
            for prediction in [echo, brief] {
                let text = format!("{rtt}{min}{rate}{packets}{prediction} ");
                if cell_width(&text) <= cols {
                    return text;
                }
            }
        }
        if self.predictive_echo.is_some() {
            let compact = format!(" QUIC RTT {ms} ms{brief} ");
            if cell_width(&compact) <= cols {
                return compact;
            }
            let status = format!(" QUIC{echo} ");
            if cell_width(&status) <= cols {
                return status;
            }
        }
        format!("{rtt} ")
    }
}

fn packet_loss(stats: QuicStats) -> (String, String) {
    let (lost, sent) = (stats.lost_packets, stats.sent_packets);
    if sent == 0 || lost > sent {
        return (String::new(), String::new());
    }
    let percent = 100.0 * lost as f64 / sent as f64;
    let rate = if lost == 0 {
        "0".to_owned()
    } else if percent < 0.1 {
        "<0.1".to_owned()
    } else {
        format!("{percent:.1}")
    };
    (format!(" · loss {rate}%"), format!(" ({lost}/{sent})"))
}

fn millis(us: u64) -> String {
    if us < 1000 {
        "<1".to_owned()
    } else {
        (us.saturating_add(500) / 1000).to_string()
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
