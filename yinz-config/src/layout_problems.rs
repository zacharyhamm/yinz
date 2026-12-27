//! Key bindings and menu items whose layout could not be loaded.
use crate::config::Config;
use crate::kdl::action_layout::{can_load, diagnose, layout_path};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use yinz_types::input::actions::Action;

/// An action that has no layout, by where it is bound and the layout that it names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnresolvedLayout {
    /// The key, or the menu item.
    pub binding: String,
    /// The input mode of a key.
    pub mode: Option<String>,
    pub layout: PathBuf,
    pub layout_dir: Option<PathBuf>,
}

/// A key or menu item whose layout does not load, for all modes in which the key names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutProblem {
    /// `Alt d in normal mode`, `Alt d in 16 modes` or `context menu item "Dev"`.
    pub binding: String,
    pub layout: PathBuf,
    pub layout_dir: Option<PathBuf>,
    /// `path[:line]: message`.
    pub message: String,
}

impl std::fmt::Display for LayoutProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.binding, self.message)
    }
}

impl Config {
    /// The unresolved actions of the key bindings and the context menu. Reads no file.
    pub fn unresolved_layouts(&self) -> Vec<UnresolvedLayout> {
        let mut found = vec![];
        let mut find = |binding: &dyn Fn() -> String, mode: Option<&str>, actions: &[Action]| {
            for action in actions {
                let Some(layout) = action.unresolved_layout() else {
                    continue;
                };
                found.push(UnresolvedLayout {
                    binding: binding(),
                    mode: mode.map(str::to_owned),
                    layout: layout.into(),
                    layout_dir: action.unresolved_layout_dir().map(Path::to_path_buf),
                });
            }
        };
        for (mode, keys) in &self.keybinds.0 {
            let mode = format!("{mode:?}").to_lowercase();
            for (key, actions) in keys {
                find(&|| key.to_keybind_string(), Some(&mode), actions);
            }
        }
        for item in self.context_menu.items() {
            find(
                &|| format!("context menu item {:?}", item.label),
                None,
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

/// The reason for each of `unresolved`, whose bare names are looked up in `layout_dir`. A key
/// that is bound in many modes, as in a `shared` block, gives one problem.
pub fn explain(unresolved: Vec<UnresolvedLayout>, layout_dir: Option<&Path>) -> Vec<LayoutProblem> {
    let mut modes = BTreeMap::<_, BTreeSet<String>>::new();
    for UnresolvedLayout {
        binding,
        mode,
        layout,
        layout_dir: original,
    } in unresolved
    {
        let dir = original.or_else(|| layout_dir.map(Path::to_path_buf));
        modes
            .entry((binding, layout, dir))
            .or_default()
            .extend(mode);
    }
    let mut read = HashMap::new();
    modes
        .into_iter()
        .map(|((binding, layout, layout_dir), modes)| {
            let message = read
                .entry((layout.clone(), layout_dir.clone()))
                .or_insert_with(|| message(&layout, layout_dir.as_deref()))
                .clone();
            let binding = match (modes.len(), modes.first()) {
                (1, Some(mode)) => format!("{binding} in {mode} mode"),
                (0, _) => binding,
                (count, _) => format!("{binding} in {count} modes"),
            };
            LayoutProblem {
                binding,
                layout,
                layout_dir,
                message,
            }
        })
        .collect()
}

/// The text of a notification about `problems`, which has room for six short rows: the reason of
/// a single problem, else the layouts and one binding of each.
pub fn notice(problems: &[LayoutProblem]) -> Option<String> {
    const LISTED: usize = 4;
    if let [problem] = problems {
        return Some(format!("A layout could not be loaded. {problem}"));
    }
    let mut layouts = BTreeMap::<_, Vec<&str>>::new();
    for problem in problems {
        let bindings = layouts
            .entry((&problem.layout, &problem.layout_dir))
            .or_default();
        bindings.push(&problem.binding);
    }
    if layouts.is_empty() {
        return None;
    }
    let mut rows = vec!["Layouts that could not be loaded:".to_owned()];
    // The last listed row makes way for the count of the rest.
    let shown = if layouts.len() > LISTED {
        LISTED - 1
    } else {
        layouts.len()
    };
    rows.extend(layouts.iter().take(shown).map(|((layout, dir), bindings)| {
        let more = match bindings.len() {
            1 => String::new(),
            count => format!(" and {} more", count - 1),
        };
        let ambiguous = layouts
            .keys()
            .any(|(other, folder)| other == layout && folder != dir);
        let path = if ambiguous {
            layout_path(layout, dir.as_deref())
        } else {
            None
        };
        format!(
            "{}: {}{more}",
            path.as_ref().unwrap_or(layout).display(),
            bindings[0]
        )
    }));
    if layouts.len() > shown {
        rows.push(format!("and {} more", layouts.len() - shown));
    }
    rows.push("The session log has the reasons.".to_owned());
    Some(rows.join("\n"))
}

/// What to do about a binding whose layout has returned, when nothing reads the binding again.
const SET_AGAIN: &str = "Set the binding again, or restart the session if its layout holds the \
                         binding. If that does not help, name the layout by its absolute path.";

/// Why an action that names `layout` is refused when it runs. The configuration on disk may not
/// hold its binding, so this gives the reason itself.
pub fn refusal(layout: &Path, layout_dir: Option<&Path>) -> String {
    match diagnose(layout, layout_dir) {
        Ok(reason) => format!("The layout {layout:?} could not be loaded. {reason}"),
        Err(_) => format!(
            "The layout {layout:?} loads now, but it did not when the binding was read. {SET_AGAIN}"
        ),
    }
}

/// Why the action that names `layout` has none.
pub fn message(layout: &Path, layout_dir: Option<&Path>) -> String {
    diagnose(layout, layout_dir).unwrap_or_else(|path| {
        format!(
            "{path}: The layout loads now, but it did not when the binding was read. {SET_AGAIN}"
        )
    })
}

/// A successful probe triggers one reload, even if the layout changed between the
/// configuration read and the first probe.
#[derive(Default)]
pub(crate) struct AwaitedLayouts {
    layouts: BTreeMap<(PathBuf, Option<PathBuf>), bool>,
}

impl AwaitedLayouts {
    pub(crate) fn of(config: &Config, layout_dir: Option<PathBuf>, last: &Self) -> Self {
        let fallback = config.options.layout_dir.as_ref().or(layout_dir.as_ref());
        let mut layouts = BTreeMap::new();
        for unresolved in config.unresolved_layouts() {
            let dir = unresolved.layout_dir.or_else(|| fallback.cloned());
            let key = (unresolved.layout, dir);
            let loaded = last.layouts.get(&key).copied().unwrap_or(false);
            layouts.insert(key, loaded);
        }
        Self { layouts }
    }

    /// Permissions or a pane's contents_file can change without touching the layout.
    pub(crate) fn can_heal(&mut self) -> bool {
        let mut healed = false;
        for ((layout, dir), loaded) in &mut self.layouts {
            let now = can_load(layout, dir.as_deref());
            healed |= now && !*loaded;
            *loaded = now;
        }
        healed
    }
}

#[cfg(test)]
#[path = "unit/layout_problems.rs"]
mod tests;
