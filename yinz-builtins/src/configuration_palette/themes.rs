//! The colors of themes. An inspection names every theme but holds the colors of one, so these pages
//! ask for a theme by name and write its parts without a draft.

use super::{
    action,
    actions::{bare, ordinal},
    configuration, confirm,
    format::{plain, scalar_text, title},
    input, message,
    plugins::read_name,
    search::Searched,
    section::{clipped_lines, Opened, Site, KEEP},
    send,
    setting::setting_form,
    show,
    table::{self, Row},
    text::{named, Named},
    write::{back, destination_form, NO_CHANGE},
    InspectionCache,
};
use crate::configuration_drafts::{theme_names, Draft, Inspection};
use serde_json::{json, Value};
use std::{collections::BTreeSet, rc::Rc};
use yinz_plugin_sdk::{
    palette::{self, escape_literal, Field, Outcome, Response, Values},
    types::configuration::{ConfigurationSnapshot, Destination, Edit, Node, Patch},
    Error, Host, PluginCommand,
};

/// A form has at most 16 fields, so the terminal colors have two. The bright ones are not a part
/// of their own in the configuration.
const BRIGHT: &str = "terminal_bright";
const NOT_SET: &str = "Not set";
const COLOR_HELP: &str = "#RRGGBB, #RGB, a number from 0 to 255, or three such numbers.";
const RGB_HELP: &str = "#RRGGBB, #RGB, or three numbers from 0 to 255.";
/// How often another writer can get in between before this gives up.
const ATTEMPTS: usize = 4;

/// The parts of a theme, by what users see them on.
#[rustfmt::skip]
const PARTS: [Named; 18] = [
    named("text_unselected", "Text", "Ordinary text in bars, menus and plugins."),
    named("text_selected", "Selected text", "Text in the row or item that you selected."),
    named("ribbon_unselected", "Tabs and hints", "Tabs and key hints that are not active."),
    named("ribbon_selected", "Active tab", "The active tab and the active input mode."),
    named("table_title", "Table headings", "Headings of tables in plugins."),
    named("table_cell_unselected", "Table cells", "Rows of tables in plugins."),
    named("table_cell_selected", "Selected table cells", "The selected row of a table."),
    named("list_unselected", "Lists", "Entries of lists in plugins."),
    named("list_selected", "Selected list entries", "The selected entry of a list."),
    named("frame_unselected", "Pane frames", "Frames of panes without the focus."),
    named("frame_selected", "Focused pane frame", "Frame of the pane that you type in."),
    named("frame_highlight", "Highlighted pane frame", "Frame of the focused pane in other input modes, and of selected panes."),
    named("exit_code_success", "Success", "Signs that something worked."),
    named("exit_code_error", "Error", "Signs that something failed."),
    named("multiplayer_user_colors", "Users", "One color for each person in a shared session."),
    named("pane_surround", "Space around panes", "What shows around the panes if your window is larger than the session."),
    named("terminal", "Terminal colors", "Text, background and 8 colors for programs in Yinz's own window."),
    named(BRIGHT, "Bright terminal colors", "The 8 bright colors for programs in Yinz's own window."),
];

const STYLE: [(&str, &str); 6] = [
    ("base", "Main color"),
    ("background", "Background"),
    ("emphasis_0", "1st accent"),
    ("emphasis_1", "2nd accent"),
    ("emphasis_2", "3rd accent"),
    ("emphasis_3", "4th accent"),
];
const USERS: usize = 10;
const TERMINAL: [(&str, &str); 10] = [
    ("foreground", "Text"),
    ("background", "Background"),
    ("black", "Black"),
    ("red", "Red"),
    ("green", "Green"),
    ("yellow", "Yellow"),
    ("blue", "Blue"),
    ("magenta", "Magenta"),
    ("cyan", "Cyan"),
    ("white", "White"),
];
/// The settings that choose a theme.
const USES: [(&str, &str); 3] = [
    ("theme", "Theme"),
    ("theme_dark", "Dark theme"),
    ("theme_light", "Light theme"),
];

/// The colors of one part: the name in the configuration and the label. No name is the part itself.
fn colors(part: &str) -> Vec<(String, String)> {
    let owned = |(name, label): &(&str, &str)| ((*name).to_owned(), (*label).to_owned());
    let only = |names: &[&str]| {
        let style = STYLE.iter().filter(|(name, _)| names.contains(name));
        style.map(owned).collect()
    };
    match part {
        // Yinz draws these parts with a few colors of their style only.
        "frame_unselected" | "frame_selected" => only(&["base"]),
        "frame_highlight" => only(&["base", "emphasis_0", "emphasis_1"]),
        "exit_code_success" | "exit_code_error" => only(&["base", "emphasis_0"]),
        "pane_surround" => vec![(String::new(), "Color".into())],
        "multiplayer_user_colors" => {
            let users = 0..USERS;
            let user = |user| {
                (
                    format!("player_{}", user + 1),
                    format!("{} user", ordinal(user)),
                )
            };
            users.map(user).collect()
        },
        "terminal" => TERMINAL.iter().map(owned).collect(),
        BRIGHT => {
            let bright = TERMINAL[2..].iter();
            let bright =
                bright.map(|(name, label)| (format!("bright_{name}"), (*label).to_owned()));
            bright.collect()
        },
        _ => STYLE.iter().map(owned).collect(),
    }
}

