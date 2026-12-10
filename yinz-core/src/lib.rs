//! Key, coordinate and geometry primitives shared across Yinz.
//!
//! This crate depends on no other workspace crate and holds no agent, plugin or layout types.
//! `yinz-types` re-exports each module at its old path, so `yinz_types::keys::KeyWithModifier`
//! and `yinz_core::keys::KeyWithModifier` name the same type.

pub mod geometry;
pub mod keys;
pub mod kitty_placeholders;
pub mod pane_size;
pub mod position;
