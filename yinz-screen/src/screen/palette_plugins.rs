use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use yinz_bus::command_palette::{Delivery, Instruction, Owner};
use yinz_bus::plugins::PluginInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::errors::prelude::*;
use yinz_types::command_palette::{self as wire, Command, Message, Reply, Scope, View};
use yinz_types::internal_ids::ClientId;

use super::{CommandPaletteState, Screen};
use crate::ui::command_palette::{
    plain_text, Entry, EntryKind, Field, FieldValue, Form, Outcome, PluginSection,
};

type ProviderKey = (Owner, String);

pub(crate) struct Provider {
    id: String,
    title: String,
    static_actions: bool,
    unavailable: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct Registry {
    providers: BTreeMap<ProviderKey, Provider>,
    next_opening: u64,
    closed: HashMap<(Owner, ClientId, Scope), String>,
}

#[derive(Default)]
struct Results {
    actions: Vec<wire::Action>,
    status: Option<String>,
}

struct Nested {
    provider: ProviderKey,
    display: View,
    /// The query the displayed actions answer.
    answered: Option<String>,
}

struct Execution {
    handle: String,
    values: Option<BTreeMap<String, String>>,
    label: String,
}

struct Pending {
    provider: ProviderKey,
    scope: Scope,
    active: Arc<AtomicBool>,
    execution: bool,
    label: String,
    /// The held row a discovery named in its viewport, as a palette entry ID.
    held: Option<String>,
}

#[derive(Default)]
pub(super) struct State {
    opening: u64,
    revision: u64,
    next_view: u64,
    results: BTreeMap<ProviderKey, Results>,
    views: BTreeMap<u64, Nested>,
    pending: Vec<Pending>,
}

fn entry_id(provider: &ProviderKey, id: &str) -> String {
    // Length-prefixed registration avoids ambiguity even when IDs contain punctuation.
    format!(
        "plugin:{}:{}:{}:{}",
        provider.0.generation,
        provider.1.len(),
        provider.1,
        id
    )
}

fn entries(provider: &ProviderKey, actions: &[wire::Action]) -> Vec<Entry> {
    actions
        .iter()
        .map(|action| Entry {
            id: entry_id(provider, &action.id),
            label: action.label.clone(),
            description: action.description.clone(),
            shortcut: String::new(),
            aliases: action.aliases.clone(),
            kind: EntryKind::Plugin,
        })
        .collect()
}

fn deliver(
    senders: &yinz_bus::thread_bus::ThreadSenders,
    owner: &Owner,
    client: ClientId,
    message: Message,
    active: Option<Arc<AtomicBool>>,
) {
    if matches!(&message, Message::Release { handles } if handles.is_empty()) {
        return;
    }
    senders
        .send_to_plugin(PluginInstruction::PluginPalette(Delivery {
            owner: owner.clone(),
            client,
            message,
            active,
        }))
        .context("delivering private palette message")
        .non_fatal();
}

fn is_confirmation(view: &View) -> bool {
    matches!(
        view,
        View::Form {
            confirmation: true,
            ..
        }
    )
}

impl CommandPaletteState {
    pub(super) fn cancel_requests(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
    ) {
        self.plugins.revision += 1;
        for pending in self.plugins.pending.drain(..) {
            pending.active.store(false, Ordering::Release);
            deliver(
                senders,
                &pending.provider.0,
                client,
                Message::Cancel {
                    scope: pending.scope,
                },
                None,
            );
        }
        // A query can be cancelled before its debounce has created any requests.
        for results in self.plugins.results.values_mut() {
            if results.status.as_deref() == Some("Loading…") {
                results.status = None;
            }
        }
        self.widget.set_busy(false);
        self.widget.set_pending(false);
    }

    fn release(
        &self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
        provider: &ProviderKey,
        reply: &Reply,
    ) {
        let handles = reply.handles();
        if !handles.is_empty() {
            deliver(
                senders,
                &provider.0,
                client,
                Message::Release { handles },
                None,
            );
        }
    }

