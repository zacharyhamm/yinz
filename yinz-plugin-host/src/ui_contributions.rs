//! Session-local UI state. Only the host supplies viewers and their visible targets.
//! No guest commands, screen protocol or timers are needed by the registry.
use crate::plugin_map::{PluginEnv, RunningPlugin};
use crate::{ClientId, PluginInstruction};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use yinz_bus::command_palette::Owner;
use yinz_runtime::envs::{StatusTargets, StatusViewport};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::StatusSegmentView;
use yinz_types::internal_ids::ContextMenuRequestId;

mod menu;
pub(crate) use menu::is_builtin_menu;
use menu::{MenuEntry, MenuRequest};

const MAX_ID_BYTES: usize = 64;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_PER_OWNER: usize = 64;
const MAX_TOTAL: usize = 512;

pub(crate) use yinz_types::data::{
    StatusAudience as Audience, StatusSegment as Contribution, StatusStyle as Style,
    StatusTarget as Target,
};

type Key = (Owner, String);

fn audience_for(owner: &Owner, actor: ClientId, audience: Audience) -> Result<Option<ClientId>> {
    match audience {
        Audience::Actor => Ok(Some(actor)),
        Audience::All => {
            anyhow::ensure!(
                owner.client_id.is_none(),
                "only shared plugins can serve all clients"
            );
            Ok(None)
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    key: Key,
    client: ClientId,
    revision: u64,
    menu_request: Option<ContextMenuRequestId>,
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
    tab_incarnation: Option<String>,
    priority: i16,
    text: Arc<str>,
    style: Style,
    action: Option<u64>,
    unavailable: Arc<AtomicBool>,
}

#[derive(Default)]
struct Viewer {
    // One cursor and handle namespace per parent generation on this attachment.
    views: BTreeMap<u64, View>,
    menu: Option<MenuRequest>,
}

struct View {
    rows: Vec<Row>,
    handles: BTreeMap<u64, String>,
}

fn sees(viewport: Option<&StatusViewport>, target: Target) -> bool {
    viewport.map_or(target == Target::Session, |v| v.targets.contains(&target))
}

impl Entry {
    fn visible(&self, client: ClientId, viewport: Option<&StatusViewport>) -> bool {
        !self.unavailable.load(Ordering::Acquire)
            && self.staged_by.is_none()
            && self.client.is_none_or(|only| only == client)
            && sees(viewport, self.target)
            && self
                .tab_incarnation
                .as_ref()
                .is_none_or(|original| viewport.is_some_and(|v| &v.tab_incarnation == original))
    }
}

#[derive(Default)]
struct State {
    targets: StatusTargets,
    renderers: BTreeSet<Owner>,
    queued: BTreeSet<u64>,
    entries: BTreeMap<Key, Entry>,
    menus: BTreeMap<Key, MenuEntry>,
    reserved: BTreeSet<ClientId>,
    viewers: BTreeMap<ClientId, Viewer>,
    revision: u64,
}

impl State {
    fn next_revision(&mut self) -> Result<u64> {
        self.revision = self
            .revision
            .checked_add(1)
            .context("UI action revisions exhausted")?;
        Ok(self.revision)
    }

    fn watch_targets(&self) {
        self.targets.set_watched(
            self.entries
                .values()
                .any(|entry| entry.target != Target::Session),
        );
    }

    // Map retirement marks an instance unavailable before its executor can dispose it.
    fn prune(&mut self) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| !entry.unavailable.load(Ordering::Acquire));
        before != self.entries.len()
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
                for entry in state.menus.values_mut() {
                    if entry.staged_by == Some(client) {
                        entry.staged_by = None;
                    }
                }
                for entry in state.entries.values_mut() {
                    if entry.staged_by == Some(client) {
                        entry.staged_by = None;
                    }
                }
            }
            state.viewers.entry(client).or_default();
        }
    }

    pub fn detach(&self, client: ClientId) {
        let mut state = self.0.lock().unwrap();
        state.reserved.remove(&client);
        state.viewers.remove(&client);
        state
            .menus
            .retain(|_, entry| entry.client != Some(client) && entry.staged_by != Some(client));
        state
            .entries
            .retain(|_, entry| entry.client != Some(client) && entry.staged_by != Some(client));
        state.watch_targets();
    }

    pub fn bind_targets(&self, targets: StatusTargets) {
        self.0.lock().unwrap().targets = targets;
    }

    pub fn unsubscribe(&self, generation: u64) {
        let mut state = self.0.lock().unwrap();
        state
            .renderers
            .retain(|owner| owner.generation != generation);
        for viewer in state.viewers.values_mut() {
            viewer.views.remove(&generation);
        }
    }

    pub fn retire(&self, generation: u64) -> bool {
        self.unsubscribe(generation);
        let mut state = self.0.lock().unwrap();
        state
            .menus
            .retain(|(owner, _), _| owner.generation != generation);
        let previous = state.entries.len();
        state
            .entries
            .retain(|(owner, _), _| owner.generation != generation);
        state.watch_targets();
        previous != state.entries.len()
    }

    // A queued job will read the latest registry on its own executor. Only
    // snapshots coalesce. Activations always have their own job.
    pub fn schedule(&self) -> Vec<Owner> {
        let mut state = self.0.lock().unwrap();
        let State {
            renderers, queued, ..
        } = &mut *state;
        renderers
            .iter()
            .filter(|owner| queued.insert(owner.generation))
            .cloned()
            .collect()
    }

    pub fn begin(&self, generation: u64) {
        self.0.lock().unwrap().queued.remove(&generation);
    }
}

