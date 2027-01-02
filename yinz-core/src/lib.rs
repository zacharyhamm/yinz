//! Identities and the key, coordinate, geometry and value types shared across Yinz.
//!
//! This crate depends on no other workspace crate. It holds the canonical identities
//! (`internal_ids`, including `AttachmentGeneration`, and `pane_id`), plugin pane metadata
//! limits (`pane_metadata`), the panes of a client's apps (`app_pane`), value types that contract modules share (`command`, `units`,
//! `secrets`, `tab_bar`), and the style, color and agent theme models (`style`, `colors`,
//! `agent_theme`), which sit here because `style` holds an agent theme mapping. The other agent
//! contracts live above this crate in `yinz-agent-types`, which re-exports `agent_theme` as
//! `theme`; the layout contracts live in `yinz-layout-types`, and the plugin contracts live in
//! `yinz-plugin-types`. `yinz-types` re-exports each module at its old path, so
//! `yinz_types::keys::KeyWithModifier` and `yinz_core::keys::KeyWithModifier`, or
//! `yinz_types::style::Palette` and `yinz_core::style::Palette`, name the same type.

#![forbid(unsafe_code)]

pub mod agent_theme;
pub mod app_pane;
pub mod colors;
pub mod command;
pub mod geometry;
pub mod internal_ids;
pub mod keys;
pub mod kitty_placeholders;
pub mod mouse;
pub mod pane_id;
pub mod pane_metadata;
pub mod pane_size;
pub mod position;
pub mod secrets;
pub mod style;
pub mod tab_bar;
pub mod units;
