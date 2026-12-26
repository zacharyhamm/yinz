//! What is left of a transfer whose servers died, and how to end it.
use super::*;
use std::collections::{BTreeMap, HashMap};
use yinz_ipc::session_ownership::SessionOwnership;
use yinz_runtime::session_checkpoint::{saved_layout, shell_argument};
use yinz_types::{
    data::WarpedPane,
    internal_ids::SessionName,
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

/// For tests that need the classification to be the condition that they have met.
#[cfg(test)]
pub(in crate::live_update) fn every_program_has_ended(snapshot: &SessionMigrationSnapshot) -> bool {
    classify_terminals(snapshot)
        .values()
        .all(|state| *state == TerminalState::Dead)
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

/// A server of the operation, as far as it can be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerState {
    /// There never was one.
    Absent,
    /// Its process is proven to be gone.
    Dead,
    /// It answers, under a name that only this operation uses.
    Private,
    /// It answers under the name of a session.
    Public,
    Uncertain,
}

/// Who has the name of the interrupted session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NameOwner {
    Free,
    /// A server of this operation.
    Ours,
    /// Another session.
    Taken,
    /// A server that starts or ends, or an error. It may be any of the others in a moment.
    Unclear,
}

/// What a recovery finds of a transfer.
#[derive(Clone, Debug)]
pub(super) struct Remains {
    pub(super) handoff_committed: bool,
    /// A recovery has given input back to a session.
    pub(super) source_restored: bool,
    pub(super) original: ServerState,
    pub(super) recovery: ServerState,
    pub(super) replacement: ServerState,
    pub(super) terminals: BTreeMap<PaneId, TerminalState>,
    pub(super) name: NameOwner,
    pub(super) replayable: bool,
}

/// Why a transfer ends without a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ending {
    /// The session that an earlier recovery restored has ended.
    RestoredSessionEnded,
    ProgramsEnded,
    /// Only finished panes are left, and another session has the name.
    NameTaken,
    /// Only finished panes are left, and the snapshot does not have all of them.
    NotReplayable,
}

impl Remains {
    /// Whether nothing is left that a recovery could bring back. `None` leaves the decision to
    /// the recovery.
    pub(super) fn ending(&self) -> Option<Ending> {
        use ServerState::{Absent, Dead, Private, Public, Uncertain};
        if self.handoff_committed
            || self.original != Dead
            || self.replacement == Uncertain
            || self
                .terminals
                .values()
                .any(|state| matches!(state, TerminalState::Alive | TerminalState::Uncertain))
        {
            return None;
        }
        if self.source_restored {
            // That server is the user's session, and the snapshot is stale. Without a recovery
            // server it was the original one.
            return matches!(self.recovery, Absent | Dead).then_some(Ending::RestoredSessionEnded);
        }
        if matches!(self.recovery, Public | Uncertain) {
            return None;
        }
        debug_assert!(matches!(self.recovery, Absent | Dead | Private));
        if self
            .terminals
            .values()
            .any(|state| *state == TerminalState::Dead)
        {
            Some(Ending::ProgramsEnded)
        } else if self.name == NameOwner::Taken {
            Some(Ending::NameTaken)
        } else {
            (!self.replayable).then_some(Ending::NotReplayable)
        }
    }
}

type Reached = Option<(Connection, RecordedServer)>;

fn state_at(store: &Store, socket: &Path) -> ServerState {
    let private = private_names(&store.journal.operation);
    if private
        .iter()
        .any(|name| store.journal.source_socket.with_file_name(name) == socket)
    {
        ServerState::Private
    } else {
        ServerState::Public
    }
}

fn unreached(server: Option<&RecordedServer>) -> ServerState {
    match server {
        None => ServerState::Absent,
        Some(server) if ensure_process_dead(server).is_ok() => ServerState::Dead,
        Some(_) => ServerState::Uncertain,
    }
}

fn reach(store: &Store, server: Option<RecordedServer>) -> (ServerState, Reached) {
    if let Some(server) = &server
        && let Some((connection, socket)) = find_server(store, &server.identity)
    {
        return (state_at(store, &socket), Some((connection, server.clone())));
    }
    (unreached(server.as_ref()), None)
}

