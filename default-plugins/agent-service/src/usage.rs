use crate::State;
use agent_proto::agents::AgentStatus;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use yinz_tile::prelude::*;
use yinz_types::agent::control::{AgentRequest, AgentResponse, ProviderUsage, ProviderUsageStatus};

const INTERVAL: Duration = Duration::from_secs(60);

struct Quota {
    /// When the last request went out or was answered, whichever is later.
    at: Instant,
    pending: Option<String>,
    remaining: Option<u8>,
    stale: bool,
}

/// The weekly quota of each local provider account.
#[derive(Default)]
pub struct Usage {
    quotas: BTreeMap<String, Quota>,
    last_id: u64,
}

impl Usage {
    /// Ask about each provider a local agent pane runs, while somebody reads the counts.
    pub fn request(&mut self, state: &State, now: Instant) -> Result<Vec<PluginCommand>> {
        if !state.has_counts_subscriber() {
            return Ok(Vec::new());
        }
        let mut commands = Vec::new();
        for provider in panes(state).map(|(_, provider)| provider) {
            let last = self.quotas.get(&provider);
            if last.is_some_and(|quota| {
                quota.pending.is_some() || now.saturating_duration_since(quota.at) < INTERVAL
            }) {
                continue;
            }
            let request = serde_json::to_string(&AgentRequest::Usage {
                provider: provider.clone(),
            })
            .context("serializing a usage request")?;
            self.last_id += 1;
            let id = format!("agent-service:usage:{}", self.last_id);
            // Recording the attempt keeps a failure from being retried on every pane update.
            let quota = self.quotas.entry(provider).or_insert(Quota {
                at: now,
                pending: None,
                remaining: None,
                stale: false,
            });
            quota.at = now;
            quota.pending = Some(id.clone());
            commands.push(PluginCommand::AgentControl { id, request });
        }
        Ok(commands)
    }

    pub(crate) fn dispatch(
        &mut self,
        state: &State,
        now: Instant,
        mut send: impl FnMut(PluginCommand) -> std::result::Result<crate::TypedReply, String>,
    ) -> Result<()> {
        for command in self.request(state, now)? {
            if let PluginCommand::AgentControl { id, .. } = &command {
                let id = id.clone();
                if let Err(error) = send(command) {
                    self.finish(&id, Err(error), now);
                }
            }
        }
        Ok(())
    }

    /// Accept the answer to one outstanding request. Other IDs are ignored.
    pub fn finish(&mut self, id: &str, result: std::result::Result<Value, String>, now: Instant) {
        let Some(quota) = self
            .quotas
            .values_mut()
            .find(|quota| quota.pending.as_deref() == Some(id))
        else {
            return;
        };
        quota.pending = None;
        quota.at = now;
        quota.stale = true;
        let Some(response) = result
            .ok()
            .and_then(|response| serde_json::from_value::<AgentResponse>(response).ok())
        else {
            return;
        };
        let status = response.usage.as_ref().map(|usage| usage.status);
        let remaining = response.usage.as_ref().and_then(weekly_remaining);
        // An error that carries no usable reading says nothing new about the quota.
        if status != Some(ProviderUsageStatus::Error) || remaining.is_some() {
            quota.remaining = remaining;
            quota.stale = status != Some(ProviderUsageStatus::Ok);
        }
    }

    /// The remaining percentage and the stale flag of each local agent pane, for
    /// [`crate::Enrichment`]. Derived from current panes, so a late answer for a pane that closed
    /// or moved to another host shows nowhere.
    pub fn by_pane(&self, state: &State) -> (BTreeMap<u32, Option<u8>>, BTreeMap<u32, bool>) {
        let mut remaining = BTreeMap::new();
        let mut stale = BTreeMap::new();
        for (pane, provider) in panes(state) {
            let quota = self.quotas.get(&provider);
            remaining.insert(pane, quota.and_then(|quota| quota.remaining));
            if let Some(quota) = quota {
                stale.insert(pane, quota.stale);
            }
        }
        (remaining, stale)
    }
}

/// Panes whose agent spends this host's account, with the provider it belongs to.
fn panes(state: &State) -> impl Iterator<Item = (u32, String)> {
    state
        .snapshot()
        .panes
        .iter()
        .flatten()
        .filter(|pane| pane.status == AgentStatus::Running && pane.host.is_none())
        .filter_map(|pane| Some((pane.pane_id, state.kind(pane)?)))
        .filter(|(_, kind)| matches!(kind.as_str(), "claude" | "codex"))
}

/// Windows scoped to one model are not the account's quota, so only the exact label counts.
fn weekly_remaining(usage: &ProviderUsage) -> Option<u8> {
    let observed = match usage.status {
        ProviderUsageStatus::Ok => true,
        ProviderUsageStatus::Error => usage.observed_at_ms.is_some(),
        _ => false,
    };
    let used = usage
        .windows
        .iter()
        .find(|window| observed && window.label == "Weekly limit")?
        .used_percent;
    (used.is_finite() && used >= 0.0).then(|| (100.0 - used).clamp(0.0, 100.0).floor() as u8)
}

#[cfg(test)]
#[path = "unit/usage.rs"]
mod tests;
