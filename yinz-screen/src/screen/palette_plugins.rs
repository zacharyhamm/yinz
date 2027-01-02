use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use yinz_bus::command_palette::{Delivery, Instruction, Owner};
use yinz_bus::plugins::PluginInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_runtime::errors::prelude::*;
use yinz_types::command_palette::{self as wire, Command, Message, Reply, Scope, View};
use yinz_types::data::PaneId;
use yinz_types::input::layout::Run;
use yinz_types::internal_ids::{ClientId, PluginId};

use super::{CommandPaletteController, CommandPaletteState, Screen};
use crate::tab::Tab;
use crate::ui::command_palette::{
    no_matches, plain_text, Entry, EntryKind, Field, Form, FormAction, Outcome, PluginSection,
};

type ProviderKey = (Owner, String);

/// The provider and action behind **Switch session…**, which `OpenSessions` opens directly.
const SESSION_PROVIDER: &str = "sessions";
const SWITCH_SESSION: &str = "switch-session";
const SESSIONS_TITLE: &str = "Switch session";
/// A reason is one row of a palette 74 columns wide, so at most 72 columns of it show.
const SESSIONS_NOT_STARTED: &str =
    "The session plugin has not started. Is session-palette in load_plugins?";
const NO_SWITCH_SESSION: &str = "The session plugin has no Switch session action.";
const INVALID_REPLY: &str = "Action returned an invalid palette reply";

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

fn is_status_bar(tab: &Tab, plugin: PluginId) -> bool {
    tab.get_pane_with_id(PaneId::Plugin(plugin)).is_some_and(|pane| {
        matches!(pane.invoked_with(), Some(Run::Plugin(run)) if run.presentation().status_bar)
    })
}

impl Registry {
    pub(super) fn hold_status_bar_modes(&self, tab: &mut Tab, client: ClientId) {
        for (owner, _) in self.providers.keys() {
            if owner.client_id.is_none_or(|id| id == client) && is_status_bar(tab, owner.plugin_id)
            {
                tab.hold_palette_bar_mode(client, owner.plugin_id);
            }
        }
    }
}

pub(super) trait ProviderHost {
    fn senders(&self) -> &ThreadSenders;
    fn client_timezone(&self, client: ClientId) -> Option<String>;
    fn hidden_status_bar(&self, client: ClientId, plugin: PluginId) -> bool;
    fn redraw_tabs(&mut self);
}

impl ProviderHost for crate::screen::ScreenCore {
    fn senders(&self) -> &ThreadSenders {
        &self.bus.senders
    }

    fn client_timezone(&self, client: ClientId) -> Option<String> {
        self.client_timezones
            .get(&client)
            .and_then(|zone| zone.report().map(str::to_owned))
    }

    // Hidden UI panes remain unsuppressed in the plugin manifest. Check the actual
    // surface both when accepting discovery results and before dispatching Enter.
    fn hidden_status_bar(&self, client: ClientId, plugin: PluginId) -> bool {
        self.active_tab_ids
            .get(&client)
            .and_then(|id| self.tabs.get(id))
            .is_some_and(|tab| {
                is_status_bar(tab, plugin)
                    && (tab.fullscreen_covers_ui()
                        || !tab
                            .kitty_visible_pane_ids()
                            .contains(&PaneId::Plugin(plugin)))
            })
    }

    fn redraw_tabs(&mut self) {
        for tab in self.tabs.values_mut() {
            tab.set_should_clear_display_before_rendering();
            tab.set_force_render();
        }
    }
}

enum ProviderEffect {
    Unchanged,
    Render,
    Close(ClientId),
    Resume(ClientId),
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
    /// The query the provider answered last, unless it was asked for another one since.
    heard: Option<String>,
    /// The query whose last answer was an error.
    failed: Option<String>,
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

/// The action of a provider that the palette opens at.
#[derive(Clone)]
pub(super) struct LaunchTarget {
    provider: String,
    action: String,
    title: String,
}

impl LaunchTarget {
    fn sessions() -> Self {
        Self {
            provider: SESSION_PROVIDER.into(),
            action: SWITCH_SESSION.into(),
            title: SESSIONS_TITLE.into(),
        }
    }

    fn not_started(&self) -> String {
        if self.provider == SESSION_PROVIDER {
            return SESSIONS_NOT_STARTED.into();
        }
        format!(
            "No plugin provides {} actions. Has it started?",
            self.provider
        )
    }

