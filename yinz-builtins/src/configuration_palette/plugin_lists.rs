//! Background plugins, overlay tabs and plugin text sizes. Each names plugins.

use super::{
    actions::bare,
    choice_field,
    format::{clip_marked, describe_values, entry_label},
    input, message,
    plugins::{self, changed_values, described, Settings, Shown},
    root_id,
    section::{put, Changed, Opened, Site},
    show,
    table::{self, Row},
    typed,
    write::Question,
};
use crate::configuration_drafts::{key, Draft, DraftNode, NodeId};
use serde_json::{json, Value};
use yinz_plugin_sdk::{
    palette::{self, escape_literal, Choice, Field, Response, Values},
    types::{configuration::Node, structured_render::TextScale},
    Error, Host,
};

/// A list shows at most this much of the options that tell two entries apart.
const OPTIONS_CHARS: usize = 80;

/// A section whose entries each name a plugin.
type EntryForm = fn(&Opened, &DraftNode) -> Response;
type NewForm = fn(&Opened, &str) -> Response;

fn add_row(site: &Site, label: &'static str, help: &str, form: NewForm) -> Row {
    let site = site.clone();
    Row::top("add", label, help, move |host, request| {
        let (site, to) = (site.clone(), request.scope().view);
        let title = site.title(&["choose a plugin"]);
        plugins::pick(host, &title, &site.clone(), move |host, name| {
            form(&site.open(host, to)?, name)
        })
    })
}

fn open_entry(
    site: &Site,
    name: String,
    form: EntryForm,
) -> impl Fn(&mut Host<'_>, palette::Request) -> Response + 'static {
    let site = site.clone();
    move |host, request| {
        let opened = site.open(host, request.scope().view)?;
        let entry = opened.entry(&name);
        form(
            &opened,
            entry.ok_or_else(|| message("The entry is no longer there"))?,
        )
    }
}

fn shown(opened: &Opened, name: &str) -> Shown {
    Shown::new(opened.draft.snapshot(), &opened.site.client, name)
}

pub(super) fn background(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        plugins::COLUMNS,
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            let help = "Choose a plugin to run without a pane.";
            rows.push(add_row(
                site,
                "Add background plugin…",
                help,
                new_background,
            ));
            let entries: Vec<_> = opened.entries().iter().map(DraftNode::node).collect();
            for (index, entry) in entries.iter().enumerate() {
                let name = &entry.name;
                let shown = shown(&opened, name);
                let options = own_options(&entries, entry);
                let label = match &options {
                    Some(options) => format!("{} ({options})", shown.label),
                    None => shown.label.clone(),
                };
                let earlier = entries[..index].iter().filter(|other| other.name == *name);
                // A selector like "2:foo" would otherwise name the second "foo".
                // Include the first ordinal too when a selector starts with a digit.
                let id = match earlier.count() {
                    0 if !name.starts_with(|c: char| c.is_ascii_digit()) => {
                        format!("plugin:{name}")
                    },
                    earlier => format!("plugin:{}:{name}", earlier + 1),
                };
                let (site, entry) = (site.clone(), entry.clone());
                rows.push(Row::entry(
                    &id,
                    &[&label, &shown.location, shown.help],
                    shown.searched(name),
                    move |host, request| {
                        let opened = site.open(host, request.scope().view)?;
                        let named: Vec<_> = named(opened.entries(), &entry.name).collect();
                        let same = named.iter().find(|other| other.node() == entry);
                        match (same, &named[..]) {
                            (Some(same), _) => background_form(host, &opened, same),
                            // Someone else can have changed the only entry of a plugin meanwhile.
                            (None, [only]) if options.is_none() => {
                                background_form(host, &opened, only)
                            },
                            _ => Err(message("The entry is no longer there")),
                        }
                    },
                ));
            }
            Ok(rows)
        },
    )
}

/// The entries for one plugin. Each of them has another folder or other options.
fn named<'a>(
    entries: &'a [DraftNode],
    name: &'a str,
) -> impl Iterator<Item = &'a DraftNode> + Clone {
    entries
        .iter()
        .filter(move |entry| entry.node().name == name)
}

