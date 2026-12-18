use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::data::{ContextMenuItem, EventType},
    Event, Host, Plugin, PluginCommand,
};

#[derive(Default)]
struct ContextMenu {
    opener: LinkOpener,
}

impl Plugin for ContextMenu {
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.opener = LinkOpener::default();
        let subscription = PluginCommand::Subscribe(
            [
                EventType::ContextMenuRequested,
                EventType::ContextMenuItemSelected,
                EventType::RunCommandResult,
            ]
            .into(),
        );
        if let Err(error) = host.command(subscription) {
            host.log(&error.to_string());
        }
        for executable in ["xdg-open", "open"] {
            let command = PluginCommand::RunCommand(
                vec![executable.into(), "--help".into()],
                BTreeMap::new(),
                Default::default(),
                BTreeMap::from([("probe".into(), executable.into())]),
                Some(64),
                None,
            );
            if let Err(error) = host.command(command) {
                host.log(&error.to_string());
            }
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let command = match event {
            Event::RunCommandResult(code, _, _, context) => context
                .get("probe")
                .and_then(|executable| self.opener.probe_result(executable, code)),
            Event::ContextMenuItemSelected { item_context, .. }
                if item_context
                    .get("action")
                    .is_some_and(|action| action == "open_link") =>
            {
                item_context
                    .get("url")
                    .and_then(|url| self.opener.open(url.clone()))
            },
            _ => None,
        };
        if let Some(command) = command {
            if let Err(error) = host.command(command) {
                host.log(&error.to_string());
            }
        }
        false
    }
}

#[derive(Default)]
struct LinkOpener {
    executable: Option<String>,
    pending: Option<String>,
}

impl LinkOpener {
    fn open(&mut self, url: String) -> Option<PluginCommand> {
        let Some(executable) = &self.executable else {
            self.pending = Some(url);
            return None;
        };
        Some(PluginCommand::RunCommand(
            vec![executable.clone(), url],
            BTreeMap::new(),
            Default::default(),
            BTreeMap::new(),
            Some(64),
            None,
        ))
    }

    fn probe_result(&mut self, executable: &str, exit_code: Option<i32>) -> Option<PluginCommand> {
        if exit_code != Some(0) || !matches!(executable, "open" | "xdg-open") {
            return None;
        }
        if executable == "xdg-open" || self.executable.is_none() {
            self.executable = Some(executable.to_owned());
        }
        let url = self.pending.take()?;
        self.open(url)
    }
}

fn menu_whitespace(character: char) -> bool {
    matches!(character as u32, 9..=13 | 32 | 160 | 5760 | 8192..=8202 | 8232 | 8233 | 8239 | 8287 | 12288 | 65279)
}

fn shorten(text: &str) -> String {
    let normalized = text
        .split(menu_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut characters = normalized.chars();
    let mut shortened: String = characters.by_ref().take(24).collect();
    if characters.next().is_some() {
        shortened.push('…');
    }
    shortened
}

fn configured_items(items: Vec<ContextMenuItem>, selected: Option<&str>) -> Vec<ContextMenuItem> {
    let mut result: Vec<ContextMenuItem> = Vec::new();
    for mut item in items {
        if !item.separator && item.label == "Copy" {
            let Some(selected) = selected else { continue };
            let quoted = shorten(selected);
            if !quoted.is_empty() {
                item.label = format!("Copy \"{quoted}\"");
            }
        }
        if item.separator && result.last().is_none_or(|previous| previous.separator) {
            continue;
        }
        result.push(item);
    }
    if result.last().is_some_and(|item| item.separator) {
        result.pop();
    }
    result
}

#[cfg(test)]
#[path = "unit/context_menu.rs"]
mod tests;