    fn no_action(&self) -> String {
        if self.provider == SESSION_PROVIDER && self.action == SWITCH_SESSION {
            return NO_SWITCH_SESSION.into();
        }
        format!("{} has no action {} now.", self.provider, self.action)
    }
}

/// The palette is opening at an action of a plugin. One loading page shows until the provider's page
/// replaces it. Every pending request belongs to the launch.
struct Launch {
    target: LaunchTarget,
    /// The provider that was asked, or `None` while none is registered.
    provider: Option<ProviderKey>,
    /// Why the action's page did not open.
    failure: Option<String>,
}

#[derive(Default)]
pub(super) struct State {
    opening: u64,
    revision: u64,
    next_view: u64,
    results: BTreeMap<ProviderKey, Results>,
    views: BTreeMap<u64, Nested>,
    pending: Vec<Pending>,
    launch: Option<Launch>,
}

impl State {
    pub(super) fn end_launch(&mut self) {
        self.launch = None;
    }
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

/// What an empty list of a plugin says.
fn nothing_found(query: &str) -> String {
    if query.trim().is_empty() {
        "No actions".into()
    } else {
        no_matches(query)
    }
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

    /// Release the views after `view`, with their callbacks.
    fn discard_views_after(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client: ClientId,
        view: u64,
    ) {
        for (_, nested) in self.plugins.views.split_off(&(view + 1)) {
            self.release(
                senders,
                client,
                &nested.provider,
                &Reply::View {
                    view: nested.display,
                },
            );
        }
    }

    fn sections(&mut self, registry: &Registry) {
        if self.agents.owns_view(self.widget.view()) {
            return;
        }
        // A live source can replace its handles without changing any of the displayed cells.
        // Keep the table in place so the widget can reuse its wrapped rows in that case.
        let nested = self.plugins.views.get(&self.widget.view());
        if self.plugins.launch.is_some()
            || !matches!(nested.map(|view| &view.display), Some(View::Actions { .. }))
        {
            self.widget.set_table(vec![], Default::default());
        }
        if let Some(launch) = &self.plugins.launch {
            let status = launch.failure.clone();
            self.widget.set_sections(vec![PluginSection {
                title: launch.target.title.clone(),
                entries: vec![],
                semantic: false,
                status: Some(status.unwrap_or_else(|| "Loading…".into())),
            }]);
            return;
        }
        if let Some(nested) = nested {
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
                    // The view refreshes every second. An empty answer to this query stands
                    // until the next one.
                    status: actions.is_empty().then(|| {
                        let query = self.widget.query();
                        if nested.failed.as_deref() == Some(query) {
                            // The error itself is below the list.
                            "This list could not be loaded".into()
                        } else if self.widget.pending() && nested.answered.as_deref() != Some(query)
                        {
                            "Loading…".into()
                        } else {
                            nothing_found(query)
                        }
                    }),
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
        let searching = !self.widget.query().trim().is_empty();
        let mut sections: Vec<_> = self
            .plugins
            .results
            .iter()
            .filter_map(|(key, results)| {
                let provider = registry.providers.get(key)?;
                let status = results.status.clone().filter(|status| {
                    // A search says once, for the whole list, that it runs or found nothing.
                    let waits = matches!(status.as_str(), "Loading…" | "No actions");
                    !waits || (!searching && results.actions.is_empty())
                });
                Some((
                    provider.title.clone(),
                    key,
                    PluginSection {
                        title: provider.title.clone(),
                        entries: entries(key, &results.actions),
                        semantic: !provider.static_actions,
                        status,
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
        if source.is_some()
            && let Some(nested) = self.plugins.views.get_mut(&self.widget.view())
            && nested.heard.as_deref() != Some(self.widget.query())
        {
            nested.heard = None;
        }
        let message = if let Some(Execution { handle, values, .. }) = execution {
            Message::Execute {
                scope: scope.clone(),
                context,
                handle,
                values,
            }
        } else {
            // A launch looks for one action. Text typed meanwhile searches the page it opens.
            let query = if self.plugins.launch.is_some() {
                String::new()
            } else {
                self.widget.query().into()
            };
            Message::Discover {
                scope: scope.clone(),
                context,
                query,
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
        // Busy makes Escape stop an action instead of closing. A launch is still loading.
        let loading = !is_execution || self.plugins.launch.is_some();
        self.widget.set_busy(!loading);
        self.widget.set_pending(loading);
    }

    /// Show why the action's page did not open.
    fn fail_launch(&mut self, failure: String) {
        if let Some(launch) = &mut self.plugins.launch {
            launch.failure = Some(failure);
            self.widget.set_pending(false);
        }
    }
}

impl Registry {
    fn find(&self, client: ClientId, id: &str) -> Option<&ProviderKey> {
        self.providers
            .iter()
            .find(|(key, provider)| {
                provider.id == id
                    && key.0.client_id.is_none_or(|owner| owner == client)
                    && !provider.unavailable.load(Ordering::Acquire)
            })
            .map(|(key, _)| key)
    }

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
        // A shared provider outlives the client and still reports the requests it closed early.
        self.closed
            .retain(|(owner, origin, _), _| *origin != client || owner.client_id.is_none());
    }
}

impl CommandPaletteController {
    /// Number a new palette's opening, which scopes its requests.
    pub(super) fn open_plugin_palette(&mut self, client: ClientId) {
        self.palette_providers.next_opening += 1;
        if let Some(state) = self.command_palettes.get_mut(&client) {
            state.plugins.opening = self.palette_providers.next_opening;
        }
    }

    /// Show a loading page, and replace it with the session plugin's list.
    pub(super) fn launch_sessions(&mut self, host: &impl ProviderHost, client: ClientId) {
        self.launch(host, client, LaunchTarget::sessions());
    }

    /// An action by the ID that its provider gave it, or why nobody can run it.
    pub(super) fn plugin_action(
        &self,
        client: ClientId,
        provider: String,
        action: String,
    ) -> Result<LaunchTarget, String> {
        let title = format!("{provider} · {action}");
        let target = LaunchTarget {
            provider,
            action,
            title,
        };
        match self.palette_providers.find(client, &target.provider) {
            Some(_) => Ok(target),
            None => Err(target.not_started()),
        }
    }

    /// Show a loading page, and run the action once its provider answers.
    pub(super) fn launch(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        target: LaunchTarget,
    ) {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return;
        };
        state.cancel_requests(host.senders(), client);
        state.discard_views_after(host.senders(), client, 0);
        state.plugins.next_view += 1;
        state
            .widget
            .open_first_page(state.plugins.next_view, target.title.clone());
        state.plugins.launch = Some(Launch {
            target,
            provider: None,
            failure: None,
        });
        self.request_launch(host, client);
    }

    /// Ask the provider for its actions, or wait for it to register.
    fn request_launch(&mut self, host: &impl ProviderHost, client: ClientId) {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return;
        };
        let Some(target) = state.plugins.launch.as_ref().map(|it| it.target.clone()) else {
            return;
        };
        // Replies and timers of an earlier attempt carry an earlier revision.
        state.cancel_requests(host.senders(), client);
        let provider = self
            .palette_providers
            .find(client, &target.provider)
            .cloned();
        state.plugins.launch = Some(Launch {
            target,
            provider: provider.clone(),
            failure: None,
        });
        if let Some(provider) = provider {
            // Closing the palette tells the providers listed here.
            state.plugins.results.entry(provider.clone()).or_default();
            state.request(
                host.senders(),
                client,
                provider,
                host.client_timezone(client),
                None,
                None,
            );
        } else {
            state.widget.set_pending(true);
            let senders = host.senders().clone();
            let opening = state.plugins.opening;
            let revision = state.plugins.revision;
            crate::global_async_runtime::get_tokio_runtime().spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                senders
                    .send_to_screen(ScreenInstruction::CommandPalette(
                        Instruction::LaunchTimeout {
                            client,
                            opening,
                            revision,
                        },
                    ))
                    .context("timing out a palette launch")
                    .non_fatal();
            });
        }
        state.sections(&self.palette_providers);
    }

    /// Run the action that the palette opens at, from the actions that its provider just sent.
    fn execute_launch(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        provider: ProviderKey,
    ) {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return;
        };
        let Some(target) = state.plugins.launch.as_ref().map(|it| it.target.clone()) else {
            return;
        };
        let action = state.plugins.results.get(&provider).and_then(|results| {
            results
                .actions
                .iter()
                .find(|action| action.id == target.action)
                .map(|action| (action.handle.clone(), plain_text(&action.label)))
        });
        if let Some((handle, label)) = action {
            state.request(
                host.senders(),
                client,
                provider,
                host.client_timezone(client),
                Some(Execution {
                    handle,
                    values: None,
                    label,
                }),
                None,
            );
        } else {
            state.fail_launch(target.no_action());
        }
        state.sections(&self.palette_providers);
    }

    pub(super) fn refresh_plugin_palette(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        debounce: bool,
    ) {
        self.remove_unavailable_palette_providers(host);
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return;
        };
        // Typing must not cancel the opening list or ask other providers.
        if state.agents.owns_view(state.widget.view())
            || state.agents.pending()
            || state.plugins.launch.is_some()
        {
            return;
        }
        state.cancel_requests(host.senders(), client);
        // Discard forward history and its closures when returning to an earlier view.
        state.discard_views_after(host.senders(), client, state.widget.view());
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
                .retain(|key, _| self.palette_providers.providers.contains_key(key));
            for (key, provider) in &self.palette_providers.providers {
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
        state.sections(&self.palette_providers);
        if !dynamic {
            return;
        }
        let opening = state.plugins.opening;
        let revision = state.plugins.revision;
        if debounce {
            let senders = host.senders().clone();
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
            self.discover_plugin_palette(host, client, opening, revision);
        }
    }

    fn discover_plugin_palette(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        opening: u64,
        revision: u64,
    ) -> bool {
        let changed = self.remove_unavailable_palette_providers(host);
        let Some(state) = self.command_palettes.get_mut(&client) else {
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
                host.senders(),
                client,
                provider,
                host.client_timezone(client),
                None,
                source,
            );
        }
        changed
    }

    pub(super) fn plugin_palette_outcome(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        outcome: &Outcome,
    ) -> bool {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return false;
        };
        if *outcome == Outcome::Cancel {
            state.cancel_requests(host.senders(), client);
            state.schedule_source_refresh(host.senders(), client);
            state.sections(&self.palette_providers);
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
                    .map(|a| (nested.provider.clone(), a.handle.clone(), None, Some(a))),
                View::Form {
                    fields,
                    handle,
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
                        .map(|a| (provider.clone(), a.handle.clone(), None, Some(a)))
                })
        };
        let Some((provider, handle, values, action)) = activation else {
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
                .palette_providers
                .providers
                .get(&provider)
                .is_none_or(|p| p.unavailable.load(Ordering::Acquire))
        {
            return true;
        }
        if host.hidden_status_bar(client, provider.0.plugin_id) {
            state
                .widget
                .set_error("This status action is no longer available".into());
            return true;
        }
        let label = state.widget.action_label(id);
        state.cancel_requests(host.senders(), client);
        state.request(
            host.senders(),
            client,
            provider,
            host.client_timezone(client),
            Some(Execution {
                handle,
                values,
                label,
            }),
            None,
        );
        state.sections(&self.palette_providers);
        true
    }

    fn refresh_provider_view(
        &mut self,
        host: &impl ProviderHost,
        client: ClientId,
        scope: Scope,
    ) -> bool {
        if self.command_palettes.get(&client).is_some_and(|state| {
            state.plugins.opening == scope.opening
                && state.widget.view() == scope.view
                && state.plugins.revision == scope.revision
                && !state.widget.busy()
        }) {
            self.refresh_plugin_palette(host, client, false);
            return true;
        }
        false
    }

    fn resolve_provider_error(
        &mut self,
        client: ClientId,
        request: &Arc<AtomicBool>,
        error: &str,
    ) -> bool {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return false;
        };
        state.widget.resolve_execution_error(error, request);
        true
    }