    fn sections(&mut self, registry: &Registry) {
        if self.agents.owns_view(self.widget.view()) {
            return;
        }
        self.widget.set_table(vec![], Default::default());
        if let Some(nested) = self.plugins.views.get(&self.widget.view()) {
            if let View::Actions {
                title,
                actions,
                source,
                columns,
                ..
            } = &nested.display
            {
                self.widget.set_table(
                    columns.clone(),
                    actions
                        .iter()
                        .filter_map(|a| {
                            a.cells
                                .as_ref()
                                .map(|cells| (entry_id(&nested.provider, &a.id), cells.clone()))
                        })
                        .collect(),
                );
                let section = PluginSection {
                    title: title.clone(),
                    entries: entries(&nested.provider, actions),
                    semantic: source.is_some(),
                    status: if self.widget.pending() {
                        Some("Loading…".into())
                    } else {
                        actions.is_empty().then(|| "No actions".into())
                    },
                };
                if source.is_some() {
                    let status_ids: BTreeSet<_> = actions
                        .iter()
                        .filter(|action| action.status)
                        .map(|action| entry_id(&nested.provider, &action.id))
                        .collect();
                    self.widget
                        .set_source_section(section, status_ids, nested.answered.clone());
                } else {
                    self.widget.set_sections(vec![section]);
                }
            }
            return;
        }
        let mut sections: Vec<_> = self
            .plugins
            .results
            .iter()
            .filter_map(|(key, results)| {
                let provider = registry.providers.get(key)?;
                Some((
                    provider.title.clone(),
                    key,
                    PluginSection {
                        title: provider.title.clone(),
                        entries: entries(key, &results.actions),
                        semantic: !provider.static_actions,
                        status: results.status.clone(),
                    },
                ))
            })
            .collect();
        sections.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        self.widget.set_sections(
            sections
                .into_iter()
                .map(|(_, _, section)| section)
                .collect(),
        );
    }

    fn scope(&self, provider: &ProviderKey) -> Scope {
        Scope {
            registration: provider.1.clone(),
            opening: self.plugins.opening,
            view: self.widget.view(),
            revision: self.plugins.revision,
        }
    }

    fn schedule_source_refresh(
        &self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
    ) {
        if let Some(Nested {
            display: View::Actions {
                source: Some(_), ..
            },
            provider,
            ..
        }) = self.plugins.views.get(&self.widget.view())
        {
            let scope = self.scope(provider);
            let senders = senders.clone();
            crate::global_async_runtime::get_tokio_runtime().spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                senders
                    .send_to_screen(ScreenInstruction::CommandPalette(Instruction::Refresh {
                        client,
                        scope,
                    }))
                    .context("refreshing visible palette source")
                    .non_fatal();
            });
        }
    }

    fn request(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
        provider: ProviderKey,
        timezone: Option<String>,
        execution: Option<Execution>,
        source: Option<String>,
    ) {
        let scope = self.scope(&provider);
        let viewport = source.as_ref().and_then(|_| {
            let nested = self.plugins.views.get(&self.widget.view())?;
            let View::Actions { actions, .. } = &nested.display else {
                return None;
            };
            if nested.provider != provider {
                return None;
            }
            let local_id = |id: &str| {
                actions
                    .iter()
                    .find(|a| entry_id(&provider, &a.id) == id)
                    .map(|a| a.id.clone())
            };
            Some(wire::ActionViewport {
                visible_ids: self
                    .widget
                    .visible_entry_ids()
                    .into_iter()
                    .filter_map(local_id)
                    .collect(),
                selected_id: self.widget.held_id().and_then(local_id),
            })
        });
        let context = wire::Context {
            client_id: client.get(),
            pane_id: self.context.pane_id,
            tab_id: self.context.tab_id.get() as u64,
            current_project: self.context.current_project.clone(),
            timezone,
            viewport,
        };
        let active = Arc::new(AtomicBool::new(true));
        let label = execution
            .as_ref()
            .map(|execution| execution.label.clone())
            .unwrap_or_default();
        let is_execution = execution.is_some();
        let held = self.widget.held_id().map(str::to_owned);
        if is_execution {
            self.widget.clear_error();
        }
        let message = if let Some(Execution { handle, values, .. }) = execution {
            Message::Execute {
                scope: scope.clone(),
                context,
                handle,
                values,
            }
        } else {
            Message::Discover {
                scope: scope.clone(),
                context,
                query: self.widget.query().into(),
                source,
            }
        };
        deliver(senders, &provider.0, client, message, Some(active.clone()));
        if !is_execution {
            let senders = senders.clone();
            let owner = provider.0.clone();
            let scope = scope.clone();
            let active = active.clone();
            crate::global_async_runtime::get_tokio_runtime().spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if active.load(Ordering::Acquire) {
                    senders
                        .send_to_screen(ScreenInstruction::CommandPalette(Instruction::Timeout {
                            owner,
                            client,
                            scope,
                        }))
                        .context("timing out palette discovery")
                        .non_fatal();
                }
            });
        }
        self.plugins.pending.push(Pending {
            provider,
            scope,
            active,
            execution: is_execution,
            label,
            held,
        });
        self.widget.set_busy(is_execution);
        self.widget.set_pending(!is_execution);
    }
}