/// What tells a background plugin from the others of the same name, if there are any: its options.
pub(super) fn own_options(entries: &[Node], entry: &Node) -> Option<String> {
    let same: Vec<_> = entries
        .iter()
        .filter(|other| other.name == entry.name)
        .collect();
    if same.len() < 2 {
        return None;
    }
    let texts: Vec<_> = same.iter().map(|entry| options_text(entry)).collect();
    let index = same.iter().position(|other| *other == entry)?;
    let own = &texts[index];
    // Hidden or long values can look the same.
    let alike = texts.iter().filter(|text| *text == own).count() > 1;
    Some(if alike {
        format!("{own}, {} of {}", index + 1, same.len())
    } else {
        own.clone()
    })
}

fn options_text(entry: &Node) -> String {
    let path = ["load_plugins".to_owned(), entry.name.clone()];
    let options = entry.children.iter().map(|option| {
        let label = entry_label(&path, &option.name);
        let path = [&path[..], std::slice::from_ref(&option.name)].concat();
        let value = describe_values(std::slice::from_ref(option), &path, false);
        format!("{label} {value}").trim_end().to_owned()
    });
    match options.collect::<Vec<_>>().join("; ").as_str() {
        "" => "no options".into(),
        options => clip_marked(options, OPTIONS_CHARS),
    }
}

fn new_background(opened: &Opened, name: &str) -> Response {
    let shown = shown(opened, name);
    let settings = Settings::new(&[]);
    let title = opened.site.title(&["add", &shown.label]);
    let new = format!("{} runs in the background", shown.label);
    let fields = settings.fields()?;
    let change = change_background(opened, None, bare(name), settings, move |_, _| new.clone());
    let mut form = opened.form(&title, fields, change);
    let mut lines = vec![shown.description()];
    if opened.entry(name).is_some() {
        lines.push("It is in the list already. This adds it again with other options.".into());
    }
    form.description = escape_literal(&lines.join("\n"));
    show(form)
}

pub(super) fn background_form(host: &mut Host<'_>, opened: &Opened, entry: &DraftNode) -> Response {
    let opened = &opened.compared(host);
    let node = entry.node();
    let shown = shown(opened, &node.name);
    let settings = Settings::new(&node.children);
    let mut buttons = vec![opened.remove_button(entry.id(), &shown.label, None)];
    if !settings.is_simple() {
        buttons.push(opened.advanced_button(entry.id())?);
    }
    let title = opened.site.title(&[&shown.label]);
    let fields = settings.fields()?;
    let label = shown.label.clone();
    let change = change_background(opened, Some(entry.id()), node, settings, move |old, new| {
        let what = changed_values(old, new);
        what.map_or_else(|| label.clone(), |what| format!("{label}: {what}"))
    });
    let form = opened.entry_form(
        entry.id(),
        &title,
        &shown.description(),
        fields,
        buttons,
        change,
    );
    show(form?)
}

/// `id` is the entry that the page shows, or nothing for a new one. `text` says what a change
/// from one entry to another did.
fn change_background(
    opened: &Opened,
    id: Option<NodeId>,
    node: Node,
    settings: Settings,
    text: impl Fn(&Node, &Node) -> String + 'static,
) -> impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static {
    let listed = named(opened.entries(), &node.name).count();
    // The saved entry that this one takes the place of, if that is certain.
    let saved = id.and_then(|_| opened.saved_form(&node));
    let label = shown(opened, &node.name).label;
    move |draft, values| {
        let new = Node {
            children: settings.read(values)?,
            ..node.clone()
        };
        let mut changed = Changed::new(text(&node, &new));
        let root = root_id(draft)?;
        if let Some(id) = id.filter(|id| draft.entry(*id).is_ok()) {
            replace(draft, id, new)?;
            return Ok(changed);
        }
        // A new entry, or one that the session has and the saved configuration may not have.
        let others: Vec<_> = named(draft.entry(root).map_err(message)?.children(), &node.name)
            .map(|other| (other.id(), other.node()))
            .collect();
        if others.iter().any(|(_, other)| *other == new) {
            return Ok(changed);
        }
        if others.is_empty() {
            put(draft, root, None, new)?;
            return Ok(changed);
        }
        let old = others
            .iter()
            .find(|(_, other)| Some(other) == saved.as_ref());
        match old {
            Some((old, was)) => {
                if listed > 1 || others.len() > 1 {
                    let title = format!("{label} is saved with other options. Replace them?");
                    let was = format!("Saved: {}", options_text(was));
                    changed.question = Question::new(&title, vec![was])?;
                }
                replace(draft, *old, new)?;
            },
            None => drop(draft.insert_beside(root, new).map_err(message)?),
        }
        Ok(changed)
    }
}