/// What the configuration calls the part.
fn stored(part: &str) -> &str {
    match part {
        BRIGHT => "terminal",
        part => part,
    }
}

/// The part of a theme with this name in the configuration.
pub(super) fn part(name: &str) -> Option<&'static Named> {
    PARTS.iter().find(|part| part.name == name)
}

/// The themes that these pages changed or added.
pub(super) fn changed(snapshot: &ConfigurationSnapshot) -> usize {
    let managed = snapshot.managed.iter().map(Vec::as_slice);
    named_in(session_edits(snapshot).chain(managed)).len()
}

/// The themes with changes that a reset in this place drops. The session's go with the saved ones.
pub(super) fn changed_in<'a>(
    snapshot: &'a ConfigurationSnapshot,
    destination: &Destination,
) -> BTreeSet<&'a str> {
    let mut names = named_in(session_edits(snapshot));
    if *destination == Destination::Permanent {
        names.extend(named_in(snapshot.managed.iter().map(Vec::as_slice)));
    }
    names
}

fn session_edits(snapshot: &ConfigurationSnapshot) -> impl Iterator<Item = &[String]> {
    let overrides = snapshot.overrides.iter().filter(|patch| !patch.reset);
    overrides.map(|patch| &patch.path[..])
}

/// The themes that edits at these paths name.
fn named_in<'a>(paths: impl Iterator<Item = &'a [String]>) -> BTreeSet<&'a str> {
    let names = paths.filter_map(|path| match path {
        [root, theme, ..] if root == "themes" => Some(theme.as_str()),
        _ => None,
    });
    names.collect()
}

/// Parts that a theme can leave out.
fn optional(part: &str) -> bool {
    ["frame_unselected", "pane_surround", "terminal"].contains(&part)
}

pub(super) fn nodes<'a>(snapshot: &'a ConfigurationSnapshot, client: &str) -> &'a [Node] {
    snapshot.clients.get(client).unwrap_or(&snapshot.saved)
}

/// The settings that name the theme in one layer.
pub(super) fn used(nodes: &[Node], theme: &str) -> Vec<String> {
    let uses = USES.iter().filter(|(setting, _)| {
        let mut nodes = nodes.iter();
        let node = nodes.find(|node| node.name == *setting);
        match node.and_then(|node| node.arguments.first()) {
            Some(name) => name == theme,
            // A theme with this name applies where none is chosen.
            None => *setting == "theme" && theme == "default",
        }
    });
    uses.map(|(_, label)| (*label).to_owned()).collect()
}

pub(super) fn uses(nodes: &[Node], theme: &str) -> String {
    used(nodes, theme).join(", ")
}

pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[
            ("Theme", None, 1),
            ("Used as", Some(24), 2),
            ("Changed", Some(8), 1),
        ],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let add = site.clone();
            let help = "Start from the colors of another theme.";
            let mut rows = vec![Row::top(
                "add",
                "Add theme…",
                help,
                move |host, request| pick_base(host, &add, request.scope().view),
            )];
            if !named_in(session_edits(opened.draft.snapshot())).is_empty() {
                let help = "Save every theme as the session has it now.";
                rows.push(keep_row(site, None, help));
            }
            rows.extend(opened.reset_rows());
            rows.extend(opened.removed_rows(host));
            rows.extend(theme_rows(&opened, 3, |site, name| {
                let site = site.clone();
                Box::new(move |host, request| theme_page(host, &site, &name, request.scope().view))
            }));
            Ok(rows)
        },
    )
}

type Run = Box<dyn Fn(&mut Host<'_>, palette::Request) -> Response>;

/// Every theme, with those in use and those that these pages changed first.
/// The table shows the first `columns` of its name, use and change.
fn theme_rows(opened: &Opened, columns: usize, run: impl Fn(&Site, String) -> Run) -> Vec<Row> {
    let (site, snapshot) = (&opened.site, opened.draft.snapshot());
    let inspection = Inspection::new(snapshot, &site.client);
    let themes = theme_names(snapshot, &site.client).into_iter().map(|name| {
        let state = inspection.entry(&["themes".into(), name.clone()]);
        let changed = match (state.overridden, state.managed) {
            (true, _) => "Session",
            (_, true) => "Saved",
            _ => "",
        };
        (uses(nodes(snapshot, &site.client), &name), changed, name)
    });
    let mut themes: Vec<_> = themes.collect();
    themes.sort_by_key(|(used, changed, _)| (used.is_empty(), changed.is_empty()));
    let rows = themes.into_iter().map(|(used, changed, name)| {
        Row::entry(
            &format!("theme:{name}"),
            &[&name, &used, changed][..columns],
            Searched::new(&name, &[], &[&used, "theme"], ""),
            run(site, name.clone()),
        )
    });
    rows.collect()
}

fn pick_base(host: &mut Host<'_>, site: &Site, to: u64) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&["choose a theme to start from"]),
        "",
        &[("Theme", None, 1)],
        move |host| {
            let opened = opened.listing(host)?;
            Ok(theme_rows(&opened, 1, |site, base| {
                let site = site.clone();
                Box::new(move |host, _| {
                    let snapshot = site.kept.inspection.read(host)?;
                    selected_theme(&snapshot, &site.client, &base)?;
                    new_form(&site, &base, to)
                })
            }))
        },
    )
}

