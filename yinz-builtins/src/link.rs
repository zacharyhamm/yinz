use std::collections::{BTreeMap, BTreeSet};
use yinz_plugin_sdk::{
    types::{
        data::{
            EventType, FileToOpen, HighlightLayer, HighlightStyle, MessageToPlugin, NewPluginArgs,
            PaneManifest, RegexHighlight,
        },
        pane_id::PaneId,
    },
    Event, Host, Plugin, PluginCommand, TypedReply,
};

/// Directories with more entries get only the general path highlight.
const MAX_ENTRIES: usize = 500;
const PATH_PATTERN: &str = r"(?:^|\s)((?:(?:\./|\.\./|/)[A-Za-z0-9_./\-+@%,#=~!\$\{\}\[\]]+|~/[A-Za-z0-9_./\-+@%,#=~!\$\{\}\[\]]+|\$\{?[A-Za-z_][A-Za-z0-9_]*\}?/[A-Za-z0-9_./\-+@%,#=~!\$\{\}\[\]]+)(?::\d+(?::\d+)?)?)(?::|\s|$)";
const ENTRY_PREFIX: &str = r"(?:^|\s)(";
const ENTRY_SUFFIX: &str =
    r"(?:/[A-Za-z0-9_./\-+@%,#=~!\$\{\}\[\]]+)?(?::\d+(?::\d+)?)?)(?::|\s|$)";

/// Highlights paths in terminal panes and opens the ones that are clicked.
#[derive(Default)]
pub struct Link {
    /// Terminal panes whose highlights are installed.
    known: BTreeSet<PaneId>,
    folders: BTreeMap<PaneId, Folder>,
    environment: BTreeMap<String, String>,
}

struct Folder {
    cwd: String,
    entries: Vec<String>,
}

impl Plugin for Link {
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        *self = Self::default();
        send(
            host,
            PluginCommand::Subscribe(
                [
                    EventType::PaneUpdate,
                    EventType::HighlightClicked,
                    EventType::CwdChanged,
                ]
                .into(),
            ),
        );
        // Panes can be anywhere, so `/host` has to name the filesystem root.
        send(host, PluginCommand::ChangeHostFolder("/".into()));
        let environment =
            host.call(
                PluginCommand::GetSessionEnvironmentVariables,
                |reply| match reply {
                    TypedReply::StringMap(environment) => Some(environment),
                    _ => None,
                },
            );
        match environment {
            Ok(environment) => self.environment = environment,
            Err(error) => host.log(&error.to_string()),
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::PaneUpdate(manifest) => self.panes_updated(&manifest, host),
            Event::CwdChanged(pane, cwd, _) => {
                self.cwd_changed(pane, cwd.to_string_lossy().into_owned(), host);
            },
            Event::HighlightClicked {
                matched_string,
                context,
                ..
            } => self.clicked(
                &matched_string,
                context.get("cwd").map(String::as_str),
                host,
            ),
            _ => {},
        }
        false
    }
}

impl Link {
    fn panes_updated(&mut self, manifest: &PaneManifest, host: &mut Host<'_>) {
        let current: BTreeSet<PaneId> = manifest
            .panes
            .values()
            .flatten()
            .map(|pane| pane.id)
            .filter(|pane| matches!(pane, PaneId::Terminal(_)))
            .collect();
        self.known.retain(|pane| current.contains(pane));
        self.folders.retain(|pane, _| current.contains(pane));
        for pane in current {
            if self.known.contains(&pane) {
                continue;
            }
            // A pane can close before this answers. It keeps the general highlight without a cwd.
            let cwd = host.call(
                PluginCommand::GetPaneCwd { pane_id: pane },
                |reply| match reply {
                    TypedReply::String(cwd) => Some(cwd),
                    _ => None,
                },
            );
            if let Ok(cwd) = cwd {
                self.scan(pane, cwd, host);
            }
            // After a failure, the next pane update tries again.
            if self.highlight(pane, host) {
                self.known.insert(pane);
            }
        }
    }

    fn cwd_changed(&mut self, pane: PaneId, cwd: String, host: &mut Host<'_>) {
        if self
            .folders
            .get(&pane)
            .is_some_and(|folder| folder.cwd == cwd)
        {
            return;
        }
        self.scan(pane, cwd, host);
        // Highlights are upserted by pattern, so the previous folder's entries must go first.
        send(host, PluginCommand::ClearPaneHighlights(pane));
        self.highlight(pane, host);
    }

