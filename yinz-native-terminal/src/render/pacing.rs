use std::time::{Duration, Instant};

const FALLBACK_REFRESH_MILLIHERTZ: u32 = 60_000;
const SLOWEST_REFRESH_MILLIHERTZ: u32 = 20_000;
const FASTEST_REFRESH_MILLIHERTZ: u32 = 500_000;

pub(crate) fn usable_refresh(millihertz: Option<u32>) -> Option<u32> {
    millihertz
        .filter(|rate| (SLOWEST_REFRESH_MILLIHERTZ..=FASTEST_REFRESH_MILLIHERTZ).contains(rate))
}

pub fn interval_of(millihertz: Option<u32>) -> Duration {
    let millihertz = usable_refresh(millihertz).unwrap_or(FALLBACK_REFRESH_MILLIHERTZ);
    Duration::from_nanos(1_000_000_000_000 / millihertz as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Idle,
    Now,
    At(Instant),
}

pub struct Pacer {
    interval: Duration,
    last_tick: Option<Instant>,
    pending: bool,
}

impl Pacer {
    pub fn new(millihertz: Option<u32>) -> Self {
        Self {
            interval: interval_of(millihertz),
            last_tick: None,
            pending: false,
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn follow_refresh(&mut self, millihertz: Option<u32>) {
        self.interval = interval_of(millihertz);
    }

    pub fn schedule(&mut self) {
        self.pending = true;
    }

    /// Record the start of a successful draw. Uploading large textures and
    /// waiting for the swap count toward the interval before the next draw.
    pub fn drawn(&mut self, at: Instant) {
        self.pending = false;
        // A redraw can arrive a little after its deadline. Keep the cadence of the
        // display instead of adding that delay to every refresh interval. If the
        // next tick is already closer, restart here to avoid a catch-up burst.
        let due = self.last_tick.map(|last| last + self.interval);
        self.last_tick = Some(
            due.filter(|&tick| tick <= at && at - tick < self.interval / 2)
                .unwrap_or(at),
        );
    }

    pub fn decide(&self, now: Instant) -> Decision {
        if !self.pending {
            return Decision::Idle;
        }
        let Some(last) = self.last_tick else {
            return Decision::Now;
        };
        let due = last + self.interval;
        if now >= due {
            Decision::Now
        } else {
            Decision::At(due)
        }
    }
}

#[cfg(test)]
#[path = "unit/pacing_tests.rs"]
mod tests;