fn new_form(site: &Site, base: &str, to: u64) -> Response {
    let field = input(
        palette::text,
        "name",
        "Name",
        "",
        "Required. Name of the new theme.",
    )?;
    let (site_, base_) = (site.clone(), base.to_owned());
    let submit = move |host: &mut Host<'_>, values: &Values, destination: Destination| {
        let name = read_name(values, "Name")?;
        let snapshot = inspect(host, &base_)?;
        let theme = find(&snapshot, &site_.client, &base_);
        let theme = theme.ok_or_else(|| message(format!("The theme {base_} is gone")))?;
        let write = Write {
            site: site_.clone(),
            theme: name.clone(),
            part: None,
            old: find(&snapshot, &site_.client, &name).map(|_| bare(&name)),
            new: Some(Node {
                name: name.clone(),
                ..theme
            }),
            reset: false,
            destination,
            to,
            list: to,
            text: format!("Theme {name} added"),
        };
        if write.old.is_none() {
            return write.run(host, false);
        }
        let title = format!("The theme {name} exists. Replace its colors?");
        show(confirm(&title, move |host| write.clone().run(host, true)))
    };
    let title = site.title(&["add a copy of", base]);
    let title = title.replace("copy of / ", "copy of ");
    show(destination_form(&title, vec![field], false, submit))
}

fn inspect(host: &mut Host<'_>, theme: &str) -> Result<ConfigurationSnapshot, Error> {
    let command = PluginCommand::InspectConfiguration(Some(theme.to_owned()));
    host.call(command, configuration)
}

/// Whether the session has this theme and the saved configuration does not.
pub(super) fn only_in_session(snapshot: &ConfigurationSnapshot, client: &str, theme: &str) -> bool {
    find(snapshot, client, theme).is_some() && in_layer(&snapshot.saved, theme).is_none()
}

/// What saves a theme that only the session has, with every color. Nothing for any other theme.
pub(super) fn unsaved(
    host: &mut Host<'_>,
    snapshot: &ConfigurationSnapshot,
    client: &str,
    theme: &str,
) -> Result<Vec<Patch>, Error> {
    if !only_in_session(snapshot, client, theme) {
        return Ok(vec![]);
    }
    let colors = inspect(host, theme)?;
    if colors.revision != snapshot.revision {
        return Err(message("The configuration changed. Try again."));
    }
    let node = find(&colors, client, theme);
    Ok(vec![Patch {
        path: vec!["themes".into(), theme.into()],
        node: Some(node.ok_or_else(|| message(format!("The theme {theme} is gone")))?),
        reset: false,
    }])
}

fn in_layer(nodes: &[Node], theme: &str) -> Option<Node> {
    let themes = nodes.iter().find(|node| node.name == "themes")?;
    themes
        .children
        .iter()
        .find(|node| node.name == theme)
        .cloned()
}

fn find(snapshot: &ConfigurationSnapshot, client: &str, theme: &str) -> Option<Node> {
    in_layer(nodes(snapshot, client), theme)
}

fn selected_theme(
    snapshot: &ConfigurationSnapshot,
    client: &str,
    theme: &str,
) -> Result<Node, Error> {
    find(snapshot, client, theme).ok_or_else(|| {
        message(format!(
            "The theme {theme} is gone. Go back to the theme list and choose another."
        ))
    })
}

fn part_of(theme: Option<&Node>, part: &str) -> Option<Node> {
    theme?
        .children
        .iter()
        .find(|node| node.name == part)
        .cloned()
}

/// Opens the page of the Theme setting with this theme chosen.
fn use_row(site: &Site, theme: &str, nodes: &[Node]) -> Option<Row> {
    let set = |name: &str| {
        nodes
            .iter()
            .any(|node| node.name == name && !node.arguments.is_empty())
    };
    if uses(nodes, theme).split(", ").any(|used| used == "Theme") {
        return None;
    }
    let help = if set("theme_dark") && set("theme_light") {
        "Your dark and light themes take priority over it."
    } else {
        "Make it the theme of Yinz."
    };
    let (site, theme) = (site.clone(), theme.to_owned());
    Some(Row::top(
        "use",
        "Use this theme…",
        help,
        move |host, request| {
            let snapshot = site.kept.inspection.read(host)?;
            selected_theme(&snapshot, &site.client, &theme)?;
            let draft = Draft::open(snapshot, &site.client, "theme").map_err(message)?;
            let mut form = setting_form(&draft, &site.client, request.scope().view)?;
            for field in &mut form.fields {
                if let Field::Choice {
                    options,
                    initial_value,
                    ..
                } = field
                    && options.contains(&theme)
                {
                    *initial_value = Some(theme.clone());
                }
            }
            show(form)
        },
    ))
}

