//! The home page with its categories, the page of one category, and search on both.

use super::{
    action,
    actions::bare,
    bindings,
    format::{chords, count, plain, prepare_ids, value},
    menu::SEPARATOR_HELP,
    message,
    plugin_lists::own_options,
    plugins::Shown,
    search::{limited, status, Query, Searched},
    section::{self, Kept, Removed, Site, REMOVED, REPEATS},
    setting::{default_text, repeats_default, setting_form, shown},
    show, table, text, themes, RESULTS,
};
use crate::configuration_drafts::{is_chord_node, key, Draft, Inspection, Origin, State};
use serde_json::Value;
use std::{collections::BTreeSet, rc::Rc};
use yinz_plugin_sdk::{
    palette::{Choice, Outcome, Request, Response},
    types::configuration::{
        ConfigurationSetting, ConfigurationSnapshot, Node, CATEGORIES, KEYBOARD, OTHER,
    },
    Error, Host,
};

/// Search shows equal matches in this order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Setting,
    Section,
    Entry,
    Binding,
}

/// One search result. Results are shown in the order of these fields.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    group: u8,
    rank: u8,
    kind: Kind,
    inexact: bool,
    index: usize,
}

/// The group of settings and sections whose name starts with the text.
const NAMED: u8 = 0;

/// Sections can have hundreds of entries and bindings that match in the same way. They would hide
/// a setting that comes after them.
fn group(rank: u8, kind: Kind) -> u8 {
    match (rank, kind < Kind::Entry) {
        (0..=2, true) => NAMED,
        // Its own name.
        (0..=1, false) => 1,
        // Other names with the words, then keywords, then explanations.
        (3..=4, true) => 2,
        (2..=4, false) => 3,
        (5, true) => 4,
        (5, false) => 5,
        (_, true) => 6,
        (_, false) => 7,
    }
}

