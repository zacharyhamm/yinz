//! The plugin list, and what the other plugin pages share: names, locations and options.

use super::{
    action,
    actions::bare,
    choice_field, form as plain_form,
    format::{can_show, clip_marked, plain, scalar_text},
    input, message,
    search::Searched,
    section::{put, Changed, Opened, Site},
    show,
    table::{self, Columns, Row},
    text, typed,
    write::Question,
};
use crate::configuration_drafts::{key, Draft, DraftNode};
use serde_json::{json, Value};
use std::rc::Rc;
use yinz_plugin_sdk::{
    palette::{self, escape_literal, Choice, Field, Response, Values},
    types::configuration::{ConfigurationSnapshot, Node},
    Error, Host,
};

const BUILT_IN: &str = "yinz:";
/// A plugin that only the developers of Yinz need.
const DEVELOPER_TEST: &str = "shared-test";
pub(super) const LOCATION_HELP: &str =
    "Full path of the plugin's plugin.kdl file, or yinz: and the name of a built-in plugin.";
pub(super) const REPOSITORY_HELP: &str = "Address or folder of the Git repository.";
pub(super) const ENTRY_HELP: &str = "Path of the plugin.kdl file inside the repository.";
pub(super) const FOLDER_HELP: &str =
    "Folder that the plugin starts in. Leave empty for its default.";
const OPTIONS_HELP: &str =
    "One on each line: its name, a space and its value. With shared true, all clients use one copy.";
/// What the location of a Git plugin can follow, with the property that says so.
const REVISIONS: [(&str, &str); 4] = [
    ("Default branch", ""),
    ("Branch", "branch"),
    ("Tag", "tag"),
    ("Commit", "commit"),
];

/// The columns of every table of plugins.
pub(super) const COLUMNS: Columns<'static> = &[
    ("Plugin", Some(24), 2),
    ("Location", Some(30), 2),
    ("What it does", None, 3),
];

fn aliases<'a>(snapshot: &'a ConfigurationSnapshot, client: &str) -> &'a [Node] {
    let nodes = snapshot.clients.get(client).unwrap_or(&snapshot.saved);
    let list = nodes.iter().find(|node| node.name == "plugins");
    list.map_or(&[], |list| &list.children)
}

/// The names in the plugin list.
pub(super) fn names(snapshot: &ConfigurationSnapshot, client: &str) -> Vec<String> {
    let aliases = aliases(snapshot, client).iter();
    aliases.map(|alias| alias.name.clone()).collect()
}

/// The name in the plugin list that stands for this location and for nothing else, such as
/// options.
pub(super) fn name_of(
    snapshot: &ConfigurationSnapshot,
    client: &str,
    location: &str,
) -> Option<String> {
    let mut aliases = aliases(snapshot, client).iter();
    let same = |alias: &&Node| {
        let other = alias.properties.get("location").and_then(Value::as_str);
        alias.properties.len() == 1
            && alias.children.is_empty()
            && other.is_some_and(|other| location_text(other) == location_text(location))
    };
    aliases.find(same).map(|alias| alias.name.clone())
}

/// What a page shows for a plugin that the configuration names.
pub(super) struct Shown {
    pub label: String,
    pub location: String,
    pub help: &'static str,
}

impl Shown {
    /// `name` is a name from the plugin list or a location.
    pub fn new(snapshot: &ConfigurationSnapshot, client: &str, name: &str) -> Self {
        let mut aliases = aliases(snapshot, client).iter();
        match aliases.find(|alias| alias.name == name) {
            Some(alias) => Self::of(alias),
            None => Self {
                label: location_name(name),
                location: location_text(name),
                help: explanation(name),
            },
        }
    }

    /// An entry of the plugin list.
    fn of(alias: &Node) -> Self {
        let location = source(alias);
        Self {
            label: alias.name.clone(),
            help: explanation(&location),
            location: location_text(&location),
        }
    }

