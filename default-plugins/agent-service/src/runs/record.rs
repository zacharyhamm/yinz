//! Decides which run an agent event belongs to, and what it does to the pane that sent it.
//!
//! The host reports a pane before it sends the event that changed it, so a pane's record can name
//! the next conversation while events of the last one are still arriving. Such an event is late. It
//! adds entries to its own run without changing an existing header or the pane.

use super::*;
use agent_proto::wire::{AgentEvent, AgentHook};

#[derive(Clone, Debug)]
pub(super) struct Queued {
    owner: Option<Owner>,
    process: (Option<u64>, Option<String>),
    pane: u32,
    kind: String,
    hook: AgentHook,
    at_ms: i64,
}

/// An event of a replaced process, and the pane in the view that the event came after, if there
/// was one.
pub(super) type Past = (Queued, Option<AgentPane>);

impl Queued {
    /// `None` if the event is malformed.
    fn new(state: &State, event: &AgentEvent, at_ms: i64) -> Option<Self> {
        Some(Self {
            owner: state.owner().is_known().then(|| state.owner().clone()),
            process: state.process_identity(event.pane_id.get()),
            pane: event.pane_id.get(),
            kind: event.kind.clone(),
            hook: AgentHook::from_json(&event.raw).ok()?,
            at_ms,
        })
    }

    fn session(&self) -> &str {
        self.hook.session_id().trim()
    }

    /// The folder of a conversation that this event is the first to name.
    fn start_cwd(&self) -> Option<String> {
        self.hook
            .cwd()
            .filter(|cwd| !cwd.is_empty() && !self.session().is_empty())
            .map(str::to_owned)
    }

    fn is(&self, hook: &str) -> bool {
        self.hook.hook_event_name() == hook
    }

    /// Whether this event names the run's conversation.
    fn names(&self, run: &AgentRun) -> bool {
        let session = self.session();
        run.kind == self.kind && !session.is_empty() && run.session_id.trim() == session
    }

    fn reports_settings_for(&self, run: &AgentRun) -> bool {
        self.names(run) && !self.hook.is_worker() && !self.hook.archive_only()
    }

    /// Whether this event can be about a run its pane is on: not every agent reports a session.
    fn can_be_on(&self, run: &AgentRun) -> bool {
        let stored = run.session_id.trim();
        run.kind == self.kind
            && (stored.is_empty() || self.session().is_empty() || stored == self.session())
    }
}

/// What a context clear needs to know about the run before it.
#[derive(Clone, Debug)]
pub(super) struct Predecessor {
    run: String,
    origin: Option<String>,
    kind: String,
    session: String,
    pub(super) owner: Owner,
}

impl Predecessor {
    pub(super) fn of(run: &AgentRun) -> Self {
        Self {
            run: run.id.clone(),
            origin: run.origin_run_id.clone(),
            kind: run.kind.clone(),
            session: run.session_id.clone(),
            owner: run.owner(),
        }
    }
}

/// How a run that an event belongs to came to be held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Known,
    New,
    /// The stored run could not be read. The event is recorded on a new run, and the conflict of
    /// its first write merges the two.
    Unread,
}

impl Runs {
    /// Record one agent event. Call it after [`settle`](Self::settle) for the view that came before
    /// the event. An event without a settled view waits for the next one.
    ///
    /// The commands are valid even when an error is returned, and the event is recorded.
    pub fn record(
        &mut self,
        state: &State,
        event: &AgentEvent,
        now_ms: i64,
        backend: &impl Backend,
    ) -> (Vec<PluginCommand>, Result<()>) {
        self.record_in_batch(state, event, now_ms, backend, &mut LateSettings::new())
    }

    pub(crate) fn record_in_batch(
        &mut self,
        state: &State,
        event: &AgentEvent,
        now_ms: i64,
        backend: &impl Backend,
        late_settings: &mut LateSettings,
    ) -> (Vec<PluginCommand>, Result<()>) {
        let Some(event) = Queued::new(state, event, now_ms) else {
            return (Vec::new(), Ok(()));
        };
        let is_settled = settled_panes(state).is_some() && self.owner == *state.owner();
        if !is_settled || !self.queued.is_empty() {
            self.queued.push(event);
            return (Vec::new(), Ok(()));
        }
        let mut errors = Vec::new();
        let mut update = Update::new(state, now_ms, late_settings);
        self.record_event(&event, &mut update, backend, &mut errors);
        self.end_streams(&update);
        (update.commands, combined(errors))
    }