    fn provider_timed_out(
        &mut self,
        host: &impl ProviderHost,
        owner: Owner,
        client: ClientId,
        scope: Scope,
    ) -> ProviderEffect {
        self.palette_reply(
            host,
            owner,
            client,
            scope,
            Err("Provider timed out after 10 seconds".into()),
            true,
        )
    }

    fn launch_timed_out(&mut self, client: ClientId, opening: u64, revision: u64) -> bool {
        let Some(state) = self.command_palettes.get_mut(&client).filter(|state| {
            state.plugins.launch.is_some()
                && state.plugins.opening == opening
                && state.plugins.revision == revision
        }) else {
            return false;
        };
        if let Some(launch) = &state.plugins.launch {
            let failure = launch.target.not_started();
            state.fail_launch(failure);
        }
        state.sections(&self.palette_providers);
        true
    }

    fn dispose_provider(
        &mut self,
        host: &impl ProviderHost,
        plugin_id: PluginId,
        generation: u64,
    ) -> bool {
        let keys: Vec<_> = self
            .palette_providers
            .providers
            .keys()
            .filter(|(owner, _)| owner.plugin_id == plugin_id && owner.generation == generation)
            .cloned()
            .collect();
        let mut changed = false;
        for key in keys {
            changed |= self.remove_palette_provider(host, &key);
        }
        self.palette_providers.closed.retain(|(owner, _, _), _| {
            owner.plugin_id != plugin_id || owner.generation != generation
        });
        changed
    }