    pub fn searched(&self, name: &str) -> Searched {
        Searched::new(&self.label, &[name], &[&self.location], self.help)
    }

    /// The explanation, or the location of a plugin that has none.
    pub fn description(&self) -> String {
        match self.help {
            "" => format!("Location: {}", self.location),
            help => help.into(),
        }
    }
}

fn source(alias: &Node) -> String {
    let source = ["location", "repo"].map(|name| alias.properties.get(name)?.as_str());
    source.into_iter().flatten().next().unwrap_or("").to_owned()
}

fn explanation(location: &str) -> &'static str {
    let tag = location.strip_prefix(BUILT_IN);
    tag.and_then(text::built_in)
        .map_or("", |plugin| plugin.help)
}

/// A short name for a location: the built-in plugin, or the folder or repository that holds it.
fn location_name(location: &str) -> String {
    if let Some(tag) = location.strip_prefix(BUILT_IN) {
        return tag.into();
    }
    let path = location_text(location);
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let parts = path
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit('/');
    let mut parts = parts.filter(|part| !part.is_empty() && *part != "plugin.kdl");
    parts.next().unwrap_or(location).to_owned()
}

/// A location as users write it. A file is its path.
pub(super) fn location_text(location: &str) -> String {
    let Some(path) = location.strip_prefix("file:") else {
        return location.into();
    };
    let path = path.strip_prefix("//").unwrap_or(path);
    decoded(path).unwrap_or_else(|| path.into())
}

fn decoded(path: &str) -> Option<String> {
    let mut bytes = vec![];
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = |byte: u8| char::from(byte).to_digit(16);
        match (first, tail) {
            (b'%', [high, low, tail @ ..]) => {
                bytes.push(u8::try_from(hex(*high)? * 16 + hex(*low)?).ok()?);
                rest = tail;
            },
            _ => {
                bytes.push(*first);
                rest = tail;
            },
        }
    }
    String::from_utf8(bytes).ok()
}