    /// Keep the events of one process that another has replaced in their pane, each with its time and
    /// the pane in the view it came after. The next [`settle`](Self::settle) records them.
    pub(crate) fn keep_replaced(
        &mut self,
        state: &State,
        events: Vec<(AgentEvent, i64, Option<AgentPane>)>,
    ) {
        let past = events
            .into_iter()
            .filter_map(|(event, at_ms, view)| Some((Queued::new(state, &event, at_ms)?, view)));
        self.replaced.push(past.collect());
    }

    /// Record the events of a replaced process and end the run that they leave its pane on.
    pub(super) fn record_replaced(
        &mut self,
        events: &[Past],
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        let Some(pane) = events.first().map(|(event, _)| event.pane) else {
            return;
        };
        let mut late_settings = LateSettings::new();
        let mut past = Update::new(update.state, update.now_ms, &mut late_settings);
        for (event, view) in events {
            if let Some(view) = view {
                past.panes.insert(pane, view);
            }
            past.now_ms = event.at_ms;
            self.record_event(event, &mut past, backend, errors);
        }
        past.now_ms = update.now_ms;
        if let Some(last) = self.last_runs.get_mut(&pane) {
            last.ended = true;
        }
        self.end_streams(&past);
        // These run ids were for the replaced process.
        self.unseen.remove(&pane);
        past.commands.retain(|command| {
            !matches!(command, PluginCommand::SetPaneAgentRun { pane_id, .. }
                if *pane_id == PaneId::Terminal(TerminalId::new(pane)))
        });
        update.commands.append(&mut past.commands);
        self.finish(pane, RunOutcome::Replaced, Pending::Edit, update);
        self.predecessors.remove(&pane);
    }

    /// Record the events that waited, in order. None of them ends a stream: the rest of a message
    /// can be further down the queue, even if the view already names a later conversation.
    pub(super) fn record_queued(
        &mut self,
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        for event in std::mem::take(&mut self.queued) {
            if event
                .owner
                .as_ref()
                .is_some_and(|owner| owner != &self.owner)
                || event.process != update.state.process_identity(event.pane)
            {
                continue;
            }
            update.now_ms = event.at_ms;
            self.record_event(&event, update, backend, errors);
        }
    }

    /// Store every message whose pane's agent has left its run, as incomplete. The messages of a
    /// closed pane are dropped: they may continue on another server.
    pub(super) fn end_streams(&mut self, update: &Update) {
        for (pane, run) in self.capture.open() {
            if !update.panes.contains_key(&pane) {
                self.capture.discard(pane);
                continue;
            }
            let last = self.last_runs.get(&pane);
            let key = (pane, run);
            if last.is_some_and(|last| last.is_on(&key.1)) && !update.displaced.contains(&key) {
                continue;
            }
            let (pane, run) = key;
            if let Some(held) = self.held.get_mut(&run)
                && self.capture.cut_off(pane, &mut held.run, update.now_ms)
            {
                held.mark(Pending::Edit);
            }
        }
    }

    fn record_event(
        &mut self,
        event: &Queued,
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        let pane = update.panes.get(&event.pane).copied();
        let record = pane
            .filter(|pane| is_active(pane))
            .and_then(|pane| pane.provider_agent.as_ref())
            .filter(|agent| !session_of(agent).is_empty());
        let names_event = |agent: &AgentInfo| {
            agent.kind == event.kind
                && (event.session().is_empty() || session_of(agent) == event.session())
        };
        let has_moved_on = record.is_some_and(|agent| !names_event(agent));
        let is_end = event.is(agents::HOOK_SESSION_END);
        let is_late = pane.is_none() || has_moved_on;
        let run = self.run_of(event, is_late);

        let bound = self.bindings.get(&event.pane).map(|bound| &bound.run);
        let is_bound = bound.is_some() && bound == run.as_ref();
        // Without a record to decide, an end for a conversation this pane is not known to have been
        // on is not evidence that the bound one is over.
        let is_stale_end = is_end
            && bound.is_some()
            && !is_bound
            && record.is_none()
            && self.last_runs.get(&event.pane).map(|last| &last.run) != run.as_ref();
        if is_end && is_bound {
            // The record changes before the events do, so this is how the bound run normally ends.
            self.record_end(event, run, has_moved_on, update, backend, errors);
        } else if is_late || is_stale_end {
            self.record_late(event, run, update, backend, errors);
        } else if is_end {
            self.record_end(event, run, false, update, backend, errors);
        } else {
            self.record_current(event, run, update, backend, errors);
        }
    }

