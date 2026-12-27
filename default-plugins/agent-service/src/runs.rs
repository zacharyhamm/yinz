//! The runs this server holds, and which pane each one is on.
//!
//! [`Runs`] reads stored runs, restores and adopts them, records agent events on them, and writes
//! them back. A run's header belongs to the server that owns the run. Its timeline takes entries
//! from every server that captured some.

mod persist;
mod record;
mod repair;

use crate::capture::Capture;
use crate::{Effects, PaneChange, State};
use agent_proto::{
    agents::{self, rows, AgentPane, AgentRun, AgentStatus, RunEntry, RunEntryKind, RunOutcome},
    store::{self, Backend, Owner},
};
use std::collections::{BTreeMap, BTreeSet};
use yinz_tile::prelude::*;

pub use repair::{RepairReport, RepairRequest, RepairSnapshot, RepairedMessage};

/// Why a held run has an unsaved change. A later reason replaces an earlier one, never the
/// reverse: closing a run whose adoption is unsaved leaves the adoption pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pending {
    Edit,
    /// The pane left. The write must match the owner in the stored row.
    Release,
    Adopt,
}

/// One validated run and what is known about its stored copy.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    run: AgentRun,
    /// The stored header, without entries. Its owner is the owner in the stored row.
    base: AgentRun,
    /// The storage revision `base` was read at.
    revision: DataRevision,
    /// The owner in the stored row while the run is this server's. A rename does not change it
    /// until a write is acknowledged. For a run adopted from another server it is the name this
    /// server had then, so the row of a source that still has the run does not match.
    stored_as: Owner,
    /// The headers this server tried to write since it last knew the stored one, where the write
    /// failed without a conflict. Any of them can be the stored header: a reply can be lost after the
    /// commit. A successful write or a merge settles which one it is and empties this.
    unconfirmed: Vec<AgentRun>,
    /// The last revision that has an entry row. Entries above it are unsaved.
    stored_through: u64,
    /// The run's revision when it was loaded or last written. Entries above it were added here.
    known_through: u64,
    /// Revisions of stored tool entries whose content is no longer held, by event id.
    tool_ids: BTreeMap<String, u64>,
    pending: Option<Pending>,
    /// A stored copy may exist, but reading it failed. Its owner is not known.
    is_unread: bool,
}

impl Held {
    /// A run that is not stored, as far as is known.
    fn new(run: AgentRun) -> Self {
        Self {
            base: run.clone(),
            stored_as: run.owner(),
            unconfirmed: Vec::new(),
            run,
            revision: REV_ABSENT,
            stored_through: 0,
            known_through: 0,
            tool_ids: BTreeMap::new(),
            pending: None,
            is_unread: false,
        }
    }

    fn mark(&mut self, pending: Pending) {
        self.pending = self.pending.max(Some(pending));
    }

    /// Change the header. Nothing changes, and this returns false, if `owner` does not own the
    /// run. Adoption and the claim of a legacy run are the only header changes made without this.
    fn edit_header(
        &mut self,
        owner: &Owner,
        pending: Pending,
        edit: impl FnOnce(&mut AgentRun),
    ) -> bool {
        if self.run.owner() != *owner {
            return false;
        }
        let before = header_of(&mut self.run);
        edit(&mut self.run);
        if header_of(&mut self.run) != before {
            self.mark(pending);
        }
        true
    }

    /// The pane's location is also the run's while its agent is on the run.
    fn relocate(&mut self, owner: &Owner, pane: &AgentPane) {
        self.edit_header(owner, Pending::Edit, |run| {
            run.host.clone_from(&pane.host);
            run.bubblewrap.clone_from(&pane.bubblewrap);
            // A queued event can still belong to the conversation this pane just replaced.
            if pane.provider_agent.as_ref().is_some_and(|agent| {
                agent.kind == run.kind
                    && agent.session_id.as_deref().unwrap_or_default() == run.session_id
            }) {
                run.settings.update(&pane.settings);
            }
        });
    }

