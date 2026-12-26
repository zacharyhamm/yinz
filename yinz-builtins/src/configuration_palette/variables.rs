//! Environment variables for Yinz and the programs it starts.

use super::{
    actions::bare,
    format::{can_show, scalar_text, secret},
    input, message, root_id,
    search::Searched,
    section::{put, Changed, Opened, Site},
    show,
    table::{self, Row},
    typed,
};
use crate::configuration_drafts::{key, Draft, DraftNode};
use serde_json::json;
use yinz_plugin_sdk::{
    palette::{self, Response, Values},
    types::configuration::Node,
    Host,
};

pub(super) const HIDDEN: &str = "(hidden)";

pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[("Variable", Some(34), 2), ("Value", None, 2)],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            let add = site.clone();
            rows.push(Row::top(
                "add",
                "Add variable…",
                "",
                move |host, request| form(&add.open(host, request.scope().view)?, None),
            ));
            for entry in opened.entries() {
                let node = entry.node();
                let value = if secret(&node.name) {
                    HIDDEN.into()
                } else {
                    value(&node)
                };
                let (site, name) = (site.clone(), key(&node));
                rows.push(Row::entry(
                    &format!("variable:{}", node.name),
                    &[&node.name, &value],
                    Searched::new(&node.name, &[], &[], "").with_variable_name(Some(&node.name)),
                    move |host, request| {
                        let opened = site.open(host, request.scope().view)?;
                        let entry = opened.entry(&name);
                        let gone = || message("The variable is no longer there");
                        form(&opened, Some(entry.ok_or_else(gone)?))
                    },
                ));
            }
            Ok(rows)
        },
    )
}

fn value(node: &Node) -> String {
    node.arguments.first().map(scalar_text).unwrap_or_default()
}

/// What is wrong with the name of a variable. This follows what holds the name.
pub(super) fn wrong_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("is required")
    } else if name.contains('=') {
        Some("cannot have an = sign")
    } else if name.contains(char::is_whitespace) {
        Some("cannot have spaces or line breaks")
    } else if name.contains(char::is_control) {
        Some("cannot have control characters")
    } else {
        None
    }
}

pub(super) fn form(opened: &Opened, entry: Option<&DraftNode>) -> Response {
    let old = entry.map(DraftNode::node);
    let (name, text) = match &old {
        Some(node) => (node.name.clone(), value(node)),
        None => Default::default(),
    };
    if !can_show(&text) {
        return Err(message(format!(
            "{name} has characters that this page cannot show"
        )));
    }
    let fields = vec![
        input(
            palette::text,
            "name",
            "Name",
            &name,
            "Required. Letters, digits and _ are common.",
        )?,
        input(palette::multiline, "value", "Value", &text, "Can be empty.")?,
    ];
    let change = {
        let (old_name, text) = (old.map(|node| node.name), text.clone());
        move |draft: &mut Draft, values: &Values| {
            let name = typed(values, "name");
            if let Some(wrong) = wrong_name(name) {
                return Err(message(format!("Name {wrong}")));
            }
            let value = values.get("value").unwrap_or(&text);
            if value.contains('\0') {
                return Err(message("Value cannot have a null character"));
            }
            let node = Node {
                arguments: vec![json!(value)],
                ..bare(name)
            };
            let root = root_id(draft)?;
            let taken = put(draft, root, old_name.as_deref(), node)?;
            Changed::new(name.to_owned()).replacing(name, &["env".into(), name.into()], &taken)
        }
    };
    let Some(entry) = entry else {
        return show(opened.form(&opened.site.title(&["add variable"]), fields, change));
    };
    let buttons = vec![opened.remove_button(entry.id(), &name, None)];
    let title = opened.site.title(&[&name]);
    show(opened.entry_form(entry.id(), &title, "", fields, buttons, change)?)
}