pub(super) fn replace(draft: &mut Draft, id: NodeId, new: Node) -> Result<(), Error> {
    if draft.entry(id).map_err(message)?.node() == new {
        return Ok(());
    }
    let change = draft.stage_replace(id, new).map_err(message)?;
    draft.apply(change, true).map_err(message)?;
    Ok(())
}

pub(super) fn overlay(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[
            ("Tab", Some(24), 2),
            ("Plugin", Some(24), 2),
            ("What it does", None, 3),
        ],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            let help = "Choose the plugin that the tab shows.";
            rows.push(add_row(site, "Add overlay tab…", help, new_overlay));
            for entry in opened.entries() {
                let node = entry.node();
                let shown = shown(&opened, &node.name);
                rows.push(Row::entry(
                    &format!("plugin:{}", node.name),
                    &[&tab_label(&node), &shown.label, shown.help],
                    shown.searched(&tab_label(&node)),
                    open_entry(site, key(&node), overlay_form),
                ));
            }
            Ok(rows)
        },
    )
}

fn tab_label(node: &Node) -> String {
    let label = node.properties.get("label").and_then(Value::as_str);
    label.unwrap_or(&node.name).to_owned()
}

fn label_field(label: &str) -> Result<Field, Error> {
    let help = "Required. Short text on the tab.";
    input(palette::text, "label", "Tab name", label, help)
}

fn new_overlay(opened: &Opened, name: &str) -> Response {
    let shown = shown(opened, name);
    let title = opened.site.title(&["add", &shown.label]);
    let places = Places::new(opened, None);
    let fields = vec![label_field("")?, places.field(None)?];
    let mut form = opened.form(&title, fields, change_overlay(bare(name), places));
    form.description = described(&shown);
    show(form)
}

pub(super) fn overlay_form(opened: &Opened, entry: &DraftNode) -> Response {
    let node = entry.node();
    let shown = shown(opened, &node.name);
    let label = tab_label(&node);
    let places = Places::new(opened, Some(entry));
    let fields = vec![label_field(&label)?, places.field(None)?];
    let title = opened.site.title(&[&label]);
    let buttons = vec![opened.remove_button(entry.id(), &label, None)];
    let change = change_overlay(node, places);
    let form = opened.entry_form(
        entry.id(),
        &title,
        &shown.description(),
        fields,
        buttons,
        change,
    );
    show(form?)
}

fn change_overlay(
    node: Node,
    places: Places,
) -> impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static {
    move |draft, values| {
        let label = typed(values, "label");
        if label.is_empty() {
            return Err(message("Tab name is required"));
        }
        let mut new = node.clone();
        new.properties.insert("label".into(), json!(label));
        let root = root_id(draft)?;
        put(draft, root, Some(&node.name), new)?;
        let moved = draft.root().and_then(|root| {
            let mut entries = root.children().iter();
            entries.find(|entry| entry.node().name == node.name)
        });
        if let Some(id) = moved.map(DraftNode::id) {
            places.apply(draft, id, values)?;
        }
        Ok(Changed::new(format!("Overlay tab {label}")))
    }
}

/// A field for the place of an entry in an ordered section.
#[derive(Clone)]
pub(super) struct Places {
    /// The other entries, in order.
    others: Vec<String>,
    /// How many of them come before this one.
    now: usize,
}

const FIRST: &str = "First";

impl Places {
    /// A new entry goes to the end.
    pub fn new(opened: &Opened, entry: Option<&DraftNode>) -> Self {
        let entries = opened.entries();
        let same = |other: &DraftNode| entry.is_some_and(|entry| entry.id() == other.id());
        let others = entries.iter().filter(|other| !same(other));
        let others: Vec<_> = others.map(|other| place_label(&other.node())).collect();
        let now = entries.iter().position(same).unwrap_or(others.len());
        Self { others, now }
    }

    /// Several entries can have the same label, so each option has its number.
    fn options(&self) -> Vec<String> {
        let after = self.others.iter().enumerate();
        let after = after.map(|(index, label)| format!("{}. After {label}", index + 2));
        std::iter::once(FIRST.to_owned()).chain(after).collect()
    }

    /// `typed` is what the user chose before going to another page.
    pub fn field(&self, typed: Option<&String>) -> Result<Field, Error> {
        let options = self.options();
        let typed = typed.filter(|typed| options.contains(typed));
        let initial = typed.unwrap_or(&options[self.now]).clone();
        choice_field("place", "Position", options, &initial)
    }