/// The server that an earlier recovery started. A crash can have kept it from being recorded, but
/// only this operation uses its endpoint.
fn reach_recovery(store: &Store) -> (ServerState, Reached) {
    let recorded = store
        .journal
        .recovery_source_identity
        .clone()
        .map(|identity| RecordedServer {
            identity,
            incarnation: store.journal.recovery_source_incarnation.clone(),
        });
    let found = reach(store, recorded);
    if found.1.is_some() {
        return found;
    }
    let operation = &store.journal.operation;
    let socket = store
        .journal
        .source_socket
        .with_file_name(format!(".rollback-{operation}"));
    let uncertain = (ServerState::Uncertain, None);
    match listens(&socket) {
        Ok(true) => {},
        Ok(false) => {
            // One that starts has the claim before it listens.
            return match SessionOwnership::acquire(&socket) {
                Ok(Some(_)) => found,
                Ok(None) | Err(_) => uncertain,
            };
        },
        Err(_) => return uncertain,
    }
    let answer = Connection::connect(&socket).and_then(|mut connection| {
        let status = connection.request(operation, Command::Identity)?;
        Ok((connection, status))
    });
    let Ok((connection, status)) = answer else {
        return uncertain;
    };
    let ours = status["initialized"].as_bool() == Some(false)
        || status["update_operation"].as_str() == Some(operation);
    match serde_json::from_value(status) {
        Ok(identity) if ours => {
            let incarnation = read_incarnation(&identity);
            (
                ServerState::Private,
                Some((
                    connection,
                    RecordedServer {
                        identity,
                        incarnation,
                    },
                )),
            )
        },
        _ => uncertain,
    }
}

/// Whether a server accepts connections at `socket`.
fn listens(socket: &Path) -> Result<bool> {
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        },
        Err(error) => Err(error).with_context(|| format!("connect to {}", socket.display())),
    }
}

/// Who has the name of the interrupted session. Leaves its socket and its claim as they are.
pub(super) fn name_owner(store: &Store) -> NameOwner {
    let socket = public_socket(&store.journal);
    let owner = (|| -> Result<NameOwner> {
        let listening = listens(&socket)?;
        if listening {
            let journal = &store.journal;
            let ours = [
                journal.source.as_ref().map(server_identity),
                journal.recovery_source_identity.clone(),
                journal.replacement_identity.clone(),
            ];
            // A server that is too old to answer is none of them.
            let answer = Connection::connect(&socket).and_then(|mut connection| {
                connection.request_until(
                    &journal.operation,
                    Command::Identity,
                    Instant::now() + Duration::from_secs(10),
                )
            });
            if let Ok(answer) = answer
                && let Ok(identity) = serde_json::from_value(answer)
                && ours.contains(&Some(identity))
            {
                return Ok(NameOwner::Ours);
            }
        }
        let claimed = SessionOwnership::acquire(&socket)?.is_none();
        Ok(match (listening, claimed) {
            (true, true) => NameOwner::Taken,
            (false, false) => NameOwner::Free,
            _ => NameOwner::Unclear,
        })
    })();
    owner
        .context("look for the owner of an interrupted session's name")
        .to_log()
        .unwrap_or(NameOwner::Unclear)
}

/// The names that only the servers of `operation` use, with the one whose folder has the latest
/// layout first. The replacement saves only after it has taken the session's name, and keeps the
/// folder if it has to give that name back. Before, the folder is with the source.
fn private_names(operation: &str) -> [String; 3] {
    [
        replacement_name(operation),
        format!(".retired-{operation}"),
        format!(".rollback-{operation}"),
    ]
}

/// End a transfer of which nothing is left to recover. Returns false, having changed nothing, if
/// the recovery has to go on.
pub(super) fn end_if_nothing_is_left(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
) -> Result<bool> {
    let journal = &store.journal;
    let Some(source) = &journal.source else {
        return Ok(false);
    };
    let session = source.session.clone();
    let original = RecordedServer {
        identity: server_identity(source),
        incarnation: journal.source_incarnation.clone(),
    };
    if journal.handoff_committed || ensure_process_dead(&original).is_err() {
        return Ok(false);
    }
    // What cannot be read may name programs that still run.
    let Ok(snapshot) = read_own_snapshot(store)
        .context("look for what is left of an interrupted transfer")
        .to_log()
    else {
        return Ok(false);
    };
    let (recovery, recovery_server) = reach_recovery(store);
    let (mut replacement, replacement_server) = reach(store, replacement_server(store));
    if replacement == ServerState::Absent && journal.replacement.is_some() {
        replacement = ServerState::Uncertain;
    }
    let remains = Remains {
        handoff_committed: false,
        source_restored: journal.source_restored,
        original: ServerState::Dead,
        recovery,
        replacement,
        terminals: classify_terminals(&snapshot),
        name: name_owner(store),
        replayable: ensure_replayable(&snapshot).is_ok(),
    };
    let ending = remains.ending();
    log::info!(
        "update {}: {remains:?} ends as {ending:?}",
        store.journal.operation
    );
    let Some(ending) = ending else {
        return Ok(false);
    };
    store.phase(Phase::Recovering)?;
    let result = (|| {
        if let Some((mut connection, server)) = replacement_server {
            let stopped = release_destination(store, &mut connection, &session)
                .and_then(|()| stop_server(&mut connection, &store.journal.operation, &server));
            if let Err(error) = stopped {
                await_process_death(&server).map_err(|_| error)?;
            }
        }
        if let Some((mut connection, server)) = recovery_server {
            anyhow::ensure!(
                !store.journal.source_restored,
                "the recovery server is the restored session"
            );
            if let Err(error) = stop_server(&mut connection, &store.journal.operation, &server) {
                await_process_death(&server).map_err(|_| error)?;
            }
        }
        roll_back_without_source(paths, store)?;
        leave_other_hosts(&mut store.journal);
        anyhow::ensure!(
            store
                .journal
                .participants
                .iter()
                .all(|participant| matches!(
                    participant.state.as_str(),
                    "inventoried" | "rolled_back"
                )),
            "nothing is left of the session to recover, and its installations on this host still \
             require recovery: {}",
            store.journal.errors.join("; ")
        );
        store.save()?;
        cleanup_remote_helpers(paths, store)?;
        let kept = return_saved_layout(paths, &store.journal);
        for name in private_names(&store.journal.operation) {
            forget_private_name(paths, &store.journal, &name, Layout::Keep);
        }
        let taken = name_owner(store) == NameOwner::Taken;
        let layout = kept.or_else(|| {
            let name = SessionName::new(session.clone());
            (!taken && yinz_session::sessions::is_resurrectable(paths, &name)).then_some(name)
        });
        store
            .journal
            .errors
            .push(ending.reason(&session, layout.as_ref()));
        store.phase(Phase::Failed)
    })();
    if result.is_err() {
        store.phase(Phase::RecoveryRequired)?;
    }
    result.map(|()| true)
}

