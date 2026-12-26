//! The values of an action as named form fields.

use super::{
    choice_field,
    format::{can_show, clip_marked, plain, scalar_text},
    input, message, text,
    text::MODES,
};
use crate::configuration_drafts::Scalar;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    palette::{self, Field, Values},
    types::configuration::{ConfigurationSnapshot, Node},
    Error,
};

/// What a field shows for each value of a fixed set.
type Options = &'static [(&'static str, &'static str)];

const SIDES: Options = &[
    ("Left", "left"),
    ("Right", "right"),
    ("Up", "up"),
    ("Down", "down"),
];
const LEFT_RIGHT: Options = &[("Left", "left"), ("Right", "right")];
const UP_DOWN: Options = &[("Up", "up"), ("Down", "down")];
const MOVE_PANE: Options = &[
    ("Next pane", ""),
    ("Left", "left"),
    ("Right", "right"),
    ("Up", "up"),
    ("Down", "down"),
];
const NEW_PANE: Options = &[
    ("Where there is most room", ""),
    ("Right", "right"),
    ("Below", "down"),
    ("Left", "left"),
    ("Above", "up"),
    ("Stacked on this pane", "stacked"),
];
const RESIZE: Options = &[
    ("Larger on all sides", "Increase"),
    ("Smaller on all sides", "Decrease"),
    ("Larger to the left", "Increase left"),
    ("Larger to the right", "Increase right"),
    ("Larger at the top", "Increase up"),
    ("Larger at the bottom", "Increase down"),
    ("Smaller from the left", "Decrease left"),
    ("Smaller from the right", "Decrease right"),
    ("Smaller from the top", "Decrease up"),
    ("Smaller from the bottom", "Decrease down"),
];
const FRAMES: Options = &[
    ("Borders and titles", "full"),
    ("Only titles", "titles"),
    ("Nothing", "none"),
];
const SEARCH: Options = &[("Down", "down"), ("Up", "up")];
const SEARCH_OPTIONS: Options = &[
    ("Case sensitivity", "CaseSensitivity"),
    ("Whole words", "WholeWord"),
    ("Wrap around", "Wrap"),
];
/// The children that say where a new pane goes. Each excludes the others.
const RUN_PLACES: Options = &[
    ("In the layout", ""),
    ("Floating", "floating"),
    ("In place of this pane", "in_place"),
    ("Stacked on this pane", "stacked"),
];
const PLUGIN_PLACES: Options = &[
    ("In the layout", ""),
    ("Floating", "floating"),
    ("In place of this pane", "in_place"),
];
/// The shipped key bindings say that an overlay is floating too, so this looks for it first.
const OPEN_PLACES: Options = &[
    ("In the layout", ""),
    ("Over the tab", "overlay"),
    ("Floating", "floating"),
    ("In place of this pane", "in_place"),
];
/// Actions that take more values than their forms have fields for.
const LARGE: [&str; 4] = [
    "Run",
    "LaunchOrFocusPlugin",
    "LaunchPlugin",
    "MessagePlugin",
];

