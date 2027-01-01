//! In-band resize (DEC private mode 2048): a program asks to read its window size from its input.
//!
//! The grid that parses the mode and the PTY writer that knows which size a program really has run
//! on different threads, so they share this state.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use serde::{Deserialize, Serialize};

use crate::pane_size::TerminalSize;

/// The size in a report. An unknown pixel size is 0, as it is in the PTY's window size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReportedSize {
    rows: u16,
    cols: u16,
    height: u16,
    width: u16,
}

impl ReportedSize {
    fn has_pixels(self) -> bool {
        self.height > 0 && self.width > 0
    }
}

impl From<TerminalSize> for ReportedSize {
    fn from(size: TerminalSize) -> Self {
        Self {
            rows: size.rows,
            cols: size.cols,
            height: size.height_in_pixels.unwrap_or(0),
            width: size.width_in_pixels.unwrap_or(0),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    enabled: bool,
    /// Set requests still to be answered. Saturates, because a pane whose PTY has no size yet
    /// keeps them for later.
    owed: u8,
    last: Option<ReportedSize>,
}

/// What a live update or a pane move carries while the mode is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InBandResizeSnapshot {
    /// Missing if the program is still to get its first report.
    #[serde(default)]
    last: Option<ReportedSize>,
}

/// Mode 2048 of one terminal, with the last size reported to its program.
#[derive(Debug, Default)]
pub struct InBandResize(Arc<Mutex<State>>);

impl InBandResize {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every request is owed a report, even if the mode was on: an earlier program may have exited
    /// without resetting it.
    pub fn enable(&self) {
        let mut state = self.state();
        state.enabled = true;
        state.owed = state.owed.saturating_add(1);
    }

    /// Turn the mode off and forget the last size and any report still waiting for a resize.
    pub fn reset(&self) {
        *self.state() = State::default();
    }

    pub fn is_enabled(&self) -> bool {
        self.state().enabled
    }

    /// Whether a set request has not been answered yet.
    pub fn is_report_owed(&self) -> bool {
        self.state().owed > 0
    }

    /// The reports to send now that the PTY has `size`, which are recorded as sent.
    pub fn report(&self, size: TerminalSize) -> Option<Vec<u8>> {
        let mut state = self.state();
        if !state.enabled || !size.is_positive() {
            return None;
        }
        let size = ReportedSize::from(size);
        // After a live update the cell size is unknown until a client attaches. The program knows
        // it already, so losing it is not a change.
        let unchanged = state.last.is_some_and(|last| {
            (last.rows, last.cols) == (size.rows, size.cols) && (last == size || !size.has_pixels())
        });
        let count = match state.owed {
            0 if unchanged => return None,
            0 => 1,
            owed => usize::from(owed),
        };
        state.owed = 0;
        state.last = Some(size);
        let ReportedSize {
            rows,
            cols,
            height,
            width,
        } = size;
        Some(
            format!("\x1b[48;{rows};{cols};{height};{width}t")
                .repeat(count)
                .into_bytes(),
        )
    }

    pub fn snapshot(&self) -> Option<InBandResizeSnapshot> {
        let state = self.state();
        state.enabled.then(|| InBandResizeSnapshot {
            last: state.last.filter(|_| state.owed == 0),
        })
    }

    pub fn restore(&self, snapshot: Option<InBandResizeSnapshot>) {
        *self.state() = State {
            enabled: snapshot.is_some(),
            owed: 0,
            last: snapshot.and_then(|snapshot| snapshot.last),
        };
    }

    /// A reference for the PTY writer, which must not report to a terminal that has closed.
    pub fn downgrade(&self) -> WeakInBandResize {
        WeakInBandResize(Arc::downgrade(&self.0))
    }
}

#[derive(Clone, Debug)]
pub struct WeakInBandResize(Weak<Mutex<State>>);

impl WeakInBandResize {
    pub fn upgrade(&self) -> Option<InBandResize> {
        self.0.upgrade().map(InBandResize)
    }
}