impl Ending {
    /// `layout` is the name under which the session can be resurrected.
    pub(super) fn reason(self, session: &str, layout: Option<&SessionName>) -> String {
        let shown = session.escape_debug();
        let mut reason = match self {
            Self::RestoredSessionEnded => format!(
                "{}the session {shown} that an earlier recovery restored has \
                 ended since. Programs that were started in it can still run: `yinz pty-host \
                 list` shows them, and `yinz pty-host adopt ID` takes one over. `yinz \
                 kill-session {}` would end them.",
                journal::RESTORED_SESSION_ENDED,
                shell_argument(session)
            ),
            Self::ProgramsEnded => format!(
                "The programs of session {shown} had ended before its update could be recovered. \
                 The previous installation was restored."
            ),
            Self::NameTaken => format!(
                "Another session now has the name {shown}, so the finished panes of the \
                 interrupted session were not restored. The previous installation was."
            ),
            Self::NotReplayable => format!(
                "The interrupted transfer of session {shown} had only finished panes and cannot \
                 be replayed, so they were not restored. The previous installation was."
            ),
        };
        if let Some(layout) = layout {
            reason += &format!(
                " `yinz attach {}` resurrects the session from its saved layout.",
                shell_argument(layout.as_str())
            );
        }
        reason
    }
}

/// What to do about another session that has the name of the interrupted one. The programs that
/// the recovery protects can be detached at this point, with that name as their label, and then
/// ending the other session ends them too, whatever it is called by then.
pub(super) fn name_taken_note(session: &str) -> String {
    let name = shell_argument(session);
    format!(
        "Another session is now called {}. Rename it with `yinz --session {name} action \
         rename-session NEW_NAME`, then run `yinz update --recover --session {name}`. Until that \
         has succeeded, do not run `yinz kill-session {name}` or `yinz kill-session NEW_NAME`: it \
         would also end the programs of the interrupted session, which `yinz pty-host list` shows \
         as orphaned. `yinz pty-host adopt ID` takes over one of those instead",
        session.escape_debug()
    )
}

/// End the process of a server of this operation. [`Connection::kill`] would also end every
/// detached program that is labelled with the session's name, among them those of another session.
pub(super) fn stop_server(
    connection: &mut Connection,
    operation: &str,
    server: &RecordedServer,
) -> Result<()> {
    let pid = server.identity.server_pid;
    anyhow::ensure!(
        pid != std::process::id(),
        "refusing to stop the update coordinator itself"
    );
    let running =
        yinz_process::liveness::incarnation(pid).context("identify the server to stop")?;
    if server.incarnation.is_some() {
        anyhow::ensure!(
            ensure_process_dead(server).is_err(),
            "pid {pid} belongs to a different process than the server to stop"
        );
    }
    verify_identity(connection, operation, &server.identity)?;
    anyhow::ensure!(
        yinz_process::liveness::incarnation(pid).context("identify the server to stop")? == running,
        "pid {pid} was reused while its server was asked for its identity"
    );
    let raw = i32::try_from(pid).context("server pid is out of range")?;
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(raw),
        nix::sys::signal::Signal::SIGKILL,
    )
    .with_context(|| format!("stop server {pid}"))?;
    await_process_death(&RecordedServer {
        identity: server.identity.clone(),
        incarnation: Some(running),
    })
}

