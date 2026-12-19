//! Confirms that a tab or pane chosen from a session list is still open in its session.
//!
//! The list can come from a checkpoint, and a later tab can take a closed tab's ID, so the choice
//! carries the incarnation of the tab it was listed under.

use crate::PaneId;
use anyhow::ensure;
use crossbeam::channel::bounded;
use serde::Deserialize;
use std::path::Path;
use std::time::{Duration, Instant};
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_ipc::consts::ipc_connect;
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::PaneListEntry;
use yinz_types::input::actions::Action;
use yinz_types::internal_ids::{SessionName, TabPosition};

/// The peer gives its screen thread one second before it reports a failure.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// A tab, or a pane in one, as it was listed when it was chosen.
pub(crate) struct Choice<'a> {
    pub(crate) session: &'a SessionName,
    pub(crate) tab_incarnation: &'a str,
    pub(crate) pane: Option<PaneId>,
}

/// The fields of a `list-panes` entry that identify a destination. [`PaneListEntry`] cannot be
/// read back while a pane is in a pane group.
#[derive(Deserialize)]
struct LivePane {
    id: u32,
    is_plugin: bool,
    is_selectable: bool,
    is_suppressed: bool,
    tab_position: TabPosition,
    #[serde(default)]
    tab_incarnation: Option<String>,
}

impl From<PaneListEntry> for LivePane {
    fn from(entry: PaneListEntry) -> Self {
        let (id, is_plugin) = entry.pane_info.id.legacy_parts();
        Self {
            id,
            is_plugin,
            is_selectable: entry.pane_info.focus.is_selectable,
            is_suppressed: entry.pane_info.focus.is_suppressed,
            tab_position: entry.tab_position,
            tab_incarnation: entry.tab_incarnation,
        }
    }
}

// The palette shows one line of a refusal, so each one starts with what to do next.

/// Ask another session on this server's machine. Returns the position of the chosen tab, or of
/// the tab that holds the chosen pane, as the session reports it now.
pub(crate) fn confirm_in_peer(sockets: &Path, choice: &Choice<'_>) -> Result<TabPosition> {
    let panes = peer_panes(sockets, choice.session, Instant::now() + CONFIRM_TIMEOUT)
        .with_context(|| {
            format!(
                "Try again or use Switch session. Session {} did not confirm the selected tab or pane",
                choice.session
            )
        })?;
    find(&panes, choice)
}

/// Ask this session's own screen.
pub(crate) fn confirm_here(senders: &ThreadSenders, choice: &Choice<'_>) -> Result<TabPosition> {
    let (response_channel, response) = bounded(1);
    senders
        .send_to_screen(ScreenInstruction::ListPanes {
            show_all: true,
            response_channel,
        })
        .context("Failed to list this session's tabs")?;
    let panes: Vec<_> = response
        .recv_timeout(CONFIRM_TIMEOUT)
        .context("Try again. This session did not confirm the selected tab or pane")?
        .into_iter()
        .map(LivePane::from)
        .collect();
    find(&panes, choice)
}

fn find(panes: &[LivePane], choice: &Choice<'_>) -> Result<TabPosition> {
    let session = choice.session;
    if panes.iter().all(|pane| pane.tab_incarnation.is_none()) {
        bail!(
            "Use Switch session instead. Session {session} runs an older Yinz that cannot confirm a tab or pane"
        );
    }
    // The incarnation also proves that the server that listed the pane is still running, so a
    // pane ID cannot have been reused.
    let tab = panes
        .iter()
        .find(|pane| pane.tab_incarnation.as_deref() == Some(choice.tab_incarnation))
        .with_context(|| format!("Tab no longer exists in session {session}. Select again"))?;
    let Some(id) = choice.pane else {
        return Ok(tab.tab_position);
    };
    panes
        .iter()
        .find(|pane| {
            (pane.id, pane.is_plugin) == id.legacy_parts()
                && pane.is_selectable
                && !pane.is_suppressed
        })
        .map(|pane| pane.tab_position)
        .with_context(|| format!("Pane no longer exists in session {session}. Select again"))
}

fn peer_panes(sockets: &Path, session: &SessionName, deadline: Instant) -> Result<Vec<LivePane>> {
    let stream = ipc_connect(&sockets.join(session)).context("connect to the session")?;
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender
        .get_receiver::<ServerToClientMsg>()
        .context("read from the session")?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(!remaining.is_zero(), "the session did not accept in time");
    sender
        .set_send_timeout(Some(remaining))
        .context("limit the request time")?;
    let request = ClientToServerMsg::Action {
        action: Action::ListPanes {
            show_tab: false,
            show_command: false,
            show_state: false,
            show_geometry: false,
            // A tab can hold only panes that cannot be selected.
            show_all: true,
            output_json: true,
            // The lookup's time grows with the number of panes and can run a hook for each.
            omit_commands: true,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    };
    sender
        .send_client_msg_until(request, deadline)
        .context("ask for the live panes")?;
    loop {
        match receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Log { lines }, _) => {
                return serde_json::from_str(&lines.join("\n")).context("read the live panes");
            },
            IpcRecv::Msg(ServerToClientMsg::LogError { lines }, _) => bail!(lines.join("\n")),
            IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) | IpcRecv::Eof => {
                bail!("the session disconnected")
            },
            IpcRecv::Msg(_, _) if Instant::now() < deadline => {},
            _ => bail!("the session did not answer in time"),
        }
    }
}

#[cfg(test)]
#[path = "unit/live_destination.rs"]
pub(crate) mod tests;
