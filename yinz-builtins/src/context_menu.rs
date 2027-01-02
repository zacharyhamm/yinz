use crate::open_path;
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{ContextMenuContext, ContextMenuItem, EventType, PaneInfo},
        links::{is_openable, scheme_of},
        pane_id::PaneId,
    },
    Event, Host, Plugin, PluginCommand, TypedReply,
};

#[derive(Default)]
pub struct ContextMenu {
    opener: LinkOpener,
    environment: BTreeMap<String, String>,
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
        self.environment = open_path::prepare(host);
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
                        .and_then(|matched| self.open_link(matched, &context, host)),
                    Some("copy_url") => item_context
                        .get("url")
                        .map(|url| PluginCommand::CopyToClipboard(url.clone())),
                    // Opened by the client, which can be on another machine than this plugin.
                    Some("open_url") => item_context
                        .get("url")
                        .filter(|url| !is_file_url(url) || is_local(context.pane_id, host))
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

impl ContextMenu {
    /// Opens the text that a plugin highlighted in the menu's pane.
    fn open_link(
        &mut self,
        matched: &str,
        context: &ContextMenuContext,
        host: &mut Host<'_>,
    ) -> Option<PluginCommand> {
        // The pane is looked up again because its host can become known while the menu is open.
        if names_path(matched) && !is_local(context.pane_id, host) {
            return None;
        }
        if is_url(matched) {
            return self.opener.open(matched.to_owned());
        }
        let link = context.link.as_ref();
        let cwd = link.and_then(|link| link.context.get("cwd"));
        open_path::open(matched, cwd.map(String::as_str), &self.environment, host);
        None
    }
}

/// Whether `text` is a URL rather than a path. A file can be named like a scheme, so `file:12`
/// is its line 12.
fn is_url(text: &str) -> bool {
    is_openable(open_path::path_and_line(text).0)
}

/// Whether opening `text` opens a file, which has to be on the machine that printed it.
fn names_path(text: &str) -> bool {
    !is_url(text) || is_file_url(text)
}

fn is_file_url(url: &str) -> bool {
    scheme_of(url).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file"))
}

/// A pane that cannot be looked up is not known to be local.
fn is_local(pane: PaneId, host: &mut Host<'_>) -> bool {
    pane_info(pane, host).is_some_and(|pane| !open_path::is_remote(&pane))
}

fn pane_info(pane: PaneId, host: &mut Host<'_>) -> Option<PaneInfo> {
    match host.command(PluginCommand::GetPaneInfo(pane)) {
        Ok(TypedReply::PaneInfo(pane)) => pane,
        Ok(_) => None,
        Err(error) => {
            host.log(&error.to_string());
            None
        },
    }
}

fn agent_selected(
    context: ContextMenuContext,
    action: &str,
    host: &mut Host<'_>,
) -> Option<PluginCommand> {
    use yinz_plugin_sdk::types::input::{
        actions::Action,
        layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias},
    };
    let reference = context.pane_ref?;
    let PaneId::Terminal(id) = context.pane_id else {
        return None;
    };
    pane_info(context.pane_id, host)?.process.agent?;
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
    let asks = context.pane_ref.is_some() || context.link.is_some() || context.url.is_some();
    let pane = if asks && matches!(context.pane_id, PaneId::Terminal(_)) {
        pane_info(context.pane_id, host)
    } else {
        None
    };
    let local = pane
        .as_ref()
        .is_some_and(|pane| !open_path::is_remote(pane));
    if context.pane_ref.is_some() && pane.is_some_and(|pane| pane.process.agent.is_some()) {
        for (label, action) in [
            ("Duplicate agent", "duplicate_agent"),
            ("Fork agent", "fork_agent"),
        ] {
            let mut item = ContextMenuItem::new(label, vec![]);
            item.context.insert("action".into(), action.into());
            items.push(item);
        }
        items.push(ContextMenuItem::separator());
    }
    if let Some(url) = context.url.filter(|url| !url.is_empty()) {
        let mut entries = vec![("Copy URL", "copy_url")];
        if is_openable(&url) && (local || !is_file_url(&url)) {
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
    if let Some(link) = context
        .link
        .filter(|link| !link.matched.is_empty() && (local || !names_path(&link.matched)))
    {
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