/// The parts of one theme. `list` is the page to go back to if the theme is removed.
pub(super) fn theme_page(host: &mut Host<'_>, site: &Site, theme: &str, list: u64) -> Response {
    let (opened, name) = (site.clone(), theme.to_owned());
    let colors = Rc::new(InspectionCache {
        theme: Some(name.clone()),
        ..Default::default()
    });
    table::list(
        host,
        &site.title(&[theme]),
        "",
        &[
            ("Part", Some(24), 1),
            ("Colors", Some(30), 2),
            ("What it colors", None, 3),
        ],
        move |host| {
            let snapshot = colors.read(host)?;
            let theme = selected_theme(&snapshot, &opened.client, &name)?;
            let used = use_row(&opened, &name, nodes(&snapshot, &opened.client));
            let mut rows: Vec<_> = used.into_iter().collect();
            for part in &PARTS {
                let node = part_of(Some(&theme), stored(part.name));
                if node.is_none() && part.name == BRIGHT {
                    continue;
                }
                let shown = summary(part.name, node.as_ref());
                let (site, theme) = (opened.clone(), name.clone());
                let colors = colors.clone();
                rows.push(Row::entry(
                    part.name,
                    &[part.label, &shown, part.help],
                    Searched::new(part.label, &[part.name], &[&shown], part.help),
                    move |host, request| {
                        let snapshot = colors.read(host)?;
                        part_form(&site, &snapshot, &theme, part, request.scope().view)
                    },
                ));
            }
            let path = ["themes".to_owned(), name.clone()];
            if !Unsaved::of(&snapshot, &opened.client, &name)
                .lines
                .is_empty()
            {
                let help = "Save this theme as the session has it now.";
                rows.push(keep_row(&opened, Some(&name), help));
            }
            for (id, label, destination) in resets(&snapshot, &path) {
                let (site, theme) = (opened.clone(), name.clone());
                let (label, help) = match removal(host, &snapshot, &name, &destination) {
                    Ok(Some(removal)) => ("Remove theme…".to_owned(), removal.help),
                    Ok(None) => (
                        format!("{}…", label.replace("change", "changes")),
                        "Every part of this theme goes back to its earlier colors.",
                    ),
                    Err(_) => (
                        "Retry theme preview…".to_owned(),
                        "Could not check whether this change would remove the theme. Try again.",
                    ),
                };
                rows.push(Row::bottom(id, &label, help, move |host, request| {
                    let mut write =
                        Write::reset(&site, &theme, None, &destination, request.scope().view);
                    write.list = list;
                    write.reset_theme(host, None)
                }));
            }
            Ok(rows)
        },
    )
}

/// The first colors of a part.
fn summary(part: &str, node: Option<&Node>) -> String {
    let Some(node) = node else {
        return NOT_SET.into();
    };
    let texts: Vec<_> = colors(part)
        .iter()
        .filter_map(|(name, _)| color_text(color_node(node, name)?))
        .collect();
    let shown: Vec<_> = texts.iter().take(3).map(String::as_str).collect();
    let more = texts.len() - shown.len();
    let shown = shown.join(" ");
    if more == 0 {
        return shown;
    }
    format!("{shown} +{more}")
}

fn color_node<'a>(part: &'a Node, name: &str) -> Option<&'a Node> {
    if name.is_empty() {
        return Some(part);
    }
    part.children.iter().find(|color| color.name == name)
}

/// `#1e66f5`, or a number of the 256 color palette.
fn color_text(color: &Node) -> Option<String> {
    let channel = |value: &Value| value.as_u64().and_then(|value| u8::try_from(value).ok());
    match &color.arguments[..] {
        [red, green, blue] => {
            let [red, green, blue] = [channel(red)?, channel(green)?, channel(blue)?];
            Some(format!("#{red:02x}{green:02x}{blue:02x}"))
        },
        [one] => Some(scalar_text(one)),
        _ => None,
    }
}

/// The stored form of what the user typed.
fn read_color(text: &str, label: &str, indexed: bool) -> Result<Vec<Value>, Error> {
    let wrong = || message(format!("{label}: {text:?} is not a color"));
    if let Some(digits) = text.strip_prefix('#') {
        let hex = digits.chars().map(|digit| digit.to_digit(16));
        let hex: Option<Vec<_>> = hex.collect();
        let hex = hex.ok_or_else(wrong)?;
        return match hex[..] {
            [red, green, blue] => Ok([red, green, blue].map(|digit| json!(digit * 17)).into()),
            [_, _, _, _, _, _] => Ok(hex
                .chunks(2)
                .map(|pair| json!(pair[0] * 16 + pair[1]))
                .collect()),
            _ => Err(wrong()),
        };
    }
    let numbers = text.split([' ', ',']).filter(|word| !word.is_empty());
    let numbers = numbers.map(|word| word.parse::<u8>().map(Value::from));
    let numbers: Vec<_> = numbers.collect::<Result<_, _>>().map_err(|_| wrong())?;
    match numbers.len() {
        3 => Ok(numbers),
        1 if indexed => Ok(numbers),
        _ => Err(wrong()),
    }
}

