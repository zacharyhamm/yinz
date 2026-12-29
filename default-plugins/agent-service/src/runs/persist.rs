//! Writes held runs, and merges a run that another writer changed first.

use super::*;

/// The most headers kept in [`Held::unconfirmed`]. The oldest one goes first.
const MAX_UNCONFIRMED: usize = 16;

impl Runs {
    /// Write every run with an unsaved change. Each run is written on its own: a failure is
    /// reported, keeps that run's change for the next call, and does not stop the others.
    pub fn persist(&mut self, backend: &impl Backend) -> Result<()> {
        let pending: Vec<String> = self.pending_ids().map(str::to_owned).collect();
        let mut errors = Vec::new();
        for id in pending {
            if let Err(err) = self.persist_run(&id, backend) {
                errors.push(format!("{err:#}"));
            }
        }
        let bound: BTreeSet<&String> = self.bindings.values().map(|bound| &bound.run).collect();
        self.held.retain(|id, held| {
            held.pending.is_some() || bound.contains(id) || self.capture.is_open(id)
        });
        self.capture.retain_pairs(|id| self.held.contains_key(id));
        combined(errors)
    }

    /// Change a run in place, loading it if it is not held. `None` if there is no such run.
    ///
    /// On another server's run only new entries stay, and the summary if the run has ended: its
    /// archive can be under a name this session no longer has.
    pub fn edit<R>(
        &mut self,
        run_id: &str,
        backend: &impl Backend,
        edit: impl FnOnce(&mut AgentRun) -> R,
    ) -> Result<Option<R>> {
        if !self.held.contains_key(run_id) {
            let Some(held) = self.load(run_id, backend)? else {
                return Ok(None);
            };
            self.held.insert(run_id.to_owned(), held);
        }
        let Some(held) = self.held.get_mut(run_id) else {
            return Ok(None);
        };
        let before = header_of(&mut held.run);
        let result = edit(&mut held.run);
        if before.owner() != self.owner {
            let edited = header_of(&mut held.run);
            let entries = std::mem::take(&mut held.run.entries);
            held.run = AgentRun {
                revision: edited.revision,
                entries,
                ..before.clone()
            };
            if held.base.ended_at_ms.is_some() {
                held.run.summary = edited.summary;
                held.run.summarized_revision = edited.summarized_revision;
            }
        }
        if header_of(&mut held.run) != before {
            held.mark(Pending::Edit);
        }
        Ok(Some(result))
    }

    /// Runs with a change to write.
    pub(super) fn pending_ids(&self) -> impl Iterator<Item = &str> {
        self.held
            .iter()
            .filter(|(_, held)| held.pending.is_some())
            .map(|(id, _)| id.as_str())
    }

    /// The batch that saves this run, guarded by the revision its base was read at. The held
    /// state does not change, so a failed write can be prepared again.
    pub(super) fn pending_writes(&self, run_id: &str) -> Option<Vec<Mutation>> {
        self.held.get(run_id)?.writes()
    }

    fn persist_run(&mut self, run_id: &str, backend: &impl Backend) -> Result<()> {
        let Some(writes) = self.pending_writes(run_id) else {
            return Ok(());
        };
        let failed = |err: WriteError| anyhow!("writing run {run_id}: {err}");
        match self.write(run_id, writes, backend) {
            Err(err) if err.is_conflict() => {
                let Some(held) = self.held.get(run_id) else {
                    return Ok(());
                };
                let merged = merge(held, &self.owner, backend)
                    .map_err(|err| anyhow!("merging run {run_id}: {err:#}"))?;
                let writes = merged.writes();
                self.held.insert(run_id.to_owned(), merged);
                let Some(writes) = writes else {
                    return Ok(());
                };
                self.write(run_id, writes, backend).map_err(failed)
            },
            written => written.map_err(failed),
        }
    }

    /// Send the writes of a held run and note what their reply says about the stored row.
    fn write(
        &mut self,
        run_id: &str,
        writes: Vec<Mutation>,
        backend: &impl Backend,
    ) -> std::result::Result<(), WriteError> {
        let written = backend.apply(writes);
        if let Some(held) = self.held.get_mut(run_id) {
            match &written {
                Ok(_) => held.saved(),
                Err(err) if err.is_conflict() => {},
                Err(_) => held.keep_unconfirmed(&self.owner),
            }
        }
        written.map(drop)
    }
}

