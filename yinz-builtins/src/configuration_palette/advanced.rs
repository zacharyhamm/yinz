//! Edits any section as a tree of entries with values. The changes stay in a draft, which its
//! review page writes. The draft outlasts these pages.

use super::{
    actions::{bare, ordinal, ActionFields},
    bindings::pick_action,
    choice_field, confirm, form,
    format::{
        chords, clip_marked, count, describe_values, entry_label, plain, scalar, scalar_text,
    },
    input, message, plugins, root_id,
    search::Searched,
    section::{change_lines, left_out_lines, Changed, Site},
    show,
    table::{self, Row},
    text::{self, words},
    typed,
    write::{back, write_form, Prepare, Write, NO_CHANGE},
    InputField,
};
use crate::{
    configuration_drafts::{key, Draft, DraftNode, NodeId, Scalar},
    session_palette::single_line,
};
use serde_json::{json, Value};
use std::{cell::RefCell, rc::Rc};
use yinz_plugin_sdk::{
    palette::{self, escape_literal, Field, Form, Outcome, Response, Values},
    types::configuration::{ConfigurationSnapshot, Destination, Node},
    Error,
};

/// More fields than this open from a list, one per page. The host takes no more on one form.
pub(super) const FORM_FIELDS: usize = 16;
const VALUE_CHARS: usize = 80;
const KEEP: &str = "Keep in draft";
const TEXT: &str = "Text";
const NUMBER: &str = "Number";
const SWITCH: &str = "Enabled or Disabled";

/// The draft of one section. Never hold a borrow across a host call.
pub(super) struct Advanced {
    model: RefCell<Draft>,
}

impl Advanced {
    pub fn new(draft: Draft) -> Self {
        Self {
            model: RefCell::new(draft),
        }
    }

    pub fn has_edits(&self) -> bool {
        self.model.borrow().has_edits()
    }

    /// Carry the draft over to a newer configuration. One that changes the same values stays as
    /// it is, so that its review asks about them.
    pub fn refresh(&self, fresh: &Rc<ConfigurationSnapshot>) {
        let mut draft = self.model.borrow_mut();
        if draft.snapshot().revision == fresh.revision {
            return;
        }
        if let Ok(rebased) = draft.rebase(fresh.clone())
            && matches!(rebased.newer(&Destination::Permanent), Ok(newer) if newer.is_empty())
        {
            *draft = rebased.accept();
        }
    }

    /// How many changes wait for a review.
    pub fn changes(&self) -> usize {
        self.model.borrow().change_list().len()
    }

    pub fn root(&self) -> Result<NodeId, Error> {
        root_id(&self.model.borrow())
    }

    /// The entry at a path that another draft of the same section has. If several entries have
    /// this path, only one with the same values as `entry` is sure to be the right one.
    pub fn find(&self, path: &[String], entry: &Node) -> Result<NodeId, Error> {
        let draft = self.model.borrow();
        let mut found: Vec<_> = draft.root().into_iter().collect();
        for part in path.iter().skip(1) {
            let children = found.into_iter().flat_map(DraftNode::children);
            found = children
                .filter(|child| key(&child.node()) == *part)
                .collect();
        }
        let same = found.iter().find(|node| node.node() == *entry);
        let node = same.or(found.first().filter(|_| found.len() == 1));
        let node = node
            .ok_or_else(|| message("The draft of the advanced editor no longer has this entry"))?;
        Ok(node.id())
    }

    fn entry(&self, id: NodeId) -> Result<(Vec<String>, Node), Error> {
        let draft = self.model.borrow();
        let node = draft.entry(id).map_err(message)?.node();
        Ok((draft.path(id).map_err(message)?, node))
    }
}

/// What every page of one advanced editor shares.
#[derive(Clone)]
pub(super) struct Pages {
    site: Site,
    draft: Rc<Advanced>,
    /// The page of the section, where a finished review goes back to.
    home: u64,
}

/// What an entry is, by its path.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Section,
    /// The host has a fixed set of these.
    Mode,
    Hook,
    Binding,
    MenuItem,
    Action,
    Other,
}

fn kind(path: &[String]) -> Kind {
    match (path[0].as_str(), path.len()) {
        (_, 1) => Kind::Section,
        ("keybinds", 2) => Kind::Mode,
        ("keybinds", 3) => Kind::Binding,
        ("keybinds", 4) | ("context_menu", 3) => Kind::Action,
        ("context_menu", 2) => Kind::MenuItem,
        ("hooks", 2) => Kind::Hook,
        _ => Kind::Other,
    }
}