fn part_form(
    site: &Site,
    snapshot: &ConfigurationSnapshot,
    theme: &str,
    part: &'static Named,
    to: u64,
) -> Response {
    let selected = selected_theme(snapshot, &site.client, theme)?;
    let old = part_of(Some(&selected), stored(part.name));
    let shown = |name: &str| {
        let color = old.as_ref().and_then(|part| color_node(part, name));
        color.and_then(color_text).unwrap_or_default()
    };
    let indexed = stored(part.name) != "terminal";
    let help = if indexed { COLOR_HELP } else { RGB_HELP };
    let fields = colors(part.name).into_iter().map(|(name, label)| {
        let id = if name.is_empty() { "color" } else { &name };
        input(palette::text, id, &label, &shown(&name), help)
    });
    let fields: Vec<Field> = fields.collect::<Result<_, _>>()?;
    let submit = {
        let (site, theme, old) = (site.clone(), theme.to_owned(), old.clone());
        move |host: &mut Host<'_>, values: &Values, destination: Destination| {
            let new = read_part(part, old.as_ref(), values)?;
            let write = Write {
                site: site.clone(),
                theme: theme.clone(),
                part: Some(part),
                old: old.clone(),
                new,
                reset: false,
                destination,
                to,
                list: to,
                text: format!("{} of {theme} changed", part.label),
            };
            write.run(host, false)
        }
    };
    let title = site.title(&[theme, part.label]);
    let mut form = destination_form(&title, fields, false, submit);
    let mut lines = vec![part.help];
    if optional(part.name) {
        lines.push(match colors(part.name).len() {
            1 => "Leave the color empty if the theme should not set it.",
            _ => "Leave every color empty if the theme should not set it.",
        });
    }
    if part.name == "terminal" && old.is_none() {
        lines.push("The bright colors start as copies of these.");
    }
    form.description = escape_literal(&lines.join("\n"));
    let path = ["themes", theme, stored(part.name)].map(str::to_owned);
    for (id, label, destination) in resets(snapshot, &path) {
        let write = Write::reset(site, theme, Some(part), &destination, to);
        form.actions.push(action(id, label, move |host, _| {
            write.clone().run(host, true)
        }));
    }
    show(form)
}

/// Colors that the user did not change keep the form that they have.
fn read_part(part: &Named, old: Option<&Node>, values: &Values) -> Result<Option<Node>, Error> {
    let none = bare(stored(part.name));
    let indexed = stored(part.name) != "terminal";
    let first = old.is_none();
    let old = old.unwrap_or(&none);
    let mut new = old.clone();
    let mut empty = vec![];
    let colors = colors(part.name);
    for (name, label) in &colors {
        let id = if name.is_empty() {
            "color"
        } else {
            name.as_str()
        };
        let was = color_node(old, name)
            .and_then(color_text)
            .unwrap_or_default();
        let text = values.get(id).map_or(was.as_str(), |text| text.trim());
        if text.is_empty() {
            empty.push(label.as_str());
            continue;
        }
        if text == was {
            continue;
        }
        let color = read_color(text, label, indexed)?;
        if name.is_empty() {
            new.arguments = color;
            continue;
        }
        match new.children.iter_mut().find(|child| child.name == *name) {
            Some(child) => child.arguments = color,
            None => new.children.push(Node {
                arguments: color,
                ..bare(name)
            }),
        }
    }
    if first && indexed && !new.children.is_empty() {
        // The host takes all accents of a style or none, also those that no field shows.
        let main = new.children[0].arguments.clone();
        for (name, _) in STYLE
            .iter()
            .filter(|(name, _)| name.starts_with("emphasis"))
        {
            if !new.children.iter().any(|color| color.name == *name) {
                new.children.push(Node {
                    arguments: main.clone(),
                    ..bare(name)
                });
            }
        }
    }
    if first && part.name == "terminal" {
        // The host takes all 16 colors or none.
        let bright = new
            .children
            .iter()
            .filter(|color| !["foreground", "background"].contains(&color.name.as_str()));
        let bright = bright.map(|color| Node {
            name: format!("bright_{}", color.name),
            ..color.clone()
        });
        let bright: Vec<_> = bright.collect();
        new.children.extend(bright);
    }
    match &empty[..] {
        [] => Ok(Some(new)),
        all if all.len() == colors.len() && optional(part.name) => Ok(None),
        // The host fills in a background that is not there.
        ["Background"] if indexed => {
            new.children.retain(|color| color.name != "background");
            Ok(Some(new))
        },
        [first, ..] => Err(message(format!("{first} is required"))),
    }
}

const REMOVE_HELP: &str = "Deletes this theme and all its colors.";

#[derive(PartialEq)]
struct Removal {
    help: &'static str,
    clients: Vec<String>,
    usage: String,
}

/// A session reset exposes each live base, which can differ from the files on disk.
fn removal(
    host: &mut Host<'_>,
    snapshot: &ConfigurationSnapshot,
    theme: &str,
    destination: &Destination,
) -> Result<Option<Removal>, Error> {
    let edit = Edit {
        revision: snapshot.revision.clone(),
        destination: destination.clone(),
        patches: vec![],
        reset: vec![vec!["themes".into(), theme.into()]],
        preview: true,
    };
    let below = send(host, edit)?;
    let mut clients = Vec::new();
    let mut usage = BTreeSet::new();
    let help = match destination {
        Destination::Session => {
            for (id, layer) in &snapshot.clients {
                let after = below
                    .clients
                    .get(id)
                    .ok_or_else(|| message("The session changed. Try the theme preview again."))?;
                if in_layer(layer, theme).is_some() && in_layer(after, theme).is_none() {
                    clients.push(id.clone());
                    usage.extend(used(layer, theme));
                }
            }
            if clients.is_empty() {
                return Ok(None);
            }
            if clients.len() != snapshot.clients.len() {
                "Removes this theme and all its colors from some clients. Other clients return to their earlier colors."
            } else if in_layer(&below.saved, theme).is_some() {
                "Removes this theme and all its colors from this session. The saved theme stays on disk."
            } else {
                REMOVE_HELP
            }
        },
        Destination::Permanent => {
            if in_layer(&below.saved, theme).is_some() {
                return Ok(None);
            }
            for layer in snapshot.clients.values().chain([&snapshot.saved]) {
                usage.extend(used(layer, theme));
            }
            REMOVE_HELP
        },
    };
    Ok(Some(Removal {
        help,
        clients,
        usage: usage.into_iter().collect::<Vec<_>>().join(", "),
    }))
}

