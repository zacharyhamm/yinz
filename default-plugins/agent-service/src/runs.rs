//! The runs this server holds, and which pane each one is on.
//!
//! [`Runs`] reads stored runs, restores and adopts them, and prepares guarded writes. It never
//! applies a write: the caller applies a batch from [`Runs::pending_writes`].

use crate::{Effects, PaneChange, State};
use agent_proto::{
    agents::{self, rows, AgentPane, AgentRun, AgentStatus, RunEntry, RunEntryKind, RunOutcome},
    store::{self, Backend, Owner},
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use yinz_tile::prelude::*;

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
    /// The last revision that has an entry row. Entries above it are unsaved.
    stored_through: u64,
    /// Revisions of stored tool entries whose content is no longer held, by event id.
    tool_ids: BTreeMap<String, u64>,
    pending: Option<Pending>,
}

impl Held {
    fn mark(&mut self, pending: Pending) {
        self.pending = self.pending.max(Some(pending));
    }

    /// The pane's location is also the run's while its agent is on the run.
    fn relocate(&mut self, pane: &AgentPane) {
        if self.run.host != pane.host || self.run.bubblewrap != pane.bubblewrap {
            self.run.host.clone_from(&pane.host);
            self.run.bubblewrap.clone_from(&pane.bubblewrap);
            self.mark(Pending::Edit);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Adopted,
    /// Taken from the stored row. Terminal ids restart after a resurrection, so the row alone
    /// does not prove that this pane runs the conversation; its provider record does.
    Restored {
        confirmed: bool,
    },
}

const UNCONFIRMED: Origin = Origin::Restored { confirmed: false };

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    run: String,
    origin: Origin,
}

#[derive(Debug, Default)]
pub struct Runs {
    owner: Owner,
    held: BTreeMap<String, Held>,
    bindings: BTreeMap<u32, Binding>,
    /// Runs a pane has already had, except one it waits for in `yielded`. Its record can keep
    /// naming a run after its agent has ended, so only an event can give it back.
    lookups: BTreeSet<(u32, String)>,
    /// Panes that are on a run another pane holds. They were on it when it was bound, or held it
    /// until it moved. One of them takes the run when its holder closes.
    yielded: BTreeSet<(u32, String)>,
}

/// The panes of one settled view, with the run each agent is on.
struct View<'a> {
    panes: BTreeMap<u32, &'a AgentPane>,
    runs: BTreeMap<u32, String>,
    /// Panes whose run could not be determined because a read failed.
    unresolved: BTreeSet<u32>,
}

impl View<'_> {
    fn is_on(&self, pane: u32, run: &str) -> bool {
        self.panes.get(&pane).is_some_and(|pane| is_active(pane)) && self.agent_names(pane, run)
    }

    /// Like `is_on`, but also true for an agent that has exited.
    fn agent_names(&self, pane: u32, run: &str) -> bool {
        self.runs.get(&pane).is_some_and(|id| id == run)
    }

    /// Whether the host's record for this pane still carries the run id.
    fn record_has(&self, pane: u32, run: &str) -> bool {
        self.panes
            .get(&pane)
            .and_then(|pane| pane.provider_agent.as_ref())
            .and_then(|agent| agent.run_id.as_deref())
            .is_some_and(|id| id.trim() == run)
    }
}

/// Work in progress while one view settles.
struct Settling<'a> {
    view: View<'a>,
    now_ms: i64,
    commands: Vec<PluginCommand>,
    /// Panes bound during this settle.
    bound: BTreeSet<u32>,
}

impl Settling<'_> {
    fn publish(&mut self, pane: u32, run: Option<&str>) {
        self.commands.push(PluginCommand::SetPaneAgentRun {
            pane_id: PaneId::Terminal(TerminalId::new(pane)),
            run_id: run.map(str::to_owned),
        });
    }
}

