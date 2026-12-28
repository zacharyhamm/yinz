//! Repeats a client command that a running server missed.
//!
//! The product gives a server 500 ms to answer a liveness probe. A busy disk alone can use that up:
//! the threads of a server write their log lines one at a time, and a probe is logged at each step
//! before its answer, so one write that waits for the disk delays the answer. Tests of anything but
//! the limit itself must therefore ask again.
use std::time::Instant;

/// How a client refuses to attach when a running server misses the product's 500 ms liveness
/// deadline, as any server can on a stalled host.
const MISSED_SERVER: &[&str] = &[
    // A named local session, then one behind `--remote` or a relay.
    "is not responding yet",
    "its server is not responding",
    "is unresponsive; refusing to replace it",
    // Discovery ranks and chooses among the sessions that responded.
    "No local session at index",
    "Choose a session on loopback",
];

pub(super) fn missed_server(stderr: &str) -> bool {
    MISSED_SERVER.iter().any(|refusal| stderr.contains(refusal))
}

/// Repeat a client command until its own discovery heard from every server it needs.
///
/// Waiting for the servers beforehand cannot rule out a stall during the command. `attempt`
/// returns `Err` only with evidence that this command missed a server. Assert its result on the
/// value returned here, so that a wrong answer from a complete discovery still fails at once.
/// Each missed server has already cost the command its liveness deadline, which paces the loop.
pub(super) fn with_every_server_responding<T>(
    deadline: Instant,
    mut attempt: impl FnMut() -> Result<T, String>,
) -> T {
    loop {
        match attempt() {
            Ok(value) => return value,
            Err(missed) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for every server to respond: {missed}"
                );
                eprintln!("a server missed its liveness deadline, trying again: {missed}");
            },
        }
    }
}
