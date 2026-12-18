use std::collections::BTreeMap;
use yinz_plugin_sdk::{types::data::ContextMenuItem, PluginCommand};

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
