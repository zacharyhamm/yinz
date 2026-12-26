//! The configuration pages of the command palette. A home page lists categories and searches
//! everything, and a setting has one form. Each section has a page for its entries, and an
//! advanced editor for what those pages leave out.

mod actions;
mod advanced;
mod bindings;
mod format;
mod home;
mod hooks;
mod menu;
mod plugin_lists;
mod plugins;
mod runners;
mod search;
mod section;
mod setting;
mod table;
mod text;
mod themes;
mod variables;
mod write;

use crate::{
    configuration_drafts::{Draft, NodeId},
    session_palette::single_line,
};
use format::{clip, display, DETAIL_CHARS};
use section::Kept;
use std::{collections::BTreeMap, fmt::Display, rc::Rc};
use yinz_plugin_sdk::{
    palette::{
        self, escape_literal, Choice, Field, Form, Input, Outcome, Page, Request, Response, Root,
        Values,
    },
    types::configuration::{ConfigurationSnapshot, Edit},
    Capabilities, Error, Host, Plugin, PluginCommand, TypedReply,
};

/// The most rows that one reply can hold.
const RESULTS: usize = 100;

/// Words that find the configuration in the command palette.
const ALIASES: [&str; 13] = [
    "settings",
    "preferences",
    "options",
    "keybindings",
    "shortcuts",
    "font",
    "theme",
    "mouse",
    "clipboard",
    "notifications",
    "environment",
    "plugins",
    "web",
];

/// Finds settings, sections and key bindings, and edits them through [`Draft`].
#[derive(Default)]
pub struct ConfigurationPalette;

impl Plugin for ConfigurationPalette {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let kept = Kept::default();
        let mut root = action("configuration", "Configuration…", move |_, _| {
            Ok(home::home(&kept))
        });
        root.aliases = ALIASES.map(String::from).into();
        let root = Root::Static(vec![root]);
        if let Err(error) = palette::register(host, "configuration", "Configuration", root) {
            host.log(&error.to_string());
        }
    }
}

/// Every callback goes through here or [`form`], so users see the host's own words.
fn action(
    id: &str,
    label: &str,
    run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Choice {
    Choice::new(id, &display(label), move |host, request| {
        run(host, request).map_err(Error::into_user)
    })
}

fn form(
    title: &str,
    fields: Vec<Field>,
    submit: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Form {
    Form::new(&display(title), fields, move |host, request| {
        submit(host, request).map_err(Error::into_user)
    })
}

type InputField = fn(&str, &str, Input) -> Result<Field, String>;

/// A field to type in. The help says what it accepts.
fn input(
    kind: InputField,
    id: &str,
    label: &str,
    initial: &str,
    help: &str,
) -> Result<Field, Error> {
    // One line would lose the others.
    let kind = if initial.contains(['\n', '\t']) {
        palette::multiline
    } else {
        kind
    };
    let input = Input {
        initial_value: initial.into(),
        help: Some(help.into()),
        ..Default::default()
    };
    kind(id, label, input).map_err(Error::Message)
}

/// A field with a fixed set of values. `initial` must be one of them.
fn choice_field(
    id: &str,
    label: &str,
    options: Vec<String>,
    initial: &str,
) -> Result<Field, Error> {
    palette::choice(id, label, options, Some(initial.into())).map_err(Error::Message)
}

/// The text of a field without the spaces around it.
fn typed<'a>(values: &'a Values, id: &str) -> &'a str {
    values.get(id).map_or("", |text| text.trim())
}

/// `question` is shown in full because it can name the values that approval replaces.
fn confirm(question: &str, run: impl Fn(&mut Host<'_>) -> Response + 'static) -> Form {
    let mut form = form("", vec![], move |host, _| run(host));
    form.title = escape_literal(clip(&single_line(question), DETAIL_CHARS));
    form.confirmation = true;
    form.submit_label = "Confirm".into();
    form
}

fn show(form: Form) -> Response {
    Ok(Outcome::View(Page::Form(form)))
}

fn inspect(host: &mut Host<'_>) -> Result<Rc<ConfigurationSnapshot>, Error> {
    let command = PluginCommand::InspectConfiguration(None);
    host.call(command, configuration).map(Rc::new)
}

fn send(host: &mut Host<'_>, edit: Edit) -> Result<ConfigurationSnapshot, Error> {
    host.call(PluginCommand::EditConfiguration(edit), configuration)
}

fn configuration(reply: TypedReply) -> Option<ConfigurationSnapshot> {
    match reply {
        TypedReply::Configuration(snapshot) => Some(snapshot),
        _ => None,
    }
}

/// The setting or section that a draft edits.
fn root_id(draft: &Draft) -> Result<NodeId, Error> {
    let root = draft.root();
    root.map(|root| root.id())
        .ok_or_else(|| message("The section was removed from this draft"))
}

fn message(text: impl Display) -> Error {
    Error::Message(text.to_string())
}

#[cfg(test)]
#[path = "unit/configuration_palette.rs"]
mod tests;