/// What a row opens. The indices are its position in the inspected section.
enum Target {
    Setting(String),
    Section(&'static text::Section),
    Position(&'static text::Section, Vec<usize>),
    /// A mode, a binding in it and one key of the binding.
    Key(&'static text::Section, [usize; 3]),
    /// An entry that is gone.
    Removed(&'static text::Section, Box<Removed>),
}

/// One thing to open. A default configuration has hundreds, so rows are made only to show them.
struct Item {
    id: String,
    kind: Kind,
    category: String,
    label: String,
    value: String,
    set_by: &'static str,
    help: String,
    /// Whether its category lists it without a search.
    listed: bool,
    target: Target,
    searched: Searched,
}

/// Everything that one inspection holds, in display order.
struct Index {
    snapshot: Rc<ConfigurationSnapshot>,
    client: String,
    kept: Kept,
    items: Vec<Item>,
}

pub(super) fn home(host: &mut Host<'_>, request: &Request, kept: &Kept) -> Response {
    let index = Index::read(host, request, kept, None)?;
    Ok(page("Configuration", "Name", index, |index, query| {
        if query.is_empty() {
            return index.categories(|_, _| true);
        }
        index.results(query)
    }))
}

fn category_page(name: &'static str, index: Rc<Index>) -> Outcome {
    let title = format!("Configuration / {name}");
    page(&title, "Setting", index, move |index, query| {
        let row = |found: Found| index.row(found.index);
        if query.is_empty() {
            let items = index.items.iter().enumerate();
            let items = items.filter(|(_, item)| item.listed && item.category == name);
            return limited(items.collect(), RESULTS, 0, |(item, _)| index.row(item));
        }
        let found = index.find(query, Some(name));
        if !found.is_empty() {
            return limited(found, RESULTS, 0, row);
        }
        let elsewhere = index.find(query, None);
        if elsewhere.is_empty() {
            return vec![];
        }
        let nothing = format!("Nothing in {name}. From all settings:");
        let mut rows = vec![status("status:elsewhere", nothing)];
        rows.extend(limited(elsewhere, RESULTS - 1, 0, row));
        rows
    })
}

/// The columns belong to the page, so categories and results share them.
fn page(
    title: &str,
    first: &str,
    index: Rc<Index>,
    rows: impl Fn(&Rc<Index>, &Query) -> Vec<Choice> + 'static,
) -> Outcome {
    let columns = [
        (first, Some(28), 2),
        ("Value", Some(20), 2),
        ("Set by", Some(8), 1),
        ("What it does", None, 3),
    ];
    let kept = index.kept.clone();
    let read = move |host: &mut Host<'_>, request: &Request, previous| {
        Index::read(host, request, &kept, previous)
    };
    table::searched(title, "", &columns, index, read, rows)
}

impl Index {
    fn read(
        host: &mut Host<'_>,
        request: &Request,
        kept: &Kept,
        previous: Option<Rc<Self>>,
    ) -> Result<Rc<Self>, Error> {
        let client = request.context.client_id.to_string();
        let snapshot = kept.inspection.read(host)?;
        if let Some(index) = previous
            && index.client == client
            && Rc::ptr_eq(&index.snapshot, &snapshot)
        {
            return Ok(index);
        }
        let mut index = Self::new(snapshot, client, kept.clone());
        index.add_removed(host)?;
        prepare_ids(index.items.iter_mut().map(|item| &mut item.id));
        Ok(Rc::new(index))
    }

    fn new(snapshot: Rc<ConfigurationSnapshot>, client: String, kept: Kept) -> Self {
        let inspection = Inspection::new(&snapshot, &client);
        let children = |name: &str| section::listed(&snapshot, &client, name);
        let mut sections: [Vec<Item>; 2] = Default::default();
        let (mut entries, mut bindings) = (vec![], vec![]);
        let known = text::SECTIONS.iter();
        let known =
            known.filter(|section| snapshot.sections.iter().any(|name| name == section.name));
        for section in known {
            let state = inspection.entry(&[section.name.to_owned()]);
            let children = children(section.name);
            let mut item = section_item(section, children, &state);
            if section.name == "themes" {
                // Yinz comes with hundreds of them.
                item.value = match themes::changed(&snapshot) {
                    0 => String::new(),
                    changed => format!("{changed} changed"),
                };
            }
            sections[usize::from(!section.first)].push(item);
            entries.extend(entry_items(section, children, &snapshot, &client));
            if section.name == "keybinds" {
                bindings.extend(binding_items(section, children));
            }
        }
        let plugins = children("plugins");
        // The options of a plugin apply only while the plugin is in the list.
        let has_plugin = |setting: &ConfigurationSetting| match &setting.full_path()[..] {
            [root, alias, _, ..] if root == "plugins" => {
                plugins.iter().any(|plugin| plugin.name == *alias)
            },
            _ => true,
        };
        let states = inspection.catalog();
        let settings = snapshot.catalog.iter().zip(&states);
        let settings = settings.filter(|(setting, _)| has_plugin(setting));
        let [mut items, later] = sections;
        items.extend(settings.map(|(setting, state)| setting_item(setting, state)));
        items.extend(later);
        items.extend(entries);
        items.extend(bindings);
        Self {
            snapshot: snapshot.clone(),
            client,
            kept,
            items,
        }
    }

    /// Add the entries that edits removed. Only a search shows them here.
    fn add_removed(&mut self, host: &mut Host<'_>) -> Result<(), Error> {
        let snapshot = self.snapshot.clone();
        let removals = snapshot.overrides.iter();
        // An edit of the whole section can leave entries out.
        let removals = removals.filter(|patch| patch.node.is_none() || patch.path == [REPEATS]);
        let removals = removals.map(|patch| &patch.path).chain(&snapshot.managed);
        let touched: BTreeSet<_> = removals.map(|path| &path[0]).collect();
        for section in &text::SECTIONS {
            // Every event has a row already, also without a plugin.
            if !touched.iter().any(|name| *name == section.name) || section.name == "hooks" {
                continue;
            }
            let opened = self.site(section).at(snapshot.clone(), 0)?;
            for removed in opened.removed(host) {
                let items = removed_items(section, &removed, &snapshot, &self.client);
                self.items.extend(items);
            }
        }
        Ok(())
    }

    fn site(&self, section: &'static text::Section) -> Site {
        Site {
            section,
            client: self.client.clone(),
            kept: self.kept.clone(),
        }
    }

    /// What the home page shows for a text.
    fn results(self: &Rc<Self>, query: &Query) -> Vec<Choice> {
        enum Line {
            Category(Choice),
            Item(usize),
        }
        let found = self.find(query, None);
        let start = self.categories(|name, _| query.starts(name));
        let holds = self.categories(|name, contains| {
            let others = text::synonyms(name).join(" ");
            !query.starts(name) && query.starts_words(&format!("{name} {contains} {others}"))
        });
        let count = |leads: fn(&Found) -> bool| found.iter().take_while(|one| leads(one)).count();
        // `Shell` is a setting before it is the start of a category.
        let exact = count(|one| one.group == NAMED && one.rank == 0);
        let named = count(|one| one.group == NAMED);
        let items = |items: &[Found]| {
            let items = items.iter().map(|one| Line::Item(one.index));
            items.collect::<Vec<_>>()
        };
        let mut lines = items(&found[..exact]);
        lines.extend(start.into_iter().map(Line::Category));
        lines.extend(items(&found[exact..named]));
        lines.extend(holds.into_iter().map(Line::Category));
        lines.extend(items(&found[named..]));
        limited(lines, RESULTS, 0, |line| match line {
            Line::Category(row) => row,
            Line::Item(item) => self.row(item),
        })
    }

    /// The categories that `shown` picks by their name and what they contain.
    fn categories(self: &Rc<Self>, shown: impl Fn(&str, &str) -> bool) -> Vec<Choice> {
        let mut rows = vec![];
        for (name, contains) in CATEGORIES {
            if !shown(name, contains) {
                continue;
            }
            let items = self.items.iter();
            let items = items.filter(|item| item.listed && item.category == name);
            let (mut any, mut changed) = (false, 0);
            for item in items {
                any = true;
                changed += usize::from(!["", "Default"].contains(&item.set_by));
            }
            if !any {
                continue;
            }
            let changed = match changed {
                0 => String::new(),
                changed => format!("{changed} changed"),
            };
            let id = format!("category:{name}");
            let index = self.clone();
            let mut row = action(&id, name, move |host, request| {
                let current = Index::read(host, &request, &index.kept, Some(index.clone()))?;
                Ok(category_page(name, current))
            });
            row.cells = Some(vec![name.into(), changed, String::new(), contains.into()]);
            rows.push(row);
        }
        rows
    }

    /// The best matches first.
    fn find(&self, query: &Query, category: Option<&str>) -> Vec<Found> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(_, item)| category.is_none_or(|name| item.category == name));
        let mut found: Vec<_> = items
            .filter_map(|(index, item)| {
                let (rank, inexact) = query.sort_key(&item.searched)?;
                Some(Found {
                    group: group(rank, item.kind),
                    rank,
                    kind: item.kind,
                    inexact,
                    index,
                })
            })
            .collect();
        found.sort_unstable();
        found
    }

    fn row(self: &Rc<Self>, item: usize) -> Choice {
        let shown = &self.items[item];
        let set_by = match &shown.target {
            Target::Position(section, indices) => self.entry_set_by(section.name, indices),
            Target::Key(section, [mode, index, _]) => {
                self.entry_set_by(section.name, &[*mode, *index])
            },
            _ => shown.set_by,
        };
        let index = self.clone();
        let mut row = action(&shown.id, &shown.label, move |host, request| {
            index.open(host, item, request.scope().view)
        });
        let cells = [&shown.label, &shown.value, set_by, &shown.help];
        row.cells = Some(cells.map(plain).into());
        row
    }

    fn entry_set_by(&self, section: &str, indices: &[usize]) -> &'static str {
        let mut children = section::listed(&self.snapshot, &self.client, section);
        let mut path = vec![section.to_owned()];
        for index in indices {
            let Some(child) = children.get(*index) else {
                return "";
            };
            path.push(key(child));
            children = &child.children;
        }
        entry_origin(&Inspection::new(&self.snapshot, &self.client).entry(&path))
    }

