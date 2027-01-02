//! Configuration, layouts, themes, and plugin asset loading.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![cfg_attr(not(test), forbid(unsafe_code))]

pub mod assets;
pub mod cli_assets;
pub mod config;
pub mod consts;
// A KDL integer can be negative or larger than the wire type it names.
#[cfg_attr(
    not(test),
    deny(clippy::cast_possible_truncation, clippy::cast_sign_loss)
)]
pub mod kdl;
pub mod layout;
pub mod layout_diagnostics;
pub mod layout_problems;
pub mod macros;
pub mod plugin_manifest;
pub mod plugins;
pub use yinz_project_config as project_config;
pub mod screen_config;
pub mod theme;

#[cfg(test)]
mod keybinds;

pub mod editor;