impl Held {
    fn writes(&self) -> Option<Vec<Mutation>> {
        let header = match self.pending? {
            Pending::Release if self.revision != REV_ABSENT => {
                rows::run_owned_mutation(&self.run, &self.base.owner(), self.revision)
            },
            // An unchanged live source must also force reconciliation after the pane leaves.
            Pending::Adopt
                if self.revision != REV_ABSENT
                    && self.run.ended_at_ms.is_some()
                    && self.base.ended_at_ms.is_none() =>
            {
                rows::run_owned_mutation(&self.run, &self.stored_as, self.revision)
            },
            _ => rows::run_mutation(&self.run, self.revision),
        };
        Some(std::iter::once(header).chain(self.new_rows()).collect())
    }

    /// The entries that have no row yet.
    pub(super) fn new_rows(&self) -> impl Iterator<Item = Mutation> + '_ {
        self.run
            .entries
            .iter()
            .filter(|entry| entry.revision > self.stored_through)
            .map(|entry| rows::entry_mutation(&self.run.id, &self.run.host_id, entry))
    }

    /// The store has accepted this run as it is held. Every held entry has a row now, so the tool
    /// payloads that nothing reads again are dropped.
    pub(super) fn saved(&mut self) {
        self.base = header_of(&mut self.run);
        self.stored_as = self.base.owner();
        self.unconfirmed.clear();
        self.revision = DataRevision::new(self.revision.get() + 1);
        let last = self.run.entries.last().map_or(0, |entry| entry.revision);
        self.stored_through = self.stored_through.max(last);
        self.known_through = self.run.revision;
        compact(&mut self.run.entries, &mut self.tool_ids, &BTreeSet::new());
        self.pending = None;
        self.is_unread = false;
    }

    /// The write of this run failed, but may have been stored. The header of another server's run
    /// is never kept: it names that server.
    fn keep_unconfirmed(&mut self, owner: &Owner) {
        if self.run.owner() != *owner {
            return;
        }
        let header = header_of(&mut self.run);
        if self
            .unconfirmed
            .iter()
            .any(|kept| is_same_claim(kept, &header))
        {
            return;
        }
        if self.unconfirmed.len() == MAX_UNCONFIRMED {
            self.unconfirmed.remove(0);
        }
        self.unconfirmed.push(header);
    }

    /// Whether the stored header is one that this server wrote without a reply. Another session can
    /// have the name in it by now, so the name alone does not show that.
    fn wrote(&self, stored: &AgentRun) -> bool {
        self.unconfirmed
            .iter()
            .any(|kept| stored.revision >= kept.revision && is_same_claim(kept, stored))
    }
}

/// Whether two headers differ only in what a server that does not own the run may write. An older
/// one also drops the start folder.
fn is_same_claim(left: &AgentRun, right: &AgentRun) -> bool {
    let right = AgentRun {
        revision: left.revision,
        summarized_revision: left.summarized_revision,
        summary: left.summary.clone(),
        start_cwd: right.start_cwd.clone().or_else(|| left.start_cwd.clone()),
        ..right.clone()
    };
    *left == right
}