    /// `to` is the list that a finished write goes back to.
    fn open(&self, host: &mut Host<'_>, item: usize, to: u64) -> Response {
        let site = |section| self.site(section);
        match &self.items[item].target {
            Target::Setting(name) => {
                let draft = Draft::open(self.kept.inspection.read(host)?, &self.client, name)
                    .map_err(message)?;
                show(setting_form(&draft, &self.client, to)?)
            },
            Target::Section(section) => section::page(host, &site(section)),
            Target::Position(section, indices) => {
                let opened = site(section).at(self.unchanged(host)?, to)?;
                section::entry_page(host, &opened, indices)
            },
            Target::Key(section, indices) => {
                bindings::form(&site(section).at(self.unchanged(host)?, to)?, *indices)
            },
            Target::Removed(section, removed) => site(section).restore_page(host, removed, to),
        }
    }

    /// A newer configuration, if positions in this one still name the same entries.
    fn unchanged(&self, host: &mut Host<'_>) -> Result<Rc<ConfigurationSnapshot>, Error> {
        let fresh = self.kept.inspection.read(host)?;
        if fresh.revision == self.snapshot.revision {
            return Ok(fresh);
        }
        Err(message(
            "Configuration changed. Search again before selecting an entry.",
        ))
    }
}

fn setting_item(setting: &ConfigurationSetting, state: &State<'_>) -> Item {
    let value = match state.effective {
        Some(node) => shown(setting, node),
        None => default_text(setting),
    };
    let set_by = match state.origin {
        _ if repeats_default(setting, state) => "Default",
        Origin::Default => "Default",
        Origin::Saved => "Saved",
        Origin::Session => "Session",
    };
    let known = CATEGORIES.iter().any(|(name, _)| *name == setting.category);
    let category = if known { &setting.category } else { OTHER };
    let path = setting.full_path().join(" ");
    let names = [&[&*setting.name, &path], text::synonyms(&setting.name)].concat();
    Item {
        id: setting.name.clone(),
        kind: Kind::Setting,
        category: category.into(),
        label: setting.label.clone(),
        value,
        set_by,
        help: setting.help.clone(),
        listed: category != OTHER || state.configured.is_some(),
        target: Target::Setting(setting.name.clone()),
        searched: Searched::new(&setting.label, &names, &[category], &setting.help),
    }
}