impl Runs {
    /// The stored header and the revision it was read at. A run loaded with entries above its
    /// header holds a later run revision than this one until its next write.
    pub fn baseline(&self, run_id: &str) -> Option<(&AgentRun, DataRevision)> {
        self.held
            .get(run_id)
            .map(|held| (&held.base, held.revision))
    }

    /// The revision of the entry with this event id, including tool entries no longer held.
    pub fn recorded_revision(&self, run_id: &str, event_id: &str) -> Option<u64> {
        let held = self.held.get(run_id)?;
        held.run
            .entries
            .iter()
            .find(|entry| entry.event_id.as_deref() == Some(event_id))
            .map(|entry| entry.revision)
            .or_else(|| held.tool_ids.get(event_id).copied())
    }

    /// Runs with a change to write.
    pub fn pending_ids(&self) -> impl Iterator<Item = &str> {
        self.held
            .iter()
            .filter(|(_, held)| held.pending.is_some())
            .map(|(id, _)| id.as_str())
    }

    /// The batch that saves this run, guarded by the revision its base was read at. The held
    /// state does not change, so a failed write can be prepared again.
    pub fn pending_writes(&self, run_id: &str) -> Option<Vec<Mutation>> {
        let held = self.held.get(run_id)?;
        let header = if held.pending? == Pending::Release && held.revision != REV_ABSENT {
            // After an unsaved rename the stored row still has the old owner.
            rows::run_owned_mutation(&held.run, &held.base.owner(), held.revision)
        } else {
            rows::run_mutation(&held.run, held.revision)
        };
        let entries = held
            .run
            .entries
            .iter()
            .filter(|entry| entry.revision > held.stored_through)
            .map(|entry| rows::entry_mutation(run_id, &held.run.host_id, entry));
        Some(std::iter::once(header).chain(entries).collect())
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
            match hydrate(header, revision, backend) {
                Ok(mut held) => {
                    // The base keeps the empty host, and the claim goes out with the next write.
                    rows::claim_unowned_runs(std::slice::from_mut(&mut held.run), &self.owner);
                    self.bindings.insert(
                        held.run.pane_id,
                        Binding {
                            run: held.run.id.clone(),
                            origin: UNCONFIRMED,
                        },
                    );
                    self.held.insert(held.run.id.clone(), held);
                },
                Err(err) => errors.push(format!("{err:#}")),
            }
        }
        combined(errors)
    }

    /// Apply one state update. Call it after every update, with that update's effects.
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
        let Some(visible) = &state.snapshot().panes else {
            return (Vec::new(), Ok(()));
        };
        if state.is_settling() {
            return (Vec::new(), Ok(()));
        }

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
        let mut settling = Settling {
            view: self.view(state, visible, backend, &mut errors),
            now_ms,
            commands: Vec::new(),
            bound: BTreeSet::new(),
        };
        let live = state.live_terminals();
        self.lookups.retain(|(pane, _)| live.contains(pane));

        // First, so that a close meant for the pane in the row cannot end a run that is
        // running in another pane.
        self.claim_restored(&ended, &mut settling);
        self.close_ended(&live, &ended, &mut settling);
        self.confirm_restored(&mut settling);
        self.yielded.retain(|(pane, run)| {
            // The agent that waited has ended, but its record can still name the run.
            if ended.contains_key(pane) {
                self.lookups.insert((*pane, run.clone()));
                return false;
            }
            (settling.view.is_on(*pane, run) || settling.view.unresolved.contains(pane))
                && self.bindings.values().any(|binding| binding.run == *run)
        });
        self.adopt_arrived(visible, backend, &mut settling, &mut errors);
        (settling.commands, combined(errors))
    }

    /// Follow a session rename. Bases keep the old owner until a write is acknowledged.
    fn follow_owner(&mut self, owner: &Owner) {
        if self.owner == *owner {
            return;
        }
        self.owner = owner.clone();
        for held in self.held.values_mut() {
            held.run.host_id = owner.host_id.clone();
            held.run.yinz_session_name = owner.yinz_session_name.clone();
            held.mark(Pending::Edit);
        }
    }

    fn view<'a>(
        &self,
        state: &'a State,
        visible: &[AgentPane],
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) -> View<'a> {
        let mut view = View {
            panes: state.all_panes().map(|pane| (pane.pane_id, pane)).collect(),
            runs: BTreeMap::new(),
            unresolved: BTreeSet::new(),
        };
        let restored = |binding: &Binding| binding.origin != Origin::Adopted;
        let any_restored = self.bindings.values().any(restored);
        let yielded: BTreeSet<u32> = self.yielded.iter().map(|(pane, _)| *pane).collect();
        let visible: BTreeSet<u32> = visible.iter().map(|pane| pane.pane_id).collect();
        for (&id, pane) in &view.panes {
            let binding = self.bindings.get(&id);
            // Only these panes can take, keep or wait for a run in this settle. A visible pane
            // that has a run can lose it in this settle, and then takes the one its agent is on.
            let needed = if is_active(pane) {
                any_restored || yielded.contains(&id) || visible.contains(&id)
            } else {
                binding.is_some_and(restored)
            };
            let Some(agent) = pane.provider_agent.as_ref().filter(|_| needed) else {
                continue;
            };
            match self.agent_run(agent, backend) {
                Ok(Some(run)) => {
                    view.runs.insert(id, run);
                },
                Ok(None) => {},
                Err(err) => {
                    view.unresolved.insert(id);
                    errors.push(format!("{err:#}"));
                },
            }
        }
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

    /// Move each restored run whose pane is not on it to a live pane that is.
    fn claim_restored(&mut self, ended: &BTreeMap<u32, RunOutcome>, settling: &mut Settling) {
        let mut claims = Vec::new();
        for (&pane, binding) in &mut self.bindings {
            if binding.origin == Origin::Adopted || settling.view.unresolved.contains(&pane) {
                continue;
            }
            if !settling.view.is_on(pane, &binding.run) {
                binding.origin = UNCONFIRMED;
            } else if !ended.contains_key(&pane) {
                continue;
            }
            let mut on_run = settling
                .view
                .panes
                .keys()
                .copied()
                .filter(|other| *other != pane && settling.view.is_on(*other, &binding.run));
            if let Some(claimant) = on_run.next() {
                let published =
                    binding.origin != UNCONFIRMED || settling.view.record_has(pane, &binding.run);
                claims.push((pane, published, binding.run.clone(), claimant));
                self.yielded
                    .extend(on_run.map(|other| (other, binding.run.clone())));
            }
        }
        // Unbind every claimed run before binding any: two rows can name each other's panes.
        for (pane, published, ..) in &claims {
            self.bindings.remove(pane);
            if *published {
                settling.publish(*pane, None);
            }
        }
        for (_, _, run, claimant) in claims {
            self.finish(claimant, RunOutcome::Replaced, Pending::Edit, settling);
            self.adopt(claimant, &run, settling);
        }
    }

    /// Relocate runs with their panes, then close those whose pane or agent has gone.
    fn close_ended(
        &mut self,
        live: &BTreeSet<u32>,
        ended: &BTreeMap<u32, RunOutcome>,
        settling: &mut Settling,
    ) {
        let bound: Vec<u32> = self
            .bindings
            .keys()
            .copied()
            .filter(|pane| !settling.bound.contains(pane))
            .collect();
        for id in bound {
            if !live.contains(&id) {
                self.finish(id, RunOutcome::Closed, Pending::Release, settling);
                continue;
            }
            let Some(binding) = self.bindings.get(&id) else {
                continue;
            };
            let unconfirmed = binding.origin == UNCONFIRMED;
            let pane = settling.view.panes.get(&id).copied();
            if !unconfirmed
                && let Some(pane) = pane
                && let Some(held) = self.held.get_mut(&binding.run)
            {
                held.relocate(pane);
            }
            // An exited agent ends an unconfirmed run only if it was on that run.
            let exited = pane.is_some_and(has_exited)
                && (!unconfirmed || settling.view.agent_names(id, &binding.run));
            if let Some(outcome) = ended
                .get(&id)
                .copied()
                .or_else(|| exited.then_some(RunOutcome::Closed))
            {
                self.finish(id, outcome, Pending::Edit, settling);
            }
        }
    }

    /// Accept restored bindings that the pane's own record supports, and publish them.
    fn confirm_restored(&mut self, settling: &mut Settling) {
        for (&id, binding) in &mut self.bindings {
            if binding.origin != UNCONFIRMED || !settling.view.is_on(id, &binding.run) {
                continue;
            }
            binding.origin = Origin::Restored { confirmed: true };
            self.lookups.insert((id, binding.run.clone()));
            if let Some(pane) = settling.view.panes.get(&id)
                && let Some(held) = self.held.get_mut(&binding.run)
            {
                held.relocate(pane);
            }
            // Panes already on the run leave it here. One that reports it later takes it.
            self.yielded.extend(
                settling
                    .view
                    .panes
                    .keys()
                    .filter(|other| **other != id && settling.view.is_on(**other, &binding.run))
                    .map(|other| (*other, binding.run.clone())),
            );
            settling.publish(id, Some(&binding.run));
        }
    }

    /// Give each visible agent without a run the stored or held run it is on. A pane that loses
    /// its run to another one here is an agent without a run too.
    fn adopt_arrived(
        &mut self,
        visible: &[AgentPane],
        backend: &impl Backend,
        settling: &mut Settling,
        errors: &mut Vec<String>,
    ) {
        let mut arriving: VecDeque<u32> = visible.iter().map(|pane| pane.pane_id).collect();
        while let Some(id) = arriving.pop_front() {
            let Some(run) = settling.view.runs.get(&id).cloned() else {
                continue;
            };
            let key = (id, run.clone());
            if !settling.view.is_on(id, &run)
                || self
                    .bindings
                    .get(&id)
                    .is_some_and(|binding| binding.origin != UNCONFIRMED)
                || self.lookups.contains(&key)
                || self.yielded.contains(&key)
            {
                continue;
            }
            let holder = self
                .bindings
                .iter()
                .find(|(_, binding)| binding.run == run)
                .map(|(pane, binding)| (*pane, binding.origin));
            match holder {
                // The holder's own record could not be read, so its claim is undecided.
                Some((_, UNCONFIRMED)) => continue,
                // A run moves at most once in a settle, so each pane is bound at most once.
                Some((holder, _)) if settling.bound.contains(&holder) => continue,
                Some((holder, _)) => {
                    self.bindings.remove(&holder);
                    // If its agent is still on the run, it takes over when the new holder closes.
                    let former = (holder, run.clone());
                    self.lookups.remove(&former);
                    self.yielded.insert(former);
                    settling.publish(holder, None);
                    if visible.iter().any(|pane| pane.pane_id == holder)
                        && !arriving.contains(&holder)
                    {
                        arriving.push_back(holder);
                    }
                },
                None if self.held.contains_key(&run) => {},
                None => match load(&run, backend) {
                    Ok(Some(held)) => {
                        self.held.insert(run.clone(), held);
                    },
                    Ok(None) => continue,
                    Err(err) => {
                        errors.push(format!("{err:#}"));
                        continue;
                    },
                },
            }
            self.finish(id, RunOutcome::Replaced, Pending::Edit, settling);
            self.adopt(id, &run, settling);
        }

        // Panes already on a run that was bound in this settle wait for it, including those that
        // still have another run. Otherwise they would count as later arrivals and take it.
        for (&holder, binding) in &self.bindings {
            if !settling.bound.contains(&holder) {
                continue;
            }
            for id in visible.iter().map(|pane| pane.pane_id) {
                let key = (id, binding.run.clone());
                if id != holder
                    && settling.view.is_on(id, &binding.run)
                    && !self.lookups.contains(&key)
                {
                    self.yielded.insert(key);
                }
            }
        }
    }

    /// Bind a held run to a pane whose agent is on it.
    fn adopt(&mut self, pane: u32, run: &str, settling: &mut Settling) {
        let Some(held) = self.held.get_mut(run) else {
            return;
        };
        held.run = held.run.clone().adopted_by(pane, &self.owner);
        held.mark(Pending::Adopt);
        if let Some(pane) = settling.view.panes.get(&pane) {
            held.relocate(pane);
        }
        let key = (pane, run.to_owned());
        self.yielded.remove(&key);
        self.lookups.insert(key);
        self.bindings.insert(
            pane,
            Binding {
                run: run.to_owned(),
                origin: Origin::Adopted,
            },
        );
        settling.bound.insert(pane);
        settling.publish(pane, Some(run));
    }

    /// Close the run on this pane, if it has one.
    fn finish(
        &mut self,
        pane: u32,
        outcome: RunOutcome,
        pending: Pending,
        settling: &mut Settling,
    ) {
        let Some(Binding { run, origin }) = self.bindings.remove(&pane) else {
            return;
        };
        if let Some(held) = self.held.get_mut(&run) {
            held.run.outcome = outcome;
            held.run.ended_at_ms = Some(settling.now_ms);
            held.mark(pending);
        }
        let unconfirmed = origin == UNCONFIRMED;
        if settling.view.panes.contains_key(&pane)
            && (!unconfirmed || settling.view.record_has(pane, &run))
        {
            settling.publish(pane, None);
        }
        if !unconfirmed && settling.view.panes.contains_key(&pane) {
            self.lookups.insert((pane, run));
        }
    }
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
    read_header(run_id, backend)?
        .map(|(header, revision)| hydrate(header, revision, backend))
        .transpose()
}

