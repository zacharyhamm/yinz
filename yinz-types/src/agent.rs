//! Agent records and launch inputs shared by host and plugin callers.
//!
//! The contracts live in `yinz-agent-types`; this module re-exports them so
//! `yinz_types::agent::…` paths name the same items. `history` stays here beside
//! `plugin_data`, which it uses.

pub use yinz_agent_types::*;

pub mod history;