/// The location that a typed path or built-in name stands for. `label` is that of the field.
pub(super) fn read_location(text: &str, label: &str) -> Result<String, Error> {
    let text = text.trim();
    if text.is_empty() {
        return Err(message(format!("{label} is required")));
    }
    if let Some(tag) = text.strip_prefix(BUILT_IN) {
        return match text::built_in(tag) {
            Some(_) => Ok(text.into()),
            None => Err(message(format!(
                "{label}: Yinz has no built-in plugin {tag}"
            ))),
        };
    }
    let path = location_text(text);
    let home = path.starts_with("~/");
    if !home && !path.starts_with('/') {
        return Err(message(format!("{label}: {path:?} is not a full path")));
    }
    if path.ends_with('/') {
        return Err(message(format!(
            "{label} is a folder. Choose the plugin.kdl file in it."
        )));
    }
    let mut location = String::from(if home { "file:" } else { "file://" });
    for byte in path.bytes() {
        let plain = byte.is_ascii_graphic() && !b"\"#%<>?\\`{}".contains(&byte);
        if plain {
            location.push(char::from(byte));
        } else {
            location.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok(location)
}

/// Asks for the file of a plugin. `chosen` gets its location.
pub(super) fn file_button(
    title: &str,
    chosen: impl Fn(&mut Host<'_>, &str) -> Response + 'static,
) -> Choice {
    let (title, chosen) = (title.to_owned(), Rc::new(chosen));
    action("file", "Use a plugin file…", move |_, _| {
        file_form(&title, chosen.clone())
    })
}

fn file_form(
    title: &str,
    chosen: Rc<impl Fn(&mut Host<'_>, &str) -> Response + 'static>,
) -> Response {
    let help = format!("Required. {LOCATION_HELP}");
    let field = input(palette::file, "file", "Plugin file", "", &help)?;
    let mut form = plain_form(title, vec![field], move |host, request| {
        let values = request.values.unwrap_or_default();
        let location = read_location(typed(&values, "file"), "Plugin file")?;
        chosen(host, &location)
    });
    form.submit_label = "Continue".into();
    show(form)
}

/// A list of the plugins that a section can take. `chosen` gets a name or a location.
pub(super) fn pick(
    host: &mut Host<'_>,
    title: &str,
    site: &Site,
    chosen: impl Fn(&mut Host<'_>, &str) -> Response + 'static,
) -> Response {
    let (site, chosen, heading) = (site.clone(), Rc::new(chosen), title.to_owned());
    table::list(host, title, "", COLUMNS, move |host| {
        let opened = site.listing(host)?;
        let snapshot = opened.draft.snapshot();
        let (title, picked) = (heading.clone(), chosen.clone());
        let help = "Choose a plugin that is not in this list.";
        let mut rows = vec![Row::top(
            "file",
            "Use a plugin file…",
            help,
            move |_, _| file_form(&title, picked.clone()),
        )];
        let mut names = names(snapshot, &site.client);
        let shown = |name: &str| Shown::new(snapshot, &site.client, name);
        let entries = opened.entries().iter().map(|entry| entry.node().name);
        let listed: Vec<_> = names.iter().cloned().chain(entries).collect();
        let locations: Vec<_> = listed.iter().map(|name| shown(name).location).collect();
        let built_in = text::PLUGINS_BUILT_IN.iter().map(|plugin| plugin.name);
        let built_in = built_in.filter(|name| *name != DEVELOPER_TEST);
        let built_in = built_in.map(|name| format!("{BUILT_IN}{name}"));
        names.extend(built_in.filter(|name| !listed.contains(name) && !locations.contains(name)));
        for name in names {
            if opened.entry(&name).is_some() {
                continue;
            }
            let shown = shown(&name);
            let (chosen, picked) = (chosen.clone(), name.clone());
            rows.push(Row::entry(
                &format!("plugin:{name}"),
                &[&shown.label, &shown.location, shown.help],
                shown.searched(&name),
                move |host, _| chosen(host, &picked),
            ));
        }
        Ok(rows)
    })
}

/// The folder and options that a plugin starts with.
#[derive(Clone)]
pub(super) struct Settings {
    old: Vec<Node>,
    /// Whether the option field can hold the options without losing anything.
    simple: bool,
}

impl Settings {
    pub fn new(children: &[Node]) -> Self {
        let options = children.iter().filter(|child| child.name != "cwd");
        let simple = options.clone().all(|option| {
            let text = option.arguments.first().map(scalar_text);
            option.children.is_empty()
                && option.properties.is_empty()
                && option.arguments.len() == 1
                && !option.name.contains(char::is_whitespace)
                && text.is_some_and(|text| {
                    can_show(&text) && !text.contains('\n') && text.trim() == text
                })
        });
        Self {
            old: children.to_vec(),
            simple,
        }
    }

    /// Whether the fields hold everything.
    pub fn is_simple(&self) -> bool {
        self.simple
    }

    fn folder(&self) -> String {
        let folder = self.old.iter().find(|child| child.name == "cwd");
        let folder = folder.and_then(|folder| folder.arguments.first());
        folder.map(scalar_text).unwrap_or_default()
    }

    pub fn fields(&self) -> Result<Vec<Field>, Error> {
        let mut fields = vec![input(
            palette::directory,
            "folder",
            "Folder",
            &self.folder(),
            FOLDER_HELP,
        )?];
        if self.simple {
            let options = self.old.iter().filter(|child| child.name != "cwd");
            let options = options.map(|option| {
                let value = option
                    .arguments
                    .first()
                    .map(scalar_text)
                    .unwrap_or_default();
                format!("{} {value}", option.name)
            });
            let options = options.collect::<Vec<_>>().join("\n");
            fields.push(input(
                palette::multiline,
                "options",
                "Options",
                &options,
                OPTIONS_HELP,
            )?);
        }
        Ok(fields)
    }

    pub fn read(&self, values: &Values) -> Result<Vec<Node>, Error> {
        let mut children = vec![];
        let folder = typed(values, "folder");
        if !folder.is_empty() {
            children.push(option("cwd", json!(folder)));
        }
        let Some(options) = values.get("options").filter(|_| self.simple) else {
            let others = self.old.iter().filter(|child| child.name != "cwd");
            children.extend(others.cloned());
            return Ok(children);
        };
        for line in options
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let Some((name, text)) = line.split_once(char::is_whitespace) else {
                return Err(message(format!("Options: {line} has no value")));
            };
            if name == "cwd" {
                return Err(message("Options cannot have cwd. Use the field Folder."));
            }
            if children.iter().any(|child| child.name == name) {
                return Err(message(format!("Options: {name} is there twice")));
            }
            let value = match text.trim() {
                "true" => json!(true),
                "false" => json!(false),
                text => json!(text),
            };
            // A file can spell the same value as text.
            let mut old = self.old.iter().filter(|child| child.name == name);
            let old = old.find_map(|child| child.arguments.first());
            let old = old.filter(|old| scalar_text(old) == scalar_text(&value));
            children.push(option(name, old.cloned().unwrap_or(value)));
        }
        Ok(children)
    }
}

pub(super) fn option(name: &str, value: Value) -> Node {
    Node {
        arguments: vec![value],
        ..bare(name)
    }
}

/// What an edit changed in the values that a plugin starts with, if it did.
pub(super) fn changed_values(old: &Node, new: &Node) -> Option<&'static str> {
    let part = |folder: bool| {
        let values = |node: &Node| {
            let children = node.children.iter().cloned();
            let children = children.filter(|child| (child.name == "cwd") == folder);
            children.collect::<Vec<_>>()
        };
        values(old) != values(new)
    };
    match (part(true), part(false)) {
        (true, true) => Some("folder and options changed"),
        (true, false) => Some("folder changed"),
        (false, true) => Some("options changed"),
        (false, false) => None,
    }
}

/// The plugin list.
pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        COLUMNS,
        move |host| {
            let site = opened.clone();
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            for (id, label, help, git) in [
                (
                    "add",
                    "Add plugin…",
                    "Give a built-in plugin or a plugin file a name.",
                    false,
                ),
                (
                    "add-git",
                    "Add plugin from Git…",
                    "Yinz downloads the plugin from a repository.",
                    true,
                ),
            ] {
                let site = site.clone();
                rows.push(Row::top(id, label, help, move |host, request| {
                    let opened = site.open(host, request.scope().view)?;
                    alias_form(&opened, None, git)
                }));
            }
            for entry in opened.entries() {
                let node = entry.node();
                let shown = Shown::of(&node);
                let (site, name) = (site.clone(), key(&node));
                rows.push(Row::entry(
                    &format!("plugin:{}", node.name),
                    &[&shown.label, &shown.location, shown.help],
                    shown.searched(&node.name),
                    move |host, request| {
                        let opened = site.open(host, request.scope().view)?;
                        let entry = opened.entry(&name);
                        let entry =
                            entry.ok_or_else(|| message("The plugin is no longer there"))?;
                        form(&opened, Some(entry))
                    },
                ));
            }
            Ok(rows)
        },
    )
}

pub(super) fn form(opened: &Opened, entry: Option<&DraftNode>) -> Response {
    let git = entry.is_some_and(|entry| entry.node().properties.contains_key("repo"));
    alias_form(opened, entry, git)
}

/// The properties that say where a plugin comes from.
const SOURCES: [&str; 6] = ["location", "repo", "entrypoint", "branch", "tag", "commit"];

fn alias_form(opened: &Opened, entry: Option<&DraftNode>, git: bool) -> Response {
    let node = entry.map(DraftNode::node);
    let old = node.clone().unwrap_or_else(|| bare(""));
    let property = |name: &str| {
        let value = old.properties.get(name).and_then(Value::as_str);
        value.unwrap_or_default().to_owned()
    };
    let settings = Settings::new(&old.children);
    let help = "Required. Key bindings, layouts and other pages use this name.";
    let mut fields = vec![input(palette::text, "name", "Name", &old.name, help)?];
    if git {
        let help = format!("Required. {REPOSITORY_HELP}");
        fields.push(input(
            palette::text,
            "repo",
            "Repository",
            &property("repo"),
            &help,
        )?);
        let help = format!("Required. {ENTRY_HELP}");
        fields.push(input(
            palette::text,
            "entry",
            "Plugin file",
            &property("entrypoint"),
            &help,
        )?);
        let set = REVISIONS
            .iter()
            .find(|(_, name)| old.properties.contains_key(*name));
        let (label, revision) = *set.unwrap_or(&REVISIONS[0]);
        let options = REVISIONS.iter().map(|(label, _)| (*label).to_owned());
        fields.push(choice_field("follow", "Version", options.collect(), label)?);
        let help = "Name of the branch or tag, or ID of the commit.";
        fields.push(input(
            palette::text,
            "revision",
            "Version name",
            &property(revision),
            help,
        )?);
    } else {
        let location = location_text(&property("location"));
        let help = format!("Required. {LOCATION_HELP}");
        fields.push(input(
            palette::file,
            "location",
            "Location",
            &location,
            &help,
        )?);
    }
    fields.extend(settings.fields()?);
    let snapshot = opened.draft.snapshot();
    let uses = uses(snapshot, &opened.site.client, &old.name);
    let change = {
        let (settings, old, uses, new) =
            (settings.clone(), old.clone(), uses.clone(), node.is_none());
        move |draft: &mut Draft, values: &Values| {
            let name = read_name(values, "Name")?;
            let mut properties = old.properties.clone();
            for source in SOURCES {
                properties.remove(source);
            }
            if git {
                properties.extend(read_git(values)?);
            } else {
                let text = typed(values, "location");
                let same = !text.is_empty() && text == location_text(&source(&old));
                let location = if same {
                    source(&old)
                } else {
                    read_location(text, "Location")?
                };
                properties.insert("location".into(), json!(location));
            }
            let node = Node {
                name: name.clone(),
                properties,
                children: settings.read(values)?,
                ..old.clone()
            };
            let location = Shown::of(&node).location;
            let same_source = !new && source(&old) == source(&node);
            let changed = Changed::new(match changed_values(&old, &node) {
                _ if same_source && name != old.name => format!("{} renamed to {name}", old.name),
                Some(what) if same_source => format!("{name}: {what}"),
                _ => format!("{name}: {location}"),
            });
            let root = super::root_id(draft)?;
            let taken = put(draft, root, (!new).then_some(old.name.as_str()), node)?;
            let changed = changed.replacing(&name, &["plugins".into(), name.clone()], &taken)?;
            if changed.question.is_some() || new || name == old.name || uses.is_empty() {
                return Ok(changed);
            }
            let title = format!("These still use the name {}. Rename it anyway?", old.name);
            Ok(Changed {
                question: Question::new(&title, uses.clone())?,
                ..changed
            })
        }
    };
    let Some(entry) = entry else {
        let label = if git {
            "add plugin from Git"
        } else {
            "add plugin"
        };
        return show(opened.form(&opened.site.title(&[label]), fields, change));
    };
    let shown = Shown::of(&old);
    let warning = (!uses.is_empty()).then(|| {
        let uses = clip_marked(&plain(&uses.join(", ")), 300);
        format!("These still use it: {uses}.")
    });
    let mut buttons = vec![opened.remove_button(entry.id(), &old.name, warning)];
    if !settings.is_simple() {
        buttons.push(opened.advanced_button(entry.id())?);
    }
    let title = opened.site.title(&[&old.name]);
    show(opened.entry_form(entry.id(), &title, shown.help, fields, buttons, change)?)
}

pub(super) fn read_name(values: &Values, label: &str) -> Result<String, Error> {
    let name = typed(values, "name");
    if name.is_empty() {
        return Err(message(format!("{label} is required")));
    }
    if name.contains(char::is_control) {
        return Err(message(format!(
            "{label} cannot have line breaks or control characters"
        )));
    }
    Ok(name.into())
}

fn read_git(values: &Values) -> Result<Vec<(String, Value)>, Error> {
    let repository = typed(values, "repo");
    if repository.is_empty() || repository.starts_with('-') {
        return Err(message(match repository {
            "" => "Repository is required".into(),
            wrong => format!("Repository: {wrong:?} is not an address or a folder"),
        }));
    }
    let file = typed(values, "entry");
    let inside = !file.starts_with('/') && !file.split('/').any(|part| part == "..");
    if !inside || !(file == "plugin.kdl" || file.ends_with("/plugin.kdl")) {
        return Err(message(match file {
            "" => "Plugin file is required".into(),
            wrong if inside => format!("Plugin file: {wrong:?} does not end in plugin.kdl"),
            wrong => format!("Plugin file: {wrong:?} is not a path inside the repository"),
        }));
    }
    let mut properties = vec![
        ("repo".to_owned(), json!(repository)),
        ("entrypoint".to_owned(), json!(file)),
    ];
    let follow = values.get("follow").map_or("", String::as_str);
    let revision = typed(values, "revision");
    let property = REVISIONS.iter().find(|(label, _)| *label == follow);
    match property.map_or("", |(_, property)| property) {
        "" if revision.is_empty() => {},
        "" => {
            return Err(message(
                "Version name needs Branch, Tag or Commit as the version. Or leave it empty.",
            ));
        },
        _ if revision.is_empty() => {
            return Err(message(format!(
                "Version name is required for {}",
                follow.to_lowercase()
            )));
        },
        "commit" if revision.len() < 7 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) => {
            return Err(message(format!(
                "Version name: {revision:?} is not the ID of a commit, which has at least 7 of the digits 0 to 9 and a to f"
            )));
        },
        property => properties.push((property.into(), json!(revision))),
    }
    Ok(properties)
}

