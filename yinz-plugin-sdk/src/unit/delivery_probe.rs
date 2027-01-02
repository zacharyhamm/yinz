//! Process-local instrumentation for the host's opt-in delivery test.
//! Only the test binary and sdk_runner install the counting allocator.
use rustix::time::{clock_gettime, ClockId};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed},
};

fn nanos(clock: ClockId) -> u64 {
    let time = clock_gettime(clock);
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

// Both processes need the same epoch, which Instant does not expose.
pub fn wall() -> u64 {
    nanos(ClockId::Monotonic)
}

fn cpu() -> u64 {
    nanos(ClockId::ThreadCPUTime)
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);
static CODEC: AtomicU64 = AtomicU64::new(0);
static PIPE: AtomicU64 = AtomicU64::new(0);
static READ_CPU: AtomicU64 = AtomicU64::new(0);

pub struct Counter;

fn record(old: usize, new: usize) {
    if ACTIVE.load(Relaxed) {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(new as u64, Relaxed);
        let growth = new as i64 - old as i64;
        PEAK.fetch_max(LIVE.fetch_add(growth, Relaxed) + growth, Relaxed);
    }
}

#[expect(unsafe_code, reason = "a global allocator is an unsafe trait")]
// SAFETY: all pointers and layouts pass through unchanged to System. The
// counters only use atomics, so they never allocate or unwind.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout has a nonzero size, as System requires.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(0, layout.size());
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout has a nonzero size, as System requires.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record(0, layout.size());
        }
        ptr
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: `ptr` came from System through this allocator, with this layout.
        // The caller guarantees a valid new size.
        let next = unsafe { System.realloc(ptr, layout, size) };
        if !next.is_null() {
            record(layout.size(), size);
        }
        next
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ACTIVE.load(Relaxed) {
            LIVE.fetch_sub(layout.size() as i64, Relaxed);
        }
        // SAFETY: `ptr` came from System through this allocator, with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

pub fn start() {
    for count in [&ALLOCS, &BYTES, &CODEC, &PIPE, &READ_CPU] {
        count.store(0, Relaxed);
    }
    LIVE.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    ACTIVE.store(true, Relaxed);
}

#[derive(Default)]
pub struct Metrics {
    pub allocations: u64,
    pub bytes: u64,
    pub peak: u64,
    pub codec_ns: u64,
    pub pipe_ns: u64,
}

pub fn stop() -> Metrics {
    ACTIVE.store(false, Relaxed);
    Metrics {
        allocations: ALLOCS.load(Relaxed),
        bytes: BYTES.load(Relaxed),
        peak: PEAK.load(Relaxed) as u64,
        // Frame decoding includes the native reads timed inside Pipes::read.
        codec_ns: CODEC.load(Relaxed) - READ_CPU.load(Relaxed),
        pipe_ns: PIPE.load(Relaxed),
    }
}

pub enum Phase {
    Codec,
    Read,
    Send,
}

pub struct Timer(Phase, u64, u64);

pub fn time(phase: Phase) -> Option<Timer> {
    ACTIVE.load(Relaxed).then(|| Timer(phase, wall(), cpu()))
}

impl Drop for Timer {
    fn drop(&mut self) {
        let elapsed = cpu() - self.2;
        match self.0 {
            Phase::Codec => {
                CODEC.fetch_add(elapsed, Relaxed);
            },
            Phase::Send | Phase::Read => {
                if matches!(self.0, Phase::Read) {
                    READ_CPU.fetch_add(elapsed, Relaxed);
                }
                PIPE.fetch_add(wall() - self.1, Relaxed);
            },
        }
    }
}

// Skip the first byte read, which also waits for the host to submit work.
pub static ARMED: AtomicBool = AtomicBool::new(false);

pub(crate) fn receive() -> Option<Timer> {
    if ARMED.load(Relaxed) {
        start();
    }
    time(Phase::Codec)
}
