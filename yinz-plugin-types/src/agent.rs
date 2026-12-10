//! Agent records and launch inputs shared by host and plugin callers.
//!
//! The contracts live in `yinz-agent-types`; this module re-exports them and adds `history`,
//! which lives here beside `plugin_data`, which it uses. `yinz-types` re-exports this module as
//! `yinz_types::agent`, so `yinz_types::agent::…` paths name the same items.

pub use yinz_agent_types::*;

pub mod history;
