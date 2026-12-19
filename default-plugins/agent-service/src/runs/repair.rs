//! Adds messages recovered from a transcript to a stored run, after someone has seen them.

use super::*;
use agent_proto::{agents::AgentRunHeader, conversation, wire::AgentHook};
use serde::{Deserialize, Serialize};
use yinz_types::agent::CapturedMessage;

/// A stored run, and the revision that a repair of it has to name.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RepairSnapshot {
    pub run: AgentRunHeader,
    pub expected_rev: DataRevision,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RepairRequest {
    pub run_id: String,
    /// Whether to write the result, or only to report what would be added.
    pub apply: bool,
    /// Both revisions of the snapshot that the messages were recovered for.
    pub expected_rev: DataRevision,
    pub expected_revision: u64,
    pub messages: Vec<CapturedMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepairReport {
    pub run_id: String,
    pub applied: bool,
    pub added: usize,
    pub messages: Vec<RepairedMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepairedMessage {
    pub revision: u64,
    pub worker_id: Option<String>,
    pub created_at_ms: Option<i64>,
    pub text: String,
}

impl Runs {
    /// Read what a repair needs to know about one of this server's runs.
    pub fn repair_snapshot(&self, run_id: &str, backend: &impl Backend) -> Result<RepairSnapshot> {
        let stored = self.repairable(run_id, backend)?;
        Ok(RepairSnapshot {
            run: stored.run.header(),
            expected_rev: stored.revision,
        })
    }

    /// Add recovered messages to a run. Without `apply` nothing is written or held.
    ///
    /// The person who applies a repair approved one preview, so any write since the snapshot is an
    /// error and is never merged.
    pub fn repair(
        &mut self,
        request: RepairRequest,
        now_ms: i64,
        backend: &impl Backend,
    ) -> Result<RepairReport> {
        let RepairRequest {
            run_id,
            apply,
            expected_rev,
            expected_revision,
            messages,
        } = request;
        let mut repaired = self.repairable(&run_id, backend)?;
        if repaired.revision != expected_rev || repaired.run.revision != expected_revision {
            return Err(anyhow!(
                "history repair conflict: capture changed since the snapshot"
            ));
        }
        let session = repaired.run.session_id.clone();
        let messages =
            conversation::repair_messages(&session, messages).map_err(|err| anyhow!("{err}"))?;
        let mut event = AgentHook::new("HistoryRepair");
        event.envelope.session_id = Some(session);
        event.message_mut().assistant_messages = Some(messages.into());
        Capture::default().record(
            repaired.run.pane_id,
            &mut repaired.run,
            &repaired.tool_ids,
            &event,
            now_ms,
        );

        let added: Vec<_> = repaired
            .run
            .entries
            .iter()
            .filter(|entry| entry.revision > expected_revision)
            .map(|entry| RepairedMessage {
                revision: entry.revision,
                worker_id: entry.worker_id.clone(),
                created_at_ms: entry.created_at_ms,
                text: entry.text.clone(),
            })
            .collect();
        if apply && !added.is_empty() {
            let header = rows::run_mutation(&repaired.run, expected_rev);
            let writes = std::iter::once(header).chain(repaired.new_rows()).collect();
            backend.apply(writes).map_err(|err| {
                if err.is_conflict() {
                    anyhow!("history repair conflict: {err}")
                } else {
                    anyhow!("writing the repair of run {run_id}: {err}")
                }
            })?;
            repaired.saved();
            if let Some(held) = self.held.get_mut(&run_id) {
                *held = repaired;
            }
        }
        Ok(RepairReport {
            run_id,
            applied: apply,
            added: added.len(),
            messages: added,
        })
    }

    /// Read a run that this server owns and has no unsaved changes to.
    fn repairable(&self, run_id: &str, backend: &impl Backend) -> Result<Held> {
        if self
            .held
            .get(run_id)
            .is_some_and(|held| held.pending.is_some())
        {
            return Err(anyhow!(
                "capture has uncommitted changes; retry after persistence"
            ));
        }
        let stored = load(run_id, backend)?.ok_or_else(|| anyhow!("run is unavailable"))?;
        if !self.owner.is_known() || stored.run.owner() != self.owner {
            return Err(anyhow!(
                "repair must be sent to the owning host and session"
            ));
        }
        Ok(stored)
    }
}

#[cfg(test)]
#[path = "../unit/repair.rs"]
mod tests;
