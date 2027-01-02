//! Which keys Yinz takes from a client whose window runs an app with a pane in the session.
//!
//! The window gives its app every other key itself. It must not do so by what it knew before the
//! user left the app, so it asks for an answer after such input and waits. The answer comes once
//! the screen, the plugins that got the input and the server are done with it.
use super::{Screen, ScreenInstruction};
use crate::{panes::PaneId, plugins::PluginId, ClientId, ServerInstruction};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::oneshot;
use yinz_bus::{plugins::PluginInstruction, route::NotificationEnd, screen::AppKeysStep};
use yinz_runtime::errors::prelude::*;
use yinz_terminal::output::{AppKeysReport, NativeRenderState};
use yinz_types::structured_render::{AppKeys, AppKeysRequest, KeySet, OtherKeys};

/// How long the plugins may take for a click or a key before the window goes on without them.
const PLUGIN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct AppKeysController(HashMap<ClientId, ClientKeys>);

#[derive(Default)]
struct ClientKeys {
    /// What the server takes. None while it gives all keys to another session.
    keys: Option<Arc<KeySet>>,
    handled: u64,
    quoted: u64,
    /// The requests without an answer, oldest first.
    asked: VecDeque<Asked>,
}

struct Asked {
    number: u64,
    quoted: bool,
    /// The plugins are done with the input before it.
    settled: bool,
}

impl AppKeysController {
    pub(super) fn forget(&mut self, client: ClientId) {
        self.0.remove(&client);
    }
}

impl Screen {
    pub(super) fn app_keys_step(&mut self, client: ClientId, step: AppKeysStep) -> Result<()> {
        // The keys come before the client is known to render natively, so that its first frame has
        // them.
        if !self.core.client_sizes.contains_key(&client)
            && !self.connected_clients_contains(&client)
        {
            return Ok(());
        }
        let state = self.app_keys.0.entry(client).or_default();
        match step {
            AppKeysStep::Keys(keys) => {
                if state.keys.as_deref() != keys.as_ref() {
                    state.keys = keys.map(Arc::new);
                    self.report_app_keys(client);
                }
            },
            AppKeysStep::Asked {
                number,
                request,
                quoted,
            } => {
                let plugins = self.plugins_with_input_from(client);
                let state = self.app_keys.0.entry(client).or_default();
                state.asked.push_back(Asked {
                    number,
                    quoted,
                    settled: plugins.is_empty(),
                });
                if request == AppKeysRequest::Interrupt && self.close_context_menu(client) {
                    self.render().context("close a menu for an app's key")?;
                }
                if plugins.is_empty() {
                    self.pass_settled_requests(client)?;
                } else {
                    self.wait_for_plugins(client, number, plugins);
                }
            },
            AppKeysStep::Settled(number) => {
                let asked = state.asked.iter_mut();
                asked
                    .filter(|asked| asked.number == number)
                    .for_each(|asked| asked.settled = true);
                self.pass_settled_requests(client)?;
            },
            AppKeysStep::Handled(number) => {
                while let Some(asked) = state.asked.pop_front_if(|asked| asked.number <= number) {
                    if asked.quoted {
                        state.quoted = asked.number;
                    }
                }
                state.handled = state.handled.max(number);
                self.report_app_keys(client);
            },
        }
        Ok(())
    }