impl Registry {
    pub(super) fn disconnect(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
    ) {
        let owners: HashSet<_> = self
            .providers
            .keys()
            .map(|(owner, _)| owner.clone())
            .collect();
        for owner in owners {
            deliver(senders, &owner, client, Message::Disconnect, None);
        }
        self.closed.retain(|(_, origin, _), _| *origin != client);
    }
}

impl Screen {
    pub(super) fn open_plugin_palette(&mut self, client: ClientId) {
        self.palette.palette_providers.next_opening += 1;
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.plugins.opening = self.palette.palette_providers.next_opening;
        }
        self.refresh_plugin_palette(client, false);
    }

    pub(super) fn refresh_plugin_palette(&mut self, client: ClientId, debounce: bool) {
        self.remove_unavailable_palette_providers();
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if state.agents.owns_view(state.widget.view()) || state.agents.pending() {
            return;
        }
        state.cancel_requests(&self.core.bus.senders, client);
        // Discard forward history and its closures when returning to an earlier view.
        let discarded: Vec<_> = state
            .plugins
            .views
            .keys()
            .copied()
            .filter(|view| *view > state.widget.view())
            .collect();
        for view in discarded {
            if let Some(nested) = state.plugins.views.remove(&view) {
                state.release(
                    &self.core.bus.senders,
                    client,
                    &nested.provider,
                    &Reply::View {
                        view: nested.display,
                    },
                );
            }
        }
        let dynamic = if let Some(nested) = state.plugins.views.get(&state.widget.view()) {
            matches!(
                &nested.display,
                View::Actions {
                    source: Some(_),
                    ..
                }
            )
        } else if state.widget.is_root() {
            state
                .plugins
                .results
                .retain(|key, _| self.palette.palette_providers.providers.contains_key(key));
            for (key, provider) in &self.palette.palette_providers.providers {
                if key.0.client_id.is_none_or(|owner| owner == client)
                    && !provider.unavailable.load(Ordering::Acquire)
                {
                    state.plugins.results.entry(key.clone()).or_default().status =
                        Some("Loading…".into());
                }
            }
            !state.plugins.results.is_empty()
        } else {
            false
        };
        state.widget.set_pending(dynamic);
        state.sections(&self.palette.palette_providers);
        if !dynamic {
            return;
        }
        let opening = state.plugins.opening;
        let revision = state.plugins.revision;
        if debounce {
            let senders = self.core.bus.senders.clone();
            crate::global_async_runtime::get_tokio_runtime().spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                senders
                    .send_to_screen(ScreenInstruction::CommandPalette(Instruction::Discover {
                        client,
                        opening,
                        revision,
                    }))
                    .context("debouncing palette discovery")
                    .non_fatal();
            });
        } else {
            self.discover_plugin_palette(client, opening, revision);
        }
    }

    fn discover_plugin_palette(&mut self, client: ClientId, opening: u64, revision: u64) -> bool {
        let changed = self.remove_unavailable_palette_providers();
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return changed;
        };
        if state.plugins.opening != opening || state.plugins.revision != revision {
            return changed;
        }
        let requests = if let Some(Nested {
            provider,
            display:
                View::Actions {
                    source: Some(source),
                    ..
                },
            ..
        }) = state.plugins.views.get(&state.widget.view())
        {
            vec![(provider.clone(), Some(source.clone()))]
        } else if state.widget.is_root() {
            state
                .plugins
                .results
                .keys()
                .map(|key| (key.clone(), None))
                .collect()
        } else {
            vec![]
        };
        for (provider, source) in requests {
            state.request(
                &self.core.bus.senders,
                client,
                provider,
                self.core
                    .client_timezones
                    .get(&client)
                    .and_then(|zone| zone.report().map(str::to_owned)),
                None,
                source,
            );
        }
        changed
    }

    pub(super) fn plugin_palette_outcome(&mut self, client: ClientId, outcome: &Outcome) -> bool {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return false;
        };
        if *outcome == Outcome::Cancel {
            state.cancel_requests(&self.core.bus.senders, client);
            state.schedule_source_refresh(&self.core.bus.senders, client);
            state.sections(&self.palette.palette_providers);
            return true;
        }
        let (id, values) = match outcome {
            Outcome::Activate(id) => (id, None),
            Outcome::Submit { id, values } => (id, Some(values)),
            _ => return false,
        };
        let activation = if let Some(nested) = state.plugins.views.get(&state.widget.view()) {
            match &nested.display {
                View::Actions { actions, .. } => actions
                    .iter()
                    .find(|a| entry_id(&nested.provider, &a.id) == *id)
                    .map(|a| {
                        (
                            nested.provider.clone(),
                            a.handle.clone(),
                            None,
                            a.label.clone(),
                            Some(a),
                        )
                    }),
                View::Form {
                    fields,
                    handle,
                    title,
                    actions,
                    ..
                } => values.map(|values| {
                    let action = actions.iter().find(|a| a.handle == *id);
                    (
                        nested.provider.clone(),
                        action
                            .map(|a| a.handle.clone())
                            .unwrap_or_else(|| handle.clone()),
                        Some(
                            fields
                                .iter()
                                .zip(values)
                                .map(|(f, v)| (f.id().to_owned(), v.clone()))
                                .collect(),
                        ),
                        title.clone(),
                        action,
                    )
                }),
                _ => None,
            }
        } else {
            state
                .plugins
                .results
                .iter()
                .find_map(|(provider, results)| {
                    results
                        .actions
                        .iter()
                        .find(|a| entry_id(provider, &a.id) == *id)
                        .map(|a| {
                            (
                                provider.clone(),
                                a.handle.clone(),
                                None,
                                a.label.clone(),
                                Some(a),
                            )
                        })
                })
        };
        let Some((provider, handle, values, label, action)) = activation else {
            return state.widget.view() != 0;
        };
        if let Some(action) = action.filter(|action| action.status) {
            state
                .widget
                .set_error(plain_text(if action.description.trim().is_empty() {
                    &action.label
                } else {
                    &action.description
                }));
            return true;
        }
        if state.widget.busy()
            || self
                .palette
                .palette_providers
                .providers
                .get(&provider)
                .is_none_or(|p| p.unavailable.load(Ordering::Acquire))
        {
            return true;
        }
        state.cancel_requests(&self.core.bus.senders, client);
        state.request(
            &self.core.bus.senders,
            client,
            provider,
            self.core
                .client_timezones
                .get(&client)
                .and_then(|zone| zone.report().map(str::to_owned)),
            Some(Execution {
                handle,
                values,
                label: plain_text(&label),
            }),
            None,
        );
        state.sections(&self.palette.palette_providers);
        true
    }

    pub(crate) fn plugin_palette_instruction(&mut self, instruction: Instruction) -> bool {
        match instruction {
            Instruction::AgentLabelsTick { client, opening } => {
                self.palette_agent_labels_tick(client, opening)
            },
            Instruction::AgentLabels {
                client,
                opening,
                revision,
                labels,
            } => {
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.agents.apply_labels(opening, revision, labels);
                }
                true
            },
            Instruction::Refresh { client, scope } => {
                if self
                    .palette
                    .command_palettes
                    .get(&client)
                    .is_some_and(|state| {
                        state.plugins.opening == scope.opening
                            && state.widget.view() == scope.view
                            && state.plugins.revision == scope.revision
                            && !state.widget.busy()
                    })
                {
                    self.refresh_plugin_palette(client, false);
                    return true;
                }
                false
            },
            Instruction::ErrorResolved {
                client,
                request,
                error,
            } => {
                let state = self.palette.command_palettes.get_mut(&client);
                state.is_some_and(|state| {
                    state.widget.resolve_execution_error(&error, &request);
                    true
                })
            },
            Instruction::AgentReply {
                client,
                opening,
                step,
                reply,
            } => {
                self.agent_palette_reply(client, opening, step, reply);
                true
            },
            Instruction::PromptLibraryLoaded {
                client,
                opening,
                view,
                prompts,
            } => {
                self.prompt_library_loaded(client, opening, view, prompts);
                true
            },
            Instruction::PromptLibraryMatches {
                client,
                opening,
                view,
                generation,
                matches,
            } => {
                self.palette
                    .prompt_library_matches(client, opening, view, generation, matches);
                true
            },
            Instruction::UsageReply {
                client,
                opening,
                view,
                usage,
            } => {
                self.palette
                    .palette_usage_reply(client, opening, view, usage);
                true
            },
            Instruction::HistoryTick {
                client,
                opening,
                view,
                generation,
            } => {
                self.palette_history_tick(client, opening, view, generation);
                true
            },
            Instruction::Discover {
                client,
                opening,
                revision,
            } => self.discover_plugin_palette(client, opening, revision),
            Instruction::Timeout {
                owner,
                client,
                scope,
            } => self.palette_reply(
                owner,
                client,
                scope,
                Err("Provider timed out after 10 seconds".into()),
                true,
            ),
            Instruction::Dispose {
                plugin_id,
                generation,
            } => {
                let keys: Vec<_> = self
                    .palette
                    .palette_providers
                    .providers
                    .keys()
                    .filter(|(owner, _)| {
                        owner.plugin_id == plugin_id && owner.generation == generation
                    })
                    .cloned()
                    .collect();
                let mut changed = false;
                for key in keys {
                    changed |= self.remove_palette_provider(&key);
                }
                self.palette
                    .palette_providers
                    .closed
                    .retain(|(owner, _, _), _| {
                        owner.plugin_id != plugin_id || owner.generation != generation
                    });
                changed
            },
            Instruction::Command {
                owner,
                client,
                unavailable,
                command,
            } => {
                if unavailable.load(Ordering::Acquire)
                    || owner.client_id.is_some_and(|id| id != client)
                {
                    return false;
                }
                match command {
                    Command::Suspend { scope, suspended } => {
                        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
                            return false;
                        };
                        if !state
                            .plugins
                            .pending
                            .iter()
                            .any(|p| p.execution && p.provider.0 == owner && p.scope == scope)
                        {
                            return false;
                        }
                        // Keep the server's saved mode until the palette actually closes.
                        state.set_suspended(suspended);
                        for tab in self.core.tabs.values_mut() {
                            tab.set_should_clear_display_before_rendering();
                            tab.set_force_render();
                        }
                        true
                    },
                    Command::Register {
                        id,
                        title,
                        registration,
                        static_actions,
                    } => {
                        if self.palette.palette_providers.providers.iter().any(
                            |((existing, _), provider)| *existing == owner && provider.id == id,
                        ) {
                            return false;
                        }
                        let owning_client = owner.client_id;
                        self.palette.palette_providers.providers.insert(
                            (owner, registration),
                            Provider {
                                id,
                                title,
                                static_actions,
                                unavailable,
                            },
                        );
                        let clients: Vec<_> = self
                            .palette
                            .command_palettes
                            .iter()
                            .filter(|(client, state)| {
                                owning_client.is_none_or(|owner| owner == **client)
                                    && state.widget.is_root()
                                    && !state.widget.busy()
                            })
                            .map(|(client, _)| *client)
                            .collect();
                        let changed = !clients.is_empty();
                        for client in clients {
                            self.refresh_plugin_palette(client, false);
                        }
                        changed
                    },
                    Command::Unregister { registration } => {
                        self.remove_palette_provider(&(owner, registration))
                    },
                    Command::Reply { scope, result } => {
                        self.palette_reply(owner, client, scope, result, false)
                    },
                    Command::Close { scope } => {
                        if let Some(state) = self.palette.command_palettes.get_mut(&client)
                            && let Some(index) = state.plugins.pending.iter().position(|p| {
                                p.execution && p.provider.0 == owner && p.scope == scope
                            })
                        {
                            // The provider is still working, so the request is not cancelled.
                            let pending = state.plugins.pending.remove(index);
                            self.palette
                                .palette_providers
                                .closed
                                .insert((owner, client, scope), pending.label);
                            self.close_command_palette(client);
                            return true;
                        }
                        false
                    },
                }
            },
        }
    }

    pub(super) fn remove_unavailable_palette_providers(&mut self) -> bool {
        let keys: Vec<_> = self
            .palette
            .palette_providers
            .providers
            .iter()
            .filter(|(_, provider)| provider.unavailable.load(Ordering::Acquire))
            .map(|(key, _)| key.clone())
            .collect();
        let mut changed = false;
        for key in keys {
            changed |= self.remove_palette_provider(&key);
        }
        changed
    }

    fn remove_palette_provider(&mut self, key: &ProviderKey) -> bool {
        let mut changed = false;
        self.palette.palette_providers.providers.remove(key);
        self.palette
            .palette_providers
            .closed
            .retain(|(owner, _, scope), _| *owner != key.0 || scope.registration != key.1);
        let mut restored = Vec::new();
        for (client, state) in &mut self.palette.command_palettes {
            if !state.plugins.results.contains_key(key)
                && !state
                    .plugins
                    .views
                    .values()
                    .any(|view| view.provider == *key)
                && !state.plugins.pending.iter().any(|p| p.provider == *key)
            {
                continue;
            }
            changed = true;
            if let Some(results) = state.plugins.results.remove(key) {
                state.release(
                    &self.core.bus.senders,
                    *client,
                    key,
                    &Reply::Actions {
                        actions: results.actions,
                    },
                );
            }
            if state
                .plugins
                .views
                .values()
                .any(|view| view.provider == *key)
            {
                state.cancel_requests(&self.core.bus.senders, *client);
                state.set_suspended(false);
                self.core
                    .bus
                    .senders
                    .send_to_server(yinz_bus::ServerInstruction::SetCommandPaletteOpen(
                        *client, true,
                    ))
                    .context("restoring palette input")
                    .non_fatal();
                state.widget.reset_to_root();
                for (_, nested) in std::mem::take(&mut state.plugins.views) {
                    state.release(
                        &self.core.bus.senders,
                        *client,
                        &nested.provider,
                        &Reply::View {
                            view: nested.display,
                        },
                    );
                }
                state
                    .widget
                    .set_error("Palette provider was removed or reloaded".into());
                restored.push(*client);
            } else {
                state.plugins.pending.retain(|p| {
                    if p.provider != *key {
                        return true;
                    }
                    p.active.store(false, Ordering::Release);
                    deliver(
                        &self.core.bus.senders,
                        &key.0,
                        *client,
                        Message::Cancel {
                            scope: p.scope.clone(),
                        },
                        None,
                    );
                    false
                });
                state.widget.set_busy(
                    state.agents.pending() || state.plugins.pending.iter().any(|p| p.execution),
                );
                state.widget.set_pending(
                    state.plugins.pending.iter().any(|p| !p.execution)
                        || state
                            .plugins
                            .results
                            .values()
                            .any(|r| r.status.as_deref() == Some("Loading…")),
                );
            }
            state.sections(&self.palette.palette_providers);
        }
        for client in restored {
            self.refresh_plugin_palette(client, false);
        }
        changed
    }

    fn palette_reply(
        &mut self,
        owner: Owner,
        client: ClientId,
        scope: Scope,
        mut result: Result<Reply, String>,
        timeout: bool,
    ) -> bool {
        if !timeout
            && let Some(label) = self.palette.palette_providers.closed.remove(&(
                owner.clone(),
                client,
                scope.clone(),
            ))
        {
            if let Ok(reply) = &result {
                deliver(
                    &self.core.bus.senders,
                    &owner,
                    client,
                    Message::Release {
                        handles: reply.handles(),
                    },
                    None,
                );
                if let Err(error) = reply.validate() {
                    result = Err(error);
                }
            }
            let message = match result {
                Ok(Reply::Complete { notification, .. }) => notification,
                Ok(Reply::Actions { .. }) => {
                    format!("Could not {}: invalid palette reply", label.to_lowercase())
                },
                Ok(_) => format!("Completed: {label}"),
                Err(error) => {
                    log::error!(
                        "[deno:{}] Palette callback failed: {error}",
                        owner.plugin_id
                    );
                    format!("Could not {}: {error}", label.to_lowercase())
                },
            };
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::Notify(
                    message,
                    Some(yinz_types::data::PaneId::Plugin(owner.plugin_id)),
                    None,
                    None,
                ))
                .context("notifying palette completion")
                .non_fatal();
            return true;
        }
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            if let Ok(reply) = result {
                deliver(
                    &self.core.bus.senders,
                    &owner,
                    client,
                    Message::Release {
                        handles: reply.handles(),
                    },
                    None,
                );
            }
            return false;
        };
        let Some(index) =
            state.plugins.pending.iter().position(|p| {
                p.provider.0 == owner && p.scope == scope && (!timeout || !p.execution)
            })
        else {
            if let Ok(reply) = result {
                state.release(
                    &self.core.bus.senders,
                    client,
                    &(owner, scope.registration),
                    &reply,
                );
            }
            return false;
        };
        let pending = state.plugins.pending.remove(index);
        pending.active.store(false, Ordering::Release);
        if timeout {
            deliver(
                &self.core.bus.senders,
                &owner,
                client,
                Message::Cancel {
                    scope: scope.clone(),
                },
                None,
            );
        }
        if let Ok(reply) = &result
            && let Err(error) = reply.validate()
        {
            state.release(&self.core.bus.senders, client, &pending.provider, reply);
            result = Err(error);
        }
        if let Ok(reply) = &result
            && let Reply::Actions { actions } = reply
        {
            let columns = state
                .plugins
                .views
                .get(&scope.view)
                .and_then(|nested| {
                    if let View::Actions { columns, .. } = &nested.display {
                        Some(columns.as_slice())
                    } else {
                        None
                    }
                })
                .unwrap_or(&[]);
            if let Err(error) = wire::validate_table(columns, actions) {
                state.release(&self.core.bus.senders, client, &pending.provider, reply);
                result = Err(error);
            }
        }
        state.widget.set_busy(false);
        state
            .widget
            .set_pending(state.plugins.pending.iter().any(|p| !p.execution));
        if !pending.execution
            && state.widget.view() == scope.view
            && state.plugins.views.contains_key(&scope.view)
            && let Ok(reply @ Reply::Actions { actions }) = &result
            && let Some(held) = state.widget.held_id()
            && pending.held.as_deref() != Some(held)
            && !actions
                .iter()
                .any(|action| entry_id(&pending.provider, &action.id) == held)
        {
            // The provider chose these rows before the user moved to the row now highlighted.
            // Only a reply to a request that names that row can report that it is gone.
            state.release(&self.core.bus.senders, client, &pending.provider, reply);
            self.refresh_plugin_palette(client, false);
            return true;
        }
        if pending.execution {
            if let Ok(reply @ Reply::Actions { .. }) = &result {
                state.release(&self.core.bus.senders, client, &pending.provider, reply);
                result = Err("Action returned an invalid palette reply".into());
            }
            let notification = match &result {
                Ok(Reply::Complete { notification, .. }) => Some(notification.clone()),
                Ok(Reply::Close) => Some(format!("Completed: {}", pending.label)),
                Err(error) => {
                    log::error!(
                        "[deno:{}] Palette callback failed: {error}",
                        owner.plugin_id
                    );
                    Some(format!(
                        "Could not {}: {error}",
                        pending.label.to_lowercase()
                    ))
                },
                _ => None,
            };
            if let Some(message) = notification {
                self.core
                    .bus
                    .senders
                    .send_to_screen(ScreenInstruction::Notify(
                        message,
                        Some(yinz_types::data::PaneId::Plugin(owner.plugin_id)),
                        None,
                        None,
                    ))
                    .context("notifying palette completion")
                    .non_fatal();
            }
            if let Ok(Reply::Complete { view, .. }) = result {
                state.widget.clear_searches();
                result = Ok(view
                    .map(|view| Reply::View { view })
                    .unwrap_or(Reply::Close));
            }
            match result {
                Ok(Reply::Fields { values }) => {
                    if let Some(Nested {
                        display: View::Form { fields, .. },
                        ..
                    }) = state.plugins.views.get(&state.widget.view())
                    {
                        state.widget.update_form_values(
                            &fields
                                .iter()
                                .map(|f| values.get(f.id()).cloned().unwrap_or_default())
                                .collect::<Vec<_>>(),
                        );
                    }
                },
                Ok(Reply::Close) => {
                    self.close_command_palette(client);
                    return true;
                },
                Ok(Reply::View { view }) => {
                    state.plugins.next_view += 1;
                    let id = state.plugins.next_view;
                    let title = match &view {
                        View::Actions { title, .. }
                        | View::Form { title, .. }
                        | View::Text { title, .. } => title.clone(),
                    };
                    // A renewed session confirmation supersedes the armed prompt.
                    if is_confirmation(&view)
                        && self
                            .palette
                            .palette_providers
                            .providers
                            .get(&pending.provider)
                            .is_some_and(|provider| provider.id == "sessions")
                        && let std::collections::btree_map::Entry::Occupied(entry) =
                            state.plugins.views.entry(scope.view)
                        && is_confirmation(&entry.get().display)
                    {
                        let old = entry.remove();
                        state.widget.back();
                        state.release(
                            &self.core.bus.senders,
                            client,
                            &pending.provider,
                            &Reply::View { view: old.display },
                        );
                    }
                    state.widget.push_view(id, title.clone());
                    state.widget.set_description(match &view {
                        View::Actions { description, .. } | View::Form { description, .. } => {
                            description.clone()
                        },
                        View::Text { .. } => String::new(),
                    });
                    match &view {
                        View::Form {
                            fields,
                            submit_label,
                            handle,
                            actions,
                            confirmation,
                            ..
                        } => {
                            let fields = fields
                                .iter()
                                .map(|field| match field {
                                    wire::Field::Input {
                                        label,
                                        initial_value,
                                        options,
                                        ..
                                    } => {
                                        let mut field = Field::text(label, initial_value);
                                        field.input_options = Some(options.clone());
                                        field
                                    },
                                    wire::Field::Directory {
                                        label,
                                        initial_value,
                                        ..
                                    }
                                    | wire::Field::Text {
                                        label,
                                        initial_value,
                                        ..
                                    } => Field::text(label, initial_value),
                                    wire::Field::Choice {
                                        label,
                                        options,
                                        initial_value,
                                        ..
                                    } => Field {
                                        input_options: None,
                                        capturing: false,
                                        label: label.clone(),
                                        value: FieldValue::Choice {
                                            options: options.clone(),
                                            selected: initial_value
                                                .as_ref()
                                                .and_then(|v| options.iter().position(|o| o == v))
                                                .unwrap_or(0),
                                        },
                                    },
                                })
                                .collect();
                            let mut form = Form::new(
                                handle.clone(),
                                title,
                                fields,
                                submit_label,
                                *confirmation,
                            );
                            form.actions = actions
                                .iter()
                                .map(|a| (a.handle.clone(), a.label.clone()))
                                .collect();
                            if *confirmation {
                                state.widget.set_metadata(Some(form.title.clone()));
                            }
                            state.widget.open_form(form);
                        },
                        View::Text { text, .. } => state.widget.open_text(text.clone()),
                        View::Actions { initial_query, .. } => {
                            state.widget.insert_text(initial_query)
                        },
                    }
                    let answered = match &view {
                        View::Actions { actions, .. } if !actions.is_empty() => {
                            Some(state.widget.query().to_owned())
                        },
                        _ => None,
                    };
                    state.plugins.views.insert(
                        id,
                        Nested {
                            provider: pending.provider,
                            display: view,
                            answered,
                        },
                    );
                    self.refresh_plugin_palette(client, false);
                    return true;
                },
                Err(error) => state.widget.set_execution_error(error, pending.active),
                Ok(reply) => {
                    state.release(&self.core.bus.senders, client, &pending.provider, &reply);
                    state
                        .widget
                        .set_error("Action returned an invalid palette reply".into());
                },
            }
        } else {
            match result {
                Ok(Reply::Actions { actions }) => {
                    for resolved in actions.iter().filter_map(|a| a.resolves.as_ref()) {
                        state
                            .widget
                            .resolve_error(&resolved.error, resolved.replacement.clone());
                    }
                    let old = if scope.view == 0 {
                        state
                            .plugins
                            .results
                            .get(&pending.provider)
                            .map(|r| &r.actions)
                    } else {
                        state.plugins.views.get(&scope.view).and_then(|nested| {
                            match &nested.display {
                                View::Actions { actions, .. } => Some(actions),
                                _ => None,
                            }
                        })
                    };
                    if let Some(old) = old {
                        deliver(
                            &self.core.bus.senders,
                            &owner,
                            client,
                            Message::Release {
                                handles: old.iter().map(|a| a.handle.clone()).collect(),
                            },
                            None,
                        );
                    }
                    if scope.view == 0 {
                        state.plugins.results.insert(
                            pending.provider,
                            Results {
                                status: actions.is_empty().then(|| "No actions".into()),
                                actions,
                            },
                        );
                    } else if let Some(Nested {
                        display:
                            View::Actions {
                                actions: current, ..
                            },
                        answered,
                        ..
                    }) = state.plugins.views.get_mut(&scope.view)
                    {
                        *current = actions;
                        *answered = Some(state.widget.query().to_owned());
                    }
                },
                result => {
                    if let Ok(reply) = &result {
                        state.release(&self.core.bus.senders, client, &pending.provider, reply);
                    }
                    let error = result
                        .err()
                        .unwrap_or_else(|| "Provider returned an invalid palette reply".into());
                    if scope.view == 0 {
                        state
                            .plugins
                            .results
                            .entry(pending.provider)
                            .or_default()
                            .status = Some(error);
                    } else {
                        state.widget.set_error(error);
                    }
                },
            }
        }
        state.schedule_source_refresh(&self.core.bus.senders, client);
        state.sections(&self.palette.palette_providers);
        true
    }
}

impl CommandPaletteState {
    pub(super) fn dismiss_plugin_palette(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
    ) {
        self.cancel_requests(senders, client);
        let owners: HashSet<_> = self
            .plugins
            .results
            .keys()
            .map(|key| key.0.clone())
            .chain(
                self.plugins
                    .views
                    .values()
                    .map(|view| view.provider.0.clone()),
            )
            .collect();
        for owner in owners {
            deliver(
                senders,
                &owner,
                client,
                Message::Dismiss {
                    opening: self.plugins.opening,
                },
                None,
            );
        }
    }
}