    /// The id of the run this event belongs to. `None` if nothing identifies one.
    fn run_of(&self, event: &Queued, is_late: bool) -> Option<String> {
        let held = |id: &String| self.held.get(id).map(|held| &held.run);
        let can_be_on = |run: &AgentRun| event.names(run) || !is_late && event.can_be_on(run);
        let bound = self.bindings.get(&event.pane).map(|bound| &bound.run);
        if let Some(id) = bound.filter(|id| held(id).is_some_and(can_be_on)) {
            return Some(id.clone());
        }
        if let Some(last) = self.last_runs.get(&event.pane)
            && held(&last.run).is_some_and(|run| event.names(run) || !last.ended && can_be_on(run))
        {
            return Some(last.run.clone());
        }
        let session = event.session();
        if !session.is_empty() {
            return Some(agents::session_run_id(&event.kind, session));
        }
        // The pane no longer points at the run of a late event that has no session.
        let mut unnamed = self.held.values().filter(|held| {
            held.run.pane_id == event.pane
                && held.run.kind == event.kind
                && held.run.session_id.trim().is_empty()
        });
        unnamed
            .next()
            .filter(|_| is_late)
            .map(|held| held.run.id.clone())
    }

    /// Hold the run of this event. A run that is not stored is created, already ended if `ended`
    /// says how.
    fn hold(
        &mut self,
        run: Option<String>,
        event: &Queued,
        ended: Option<RunOutcome>,
        update: &Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) -> (String, Found) {
        let loaded = match &run {
            Some(id) if self.held.contains_key(id) => return (id.clone(), Found::Known),
            Some(id) => self.load(id, backend),
            None => Ok(None),
        };
        let found = match loaded {
            Ok(Some(held)) => {
                let id = held.run.id.clone();
                self.held.insert(id.clone(), held);
                return (id, Found::Known);
            },
            Ok(None) => Found::New,
            Err(err) => {
                errors.push(format!("{err:#}"));
                Found::Unread
            },
        };
        let session_id = event.hook.session_id().to_owned();
        let id = run.unwrap_or_else(|| {
            let host = &self.owner.host_id;
            agents::run_id(&event.kind, event.pane, &session_id, event.at_ms, host)
        });
        let pane = update.panes.get(&event.pane);
        let run = AgentRun {
            id: id.clone(),
            pane_id: event.pane,
            yinz_session_name: self.owner.yinz_session_name.clone(),
            host_id: self.owner.host_id.clone(),
            session_id,
            origin_run_id: None,
            previous_run_id: None,
            kind: event.kind.clone(),
            settings: Default::default(),
            cwd: event.hook.cwd().map(str::to_owned),
            start_cwd: event.start_cwd(),
            host: pane.and_then(|pane| pane.host.clone()),
            bubblewrap: pane.and_then(|pane| pane.bubblewrap.clone()),
            started_at_ms: event.at_ms,
            ended_at_ms: ended.map(|_| event.at_ms),
            outcome: ended.unwrap_or_default(),
            revision: 0,
            summarized_revision: 0,
            summary: None,
            entries: Vec::new(),
            omitted_entries: 0,
        };
        let mut held = Held::new(run);
        held.is_unread = found == Found::Unread;
        self.held.insert(id.clone(), held);
        (id, found)
    }

    /// Add this event's entries to a held run, whoever owns it. Returns whether there were any.
    fn capture(&mut self, run: &str, event: &Queued, pending: Pending) -> bool {
        let Some(held) = self.held.get_mut(run) else {
            return false;
        };
        let added = self.capture.record(
            event.pane,
            &mut held.run,
            &held.tool_ids,
            &event.hook,
            event.at_ms,
        );
        if added {
            held.mark(pending);
        }
        added
    }