/// Where an action keeps a value.
#[derive(Clone)]
enum Place {
    Argument(usize),
    /// Every argument from this one on.
    Rest(usize),
    Property(String),
    /// The argument of a child with this name.
    Child(&'static str),
    /// The one child of a set that is there, each with the value `true`.
    OneChild,
}

#[derive(Clone)]
enum Kind {
    Choice(Options),
    Mode,
    Plugin,
    Text,
    Lines,
    Number(i64, i64),
    Bytes,
    File,
    Directory,
    /// Enabled is the value `true`. The other one is no value.
    Flag,
    /// Disabled is the value `false`. The other one is no value.
    Unless,
    /// An argument of an action that this version does not know.
    Other(Value),
}

/// One field of an action.
#[derive(Clone)]
struct Slot {
    label: String,
    place: Place,
    kind: Kind,
    required: bool,
    help: &'static str,
}

const FOLDER: &str = "Leave empty for the folder of the focused pane.";
const TAB_NUMBER: &str = "A whole number, 1 or more.";
const GROUP: &str = "A whole number. yinz action list-tab-groups shows the IDs.";
const NAME_BYTES: &str = "Numbers from 0 to 255 with spaces between. Use 0 to start with no text.";

/// The fields of an action, in form order.
fn slots(node: &Node, templates: &[Node]) -> Vec<Slot> {
    use Kind::*;
    use Place::*;
    let slot = |label: &str, place: Place, kind: Kind, required: bool, help: &'static str| Slot {
        label: label.into(),
        place,
        kind,
        required,
        help,
    };
    let must = |label, place, kind, help| slot(label, place, kind, true, help);
    let may = |label, place, kind, help| slot(label, place, kind, false, help);
    let first = |label, options| vec![must(label, Argument(0), Choice(options), "")];
    match node.name.as_str() {
        "MoveFocus" | "MoveFocusOrTab" | "PanPane" | "MoveTextSelection" => {
            first("Direction", SIDES)
        },
        "MoveNotificationSelection" => first("Direction", UP_DOWN),
        "MoveTab" => first("Direction", LEFT_RIGHT),
        "MovePane" => first("Swap with", MOVE_PANE),
        "NewPane" => first("Place", NEW_PANE),
        "Resize" => first("Change", RESIZE),
        "SetPaneFrameStyle" => first("Frames", FRAMES),
        "Search" => first("Direction", SEARCH),
        "SearchToggleOption" => first("Option", SEARCH_OPTIONS),
        "SwitchToMode" => vec![must("Switch to", Argument(0), Mode, "")],
        "GoToTab" | "GoToTabInGroup" => {
            let number = Number(1, i64::from(u32::MAX));
            vec![must("Tab number", Argument(0), number, TAB_NUMBER)]
        },
        "SwitchTabGroup" | "CloseTabGroup" => {
            vec![must(
                "Group ID",
                Argument(0),
                Number(0, i64::from(u32::MAX)),
                GROUP,
            )]
        },
        "RenameTabGroup" => vec![
            must(
                "Group ID",
                Argument(0),
                Number(0, i64::from(u32::MAX)),
                GROUP,
            ),
            must("New name", Argument(1), Text, ""),
        ],
        "Write" => {
            let help = "Numbers from 0 to 255 with spaces between, such as 27 91 65.";
            vec![must("Bytes", Rest(0), Bytes, help)]
        },
        "PaneNameInput" | "TabNameInput" | "SearchInput" => {
            vec![must("First bytes", Rest(0), Bytes, NAME_BYTES)]
        },
        "WriteChars" => {
            let help = "Shift+Enter starts a new line.";
            vec![must("Text", Argument(0), Lines, help)]
        },
        "Notify" => vec![must("Text", Argument(0), Text, "")],
        "RenameSession" => vec![must("New name", Argument(0), Text, "")],
        "DumpScreen" => {
            let help = "Yinz replaces the file if it exists.";
            vec![must("File", Argument(0), File, help)]
        },
        "EditScrollback" => vec![may("Keep colors", Child("ansi"), Flag, "")],
        "SwitchSession" => vec![
            must("Session name", Property("name".into()), Text, ""),
            may(
                "Folder",
                Property("cwd".into()),
                Directory,
                "For a new session. Leave empty for the starting folder from the settings.",
            ),
            may(
                "Layout",
                Property("layout".into()),
                Text,
                "Layout of a new session. Leave empty for the default layout.",
            ),
        ],
        "NewTab" => vec![
            may(
                "Name",
                Child("name"),
                Text,
                "Leave empty for a numbered tab.",
            ),
            may("Folder", Child("cwd"), Directory, FOLDER),
            may(
                "Layout",
                Child("layout"),
                Text,
                "Name or file of a layout. Leave empty for the default layout.",
            ),
            may(
                "Go to the tab",
                Child("should_change_focus_to_new_tab"),
                Unless,
                "",
            ),
        ],
        "Run" => vec![
            must(
                "Program",
                Argument(0),
                Text,
                "Name or full path of the program, without arguments.",
            ),
            may("Arguments", Rest(1), Lines, "One on each line."),
            may("Place", OneChild, Choice(RUN_PLACES), ""),
            may("Folder", Child("cwd"), Directory, FOLDER),
            may("Close when done", Child("close_on_exit"), Flag, ""),
            may(
                "Pane name",
                Child("name"),
                Text,
                "Leave empty to show the command.",
            ),
            may("Start paused", Child("start_suspended"), Flag, ""),
        ],
        "LaunchOrFocusPlugin" => vec![
            must("Plugin", Argument(0), Plugin, ""),
            may("Place", OneChild, Choice(OPEN_PLACES), ""),
            may("Move to this tab", Child("move_to_focused_tab"), Flag, ""),
        ],
        "LaunchPlugin" => vec![
            must("Plugin", Argument(0), Plugin, ""),
            may("Place", OneChild, Choice(PLUGIN_PLACES), ""),
        ],
        "MessagePlugin" => vec![
            may("Plugin", Argument(0), Plugin, ""),
            must(
                "Message name",
                Child("name"),
                Text,
                "The plugin decides which names it knows.",
            ),
            may(
                "Message text",
                Child("payload"),
                Lines,
                "Leave empty for no text.",
            ),
        ],
        "MessagePluginId" => vec![
            must(
                "Plugin ID",
                Argument(0),
                Number(0, i64::from(u32::MAX)),
                "A whole number. yinz action list-panes shows the IDs.",
            ),
            must(
                "Message name",
                Child("name"),
                Text,
                "The plugin decides which names it knows.",
            ),
            may(
                "Message text",
                Child("payload"),
                Lines,
                "Leave empty for no text.",
            ),
        ],
        name if text::action(name).is_some() => vec![],
        // A newer host can have actions that this table does not describe.
        name => {
            let mut templates = templates.iter();
            let template = templates.find(|template| template.name == name);
            let arguments = template.unwrap_or(node).arguments.iter().enumerate();
            let arguments = arguments.map(|(index, value)| {
                let label = format!("{} value", ordinal(index));
                slot(&label, Argument(index), Other(value.clone()), true, "")
            });
            arguments.collect()
        },
    }
}