/// Offers to save the session's changes to every theme, or to the one called `only`.
fn keep_row(site: &Site, only: Option<&str>, help: &str) -> Row {
    let (site, only) = (site.clone(), only.map(str::to_owned));
    Row::bottom("keep", KEEP, help, move |host, request| {
        let unsaved = Unsaved::read(host, &site.client, only.as_deref())?;
        show(unsaved.form(&site, only.clone(), request.scope().view, ""))
    })
}

/// The themes that the session has in another form than the saved configuration.
struct Unsaved {
    revision: String,
    /// What saves them, one theme or part at a time.
    patches: Vec<Patch>,
    lines: Vec<String>,
}

impl Unsaved {
    fn read(host: &mut Host<'_>, client: &str, only: Option<&str>) -> Result<Self, Error> {
        let names = super::inspect(host)?;
        let mut unsaved = Self {
            revision: names.revision.clone(),
            patches: vec![],
            lines: vec![],
        };
        let mut themes = named_in(session_edits(&names));
        themes.retain(|theme| only.is_none_or(|only| only == *theme));
        for theme in themes {
            // The colors of one theme come with its own inspection.
            let snapshot = inspect(host, theme)?;
            if snapshot.revision != unsaved.revision {
                return Err(message("The configuration changed. Try again."));
            }
            let Self { patches, lines, .. } = Self::of(&snapshot, client, theme);
            unsaved.patches.extend(patches);
            unsaved.lines.extend(lines);
        }
        Ok(unsaved)
    }

    /// The changes to one theme in the inspection that has its colors.
    fn of(snapshot: &ConfigurationSnapshot, client: &str, theme: &str) -> Self {
        let mut unsaved = Self {
            revision: snapshot.revision.clone(),
            patches: vec![],
            lines: vec![],
        };
        if !named_in(session_edits(snapshot)).contains(theme) {
            return unsaved;
        }
        let session = find(snapshot, client, theme);
        unsaved.compare(theme, in_layer(&snapshot.saved, theme), session.clone());
        // Only saving the whole theme ends a change of the session to the whole theme.
        let whole = session_edits(snapshot).any(|path| path.len() == 2 && path[1] == theme);
        if whole && !unsaved.patches.is_empty() {
            unsaved.patches = vec![Patch {
                path: vec!["themes".into(), theme.into()],
                node: session,
                reset: false,
            }];
        }
        unsaved
    }

    fn compare(&mut self, theme: &str, saved: Option<Node>, session: Option<Node>) {
        let mut add = |path: &[&str], line, node| {
            self.lines.push(line);
            self.patches.push(Patch {
                path: path.iter().map(|part| (*part).to_owned()).collect(),
                node,
                reset: false,
            });
        };
        let (saved, session) = match (saved, session) {
            (Some(saved), Some(session)) => (saved, session),
            (None, None) => return,
            (saved, session) => {
                let sign = if saved.is_none() { '+' } else { '-' };
                return add(&["themes", theme], format!("{sign} {theme}"), session);
            },
        };
        let gone = saved.children.iter();
        let gone = gone.filter(|old| session.children.iter().all(|new| new.name != old.name));
        for part in session
            .children
            .iter()
            .chain(gone)
            .map(|part| part.name.as_str())
        {
            let [old, new] = [&saved, &session].map(|theme| part_of(Some(theme), part));
            if old == new {
                continue;
            }
            let path = ["themes", theme, part];
            let [was, now] = [&old, &new].map(|node| summary(part, node.as_ref()));
            let mut line = format!("~ {}", title(&path.map(str::to_owned)));
            // The first colors can be the same.
            if was != now {
                line.push_str(&format!(": {was} → {now}"));
            }
            add(&path, line, new);
        }
    }

    fn form(self, site: &Site, only: Option<String>, to: u64, note: &str) -> palette::Form {
        let site = site.clone();
        let mut names = vec![];
        names.extend(only.as_deref());
        names.push("save session changes");
        let title = site.title(&names);
        let mut lines = vec![clipped_lines(&self.lines)];
        if self.lines.is_empty() {
            lines = vec!["There is nothing to save.".into()];
        }
        lines.insert(0, note.to_owned());
        lines.retain(|line| !line.is_empty());
        let submit = move |host: &mut Host<'_>, _: &Values, destination: Destination| {
            let now = Self::read(host, &site.client, only.as_deref())?;
            if now.patches != self.patches {
                let note = "The session changed meanwhile. This is what it has now:";
                return show(now.form(&site, only.clone(), to, note));
            }
            if now.patches.is_empty() {
                return Ok(back(to, NO_CHANGE));
            }
            let edit = Edit {
                revision: now.revision,
                destination,
                patches: now.patches,
                reset: vec![],
                preview: false,
            };
            send(host, edit)?;
            let mut others = vec![];
            for theme in named_in(self.patches.iter().map(|patch| &patch.path[..])) {
                let saved = inspect(host, theme)?.saved;
                let patches = self.patches.iter();
                let patches = patches.filter(|patch| patch.path[1] == theme);
                let lost = patches.filter(|patch| !kept(&saved, patch));
                others.extend(lost.map(|patch| super::format::title(&patch.path)));
            }
            let what = only.as_deref().unwrap_or(site.section.label);
            let end = match others.join(", ") {
                others if others.is_empty() => String::new(),
                others => format!(". Another configuration file still decides {others}."),
            };
            Ok(back(to, &format!("{what} (saved){end}")))
        };
        let mut form = destination_form(&title, vec![], true, submit);
        form.description = escape_literal(&lines.join("\n"));
        form
    }
}