/// Whether the order of the entries in it means something.
fn ordered(path: &[String]) -> bool {
    match kind(path) {
        Kind::Section => ["context_menu", "overlay_tab_plugins"].contains(&path[0].as_str()),
        Kind::Binding | Kind::MenuItem => true,
        _ => false,
    }
}

/// Whether the entry is a key binding or a menu item with something to run.
fn holds_actions(path: &[String], node: &Node) -> bool {
    match kind(path) {
        Kind::Binding => true,
        Kind::MenuItem => node.name != "separator",
        _ => false,
    }
}

/// Entries whose name says what they are, so that another name would be another entry.
fn fixed_name(path: &[String], snapshot: &ConfigurationSnapshot) -> bool {
    let name = path[path.len() - 1].as_str();
    match kind(path) {
        Kind::Section | Kind::Mode | Kind::Hook | Kind::Binding | Kind::Action => true,
        Kind::MenuItem => name == "separator",
        Kind::Other => {
            let parent = &path[..path.len() - 1];
            let known = snapshot.action_children.get(&parent[parent.len() - 1]);
            let known = known.filter(|_| kind(parent) == Kind::Action);
            known.is_some_and(|known| known.iter().any(|child| child.name == name))
                || path.len() == 3 && ["cwd", "env"].contains(&name)
        },
    }
}

impl Pages {
    pub fn new(site: &Site, draft: &Rc<Advanced>, home: u64) -> Self {
        Self {
            site: site.clone(),
            draft: draft.clone(),
            home,
        }
    }

    fn title(&self, path: &[String]) -> String {
        let labels = (1..path.len()).map(|index| match path[index].as_str() {
            "" | "bind" => "new entry".into(),
            name => entry_label(&path[..index], name),
        });
        let labels: Vec<_> = std::iter::once("advanced".to_owned())
            .chain(labels)
            .collect();
        let labels: Vec<_> = labels.iter().map(String::as_str).collect();
        self.site.title(&labels)
    }

    /// The page at `to` counts the changes.
    fn kept(to: u64) -> Outcome {
        back(to, "Kept in the draft")
    }

    /// The rows of the page of an entry. `up` is the list that shows the entry.
    fn rows(&self, id: NodeId, up: u64) -> Result<Vec<Row>, Error> {
        let (path, node) = self.draft.entry(id)?;
        let kind = kind(&path);
        let mut rows = vec![];
        let mut unsaved = self.site.unsaved_rows(Some(self.home));
        if kind == Kind::Section {
            rows.append(&mut unsaved);
        }
        // The host sets those of the section itself.
        if kind != Kind::Section && !self.values(&path, &node)?.is_empty() {
            let pages = self.clone();
            let own = clip_marked(&own_values(&path, &node), VALUE_CHARS);
            rows.push(Row::top(
                "edit",
                "Edit values…",
                &escape_literal(&own),
                move |_, request| pages.edit(id, request.scope().view, up),
            ));
        }
        if let Some(add) = self.add_row(id, &path, &node) {
            rows.push(add);
        }
        // Enter on the page of an entry edits it, also after a change.
        rows.append(&mut unsaved);
        if kind == Kind::Other || kind == Kind::Action && text::action(&node.name).is_none() {
            let pages = self.clone();
            let help = "For values that the form does not have yet.";
            rows.push(Row::bottom(
                "add-value",
                "Add value…",
                help,
                move |_, request| pages.add_value(id, request.scope().view),
            ));
            if !node.arguments.is_empty() || !node.properties.is_empty() {
                let pages = self.clone();
                rows.push(Row::bottom(
                    "remove-value",
                    "Remove value…",
                    "Choose a value to take out of this entry.",
                    move |_, request| pages.remove_value(id, request.scope().view),
                ));
            }
        }
        for (index, child) in node.children.iter().enumerate() {
            rows.push(self.child_row(id, &path, index, child));
        }
        let parent = &path[..path.len() - 1];
        if !parent.is_empty() && ordered(parent) {
            let moves = [("up", "Move earlier", -1), ("down", "Move later", 1)];
            rows.extend(moves.map(|(row, label, by)| {
                let pages = self.clone();
                Row::bottom(row, label, "", move |_, request| {
                    pages.move_entry(id, by, request.scope().view)
                })
            }));
        }
        if ![Kind::Section, Kind::Mode, Kind::Hook].contains(&kind) {
            let pages = self.clone();
            let help = "Take it out of the draft, with everything in it.";
            rows.push(Row::bottom(
                "remove",
                "Remove entry…",
                help,
                move |_, _| pages.remove(id, up),
            ));
        }
        Ok(rows)
    }