/// What the form of an action calls its first value, in the middle of a sentence.
pub(super) fn choice_label(action: &str, value: &str) -> Option<String> {
    let slots = slots(&bare(action), &[]);
    let Kind::Choice(options) = slots.first()?.kind else {
        return None;
    };
    let mut options = options.iter();
    let known = options.find(|(_, option)| option.eq_ignore_ascii_case(value));
    Some(known?.0.to_lowercase())
}

/// `1st`, `2nd`, `3rd`.
pub(super) fn ordinal(index: usize) -> String {
    let number = index + 1;
    let end = match (number % 10, number % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{number}{end}")
}

/// A page names other values up to this length.
const OTHERS_CHARS: usize = 60;

/// The fields of one action and how to read them back.
#[derive(Clone)]
pub(super) struct ActionFields {
    node: Node,
    slots: Vec<Slot>,
    plugins: Vec<String>,
}

impl ActionFields {
    /// `node` gives the initial values. A new action has only its name.
    pub fn new(node: &Node, snapshot: &ConfigurationSnapshot, plugins: Vec<String>) -> Self {
        let mut slots = slots(node, &snapshot.actions);
        // A field with a line for each argument cannot hold every argument.
        let fits = |value: &Value| {
            let text = scalar_text(value);
            !text.is_empty() && !text.contains('\n') && can_show(&text)
        };
        slots.retain(|slot| match (&slot.place, &slot.kind) {
            (Place::Rest(start), Kind::Lines) => node.arguments.iter().skip(*start).all(fits),
            _ => true,
        });
        Self {
            slots,
            node: node.clone(),
            plugins,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Whether the action can have values that no field here sets.
    pub fn is_large(&self) -> bool {
        LARGE.contains(&self.node.name.as_str()) || !self.others().is_empty()
    }

    /// What to say about the values that have no field. The advanced editor knows only an action
    /// that the configuration has.
    pub fn more(&self, stored: bool) -> Option<String> {
        if !stored {
            let later = "After you apply this, the advanced editor has more options.";
            return self.is_large().then(|| later.into());
        }
        let others: Vec<_> = self.others().iter().map(|name| text::words(name)).collect();
        let shown = clip_marked(&plain(&others.join(", ")), OTHERS_CHARS);
        (!others.is_empty()).then(|| format!("The advanced editor has its other values: {shown}."))
    }

    /// The names of values that have no field here, such as the size of a floating pane.
    fn others(&self) -> Vec<String> {
        let known = |name: &str| {
            self.slots
                .iter()
                .any(|slot| match (&slot.place, &slot.kind) {
                    (Place::Child(child), _) => *child == name,
                    (Place::OneChild, Kind::Choice(options)) => {
                        options.iter().any(|(_, value)| *value == name)
                    },
                    (Place::Property(property), _) => property == name,
                    _ => false,
                })
        };
        let children = self.node.children.iter().map(|child| &child.name);
        let names = children.chain(self.node.properties.keys());
        let names = names.filter(|name| !known(name)).cloned();
        let shown = self.slots.iter().map(|slot| match slot.place {
            Place::Argument(index) => index + 1,
            Place::Rest(_) => usize::MAX,
            _ => 0,
        });
        let hidden = self.node.arguments.len() > shown.max().unwrap_or(0);
        let arguments = hidden.then(|| "arguments".to_owned());
        arguments.into_iter().chain(names).collect()
    }

    /// `typed` replaces the initial values where the user came from another page.
    pub fn fields(&self, typed: &Values) -> Result<Vec<Field>, Error> {
        let slots = self.slots.iter().enumerate();
        slots
            .map(|(index, slot)| {
                let id = id(index);
                let current = self.current(slot);
                let initial = typed.get(&id).cloned().or(current);
                self.field(slot, &id, initial)
            })
            .collect()
    }

    fn field(&self, slot: &Slot, id: &str, initial: Option<String>) -> Result<Field, Error> {
        let (label, text) = (slot.label.as_str(), initial.clone().unwrap_or_default());
        if let Some(options) = self.options(slot) {
            let mut options: Vec<_> = options.into_iter().map(|(label, _)| label).collect();
            let known = options.contains(&text);
            if slot.required && !known && text.is_empty() {
                // The first option would look like a choice that the user made.
                options.insert(0, CHOOSE.into());
            } else if !known && !text.is_empty() {
                options.insert(0, text.clone());
            }
            let initial = if text.is_empty() {
                options[0].clone()
            } else {
                text
            };
            return choice_field(id, label, options, &initial);
        }
        let required = if slot.required { "Required. " } else { "" };
        let help = format!("{required}{}", slot.help);
        let kind = match slot.kind {
            Kind::Lines => palette::multiline,
            Kind::File => palette::file,
            Kind::Directory => palette::directory,
            _ => palette::text,
        };
        if !can_show(&text) {
            return Err(message(format!(
                "{label} has characters that this page cannot show. Use the advanced editor."
            )));
        }
        input(kind, id, label, &text, help.trim())
    }

    /// What a choice field offers, with the value of each option.
    fn options(&self, slot: &Slot) -> Option<Vec<(String, String)>> {
        let owned = |(label, value): &(&str, &str)| ((*label).into(), (*value).into());
        Some(match &slot.kind {
            Kind::Choice(options) => options.iter().map(owned).collect(),
            Kind::Mode => {
                let modes = MODES.iter();
                modes
                    .map(|mode| (mode.label.into(), mode.name.into()))
                    .collect()
            },
            Kind::Plugin => {
                let plugins = self.plugins.iter();
                let mut options: Vec<(String, String)> =
                    plugins.map(|name| (name.clone(), name.clone())).collect();
                if !slot.required {
                    options.insert(0, ("Every plugin".into(), String::new()));
                }
                options
            },
            Kind::Flag => vec![
                ("Disabled".into(), String::new()),
                ("Enabled".into(), "true".into()),
            ],
            Kind::Unless => vec![
                ("Enabled".into(), String::new()),
                ("Disabled".into(), "false".into()),
            ],
            Kind::Other(Value::Bool(_)) => ["true", "false"]
                .map(|value| (value.into(), value.into()))
                .into(),
            _ => return None,
        })
    }

    /// The text of the field for the value that the action has now, if any.
    fn current(&self, slot: &Slot) -> Option<String> {
        let node = &self.node;
        let child = |name: &str| node.children.iter().find(|child| child.name == name);
        let value = match &slot.place {
            Place::Argument(index) => node.arguments.get(*index).map(scalar_text),
            Place::Rest(start) => {
                let rest = node.arguments.get(*start..).unwrap_or_default();
                let rest: Vec<_> = rest.iter().map(scalar_text).collect();
                let separator = if matches!(slot.kind, Kind::Bytes) {
                    " "
                } else {
                    "\n"
                };
                (!rest.is_empty()).then(|| rest.join(separator))
            },
            Place::Property(name) => node.properties.get(name).map(scalar_text),
            Place::Child(name) => child(name).map(|child| {
                child
                    .arguments
                    .first()
                    .map_or_else(String::new, scalar_text)
            }),
            Place::OneChild => {
                let options = self.options(slot).unwrap_or_default();
                let mut options = options.into_iter().map(|(_, value)| value);
                options.find(|place| {
                    let mut children = node.children.iter();
                    let child = children.find(|child| is_place(child, place));
                    child.is_some_and(|child| child.arguments.first() != Some(&json!(false)))
                })
            },
        };
        let Some(options) = self.options(slot) else {
            return value;
        };
        // No value is an option of its own if the set has one for it. A flag can also be written
        // with the value that is its default.
        let value = value.unwrap_or_default();
        let value = match (&slot.kind, value.as_str()) {
            (Kind::Flag, "false") | (Kind::Unless, "true") => String::new(),
            _ => value,
        };
        let mut options = options.iter();
        let known = options.find(|(_, option)| option.eq_ignore_ascii_case(&value));
        match known {
            Some((label, _)) => Some(label.clone()),
            None if value.is_empty() => None,
            None => Some(value),
        }
    }

    /// The action with the values that the user typed. Values without a field stay.
    pub fn read(&self, values: &Values) -> Result<Node, Error> {
        let mut node = self.node.clone();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(text) = values.get(&id(index)) else {
                continue;
            };
            let text = self.value(slot, text)?;
            self.set(&mut node, slot, text)?;
        }
        Ok(node)
    }

    /// The stored text for what a field holds. No text is no value.
    fn value(&self, slot: &Slot, text: &str) -> Result<String, Error> {
        let label = &slot.label;
        let value = match self.options(slot) {
            Some(options) => {
                if text == CHOOSE {
                    return Err(message(format!("{label} is required")));
                }
                let mut options = options.into_iter();
                let known = options.find(|(option, _)| option == text);
                return Ok(known.map_or_else(|| text.to_owned(), |(_, value)| value));
            },
            None if matches!(slot.kind, Kind::Text | Kind::Lines) => text,
            None => text.trim(),
        };
        if slot.required && value.trim().is_empty() {
            return Err(message(format!("{label} is required")));
        }
        Ok(value.to_owned())
    }

    fn set(&self, node: &mut Node, slot: &Slot, text: String) -> Result<(), Error> {
        let label = &slot.label;
        if let Place::Rest(start) = slot.place {
            if text == self.current(slot).unwrap_or_default() {
                return Ok(());
            }
            let values: Vec<Value> = match slot.kind {
                Kind::Bytes => {
                    let words = text.split([' ', ',', '\n']).filter(|word| !word.is_empty());
                    let bytes = words.map(|word| {
                        let byte = word.parse::<u8>().map(Value::from);
                        byte.map_err(|_| {
                            message(format!("{label}: {word:?} is not a number from 0 to 255"))
                        })
                    });
                    bytes.collect::<Result<_, _>>()?
                },
                _ => {
                    let lines = text.split('\n').filter(|line| !line.is_empty());
                    lines.map(Value::from).collect()
                },
            };
            node.arguments.truncate(start);
            node.arguments.extend(values);
            return Ok(());
        }
        if let (Place::OneChild, Some(options)) = (&slot.place, self.options(slot)) {
            let unchanged = self.current(slot)
                == options
                    .iter()
                    .find(|(_, value)| *value == text)
                    .map(|(label, _)| label.clone());
            if unchanged {
                return Ok(());
            }
            node.children
                .retain(|child| !options.iter().any(|(_, place)| is_place(child, place)));
            if !text.is_empty() {
                node.children.insert(0, child(&text, json!(true)));
            }
            return Ok(());
        }
        let number = |minimum, maximum| {
            let number = Scalar::Integer { minimum, maximum }.parse(&text);
            number.map_err(|error| message(format!("{label}: {error}")))
        };
        let value = match slot.kind {
            Kind::Number(low, high) => Some(number(Some(low), Some(high))?),
            Kind::Flag => (text == "true").then(|| json!(true)),
            Kind::Unless => (text == "false").then(|| json!(false)),
            Kind::Other(Value::Bool(_)) => Some(json!(text == "true")),
            Kind::Other(Value::Number(_)) => Some(number(None, None)?),
            _ => (!text.is_empty()).then(|| json!(text)),
        };
        match &slot.place {
            Place::Argument(index) => match value {
                // A file can write these words in any case.
                Some(value)
                    if matches!(slot.kind, Kind::Choice(_) | Kind::Mode)
                        && node.arguments.get(*index).is_some_and(|old| {
                            scalar_text(old).eq_ignore_ascii_case(&scalar_text(&value))
                        }) => {},
                Some(value) if *index < node.arguments.len() => node.arguments[*index] = value,
                Some(value) => node.arguments.push(value),
                None => node.arguments.truncate(*index),
            },
            Place::Property(name) => match value {
                Some(value) => drop(node.properties.insert(name.clone(), value)),
                None => drop(node.properties.remove(name)),
            },
            Place::Child(name) => {
                let found = node.children.iter().position(|child| child.name == *name);
                match (found, value) {
                    (Some(index), Some(value)) => node.children[index].arguments = vec![value],
                    (Some(index), None) => {
                        let shown = self.current(slot);
                        let options = self.options(slot).unwrap_or_default();
                        let default = options.first().map(|(label, _)| label.clone());
                        if options.is_empty() || shown != default {
                            node.children.remove(index);
                        }
                    },
                    (None, Some(value)) => node.children.push(child(name, value)),
                    (None, None) => {},
                }
            },
            Place::Rest(_) | Place::OneChild => {},
        }
        Ok(())
    }
}

/// What a required choice shows before the user picks.
pub(super) const CHOOSE: &str = "Choose…";

/// Whether the child puts the pane at this place. A modal plugin is over the tab too.
fn is_place(child: &Node, place: &str) -> bool {
    child.name == place || place == "overlay" && child.name == "modal"
}

fn id(index: usize) -> String {
    format!("value:{index}")
}

fn child(name: &str, value: Value) -> Node {
    Node {
        name: name.into(),
        arguments: vec![value],
        properties: BTreeMap::new(),
        children: vec![],
    }
}

/// A new action without values.
pub(super) fn bare(name: &str) -> Node {
    Node {
        name: name.into(),
        arguments: vec![],
        properties: BTreeMap::new(),
        children: vec![],
    }
}