/// Read and validate a run's whole timeline. Nothing is returned unless every page was read
/// and the run did not change meanwhile.
fn hydrate(mut header: AgentRun, revision: DataRevision, backend: &impl Backend) -> Result<Held> {
    let inline = std::mem::take(&mut header.entries);
    let id = header.id.clone();
    let mut entries = Vec::new();
    let mut last_tool: Option<RunEntry> = None;
    let mut tool_ids = BTreeMap::new();
    let mut stored_through = 0;
    let mut request = rows::entries_request([id.clone()]);
    loop {
        let page = fetch(backend, &request, &id)?;
        for row in &page.rows {
            stored_through = stored_through.max(entry_revision(&page, row, &id)?);
        }
        // Tool payloads are most of a long run's size. Keep the latest by revision, since row
        // order can differ after an import, and only the ids of the others.
        for entry in rows::entries_from_rows(&page)
            .remove(&id)
            .unwrap_or_default()
        {
            if !matches!(
                entry.kind,
                RunEntryKind::ToolCall | RunEntryKind::ToolResult
            ) {
                entries.push(entry);
                continue;
            }
            let older = match last_tool.take() {
                Some(last) if last.revision > entry.revision => {
                    last_tool = Some(last);
                    Some(entry)
                },
                last => {
                    last_tool = Some(entry);
                    last
                },
            };
            if let Some(older) = older
                && let Some(event_id) = older.event_id
            {
                tool_ids.insert(event_id, older.revision);
            }
        }
        if !page.truncated {
            break;
        }
        let cursor = page
            .next_cursor
            .filter(|cursor| request.after_id.is_none_or(|previous| *cursor > previous))
            .ok_or_else(|| anyhow!("run {id} has more entries but its page did not advance"))?;
        request = request.after_id(cursor);
    }
    entries.extend(last_tool);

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
    Ok(Held {
        run,
        base: header,
        revision,
        stored_through,
        tool_ids,
        pending: None,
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
