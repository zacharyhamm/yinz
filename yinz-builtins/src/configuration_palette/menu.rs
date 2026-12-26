//! The right-click menu: its items in order and the form of one.

use super::{
    action,
    actions::{bare, ActionFields},
    bindings::pick_action,
    input, message,
    plugin_lists::Places,
    plugins, root_id,
    search::Searched,
    section::{Changed, Opened, Site},
    show,
    table::{self, Row},
    text, typed,
};
use crate::configuration_drafts::{Draft, DraftNode, NodeId};
use serde_json::{json, Value};
use std::rc::Rc;
use yinz_plugin_sdk::{
    palette::{self, Choice, Field, Form, Response, Values},
    types::{
        configuration::Node,
        data::ContextMenuItem,
        input::{actions::Action, context_menu::ContextMenu},
    },
    Error, Host,
};

const SEPARATOR: &str = "separator";
pub(super) const SEPARATOR_HELP: &str = "A line between two groups of items.";
const LINE: &str = "────────────";
const SHIPPED: &str = "This is the menu that comes with Yinz. You have not changed it yet.";

pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[("Item", Some(30), 2), ("Action", None, 2)],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            if is_built_in(&opened) {
                rows.insert(0, Row::status("status:shipped", SHIPPED));
            }
            let add = site.clone();
            let help = "Choose what the item does, then name it.";
            rows.push(Row::top(
                "add",
                "Add menu item…",
                help,
                move |host, request| {
                    let (site, to) = (add.clone(), request.scope().view);
                    let title = site.title(&["choose an action"]);
                    pick_action(host, &title, &site.clone(), move |host, name| {
                        new_form(&site.open(host, to)?, bare(name))
                    })
                },
            ));
            let add = site.clone();
            let help = SEPARATOR_HELP;
            rows.push(Row::top(
                "add-line",
                "Add separator…",
                help,
                move |host, request| separator_form(&add.open(host, request.scope().view)?, None),
            ));
            for (index, entry) in opened.entries().iter().enumerate() {
                let node = entry.node();
                let (label, actions) = match node.name.as_str() {
                    SEPARATOR => (LINE.to_owned(), String::new()),
                    name => (name.to_owned(), describe(&node)),
                };
                let site = site.clone();
                rows.push(Row::entry(
                    &format!("item:{index}"),
                    &[&label, &actions],
                    Searched::new(&label, &[&node.name], &[&actions], ""),
                    move |host, request| {
                        let opened = site.open(host, request.scope().view)?;
                        // Items can repeat. This one is still at its place, or has moved.
                        let entries = opened.entries();
                        let same = |entry: &&DraftNode| entry.node() == node;
                        let entry = entries.get(index).filter(same);
                        let entry = entry.or_else(|| entries.iter().find(same));
                        let entry = entry.ok_or_else(|| message("The item is no longer there"))?;
                        form(&opened, entry.id())
                    },
                ));
            }
            Ok(rows)
        },
    )
}

fn is_built_in(opened: &Opened) -> bool {
    let (shipped, entries) = (ContextMenu::defaults(), opened.entries());
    let mut pairs = entries.iter().zip(shipped.items());
    entries.len() == shipped.items().len()
        && pairs.all(|(entry, item)| is_shipped(&entry.node(), item))
}

/// Whether an entry is this item of the menu that comes with Yinz.
fn is_shipped(node: &Node, item: &ContextMenuItem) -> bool {
    if item.separator {
        return node.name == SEPARATOR;
    }
    let same = |(node, action): (&Node, &Action)| {
        let argument = node.arguments.first().and_then(Value::as_str);
        let argument = argument.and_then(|text| text.parse().ok());
        let values = match action {
            Action::NewPane { direction, .. } => argument == *direction,
            _ => node.arguments.is_empty(),
        };
        values && node.children.is_empty() && node.name == action.to_string()
    };
    let shortcut = node.properties.get("shortcut").and_then(Value::as_str);
    node.name == item.label
        && shortcut == item.shortcut.as_deref()
        && node.children.len() == item.actions.len()
        && node.children.iter().zip(&item.actions).all(same)
}

fn describe(item: &Node) -> String {
    let actions = item.children.iter().map(text::action_label);
    actions.collect::<Vec<_>>().join(", ")
}

pub(super) fn form(opened: &Opened, id: NodeId) -> Response {
    let entry = opened.draft.entry(id).map_err(message)?;
    let node = entry.node();
    if node.name == SEPARATOR {
        return separator_form(opened, Some(entry));
    }
    let item = Item {
        opened: opened.clone(),
        id: Some(id),
        places: Places::new(opened, Some(entry)),
        node,
    };
    show(item.form(&Values::new())?)
}

fn new_form(opened: &Opened, action: Node) -> Response {
    let item = Item {
        opened: opened.clone(),
        id: None,
        places: Places::new(opened, None),
        node: Node {
            children: vec![action],
            ..bare("")
        },
    };
    show(item.form(&Values::new())?)
}

fn separator_form(opened: &Opened, entry: Option<&DraftNode>) -> Response {
    let places = Places::new(opened, entry);
    let id = entry.map(DraftNode::id);
    let fields = vec![places.field(None)?];
    let title = opened.site.title(&[if id.is_some() {
        "separator"
    } else {
        "add separator"
    }]);
    let mut form = opened.form(&title, fields, move |draft, values| {
        let id = match id {
            Some(id) => id,
            None => insert(draft, bare(SEPARATOR))?,
        };
        places.apply(draft, id, values)?;
        Ok(Changed::new("Separator".into()))
    });
    form.description = opened.describe(["A line between the items of the menu.".into()]);
    if let Some(id) = id {
        form.actions
            .push(opened.remove_button(id, "the separator", None));
    }
    show(form)
}