    fn recorded(&self, event_id: &str) -> Option<u64> {
        self.run
            .entries
            .iter()
            .find(|entry| entry.event_id.as_deref() == Some(event_id))
            .map(|entry| entry.revision)
            .or_else(|| self.tool_ids.get(event_id).copied())
    }
}

/// A copy of everything but the entries, without copying those first.
fn header_of(run: &mut AgentRun) -> AgentRun {
    let entries = std::mem::take(&mut run.entries);
    let header = run.clone();
    run.entries = entries;
    header
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    run: String,
    /// Whether the pane's own record has shown its agent on this run, and the run id was
    /// published to it. Terminal ids restart after a resurrection, so a stored row alone does not
    /// prove that its pane runs the conversation.
    confirmed: bool,
}

/// The run that a pane's agent was last seen on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LastRun {
    run: String,
    /// The agent has gone, but its record can keep naming the run. Only an event, or a record
    /// that names another run, shows that the pane has a new agent.
    ended: bool,
}

impl LastRun {
    fn is_on(&self, run: &str) -> bool {
        !self.ended && self.run == run
    }
}

/// At most one pane holds a run. It keeps the run while its agent is on it, and every other live
/// pane on the run, visible or suppressed, waits. Who waits is read from each view, not stored.
#[derive(Clone, Debug, Default)]
pub struct Runs {
    owner: Owner,
    held: BTreeMap<String, Held>,
    bindings: BTreeMap<u32, Binding>,
    last_runs: BTreeMap<u32, LastRun>,
    /// For each pane with a published run id, or a clear, that no view has shown yet: the id its
    /// record last showed, then every id published since. A view can be older than any of these.
    unseen: BTreeMap<u32, Vec<Option<String>>>,
    /// Messages that are still arriving.
    capture: Capture,
    /// Events that came before a view they can be judged by.
    queued: Vec<record::Queued>,
    /// The events of each process that was replaced before a view could judge them.
    replaced: Vec<Vec<record::Past>>,
    /// The last run that each pane's agent left while the pane stayed, for a context clear.
    predecessors: BTreeMap<u32, record::Predecessor>,
    /// Runs to summarize, in the order they ended.
    finished: Vec<String>,
}

/// The run each agent of one settled view is on.
struct View {
    /// The run each pane's record names, even if its agent has gone.
    named: BTreeMap<u32, String>,
    /// The live panes on a run, in the order they take one: visible panes first, then by id.
    live: Vec<(u32, String)>,
    /// Panes whose run could not be determined because a read failed.
    unresolved: BTreeSet<u32>,
}

impl View {
    fn is_on(&self, pane: u32, run: &str) -> bool {
        self.live.iter().any(|(id, on)| *id == pane && on == run)
    }

    /// Like `is_on`, but also true for an agent that has gone.
    fn names(&self, pane: u32, run: &str) -> bool {
        self.named.get(&pane).is_some_and(|id| id == run)
    }
}

/// Late events may name a new run across several observations of one startup replay.
pub(crate) type LateSettings = BTreeMap<(u32, String), AgentSettings>;

/// Work in progress while one view settles or one event is recorded.
struct Update<'a> {
    state: &'a State,
    panes: BTreeMap<u32, &'a AgentPane>,
    now_ms: i64,
    commands: Vec<PluginCommand>,
    /// Panes whose run another pane took, because no record showed their agent on it.
    displaced: BTreeSet<(u32, String)>,
    /// Only runs first seen through late events in this batch can take their settings.
    late_settings: &'a mut LateSettings,
}

impl<'a> Update<'a> {
    fn new(state: &'a State, now_ms: i64, late_settings: &'a mut LateSettings) -> Self {
        Self {
            state,
            panes: state.all_panes().map(|pane| (pane.pane_id, pane)).collect(),
            now_ms,
            commands: Vec::new(),
            displaced: BTreeSet::new(),
            late_settings,
        }
    }