    fn child_row(&self, parent: NodeId, path: &[String], index: usize, child: &Node) -> Row {
        let mut path = path.to_vec();
        path.push(key(child));
        let label = entry_label(&path[..path.len() - 1], &path[path.len() - 1]);
        let value = row_value(&path, child);
        let pages = self.clone();
        Row::entry(
            &format!("entry:{index}"),
            &[&label, &value],
            Searched::new(&label, &[&child.name], &[&value], ""),
            move |_, request| {
                // The list was read before this. Another page can have changed the draft.
                let id = pages
                    .draft
                    .model
                    .borrow()
                    .entry(parent)
                    .map_err(message)?
                    .children()
                    .get(index)
                    .map(|child| child.id());
                let id = id.ok_or_else(|| message("The entry is no longer there"))?;
                page(&pages, id, request.scope().view)
            },
        )
    }

    fn values(&self, path: &[String], node: &Node) -> Result<EntryFields, Error> {
        let draft = self.draft.model.borrow();
        let snapshot = draft.snapshot();
        if kind(path) == Kind::Action && text::action(&node.name).is_some() {
            let plugins = plugins::names(snapshot, &self.site.client);
            return Ok(EntryFields::Action(ActionFields::new(
                node, snapshot, plugins,
            )));
        }
        let named = !fixed_name(path, snapshot);
        Ok(EntryFields::Plain(slots(path, node, named)))
    }

    fn edit(&self, id: NodeId, to: u64, up: u64) -> Response {
        let (path, node) = self.draft.entry(id)?;
        self.values_page(Place::At(id), &path, node, to, up)
    }

    /// The form for the values of an entry, or a list of them if there are too many.
    fn values_page(&self, place: Place, path: &[String], node: Node, to: u64, up: u64) -> Response {
        let title = match place {
            Place::At(_) => format!("{} / values", self.title(path)),
            Place::Below(_) => self.title(path),
        };
        let values = self.values(path, &node)?;
        let fields = values.fields(&node)?;
        if let Place::At(id) = place
            && fields.len() > FORM_FIELDS
        {
            return Ok(self.field_list(id, &title, up));
        }
        let pages = self.clone();
        let mut form = form(&title, fields, move |_, request| {
            let typed = request.values.unwrap_or_default();
            pages.keep(place, values.read(&node, &typed)?, to, up)
        });
        form.submit_label = KEEP.into();
        show(form)
    }

    fn field_list(&self, id: NodeId, title: &str, up: u64) -> Outcome {
        let (pages, heading) = (self.clone(), title.to_owned());
        table::list(title, "", &[("Value", None, 1)], move |_, _| {
            let (path, node) = pages.draft.entry(id)?;
            let values = Rc::new(pages.values(&path, &node)?);
            let rows = values.fields(&node)?.into_iter().map(|field| {
                let (pages, values, label) = (pages.clone(), values.clone(), field_label(&field));
                let (name, title) = (field.id().to_owned(), format!("{heading} / {label}"));
                let searched = Searched::new(&label, &[], &[], "");
                Row::entry(&name, &[&label], searched, move |_, request| {
                    let (pages, values) = (pages.clone(), values.clone());
                    let to = request.scope().view;
                    let mut form = form(&title, vec![field.clone()], move |_, request| {
                        let typed = request.values.unwrap_or_default();
                        let node = pages.draft.entry(id)?.1;
                        pages.keep(Place::At(id), values.read(&node, &typed)?, to, up)
                    });
                    form.submit_label = KEEP.into();
                    show(form)
                })
            });
            Ok(rows.collect())
        })
    }