    pub fn apply(&self, draft: &mut Draft, id: NodeId, values: &Values) -> Result<(), Error> {
        let options = self.options();
        let wanted = values.get("place");
        let index = wanted.and_then(|text| options.iter().position(|option| option == text));
        let root = root_id(draft)?;
        let last = draft.entry(root).map_err(message)?.children().len() - 1;
        let index = index.unwrap_or(self.now).min(last);
        draft.move_child(root, id, index).map_err(message)
    }
}

fn place_label(node: &Node) -> String {
    match node.name.as_str() {
        "separator" => "the line".into(),
        _ => super::format::plain(&tab_label(node)),
    }
}

pub(super) fn text_sizes(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[
            ("Plugin", Some(24), 2),
            ("Text size", Some(16), 1),
            ("What it does", None, 3),
        ],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            let help = "Others use the normal size, and the bars use 80%.";
            rows.push(add_row(site, "Add plugin text size…", help, new_text_size));
            for entry in opened.entries() {
                let node = entry.node();
                let shown = shown(&opened, &node.name);
                rows.push(Row::entry(
                    &format!("plugin:{}", node.name),
                    &[&shown.label, &size_label(&node), shown.help],
                    shown.searched(&node.name),
                    open_entry(site, key(&node), text_size_form),
                ));
            }
            Ok(rows)
        },
    )
}

/// The label and the stored value of a size.
fn size(scale: TextScale) -> (String, String) {
    let percent = format!("{}%", scale.percent());
    match scale {
        TextScale::COMPACT => (format!("{percent} (compact)"), "compact".into()),
        TextScale::NORMAL => (format!("{percent} (normal)"), "normal".into()),
        _ => (percent.clone(), percent),
    }
}

fn size_label(node: &Node) -> String {
    let stored = node
        .arguments
        .first()
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut sizes = TextScale::all().map(|scale| (scale.percent(), size(scale)));
    let known = sizes.find(|(percent, (_, value))| {
        value == stored || stored.trim_end_matches('%') == percent.to_string()
    });
    known.map_or_else(|| stored.to_owned(), |(_, (label, _))| label)
}

fn size_field(now: &str) -> Result<Field, Error> {
    let mut options: Vec<_> = TextScale::all().map(|scale| size(scale).0).collect();
    if !options.iter().any(|option| option == now) {
        options.insert(0, now.into());
    }
    choice_field("size", "Text size", options, now)
}

/// What the plugin is, and what its size does if that is not the same for every plugin.
fn size_description(shown: &Shown) -> String {
    let mut lines = vec![shown.description()];
    if shown.location == "yinz:tab-bar" {
        lines.push("The other bars and pane titles follow it.".into());
    }
    if ["yinz:tab-bar", "yinz:status-bar", "yinz:compact-bar"].contains(&shown.location.as_str()) {
        lines.push("A bar with one row stays at 100% or less.".into());
    }
    lines.join("\n")
}

fn new_text_size(opened: &Opened, name: &str) -> Response {
    let shown = shown(opened, name);
    let title = opened.site.title(&["add", &shown.label]);
    let fields = vec![size_field(&size(TextScale::NORMAL).0)?];
    let mut form = opened.form(&title, fields, change_size(bare(name), shown.label.clone()));
    form.description = opened.describe([size_description(&shown)]);
    show(form)
}

pub(super) fn text_size_form(opened: &Opened, entry: &DraftNode) -> Response {
    let node = entry.node();
    let shown = shown(opened, &node.name);
    let title = opened.site.title(&[&shown.label]);
    let fields = vec![size_field(&size_label(&node))?];
    let buttons: Vec<Choice> = vec![opened.remove_button(entry.id(), &shown.label, None)];
    let change = change_size(node, shown.label.clone());
    let form = opened.entry_form(
        entry.id(),
        &title,
        &size_description(&shown),
        fields,
        buttons,
        change,
    );
    show(form?)
}

fn change_size(
    node: Node,
    label: String,
) -> impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static {
    move |draft, values| {
        let text = values.get("size").map_or("", String::as_str);
        let chosen = TextScale::all().map(size).find(|(label, _)| label == text);
        let mut new = node.clone();
        if let Some((shown, value)) = chosen
            && shown != size_label(&node)
        {
            new.arguments = vec![json!(value)];
        }
        let root = root_id(draft)?;
        put(draft, root, Some(&node.name), new)?;
        Ok(Changed::new(format!("{label}: {text}")))
    }
}