    /// The run id in a pane's record.
    fn recorded(&self, pane: u32) -> Option<&str> {
        let agent = self.panes.get(&pane)?.provider_agent.as_ref()?;
        let id = agent.run_id.as_deref()?.trim();
        (!id.is_empty()).then_some(id)
    }
}

impl Runs {
    pub(crate) fn headers(&self) -> Vec<agent_proto::agents::AgentRunHeader> {
        self.held
            .values()
            .filter(|h| h.run.owner() == self.owner)
            .map(|h| h.run.header())
            .collect()
    }

    /// The revision of the entry with this event id, including tool entries no longer held.
    pub fn recorded_revision(&self, run_id: &str, event_id: &str) -> Option<u64> {
        self.held.get(run_id)?.recorded(event_id)
    }

    /// The run bound to a pane.
    pub fn run_on(&self, pane: TerminalId) -> Option<&str> {
        self.bindings
            .get(&pane.get())
            .map(|binding| binding.run.as_str())
    }

    /// The runs of this server that ended since the last call and can be summarized.
    pub fn take_finished(&mut self) -> Vec<String> {
        std::mem::take(&mut self.finished)
    }

    /// Bind this server's stored active runs to the panes in their rows. Call it before
    /// [`settle`](Self::settle) for the same state. Runs that cannot be read are reported and
    /// the others are still restored.
    pub fn restore(&mut self, state: &State, backend: &impl Backend) -> Result<()> {
        if !state.owner().is_known() {
            return Ok(());
        }
        self.follow_owner(state.owner());
        let stored = store::fetch_all(backend, rows::active_runs_request(&self.owner))
            .map_err(|err| anyhow!("fetching active runs: {err}"))?;
        let mut reserved: BTreeSet<u32> = self.bindings.keys().copied().collect();
        let mut errors = Vec::new();
        for row in split(stored) {
            let (header, revision) = match decode_header(&row) {
                Ok(decoded) => decoded,
                Err(err) => {
                    reserved.extend(undecoded_pane(&row));
                    errors.push(format!("{err:#}"));
                    continue;
                },
            };
            if header.ended_at_ms.is_some()
                || self.held.contains_key(&header.id)
                || !reserved.insert(header.pane_id)
            {
                continue;
            }
            match hydrate(header, revision, &BTreeSet::new(), backend) {
                Ok(mut held) => {
                    self.claim_legacy(&mut held);
                    self.bindings.insert(
                        held.run.pane_id,
                        Binding {
                            run: held.run.id.clone(),
                            confirmed: false,
                        },
                    );
                    self.held.insert(held.run.id.clone(), held);
                },
                Err(err) => errors.push(format!("{err:#}")),
            }
        }
        combined(errors)
    }

