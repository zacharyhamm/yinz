//! Shared models, without host facilities or configuration parsers.

// Key, coordinate and geometry primitives live in `yinz-core`; these re-exports keep their
// `yinz_types::` paths naming the same items.
pub use yinz_core::{geometry, keys, kitty_placeholders, pane_size, position};

pub mod animation;
pub mod cli;
pub mod colors;
pub mod compact_bytes;
pub mod diagnostics;
pub mod envs;
pub mod internal_ids;
pub mod plugin_data;
pub mod text;
pub mod text_input;
pub mod ui_components;

pub mod style;

pub mod pane_id;

pub mod mouse;
pub mod multiplayer;
pub mod notifications;
pub mod own_pane;

pub mod multipane;
pub mod pane_tabs;
pub mod tab_bar;

pub mod agent;
pub mod command;
pub mod command_palette;
pub mod update_client;

#[cfg(test)]
#[path = "unit/model_contracts.rs"]
mod model_contracts;

pub mod units;

pub mod data;
pub mod input;
#[cfg(feature = "test-support")]
pub mod test_generators;

pub mod session_manifest;

pub mod authoring;

pub mod secrets;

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