/// What happens to a layout that is saved under a private name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Keep,
    /// The session runs and saves its own.
    Discard,
}

/// Remove the socket and the folder that a server left under `name`, which only this operation
/// uses. It was killed, so it could not. Decides nothing.
pub(super) fn forget_private_name(
    paths: &yinz_runtime::RuntimePaths,
    journal: &Journal,
    name: &str,
    layout: Layout,
) {
    let socket = journal.source_socket.with_file_name(name);
    let folder = paths.session_info_folder(&SessionName::new(name));
    (|| -> Result<()> {
        let _claim = SessionOwnership::acquire(&socket)?.context("a server has this name")?;
        anyhow::ensure!(!listens(&socket)?, "a server listens under this name");
        match std::fs::symlink_metadata(&socket) {
            Ok(file) if yinz_ipc::consts::is_ipc_socket(&file.file_type()) => {
                std::fs::remove_file(&socket).context("remove its socket")?;
            },
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).context("inspect its socket")
            },
            _ => {},
        }
        if layout == Layout::Keep && saved_layout(&folder)?.is_some() {
            return Ok(());
        }
        match std::fs::remove_dir_all(&folder) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).context("remove its folder")
            },
            _ => Ok(()),
        }
    })()
    .with_context(|| format!("clean up after the update server {name}"))
    .non_fatal();
}

/// The source or the replacement can have died with the session's folder under a private name,
/// where nobody would look for its saved layout. Move it back. Returns the name that has it if
/// the session's own name is in use, or has another saved layout.
fn return_saved_layout(
    paths: &yinz_runtime::RuntimePaths,
    journal: &Journal,
) -> Option<SessionName> {
    let has_layout = |name: &SessionName| {
        saved_layout(&paths.session_info_folder(name))
            .to_log()
            .is_ok_and(|layout| layout.is_some())
    };
    let private = private_names(&journal.operation)
        .map(SessionName::new)
        .into_iter()
        .find(has_layout)?;
    let moved = (|| -> Result<bool> {
        let socket = public_socket(journal);
        let session = socket.file_name().context("session socket has no name")?;
        let folder = paths.session_info_folder(&SessionName::new(session.to_string_lossy()));
        let Some(_claim) = SessionOwnership::acquire(&socket)? else {
            return Ok(false);
        };
        if saved_layout(&folder)?.is_some() {
            return Ok(false);
        }
        // Without a layout, all it can tell is that a server without one crashed.
        let replaced = paths.session_info_folder(&SessionName::new(format!(
            ".replaced-{}",
            journal.operation
        )));
        let occupied = folder
            .try_exists()
            .context("inspect the session's folder")?;
        if occupied {
            std::fs::rename(&folder, &replaced).context("set the session's folder aside")?;
        }
        let returned = std::fs::rename(paths.session_info_folder(&private), &folder)
            .context("move the saved layout back to the session's name");
        if occupied {
            if returned.is_ok() {
                std::fs::remove_dir_all(&replaced).context("remove a folder without a layout")
            } else {
                std::fs::rename(&replaced, &folder).context("put the session's folder back")
            }
            .non_fatal();
        }
        returned?;
        std::fs::File::open(paths.session_info_dir())
            .and_then(|directory| directory.sync_all())
            .context("sync the saved sessions")
            .non_fatal();
        Ok(true)
    })();
    match moved.to_log() {
        Ok(true) => None,
        Ok(false) | Err(_) => Some(private),
    }
}

/// Nothing is left that could ask an installation on another host to roll back. Leave that to its
/// next update, or to its user.
pub(super) fn leave_other_hosts(journal: &mut Journal) {
    let server_host = journal
        .participants
        .iter()
        .find(|participant| matches!(participant.route, Route::Server))
        .map(|participant| participant.installation.host.clone());
    let due: Vec<Participant> = journal
        .participants
        .iter()
        .filter(|participant| {
            !matches!(participant.state.as_str(), "inventoried" | "rolled_back")
                && match participant.route {
                    Route::Server => false,
                    Route::Client(_) => {
                        server_host.as_ref() != Some(&participant.installation.host)
                    },
                    Route::Remote { .. } => !journal.participants.iter().any(|other| {
                        matches!(other.route, Route::Server)
                            && same_installation(&other.installation, &participant.installation)
                    }),
                }
        })
        .cloned()
        .collect();
    for participant in due {
        if !journal
            .participants
            .iter()
            .any(|other| same_installation(&other.installation, &participant.installation))
        {
            continue;
        }
        journal
            .participants
            .retain(|other| !same_installation(&other.installation, &participant.installation));
        journal.errors.push(format!(
            "The installation {} on {} can still have the release of this update. Its rollback is \
             due, and its next update starts with it",
            participant.installation.executable.display(),
            participant.place(),
        ));
        journal.left_behind.push(participant);
    }
}