    /// Apply one state update, then the events that waited for it. Call it after every update, with
    /// that update's effects.
    ///
    /// The commands are valid even when an error is returned. Work that needed a failed read is
    /// tried again at the next settle.
    pub fn settle(
        &mut self,
        state: &State,
        effects: &Effects,
        now_ms: i64,
        backend: &impl Backend,
    ) -> (Vec<PluginCommand>, Result<()>) {
        if !state.owner().is_known() {
            return (Vec::new(), Ok(()));
        }
        self.follow_owner(state.owner());
        let Some(visible) = settled_panes(state) else {
            return (Vec::new(), Ok(()));
        };

        let ended: BTreeMap<u32, RunOutcome> = effects
            .panes
            .iter()
            .filter_map(|(pane, change)| match change {
                PaneChange::Replaced => Some((pane.get(), RunOutcome::Replaced)),
                PaneChange::CommandReleased => Some((pane.get(), RunOutcome::Closed)),
                _ => None,
            })
            .collect();
        let mut errors = Vec::new();
        let mut late_settings = LateSettings::new();
        let mut update = Update::new(state, now_ms, &mut late_settings);
        self.observe_published(&update);
        for events in std::mem::take(&mut self.replaced) {
            self.record_replaced(&events, &mut update, backend, &mut errors);
        }
        let view = self.view(&update, visible, &ended, backend, &mut errors);
        let (mut settled, closing) = self.keep_held(&ended, &view, &mut update);
        // A waiting pane that takes one of these runs opens it again before this returns.
        for (pane, outcome, pending) in closing {
            self.finish(pane, outcome, pending, &mut update);
        }
        // A pane that was rerun has a new agent, which continues nothing. Decide this by the change:
        // a run that another conversation displaced has the same outcome.
        self.predecessors.retain(|pane, _| {
            !ended.contains_key(pane)
                && update
                    .panes
                    .get(pane)
                    .is_some_and(|pane| pane.status == AgentStatus::Running && !has_exited(pane))
        });
        let takers = self.takers(&view, &mut settled, backend, &mut errors);
        // Unbind every run that moves before binding any: two panes can have each other's runs.
        for (_, run) in &takers {
            let holder = self
                .bindings
                .iter()
                .find(|(_, binding)| binding.run == *run);
            if let Some(holder) = holder.map(|(pane, _)| *pane)
                && let Some(binding) = self.bindings.remove(&holder)
            {
                self.unpublish(holder, &binding, &mut update);
                update.displaced.insert((holder, binding.run));
            }
        }
        for (pane, run) in takers {
            self.finish(pane, RunOutcome::Replaced, Pending::Edit, &mut update);
            self.adopt(pane, &run, &mut update);
        }
        self.record_queued(&mut update, backend, &mut errors);
        update.now_ms = now_ms;
        self.end_streams(&update);
        (update.commands, combined(errors))
    }

    /// Forget the published ids that this view shows or that can no longer reach their pane. The
    /// panes that are left have one still to come.
    fn observe_published(&mut self, update: &Update) {
        self.unseen.retain(|pane, ids| {
            if !update.panes.contains_key(pane) {
                return false;
            }
            let recorded = update.recorded(*pane);
            match ids.iter().position(|id| id.as_deref() == recorded) {
                Some(shown) => {
                    ids.drain(..shown);
                },
                // A new record can still receive them.
                None if recorded.is_none() => ids[0] = None,
                // Another writer's id replaced them.
                None => return false,
            }
            ids.len() > 1
        });
    }

    /// Give a pane its run id. `None` clears it.
    fn publish(&mut self, pane: u32, run: Option<&str>, update: &mut Update) {
        let run_id = run.map(str::to_owned);
        let ids = self
            .unseen
            .entry(pane)
            .or_insert_with(|| vec![update.recorded(pane).map(str::to_owned)]);
        if ids.last() != Some(&run_id) {
            ids.push(run_id.clone());
        }
        update.commands.push(PluginCommand::SetPaneAgentRun {
            pane_id: PaneId::Terminal(TerminalId::new(pane)),
            run_id,
        });
    }

    /// Clear the run id this binding gave its pane, or one the record kept from an earlier
    /// server, but not the id of another run.
    fn unpublish(&mut self, pane: u32, binding: &Binding, update: &mut Update) {
        let unseen = binding.confirmed && self.unseen.contains_key(&pane);
        if unseen || update.recorded(pane) == Some(&binding.run) {
            self.publish(pane, None, update);
        }
    }

    /// Follow a session rename. Bases keep the old owner until a write is acknowledged, and another
    /// server's runs keep theirs.
    fn follow_owner(&mut self, owner: &Owner) {
        if self.owner == *owner {
            return;
        }
        let previous = std::mem::replace(&mut self.owner, owner.clone());
        for held in self.held.values_mut() {
            if held.run.owner() != previous {
                continue;
            }
            held.run.host_id = owner.host_id.clone();
            held.run.yinz_session_name = owner.yinz_session_name.clone();
            held.mark(Pending::Edit);
        }
        for predecessor in self.predecessors.values_mut() {
            if predecessor.owner == previous {
                predecessor.owner = owner.clone();
            }
        }
    }

