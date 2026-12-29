//! UI contributions are private to a particular generation and attachment. They
//! never enter the broadcast, CLI event or pending-load replay paths.
use super::*;
use crate::ui_contributions::Action;
use yinz_bus::command_palette::Owner;

impl PluginBridge {
    pub(crate) fn refresh_status_segments(&self, shutdown: &Sender<()>) {
        for owner in self.ui.schedule() {
            let ui = self.ui.clone();
            let generation = owner.generation;
            let shutdown = shutdown.clone();
            if !self.plugin_executor.execute_for_plugin_tagged(
                owner.plugin_id,
                "status_segments",
                false,
                move |senders, map, connected| {
                    let _shutdown = shutdown;
                    ui.begin(generation);
                    deliver(&owner, None, senders, map, connected);
                },
            ) {
                self.ui.begin(generation);
            }
        }
    }

    pub(crate) fn activate_menu_entry(
        &self,
        client: ClientId,
        request: yinz_types::internal_ids::ContextMenuRequestId,
        pane: yinz_types::pane_id::PaneId,
        handle: &str,
        live: std::sync::Weak<()>,
        shutdown: Sender<()>,
    ) {
        if let Some(action) = self
            .ui
            .choose_menu_entry(client, request, pane, handle, live)
        {
            self.activate_ui_action(action, shutdown);
        }
    }

    pub(crate) fn activate_ui_action(&self, action: Action, shutdown: Sender<()>) {
        self.plugin_executor.post_if_registered(
            action.owner().plugin_id,
            "ui_activation",
            true,
            move |senders, map, connected| {
                let _shutdown = shutdown;
                deliver(action.owner(), Some(&action), senders, map, connected);
            },
        );
    }
}

fn deliver(
    owner: &Owner,
    action: Option<&Action>,
    senders: ThreadSenders,
    map: Arc<Mutex<PluginMap>>,
    connected: Arc<Mutex<Vec<ClientId>>>,
) {
    let id = owner.plugin_id;
    let Some(instance) = map.lock().unwrap().get_running_plugin(id, owner.client_id) else {
        return;
    };
    let mut plugin = instance.lock().unwrap();
    if plugin.is_unavailable() || plugin.generation() != Some(owner.generation) {
        return;
    }
    let clients: Vec<_> = connected
        .lock()
        .unwrap()
        .iter()
        .copied()
        .filter(|client| owner.client_id.is_none_or(|only| only == *client))
        .collect();
    let mut assets = vec![];
    let admission = match action {
        Some(action) => action
            .menu_request()
            .map(EventAdmission::MenuActivation)
            .unwrap_or(EventAdmission::StatusActivation(action.revision())),
        None => EventAdmission::Standard,
    };
    let mut apply = |plugin: &mut RunningPlugin, client, event| {
        apply_events_to_plugin(
            id,
            &clients,
            plugin,
            &[(client, event, admission)],
            &mut assets,
            senders.clone(),
        )
    };
    let result = if let Some(action) = action {
        let client = action.client();
        if !clients.contains(&client) {
            return;
        }
        let mut result = Ok(());
        if let Err(error) = action.dispatch(client, &mut plugin, |plugin, local_id| {
            let event = match admission {
                EventAdmission::MenuActivation(_) => {
                    Event::ContextMenuEntryActivated(local_id.to_owned())
                },
                _ => Event::StatusSegmentActivated(local_id.to_owned()),
            };
            if plugin
                .env()
                .subscriptions
                .lock()
                .unwrap()
                .contains(&EventType::from(&event))
            {
                result = apply(plugin, client, event);
            }
            Ok(())
        }) {
            log::debug!("discarding stale UI activation: {error:#}");
            return;
        }
        result
    } else {
        // Recheck before each callback. A shared renderer can unsubscribe or
        // change the visible state during an earlier client's update.
        clients.iter().try_for_each(|&client| {
            let env = plugin.env();
            if env
                .subscriptions
                .lock()
                .unwrap()
                .contains(&EventType::StatusSegments)
                && check_event_permission(env, &Event::StatusSegments(vec![])).0
                    == PermissionStatus::Granted
                && let Some(rows) = env.status_snapshot(client)
            {
                apply(&mut plugin, client, Event::StatusSegments(rows))?;
            }
            Ok(())
        })
    };
    let instance_id = plugin.instance_id;
    drop(plugin);
    match result {
        Err(error) => handle_plugin_crash(
            id,
            Some(owner.generation),
            Some(instance_id),
            format!("{error:#}"),
            senders,
        ),
        Ok(()) if !assets.is_empty() => senders
            .send_to_screen(ScreenInstruction::PluginBytes(assets))
            .context("render UI contribution update")
            .non_fatal(),
        Ok(()) => {},
    }
}