impl State {
    fn snapshot(&mut self, client: ClientId, generation: u64) -> Option<Vec<StatusSegmentView>> {
        let State {
            viewers,
            entries,
            targets,
            ..
        } = self;
        let viewer = viewers.get_mut(&client)?;
        let targets = targets.read();
        let mut ordered: Vec<_> = entries
            .iter()
            .filter(|(_, entry)| entry.visible(client, targets.get(&client)))
            .collect();
        // Stable sort preserves owner and local ID order at equal priorities.
        ordered.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.priority));
        let rows: Vec<_> = ordered
            .into_iter()
            .map(|(key, entry)| Row {
                target: entry.target,
                text: entry.text.clone(),
                style: entry.style,
                action: entry
                    .action
                    .map(|revision| Action::new(key.0.clone(), client, key.1.clone(), revision)),
            })
            .collect();
        let previous = viewer.views.get(&generation);
        if previous.is_some_and(|view| {
            view.rows
                .iter()
                .map(Row::display)
                .eq(rows.iter().map(Row::display))
        }) {
            return None;
        }
        let mut handles = BTreeMap::new();
        let display = rows
            .iter()
            .map(|row| StatusSegmentView {
                text: row.text.to_string(),
                style: row.style,
                handle: row.action.as_ref().map(|action| {
                    let handle = previous
                        .and_then(|view| view.handles.get(&action.revision))
                        .cloned()
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    handles.insert(action.revision, handle.clone());
                    handle
                }),
            })
            .collect();
        viewer.views.insert(generation, View { rows, handles });
        Some(display)
    }
}

impl Row {
    fn display(&self) -> (&str, Style, Option<&Action>) {
        (&self.text, self.style, self.action.as_ref())
    }
}

impl PluginEnv {
    fn ui_registry(&self) -> Result<&Registry> {
        self.ui
            .as_ref()
            .context("UI contributions require a registered parent")
    }

    pub fn subscribe_status(&self) -> Result<()> {
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        state.renderers.insert(owner);
        Ok(())
    }

    pub fn status_snapshot(&self, client: ClientId) -> Option<Vec<StatusSegmentView>> {
        let mut state = self.ui.as_ref()?.0.lock().unwrap();
        let owner = state.owner(self, client).ok()?;
        if !state.renderers.contains(&owner) {
            return None;
        }
        state.snapshot(client, owner.generation)
    }

