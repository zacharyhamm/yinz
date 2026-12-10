//! Shared models, without host facilities or configuration parsers.

// Identities (`internal_ids`, `pane_id`), key, coordinate and geometry primitives, and the shared
// value types `command`, `secrets`, `tab_bar` and `units` live in `yinz-core`; these re-exports
// keep their `yinz_types::` paths naming the same items.
pub use yinz_core::{
    command, geometry, internal_ids, keys, kitty_placeholders, pane_id, pane_size, position,
    secrets, tab_bar, units,
};

pub mod animation;
pub mod cli;
pub mod colors;
pub mod compact_bytes;
pub mod diagnostics;
pub mod envs;
pub mod plugin_data;
pub mod text;
pub mod text_input;
pub mod ui_components;

pub mod style;

pub mod mouse;
pub mod multiplayer;
pub mod notifications;
pub mod own_pane;

pub mod multipane;
pub mod pane_tabs;

pub mod agent;
pub mod command_palette;
pub mod update_client;

#[cfg(test)]
#[path = "unit/model_contracts.rs"]
mod model_contracts;

// These tests cover yinz-core types through contract types that stay in this crate.
#[cfg(test)]
#[path = "unit/internal_ids_contract_tests.rs"]
mod internal_ids_contract_tests;
#[cfg(test)]
#[path = "unit/units_tests.rs"]
mod units_tests;

pub mod data;
pub mod input;
#[cfg(feature = "test-support")]
pub mod test_generators;

pub mod session_manifest;

pub mod authoring;

pub mod pick;

pub mod configuration;

pub mod project_provider;

pub mod session_destination;

pub mod session_update;

pub mod session_migration;

pub mod web;

pub mod program_status;

pub mod render_negotiation;
pub mod structured_render;

pub mod graphemes;
