//! Layout contracts: the layout tree, run commands, plugin locations, git plugin descriptors,
//! plugin aliases, pane tabs, multipanes and overlay placement.
//!
//! `yinz-types` re-exports these modules at their old paths: `yinz_types::input::{layout,
//! command, git_plugin, plugins}`, `yinz_types::{pane_tabs, multipane}`, and the moved items
//! `PluginTag`, `OriginatingPlugin`, `OverlayKind`, `OverlayPlacement` and
//! `validate_background_opacity` from `yinz_types::data`.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod command;
pub mod git_plugin;
pub mod layout;
pub mod multipane;
pub mod overlay;
pub mod pane_tabs;
pub mod plugins;
