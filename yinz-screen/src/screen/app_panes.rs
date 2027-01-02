//! Panes that show the apps of a client.
//!
//! A window runs the app on its own computer and asks for a pane to draw it in. The session knows
//! the app's ID and the name of its program, and has a placeholder without a process for it. Only
//! the windows that asked about an app learn which pane it has.

use super::thread_main::PendingEvents;
use super::{Screen, ScreenInstruction};
use crate::panes::PaneId;
use crate::pty::{ClientTabIndexOrPaneId, PtyInstruction};
use crate::ClientId;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use yinz_bus::screen::NewPaneRequest;
use yinz_runtime::errors::prelude::*;
use yinz_terminal::output::AppTerminals;
use yinz_types::app_pane::{AppPane, AppPaneId, AppPaneRequest, MAX_APPS};
use yinz_types::data::NewPanePlacement;
use yinz_types::internal_ids::TerminalId;
use yinz_types::render_negotiation::APP_PANES;

/// Where the pane of an app is on its way.
enum Place {
    /// The pty thread has yet to name its terminal. `closed` if the app ended meanwhile.
    Reserving {
        app: AppPane,
        client: ClientId,
        closed: bool,
    },
    /// No tab has taken the pane yet.
    Placing { app: AppPane, terminal: TerminalId },
    /// It has been in a tab. It can be between two tabs for a while.
    Placed(TerminalId),
}

#[derive(Default)]
pub(super) struct Question {
    number: u64,
    apps: BTreeSet<AppPaneId>,
}

#[derive(Default)]
pub(super) struct AppPaneController {
    places: BTreeMap<AppPaneId, Place>,
    pub(super) questions: HashMap<ClientId, Question>,
}

impl AppPaneController {
    /// Whether an app of this client has a pane, or can have one before the client says which apps
    /// it runs.
    pub(super) fn may_show_app_of(&self, client: ClientId) -> bool {
        match self.questions.get(&client) {
            Some(question) => question
                .apps
                .iter()
                .any(|app| self.places.contains_key(app)),
            None => !self.places.is_empty(),
        }
    }

    /// Whether this client asked about the app.
    pub(super) fn is_known_to(&self, app: AppPaneId, client: ClientId) -> bool {
        let question = self.questions.get(&client);
        question.is_some_and(|question| question.apps.contains(&app))
    }

    /// The answer to `question`. An app whose pane is still on its way is left out, so that it
    /// does not look like one without a pane.
    fn answer(&self, question: &Question) -> AppTerminals {
        let terminals = question.apps.iter().filter_map(|app| {
            let terminal = match self.places.get(app) {
                Some(Place::Placed(terminal)) => Some(*terminal),
                Some(Place::Reserving { .. } | Place::Placing { .. }) => return None,
                None => None,
            };
            Some((*app, terminal))
        });
        AppTerminals {
            question: question.number,
            terminals: terminals.collect(),
        }
    }
}