    /// Put an entry into the draft, after asking about another entry that it replaces.
    fn keep(&self, place: Place, node: Node, to: u64, up: u64) -> Response {
        let (change, path, to) = {
            let mut draft = self.draft.model.borrow_mut();
            let (change, parent, to) = match place {
                Place::Below(parent) => {
                    let end = draft.entry(parent).map_err(message)?.children().len();
                    (draft.stage_insert(parent, end, node.clone()), parent, to)
                },
                Place::At(id) => {
                    let old = draft.entry(id).map_err(message)?.node();
                    if old == node {
                        return Ok(back(to, NO_CHANGE));
                    }
                    let same_key = key(&old) == key(&node);
                    if same_key && old.children == node.children {
                        let fields = draft.replace_fields(id, node.arguments, node.properties);
                        fields.map_err(message)?;
                        drop(draft);
                        return Ok(Self::kept(to));
                    }
                    let parent = draft.parent(id).map_err(message)?;
                    // The page of a renamed entry has the old name in its title.
                    let to = if same_key { to } else { up };
                    (draft.stage_replace(id, node.clone()), parent, to)
                },
            };
            let mut path = draft.path(parent).map_err(message)?;
            path.push(key(&node));
            (change.map_err(message)?, path, to)
        };
        let name = entry_label(&path[..path.len() - 1], &path[path.len() - 1]);
        let old: Vec<_> = change
            .collisions()
            .iter()
            .map(|(_, node)| node.clone())
            .collect();
        let question = Changed::new(String::new())
            .replacing(&name, &path, &old)?
            .question;
        // A new binding or menu item still needs an action.
        let opens = matches!(place, Place::Below(_)) && holds_actions(&path, &node);
        let pages = self.clone();
        let finish = move || {
            let applied = pages.draft.model.borrow_mut().apply(change.clone(), true);
            let id = applied.map_err(message)?;
            let mut outcome = Pages::kept(to);
            if opens
                && let Outcome::Return { view, .. } = &mut outcome
                && let Outcome::View(page) = page(&pages, id, to)?
            {
                *view = Some(page);
            }
            Ok(outcome)
        };
        match question {
            Some(question) => show(question.form(move |_| finish())),
            None => finish(),
        }
    }

    fn add_row(&self, id: NodeId, path: &[String], node: &Node) -> Option<Row> {
        let pages = self.clone();
        let row = |label: &str, help: &str, run: fn(&Pages, NodeId, u64) -> Response| {
            let pages = pages.clone();
            Row::top("add", label, help, move |_, request| {
                run(&pages, id, request.scope().view)
            })
        };
        match kind(path) {
            Kind::MenuItem if node.name == "separator" => None,
            _ if holds_actions(path, node) => Some(row(
                "Add action…",
                "Several actions run one after the other.",
                Pages::add_action,
            )),
            _ => {
                let label = match &self.templates(path, node)[..] {
                    [] => return None,
                    [only] => format!("Add {}…", only.label.to_lowercase()),
                    _ => "Add entry…".into(),
                };
                Some(row(&label, "", Pages::add_entry))
            },
        }
    }

    fn add_action(&self, parent: NodeId, to: u64) -> Response {
        let (path, _) = self.draft.entry(parent)?;
        let title = format!("{} / choose an action", self.title(&path));
        let pages = self.clone();
        Ok(pick_action(&title, &self.site, move |_, name| {
            pages.new_entry(parent, &path, &bare(name), to)
        }))
    }

    fn add_entry(&self, parent: NodeId, to: u64) -> Response {
        let (path, node) = self.draft.entry(parent)?;
        let templates = self.templates(&path, &node);
        if let [template] = &templates[..] {
            return self.new_entry(parent, &path, &template.node, to);
        }
        let title = format!("{} / choose an entry", self.title(&path));
        let pages = self.clone();
        Ok(table::list(
            &title,
            "",
            &[("Entry", None, 1)],
            move |_, _| {
                let rows = templates.iter().enumerate().map(|(index, template)| {
                    let (pages, node, path) = (pages.clone(), template.node.clone(), path.clone());
                    Row::entry(
                        &format!("template:{index}"),
                        &[&template.label],
                        Searched::new(&template.label, &[&template.node.name], &[], ""),
                        move |_, _| pages.new_entry(parent, &path, &node, to),
                    )
                });
                Ok(rows.collect())
            },
        ))
    }

    /// Ask for the values of a new entry, if it has any.
    fn new_entry(&self, parent: NodeId, path: &[String], node: &Node, to: u64) -> Response {
        let mut path = path.to_vec();
        path.push(node.name.clone());
        let place = Place::Below(parent);
        if self.values(&path, node)?.is_empty() {
            return self.keep(place, node.clone(), to, to);
        }
        self.values_page(place, &path, node.clone(), to, to)
    }

