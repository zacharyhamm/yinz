//! Key bindings and menu items whose layout could not be loaded.
use crate::config::Config;
use crate::kdl::action_layout::{candidates, diagnose};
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
}

/// A key or menu item whose layout does not load, for all modes in which the key names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutProblem {
    /// `Alt d in normal mode`, `Alt d in 16 modes` or `context menu item "Dev"`.
    pub binding: String,
    pub layout: PathBuf,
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
            for layout in actions.iter().filter_map(Action::unresolved_layout) {
                found.push(UnresolvedLayout {
                    binding: binding(),
                    mode: mode.map(str::to_owned),
                    layout: layout.into(),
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
    let mut modes: BTreeMap<(String, PathBuf), BTreeSet<String>> = BTreeMap::new();
    for UnresolvedLayout {
        binding,
        mode,
        layout,
    } in unresolved
    {
        modes.entry((binding, layout)).or_default().extend(mode);
    }
    let mut read: HashMap<PathBuf, String> = HashMap::new();
    modes
        .into_iter()
        .map(|((binding, layout), modes)| {
            let message = read
                .entry(layout.clone())
                .or_insert_with(|| message(&layout, layout_dir))
                .clone();
            let binding = match (modes.len(), modes.first()) {
                (1, Some(mode)) => format!("{binding} in {mode} mode"),
                (0, _) => binding,
                (count, _) => format!("{binding} in {count} modes"),
            };
            LayoutProblem {
                binding,
                layout,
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
    let mut layouts: BTreeMap<&Path, Vec<&str>> = BTreeMap::new();
    for problem in problems {
        let bindings = layouts.entry(&problem.layout).or_default();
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
    rows.extend(layouts.iter().take(shown).map(|(layout, bindings)| {
        let more = match bindings.len() {
            1 => String::new(),
            count => format!(" and {} more", count - 1),
        };
        format!("{}: {}{more}", layout.display(), bindings[0])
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