    fn scan(&mut self, pane: PaneId, cwd: String, host: &mut Host<'_>) {
        let listing = host.call(
            PluginCommand::FsList {
                path: host_path(&cwd).into(),
            },
            |reply| match reply {
                TypedReply::FsList(listing) => Some(listing),
                _ => None,
            },
        );
        let entries = match listing {
            Ok(listing) if listing.len() <= MAX_ENTRIES => listing
                .iter()
                .filter_map(|entry| entry.path.rsplit('/').find(|part| !part.is_empty()))
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        self.folders.insert(pane, Folder { cwd, entries });
    }

    fn highlight(&self, pane: PaneId, host: &mut Host<'_>) -> bool {
        let folder = self.folders.get(&pane);
        let context: BTreeMap<String, String> = folder
            .map(|folder| ("cwd".into(), folder.cwd.clone()))
            .into_iter()
            .collect();
        let entries = folder.map_or(&[][..], |folder| &folder.entries);
        let highlights = std::iter::once(PATH_PATTERN.to_owned())
            .chain(entries.iter().map(|entry| entry_pattern(entry)))
            .map(|pattern| RegexHighlight {
                pattern,
                style: HighlightStyle::None,
                layer: HighlightLayer::Hint,
                context: context.clone(),
                on_hover: true,
                bold: false,
                italic: true,
                underline: true,
                tooltip_text: Some("Open".into()),
            })
            .collect();
        send(
            host,
            PluginCommand::SetPaneRegexHighlights(pane, highlights),
        )
    }

    fn clicked(&self, matched: &str, cwd: Option<&str>, host: &mut Host<'_>) {
        let (text, line_number) = path_and_line(matched);
        let expanded = expand(text.trim(), &self.environment);
        let path = match cwd {
            Some(cwd) if !cwd.is_empty() && !expanded.starts_with('/') => join(cwd, &expanded),
            _ => expanded,
        };
        let metadata = host.call(
            PluginCommand::FsMetadata {
                path: host_path(&path).into(),
                follow_symlinks: true,
            },
            |reply| match reply {
                TypedReply::FsMetadata(metadata) => Some(metadata),
                _ => None,
            },
        );
        // Highlights match any text shaped like a path, so a missing target is ordinary.
        let Ok(Some(metadata)) = metadata else {
            return;
        };
        let command = if metadata.is_dir {
            browse(path)
        } else {
            PluginCommand::OpenFileFloating(
                FileToOpen {
                    path: path.into(),
                    line_number,
                    cwd: None,
                },
                None,
                BTreeMap::new(),
            )
        };
        send(host, command);
    }
}

fn send(host: &mut Host<'_>, command: PluginCommand) -> bool {
    host.command(command)
        .inspect_err(|error| host.log(&error.to_string()))
        .is_ok()
}

fn browse(path: String) -> PluginCommand {
    PluginCommand::MessageToPlugin(MessageToPlugin {
        plugin_url: Some("filepicker".into()),
        plugin_config: BTreeMap::from([("caller_cwd".into(), path.clone())]),
        message_name: "filepicker".into(),
        message_args: BTreeMap::from([("open_directly".into(), "true".into())]),
        new_plugin_args: Some(NewPluginArgs {
            pane_title: Some(format!("Browse: {path}")),
            cwd: Some(path.into()),
            should_focus: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn join(parent: &str, child: &str) -> String {
    let separator = if parent.ends_with('/') { "" } else { "/" };
    format!("{parent}{separator}{child}")
}

/// The plugin's name for a path on the host, whose root is mounted at `/host`.
fn host_path(path: &str) -> String {
    if path.starts_with('/') {
        format!("/host{path}")
    } else {
        join("/host", path)
    }
}

fn entry_pattern(entry: &str) -> String {
    let mut pattern = String::from(ENTRY_PREFIX);
    for character in entry.chars() {
        if r"\.+*?()|[]{}^$".contains(character) {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern + ENTRY_SUFFIX
}

/// Strips every trailing `:NUMBER`. The leftmost one is the line; a column can follow it.
fn path_and_line(text: &str) -> (&str, Option<usize>) {
    let mut path = text;
    let mut line = None;
    while let Some((rest, suffix)) = path.rsplit_once(':') {
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        line = suffix.parse::<u32>().ok().map(|line| line as usize);
        path = rest;
    }
    (path, line)
}

/// Expands a leading `~`, then `$NAME` and `${NAME}`. Unknown or malformed variables stay as
/// written, because they can be part of a file name.
fn expand(path: &str, environment: &BTreeMap<String, String>) -> String {
    let home = environment
        .get("HOME")
        .filter(|_| path == "~" || path.starts_with("~/"));
    let path = match home {
        Some(home) => format!("{home}{}", &path[1..]),
        None => path.to_owned(),
    };
    let mut expanded = String::new();
    let mut rest = path.as_str();
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        rest = &rest[dollar..];
        let (name, length) = match variable(&rest[1..]) {
            Some(variable) => variable,
            None => {
                expanded.push('$');
                rest = &rest[1..];
                continue;
            },
        };
        let (reference, after) = rest.split_at(length + 1);
        expanded.push_str(environment.get(name).map_or(reference, String::as_str));
        rest = after;
    }
    expanded + rest
}

/// The variable name after a `$` and the length of its whole spelling, braces included.
fn variable(text: &str) -> Option<(&str, usize)> {
    if let Some(braced) = text.strip_prefix('{') {
        let end = braced.find('}')?;
        return Some((&braced[..end], end + 2));
    }
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if text.bytes().next().is_none_or(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let end = text
        .bytes()
        .position(|byte| !word(byte))
        .unwrap_or(text.len());
    (end > 0).then(|| (&text[..end], end))
}

#[cfg(test)]
#[path = "unit/link.rs"]
mod tests;
