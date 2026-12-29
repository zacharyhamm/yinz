//! Session-local UI state. Only the host supplies viewers and their visible targets.
//! No guest commands, screen protocol or timers are needed by the registry.
use crate::plugin_map::{PluginEnv, RunningPlugin};
use crate::{ClientId, PaneId};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use yinz_bus::command_palette::Owner;
use yinz_runtime::envs::SessionState;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

const MAX_ID_BYTES: usize = 64;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_PER_OWNER: usize = 64;
const MAX_TOTAL: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Target {
    Session,
    Tab(TabId),
    Pane(PaneId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Plain,
    Emphasis,
    Warning,
}

#[derive(Clone, Copy)]
pub(crate) enum Audience {
    Actor,
    All,
}

pub(crate) struct Contribution {
    pub id: String,
    pub audience: Audience,
    pub target: Target,
    pub priority: i16,
    pub text: String,
    pub style: Style,
    pub actionable: bool,
}

type Key = (Owner, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    key: Key,
    client: ClientId,
    revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub target: Target,
    pub text: Arc<str>,
    pub style: Style,
    pub action: Option<Action>,
}

struct Entry {
    client: Option<ClientId>,
    // Even a shared row stays private to the registry until its initiating client attaches.
    staged_by: Option<ClientId>,
    target: Target,
    priority: i16,
    text: Arc<str>,
    style: Style,
    action: Option<u64>,
    unavailable: Arc<AtomicBool>,
}

struct Viewer {
    targets: BTreeSet<Target>,
    last: Vec<Row>,
}

impl Viewer {
    fn sees(&self, client: ClientId, entry: &Entry) -> bool {
        entry.staged_by.is_none()
            && entry.client.is_none_or(|only| only == client)
            && self.targets.contains(&entry.target)
    }
}

#[derive(Default)]
struct State {
    entries: BTreeMap<Key, Entry>,
    reserved: BTreeSet<ClientId>,
    viewers: BTreeMap<ClientId, Viewer>,
    revision: u64,
}

impl State {
    // Map retirement marks an instance unavailable before its executor can dispose it.
    fn prune(&mut self) {
        self.entries
            .retain(|_, entry| !entry.unavailable.load(Ordering::Acquire));
    }

    // Check availability and attachment while holding the registry lock, including for
    // actions that spent time queued behind an earlier callback or a visibility change.
    fn owner(&self, env: &PluginEnv, actor: ClientId) -> Result<Owner> {
        anyhow::ensure!(
            !env.unavailable.load(Ordering::Acquire) && !env.cancel.load(Ordering::Acquire),
            "UI contribution owner is unavailable"
        );
        let client_id = (!env.plugin_config.is_shared()).then_some(env.owner_client_id);
        anyhow::ensure!(
            (self.viewers.contains_key(&actor) || self.reserved.contains(&actor))
                && env.senders.session.owns_attachment(actor)
                && client_id.is_none_or(|client| client == actor),
            "UI contribution requires the acting attachment"
        );
        Ok(Owner {
            plugin_id: env.plugin_id,
            generation: env
                .generation
                .context("UI contribution requires a live generation")?,
            client_id,
        })
    }
}

fn validate(value: &str, limit: usize) -> Result<()> {
    // Unicode line separators and bidi controls can alter surrounding UI even though
    // char::is_control only covers the C0 and C1 controls and DEL.
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(
                c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    };
    anyhow::ensure!(
        value.len() <= limit && !value.trim().is_empty() && !value.chars().any(unsafe_char),
        "UI contribution requires nonempty single-line text without controls, up to {limit} bytes"
    );
    Ok(())
}

#[derive(Clone, Default)]
pub(crate) struct Registry(Arc<Mutex<State>>);

impl Registry {
    /// Load can register session contributions before AddClient makes the actor a viewer.
    pub fn reserve(&self, client: ClientId) {
        let mut state = self.0.lock().unwrap();
        if client != ClientId::NONE && !state.viewers.contains_key(&client) {
            state.reserved.insert(client);
        }
    }

    pub fn attach(&self, client: ClientId) {
        if client != ClientId::NONE {
            let mut state = self.0.lock().unwrap();
            if state.reserved.remove(&client) {
                for entry in state.entries.values_mut() {
                    if entry.staged_by == Some(client) {
                        entry.staged_by = None;
                    }
                }
            }
            state.viewers.entry(client).or_insert_with(|| Viewer {
                targets: [Target::Session].into(),
                last: vec![],
            });
        }
    }

    pub fn detach(&self, client: ClientId) {
        let mut state = self.0.lock().unwrap();
        state.reserved.remove(&client);
        state.viewers.remove(&client);
        state
            .entries
            .retain(|_, entry| entry.client != Some(client) && entry.staged_by != Some(client));
    }

    pub fn retire(&self, generation: u64) {
        self.0
            .lock()
            .unwrap()
            .entries
            .retain(|(owner, _), _| owner.generation != generation);
    }

    /// A late visibility update cannot recreate a departed attachment.
    pub fn set_targets(&self, client: ClientId, targets: BTreeSet<Target>) {
        if let Some(viewer) = self.0.lock().unwrap().viewers.get_mut(&client) {
            viewer.targets = targets;
        }
    }

    /// Drain changed snapshots after a host event. Coalesce intervening changes, including
    /// a registration withdrawn before it was ever shown. An empty snapshot clears the view.
    pub fn take_updates(&self, session: &SessionState) -> BTreeMap<ClientId, Vec<Row>> {
        let mut state = self.0.lock().unwrap();
        state.prune();
        let State {
            viewers, entries, ..
        } = &mut *state;
        let mut ordered: Vec<_> = entries.iter().collect();
        // Stable sort preserves the map's owner and local ID order for equal priorities.
        ordered.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.priority));
        let mut updates = BTreeMap::new();
        for (&client, viewer) in viewers {
            if !session.owns_attachment(client) {
                continue;
            }
            let rows: Vec<_> = ordered
                .iter()
                .filter(|(_, entry)| viewer.sees(client, entry))
                .map(|(key, entry)| Row {
                    target: entry.target,
                    text: entry.text.clone(),
                    style: entry.style,
                    action: entry.action.map(|revision| Action {
                        key: (*key).clone(),
                        client,
                        revision,
                    }),
                })
                .collect();
            if rows != viewer.last {
                viewer.last.clone_from(&rows);
                updates.insert(client, rows);
            }
        }
        updates
    }
}