/// Files that ship with Yinz fill the sections, so only changes from this palette count.
fn entry_origin(state: &State<'_>) -> &'static str {
    if state.overridden {
        "Session"
    } else if state.managed {
        "Saved"
    } else {
        ""
    }
}

fn section_item(section: &'static text::Section, children: &[Node], state: &State<'_>) -> Item {
    let value = match children {
        [] => "None".into(),
        modes if section.name == "keybinds" => {
            let bindings = modes.iter().flat_map(|mode| &mode.children);
            let bindings = bindings.filter(|node| node.name == "bind").count();
            count(bindings, "binding", "bindings")
        },
        hooks if section.name == "hooks" => {
            // Every event has an entry. An empty one starts no plugin.
            let used = |hook: &&Node| hook.arguments.iter().any(|plugin| plugin != "");
            match hooks.iter().filter(used).count() {
                0 => "None".into(),
                used => count(used, "event", "events"),
            }
        },
        entries => count(entries.len(), "entry", "entries"),
    };
    let names = [&[section.name], text::synonyms(section.name)].concat();
    Item {
        id: section.name.into(),
        kind: Kind::Section,
        category: section.category.into(),
        label: section.label.into(),
        value,
        set_by: entry_origin(state),
        help: section.help.into(),
        listed: true,
        target: Target::Section(section),
        searched: Searched::new(section.label, &names, &[section.category], section.help),
    }
}

fn entry_items<'a>(
    section: &'static text::Section,
    children: &'a [Node],
    snapshot: &'a ConfigurationSnapshot,
    client: &'a str,
) -> impl Iterator<Item = Item> + 'a {
    children.iter().enumerate().map(move |(index, child)| {
        let name = &child.name;
        let named = match section.name {
            "keybinds" => text::mode(name),
            "hooks" => text::hook(name),
            _ => None,
        };
        let own = match named {
            Some(named) => named.label,
            None if section.name == "context_menu" && name == "separator" => "Separator",
            None => name,
        };
        // What it is comes first on screen, but nobody looks for hundreds of themes with `theme`.
        let label = format!("{}: {own}", section.entry);
        let help = match (named, section.name) {
            (Some(named), _) => named.help.to_owned(),
            (_, "plugins" | "load_plugins" | "overlay_tab_plugins" | "plugin_text_sizes") => {
                Shown::new(snapshot, client, name).help.to_owned()
            },
            (_, "context_menu") if name == "separator" => SEPARATOR_HELP.to_owned(),
            (_, "context_menu") => action_help(child).to_owned(),
            (_, "themes") => match themes::uses(themes::nodes(snapshot, client), name) {
                used if used.is_empty() => used,
                used => format!("In use as {used}."),
            },
            _ => String::new(),
        };
        let keywords = [section.label, section.name];
        Item {
            id: format!("{}:{index}:{name}", section.name),
            kind: Kind::Entry,
            category: section.category.into(),
            value: match section.name {
                "load_plugins" => own_options(children, child).unwrap_or_default(),
                name => entry_value(name, child, |name| Shown::new(snapshot, client, name)),
            },
            set_by: "",
            listed: false,
            target: Target::Position(section, vec![index]),
            searched: Searched::new(own, &[name, &label], &keywords, &help)
                .with_variable_name((section.name == "env").then_some(name.as_str())),
            // Every row explains itself, if only by what its section is for. Hundreds of themes
            // would all say the same.
            help: if help.is_empty() && section.name != "themes" {
                section.help.into()
            } else {
                help
            },
            label,
        }
    })
}