/// Put the changes of `held` on the run that is stored now. Nothing is held until this returns, so
/// a failed read changes nothing.
fn merge(held: &Held, owner: &Owner, backend: &impl Backend) -> Result<Held> {
    let added = || {
        let entries = held.run.entries.iter();
        entries.filter(|entry| entry.revision > held.known_through)
    };
    let revisions: BTreeSet<u64> = added().map(|entry| entry.revision).collect();
    let mut merged = load_keeping(&held.run.id, &revisions, backend)?
        .ok_or_else(|| anyhow!("run {} is no longer stored", held.run.id))?;

    let mut moved = BTreeMap::new();
    for entry in added() {
        let recorded = match &entry.event_id {
            Some(id) => merged.recorded(id),
            // Our own write can have succeeded even though its reply was lost.
            None => merged
                .run
                .entries
                .iter()
                .take_while(|stored| stored.revision <= merged.known_through)
                .find(|stored| is_same_row(stored, entry))
                .map(|stored| stored.revision),
        };
        let revision = recorded.unwrap_or_else(|| {
            merged.run.revision += 1;
            merged.run.entries.push(RunEntry {
                revision: merged.run.revision,
                ..entry.clone()
            });
            merged.run.revision
        });
        moved.insert(entry.revision, revision);
    }

    let (run, base) = (&held.run, &held.base);
    let stored_owner = merged.base.owner();
    let is_ours = *owner == stored_owner
        || stored_owner.host_id.is_empty()
            && stored_owner.yinz_session_name == owner.yinz_session_name
        // After an unsaved rename the stored row still has our old name, or one from a write whose
        // reply was lost.
        || run.owner() == *owner
            && (stored_owner == held.stored_as || held.wrote(&merged.base));
    let may_claim = match held.pending {
        // The pane's agent is on the run, unless the run left again before this was written.
        Some(Pending::Adopt) => {
            run.ended_at_ms.is_none() || merged.base.ended_at_ms.is_some() || is_ours
        },
        _ => is_ours,
    };
    if may_claim {
        if !is_ours {
            merged.stored_as.clone_from(&held.stored_as);
        }
        let target = &mut merged.run;
        if run.owner() == *owner {
            // Both halves at once: another server's host must not get our session name.
            target.host_id.clone_from(&run.host_id);
            target.yinz_session_name.clone_from(&run.yinz_session_name);
        }
        let adopts = held.pending == Some(Pending::Adopt);
        if adopts || run.pane_id != base.pane_id {
            target.pane_id = run.pane_id;
        }
        if adopts || run.outcome != base.outcome {
            target.outcome = run.outcome;
        }
        if adopts || run.ended_at_ms != base.ended_at_ms {
            target.ended_at_ms = run.ended_at_ms;
        }
        if run.session_id != base.session_id {
            target.session_id.clone_from(&run.session_id);
        }
        if run.origin_run_id != base.origin_run_id {
            target.origin_run_id.clone_from(&run.origin_run_id);
        }
        if run.previous_run_id != base.previous_run_id {
            target.previous_run_id.clone_from(&run.previous_run_id);
        }
        if run.settings.model != base.settings.model {
            target.settings.model.clone_from(&run.settings.model);
        }
        if run.settings.effort != base.settings.effort {
            target.settings.effort.clone_from(&run.settings.effort);
        }
        if run.cwd != base.cwd {
            target.cwd.clone_from(&run.cwd);
        }
        // A stored start folder never changes. A missing one was dropped by an older server if this
        // server knows it, but after a failed read this is only the folder of the next hook.
        if target.start_cwd.is_none() && !held.is_unread {
            target.start_cwd.clone_from(&run.start_cwd);
        }
        if run.host != base.host {
            target.host.clone_from(&run.host);
        }
        if run.bubblewrap != base.bubblewrap {
            target.bubblewrap.clone_from(&run.bubblewrap);
        }
    }
    if may_claim || merged.base.ended_at_ms.is_some() {
        if run.summary != base.summary {
            merged.run.summary.clone_from(&run.summary);
        }
        if run.summarized_revision != base.summarized_revision {
            let revision = run.summarized_revision;
            merged.run.summarized_revision = moved.get(&revision).copied().unwrap_or(revision);
        }
    }

    let mut before = merged.base.clone();
    before.revision = merged.known_through;
    // Otherwise everything was stored already, or belongs to another server now. Entries that only
    // the payload has still need rows, so `stored_through` stays as it was read.
    if header_of(&mut merged.run) != before {
        merged.mark(if may_claim {
            held.pending.unwrap_or(Pending::Edit)
        } else {
            Pending::Edit
        });
    }
    Ok(merged)
}

/// Whether a row holds exactly this entry. A row does not tell an empty id from an absent one.
fn is_same_row(stored: &RunEntry, entry: &RunEntry) -> bool {
    let as_stored = |id: &Option<String>| id.clone().filter(|id| !id.is_empty());
    let entry = RunEntry {
        worker_id: as_stored(&entry.worker_id),
        conversation_turn_id: as_stored(&entry.conversation_turn_id),
        ..entry.clone()
    };
    *stored == entry
}

#[cfg(test)]
#[path = "../unit/persist.rs"]
mod tests;
