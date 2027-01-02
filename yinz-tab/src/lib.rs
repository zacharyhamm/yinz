//! `Tab`: one tab of a session. It composes the pane layer's tiled, floating and overlay managers
//! and owns what spans them: focus and fullscreen per client, suppressed panes, pane tabs, swap
//! layouts, mouse handling, pane groups and the clipboard. Talks to the other server threads only
//! through [`yinz_bus`]; the screen, which owns the tabs, sits above this crate in
//! `yinz-screen`.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod pane_groups;
pub mod tab;

// The moved files keep their `crate::` paths through these aliases, as they had in yinz-panes.
pub(crate) use yinz_bus::{
    background_jobs, os_input_output, plugins, pty, pty_writer, route, screen, thread_bus,
    ServerInstruction,
};
pub(crate) use yinz_panes::{panes, ui};
pub(crate) use yinz_terminal::output;
pub(crate) use yinz_types::internal_ids::ClientId;

#[cfg(test)]
pub(crate) use yinz_types::internal_ids::{PluginId, TerminalId};

/// The runtime context tab test senders carry: paths under one scratch root for the test
/// process, and the fixed host id the tests compare written rows against.
#[cfg(test)]
pub(crate) fn test_context() -> std::sync::Arc<yinz_runtime::RuntimeContext> {
    static ROOT: std::sync::LazyLock<tempfile::TempDir> =
        std::sync::LazyLock::new(|| tempfile::tempdir().expect("create test path root"));
    std::sync::Arc::new(yinz_runtime::RuntimeContext::new(
        std::sync::Arc::new(
            yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(ROOT.path()))
                .expect("resolve test paths"),
        ),
        yinz_types::internal_ids::HostId::new("test-host"),
    ))
}
