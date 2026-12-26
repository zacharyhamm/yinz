//! What is left of a transfer whose servers died, and how to end it.
use super::*;
use std::collections::{BTreeMap, HashMap};
use yinz_types::{
    data::WarpedPane,
    pane_id::PaneId,
    session_migration::{SessionMigrationSnapshot, TerminalOwner},
};

/// What a terminal of a transfer still has. Every doubt is [`Self::Uncertain`]: a program that is
/// taken for dead is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalState {
    /// Its command had ended before the transfer, and only its output is kept.
    Held,
    Dead,
    Alive,
    Uncertain,
}

/// The state of every terminal that `snapshot` names anywhere. The inventory names all of them
/// in every phase and version; the rest of the snapshot is only complete once it is released.
pub(super) fn classify_terminals(
    snapshot: &SessionMigrationSnapshot,
) -> BTreeMap<PaneId, TerminalState> {
    let payloads = payloads(snapshot);
    let listed = snapshot.inventory.tabs.iter().flat_map(|tab| &tab.panes);
    let slots = snapshot.tabs.iter().flat_map(|tab| &tab.slots);
    let owned = snapshot.ownership.iter().map(|(id, _)| id);
    let recorded = snapshot.terminals.iter().map(|(id, _)| id);
    listed
        .chain(slots)
        .chain(owned)
        .chain(recorded)
        .filter(|id| matches!(id, PaneId::Terminal(_)))
        .map(|id| {
            let owners: Vec<_> = snapshot
                .terminals
                .iter()
                .filter(|(owned, _)| owned == id)
                .map(|(_, owner)| owner)
                .collect();
            (*id, terminal_state(&owners, payloads.get(id).copied()))
        })
        .collect()
}

/// The saved content of each terminal. A tab saves it in slot order without naming the terminals,
/// so one whose numbers differ tells nothing.
fn payloads(snapshot: &SessionMigrationSnapshot) -> HashMap<PaneId, &WarpedPane> {
    let mut found = HashMap::new();
    let mut ambiguous = Vec::new();
    for tab in &snapshot.tabs {
        let slots: Vec<_> = tab
            .slots
            .iter()
            .filter(|id| matches!(id, PaneId::Terminal(_)))
            .collect();
        let panes: Vec<_> = tab
            .payload
            .tiled_panes
            .iter()
            .chain(&tab.payload.floating_panes)
            .collect();
        if slots.len() != panes.len() {
            continue;
        }
        for (id, pane) in slots.into_iter().zip(panes) {
            if found.insert(*id, pane).is_some() {
                ambiguous.push(*id);
            }
        }
    }
    for id in ambiguous {
        found.remove(&id);
    }
    found
}

fn terminal_state(owners: &[&TerminalOwner], payload: Option<&WarpedPane>) -> TerminalState {
    // The source also gives up a terminal this way after its supervisor was lost.
    if payload.is_some_and(|pane| pane.held.is_some()) {
        return TerminalState::Held;
    }
    match owners {
        [TerminalOwner::Held] if payload.is_none() => TerminalState::Held,
        [TerminalOwner::Supervisor { pid, incarnation }] => {
            let exited = yinz_process::liveness::incarnation_has_exited(*pid, incarnation.as_ref())
                .with_context(|| format!("inspect supervisor {pid}"))
                .to_log();
            match exited {
                Ok(true) => TerminalState::Dead,
                Ok(false) => TerminalState::Alive,
                Err(_) => TerminalState::Uncertain,
            }
        },
        [] => payload.map_or(TerminalState::Uncertain, unrecorded_supervisor),
        _ => TerminalState::Uncertain,
    }
}

/// A terminal of v0.1.3 or earlier, which only saved where its supervisor listens. Nothing but a
/// socket that is still there and refuses proves that supervisor gone.
fn unrecorded_supervisor(pane: &WarpedPane) -> TerminalState {
    use std::os::unix::fs::FileTypeExt;
    let socket = &pane.control_socket;
    if pane.remote.is_some()
        || !std::fs::symlink_metadata(socket).is_ok_and(|file| file.file_type().is_socket())
    {
        return TerminalState::Uncertain;
    }
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => TerminalState::Alive,
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => TerminalState::Dead,
        Err(_) => TerminalState::Uncertain,
    }
}