/// Whether the saved configuration has what the patch wrote. Another file can come after the one
/// that these pages write.
fn kept(saved: &[Node], patch: &Patch) -> bool {
    // The host fills in colors that a theme leaves out.
    fn covers(held: &Node, wanted: &Node) -> bool {
        held.arguments == wanted.arguments
            && wanted.children.iter().all(|child| {
                let mut same = held
                    .children
                    .iter()
                    .filter(|other| other.name == child.name);
                same.any(|other| covers(other, child))
            })
    }
    let theme = in_layer(saved, &patch.path[1]);
    let held = match patch.path.get(2) {
        Some(part) => part_of(theme.as_ref(), part),
        None => theme,
    };
    match (held, &patch.node) {
        (Some(held), Some(wanted)) => covers(&held, wanted),
        (held, wanted) => held.is_none() && wanted.is_none(),
    }
}

/// What these pages changed at a path, with the button that takes it back. A change to the whole
/// theme covers its parts, and only the theme can drop it.
fn resets(
    snapshot: &ConfigurationSnapshot,
    path: &[String],
) -> Vec<(&'static str, &'static str, Destination)> {
    let within = |other: &[String]| other.starts_with(path);
    let around = |other: &[String]| other.len() < path.len() && path.starts_with(other);
    let patches = snapshot.overrides.iter();
    let patches: Vec<_> = patches
        .filter(|patch| !patch.reset)
        .map(|patch| &patch.path)
        .collect();
    let mut found = vec![];
    for (paths, id, label, destination) in [
        (patches, "undo", "Undo session change", Destination::Session),
        (
            snapshot.managed.iter().collect(),
            "forget",
            "Forget saved change",
            Destination::Permanent,
        ),
    ] {
        if paths.iter().any(|path| within(path)) && !paths.iter().any(|path| around(path)) {
            found.push((id, label, destination));
        }
    }
    found
}

/// One change to a theme on its way to the host.
#[derive(Clone)]
struct Write {
    site: Site,
    theme: String,
    /// The part to change, or the whole theme.
    part: Option<&'static Named>,
    /// What the page showed.
    old: Option<Node>,
    /// The new value. Nothing takes the part out of the theme.
    new: Option<Node>,
    /// Take back what these pages changed, in place of a new value.
    reset: bool,
    destination: Destination,
    to: u64,
    /// The page to go back to if the theme is gone.
    list: u64,
    text: String,
}

impl Write {
    fn reset(
        site: &Site,
        theme: &str,
        part: Option<&'static Named>,
        destination: &Destination,
        to: u64,
    ) -> Self {
        let what = match destination {
            Destination::Session => "Undo session changes",
            Destination::Permanent => "Forget saved changes",
        };
        Self {
            site: site.clone(),
            theme: theme.into(),
            part,
            old: None,
            new: None,
            reset: true,
            destination: destination.clone(),
            to,
            list: to,
            text: what.into(),
        }
    }

    /// A refused preview cannot authorize a write. Preview again on activation and
    /// confirmation, then submit only the revision whose effect the user approved.
    fn reset_theme(
        &self,
        host: &mut Host<'_>,
        approved: Option<(&str, Option<&Removal>)>,
    ) -> Response {
        let snapshot = inspect(host, &self.theme)?;
        selected_theme(&snapshot, &self.site.client, &self.theme)?;
        if !resets(&snapshot, &self.path())
            .iter()
            .any(|(_, _, dest)| *dest == self.destination)
        {
            return Err(message(
                "These theme changes are gone. Go back to the theme list.",
            ));
        }
        let effect = removal(host, &snapshot, &self.theme, &self.destination)?;
        let revision = snapshot.revision;
        if approved == Some((&revision, effect.as_ref())) {
            send(
                host,
                Edit {
                    revision,
                    destination: self.destination.clone(),
                    patches: vec![],
                    reset: vec![self.path()],
                    preview: false,
                },
            )?;
            return self.report(host, &self.text, None);
        }
        let remove = effect.is_some();
        let question = if remove {
            format!("Remove the theme {}?", self.theme)
        } else {
            format!("{} to {}?", self.text, self.theme)
        };
        let mut help = String::new();
        if let Some(removal) = &effect {
            help.push_str(removal.help);
            let usage = &removal.usage;
            if !usage.is_empty() {
                help.push_str(&format!(
                    "\nIt is in use as {usage}. Yinz then falls back to another theme."
                ));
            }
        }
        let write = self.clone();
        let mut form = confirm(&question, move |host| {
            write.reset_theme(host, Some((&revision, effect.as_ref())))
        });
        if remove {
            form.description = escape_literal(&help);
            form.submit_label = "Remove theme".into();
        }
        if approved.is_some() {
            // Replace the armed question so Cancel and Esc both return to the theme.
            return Ok(Outcome::Return {
                to: self.to,
                notification: None,
                view: Some(palette::Page::Form(form)),
            });
        }
        show(form)
    }

    fn path(&self) -> Vec<String> {
        let mut path = vec!["themes".to_owned(), self.theme.clone()];
        path.extend(self.part.map(|part| stored(part.name).to_owned()));
        path
    }

