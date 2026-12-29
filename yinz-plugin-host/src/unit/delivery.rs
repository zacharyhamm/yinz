//! Host side of the ignored delivery baseline. nextest isolates the process.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
pub(crate) use yinz_plugin_sdk::delivery_probe::{self as probe, Phase};

#[global_allocator]
static ALLOCATOR: probe::Counter = probe::Counter;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static WIRE: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static ENQUEUED: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicU64 = AtomicU64::new(0);
static WAIT: AtomicU64 = AtomicU64::new(0);

pub fn start() {
    for counter in [&WIRE, &FRAMES, &ENQUEUED, &STARTED, &WAIT] {
        counter.store(0, Relaxed);
    }
    probe::start();
    ACTIVE.store(true, Relaxed);
}

pub fn send(len: usize) -> Option<probe::Timer> {
    if ACTIVE.load(Relaxed) {
        WIRE.fetch_add(len as u64, Relaxed);
        FRAMES.fetch_add(1, Relaxed);
    }
    probe::time(Phase::Send)
}

// The executor and worker inboxes are drained at both boundaries. Summing
// start times minus post times (mod 2^64) needs no per-job metadata and is
// independent of the order in which different recipients run.
pub fn enqueue() {
    if ACTIVE.load(Relaxed) {
        ENQUEUED.fetch_add(1, Relaxed);
        WAIT.fetch_sub(probe::wall(), Relaxed);
    }
}

pub fn enter() {
    if ACTIVE.load(Relaxed) {
        WAIT.fetch_add(probe::wall(), Relaxed);
        STARTED.fetch_add(1, Relaxed);
    }
}

pub fn stop(callbacks: u64, worker: bool) -> (probe::Metrics, u64, u64) {
    ACTIVE.store(false, Relaxed);
    let metrics = probe::stop();
    assert_eq!(FRAMES.load(Relaxed), callbacks);
    let jobs = callbacks * if worker { 2 } else { 1 };
    assert_eq!(ENQUEUED.load(Relaxed), jobs);
    assert_eq!(STARTED.load(Relaxed), jobs);
    (metrics, WIRE.load(Relaxed), WAIT.load(Relaxed))
}