impl Screen {
    pub(super) fn app_pane_request(
        &mut self,
        client: ClientId,
        request: AppPaneRequest,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        // A read-only viewer cannot open or close anything, and only a window that agreed to the
        // answers can read them.
        let accepted = !self.core.watcher_clients.contains_key(&client)
            && self
                .core
                .native_render_clients
                .get(&client)
                .is_some_and(|state| state.agreement.features & APP_PANES != 0);
        if !accepted {
            log::warn!("ignored a request for an app's pane from client {client}");
            return Ok(());
        }
        match request {
            AppPaneRequest::Open(app) => {
                let id = app.app();
                let question = self.app_panes.questions.entry(client).or_default();
                if question.apps.len() >= MAX_APPS && !question.apps.contains(&id) {
                    log::warn!("client {client} has too many apps for another pane");
                    return Ok(());
                }
                question.apps.insert(id);
                if self.app_panes.places.contains_key(&id) {
                    return Ok(());
                }
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ReserveAppPane(id))
                    .context("ask for the terminal of an app's pane")?;
                let place = Place::Reserving {
                    app,
                    client,
                    closed: false,
                };
                self.app_panes.places.insert(id, place);
            },
            AppPaneRequest::Find { question, apps } => {
                let question = Question {
                    number: question,
                    apps: apps.into_iter().take(MAX_APPS).collect(),
                };
                self.app_panes.questions.insert(client, question);
            },
            AppPaneRequest::Close(app) => match self.app_panes.places.get_mut(&app) {
                Some(Place::Reserving { closed, .. }) => *closed = true,
                Some(Place::Placing { terminal, .. } | Place::Placed(terminal)) => {
                    let pane = PaneId::Terminal(*terminal);
                    self.close_pane_without_exit_hook(pane, None, None, None, pending)
                        .context("close the pane of an app that ended")?;
                },
                None => {},
            },
        }
        Ok(())
    }

    /// The pty thread has a terminal for the app's pane, or could not get one.
    pub(super) fn app_pane_reserved(
        &mut self,
        id: AppPaneId,
        terminal: Option<TerminalId>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        let reserved = self.app_panes.places.remove(&id);
        let Some(terminal) = terminal else {
            return Ok(());
        };
        let pane_id = PaneId::Terminal(terminal);
        let Some(Place::Reserving {
            app,
            client,
            closed: false,
        }) = reserved
        else {
            self.forget_unplaced_pane(pane_id, format!("{id} ended before it had a pane"));
            return Ok(());
        };
        let title = app.program().to_owned();
        self.app_panes
            .places
            .insert(id, Place::Placing { app, terminal });
        self.place_new_pane(
            NewPaneRequest {
                pane_id,
                initial_pane_title: Some(title),
                hold_for_command: None,
                invoked_with: None,
                new_pane_placement: NewPanePlacement::default(),
                start_suppressed: false,
                client_or_tab_index: ClientTabIndexOrPaneId::ClientId(client),
                completion_tx: None,
                set_blocking: false,
            },
            pending,
        )
        .context("place the pane of an app")
    }

    pub(super) fn forget_app_panes_of(&mut self, client: ClientId) {
        self.app_panes.questions.remove(&client);
    }

    /// Follow the panes of apps into and out of tabs, and tell the windows that asked. Runs after
    /// every instruction that can move, open or close a pane.
    pub(super) fn reconcile_app_panes(&mut self) {
        let unused = self.app_panes.places.is_empty() && self.app_panes.questions.is_empty();
        // A session that is on its way to another server knows only some of its panes.
        if unused || self.migration_blocks_normal_work() {
            return;
        }
        let mut placed = false;
        for place in self.app_panes.places.values_mut() {
            let Place::Placing { app, terminal } = place else {
                continue;
            };
            let pane = self
                .core
                .tabs
                .values_mut()
                .find_map(|tab| tab.get_terminal_mut(PaneId::Terminal(*terminal)));
            if let Some(pane) = pane {
                pane.set_app(app.clone());
                placed = true;
            }
        }
        // The panes say themselves which apps they show. Those of a session that came from
        // another server are found here too.
        let found: BTreeMap<AppPaneId, TerminalId> = self
            .core
            .tabs
            .values()
            .flat_map(|tab| {
                tab.get_all_pane_ids()
                    .into_iter()
                    .filter_map(|id| match id {
                        PaneId::Terminal(terminal) => {
                            Some((tab.get_terminal(id)?.app()?.app(), terminal))
                        },
                        PaneId::Plugin(_) => None,
                    })
            })
            .collect();
        let between_tabs = self.has_pending_tabs();
        let destroyed = &self.core.destroyed_panes;
        self.app_panes.places.retain(|app, place| {
            found.contains_key(app)
                || match place {
                    Place::Reserving { .. } => true,
                    Place::Placing { terminal, .. } => {
                        !destroyed.contains(&PaneId::Terminal(*terminal))
                    },
                    Place::Placed(terminal) => {
                        between_tabs && !destroyed.contains(&PaneId::Terminal(*terminal))
                    },
                }
        });
        for (app, terminal) in found {
            self.app_panes.places.insert(app, Place::Placed(terminal));
        }
        let mut owed = false;
        for (client, question) in &self.app_panes.questions {
            if let Some(state) = self.core.native_render_clients.get_mut(client) {
                let answer = self.app_panes.answer(question);
                if state.app_panes() != Some(&answer) {
                    state.set_app_panes(answer);
                    owed = true;
                }
            }
        }
        if owed || placed {
            self.request_render_pass();
        }
        self.end_passthrough_into_apps();
    }

    /// The focus of a client can go from a nested session to an app in more ways than those that
    /// report it. The window gets no keys for the app until the server hears of it.
    fn end_passthrough_into_apps(&mut self) {
        let clients = self.nested.passthrough_panes.iter();
        let left: Vec<_> = clients
            .filter_map(|(&client, &guest)| {
                let (pane, _) = self.focused_app(client)?;
                Some((client, guest, pane))
            })
            .collect();
        for (client, guest, pane) in left {
            self.report_key_passthrough_state(client, guest, pane);
        }
    }

    /// The app whose pane has the focus of this client, and that pane.
    pub(super) fn focused_app(&self, client: ClientId) -> Option<(PaneId, AppPaneId)> {
        let pane = self.active_pane_id(client)?;
        let app = self
            .get_active_tab(client)
            .ok()?
            .get_terminal(pane)?
            .app()?;
        Some((pane, app.app()))
    }

    /// The pane of an app cannot move to another session: the window that runs the app would not
    /// find it there.
    pub(super) fn refuse_app_panes(
        &self,
        panes: impl IntoIterator<Item = PaneId>,
    ) -> Result<(), String> {
        for id in panes {
            let app = self
                .tab_containing_pane(id)
                .and_then(|tab| tab.get_terminal(id)?.app());
            if let Some(app) = app {
                return Err(format!(
                    "{} is an app on a client's computer, and its pane cannot move to another session",
                    app.program()
                ));
            }
        }
        Ok(())
    }
}

/// Whether the instruction can change which tab has which pane. Output cannot, and comes often.
pub(super) fn can_move_panes(event: &ScreenInstruction) -> bool {
    !matches!(
        event,
        ScreenInstruction::PtyBytes(..)
            | ScreenInstruction::PluginBytes(..)
            | ScreenInstruction::Render
            | ScreenInstruction::RenderToClients
            | ScreenInstruction::RenderWriterReady
            | ScreenInstruction::RenderFrameAck { .. }
    )
}