impl PluginEnv {
    fn ui_registry(&self) -> Result<&Registry> {
        self.ui
            .as_ref()
            .context("UI contributions require a registered parent")
    }

    pub fn put_ui(&self, item: Contribution) -> Result<()> {
        validate(&item.id, MAX_ID_BYTES).context("invalid UI contribution ID")?;
        validate(&item.text, MAX_TEXT_BYTES).context("invalid UI contribution content")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        let client = match item.audience {
            Audience::Actor => Some(self.client_id),
            Audience::All => {
                anyhow::ensure!(
                    owner.client_id.is_none(),
                    "only shared plugins can serve all clients"
                );
                None
            },
        };
        let viewer = state.viewers.get(&self.client_id);
        anyhow::ensure!(
            match viewer {
                Some(viewer) => viewer.targets.contains(&item.target),
                None => item.target == Target::Session,
            },
            "UI contribution target is not visible to the acting client"
        );
        let staged_by = viewer.is_none().then_some(self.client_id);
        state.prune();
        let key = (owner, item.id);
        if !state.entries.contains_key(&key) {
            anyhow::ensure!(
                state.entries.len() < MAX_TOTAL,
                "session UI contribution limit reached"
            );
            anyhow::ensure!(
                state
                    .entries
                    .keys()
                    .filter(|(owner, _)| owner == &key.0)
                    .count()
                    < MAX_PER_OWNER,
                "plugin UI contribution limit reached"
            );
        }
        // Never derive an action from a reusable ID or a revision local to a removed entry.
        let action = if item.actionable {
            state.revision = state
                .revision
                .checked_add(1)
                .context("UI action revisions exhausted")?;
            Some(state.revision)
        } else {
            None
        };
        state.entries.insert(
            key,
            Entry {
                client,
                staged_by,
                target: item.target,
                priority: item.priority,
                text: item.text.into(),
                style: item.style,
                action,
                unavailable: self.unavailable.clone(),
            },
        );
        Ok(())
    }

    pub fn remove_ui(&self, id: &str) -> Result<bool> {
        validate(id, MAX_ID_BYTES).context("invalid UI contribution ID")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        Ok(state.entries.remove(&(owner, id.to_owned())).is_some())
    }
}

impl Action {
    pub fn owner(&self) -> &Owner {
        &self.key.0
    }

    /// Recheck on the owner's pinned executor, under the instance lock. Never hold the
    /// registry across a callback, which may itself replace or remove the contribution.
    pub fn dispatch(
        &self,
        client: ClientId,
        plugin: &mut RunningPlugin,
        deliver: impl FnOnce(&mut RunningPlugin, &str) -> Result<()>,
    ) -> Result<()> {
        {
            let env = plugin.env();
            let state = env.ui_registry()?.0.lock().unwrap();
            anyhow::ensure!(
                !plugin.is_disposed()
                    && self.client == client
                    && self.owner() == &state.owner(env, client)?,
                "stale UI action owner or attachment"
            );
            let viewer = state
                .viewers
                .get(&client)
                .context("UI action requires an attached viewer")?;
            anyhow::ensure!(
                state
                    .entries
                    .get(&self.key)
                    .is_some_and(
                        |entry| entry.action == Some(self.revision) && viewer.sees(client, entry)
                    ),
                "UI action expired or no longer visible"
            );
        }
        let previous = std::mem::replace(&mut plugin.env_mut().client_id, client);
        let result = deliver(plugin, &self.key.1);
        plugin.env_mut().client_id = previous;
        result.context("dispatching UI contribution action")
    }
}

#[cfg(test)]
#[path = "unit/ui_contributions.rs"]
mod tests;