    /// A run from before rows named a host is this host's, if it has this session's name. The base
    /// keeps the empty host, and the claim goes out with the next write.
    fn claim_legacy(&self, held: &mut Held) {
        if held.run.yinz_session_name == self.owner.yinz_session_name {
            rows::claim_unowned_runs(std::slice::from_mut(&mut held.run), &self.owner);
        }
    }

    /// Load a run to hold. `None` only when the store has no such run.
    fn load(&self, run_id: &str, backend: &impl Backend) -> Result<Option<Held>> {
        let mut held = load(run_id, backend)?;
        if let Some(held) = &mut held {
            self.claim_legacy(held);
        }
        Ok(held)
    }

    /// Read which run each pane's agent is on, and note the agents that have gone.
    fn view(
        &mut self,
        update: &Update,
        visible: &[AgentPane],
        ended: &BTreeMap<u32, RunOutcome>,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) -> View {
        let mut view = View {
            named: BTreeMap::new(),
            live: Vec::new(),
            unresolved: BTreeSet::new(),
        };
        self.last_runs.retain(|id, _| update.panes.contains_key(id));
        for (&id, &pane) in &update.panes {
            let needed = is_active(pane) || self.bindings.contains_key(&id);
            if let Some(agent) = pane.provider_agent.as_ref().filter(|_| needed) {
                match self.agent_run(agent, backend) {
                    Ok(Some(run)) => {
                        view.named.insert(id, run);
                    },
                    Ok(None) => {},
                    Err(err) => {
                        view.unresolved.insert(id);
                        errors.push(format!("{err:#}"));
                    },
                }
            }
            let named = view.named.get(&id);
            match self.last_runs.get_mut(&id) {
                Some(last) if named.is_none_or(|run| *run == last.run) => {
                    last.ended |= ended.contains_key(&id) || has_exited(pane);
                },
                _ => {
                    if let Some(run) = named.cloned() {
                        let ended = has_exited(pane);
                        self.last_runs.insert(id, LastRun { run, ended });
                    }
                },
            }
            if let Some(run) = named
                && is_active(pane)
                && self.last_runs.get(&id).is_some_and(|last| !last.ended)
            {
                view.live.push((id, run.clone()));
            }
        }
        let visible: BTreeSet<u32> = visible.iter().map(|pane| pane.pane_id).collect();
        view.live
            .sort_by_key(|(id, _)| (!visible.contains(id), *id));
        view
    }

    /// The run an agent is on. The host keeps a record's run id when the agent changes session,
    /// so an id from the record counts only if that run's kind and session match the agent's.
    ///
    /// A run read here only for comparison is discarded.
    fn agent_run(&self, agent: &AgentInfo, backend: &impl Backend) -> Result<Option<String>> {
        let Some(named) = agents::stored_run_id(agent) else {
            return Ok(None);
        };
        let session = agent.session_id.as_deref().unwrap_or_default().trim();
        let derived = (!session.is_empty()).then(|| agents::session_run_id(&agent.kind, session));
        if derived.as_ref() == Some(&named) {
            return Ok(derived);
        }
        let matches = |run: &AgentRun| {
            let stored = run.session_id.trim();
            run.kind == agent.kind && (session.is_empty() || stored.is_empty() || stored == session)
        };
        let accepted = match self.held.get(&named) {
            Some(held) => matches(&held.run),
            None => read_header(&named, backend)?.is_some_and(|(run, _)| matches(&run)),
        };
        Ok(if accepted { Some(named) } else { derived })
    }

