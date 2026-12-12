//! A persistent interpreter process keeps native allocations and compiler failures out of the host.

mod client;
pub use client::runner;
mod compat;
mod diagnostics;
mod protocol;
mod server;

pub use client::EvalError;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use client::Observation;
pub(crate) use client::Process;
pub use client::WorkerRuntime;
pub use client::{Acting, Group, LogBuffer, Outcome};
pub use client::{Initialization, Launch};
pub use protocol::check_output;
pub use protocol::{
    Actor, Entry, LifecycleResult, SourceParams, MAX_WORKERS, MAX_WORKER_NAME_BYTES,
    MIN_WORKER_NAME_BYTES,
};
#[doc(hidden)]
pub use server::confine_process;
#[cfg(feature = "test-support")]
pub use server::run_history;
pub use server::run_worker;

pub const ARG: &str = "--steel-runtime-worker";
// Base64 expands a maximum 64 MiB binary body to 85.4 MiB; leave room for its metadata.
const MAX_FRAME: usize = 96 * 1024 * 1024;
const MAX_ERRORS: usize = 64 * 1024;
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(test)]
#[path = "../unit/worker.rs"]
mod tests;