    fn provider_command(
        &mut self,
        host: &mut impl ProviderHost,
        owner: Owner,
        client: ClientId,
        unavailable: Arc<AtomicBool>,
        command: Command,
    ) -> ProviderEffect {
        if unavailable.load(Ordering::Acquire) || owner.client_id.is_some_and(|id| id != client) {
            return ProviderEffect::Unchanged;
        }
        match command {
            Command::Suspend { scope, suspended } => {
                let Some(state) = self.command_palettes.get_mut(&client) else {
                    return ProviderEffect::Unchanged;
                };
                if !state
                    .plugins
                    .pending
                    .iter()
                    .any(|p| p.execution && p.provider.0 == owner && p.scope == scope)
                {
                    return ProviderEffect::Unchanged;
                }
                // Keep the server's saved mode until the palette actually closes.
                state.set_suspended(suspended);
                host.redraw_tabs();
                ProviderEffect::Render
            },
            Command::Register {
                id,
                title,
                registration,
                static_actions,
            } => {
                if self
                    .palette_providers
                    .providers
                    .iter()
                    .any(|((existing, _), provider)| *existing == owner && provider.id == id)
                {
                    return ProviderEffect::Unchanged;
                }
                let owning_client = owner.client_id;
                let registered = id.clone();
                self.palette_providers.providers.insert(
                    (owner, registration),
                    Provider {
                        id,
                        title,
                        static_actions,
                        unavailable,
                    },
                );
                let clients: Vec<_> = self
                    .command_palettes
                    .iter()
                    .filter(|(client, state)| {
                        owning_client.is_none_or(|owner| owner == **client)
                            && state.widget.is_root()
                            && !state.widget.busy()
                    })
                    .map(|(client, _)| *client)
                    .collect();
                // A launch that already gave its reason still opens for a slow plugin.
                let launches: Vec<_> = self
                    .command_palettes
                    .iter()
                    .filter(|(client, state)| {
                        owning_client.is_none_or(|owner| owner == **client)
                            && state
                                .plugins
                                .launch
                                .as_ref()
                                .is_some_and(|launch| launch.target.provider == registered)
                            && state.plugins.pending.is_empty()
                    })
                    .map(|(client, _)| *client)
                    .collect();
                let changed = !clients.is_empty() || !launches.is_empty();
                for client in clients {
                    self.refresh_plugin_palette(host, client, false);
                }
                for client in launches {
                    self.request_launch(host, client);
                }
                if changed {
                    ProviderEffect::Render
                } else {
                    ProviderEffect::Unchanged
                }
            },
            Command::Unregister { registration } => {
                if self.remove_palette_provider(host, &(owner, registration)) {
                    ProviderEffect::Render
                } else {
                    ProviderEffect::Unchanged
                }
            },
            Command::Reply { scope, result } => {
                self.palette_reply(host, owner, client, scope, result, false)
            },
            Command::Close { scope } => {
                if let Some(state) = self.command_palettes.get_mut(&client)
                    && let Some(index) = state
                        .plugins
                        .pending
                        .iter()
                        .position(|p| p.execution && p.provider.0 == owner && p.scope == scope)
                {
                    // The provider is still working, so the request is not cancelled.
                    let pending = state.plugins.pending.remove(index);
                    self.palette_providers
                        .closed
                        .insert((owner, client, scope), pending.label);
                    return ProviderEffect::Close(client);
                }
                ProviderEffect::Unchanged
            },
        }
    }