    /// Confirm and relocate the runs whose holder is on them. Returns the runs whose holder is
    /// decided, and the bindings whose pane or agent has gone.
    fn keep_held(
        &mut self,
        ended: &BTreeMap<u32, RunOutcome>,
        view: &View,
        update: &mut Update,
    ) -> (BTreeSet<String>, Vec<(u32, RunOutcome, Pending)>) {
        let mut settled = BTreeSet::new();
        let mut closing = Vec::new();
        let mut confirmed = Vec::new();
        for (&id, binding) in &mut self.bindings {
            let Some(pane) = update.panes.get(&id).copied() else {
                closing.push((id, RunOutcome::Closed, Pending::Release));
                continue;
            };
            if view.is_on(id, &binding.run) {
                if let Some(held) = self.held.get_mut(&binding.run) {
                    held.relocate(&self.owner, pane);
                }
                if !binding.confirmed {
                    binding.confirmed = true;
                    confirmed.push((id, binding.run.clone()));
                }
                settled.insert(binding.run.clone());
                continue;
            }
            // An exited agent ends an unconfirmed run only if it was on that run.
            let exited = has_exited(pane) && (binding.confirmed || view.names(id, &binding.run));
            let outcome = ended
                .get(&id)
                .copied()
                .or_else(|| exited.then_some(RunOutcome::Closed));
            if let Some(outcome) = outcome {
                closing.push((id, outcome, Pending::Edit));
            } else if view.unresolved.contains(&id) {
                settled.insert(binding.run.clone());
            }
        }
        for (pane, run) in confirmed {
            self.publish(pane, Some(&run), update);
        }
        (settled, closing)
    }

    /// The pane that takes each run without a holder that is on it. Such a run is loaded if it is
    /// not held yet.
    fn takers(
        &mut self,
        view: &View,
        settled: &mut BTreeSet<String>,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) -> Vec<(u32, String)> {
        let mut takers = Vec::new();
        for (pane, run) in &view.live {
            if !settled.insert(run.clone()) {
                continue;
            }
            if !self.held.contains_key(run) {
                match self.load(run, backend) {
                    Ok(Some(held)) => {
                        self.held.insert(run.clone(), held);
                    },
                    Ok(None) => continue,
                    Err(err) => {
                        errors.push(format!("{err:#}"));
                        continue;
                    },
                }
            }
            takers.push((*pane, run.clone()));
        }
        takers
    }

    /// Bind a held run to a pane whose agent is on it.
    fn adopt(&mut self, pane: u32, run: &str, update: &mut Update) {
        let Some(held) = self.held.get_mut(run) else {
            return;
        };
        if held.run.owner() != self.owner {
            held.stored_as = self.owner.clone();
        }
        held.run = held.run.clone().adopted_by(pane, &self.owner);
        held.mark(Pending::Adopt);
        if let Some(pane) = update.panes.get(&pane) {
            held.relocate(&self.owner, pane);
        }
        self.predecessors.remove(&pane);
        self.bind(pane, run, update);
    }

    fn bind(&mut self, pane: u32, run: &str, update: &mut Update) {
        self.bindings.insert(
            pane,
            Binding {
                run: run.to_owned(),
                confirmed: true,
            },
        );
        self.publish(pane, Some(run), update);
    }

    /// Close the run on this pane, if it has one. The run of a released pane can continue on
    /// another server, so this one does not summarize it. Whether it was released is up to
    /// `pending`: the run itself can still be marked as adopted.
    fn finish(&mut self, pane: u32, outcome: RunOutcome, pending: Pending, update: &mut Update) {
        let Some(binding) = self.bindings.remove(&pane) else {
            return;
        };
        if let Some(held) = self.held.get_mut(&binding.run) {
            held.edit_header(&self.owner, pending, |run| {
                run.outcome = outcome;
                run.ended_at_ms = Some(update.now_ms);
            });
            if binding.confirmed && pending != Pending::Release {
                let predecessor = record::Predecessor::of(&held.run);
                self.predecessors.insert(pane, predecessor);
            }
        }
        if pending != Pending::Release && self.is_ours(&binding.run) {
            self.summarize(&binding.run);
        }
        self.unpublish(pane, &binding, update);
    }

    fn summarize(&mut self, run: &str) {
        if !self.finished.iter().any(|id| id == run) {
            self.finished.push(run.to_owned());
        }
    }
}

