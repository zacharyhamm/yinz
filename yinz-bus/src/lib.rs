//! The yinz server's thread bus.
//!
//! Every server thread owns one instruction enum and sends the others' through
//! [`thread_bus::ThreadSenders`]. This crate holds those enums, the payload types they carry, the
//! bus itself, and the code that only ever talks over it: warps, background jobs,
//! the OS boundary's contract ([`os_input_output::ServerOsApi`], which
//! `yinz-server-os` implements). Nothing here names a tab, a pane, a screen, or the plugin
//! runtime.
#![forbid(unsafe_code)]

#[cfg(test)]
#[path = "./unit/delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "./unit/instruction_label_tests.rs"]
mod instruction_label_tests;

#[cfg(test)]
#[path = "./unit/pty_exit_tests.rs"]
mod pty_exit_tests;

#[cfg(test)]
#[path = "./unit/screen_profile_tests.rs"]
mod screen_profile_tests;

pub mod background_jobs;
pub mod delivery;
pub mod frame_color_override;
pub mod global_async_runtime;
pub mod loading_indication;
pub mod macros;
pub mod nested_guest;
pub mod os_input_output;
pub mod plugin_replies;
pub mod plugins;
pub mod pty;
#[cfg_attr(not(test), deny(clippy::unwrap_used))]
pub mod pty_writer;
pub mod render_pacing;
pub mod route;
pub mod screen;
pub mod screen_profile;
pub mod screen_target;
pub mod scrollback_dump;
pub mod server_instruction;
pub mod session_layout_metadata;
#[cfg_attr(not(test), deny(clippy::unwrap_used))]
pub mod thread_bus;
pub mod warp;
pub mod web;

pub use server_instruction::ServerInstruction;

// Moved files keep their `crate::` paths to shared items through these re-exports, mirroring
// what `yinz-server` and `yinz-terminal` do at their roots.
pub use yinz_host_protocol::host_query;
pub use yinz_runtime::channels;
pub use yinz_types::internal_ids::{ClientId, PluginId, TerminalId};
pub use yinz_types::pane_id::PaneId;

pub mod command_palette;

pub mod migration;
pub mod native_update;

pub mod agent_launch;
