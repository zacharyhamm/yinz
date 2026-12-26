//! Key bindings and menu items whose layout could not be loaded.
use crate::config::Config;
use crate::kdl::action_layout::{candidates, diagnose};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use yinz_types::input::actions::Action;

/// An action that has no layout, by where it is bound and the layout that it names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnresolvedLayout {
    pub binding: String,
    pub layout: PathBuf,
}

/// An [`UnresolvedLayout`] with the reason: `path[:line]: message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutProblem {
    pub unresolved: UnresolvedLayout,
    pub message: String,
}

impl std::fmt::Display for LayoutProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.unresolved.binding, self.message)
    }
}

impl Config {
    /// The unresolved actions of the key bindings and the context menu. Reads no file.
    pub fn unresolved_layouts(&self) -> Vec<UnresolvedLayout> {
        let mut found = vec![];
        let mut find = |binding: &dyn Fn() -> String, actions: &[Action]| {
            for layout in actions.iter().filter_map(Action::unresolved_layout) {
                found.push(UnresolvedLayout {
                    binding: binding(),
                    layout: layout.into(),
                });
            }
        };
        for (mode, keys) in &self.keybinds.0 {
            let mode = format!("{mode:?}").to_lowercase();
            for (key, actions) in keys {
                find(
                    &|| format!("{} in {mode} mode", key.to_keybind_string()),
                    actions,
                );
            }
        }
        for item in self.context_menu.items() {
            find(
                &|| format!("context menu item {:?}", item.label),
                &item.actions,
            );
        }
        found.sort();
        found
    }

    /// Read the layout of every unresolved action again and say why it does not load. One that
    /// loads now is reported too, because the action stays without a layout until it is read
    /// again. `layout_dir` is the session's, for options that configure none.
    pub fn layout_problems(&self, layout_dir: Option<&Path>) -> Vec<LayoutProblem> {
        explain(
            self.unresolved_layouts(),
            self.options.layout_dir.as_deref().or(layout_dir),
        )
    }
}

/// The reason for each of `unresolved`, whose bare names are looked up in `layout_dir`.
pub fn explain(unresolved: Vec<UnresolvedLayout>, layout_dir: Option<&Path>) -> Vec<LayoutProblem> {
    let mut read: HashMap<PathBuf, String> = HashMap::new();
    unresolved
        .into_iter()
        .map(|unresolved| {
            let message = read
                .entry(unresolved.layout.clone())
                .or_insert_with(|| message(&unresolved.layout, layout_dir))
                .clone();
            LayoutProblem {
                unresolved,
                message,
            }
        })
        .collect()
}

/// Why the action that names `layout` has none.
pub fn message(layout: &Path, layout_dir: Option<&Path>) -> String {
    diagnose(layout, layout_dir).unwrap_or_else(|path| {
        format!(
            "{path}: The layout loads now, but it did not when the binding was read. Reload the \
             configuration. If the binding is in a session layout, name this layout by its \
             absolute path"
        )
    })
}

type Seen = Vec<(PathBuf, Option<(Option<std::time::SystemTime>, u64, bool)>)>;

/// The files whose return would let a binding of the last read configuration load.
#[derive(Default)]
pub(crate) struct AwaitedLayouts {
    layouts: BTreeSet<(PathBuf, Option<PathBuf>)>,
    seen: Seen,
    retry: bool,
}

impl AwaitedLayouts {
    /// Watch the layouts that `config` misses. `last` is the previous watch: a layout that loads
    /// although nothing changed since then cannot be healed by one more read.
    pub(crate) fn of(config: &Config, layout_dir: Option<PathBuf>, last: &Self) -> Self {
        // An earlier layer looks in the session's folder before a later one configures another.
        let configured = config.options.layout_dir.clone();
        let mut dirs: Vec<_> = [configured, layout_dir].into_iter().flatten().collect();
        dirs.dedup();
        let mut layouts = BTreeSet::new();
        for unresolved in config.unresolved_layouts() {
            if dirs.is_empty() {
                layouts.insert((unresolved.layout.clone(), None));
            }
            for dir in &dirs {
                layouts.insert((unresolved.layout.clone(), Some(dir.clone())));
            }
        }
        let mut awaited = Self {
            layouts,
            ..Default::default()
        };
        awaited.seen = awaited.look();
        awaited.retry = awaited.seen != last.seen && awaited.any_loads();
        awaited
    }

    fn look(&self) -> Seen {
        self.layouts
            .iter()
            .flat_map(|(layout, dir)| candidates(layout, dir.as_deref()))
            .map(|path| {
                let metadata = path.metadata().ok();
                let seen = metadata.map(|m| (m.modified().ok(), m.len(), m.is_file()));
                (path, seen)
            })
            .collect()
    }

    fn any_loads(&self) -> bool {
        self.layouts
            .iter()
            .any(|(layout, dir)| diagnose(layout, dir.as_deref()).is_err())
    }

    /// Whether to read the configuration again. Layouts are read only when a file changed.
    pub(crate) fn can_heal(&mut self) -> bool {
        if std::mem::take(&mut self.retry) {
            return true;
        }
        let now = self.look();
        if now == self.seen {
            return false;
        }
        self.seen = now;
        self.any_loads()
    }
}

#[cfg(test)]
#[path = "unit/layout_problems.rs"]
mod tests;
