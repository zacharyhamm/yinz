//! Supervised protocol v1 runner client. The former interpreter is a test fixture.
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
pub mod worker;
#[cfg(not(any(test, feature = "test-support")))]
mod worker;
pub use worker::runner as runner_client;

#[cfg(any(test, feature = "test-support"))]
include!("reference.rs");

#[derive(Clone)]
pub struct InterruptHandle(InterruptTarget);

#[derive(Clone)]
enum InterruptTarget {
    #[cfg(any(test, feature = "test-support"))]
    Thread(steel::steel_vm::ThreadStateController),
    Process(Arc<worker::Process>),
}

impl InterruptHandle {
    pub fn process_stopped(&self) -> bool {
        matches!(&self.0,InterruptTarget::Process(process) if process.stopped())
    }

    pub fn interrupt(&self) {
        match &self.0 {
            #[cfg(any(test, feature = "test-support"))]
            InterruptTarget::Thread(thread) => thread.interrupt(),
            InterruptTarget::Process(process) => process.terminate(),
        }
    }

    pub fn resume(&self) {
        #[cfg(any(test, feature = "test-support"))]
        if let InterruptTarget::Thread(thread) = &self.0 {
            thread.resume();
        }
    }
}

pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_RENDER_BYTES: usize = 16 * 1024 * 1024;
const MAX_EVAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EvalOutput {
    pub values: Vec<String>,
    pub output: String,
}

pub use yinz_plugin_protocol::v1::ServerMetadata;