    pub fn activate_status(&self, handle: &str) -> Result<()> {
        let client = self.client_id;
        let action = {
            let state = self.ui_registry()?.0.lock().unwrap();
            let renderer = state.owner(self, client)?;
            let view = state
                .viewers
                .get(&client)
                .and_then(|viewer| viewer.views.get(&renderer.generation))
                .context("status segment view unavailable")?;
            view.rows
                .iter()
                .filter_map(|row| row.action.as_ref())
                .find(|action| {
                    view.handles
                        .get(&action.revision)
                        .is_some_and(|token| token == handle)
                })
                .filter(|action| action.current(&state))
                .cloned()
                .context("invalid or expired status segment handle")?
        };
        self.senders
            .send_to_plugin(PluginInstruction::ActivateStatusSegment {
                owner: action.key.0,
                client,
                id: action.key.1,
                revision: action.revision,
            })
            .context("queue status segment activation")
    }

    // The executor has selected the publisher and installed the acting client.
    // Recheck after any guest retirement calls, without holding the lock across Update.
    pub(crate) fn admits_status_activation(&self, id: &str, revision: u64) -> bool {
        let Some(ui) = &self.ui else {
            return false;
        };
        let state = ui.0.lock().unwrap();
        let Ok(owner) = state.owner(self, self.client_id) else {
            return false;
        };
        Action::new(owner, self.client_id, id.to_owned(), revision).current(&state)
    }

    pub fn put_ui(&self, item: Contribution) -> Result<()> {
        validate(&item.id, MAX_ID_BYTES).context("invalid UI contribution ID")?;
        validate(&item.text, MAX_TEXT_BYTES).context("invalid UI contribution content")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        let client = audience_for(&owner, self.client_id, item.audience)?;
        let staged_by = (!state.viewers.contains_key(&self.client_id)).then_some(self.client_id);
        let tab_incarnation = {
            let targets = state.targets.read();
            let viewport = targets.get(&self.client_id).filter(|_| staged_by.is_none());
            anyhow::ensure!(
                sees(viewport, item.target),
                "UI contribution target is not visible to the acting client"
            );
            viewport
                .filter(|_| matches!(item.target, Target::Tab(_)))
                .map(|v| v.tab_incarnation.clone())
        };
        if state.prune() {
            // Cleanup can no longer see these rows. Wake viewers even if this put fails.
            state.watch_targets();
            self.senders
                .send_to_plugin(PluginInstruction::StatusSegmentsChanged)
                .context("withdraw pruned status segments")?;
        }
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
            Some(state.next_revision()?)
        } else {
            None
        };
        state.entries.insert(
            key,
            Entry {
                client,
                staged_by,
                target: item.target,
                tab_incarnation,
                priority: item.priority,
                text: item.text.into(),
                style: item.style,
                action,
                unavailable: self.unavailable.clone(),
            },
        );
        state.watch_targets();
        Ok(())
    }

    pub fn remove_ui(&self, id: &str) -> Result<bool> {
        validate(id, MAX_ID_BYTES).context("invalid UI contribution ID")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        let removed = state.entries.remove(&(owner, id.to_owned())).is_some();
        state.watch_targets();
        Ok(removed)
    }
}

impl Action {
    pub fn new(owner: Owner, client: ClientId, id: String, revision: u64) -> Self {
        Self {
            key: (owner, id),
            client,
            revision,
            menu_request: None,
        }
    }

    pub fn menu_request(&self) -> Option<ContextMenuRequestId> {
        self.menu_request
    }

    pub fn client(&self) -> ClientId {
        self.client
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn current(&self, state: &State) -> bool {
        if self.menu_request.is_some() {
            return self.menu_current(state);
        }
        state.viewers.contains_key(&self.client)
            && state.entries.get(&self.key).is_some_and(|entry| {
                entry.action == Some(self.revision)
                    && entry.visible(self.client, state.targets.read().get(&self.client))
            })
    }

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
            anyhow::ensure!(
                self.current(&state),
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
