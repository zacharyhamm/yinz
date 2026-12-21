//! A persistent interpreter process keeps native allocations and compiler failures out of the host.

mod client;
pub use client::runner;
mod compat;
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(
        dead_code,
        reason = "the test interpreter also produces these wire records, the shipping client only reads them"
    )
)]
mod diagnostics;
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(
        dead_code,
        reason = "the test interpreter also produces these wire records, the shipping client only reads them"
    )
)]
mod protocol;
#[cfg(any(test, feature = "test-support"))]
mod server;

#[cfg(any(test, feature = "test-support"))]
pub use client::EvalError;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use client::Observation;
pub(crate) use client::Process;
#[cfg(any(test, feature = "test-support"))]
pub use client::WorkerRuntime;
#[cfg(any(test, feature = "test-support"))]
pub use client::{Acting, Group, LogBuffer, Outcome};
#[cfg(any(test, feature = "test-support"))]
pub use client::{Initialization, Launch};
pub use protocol::check_output;
pub use protocol::{Actor, Entry, LifecycleResult};
#[cfg(any(test, feature = "test-support"))]
pub use protocol::{SourceParams, MAX_WORKERS, MAX_WORKER_NAME_BYTES, MIN_WORKER_NAME_BYTES};
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub use server::confine_process;
#[cfg(feature = "test-support")]
pub use server::run_history;
#[cfg(any(test, feature = "test-support"))]
pub use server::run_worker;

#[cfg(any(test, feature = "test-support"))]
pub const ARG: &str = "--steel-runtime-worker";
// Base64 expands a maximum 64 MiB binary body to 85.4 MiB; leave room for its metadata.
const MAX_FRAME: usize = 96 * 1024 * 1024;
const MAX_ERRORS: usize = 64 * 1024;
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(test)]
#[path = "../unit/worker.rs"]
mod tests;