/// The visible panes of a view that nothing newer is about to replace.
fn settled_panes(state: &State) -> Option<&[AgentPane]> {
    let panes = state.snapshot().panes.as_deref();
    panes.filter(|_| state.owner().is_known() && !state.is_settling())
}

fn has_exited(pane: &AgentPane) -> bool {
    pane.provider_agent
        .as_ref()
        .is_some_and(|agent| agent.state == AgentState::Exited)
}

fn is_active(pane: &AgentPane) -> bool {
    pane.status == AgentStatus::Running && pane.provider_agent.is_some() && !has_exited(pane)
}

fn fetch(backend: &impl Backend, request: &FetchRequest, run_id: &str) -> Result<DataRows> {
    backend
        .fetch(request)
        .map_err(|err| anyhow!("fetching {} for run {run_id}: {err}", request.entity))
}

/// Each row as a result of its own, so that one malformed row cannot hide behind another.
fn split(rows: DataRows) -> impl Iterator<Item = DataRows> {
    let columns = rows.columns;
    rows.rows.into_iter().map(move |row| DataRows {
        columns: columns.clone(),
        rows: vec![row],
        ..Default::default()
    })
}

fn value<'a>(row: &'a DataRows, column: &str) -> Option<&'a DataValue> {
    row.get(row.rows.first()?, column)
}

/// A revision must leave room for its successor in the store's signed column.
fn has_successor(revision: u64) -> bool {
    i64::try_from(revision).is_ok_and(|revision| revision < i64::MAX)
}

/// Decode one `agent_run` row and the storage revision it was read at.
fn decode_header(row: &DataRows) -> Result<(AgentRun, DataRevision)> {
    let Some(DataValue::Text(uid)) = value(row, "uid") else {
        return Err(anyhow!("a stored run has no id"));
    };
    let Some(DataValue::Int(revision)) = value(row, "rev") else {
        return Err(anyhow!("run {uid} has no storage revision"));
    };
    let run = rows::runs_from_rows(row)
        .pop()
        .filter(|run| run.id == *uid && has_successor(run.revision))
        .ok_or_else(|| anyhow!("run {uid} has a malformed header"))?;
    Ok((run, DataRevision::new(*revision)))
}

/// The pane in a row whose header did not decode, where it can still be read.
fn undecoded_pane(row: &DataRows) -> Option<u32> {
    let Some(DataValue::Text(payload)) = value(row, "payload") else {
        return None;
    };
    let payload: serde_json::Value = serde_json::from_str(payload).ok()?;
    payload.get("pane_id")?.as_u64()?.try_into().ok()
}

/// `None` only when the store has no such run.
fn read_header(run_id: &str, backend: &impl Backend) -> Result<Option<(AgentRun, DataRevision)>> {
    let rows = fetch(backend, &rows::run_by_id_request(run_id), run_id)?;
    split(rows)
        .next()
        .map(|row| decode_header(&row))
        .transpose()
}

fn load(run_id: &str, backend: &impl Backend) -> Result<Option<Held>> {
    load_keeping(run_id, &BTreeSet::new(), backend)
}

/// Load a run, with the tool entries at these revisions that only their content can identify.
fn load_keeping(
    run_id: &str,
    keep: &BTreeSet<u64>,
    backend: &impl Backend,
) -> Result<Option<Held>> {
    read_header(run_id, backend)?
        .map(|(header, revision)| hydrate(header, revision, keep, backend))
        .transpose()
}

