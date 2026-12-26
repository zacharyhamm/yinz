//! Hooks: the plugin that reacts to each event.

use super::{
    actions::bare,
    choice_field,
    format::{plain, scalar_text},
    message,
    plugins::{self, Shown},
    root_id,
    search::Searched,
    section::{put, Changed, Opened, Site, REMOVED},
    show,
    table::{self, Row},
    text::{self, HOOKS},
    write::Question,
};
use crate::configuration_drafts::{Draft, DraftNode};
use serde_json::json;
use yinz_plugin_sdk::{
    palette::{Response, Values},
    types::configuration::{timing, Node},
    Error, Host,
};

const NONE: &str = "None";
/// Runs once in a session, before anyone can open these pages in it.
const ONCE: &str = "session_start";

/// Every event has a row, also one without a plugin.
pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[
            ("Event", Some(20), 1),
            ("Plugin", Some(26), 2),
            ("What it does", None, 3),
        ],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            for hook in &HOOKS {
                let plugin = plugin(opened.entry(hook.name));
                let label = match plugin.as_str() {
                    "" if opened.restore_button(hook.name).is_some() => REMOVED.into(),
                    "" => NONE.into(),
                    plugin => shown(&opened, plugin).label,
                };
                let site = site.clone();
                rows.push(Row::entry(
                    hook.name,
                    &[hook.label, &label, hook.help],
                    Searched::new(hook.label, &[hook.name], &[&label], hook.help),
                    move |host, request| form(&site.open(host, request.scope().view)?, hook.name),
                ));
            }
            Ok(rows)
        },
    )
}

/// The plugin of a hook. No text is no plugin.
fn plugin(hook: Option<&DraftNode>) -> String {
    let hook = hook.map(DraftNode::node);
    let plugin = hook.and_then(|hook| hook.arguments.first().map(scalar_text));
    plugin.unwrap_or_default()
}

fn shown(opened: &Opened, name: &str) -> Shown {
    Shown::new(opened.draft.snapshot(), &opened.site.client, name)
}

/// The name with the location, so that the page says what will run.
fn option(opened: &Opened, name: &str) -> String {
    let shown = shown(opened, name);
    if shown.location == name || shown.label == shown.location {
        return plain(&shown.location);
    }
    plain(&format!("{} ({})", shown.label, shown.location))
}

pub(super) fn form(opened: &Opened, name: &str) -> Response {
    let timing = (name == ONCE).then_some(timing::NEXT_SESSION);
    let opened = &Opened {
        timing,
        ..opened.clone()
    };
    let hook = text::hook(name);
    let label = hook.map_or(name, |hook| hook.label).to_owned();
    let entry = opened.entry(name);
    let now = plugin(entry);
    let snapshot = opened.draft.snapshot();
    let mut choices = vec![(NONE.to_owned(), String::new())];
    let mut names = plugins::names(snapshot, &opened.site.client);
    let mut named = None;
    if !now.is_empty() && !names.contains(&now) {
        named = plugins::name_of(snapshot, &opened.site.client, &now);
        if named.is_none() {
            names.insert(0, now.clone());
        }
    }
    choices.extend(names.into_iter().map(|name| {
        let label = option(opened, &name);
        // The hook runs this plugin already, so choosing it changes nothing.
        let same = named.as_ref() == Some(&name);
        (label, if same { now.clone() } else { name })
    }));
    let initial = choices.iter().find(|(_, plugin)| *plugin == now);
    let initial = initial.map_or(NONE, |(label, _)| label).to_owned();
    let options = choices.iter().map(|(label, _)| label.clone()).collect();
    let field = choice_field("plugin", "Plugin", options, &initial)?;
    let title = opened.site.title(&[&label]);
    let help = hook.map_or("", |hook| hook.help);
    let change = {
        let (new, label) = (Hook::new(entry, name), label.clone());
        move |draft: &mut Draft, values: &Values| {
            let text = values.get("plugin").map_or("", String::as_str);
            let chosen = choices.iter().find(|(label, _)| label == text);
            let chosen = chosen.map_or(&choices[0], |chosen| chosen);
            new.set(draft, &chosen.1, &format!("{label}: {}", chosen.0))
        }
    };
    let file = {
        let (site, to) = (opened.site.clone(), opened.to);
        let (name, label) = (name.to_owned(), label.clone());
        plugins::file_button(
            &site.title(&[&label, "plugin file"]),
            move |host, location| {
                let opened = Opened {
                    timing,
                    ..site.open(host, to)?
                };
                let new = Hook::new(opened.entry(&name), &name);
                let location = location.to_owned();
                let shown = shown(&opened, &location);
                let text = format!("{label}: {}", shown.location);
                let title = site.title(&[&label]);
                let mut form = opened.form(&title, vec![], move |draft, _| {
                    new.set(draft, &location, &text)
                });
                let line = format!("Yinz will run this plugin: {}", shown.location);
                form.description = opened.describe([line]);
                show(form)
            },
        )
    };
    let Some(entry) = entry else {
        let mut form = opened.form(&title, vec![field], change);
        form.description = opened.describe([help.to_owned()]);
        form.actions.push(file);
        form.actions.extend(opened.restore_button(name));
        return show(form);
    };
    let mut buttons = vec![file];
    if !entry.children().is_empty() {
        buttons.push(opened.advanced_button(entry.id())?);
    }
    show(opened.entry_form(entry.id(), &title, help, vec![field], buttons, change)?)
}

/// The hook as the page shows it.
struct Hook(Node);

impl Hook {
    fn new(entry: Option<&DraftNode>, name: &str) -> Self {
        Self(entry.map_or_else(|| bare(name), DraftNode::node))
    }

    /// Set the plugin in a draft of the session or of the saved configuration.
    fn set(&self, draft: &mut Draft, plugin: &str, text: &str) -> Result<Changed, Error> {
        let root = root_id(draft)?;
        let children = draft.entry(root).map_err(message)?.children().iter();
        let mut old = children
            .map(DraftNode::node)
            .filter(|hook| hook.name == self.0.name);
        let old = old.next().unwrap_or_else(|| bare(&self.0.name));
        let name = |hook: &Node| hook.arguments.first().map(scalar_text).unwrap_or_default();
        let changed = Changed::new(text.to_owned());
        // The same plugin keeps its options, also those that only the session has.
        let same = name(&self.0) == plugin;
        let keeps = name(&old) == plugin;
        if keeps && (!same || old.children == self.0.children) {
            return Ok(changed);
        }
        let new = Node {
            arguments: vec![json!(plugin)],
            ..if same {
                self.0.clone()
            } else {
                bare(&self.0.name)
            }
        };
        put(draft, root, Some(&self.0.name), new)?;
        if keeps || old.children.is_empty() {
            return Ok(changed);
        }
        let options = old.children.iter().map(|option| option.name.as_str());
        let options: Vec<_> = options.collect();
        let title = "This also drops the options of the old plugin. Continue?";
        Ok(Changed {
            question: Question::new(title, vec![options.join(", ")])?,
            ..changed
        })
    }
}