    /// What this entry can hold and does not hold yet. A blank name or value is for the user.
    fn templates(&self, path: &[String], node: &Node) -> Vec<Template> {
        let has = |name: &str| node.children.iter().any(|child| child.name == name);
        let entry = |name: &str, label: &str, arguments: Vec<Value>| Template {
            label: label.into(),
            node: Node {
                arguments,
                ..bare(name)
            },
        };
        let blank = || vec![json!("")];
        let with = |label: &str, arguments, properties: &[&str]| {
            let mut template = entry("", label, arguments);
            let properties = properties
                .iter()
                .map(|name| ((*name).to_owned(), json!("")));
            template.node.properties = properties.collect();
            template
        };
        let missing = |table: &[text::Named], arguments: Vec<Value>| -> Vec<Template> {
            let missing = table.iter().filter(|named| !has(named.name));
            missing
                .map(|named| entry(named.name, named.label, arguments.clone()))
                .collect()
        };
        let folder = (!has("cwd")).then(|| entry("cwd", "Folder", blank()));
        let kind = kind(path);
        match path[0].as_str() {
            "keybinds" if kind == Kind::Section => missing(&text::MODES, vec![]),
            "keybinds" if kind == Kind::Mode => vec![entry("bind", "Key binding", blank())],
            "hooks" if kind == Kind::Section => missing(&text::HOOKS, blank()),
            "context_menu" if kind == Kind::Section => {
                vec![
                    with("Menu item", vec![], &[]),
                    entry("separator", "Separator", vec![]),
                ]
            },
            "env" if kind == Kind::Section => vec![with("Variable", blank(), &[])],
            "plugins" if kind == Kind::Section => vec![
                with("Plugin", vec![], &["location"]),
                with("Plugin from Git", vec![], &["repo", "entrypoint"]),
            ],
            "plugin_runners" if kind == Kind::Section => {
                vec![with("Plugin runner", blank(), &[])]
            },
            "load_plugins" if kind == Kind::Section => vec![with("Plugin", vec![], &[])],
            "overlay_tab_plugins" if kind == Kind::Section => {
                vec![with("Plugin", vec![], &["label"])]
            },
            "plugin_text_sizes" if kind == Kind::Section => vec![with("Plugin", blank(), &[])],
            "plugins" | "load_plugins" | "hooks" if path.len() == 2 => folder
                .into_iter()
                .chain([with("Option", blank(), &[])])
                .collect(),
            // An option is one value.
            "plugins" | "load_plugins" | "hooks" => vec![],
            "plugin_runners" if path.len() == 2 => {
                let environment = (!has("env")).then(|| entry("env", "Environment", vec![]));
                environment.into_iter().collect()
            },
            "plugin_runners" if path.len() == 3 => vec![with("Variable", blank(), &[])],
            "overlay_tab_plugins" | "plugin_text_sizes" | "env" => vec![],
            _ if kind == Kind::Action => {
                let draft = self.draft.model.borrow();
                let known = draft.snapshot().action_children.get(&node.name);
                let known = known
                    .into_iter()
                    .flatten()
                    .filter(|child| !has(&child.name));
                let known = known.map(|child| {
                    entry(
                        &child.name,
                        &entry_label(path, &child.name),
                        child.arguments.clone(),
                    )
                });
                let mut known: Vec<_> = known.collect();
                if node.name.contains("Plugin") || known.is_empty() {
                    known.push(with("Option", blank(), &[]));
                }
                known
            },
            _ => vec![with("Entry", blank(), &[])],
        }
    }

