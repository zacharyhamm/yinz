//! The agent host contract and provider observations shared with the screen thread.

#![forbid(unsafe_code)]

pub mod close_completed;
pub mod controller;
pub mod handoff;
pub mod host;
pub mod journal;
pub mod providers;
pub mod worktrees;

pub type RestoredStatePublisher = Box<dyn Fn(Option<yinz_types::agent::AgentState>) -> bool + Send>;
pub type RestoredAgentObserver = std::sync::Arc<
    dyn Fn(
            yinz_types::internal_ids::TerminalId,
            String,
            RestoredStatePublisher,
        ) -> yinz_runtime::errors::prelude::Result<()>
        + Send
        + Sync,
>;

#[cfg(test)]
#[path = "../../yinz-test-support/fixtures/hook_fixtures.rs"]
mod hook_fixtures;
