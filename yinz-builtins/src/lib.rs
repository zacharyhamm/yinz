//! Supported builtin tags, pane policies and shared UI helpers.

#![forbid(unsafe_code)]

pub mod agent_exit;
pub mod agent_policy;
pub mod bar_hints;
pub mod bar_tips;
pub mod common_ui;
pub mod compact_bar;
pub mod configuration_palette;
mod connection;
pub mod file_finder;
pub mod host_command;
pub mod layout_palette;
pub mod link;
pub mod multiple_select;
pub mod new_agent;
mod open_path;
pub mod plugin_palette;
pub mod status_bar;
pub mod status_render;
pub mod strider;
pub mod tab_bar;
pub mod web_actions;

pub mod configuration;
pub mod configuration_drafts;
pub mod configuration_ownership;
pub mod configuration_presets;
pub mod configuration_rebind;
mod configuration_render;
pub mod project_wizard;
pub mod quit_confirmation;
pub mod session_palette;
pub mod shared_test;
#[cfg(feature = "web-render")]
pub mod web;
#[cfg(feature = "web-render")]
pub mod web_render;

pub use yinz_builtin_registry::*;

#[cfg(test)]
#[path = "unit/harness.rs"]
mod harness_tests;
#[cfg(test)]
#[path = "unit/models.rs"]
mod model_tests;
#[cfg(test)]
#[path = "unit/parity.rs"]
mod parity;
#[cfg(test)]
#[path = "unit/shared_test.rs"]
mod shared_test_tests;
#[cfg(test)]
#[path = "unit/support.rs"]
mod test_support;
#[cfg(test)]
#[path = "unit/registry.rs"]
mod tests;

pub mod context_menu;