    fn add_value(&self, id: NodeId, to: u64) -> Response {
        let (path, _) = self.draft.entry(id)?;
        let kinds = [TEXT, NUMBER, SWITCH].map(String::from);
        let fields = vec![
            input(
                palette::text,
                "name",
                "Name",
                "",
                "Leave empty for a value without a name.",
            )?,
            choice_field("type", "Type", kinds.into(), TEXT)?,
            input(palette::multiline, "value", "Value", "", "")?,
        ];
        let pages = self.clone();
        let title = format!("{} / add value", self.title(&path));
        let mut form = form(&title, fields, move |_, request| {
            let values = request.values.unwrap_or_default();
            let text = values.get("value").map_or("", String::as_str);
            let value = match values.get("type").map_or("", String::as_str) {
                NUMBER => parse_value(text, &json!(0), "Value")?,
                SWITCH => match text.trim().to_lowercase().as_str() {
                    "enabled" | "true" => json!(true),
                    "disabled" | "false" => json!(false),
                    _ => return Err(message("Value takes Enabled or Disabled")),
                },
                _ => json!(text),
            };
            let (_, mut node) = pages.draft.entry(id)?;
            match typed(&values, "name") {
                "" => node.arguments.push(value),
                name if node.properties.contains_key(name) => {
                    return Err(message(format!(
                        "Name: the entry already has a value called {name}"
                    )));
                },
                name => drop(node.properties.insert(name.into(), value)),
            }
            pages.keep(Place::At(id), node, to, to)
        });
        form.submit_label = KEEP.into();
        show(form)
    }

    fn remove_value(&self, id: NodeId, to: u64) -> Response {
        let (path, node) = self.draft.entry(id)?;
        let slots: Vec<_> = slots(&path, &node, false);
        let labels: Vec<_> = slots.iter().map(|slot| slot.label.clone()).collect();
        let Some(first) = labels.first().cloned() else {
            return Err(message("The entry has no values"));
        };
        let title = format!("{} / remove value", self.title(&path));
        let field = choice_field("slot", "Value", labels, &first)?;
        let pages = self.clone();
        let mut form = form(&title, vec![field], move |_, request| {
            let values = request.values.unwrap_or_default();
            let wanted = values.get("slot").map_or("", String::as_str);
            let slot = slots.iter().find(|slot| slot.label == wanted);
            let (_, now) = pages.draft.entry(id)?;
            // A position names another value if the entry changed.
            if now != node {
                return Err(message(
                    "The entry changed. Go back and open this page again.",
                ));
            }
            let mut new = now;
            match slot.map(|slot| &slot.place) {
                Some(SlotPlace::Argument(index)) => drop(new.arguments.remove(*index)),
                Some(SlotPlace::Property(name)) => drop(new.properties.remove(name)),
                _ => return Err(message("Choose a value")),
            }
            pages.keep(Place::At(id), new, to, to)
        });
        form.submit_label = KEEP.into();
        show(form)
    }

    fn move_entry(&self, id: NodeId, by: isize, to: u64) -> Response {
        let mut draft = self.draft.model.borrow_mut();
        let parent = draft.parent(id).map_err(message)?;
        let siblings = draft.entry(parent).map_err(message)?.children();
        let count = siblings.len();
        let now = siblings.iter().position(|sibling| sibling.id() == id);
        let now = now.ok_or_else(|| message("The entry is no longer there"))?;
        let place = |index: usize| format!("Position {} of {count}", index + 1);
        let Some(target) = now.checked_add_signed(by).filter(|index| *index < count) else {
            return Ok(back(to, &place(now)));
        };
        draft.move_child(parent, id, target).map_err(message)?;
        Ok(back(to, &place(target)))
    }

    fn remove(&self, id: NodeId, up: u64) -> Response {
        let (path, node) = self.draft.entry(id)?;
        let name = entry_label(&path[..path.len() - 1], &path[path.len() - 1]);
        let pages = self.clone();
        let mut form = confirm(&format!("Remove {name} from this draft?"), move |_| {
            pages.draft.model.borrow_mut().remove(id).map_err(message)?;
            Ok(Pages::kept(up))
        });
        let values = describe_values(&[node], &path, false);
        if !values.is_empty() {
            form.description = escape_literal(&plain(&format!("Now: {values}")));
        }
        show(form)
    }
}

struct Template {
    label: String,
    node: Node,
}

/// What a list shows of an entry.
fn row_value(path: &[String], node: &Node) -> String {
    let entries = || count(node.children.len(), "entry", "entries");
    match kind(path) {
        Kind::Mode => {
            let bindings = node.children.iter().filter(|child| child.name == "bind");
            count(bindings.count(), "binding", "bindings")
        },
        Kind::Binding => describe_values(std::slice::from_ref(node), path, false),
        Kind::MenuItem => {
            let actions = node.children.iter().map(text::action_label);
            actions.collect::<Vec<_>>().join(", ")
        },
        _ => {
            let own = own_values(path, node);
            match (own.is_empty(), node.children.is_empty()) {
                (_, true) => own,
                (true, false) => entries(),
                (false, false) => format!("{own}, {}", entries()),
            }
        },
    }
}