/// Drop stored tool entries and keep their ids. Tool payloads are most of a long run's size. The
/// latest one stays, by revision, since row order can differ after an import.
fn compact(
    entries: &mut Vec<RunEntry>,
    tool_ids: &mut BTreeMap<String, u64>,
    keep: &BTreeSet<u64>,
) {
    let is_tool = |entry: &RunEntry| {
        matches!(
            entry.kind,
            RunEntryKind::ToolCall | RunEntryKind::ToolResult
        )
    };
    let tools = entries.iter().filter(|entry| is_tool(entry));
    let latest = tools.map(|entry| entry.revision).max();
    entries.retain(|entry| {
        if !is_tool(entry) || Some(entry.revision) == latest {
            return true;
        }
        match &entry.event_id {
            Some(id) => {
                tool_ids.insert(id.clone(), entry.revision);
                false
            },
            None => keep.contains(&entry.revision),
        }
    });
}

/// Read and validate a run's whole timeline. Nothing is returned unless every page was read
/// and the run did not change meanwhile.
fn hydrate(
    mut header: AgentRun,
    revision: DataRevision,
    keep: &BTreeSet<u64>,
    backend: &impl Backend,
) -> Result<Held> {
    let inline = std::mem::take(&mut header.entries);
    let id = header.id.clone();
    let mut entries = Vec::new();
    let mut tool_ids = BTreeMap::new();
    let mut stored_through = 0;
    let mut request = rows::entries_request([id.clone()]);
    loop {
        let page = fetch(backend, &request, &id)?;
        for row in &page.rows {
            stored_through = stored_through.max(entry_revision(&page, row, &id)?);
        }
        entries.extend(
            rows::entries_from_rows(&page)
                .remove(&id)
                .unwrap_or_default(),
        );
        compact(&mut entries, &mut tool_ids, keep);
        if !page.truncated {
            break;
        }
        let cursor = page
            .next_cursor
            .filter(|cursor| request.after_id.is_none_or(|previous| *cursor > previous))
            .ok_or_else(|| anyhow!("run {id} has more entries but its page did not advance"))?;
        request = request.after_id(cursor);
    }

    // A run recorded before entries had rows keeps them in its payload until its next write.
    for entry in inline {
        if entry.revision == 0 || !has_successor(entry.revision) {
            return Err(anyhow!("run {id} has an entry with an invalid revision"));
        }
        if entry.revision > stored_through {
            entries.push(entry);
        }
    }
    entries.sort_by_key(|entry| entry.revision);

    let current = fetch(backend, &rows::run_revisions_request([id.clone()]), &id)?;
    let unchanged = split(current).any(|row| {
        value(&row, "uid") == Some(&DataValue::Text(id.clone()))
            && value(&row, "rev") == Some(&DataValue::from(revision))
    });
    if !unchanged {
        return Err(anyhow!("run {id} changed while it was being read"));
    }

    let mut run = header.clone();
    // Writes were once unguarded, and an adoption could put an older header over newer entries.
    // Number the next entry after all of them.
    run.revision = entries
        .last()
        .map_or(0, |entry| entry.revision)
        .max(stored_through)
        .max(run.revision);
    run.entries = entries;
    let known_through = run.revision;
    Ok(Held {
        run,
        stored_as: header.owner(),
        unconfirmed: Vec::new(),
        base: header,
        revision,
        stored_through,
        tool_ids,
        pending: None,
        known_through,
        is_unread: false,
    })
}

/// Check one entry row and return its revision. A kind this version does not know is valid.
fn entry_revision(page: &DataRows, row: &[DataValue], run_id: &str) -> Result<u64> {
    let is_text = |column| matches!(page.get(row, column), Some(DataValue::Text(_)));
    let owned = matches!(page.get(row, "run_id"), Some(DataValue::Text(id)) if id == run_id);
    let revision = match page.get(row, "revision") {
        Some(DataValue::Int(revision)) => u64::try_from(*revision).ok(),
        _ => None,
    };
    revision
        .filter(|revision| *revision > 0 && has_successor(*revision))
        .filter(|_| owned && is_text("kind") && is_text("text"))
        .ok_or_else(|| anyhow!("run {run_id} has a malformed entry row"))
}

fn combined(errors: Vec<String>) -> Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    Err(anyhow!("{}", errors.join("; ")))
}

#[cfg(test)]
#[path = "unit/runs.rs"]
mod tests;
