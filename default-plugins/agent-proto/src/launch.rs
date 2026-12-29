//! Pure agent launch planning and pane aliases shared by the host and Scheme model bridge.
pub use crate::agent::launch::*;
use yinz_tile::prelude::AGENT_PANE_CONTEXT;
use yinz_types::internal_ids::{HostId, SessionName};

/// The plugin alias for each of the two agent panes.
///
/// Aliases rather than `yinz:` urls: plugin identity is (location, configuration), an alias
/// contributes its own block - `shared true` - to that configuration, and the keybindings open
/// both halves by alias. A second spelling would open a second pane rather than reach the one
/// already there.
/// The context that marks a command pane as an agent's.
///
/// The host reads this off the pane's originating plugin when the command exits, and it is
/// what tells `agent_exit` apart from an ordinary command pane holding on its exit code.
/// One spelling, here, because every route that starts an agent has to carry it: the two
/// host calls that set it themselves, and `agent_spawn`'s no-checkout route, which opens an
/// ordinary command pane and so has to say so.
pub fn agent_pane_context() -> std::collections::BTreeMap<String, String> {
    std::collections::BTreeMap::from([(AGENT_PANE_CONTEXT.to_owned(), "true".to_owned())])
}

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

/// Validate archive ownership and lifecycle before either UI prepares a resume command.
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

pub const AGENTS_ALIAS: &str = "agents";

/// Match the Agents panel's keybinding configuration so plugin launches reuse its instance.
/// `awaits_placement` keeps it hidden until Agents resolves its geometry.
pub fn overlay_configuration() -> std::collections::BTreeMap<String, String> {
    let mut configuration = std::collections::BTreeMap::new();
    configuration.insert("overlay".to_owned(), "true".to_owned());
    configuration.insert("awaits_placement".to_owned(), "true".to_owned());
    configuration
}