/// The values of an entry without the entries in it.
fn own_values(path: &[String], node: &Node) -> String {
    if node.name == "bind" {
        return chords(node);
    }
    let own = Node {
        children: vec![],
        ..node.clone()
    };
    single_line(&describe_values(&[own], path, false))
}

/// The page of one entry of the draft, or of the whole section.
pub(super) fn page(pages: &Pages, id: NodeId, up: u64) -> Response {
    let (path, _) = pages.draft.entry(id)?;
    let help = match kind(&path) {
        Kind::Section => "Your changes stay in a draft until you apply them.",
        _ => "",
    };
    let shared = pages.clone();
    let columns = &[("Entry", Some(34), 2), ("Value", None, 2)];
    Ok(table::list(
        &pages.title(&path),
        help,
        columns,
        move |_, _| shared.rows(id, up),
    ))
}

/// Every change of the draft, with a button for each place that can take them.
pub(super) fn review(site: &Site, advanced: &Rc<Advanced>, to: u64) -> Result<Form, Error> {
    let draft = advanced.model.borrow().clone();
    let changes = draft.change_list();
    let label = site.section.label;
    let changed = format!("{label}: {}", count(changes.len(), "change", "changes"));
    let left_out = left_out_lines(&draft);
    let permanent_only = draft.permanent_only();
    let applies = draft.timing().and_then(text::applies);
    let shared = site.clone();
    let prepare: Prepare = Rc::new(move |_, _: &Values, destination| {
        let changed = changed.clone();
        let changed = Rc::new(move |_: &ConfigurationSnapshot| changed.clone());
        let mut write = Write::new(draft.clone(), destination, to, changed);
        let site = shared.clone();
        write.done = Rc::new(move |write, written| {
            site.remember(write, written);
            site.discard();
        });
        Ok(Some(write))
    });
    let mut form = write_form(
        &site.title(&["review"]),
        vec![],
        permanent_only,
        to,
        prepare,
    );
    let applies = applies.map(|applies| format!("{applies}."));
    let lines = std::iter::once(change_lines(&changes)).chain(left_out);
    let lines = lines.chain(applies).collect::<Vec<_>>();
    form.description = escape_literal(&lines.join("\n\n"));
    Ok(form)
}

/// Where the form of an entry puts its result.
#[derive(Clone, Copy)]
enum Place {
    At(NodeId),
    Below(NodeId),
}

#[derive(Clone)]
enum SlotPlace {
    Name,
    Argument(usize),
    Property(String),
}

#[derive(Clone)]
struct Slot {
    place: SlotPlace,
    label: String,
}

/// The values of an entry as form fields.
#[derive(Clone)]
enum EntryFields {
    Action(ActionFields),
    Plain(Vec<Slot>),
}

impl EntryFields {
    fn is_empty(&self) -> bool {
        match self {
            Self::Action(action) => action.is_empty(),
            Self::Plain(slots) => slots.is_empty(),
        }
    }

    fn fields(&self, node: &Node) -> Result<Vec<Field>, Error> {
        match self {
            Self::Action(action) => action.fields(&Values::new()),
            Self::Plain(slots) => slots.iter().map(|slot| slot.field(node)).collect(),
        }
    }

    fn read(&self, node: &Node, values: &Values) -> Result<Node, Error> {
        match self {
            Self::Action(action) => action.read(values),
            Self::Plain(slots) => {
                let mut node = node.clone();
                for slot in slots {
                    slot.read(&mut node, values)?;
                }
                Ok(node)
            },
        }
    }
}

/// A value that no field can show keeps its place in the entry.
fn slots(path: &[String], node: &Node, named: bool) -> Vec<Slot> {
    let slot = |place, label: String| Slot { place, label };
    let mut slots = vec![];
    if named {
        slots.push(slot(SlotPlace::Name, "Name".into()));
    }
    let first = match (path[0].as_str(), path.len()) {
        _ if node.name == "bind" => "Key",
        _ if node.name == "cwd" => "Folder",
        ("hooks", 2) => "Plugin",
        ("plugin_runners", 2) => "Program",
        ("plugin_text_sizes", 2) => "Text size",
        _ => "Value",
    };
    let several = node.arguments.len() > 1;
    let arguments = node.arguments.iter().enumerate();
    let arguments = arguments.filter(|(_, value)| scalar(value));
    slots.extend(arguments.map(|(index, _)| {
        let label = match (first, index) {
            ("Program", 1..) => format!("{} argument", ordinal(index - 1)),
            ("Program", 0) => first.to_owned(),
            _ if several => format!("{} {}", ordinal(index), first.to_lowercase()),
            _ => first.to_owned(),
        };
        slot(SlotPlace::Argument(index), label)
    }));
    let properties = node.properties.iter().filter(|(_, value)| scalar(value));
    slots.extend(properties.map(|(name, _)| slot(SlotPlace::Property(name.clone()), words(name))));
    slots
}

