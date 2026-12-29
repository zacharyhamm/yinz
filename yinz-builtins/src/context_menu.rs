use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{ContextMenuContext, ContextMenuItem, EventType},
        links::is_openable,
    },
    Event, Host, Plugin, PluginCommand, TypedReply,
};

#[derive(Default)]
pub struct ContextMenu {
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
            Event::ContextMenuRequested(context)
                if host.actor().id != 0 && host.actor().id == context.client_id.get() =>
            {
                Some(menu_requested(*context, host))
            },
            Event::RunCommandResult(code, _, _, context) => context
                .get("probe")
                .and_then(|executable| self.opener.probe_result(executable, code)),
            Event::ContextMenuItemSelected {
                item_context,
                context,
                ..
            } if host.actor().id != 0 && host.actor().id == context.client_id.get() => {
                match item_context.get("action").map(String::as_str) {
                    Some("open_link") => item_context
                        .get("url")
                        .and_then(|url| self.opener.open(url.clone())),
                    Some("copy_url") => item_context
                        .get("url")
                        .map(|url| PluginCommand::CopyToClipboard(url.clone())),
                    // Opened by the client, which can be on another machine than this plugin.
                    Some("open_url") => item_context
                        .get("url")
                        .map(|url| PluginCommand::OpenUrl(url.clone())),
                    Some(action @ ("duplicate_agent" | "fork_agent")) => {
                        agent_selected(*context, action, host)
                    },
                    _ => None,
                }
            },
            _ => None,
        };
        if let Some(command) = command
            && let Err(error) = host.command(command)
        {
            host.log(&error.to_string());
        }
        false
    }
}

fn agent_selected(
    context: ContextMenuContext,
    action: &str,
    host: &mut Host<'_>,
) -> Option<PluginCommand> {
    use yinz_plugin_sdk::types::{
        input::{
            actions::Action,
            layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias},
        },
        pane_id::PaneId,
    };
    let reference = context.pane_ref?;
    let PaneId::Terminal(id) = context.pane_id else {
        return None;
    };
    match host.command(PluginCommand::GetPaneInfo(context.pane_id)) {
        Ok(TypedReply::PaneInfo(Some(pane))) if pane.process.agent.is_some() => {},
        Err(error) => {
            host.log(&error.to_string());
            return None;
        },
        _ => return None,
    }
    let configuration = BTreeMap::from([
        ("caller_terminal_pane_id".into(), id.to_string()),
        ("caller_terminal_pane_ref".into(), reference.to_string()),
        (
            if action == "fork_agent" {
                "fork_focused"
            } else {
                "duplicate_focused"
            }
            .into(),
            "true".into(),
        ),
        ("overlay".into(), "true".into()),
        ("modal".into(), "true".into()),
    ]);
    Some(PluginCommand::RunAction(
        Action::LaunchPlugin {
            plugin: RunPluginOrAlias::RunPlugin(
                RunPlugin {
                    location: RunPluginLocation::Yinz(
                        yinz_plugin_sdk::types::data::PluginTag::new("new-agent"),
                    ),
                    ..Default::default()
                }
                .with_configuration(configuration),
            ),
            should_float: true,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            cwd: None,
            no_focus: false,
            tab_id: None,
        },
        BTreeMap::new(),
    ))
}

fn menu_requested(context: ContextMenuContext, host: &mut Host<'_>) -> PluginCommand {
    let mut items = Vec::new();
    if context.pane_ref.is_some()
        && matches!(
            context.pane_id,
            yinz_plugin_sdk::types::pane_id::PaneId::Terminal(_)
        )
    {
        match host.command(PluginCommand::GetPaneInfo(context.pane_id)) {
            Ok(TypedReply::PaneInfo(Some(pane))) if pane.process.agent.is_some() => {
                for (label, action) in [
                    ("Duplicate agent", "duplicate_agent"),
                    ("Fork agent", "fork_agent"),
                ] {
                    let mut item = ContextMenuItem::new(label, vec![]);
                    item.context.insert("action".into(), action.into());
                    items.push(item);
                }
                items.push(ContextMenuItem::separator());
            },
            Err(error) => host.log(&error.to_string()),
            _ => {},
        }
    }
    if let Some(url) = context.url.filter(|url| !url.is_empty()) {
        let mut entries = vec![("Copy URL", "copy_url")];
        if is_openable(&url) {
            entries.push(("Open URL", "open_url"));
        }
        for (label, action) in entries {
            let mut item = ContextMenuItem::new(label, vec![]);
            item.context.insert("action".into(), action.into());
            item.context.insert("url".into(), url.clone());
            items.push(item);
        }
        items.push(ContextMenuItem::separator());
    }
    if let Some(link) = context.link.filter(|link| !link.matched.is_empty()) {
        let label = shorten(&link.matched);
        let mut item = ContextMenuItem::new(
            format!(
                "Open {}",
                if label.is_empty() {
                    &link.matched
                } else {
                    &label
                }
            ),
            vec![],
        );
        item.context.insert("action".into(), "open_link".into());
        item.context.insert("url".into(), link.matched);
        items.push(item);
        items.push(ContextMenuItem::separator());
    }
    // Only configured Copy rows depend on the selection. A publisher is free
    // to use that label (or any builtin action name) for its own entry.
    let (published, configured): (Vec<_>, Vec<_>) = context
        .items
        .into_iter()
        .partition(|item| item.published.is_some());
    items.extend(configured);
    let mut items = configured_items(items, context.selected_text.as_deref());
    if !published.is_empty() {
        if !items.is_empty() {
            items.push(ContextMenuItem::separator());
        }
        items.extend(published);
    }
    PluginCommand::SetContextMenu {
        request_id: context.request_id,
        items,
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