    fn record_late(
        &mut self,
        event: &Queued,
        run: Option<String>,
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        let is_end = event.is(agents::HOOK_SESSION_END);
        // A run that only late events know is created already ended, so that nothing is left
        // active. Its own end says how it ended. Any other event only shows that its pane closed or
        // that another conversation took its place.
        let outcome = if is_end {
            RunOutcome::Completed
        } else if update.panes.contains_key(&event.pane) {
            RunOutcome::Replaced
        } else {
            RunOutcome::Closed
        };
        let (run, found) = self.hold(run, event, Some(outcome), update, backend, errors);
        // A settings-only event may precede the first retained entry. Never reopen a
        // stored header or borrow settings from the conversation now on the pane.
        let key = (event.pane, run.clone());
        if found == Found::New {
            update.late_settings.entry(key.clone()).or_default();
        }
        if let Some(settings) = update.late_settings.get_mut(&key)
            && let Some(held) = self.held.get_mut(&run)
            && held.revision == REV_ABSENT
            && !held.is_unread
            && held.run.pane_id == event.pane
            && held.run.owner() == self.owner
        {
            let main = event.reports_settings_for(&held.run);
            if main {
                settings.update(&event.hook.settings());
            }
            held.run.settings.clone_from(settings);
            if main && is_end {
                update.late_settings.remove(&key);
            }
        }
        let pending = match found {
            Found::Unread => Pending::Release,
            Found::Known | Found::New => Pending::Edit,
        };
        let added = self.capture(&run, event, pending);
        if !added && found != Found::Known && !self.capture.is_open(&run) {
            self.held.remove(&run);
        }
        if added && is_end && self.is_ours(&run) {
            self.summarize(&run);
        }
    }

    /// `has_moved_on` is whether the pane's record already names another conversation.
    fn record_end(
        &mut self,
        event: &Queued,
        run: Option<String>,
        has_moved_on: bool,
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        let (run, found) = self.hold(run, event, None, update, backend, errors);
        self.leave_other(event.pane, &run, update);
        let had_ended = self
            .held
            .get(&run)
            .is_some_and(|held| held.run.ended_at_ms.is_some());
        let pending = match found {
            Found::Unread => Pending::Release,
            Found::Known | Found::New => Pending::Edit,
        };
        let added = self.capture(&run, event, pending);
        if !added && found != Found::Known {
            self.held.remove(&run);
        } else if !self.is_held_elsewhere(event.pane, &run) {
            self.take_from_others(event.pane, &run, update);
            if had_ended && !added {
                if let Some(binding) = self.bindings.remove(&event.pane) {
                    self.unpublish(event.pane, &binding, update);
                }
            } else {
                self.describe(&run, event, update);
                self.complete(&run, event.pane, update);
            }
        }
        match self.last_runs.get_mut(&event.pane) {
            Some(last) if last.run == run => last.ended = true,
            _ if has_moved_on => {},
            _ => {
                self.last_runs
                    .insert(event.pane, LastRun { run, ended: true });
            },
        }
    }

    /// Finish a run whose conversation ended, also if no event had bound it to the pane.
    fn complete(&mut self, run: &str, pane: u32, update: &mut Update) {
        if self.bindings.contains_key(&pane) {
            self.finish(pane, RunOutcome::Completed, Pending::Edit, update);
            return;
        }
        if let Some(held) = self.held.get_mut(run) {
            held.edit_header(&self.owner, Pending::Edit, |run| {
                run.outcome = RunOutcome::Completed;
                run.ended_at_ms = Some(update.now_ms);
            });
        }
        if self.is_ours(run) {
            self.summarize(run);
        }
    }

    fn record_current(
        &mut self,
        event: &Queued,
        run: Option<String>,
        update: &mut Update,
        backend: &impl Backend,
        errors: &mut Vec<String>,
    ) {
        let (run, found) = self.hold(run, event, None, update, backend, errors);
        let waits = self.is_held_elsewhere(event.pane, &run);
        if !waits {
            self.leave_other(event.pane, &run, update);
        }
        if event.is("SessionStart") && event.hook.source() != Some("clear") {
            self.predecessors.remove(&event.pane);
        }
        if !waits {
            self.take_from_others(event.pane, &run, update);
            // After SessionEnd the settled shell has no settings to supply for earlier hooks.
            if update.panes[&event.pane].provider_agent.is_none()
                && let Some(held) = self.held.get_mut(&run)
                && held.revision == REV_ABSENT
                && !held.is_unread
                && held.run.pane_id == event.pane
                && held.run.ended_at_ms.is_none()
                && event.reports_settings_for(&held.run)
            {
                held.edit_header(&self.owner, Pending::Edit, |run| {
                    run.settings.update(&event.hook.settings());
                });
            }
            self.take(event.pane, &run, found, update);
            self.describe(&run, event, update);
            self.link(&run, event);
        }
        self.capture(&run, event, Pending::Edit);
        // The event shows that this agent is on the run after all, and waits for it.
        update.displaced.remove(&(event.pane, run.clone()));
        let last = LastRun { run, ended: false };
        self.last_runs.insert(event.pane, last);
    }