/// What a list shows of an entry. Variables and options can hold secrets.
fn entry_value(section: &str, node: &Node, shown: impl Fn(&str) -> Shown) -> String {
    let own = Node {
        children: vec![],
        ..node.clone()
    };
    match section {
        "env" | "plugin_runners" => String::new(),
        "plugins" => {
            let source = ["location", "repo"].map(|name| node.properties.get(name)?.as_str());
            source.into_iter().flatten().next().unwrap_or("").into()
        },
        "keybinds" => {
            let bindings = node.children.iter().filter(|node| node.name == "bind");
            count(bindings.count(), "binding", "bindings")
        },
        "context_menu" => actions(node),
        "hooks" => match own.arguments.first().and_then(Value::as_str) {
            None | Some("") => "None".into(),
            Some(plugin) => shown(plugin).label,
        },
        _ => value(&own, false),
    }
}

/// A binding of several keys gives an item for each.
fn binding_items<'a>(
    section: &'static text::Section,
    modes: &'a [Node],
) -> impl Iterator<Item = Item> + 'a {
    let bindings = modes.iter().enumerate().flat_map(|(mode, node)| {
        let bindings = node.children.iter().enumerate();
        bindings.map(move |(index, binding)| (mode, node.name.as_str(), index, binding))
    });
    let bindings = bindings.filter(|(.., binding)| binding.name == "bind");
    bindings.flat_map(move |(mode, name, index, binding)| {
        let mode_label = text::mode(name).map_or(name, |mode| mode.label);
        // A binding that also leaves its mode does so after its main action.
        let help = action_help(binding);
        let keys = binding.arguments.iter().enumerate();
        keys.map(move |(chord, pressed)| {
            let binding = Node {
                arguments: vec![pressed.clone()],
                ..binding.clone()
            };
            let own = chords(&binding);
            let label = format!("{mode_label}: {own}");
            let value = actions(&binding);
            let mut keywords = vec!["keybinding", "key binding", "keybinds", "shortcut"];
            keywords.extend([name, mode_label, value.as_str()]);
            keywords.extend(binding.children.iter().map(|action| action.name.as_str()));
            Item {
                id: format!("keybinds:{mode}:{name}:{index}:{}", key(&binding)),
                kind: Kind::Binding,
                category: KEYBOARD.into(),
                searched: Searched::new(&own, &[&label], &keywords, help)
                    .with_chords(pressed.as_str().into_iter()),
                label,
                value,
                set_by: "",
                help: help.into(),
                listed: false,
                target: Target::Key(section, [mode, index, chord]),
            }
        })
    })
}

/// What an entry that is gone looked like, with its page to restore it.
fn removed_items(
    section: &'static text::Section,
    removed: &Removed,
    snapshot: &ConfigurationSnapshot,
    client: &str,
) -> Vec<Item> {
    let nodes = removed.node().cloned();
    let mut items: Vec<_> = match &removed.path[..] {
        [_, mode, _] => {
            let mode = Node {
                children: nodes.into_iter().collect(),
                ..bare(mode)
            };
            binding_items(section, &[mode]).collect()
        },
        _ => entry_items(section, nodes.as_slice(), snapshot, client).collect(),
    };
    for item in &mut items {
        item.id = removed.id(&item.id);
        item.label = removed.with_options(std::mem::take(&mut item.label));
        item.value = REMOVED.into();
        item.set_by = if removed.is_saved() {
            "Saved"
        } else {
            "Session"
        };
        item.target = Target::Removed(section, Box::new(removed.clone()));
        item.searched = std::mem::take(&mut item.searched).with_keyword(REMOVED);
    }
    items
}

/// What the main action of a binding or menu item does.
fn action_help(node: &Node) -> &'static str {
    let action = node.children.first();
    let action = action.and_then(|action| text::action(&action.name));
    action.map_or("", |action| action.help)
}

fn actions(node: &Node) -> String {
    let actions = node
        .children
        .iter()
        .filter(|child| !is_chord_node(&child.name));
    let actions: Vec<_> = actions.map(text::action_label).collect();
    actions.join(", ")
}
