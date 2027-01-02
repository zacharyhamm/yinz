//! Plugin and action contracts: plugin `Event`s and `PluginCommand`s, `Action`, options,
//! keybinds, hooks, context menus, the command palette, plugin data and agent history, with the
//! value types they carry (mouse events, notifications, configuration edits, project providers,
//! named plugin commands, session destinations and compact byte payloads).
//!
//! `yinz-types` re-exports every module here: `yinz_types::{data, plugin_commands, plugin_data,
//! command_palette, authoring, pick, multiplayer, own_pane, mouse, notifications, configuration,
//! project_config, project_provider, session_destination, compact_bytes, agent}` and
//! `yinz_types::input::{actions, keybinds, options, hooks, context_menu}`. This crate's normal
//! dependency tree is the one a plugin SDK links, so it depends only on `yinz-core`,
//! `yinz-agent-types` and `yinz-layout-types` among workspace crates.

#![forbid(unsafe_code)]

// The moved modules name these through `crate::` paths, as they did in `yinz-types`; the mirrors
// keep those paths (including serde `with`/`skip_serializing_if` strings) naming the same items.
pub(crate) use yinz_agent_types::program_status;
pub(crate) use yinz_core::{
    colors, command, geometry, internal_ids, keys, pane_id, pane_size, position, style, tab_bar,
    units,
};
pub(crate) use yinz_layout_types::{multipane, pane_tabs};

pub mod agent;
pub mod authoring;
pub mod command_palette;
pub mod compact_bytes;
pub mod configuration;
pub mod data;
pub mod input;
pub mod links;
pub mod mouse;
pub mod multiplayer;
pub mod notifications;
pub mod own_pane;
pub mod pick;
pub mod plugin_commands;
pub mod plugin_data;
pub mod project_config;
pub mod project_provider;
pub mod session_destination;

#[cfg(feature = "schema")]
mod schema;
