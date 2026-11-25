//! The process-wide scrollback limit, owned by the grid that enforces it.
//!
//! A server runs one session per process, so the limit is configured once from that session's
//! `scroll_buffer_size` before any pane is created. Per-session limits belong to a later step of
//! the runtime-context migration.

use std::sync::OnceLock;
use yinz_runtime::consts::DEFAULT_SCROLL_BUFFER_SIZE;

static LIMIT: OnceLock<usize> = OnceLock::new();

/// Set the scrollback limit for every grid in this process. The first call wins; a later call
/// with a different value is logged and ignored, since grids already built use the first.
pub fn configure(limit: usize) {
    if LIMIT.set(limit).is_err() && LIMIT.get() != Some(&limit) {
        log::debug!(
            "scrollback limit is already {:?}; ignoring {limit}",
            LIMIT.get()
        );
    }
}

/// The scrollback limit: the configured value, or the default when nothing configured it.
pub fn limit() -> usize {
    LIMIT.get().copied().unwrap_or(DEFAULT_SCROLL_BUFFER_SIZE)
}
