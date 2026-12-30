#![cfg_attr(not(test), deny(clippy::unwrap_used))]
//! Terminal process supervision, local and SSH transport.
pub use yinz_types::internal_ids::{ClientId, PluginId, TerminalId};

pub mod agent_theme;
pub mod claude_turn;
pub mod command;
pub mod liveness;
pub mod pane_context;
pub mod process_start;
pub mod pty_host;
pub mod ssh;

pub use yinz_process_api::AsyncReader;
pub mod questions;

#[cfg(test)]
#[path = "../../yinz-test-support/fixtures/hook_fixtures.rs"]
mod hook_fixtures;