    /// The server has to do what the screen asked it for before the window goes on. An answer also
    /// stands for all earlier ones, so it waits for their plugins too.
    fn pass_settled_requests(&self, client: ClientId) -> Result<()> {
        let asked = self.app_keys.0.get(&client).map(|state| state.asked.iter());
        let settled = asked
            .into_iter()
            .flatten()
            .take_while(|asked| asked.settled)
            .last();
        if let Some(asked) = settled {
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::AppKeysHandled(client, asked.number))
                .context("pass on the request of an app's window")?;
        }
        Ok(())
    }

    /// The plugins that got input from this client and can still act on it.
    fn plugins_with_input_from(&self, client: ClientId) -> Vec<PluginId> {
        // One that intercepts keys needs no pane.
        let intercepts = self.core.navigation_intercepts.get(&client).copied();
        let tabs = self.core.tabs.values();
        intercepts
            .into_iter()
            .chain(tabs.flat_map(|tab| tab.take_plugins_with_input_from(client)))
            .collect()
    }

    fn wait_for_plugins(&self, client: ClientId, number: u64, plugins: Vec<PluginId>) {
        let senders = self.core.bus.senders.clone();
        // Without a plugin thread the answers are dropped, which counts as done.
        let done: Vec<_> = plugins
            .into_iter()
            .map(|plugin| {
                let (sender, done) = oneshot::channel();
                let barrier = PluginInstruction::InputBarrier(plugin, NotificationEnd::new(sender));
                senders
                    .send_to_plugin(barrier)
                    .context("wait for a plugin to handle input")
                    .non_fatal();
                done
            })
            .collect();
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            let all = async {
                for plugin in done {
                    let _ = plugin.await;
                }
            };
            if tokio::time::timeout(PLUGIN_TIMEOUT, all).await.is_err() {
                log::warn!("a plugin takes long for the input of client {client}");
            }
            senders
                .send_to_screen(ScreenInstruction::AppKeys(
                    client,
                    AppKeysStep::Settled(number),
                ))
                .context("report that plugins handled input")
                .non_fatal();
        });
    }

    /// Ask for a pass if the client's frames say anything about its keys.
    fn report_app_keys(&mut self, client: ClientId) {
        let state = self.core.native_render_clients.get(&client);
        if state.is_some_and(|state| state.owes_app_keys(&self.app_keys_report(client, state))) {
            self.request_render_pass();
        }
    }

    /// What the client's next frame has to say about its keys.
    pub(super) fn app_keys_report(
        &self,
        client: ClientId,
        state: &NativeRenderState,
    ) -> AppKeysReport {
        if !state.takes_app_keys() || self.core.watcher_clients.contains_key(&client) {
            return AppKeysReport::default();
        }
        let known = self.app_keys.0.get(&client);
        let mut rest = AppKeys {
            handled: known.map_or(0, |known| known.handled),
            quoted: known.map_or(0, |known| known.quoted),
            ..AppKeys::default()
        };
        if !self.app_panes.may_show_app_of(client) {
            return AppKeysReport { keys: None, rest };
        }
        let keys = known.and_then(|known| known.keys.clone());
        let keys = if self.palette.palette_owns_input(client) {
            // It takes typed text too.
            Some(Arc::new(KeySet {
                others: if self.palette.typing_searches(client) {
                    OtherKeys::Text
                } else {
                    OtherKeys::Yinz
                },
                text: true,
                ..KeySet::default()
            }))
        } else if self.core.navigation_intercepts.contains_key(&client) {
            // The plugin gets only what is not bound, and no text.
            keys.map(|keys| {
                Arc::new(KeySet {
                    others: OtherKeys::Yinz,
                    ..(*keys).clone()
                })
            })
        } else {
            keys
        };
        let focused = self.active_pane_id(client);
        let app = focused
            .and_then(|pane| self.get_active_tab(client).ok()?.get_terminal(pane)?.app())
            .map(|app| app.app());
        // Only a window that asked about the app may learn its ID. Until then it has to wait.
        rest.focus = app.filter(|app| self.app_panes.is_known_to(*app, client));
        let asks_first = app.is_some() && !self.app_panes.questions.contains_key(&client);
        // Another session may still get the keys, or the mode is about to change with the focus.
        let changing = app.is_some()
            && (keys.is_none() || self.core.pending_scroll_modes.contains_key(&client));
        rest.unsettled = asks_first || changing;
        rest.plugin = matches!(focused, Some(PaneId::Plugin(_)));
        rest.menu = self.menus.keys_of_context_menu(client);
        rest.hover = self.core.focus_follows_mouse;
        AppKeysReport { keys, rest }
    }
}