    fn now(&self, nodes: &[Node]) -> Option<Node> {
        let theme = in_layer(nodes, &self.theme);
        match self.part {
            Some(part) => part_of(theme.as_ref(), stored(part.name)),
            None => theme.map(|theme| bare(&theme.name)),
        }
    }

    /// The session's whole theme with the new part in it.
    fn whole(&self, nodes: &[Node]) -> Option<Node> {
        let mut theme = in_layer(nodes, &self.theme)?;
        let name = stored(self.part?.name);
        let place = theme.children.iter().position(|part| part.name == name);
        theme.children.retain(|part| part.name != name);
        let place = place.unwrap_or(theme.children.len());
        theme.children.splice(place..place, self.new.clone());
        Some(theme)
    }

    fn done(&self, host: &mut Host<'_>, text: &str) -> Response {
        let mut outcome = back(self.to, text);
        if self.part.is_none()
            && self.new.is_some()
            && let Outcome::Return { view, .. } = &mut outcome
        {
            // Adding the theme succeeded even if another change prevents opening its page.
            match theme_page(host, &self.site, &self.theme, self.list) {
                Ok(Outcome::View(page)) => *view = Some(page),
                Err(error) => {
                    return Ok(back(
                        self.to,
                        &format!("{text}. Could not open the theme. {error}"),
                    ))
                },
                _ => {},
            }
        }
        Ok(outcome)
    }

    /// `replace` is whether the user agreed to replace values that are not those of the page.
    fn run(self, host: &mut Host<'_>, replace: bool) -> Response {
        let mut error = None;
        for _ in 0..ATTEMPTS {
            let snapshot = inspect(host, &self.theme)?;
            let client = nodes(&snapshot, &self.site.client);
            let saves = self.destination == Destination::Permanent;
            // One part of a theme that is not saved yet would be a theme without its other colors.
            let unsaved = saves && !self.reset && in_layer(&snapshot.saved, &self.theme).is_none();
            let whole = if unsaved { self.whole(client) } else { None };
            let now = self.now(client);
            if let Some(part) = self.part.filter(|_| !replace) {
                let holds = |nodes: &[Node]| self.now(nodes) == self.new;
                let mut clients = snapshot.clients.values();
                let held = clients.all(|nodes| holds(nodes)) && (!saves || holds(&snapshot.saved));
                if held && whole.is_none() {
                    return self.done(host, NO_CHANGE);
                }
                if now != self.old && now != self.new {
                    return show(self.ask(part, now.as_ref()));
                }
            }
            let revision = snapshot.revision.clone();
            let text = match whole {
                Some(_) => format!("Theme {} saved", self.theme),
                None => plain(&self.text),
            };
            let (path, node) = match whole {
                Some(theme) => (self.path()[..2].to_vec(), Some(theme)),
                None => (self.path(), self.new.clone()),
            };
            let patches = vec![Patch {
                path,
                node,
                reset: false,
            }];
            let (patches, reset) = match self.reset {
                true => (vec![], vec![self.path()]),
                false => (patches, vec![]),
            };
            let edit = Edit {
                revision: revision.clone(),
                destination: self.destination.clone(),
                patches: patches.clone(),
                reset,
                preview: false,
            };
            match send(host, edit) {
                Ok(_) => return self.report(host, &text, patches.first()),
                Err(refusal) => error = Some(refusal),
            }
            // Nothing was written. Another try can only help if the configuration changed.
            if inspect(host, &self.theme)?.revision == revision {
                break;
            }
        }
        Err(error.unwrap_or_else(|| message("The configuration keeps changing. Try again.")))
    }

    fn ask(&self, part: &Named, now: Option<&Node>) -> palette::Form {
        let write = self.clone();
        let title = format!(
            "{} of {} changed meanwhile. Replace the new colors?",
            part.label, self.theme
        );
        let mut form = confirm(&title, move |host| write.clone().run(host, true));
        let (now, mine) = (
            summary(part.name, now),
            summary(part.name, self.new.as_ref()),
        );
        form.description = escape_literal(&format!("Now: {now}\nYours: {mine}"));
        form
    }

    fn report(&self, host: &mut Host<'_>, text: &str, patch: Option<&Patch>) -> Response {
        let Some(patch) = patch else {
            let after = inspect(host, &self.theme)?;
            if find(&after, &self.site.client, &self.theme).is_none() {
                let place = match self.destination {
                    Destination::Session => "this session",
                    Destination::Permanent => "saved",
                };
                return Ok(back(
                    self.list,
                    &format!("Theme {} removed ({place})", self.theme),
                ));
            }
            let of = self
                .part
                .map_or_else(String::new, |part| format!("{} of ", part.label));
            let done = match self.destination {
                Destination::Session => "session change undone",
                Destination::Permanent => "saved change forgotten",
            };
            return self.done(host, &format!("{of}{} ({done})", self.theme));
        };
        if self.destination == Destination::Session {
            return self.done(host, &format!("{text} (this session)"));
        }
        let end = if kept(&inspect(host, &self.theme)?.saved, patch) {
            ""
        } else {
            ". Another configuration file still decides it."
        };
        let place = if patch.path.len() == 2 && self.part.is_some() {
            ""
        } else {
            " (saved)"
        };
        self.done(host, &format!("{text}{place}{end}"))
    }
}