    /// Whether another live pane's agent is on this run and holds it.
    fn is_held_elsewhere(&self, pane: u32, run: &str) -> bool {
        self.bindings.iter().any(|(holder, binding)| {
            *holder != pane
                && binding.run == run
                && binding.confirmed
                && self
                    .last_runs
                    .get(holder)
                    .is_some_and(|last| last.is_on(run))
        })
    }

    /// The pane's agent is on `run`, so any other run it is bound to is over.
    fn leave_other(&mut self, pane: u32, run: &str, update: &mut Update) {
        if self
            .bindings
            .get(&pane)
            .is_some_and(|bound| bound.run != run)
        {
            self.finish(pane, RunOutcome::Replaced, Pending::Edit, update);
        }
    }

    /// Unbind a run from any other pane.
    fn take_from_others(&mut self, pane: u32, run: &str, update: &mut Update) {
        let holder = self
            .bindings
            .iter()
            .find(|(holder, binding)| **holder != pane && binding.run == run)
            .map(|(holder, _)| *holder);
        if let Some(holder) = holder
            && let Some(binding) = self.bindings.remove(&holder)
        {
            self.unpublish(holder, &binding, update);
        }
    }

    /// Bind a run to the pane whose agent is on it.
    fn take(&mut self, pane: u32, run: &str, found: Found, update: &mut Update) {
        if let Some(binding) = self.bindings.get_mut(&pane) {
            if !binding.confirmed {
                binding.confirmed = true;
                self.publish(pane, Some(run), update);
            }
            return;
        }
        let pending = match found {
            Found::Known => return self.adopt(pane, run, update),
            Found::New => Pending::Edit,
            Found::Unread => Pending::Adopt,
        };
        if let Some(held) = self.held.get_mut(run) {
            held.mark(pending);
        }
        self.bind(pane, run, update);
    }

    /// Take the conversation, folder and location from an event of the run's own pane.
    fn describe(&mut self, run: &str, event: &Queued, update: &Update) {
        let Some(held) = self.held.get_mut(run) else {
            return;
        };
        held.edit_header(&self.owner, Pending::Edit, |run| {
            // The start of a stored run that has a session but no start folder is unknown.
            if run.session_id.is_empty() {
                run.session_id = event.hook.session_id().to_owned();
                run.start_cwd = event.start_cwd();
            }
            if let Some(cwd) = event.hook.cwd().filter(|cwd| !cwd.is_empty()) {
                run.cwd = Some(cwd.to_owned());
            }
        });
        if let Some(pane) = update.panes.get(&event.pane) {
            held.relocate(&self.owner, pane);
        }
        // SessionEnd can report a final change after the pane has lost its agent record.
        if event.is(agents::HOOK_SESSION_END) && event.reports_settings_for(&held.run) {
            held.edit_header(&self.owner, Pending::Edit, |run| {
                run.settings.update(&event.hook.settings());
            });
        }
    }

    /// Connect a run that began with a context clear to the one before it.
    fn link(&mut self, run: &str, event: &Queued) {
        if !event.is("SessionStart") || event.hook.source() != Some("clear") {
            return;
        }
        let previous = self.predecessors.get(&event.pane).filter(|previous| {
            previous.owner == self.owner
                && previous.kind == event.kind
                && !previous.session.is_empty()
                && !event.session().is_empty()
                && previous.run != run
                && previous.origin.as_deref() != Some(run)
        });
        if let Some(previous) = previous
            && let Some(held) = self.held.get_mut(run)
            && held.run.origin_run_id.is_none()
            && held.run.previous_run_id.is_none()
        {
            held.edit_header(&self.owner, Pending::Edit, |run| {
                let origin = previous.origin.as_ref().unwrap_or(&previous.run);
                run.origin_run_id = Some(origin.clone());
                run.previous_run_id = Some(previous.run.clone());
            });
        }
    }

    /// Whether this server is known to own a held run.
    pub(super) fn is_ours(&self, run: &str) -> bool {
        self.held
            .get(run)
            .is_some_and(|held| !held.is_unread && held.run.owner() == self.owner)
    }
}

fn session_of(agent: &AgentInfo) -> &str {
    agent.session_id.as_deref().unwrap_or_default().trim()
}

#[cfg(test)]
#[path = "../unit/record.rs"]
mod tests;