/// Where the configuration names this plugin. Layout files can name it too.
pub(super) fn uses(snapshot: &ConfigurationSnapshot, client: &str, name: &str) -> Vec<String> {
    let nodes = snapshot.clients.get(client).unwrap_or(&snapshot.saved);
    let mut found = vec![];
    for section in nodes {
        let Some(known) = text::section(&section.name) else {
            continue;
        };
        for entry in &section.children {
            let label =
                || super::format::entry_label(std::slice::from_ref(&section.name), &entry.name);
            match section.name.as_str() {
                "keybinds" => {
                    let bindings = entry.children.iter().filter(|key| opens(key, name));
                    found.extend(
                        bindings.map(|key| {
                            format!("{} in {} mode", super::format::chords(key), label())
                        }),
                    );
                },
                "context_menu" if opens(entry, name) => {
                    found.push(format!("{}: {}", known.label, label()));
                },
                "hooks" if entry.arguments.first().is_some_and(|plugin| plugin == name) => {
                    found.push(format!("{}: {}", known.label, label()));
                },
                "load_plugins" | "overlay_tab_plugins" | "plugin_text_sizes"
                    if entry.name == name =>
                {
                    found.push(known.label.into());
                },
                _ => {},
            }
        }
    }
    found
}

/// Whether one of these actions opens the plugin or sends it a message.
fn opens(entry: &Node, name: &str) -> bool {
    entry.children.iter().any(|action| {
        matches!(
            action.name.as_str(),
            "LaunchOrFocusPlugin" | "LaunchPlugin" | "MessagePlugin"
        ) && action
            .arguments
            .first()
            .is_some_and(|plugin| plugin == name)
    })
}

/// The explanation of a plugin on its own page, escaped.
pub(super) fn described(shown: &Shown) -> String {
    escape_literal(&shown.description())
}
