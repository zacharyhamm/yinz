//! Identities and the key, coordinate, geometry and value types shared across Yinz.
//!
//! This crate depends on no other workspace crate. It holds the canonical identities
//! (`internal_ids`, including `AttachmentGeneration`, and `pane_id`), plugin pane metadata
//! limits (`pane_metadata`), and value types that contract modules share (`command`, `units`,
//! `secrets`, `tab_bar`). The agent, plugin and layout contracts that use them stay above this
//! crate. `yinz-types` re-exports each module at its old path, so
//! `yinz_types::keys::KeyWithModifier` and `yinz_core::keys::KeyWithModifier`, or
//! `yinz_types::internal_ids::ClientId` and `yinz_core::internal_ids::ClientId`, name the same
//! type.

pub mod command;
pub mod geometry;
pub mod internal_ids;
pub mod keys;
pub mod kitty_placeholders;
pub mod pane_id;
pub mod pane_metadata;
pub mod pane_size;
pub mod position;
pub mod secrets;
pub mod tab_bar;
pub mod units;
