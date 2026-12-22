//! The congestion controller that keeps a connection probing through an outage.
//!
//! After an outage Quinn's congestion window is full of lost packets. A full window blocks
//! everything except loss probes, whose interval doubles each time, so the next one can be minutes
//! away. It also blocks the keep-alive ping, whose timer only starts again after a packet is sent or
//! received, and it withholds ACKs while data is queued.
//!
//! [`ProbingCubic`] is Quinn's CUBIC with one exception. When no ACK has arrived for [`STALLED`] and
//! nothing was sent for [`PROBE_SPACING`], it reports an unlimited window, so the next wake can send
//! one datagram. Usually that wake is the keep-alive timer, which each of these datagrams restarts.
//!
//! That exception has two side effects:
//!
//! - It bypasses congestion control by one datagram per wake once ACKs have been missing for
//!   500 ms. On links below 128 kbit/s, a full queue alone can delay ACKs that long, and the extra
//!   datagrams make the queue longer.
//! - `cwnd` in Quinn's path statistics can read `u64::MAX` during a stall.
//!
//! A full window also blocks the close of a connection that has data queued. Quinn gives up on the
//! close after three probe timeouts, which on a short path is before a stall opens the window. The
//! peer would then keep the connection for its idle timeout. The helper and the relay can both be told
//! to stop at such a moment. [`Closing`] therefore opens the window for good. Quinn sends no more data
//! once a connection is closed, so only the close uses it.

use std::{
    any::Any,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use quinn::{
    congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig},
    Runtime, TokioRuntime,
};
use quinn_proto::RttEstimator;

/// How often a connection that hears and sends nothing sends a ping.
pub(crate) const KEEP_ALIVE_INTERVAL: Duration = Duration::from_millis(500);

/// How long ACKs must be missing before the window opens.
///
/// It must not exceed the keep-alive interval. Otherwise the window could still be closed when the
/// keep-alive timer fires. The ping would be blocked, and the timer would never start again.
const STALLED: Duration = KEEP_ALIVE_INTERVAL;

/// How long the window stays closed after each datagram sent during a stall.
///
/// It must be above zero, so that one wake sends one datagram. It must be below the 25 ms for which
/// Quinn delays an ACK, so that the ACK timer finds the window open and a withheld ACK can leave.
const PROBE_SPACING: Duration = Duration::from_millis(20);

/// Tells the controllers of an endpoint that its connections are about to be closed. Clones share
/// the state.
#[derive(Clone, Default)]
pub(crate) struct Closing(Arc<AtomicBool>);

impl Closing {
    /// Opens the window of every connection for good. Call it right before closing them all.
    pub(crate) fn begin(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn has_begun(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Builds a [`ProbingCubic`] for each new path.
#[derive(Default)]
pub(crate) struct ProbingCubicConfig {
    cubic: Arc<CubicConfig>,
    closing: Closing,
}

impl ProbingCubicConfig {
    pub(crate) fn new(closing: Closing) -> Self {
        Self {
            closing,
            ..Self::default()
        }
    }
}

impl ControllerFactory for ProbingCubicConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(ProbingCubic {
            cubic: self.cubic.clone().build(now, current_mtu),
            last_ack: now,
            last_sent: None,
            closing: self.closing.clone(),
        })
    }
}

struct ProbingCubic {
    cubic: Box<dyn Controller>,
    /// When an ACK last confirmed a packet, or when the path was created.
    last_ack: Instant,
    last_sent: Option<Instant>,
    closing: Closing,
}

impl ProbingCubic {
    fn may_probe(&self) -> bool {
        // `window` is not given the time. This is the clock Quinn passes to the callbacks, which
        // differs from the system's when a test pauses it.
        let now = TokioRuntime.now();
        now.saturating_duration_since(self.last_ack) >= STALLED
            && self
                .last_sent
                .is_none_or(|sent| now.saturating_duration_since(sent) >= PROBE_SPACING)
    }
}

impl Controller for ProbingCubic {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.last_sent = Some(now);
        self.cubic.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.cubic.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.last_ack = now;
        self.cubic
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.cubic
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.cubic.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        if self.closing.has_begun() || self.may_probe() {
            u64::MAX
        } else {
            self.cubic.window()
        }
    }

    fn metrics(&self) -> ControllerMetrics {
        self.cubic.metrics()
    }

    /// Quinn clones the controller when only the peer's port changes, so the copy must keep the
    /// stall state.
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            cubic: self.cubic.clone_box(),
            last_ack: self.last_ack,
            last_sent: self.last_sent,
            closing: self.closing.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        self.cubic.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self.cubic.into_any()
    }
}

#[cfg(test)]
#[path = "unit/recovery.rs"]
mod tests;