fn insert(draft: &mut Draft, node: Node) -> Result<NodeId, Error> {
    let root = root_id(draft)?;
    let end = draft.entry(root).map_err(message)?.children().len();
    let change = draft.stage_insert(root, end, node).map_err(message)?;
    draft.apply(change, true).map_err(message)
}

/// The form of one menu item. A change of its action opens another one.
#[derive(Clone)]
struct Item {
    opened: Opened,
    /// Nothing for a new item.
    id: Option<NodeId>,
    places: Places,
    node: Node,
}

impl Item {
    /// `typed` holds what the user typed before choosing another action.
    fn form(self, typed: &Values) -> Result<Form, Error> {
        let opened = self.opened.clone();
        let snapshot = opened.draft.snapshot();
        let plugins = plugins::names(snapshot, &opened.site.client);
        let action = match &self.node.children[..] {
            [action] => Some(ActionFields::new(action, snapshot, plugins)),
            _ => None,
        };
        let mut fields = self.name_fields(typed)?;
        if let Some(action) = &action {
            fields.extend(action.fields(&Values::new())?);
        }
        fields.push(self.places.field(typed.get("place"))?);
        let title = match self.id {
            Some(_) => opened.site.title(&[&self.node.name]),
            None => opened.site.title(&["add menu item"]),
        };
        // The advanced editor knows only the action that the item has now.
        let entry = self.id.and_then(|id| opened.draft.entry(id).ok());
        let stored = entry.is_some_and(|entry| entry.node().children == self.node.children);
        let more = action.as_ref().and_then(|action| action.more(stored));
        let description = [Some(self.description(action.as_ref())), more];
        let item = Rc::new(self);
        let change = {
            let (item, action) = (item.clone(), action.clone());
            move |draft: &mut Draft, values: &Values| item.change(draft, action.as_ref(), values)
        };
        let mut form = opened.form(&title, fields, change);
        form.description = opened.describe(description.into_iter().flatten());
        form.actions.push(item.clone().change_action());
        if let Some(id) = item.id {
            form.actions
                .push(opened.remove_button(id, &item.node.name, None));
            if stored && action.is_none_or(|action| action.is_large()) {
                form.actions.push(opened.advanced_button(id)?);
            }
        }
        Ok(form)
    }

    fn name_fields(&self, typed: &Values) -> Result<Vec<Field>, Error> {
        let shortcut = self.node.properties.get("shortcut").and_then(Value::as_str);
        let initial = |id: &str, now: &str| typed.get(id).cloned().unwrap_or_else(|| now.into());
        let label = initial("label", &self.node.name);
        let shortcut = initial("shortcut", shortcut.unwrap_or_default());
        let help = "Text on the right of the item. It does not bind a key.";
        Ok(vec![
            input(
                palette::text,
                "label",
                "Label",
                &label,
                "Required. The text of the item.",
            )?,
            input(palette::text, "shortcut", "Key hint", &shortcut, help)?,
        ])
    }

    fn description(&self, action: Option<&ActionFields>) -> String {
        let actions = &self.node.children;
        if action.is_some()
            && let [action] = &actions[..]
        {
            let help = text::action(&action.name).map_or("", |action| action.help);
            let name = text::action_label(&bare(&action.name));
            // The title and a field have the label of the item.
            if name == self.node.name && !help.is_empty() {
                return help.into();
            }
            return format!("{name}: {help}");
        }
        let actions = actions.iter().enumerate();
        let actions =
            actions.map(|(index, action)| format!("{}. {}", index + 1, text::action_label(action)));
        let lines = std::iter::once("The item runs these actions in order:".to_owned());
        lines.chain(actions).collect::<Vec<_>>().join("\n")
    }

    fn change_action(self: Rc<Self>) -> Choice {
        action("action", "Change action…", move |host, request| {
            let (item, typed) = (self.clone(), request.values.unwrap_or_default());
            let site = item.opened.site.clone();
            let title = site.title(&["choose an action"]);
            pick_action(host, &title, &site, move |_, name| {
                let mut changed = (*item).clone();
                changed.node.children = vec![bare(name)];
                show(changed.form(&typed)?)
            })
        })
    }

    fn change(
        &self,
        draft: &mut Draft,
        action: Option<&ActionFields>,
        values: &Values,
    ) -> Result<Changed, Error> {
        let label = typed(values, "label");
        if label.is_empty() {
            return Err(message("Label is required"));
        }
        if label == SEPARATOR {
            return Err(message(
                "Label cannot be separator. Yinz draws a line for that one.",
            ));
        }
        let mut node = Node {
            name: label.into(),
            ..self.node.clone()
        };
        match typed(values, "shortcut") {
            "" => drop(node.properties.remove("shortcut")),
            shortcut => drop(node.properties.insert("shortcut".into(), json!(shortcut))),
        }
        if let Some(action) = action {
            node.children = vec![action.read(values)?];
        }
        let text = format!("{label}: {}", describe(&node));
        let id = match self.id {
            None => insert(draft, node)?,
            Some(id) if draft.entry(id).map_err(message)?.node() == node => id,
            Some(id) => {
                let change = draft.stage_replace(id, node).map_err(message)?;
                draft.apply(change, true).map_err(message)?
            },
        };
        self.places.apply(draft, id, values)?;
        Ok(Changed::new(text))
    }
}
