//! Actions that name a layout, kept out of the text while a section is edited.
//!
//! A patch is applied by writing its whole section to text and reading that again. The text can
//! say which layout an action names, and not what was loaded for it: reading it again looks the
//! layout up a second time, with today's files. An entry that no patch changes must not depend on
//! that. A marker takes its place in the text, and the entry returns wherever the marker is left.
use crate::config::Config;
use std::path::Path;
use yinz_types::configuration::Patch;
use yinz_types::input::actions::Action;

/// Where edited actions find their layouts.
#[derive(Clone, Copy, Default)]
pub(crate) struct Lookup<'a> {
    /// The session's layout dir, used when the options configure none.
    pub(crate) layout_dir: Option<&'a Path>,
    /// A configuration in which the same edits were already read.
    pub(crate) source: Option<&'a Config>,
}

/// Whether the text of `action` stands for a layout.
fn names_layout(action: &Action) -> bool {
    match action {
        Action::SkipConfirm { action } => names_layout(action),
        Action::NewTab {
            layout_source,
            tiled_layout,
            ..
        } => layout_source.is_some() || tiled_layout.is_some(),
        Action::OverrideLayout {
            tabs,
            unresolved_layout,
            ..
        } => !tabs.is_empty() || unresolved_layout.is_some(),
        Action::SwitchSession { layout, .. } => layout.is_some(),
        _ => false,
    }
}

pub(super) struct Parked<'a> {
    patches: &'a [Patch],
    marker: String,
    lists: Vec<Vec<Action>>,
}

impl<'a> Parked<'a> {
    /// Take the action lists out of `section`, except where a patch changes a part of one: that
    /// patch needs the text.
    pub(super) fn park(section: &mut Config, patches: &'a [Patch]) -> Self {
        let mut parked = Self {
            patches,
            marker: format!("yinz-parked-{}-", uuid::Uuid::new_v4()),
            lists: vec![],
        };
        for (path, actions) in entries(section) {
            if actions.iter().any(names_layout) && !parked.is_edited_inside(&path) {
                let marker = format!("{}{}", parked.marker, parked.lists.len());
                let marker = vec![Action::WriteChars { chars: marker }];
                parked.lists.push(std::mem::replace(actions, marker));
            }
        }
        parked
    }

    fn is_edited_inside(&self, entry: &[String]) -> bool {
        let inside =
            |patch: &Patch| patch.path.len() > entry.len() && patch.path.starts_with(entry);
        self.patches.iter().any(inside)
    }

    /// Put the lists back. An entry that a patch set as a whole takes what `source` read for it.
    pub(super) fn restore(self, section: &mut Config, source: Option<&Config>) {
        let mut source = source.cloned();
        let mut read = source.as_mut().map(entries).unwrap_or_default();
        for (path, actions) in entries(section) {
            let parked = match actions.as_slice() {
                [Action::WriteChars { chars }] => chars
                    .strip_prefix(&self.marker)
                    .and_then(|index| self.lists.get(index.parse::<usize>().ok()?)),
                _ => None,
            };
            if let Some(parked) = parked {
                actions.clone_from(parked);
            } else if actions.iter().any(names_layout)
                && !self.is_edited_inside(&path)
                && let Some((_, read)) = read.iter_mut().find(|(place, _)| *place == path)
            {
                actions.clone_from(read);
            }
        }
    }
}

/// Every action list of the key bindings and the context menu, with the path that edits it.
fn entries(config: &mut Config) -> Vec<(Vec<String>, &mut Vec<Action>)> {
    let Config {
        keybinds,
        context_menu,
        ..
    } = config;
    let bindings = keybinds.0.iter_mut().flat_map(|(mode, keys)| {
        let mode = format!("{mode:?}").to_lowercase();
        keys.iter_mut().map(move |(key, actions)| {
            let key = serde_json::json!([key.to_keybind_string()]);
            let path = vec!["keybinds".to_owned(), mode.clone(), format!("bind:{key}")];
            (path, actions)
        })
    });
    let items = context_menu.items_mut().iter_mut().map(|item| {
        let path = vec!["context_menu".to_owned(), item.label.clone()];
        (path, &mut item.actions)
    });
    bindings.chain(items).collect()
}
