//! The yinz server's screen thread.
//!
//! [`screen_thread_main`] runs the compositor: it owns every tab, tracks focus, overlays and
//! modes per client, answers host queries, and renders each client's view. It reaches the pty,
//! plugin and server threads only through the instructions on `yinz_bus`, and never names the
//! plugin runtime or the session bootstrap.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub(crate) use yinz_host_protocol::notifications;
pub(crate) mod last_project;
mod screen;

pub use screen::screen_thread_main;

#[cfg(feature = "native-update-test-support")]
#[doc(hidden)]
pub use screen::native_update::test_clock as native_update_test_clock;

pub use yinz_agent_control::{RestoredAgentObserver, RestoredStatePublisher};

// The moved files keep their `crate::` paths to shared items through these aliases, as the
// server's root did. `plugins` is the bus's instruction module, not the plugin runtime: the
// screen talks to plugins only through `PluginInstruction`.
pub(crate) use yinz_bus::{
    background_jobs, global_async_runtime, nested_guest, os_input_output, plugins, pty, pty_writer,
    session_layout_metadata, thread_bus, warp, ServerInstruction,
};
pub(crate) use yinz_panes::panes;
/// The pane layer's ui modules plus the command palette, which lives in its own crate but keeps
/// the `crate::ui::command_palette` and `crate::ui::prompt_picker` paths the screen uses.
pub(crate) mod ui {
    pub(crate) use yinz_command_palette::{command_palette, prompt_picker};
    pub(crate) use yinz_panes::ui::*;
}
pub(crate) use yinz_tab::{pane_groups, tab};
pub(crate) use yinz_terminal::{host_query, output};
pub(crate) use yinz_types::internal_ids::{ClientId, TerminalId};

/// The action dispatcher and its completion types, under the path the server gave them.
mod route {
    pub(crate) use yinz_bus::route::*;
    pub(crate) use yinz_routing::*;
}

#[cfg(test)]
pub(crate) use {
    route::NotificationEnd, thread_bus::ThreadSenders, yinz_runtime::channels,
    yinz_types::internal_ids::PluginId,
};

#[cfg(test)]
#[path = "../../yinz-test-support/fixtures/hook_fixtures.rs"]
mod hook_fixtures;
