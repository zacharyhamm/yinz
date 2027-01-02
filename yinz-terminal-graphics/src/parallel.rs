//! Bounded parallelism for large rasters on the synchronous render path.

use std::sync::Mutex;
use std::thread;

// Keep the caller doing useful work and leave cores for the client and
// producing application on machines with many CPUs.
const MAX_WORKERS: usize = 6;

pub(crate) fn copy_pixels(src: &[u8]) -> Vec<u8> {
    let workers = workers(src.len(), 8 * 1024 * 1024);
    if workers == 1 {
        return src.to_vec();
    }
    let mut copy = vec![0; src.len()];
    let part = src.len().div_ceil(workers);
    for_each(
        copy.chunks_mut(part).zip(src.chunks(part)),
        workers,
        |(dst, src)| {
            dst.copy_from_slice(src);
        },
    );
    copy
}

/// Use another worker for each additional `per_worker` units of input.
pub fn workers(len: usize, per_worker: usize) -> usize {
    let jobs = len.div_ceil(per_worker).clamp(1, MAX_WORKERS);
    if jobs == 1 {
        return 1;
    }
    thread::available_parallelism().map_or(1, |n| jobs.min(n.get()))
}

/// Run independent jobs on up to `workers` threads, including the caller.
pub fn for_each<I: Iterator + Send>(items: I, workers: usize, apply: impl Fn(I::Item) + Sync) {
    if workers <= 1 {
        return items.for_each(apply);
    }
    let pending = Mutex::new(items);
    let run = || loop {
        let next = pending.lock().unwrap().next();
        let Some(item) = next else { break };
        apply(item);
    };
    thread::scope(|scope| {
        for _ in 1..workers.min(MAX_WORKERS) {
            // The caller drains the queue even when spawning a helper fails.
            if thread::Builder::new().spawn_scoped(scope, run).is_err() {
                break;
            }
        }
        run();
    });
}