    pub(super) fn remove_unavailable_palette_providers(
        &mut self,
        host: &impl ProviderHost,
    ) -> bool {
        let keys: Vec<_> = self
            .palette_providers
            .providers
            .iter()
            .filter(|(_, provider)| provider.unavailable.load(Ordering::Acquire))
            .map(|(key, _)| key.clone())
            .collect();
        let mut changed = false;
        for key in keys {
            changed |= self.remove_palette_provider(host, &key);
        }
        changed
    }

    fn remove_palette_provider(&mut self, host: &impl ProviderHost, key: &ProviderKey) -> bool {
        let mut changed = false;
        self.palette_providers.providers.remove(key);
        self.palette_providers
            .closed
            .retain(|(owner, _, scope), _| *owner != key.0 || scope.registration != key.1);
        let mut restored = Vec::new();
        let mut relaunched = Vec::new();
        for (client, state) in &mut self.command_palettes {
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
                    host.senders(),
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
                state.cancel_requests(host.senders(), *client);
                state.set_suspended(false);
                host.senders()
                    .send_to_server(yinz_bus::ServerInstruction::SetCommandPaletteOpen(
                        *client, true,
                    ))
                    .context("restoring palette input")
                    .non_fatal();
                state.widget.reset_to_root();
                for (_, nested) in std::mem::take(&mut state.plugins.views) {
                    state.release(
                        host.senders(),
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
                        host.senders(),
                        &key.0,
                        *client,
                        Message::Cancel {
                            scope: p.scope.clone(),
                        },
                        None,
                    );
                    false
                });
                if let Some(launch) = &state.plugins.launch {
                    // Another provider's removal leaves the launch loading or failed as it was.
                    if launch.provider.as_ref() == Some(key) {
                        relaunched.push(*client);
                    }
                } else {
                    let busy =
                        state.agents.pending() || state.plugins.pending.iter().any(|p| p.execution);
                    state.widget.set_busy(busy);
                    if !busy {
                        // The page these keys were for never opens.
                        state.widget.clear_typed_ahead();
                    }
                    state.widget.set_pending(
                        state.plugins.pending.iter().any(|p| !p.execution)
                            || state
                                .plugins
                                .results
                                .values()
                                .any(|r| r.status.as_deref() == Some("Loading…")),
                    );
                }
            }
            state.sections(&self.palette_providers);
        }
        for client in restored {
            self.refresh_plugin_palette(host, client, false);
        }
        for client in relaunched {
            self.request_launch(host, client);
        }
        changed
    }

    fn palette_reply(
        &mut self,
        host: &impl ProviderHost,
        owner: Owner,
        client: ClientId,
        scope: Scope,
        mut result: Result<Reply, String>,
        timeout: bool,
    ) -> ProviderEffect {
        if !timeout
            && let Some(label) =
                self.palette_providers
                    .closed
                    .remove(&(owner.clone(), client, scope.clone()))
        {
            if let Ok(reply) = &result {
                deliver(
                    host.senders(),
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
                Ok(Reply::Return { notification, .. }) if !notification.is_empty() => notification,
                Ok(Reply::Actions { .. }) => format!("{label}: {INVALID_REPLY}"),
                Ok(_) => format!("Completed: {label}"),
                Err(error) => {
                    log::error!(
                        "[deno:{}] Palette callback failed: {error}",
                        owner.plugin_id
                    );
                    format!("{label}: {error}")
                },
            };
            host.senders()
                .send_to_screen(ScreenInstruction::Notify(
                    message,
                    Some(yinz_types::data::PaneId::Plugin(owner.plugin_id)),
                    None,
                    None,
                ))
                .context("notifying palette completion")
                .non_fatal();
            return ProviderEffect::Render;
        }
        let Some(state) = self.command_palettes.get_mut(&client) else {
            if let Ok(reply) = result {
                deliver(
                    host.senders(),
                    &owner,
                    client,
                    Message::Release {
                        handles: reply.handles(),
                    },
                    None,
                );
            }
            return ProviderEffect::Unchanged;
        };
        let Some(index) =
            state.plugins.pending.iter().position(|p| {
                p.provider.0 == owner && p.scope == scope && (!timeout || !p.execution)
            })
        else {
            if let Ok(reply) = result {
                state.release(host.senders(), client, &(owner, scope.registration), &reply);
            }
            return ProviderEffect::Unchanged;
        };
        let pending = state.plugins.pending.remove(index);
        pending.active.store(false, Ordering::Release);
        if timeout {
            deliver(
                host.senders(),
                &owner,
                client,
                Message::Cancel {
                    scope: scope.clone(),
                },
                None,
            );
        }
        if let Ok(Reply::Actions { actions }) = &mut result
            && !actions.is_empty()
            && host.hidden_status_bar(client, owner.plugin_id)
        {
            actions.clear();
        }
        if let Ok(reply) = &result
            && let Err(error) = reply.validate()
        {
            state.release(host.senders(), client, &pending.provider, reply);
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
                state.release(host.senders(), client, &pending.provider, reply);
                result = Err(error);
            }
        }
        let launching = state.plugins.launch.is_some();
        state.widget.set_busy(false);
        state
            .widget
            .set_pending(state.plugins.pending.iter().any(|p| !p.execution));
        if !pending.execution
            && state.widget.view() == scope.view
            && let Some(nested) = state.plugins.views.get_mut(&scope.view)
            && let Ok(reply @ Reply::Actions { .. }) = &result
        {
            let query = state.widget.query();
            let again = nested.heard.as_deref() == Some(query);
            nested.heard = Some(query.to_owned());
            if state.widget.outdated() && !again {
                // A provider can answer a new query from what it read before the action. It reads
                // again when it gets the same query again.
                state.release(host.senders(), client, &pending.provider, reply);
                self.refresh_plugin_palette(host, client, false);
                return ProviderEffect::Render;
            }
        }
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
            state.release(host.senders(), client, &pending.provider, reply);
            self.refresh_plugin_palette(host, client, false);
            return ProviderEffect::Render;
        }
        if pending.execution {
            // The loading page of a launch has no form for field values.
            if let Ok(reply) = &result
                && (matches!(reply, Reply::Actions { .. })
                    || (launching && matches!(reply, Reply::Fields { .. })))
            {
                state.release(host.senders(), client, &pending.provider, reply);
                result = Err(INVALID_REPLY.into());
            }
            let completed = format!("Completed: {}", pending.label);
            let mut notification = match &result {
                Ok(Reply::Complete { notification, .. }) => Some(notification.clone()),
                Ok(Reply::Close) => Some(completed.clone()),
                Err(error) => {
                    log::error!(
                        "[deno:{}] Palette callback failed: {error}",
                        owner.plugin_id
                    );
                    // The palette shows the failure itself, unless the plugin hid it.
                    state
                        .suspended
                        .then(|| format!("{}: {error}", pending.label))
                },
                _ => None,
            };
            let mut notice = None;
            if let Ok(Reply::Return {
                to,
                notification: text,
                view,
            }) = result
            {
                // A provider can only name the root or a view of its own.
                let known = to == 0
                    || state
                        .plugins
                        .views
                        .get(&to)
                        .is_some_and(|nested| nested.provider == pending.provider);
                let returned = known && state.widget.return_to(to);
                if returned {
                    state.discard_views_after(host.senders(), client, to);
                }
                let text = (!text.is_empty()).then_some(text);
                result = match view {
                    Some(view) => {
                        notice = text;
                        Ok(Reply::View { view })
                    },
                    None if returned => {
                        if let Some(text) = text {
                            state.widget.set_notice(text);
                        }
                        self.refresh_plugin_palette(host, client, false);
                        return ProviderEffect::Resume(client);
                    },
                    None => {
                        notification = Some(text.unwrap_or(completed));
                        Ok(Reply::Close)
                    },
                };
            }
            if let Some(message) = notification {
                host.senders()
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
                    return ProviderEffect::Close(client);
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
                            .palette_providers
                            .providers
                            .get(&pending.provider)
                            .is_some_and(|provider| provider.id == SESSION_PROVIDER)
                        && let std::collections::btree_map::Entry::Occupied(entry) =
                            state.plugins.views.entry(scope.view)
                        && is_confirmation(&entry.get().display)
                    {
                        let old = entry.remove();
                        state.widget.back();
                        state.release(
                            host.senders(),
                            client,
                            &pending.provider,
                            &Reply::View { view: old.display },
                        );
                    }
                    // The provider chose this page's rows without seeing text typed meanwhile.
                    let unanswered = launching && !state.widget.query().is_empty();
                    if launching {
                        state.plugins.end_launch();
                        state.widget.open_first_page(id, title.clone());
                    } else {
                        state.widget.push_view(id, title.clone());
                    }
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
                                    } => Field::input(label, initial_value, options.clone()),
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
                                    } => Field::choice_of(label, options, initial_value.as_deref()),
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
                                .map(|a| FormAction {
                                    id: a.handle.clone(),
                                    label: a.label.clone(),
                                    description: a.description.clone(),
                                })
                                .collect();
                            state.widget.open_form(form);
                        },
                        View::Text { text, .. } => state.widget.open_text(text.clone()),
                        View::Actions { initial_query, .. } => {
                            state.widget.insert_text(initial_query)
                        },
                    }
                    let answered = match &view {
                        View::Actions { actions, .. } if !actions.is_empty() && !unanswered => {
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
                            heard: None,
                            failed: None,
                        },
                    );
                    if let Some(notice) = notice {
                        state.widget.set_notice(notice);
                    }
                    self.refresh_plugin_palette(host, client, false);
                    return ProviderEffect::Resume(client);
                },
                Err(error) if launching => state.fail_launch(error),
                Err(error) => {
                    state
                        .widget
                        .set_execution_error(&pending.label, error, pending.active)
                },
                Ok(reply) => {
                    state.release(host.senders(), client, &pending.provider, &reply);
                    state.widget.set_error(INVALID_REPLY.into());
                },
            }
        } else {
            // A launch asks for the root's actions from its loading page.
            let from_root = scope.view == 0 || launching;
            match result {
                Ok(Reply::Actions { actions }) => {
                    for resolved in actions.iter().filter_map(|a| a.resolves.as_ref()) {
                        state
                            .widget
                            .resolve_error(&resolved.error, resolved.replacement.clone());
                    }
                    let old = if from_root {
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
                            host.senders(),
                            &owner,
                            client,
                            Message::Release {
                                handles: old.iter().map(|a| a.handle.clone()).collect(),
                            },
                            None,
                        );
                    }
                    if from_root {
                        state.plugins.results.insert(
                            pending.provider.clone(),
                            Results {
                                status: actions.is_empty().then(|| "No actions".into()),
                                actions,
                            },
                        );
                        if launching {
                            self.execute_launch(host, client, pending.provider);
                            return ProviderEffect::Render;
                        }
                    } else if let Some(Nested {
                        display:
                            View::Actions {
                                actions: current, ..
                            },
                        answered,
                        failed,
                        ..
                    }) = state.plugins.views.get_mut(&scope.view)
                    {
                        *failed = None;
                        *current = actions;
                        *answered = Some(state.widget.query().to_owned());
                        if current.iter().all(|action| action.status)
                            && state.widget.drop_stale_search()
                        {
                            state.widget.set_current();
                            self.refresh_plugin_palette(host, client, false);
                            return ProviderEffect::Render;
                        }
                        if state.widget.outdated() {
                            state.sections(&self.palette_providers);
                            state.widget.set_current();
                        }
                    }
                },
                result => {
                    if let Ok(reply) = &result {
                        state.release(host.senders(), client, &pending.provider, reply);
                    }
                    let error = result
                        .err()
                        .unwrap_or_else(|| "Provider returned an invalid palette reply".into());
                    if from_root {
                        if launching {
                            state.fail_launch(error.clone());
                        }
                        state
                            .plugins
                            .results
                            .entry(pending.provider)
                            .or_default()
                            .status = Some(error);
                    } else {
                        if let Some(nested) = state.plugins.views.get_mut(&scope.view) {
                            nested.failed = Some(state.widget.query().to_owned());
                        }
                        state.widget.set_error(error);
                    }
                },
            }
        }
        state.schedule_source_refresh(host.senders(), client);
        state.sections(&self.palette_providers);
        ProviderEffect::Resume(client)
    }
}

