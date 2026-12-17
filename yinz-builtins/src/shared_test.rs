use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{BareKey, EventType, FileToOpen, InputMode},
        internal_ids::{ClientId, PluginId},
    },
    Capabilities, Event, Host, Permission, PermissionStatus, PermissionType, Plugin, PluginCommand,
    PluginIds,
};

const PERMISSION: &str = "shared-test.rename";

#[derive(Default)]
pub struct SharedTest {
    pending_rename: Option<PluginId>,
    presses: BTreeMap<ClientId, usize>,
    total: usize,
    last: Option<ClientId>,
    sweep: Vec<ClientId>,
    previous: Vec<ClientId>,
}

fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        host.log(&error.to_string());
    }
}

fn plugin_ids(host: &mut Host<'_>) -> Option<PluginIds> {
    host.get_plugin_ids()
        .inspect_err(|error| host.log(&error.to_string()))
        .ok()
}

impl Plugin for SharedTest {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        send(host, PluginCommand::Subscribe([EventType::Key].into()));
        if let Err(error) = host.request_permissions(
            vec![PermissionType::ChangeApplicationState],
            Some(PERMISSION.into()),
        ) {
            host.log(&error.to_string());
            return;
        }
        self.pending_rename = plugin_ids(host).map(|ids| ids.plugin_id);
    }

    fn permission_result(&mut self, permission: Permission, host: &mut Host<'_>) {
        if permission.id != PERMISSION {
            return;
        }
        let Some(id) = self.pending_rename.take() else {
            return;
        };
        match permission.outcome {
            Ok(PermissionStatus::Granted) => send(
                host,
                PluginCommand::RenamePluginPane(id, "shared-test".into()),
            ),
            Ok(PermissionStatus::Denied) => host.log("ChangeApplicationState denied"),
            Err(error) => host.log(&error),
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let Event::Key(key) = event else {
            return false;
        };
        let Some(ids) = plugin_ids(host) else {
            return false;
        };
        let client = ids.client_id;
        *self.presses.entry(client).or_default() += 1;
        self.total += 1;
        self.last = Some(client);
        match key.bare_key {
            BareKey::Char('m') => send(host, PluginCommand::SwitchToMode(InputMode::Locked)),
            BareKey::Char('f') => send(
                host,
                PluginCommand::OpenTerminalFloating(FileToOpen::new("."), None),
            ),
            BareKey::Esc => send(host, PluginCommand::CloseSelf),
            _ => {},
        }
        true
    }

    fn render(&mut self, _: usize, _: usize, host: &mut Host<'_>) -> String {
        let Some(ids) = plugin_ids(host) else {
            return String::new();
        };
        let client = ids.client_id;
        // A repeated client starts a new sweep. Display the last complete sweep when available.
        if self.sweep.contains(&client) {
            std::mem::swap(&mut self.previous, &mut self.sweep);
            self.sweep.clear();
        }
        self.sweep.push(client);
        let rendered = if self.previous.is_empty() {
            &self.sweep
        } else {
            &self.previous
        };
        let counts = self
            .presses
            .iter()
            .map(|(id, n)| format!("{id} -> {n}"))
            .collect::<Vec<_>>()
            .join("   ");
        let last = self.last.map_or_else(|| "-".into(), |id| id.to_string());
        format!(
            "\x1b[1mshared-test\x1b[0m   plugin_id={}\n\
             you are client {client}\towner: {}\trendered for: {rendered:?}\n\
             your presses: {}\ttotal: {}\tlast presser: {last}\n\
             per client: {counts}\n\
             [m] locked mode   [f] floating pane   [Esc] close\n",
            ids.plugin_id,
            self.sweep[0],
            self.presses.get(&client).unwrap_or(&0),
            self.total,
        )
    }
}
