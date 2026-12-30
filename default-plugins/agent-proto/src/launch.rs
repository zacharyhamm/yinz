//! Agent launch planning and resume eligibility.
pub use crate::agent::launch::*;
use yinz_types::internal_ids::{HostId, SessionName};

/// Whether a run can still have a live agent. Such a run cannot be resumed.
///
/// Only the session that owns a run ends it, so a run stays active when that session is killed.
/// `is_abandoned` gets the owning session. It says whether that session is known to have stopped
/// with no agent left on the run, there or in any other session, and must return false when that
/// is unknown. It is not asked about a run of another host, or one that names none. It is not
/// asked about a run on a remote machine either: the machine keeps its panes for a while after
/// the session is gone, and nothing here shows whether it still does.
pub fn may_be_live(
    run: &crate::agents::AgentRunHeader,
    host_id: &HostId,
    is_abandoned: impl FnOnce(&SessionName) -> bool,
) -> bool {
    let is_active = run.outcome == crate::agents::RunOutcome::Active || run.ended_at_ms.is_none();
    let is_here = !run.host_id.is_empty() && run.host_id == *host_id && run.host.is_none();
    is_active && !(is_here && is_abandoned(&run.yinz_session_name))
}

/// Validate archive ownership and lifecycle before preparing a resume command.
/// See [`may_be_live`] for `is_abandoned`.
pub fn resume_directory<'a>(
    run: &'a crate::agents::AgentRunHeader,
    host_id: &HostId,
    is_abandoned: impl FnOnce(&SessionName) -> bool,
) -> Result<&'a str, String> {
    if may_be_live(run, host_id, is_abandoned) {
        return Err("This run is active; focus its live agent".into());
    }
    if !run.host_id.is_empty() && &run.host_id != host_id {
        return Err("Run belongs to an unmapped foreign host; resume on its owning host".into());
    }
    recorded_directory(run).ok_or_else(|| "Run has no recorded directory".into())
}

/// Providers keep a conversation in its original folder even after a directory change.
pub fn recorded_directory(run: &crate::agents::AgentRunHeader) -> Option<&str> {
    [&run.start_cwd, &run.cwd]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .find(|cwd| !cwd.trim().is_empty())
}