impl Screen {
    pub(crate) fn plugin_palette_instruction(&mut self, instruction: Instruction) -> bool {
        let effect = match instruction {
            Instruction::AgentLabelsTick { client, opening } => {
                return self.palette_agent_labels_tick(client, opening);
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
                return true;
            },
            Instruction::AgentReply {
                client,
                opening,
                step,
                reply,
            } => {
                self.agent_palette_reply(client, opening, step, reply);
                self.resume_palette_input(client);
                return true;
            },
            Instruction::PromptLibraryLoaded {
                client,
                opening,
                view,
                prompts,
            } => {
                self.prompt_library_loaded(client, opening, view, prompts);
                return true;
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
                return true;
            },
            Instruction::UsageReply {
                client,
                opening,
                view,
                usage,
            } => {
                self.palette
                    .palette_usage_reply(client, opening, view, usage);
                return true;
            },
            Instruction::HistoryTick {
                client,
                opening,
                view,
                generation,
            } => {
                self.palette_history_tick(client, opening, view, generation);
                return true;
            },
            Instruction::Refresh { client, scope } => {
                return self
                    .palette
                    .refresh_provider_view(&self.core, client, scope);
            },
            Instruction::ErrorResolved {
                client,
                request,
                error,
            } => {
                return self
                    .palette
                    .resolve_provider_error(client, &request, &error);
            },
            Instruction::Discover {
                client,
                opening,
                revision,
            } => {
                return self
                    .palette
                    .discover_plugin_palette(&self.core, client, opening, revision);
            },
            Instruction::LaunchTimeout {
                client,
                opening,
                revision,
            } => {
                return self.palette.launch_timed_out(client, opening, revision);
            },
            Instruction::Dispose {
                plugin_id,
                generation,
            } => {
                return self
                    .palette
                    .dispose_provider(&self.core, plugin_id, generation);
            },
            Instruction::Timeout {
                owner,
                client,
                scope,
            } => self
                .palette
                .provider_timed_out(&self.core, owner, client, scope),
            Instruction::Command {
                owner,
                client,
                unavailable,
                command,
            } => self
                .palette
                .provider_command(&mut self.core, owner, client, unavailable, command),
        };
        match effect {
            ProviderEffect::Unchanged => return false,
            ProviderEffect::Render => {},
            ProviderEffect::Close(client) => {
                self.close_command_palette(client);
            },
            ProviderEffect::Resume(client) => self.resume_palette_input(client),
        }
        true
    }

    /// Continue with the input that came before the rows or the page it was meant for.
    pub(super) fn resume_palette_input(&mut self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let enter = state.widget.take_waiting_enter();
        if enter != Outcome::None {
            self.handle_palette_outcome(client, enter);
        }
        while let Some(input) = self
            .palette
            .command_palettes
            .get_mut(&client)
            .and_then(|state| state.widget.next_typed_ahead())
        {
            self.apply_palette_input(client, |widget| widget.replay(input));
        }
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

#[cfg(test)]
impl CommandPaletteState {
    /// What the timer of a launch that waits for the session plugin sends.
    pub(in crate::screen) fn launch_timeout(&self, client: ClientId) -> Instruction {
        Instruction::LaunchTimeout {
            client,
            opening: self.plugins.opening,
            revision: self.plugins.revision,
        }
    }
}
