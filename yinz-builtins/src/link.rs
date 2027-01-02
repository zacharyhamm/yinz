use crate::open_path::{self, host_path, send};
use std::collections::{BTreeMap, BTreeSet};
use yinz_plugin_sdk::{
    types::{
        data::{EventType, HighlightLayer, HighlightStyle, PaneInfo, PaneManifest, RegexHighlight},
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

/// Highlights paths in this machine's terminal panes and opens the ones that are clicked.
#[derive(Default)]
pub struct Link {
    /// Terminal panes whose highlights are installed.
    known: BTreeSet<PaneId>,
    /// Terminal panes on other machines, whose paths mean nothing here.
    remote: BTreeSet<PaneId>,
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
        self.environment = open_path::prepare(host);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::PaneUpdate(manifest) => self.panes_updated(&manifest, host),
            Event::CwdChanged(pane, cwd, _) => {
                self.cwd_changed(pane, cwd.to_string_lossy().into_owned(), host);
            },
            Event::HighlightClicked {
                pane_id,
                matched_string,
                context,
                ..
            } => self.clicked(
                pane_id,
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
        let (remote, current): (Vec<_>, Vec<_>) = manifest
            .panes
            .values()
            .flatten()
            .filter(|pane| matches!(pane.id, PaneId::Terminal(_)))
            .partition(|pane| open_path::is_remote(pane));
        let ids = |panes: Vec<&PaneInfo>| panes.iter().map(|pane| pane.id).collect();
        self.remote = ids(remote);
        let current: BTreeSet<PaneId> = ids(current);
        // A rerun can move a pane to another machine.
        for pane in self.known.intersection(&self.remote) {
            send(host, PluginCommand::ClearPaneHighlights(*pane));
        }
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
        // Before its first update a pane may turn out to be remote. That update reads a local
        // pane's directory anyway.
        if !self.known.contains(&pane) {
            return;
        }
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

    fn clicked(&self, pane: PaneId, matched: &str, cwd: Option<&str>, host: &mut Host<'_>) {
        if self.remote.contains(&pane) {
            return;
        }
        open_path::open(matched, cwd, &self.environment, host);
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

#[cfg(test)]
#[path = "unit/link.rs"]
mod tests;
