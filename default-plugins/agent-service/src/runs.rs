//! The runs this server holds, and which pane each one is on.
//!
//! [`Runs`] reads stored runs, restores and adopts them, and prepares guarded writes. It never
//! applies a write: the caller applies a batch from [`Runs::pending_writes`].

use crate::{Effects, PaneChange, State};
use agent_proto::{
    agents::{self, rows, AgentPane, AgentRun, AgentStatus, RunEntry, RunEntryKind, RunOutcome},
    store::{self, Backend, Owner},
};
use std::collections::{BTreeMap, BTreeSet};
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
}

/// The panes of one settled view, with the run each agent is on.
struct View<'a> {
    panes: BTreeMap<u32, &'a AgentPane>,
    /// The run each pane's record names, even if its agent has gone.
    named: BTreeMap<u32, String>,
    /// The live panes on a run, in the order they take one: visible panes first, then by id.
    live: Vec<(u32, String)>,
    /// Panes whose run could not be determined because a read failed.
    unresolved: BTreeSet<u32>,
    /// Panes whose record does not show the latest published id yet.
    unseen: BTreeSet<u32>,
}

impl View<'_> {
    fn is_on(&self, pane: u32, run: &str) -> bool {
        self.live.iter().any(|(id, on)| *id == pane && on == run)
    }

    /// Like `is_on`, but also true for an agent that has gone.
    fn names(&self, pane: u32, run: &str) -> bool {
        self.named.get(&pane).is_some_and(|id| id == run)
    }

    /// The run id in a pane's record.
    fn recorded(&self, pane: u32) -> Option<&str> {
        let agent = self.panes.get(&pane)?.provider_agent.as_ref()?;
        let id = agent.run_id.as_deref()?.trim();
        (!id.is_empty()).then_some(id)
    }
}

/// Work in progress while one view settles.
struct Settling<'a> {
    view: View<'a>,
    now_ms: i64,
    /// The run ids to give to panes, in order. `None` clears a pane's id.
    published: Vec<(u32, Option<String>)>,
}

impl Settling<'_> {
    fn publish(&mut self, pane: u32, run: Option<&str>) {
        self.published.push((pane, run.map(str::to_owned)));
    }

    /// Clear the run id this binding gave its pane, or one the record kept from an earlier
    /// server, but not the id of another run.
    fn unpublish(&mut self, pane: u32, binding: &Binding) {
        let unseen = binding.confirmed && self.view.unseen.contains(&pane);
        if unseen || self.view.recorded(pane) == Some(&binding.run) {
            self.publish(pane, None);
        }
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
            view: self.view(state, visible, &ended, backend, &mut errors),
            now_ms,
            published: Vec::new(),
        };
        let (mut settled, closing) = self.keep_held(&ended, &mut settling);
        // A waiting pane that takes one of these runs opens it again before this returns.
        for (pane, outcome, pending) in closing {
            self.finish(pane, outcome, pending, &mut settling);
        }
        let takers = self.takers(&settling.view, &mut settled, backend, &mut errors);
        // Unbind every run that moves before binding any: two panes can have each other's runs.
        for (_, run) in &takers {
            let holder = self
                .bindings
                .iter()
                .find(|(_, binding)| binding.run == *run);
            if let Some(holder) = holder.map(|(pane, _)| *pane)
                && let Some(binding) = self.bindings.remove(&holder)
            {
                settling.unpublish(holder, &binding);
            }
        }
        for (pane, run) in takers {
            self.finish(pane, RunOutcome::Replaced, Pending::Edit, &mut settling);
            self.adopt(pane, &run, &mut settling);
        }
        (self.send(settling), combined(errors))
    }

    /// Forget the published ids that this view shows or that can no longer reach their pane.
    /// Returns the panes whose latest one is still to come.
    fn observe_published(&mut self, view: &View) -> BTreeSet<u32> {
        self.unseen.retain(|pane, ids| {
            if !view.panes.contains_key(pane) {
                return false;
            }
            let recorded = view.recorded(*pane);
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
        self.unseen.keys().copied().collect()
    }

    fn send(&mut self, settling: Settling) -> Vec<PluginCommand> {
        let Settling {
            view, published, ..
        } = settling;
        published
            .into_iter()
            .map(|(pane, run_id)| {
                let ids = self
                    .unseen
                    .entry(pane)
                    .or_insert_with(|| vec![view.recorded(pane).map(str::to_owned)]);
                if ids.last() != Some(&run_id) {
                    ids.push(run_id.clone());
                }
                PluginCommand::SetPaneAgentRun {
                    pane_id: PaneId::Terminal(TerminalId::new(pane)),
                    run_id,
                }
            })
            .collect()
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

    /// Read which run each pane's agent is on, and note the agents that have gone.
    fn view<'a>(
        &mut self,
        state: &'a State,
        visible: &[AgentPane],
        ended: &BTreeMap<u32, RunOutcome>,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) -> View<'a> {
        let mut view = View {
            panes: state.all_panes().map(|pane| (pane.pane_id, pane)).collect(),
            named: BTreeMap::new(),
            live: Vec::new(),
            unresolved: BTreeSet::new(),
            unseen: BTreeSet::new(),
        };
        view.unseen = self.observe_published(&view);
        self.last_runs.retain(|id, _| view.panes.contains_key(id));
        for (&id, pane) in &view.panes {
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
        settling: &mut Settling,
    ) -> (BTreeSet<String>, Vec<(u32, RunOutcome, Pending)>) {
        let mut settled = BTreeSet::new();
        let mut closing = Vec::new();
        for (&id, binding) in &mut self.bindings {
            let Some(pane) = settling.view.panes.get(&id).copied() else {
                closing.push((id, RunOutcome::Closed, Pending::Release));
                continue;
            };
            if settling.view.is_on(id, &binding.run) {
                if let Some(held) = self.held.get_mut(&binding.run) {
                    held.relocate(pane);
                }
                if !binding.confirmed {
                    binding.confirmed = true;
                    settling.publish(id, Some(&binding.run));
                }
                settled.insert(binding.run.clone());
                continue;
            }
            // An exited agent ends an unconfirmed run only if it was on that run.
            let exited =
                has_exited(pane) && (binding.confirmed || settling.view.names(id, &binding.run));
            let outcome = ended
                .get(&id)
                .copied()
                .or_else(|| exited.then_some(RunOutcome::Closed));
            if let Some(outcome) = outcome {
                closing.push((id, outcome, Pending::Edit));
            } else if settling.view.unresolved.contains(&id) {
                settled.insert(binding.run.clone());
            }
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
                match load(run, backend) {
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
    fn adopt(&mut self, pane: u32, run: &str, settling: &mut Settling) {
        let Some(held) = self.held.get_mut(run) else {
            return;
        };
        held.run = held.run.clone().adopted_by(pane, &self.owner);
        held.mark(Pending::Adopt);
        if let Some(pane) = settling.view.panes.get(&pane) {
            held.relocate(pane);
        }
        self.bindings.insert(
            pane,
            Binding {
                run: run.to_owned(),
                confirmed: true,
            },
        );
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
        let Some(binding) = self.bindings.remove(&pane) else {
            return;
        };
        if let Some(held) = self.held.get_mut(&binding.run) {
            held.run.outcome = outcome;
            held.run.ended_at_ms = Some(settling.now_ms);
            held.mark(pending);
        }
        settling.unpublish(pane, &binding);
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