fn field_label(field: &Field) -> String {
    match field {
        Field::Input { label, .. } | Field::Choice { label, .. } => label.clone(),
        other => other.id().to_owned(),
    }
}

impl Slot {
    fn id(&self) -> String {
        match &self.place {
            SlotPlace::Name => "name".into(),
            SlotPlace::Argument(index) => format!("arg:{index}"),
            SlotPlace::Property(name) => format!("prop:{}", escape_controls(name)),
        }
    }

    fn value<'a>(&self, node: &'a Node) -> Option<&'a Value> {
        match &self.place {
            SlotPlace::Name => None,
            SlotPlace::Argument(index) => node.arguments.get(*index),
            SlotPlace::Property(name) => node.properties.get(name),
        }
    }

    fn field(&self, node: &Node) -> Result<Field, Error> {
        let (id, label) = (self.id(), super::format::display(&self.label));
        let Some(value) = self.value(node) else {
            return input(palette::text, &id, &label, &node.name, "Required.");
        };
        if let Value::Bool(enabled) = value {
            let options = ["Enabled", "Disabled"].map(String::from);
            let initial = options[usize::from(!enabled)].clone();
            return choice_field(&id, &label, options.into(), &initial);
        }
        let (kind, help): (InputField, _) = match self.label.as_str() {
            _ if value.is_number() => (palette::number, "A whole number."),
            "Folder" => (palette::directory, ""),
            "Key" => (
                palette::key,
                "Press F2, then the key. You can also type it, such as Ctrl b.",
            ),
            "Plugin" => (
                palette::text,
                "A name from the plugin list or a location. Leave empty for none.",
            ),
            _ => (palette::multiline, self.help()),
        };
        input(kind, &id, &label, &scalar_text(value), help)
    }

    /// What a value is for, where its label does not say it.
    fn help(&self) -> &'static str {
        match self.label.as_str() {
            "Program" => "Full path, or a name to find in PATH.",
            "Text size" => "Such as 125%. Compact and normal are sizes too.",
            "Location" => plugins::LOCATION_HELP,
            "Repo" => plugins::REPOSITORY_HELP,
            "Entrypoint" => plugins::ENTRY_HELP,
            "Label" => "Short text on the tab.",
            "Shortcut" => "Text on the right of the item. It does not bind a key.",
            _ => "",
        }
    }

    fn read(&self, node: &mut Node, values: &Values) -> Result<(), Error> {
        let Some(text) = values.get(&self.id()) else {
            return Ok(());
        };
        let value = match &self.place {
            SlotPlace::Name if text.trim().is_empty() => {
                return Err(message(format!("{} is required", self.label)));
            },
            SlotPlace::Name => {
                node.name.clone_from(text);
                return Ok(());
            },
            SlotPlace::Argument(index) => node.arguments.get_mut(*index),
            SlotPlace::Property(name) => node.properties.get_mut(name),
        };
        if let Some(value) = value {
            *value = parse_value(text, value, &self.label)?;
        }
        Ok(())
    }
}

fn parse_value(text: &str, old: &Value, label: &str) -> Result<Value, Error> {
    let kind = match old {
        Value::Bool(_) => Scalar::Boolean,
        Value::Number(_) => Scalar::Integer {
            minimum: None,
            maximum: None,
        },
        _ => Scalar::Text,
    };
    let expected = match kind {
        Scalar::Boolean => "Enabled or Disabled",
        _ => "a whole number",
    };
    let value = kind.parse(text);
    value.map_err(|_| message(format!("{label} takes {expected}")))
}

/// The host rejects IDs with controls.
fn escape_controls(text: &str) -> String {
    let mut escaped = String::new();
    for c in text.chars() {
        if c.is_control() {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}
