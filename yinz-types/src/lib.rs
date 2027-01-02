//! Shared models, without host facilities or configuration parsers.
#![forbid(unsafe_code)]

// Identities (`internal_ids`, `pane_id`), key, coordinate and geometry primitives, the shared
// value types `app_pane`, `command`, `secrets`, `tab_bar` and `units`, and the `style`, `colors` and agent
// theme models live in `yinz-core`; these re-exports keep their `yinz_types::` paths naming the
// same items. `codex_verified_version` is exported at the `yinz_core` root by `#[macro_export]`.
pub use yinz_core::{
    app_pane, codex_verified_version, colors, command, geometry, internal_ids, keys,
    kitty_placeholders, pane_id, pane_size, position, secrets, style, tab_bar, units,
};

pub mod animation;
pub mod cli;
pub mod codex_terminal_colors;
pub mod diagnostics;
pub mod envs;
pub mod in_band_resize;
pub mod json_bridge;
pub mod pane_declaration;
pub mod pointer;
pub mod text;
pub mod text_input;
pub mod ui_components;

// The layout contracts live in `yinz-layout-types`: `multipane` and `pane_tabs` keep their paths
// here, and `input::{command, git_plugin, layout, plugins}` and the `data` overlay, plugin tag and
// originating-plugin items re-export the rest.
pub use yinz_layout_types::{multipane, pane_tabs};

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

pub mod input;
#[cfg(feature = "test-support")]
pub mod test_generators;

pub mod session_manifest;

pub mod session_update;

pub mod session_migration;

pub mod web;

// The agent contracts live in `yinz-agent-types`: `program_status` keeps its old path here, and
// `agent` (re-exported from `yinz-plugin-types` below) re-exports them beside `history`.
pub use yinz_agent_types::program_status;

// The plugin and action contracts live in `yinz-plugin-types`. These re-exports and those in
// `input::{actions, context_menu, hooks, keybinds, options}` expose them through `yinz_types::`.
pub use yinz_plugin_types::{
    agent, authoring, command_palette, compact_bytes, configuration, data, links, mouse,
    multiplayer, notifications, own_pane, pick, plugin_commands, plugin_data, project_config,
    project_provider, session_destination,
};

pub mod render_negotiation;
pub mod structured_render;

pub mod graphemes;
