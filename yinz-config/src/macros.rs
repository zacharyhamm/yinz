//! Command palette actions that users write themselves.
//!
//! ```kdl
//! macros {
//!     "Review branch" {
//!         description "Check out a branch beside its log"
//!         arg "branch" default="main"
//!         new-tab name="{branch}"
//!         WriteChars "git switch {branch}\n"
//!         split-right "git" "log" "{branch}"
//!     }
//! }
//! ```
//!
//! A step is a [palette command](commands) or an action that a key can run. Steps are kept as
//! they were written and read again for each run, because an argument can stand anywhere in one.
use crate::config::ConfigError;
use crate::editor;
use ::kdl::{KdlDocument, KdlNode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use yinz_types::configuration::{Node, Patch};
use yinz_types::input::actions::Action;
use yinz_types::input::options::Options;

#[path = "macros/commands.rs"]
pub mod commands;
use commands::PaletteCommand;

/// The configuration section, and the root of the paths that edit it.
pub const SECTION: &str = "macros";

/// Macros by name, which is also the label of the palette row.
pub type Macros = BTreeMap<String, Macro>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Macro {
    pub description: String,
    pub aliases: Vec<String>,
    pub args: Vec<MacroArg>,
    pub steps: Vec<Node>,
}

/// A value to fill in. `{name}` stands for it in every text of a step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MacroArg {
    pub name: String,
    pub label: Option<String>,
    pub default: Option<String>,
    /// The only values to accept, if there are any.
    pub choices: Vec<String>,
    pub number: bool,
}

impl MacroArg {
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }

    fn check(&self, value: &str) -> Result<(), String> {
        if !self.choices.is_empty() && !self.choices.iter().any(|choice| choice == value) {
            return Err(format!(
                "{} must be one of {}",
                self.label(),
                self.choices.join(", ")
            ));
        }
        if self.number && value.parse::<i64>().is_err() {
            return Err(format!("{} must be a whole number", self.label()));
        }
        if self.default.is_none() && value.is_empty() {
            return Err(format!("{} needs a value", self.label()));
        }
        Ok(())
    }

    /// A value that a step can be checked with before anyone fills it in.
    fn sample(&self) -> Option<String> {
        let number = self.number.then(|| "1".to_owned());
        let default = self.default.clone().filter(|value| !value.is_empty());
        default.or_else(|| self.choices.first().cloned()).or(number)
    }
}

/// A step that is ready to run.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Palette(PaletteCommand),
    Action(Box<Action>),
}

impl Step {
    /// Whether the step leaves the palette open for the user, so nothing can follow it.
    pub fn opens_palette(&self) -> bool {
        match self {
            Self::Palette(command) => command.opens_palette(),
            Self::Action(action) => matches!(
                **action,
                Action::ToggleCommandPalette | Action::OpenAgents | Action::OpenSessions
            ),
        }
    }
}

impl Macro {
    /// Whether `values` leaves something for the user to fill in.
    pub fn asks(&self, values: &BTreeMap<String, String>) -> bool {
        self.args.iter().any(|arg| !values.contains_key(&arg.name))
    }

    /// Check values that may not be all that the macro takes.
    pub fn check_values(&self, values: &BTreeMap<String, String>) -> Result<(), String> {
        values.iter().try_for_each(|(name, value)| {
            let arg = self.args.iter().find(|arg| arg.name == *name);
            arg.ok_or_else(|| format!("There is no argument {name:?}"))?
                .check(value)
        })
    }

    /// The steps with `values` and the defaults of the other arguments filled in. Every step is
    /// read before the first one runs, so a mistake in the last does not leave half of them done.
    pub fn instantiate(
        &self,
        values: &BTreeMap<String, String>,
        options: &Options,
    ) -> Result<Vec<Step>, String> {
        self.check_values(values)?;
        let mut filled = BTreeMap::new();
        for arg in &self.args {
            let value = values
                .get(&arg.name)
                .or(arg.default.as_ref())
                .ok_or_else(|| format!("{} needs a value", arg.label()))?;
            arg.check(value)?;
            filled.insert(arg.name.as_str(), (value.clone(), arg.number));
        }
        let steps = self
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                read_step(&fill(step, &filled), options)
                    .map_err(|error| format!("Step {}: {error}", index + 1))
            })
            .collect::<Result<Vec<_>, _>>()?;
        check_order(steps.iter().map(Some)).map_err(|(_, error)| error)?;
        Ok(steps)
    }

    /// Check what can be known before the arguments are. `Err` also says which step is wrong.
    fn check(&self, options: &Options) -> Result<(), (usize, String)> {
        let samples: BTreeMap<_, _> = self
            .args
            .iter()
            .filter_map(|arg| Some((arg.name.as_str(), (arg.sample()?, arg.number))))
            .collect();
        let mut read = vec![];
        for (index, step) in self.steps.iter().enumerate() {
            let fail = |error| (index, error);
            check_name(&step.name).map_err(fail)?;
            let used = placeholders(step);
            if let Some(name) = used
                .whole
                .iter()
                .find(|name| !self.args.iter().any(|arg| arg.name == **name))
            {
                return Err(fail(format!(
                    "{{{name}}} has no argument. Add arg \"{name}\" to the macro"
                )));
            }
            let known = used
                .all
                .iter()
                .filter(|name| self.args.iter().any(|arg| arg.name == **name))
                .all(|name| samples.contains_key(name.as_str()));
            // A layout that does not load must not take the rest of the configuration with it.
            let reads_files = READS_FILES.contains(&step.name.as_str());
            read.push(if known && !reads_files {
                Some(read_step(&fill(step, &samples), options).map_err(fail)?)
            } else {
                None
            });
        }
        check_order(read.iter().map(Option::as_ref))
    }

    /// The macro as configuration, under the name that it is stored by.
    pub fn to_node(&self, name: &str) -> Node {
        let mut children = vec![];
        if !self.description.is_empty() {
            children.push(line("description", [self.description.clone()]));
        }
        children.extend(self.body());
        Node {
            children,
            ..line(name, [])
        }
    }

    fn body(&self) -> Vec<Node> {
        let mut body = vec![];
        if !self.aliases.is_empty() {
            body.push(line("aliases", self.aliases.clone()));
        }
        body.extend(self.args.iter().map(|arg| {
            let mut node = line("arg", [arg.name.clone()]);
            let mut set = |key: &str, value: Value| node.properties.insert(key.into(), value);
            if let Some(label) = &arg.label {
                set("label", label.clone().into());
            }
            if let Some(default) = &arg.default {
                set("default", default.clone().into());
            }
            if arg.number {
                set("type", "number".into());
            }
            if !arg.choices.is_empty() {
                node.children = vec![line("choices", arg.choices.clone())];
            }
            node
        }));
        body.extend(self.steps.iter().cloned());
        body
    }

    /// Everything but the description as KDL lines, for an editor that shows that one apart.
    pub fn body_text(&self) -> Result<String, String> {
        let mut document = KdlDocument::new();
        for node in self.body() {
            document.nodes_mut().push(editor::to_kdl(&node, &[])?);
        }
        Ok(document.to_string().trim_end().to_owned())
    }

    /// Read what [`Self::body_text`] wrote and a user may have changed.
    pub fn from_text(description: &str, body: &str, options: &Options) -> Result<Self, String> {
        let at_line = |offset: usize, error: String| {
            let before = body.bytes().take(offset);
            let line = before.filter(|byte| *byte == b'\n').count() + 1;
            format!("Line {line}: {error}")
        };
        let document: KdlDocument = body.parse().map_err(|error: ::kdl::KdlError| {
            let reason = match &error.help {
                Some(help) => (*help).to_owned(),
                None => error.to_string(),
            };
            // The parser stops at the end if a quote is never closed. The command that is wrong
            // starts where the text before it still reads.
            let starts = body.match_indices('\n').map(|(end, _)| end + 1);
            let reads = |end: &usize| body[..*end].parse::<KdlDocument>().is_ok();
            let start = starts.rev().find(reads).unwrap_or(0);
            at_line(start, format!("The commands are not valid KDL: {reason}"))
        })?;
        let nodes = document.nodes();
        let mut read = Self::from_nodes(nodes, options)
            .map_err(|(index, error)| at_line(nodes[index].span().offset(), error))?
            .ok_or("Add at least one command")?;
        if !description.trim().is_empty() {
            read.description = one_line(description)?;
        }
        Ok(read)
    }

    /// `Ok(None)` if there is no step. `Err` carries the index of the line that it is about.
    fn from_nodes(nodes: &[KdlNode], options: &Options) -> Result<Option<Self>, (usize, String)> {
        let mut read = Self::default();
        let mut step_lines = vec![];
        for (index, node) in nodes.iter().enumerate() {
            let fail = |error| (index, error);
            let line = editor::from_kdl(node);
            match line.name.as_str() {
                "description" => {
                    let [text] = texts(&line).map_err(fail)?.try_into().map_err(|_| {
                        fail("description takes one text, such as description \"…\"".to_owned())
                    })?;
                    read.description = one_line(&text).map_err(fail)?;
                },
                "aliases" => read.aliases.extend(texts(&line).map_err(fail)?),
                "arg" => {
                    let arg = read_arg(&line).map_err(fail)?;
                    if read.args.iter().any(|other| other.name == arg.name) {
                        return Err(fail(format!("arg {:?} is there twice", arg.name)));
                    }
                    read.args.push(arg);
                },
                _ => {
                    step_lines.push(index);
                    read.steps.push(line);
                },
            }
        }
        if read.steps.is_empty() {
            return Ok(None);
        }
        read.check(options)
            .map_err(|(step, error)| (step_lines[step], error))?;
        Ok(Some(read))
    }
}

/// Actions that can name a layout file.
const READS_FILES: [&str; 3] = ["NewTab", "OverrideLayout", "SwitchSession"];

fn line(name: &str, arguments: impl IntoIterator<Item = String>) -> Node {
    Node {
        name: name.to_owned(),
        arguments: arguments.into_iter().map(Value::String).collect(),
        properties: BTreeMap::new(),
        children: vec![],
    }
}

fn one_line(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.chars().any(char::is_control) {
        return Err("Names and descriptions take one line of text".into());
    }
    Ok(text.to_owned())
}

/// The name of a macro as it is stored.
pub fn checked_name(name: &str) -> Result<String, String> {
    match one_line(name)? {
        name if name.is_empty() => Err("Enter a name".into()),
        name => Ok(name),
    }
}

fn texts(line: &Node) -> Result<Vec<String>, String> {
    if !line.properties.is_empty() || !line.children.is_empty() || line.arguments.is_empty() {
        return Err(format!("{} takes only texts", line.name));
    }
    line.arguments
        .iter()
        .map(|value| {
            let text = value
                .as_str()
                .ok_or_else(|| format!("{} takes only texts", line.name))?;
            one_line(text)
        })
        .collect()
}

fn is_arg_name(name: &str) -> bool {
    // KDL reads these three as values where a name stands without quotes.
    !matches!(name, "true" | "false" | "null")
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn read_arg(line: &Node) -> Result<MacroArg, String> {
    let [Value::String(name)] = line.arguments.as_slice() else {
        return Err("arg takes one name, such as arg \"branch\"".into());
    };
    if !is_arg_name(name) {
        return Err(format!(
            "arg {name:?} must start with a letter and use only letters, digits, - and _"
        ));
    }
    let mut arg = MacroArg {
        name: name.clone(),
        ..Default::default()
    };
    for (key, value) in &line.properties {
        match (key.as_str(), value) {
            ("label", Value::String(label)) => {
                yinz_types::command_palette::label(label)?;
                arg.label = Some(label.clone());
            },
            ("default", Value::String(default)) => arg.default = Some(default.clone()),
            ("default", Value::Number(default)) => arg.default = Some(default.to_string()),
            ("type", Value::String(kind)) if kind == "number" => arg.number = true,
            ("type", Value::String(kind)) if kind == "text" => {},
            ("type", _) => return Err(format!("arg {name:?} type must be text or number")),
            ("label" | "default", _) => {
                return Err(format!("arg {name:?} {key} must be a text"));
            },
            _ => {
                return Err(format!(
                    "arg {name:?} has no property {key:?}. It takes label, default and type"
                ));
            },
        }
    }
    for child in &line.children {
        if child.name != "choices" {
            return Err(format!("arg {name:?} takes only choices in its block"));
        }
        arg.choices.extend(texts(child)?);
    }
    if let Some(default) = &arg.default {
        arg.check(default)
            .map_err(|error| format!("The default of arg {name:?} does not fit: {error}"))?;
    }
    Ok(arg)
}

/// Palette commands start with a lowercase letter and actions with an uppercase one.
fn is_palette_command(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_uppercase())
}

fn check_name(name: &str) -> Result<(), String> {
    if name == "RunMacro" {
        return Err("A macro cannot run another macro".into());
    }
    if is_palette_command(name) {
        // Reading a command without arguments names the closest one if there is no such command.
        if commands::spec_of(name).is_none() {
            PaletteCommand::from_node(&line(name, []))?;
        }
        Ok(())
    } else if editor::ACTION_NAMES.contains(&name) {
        Ok(())
    } else {
        Err(format!("Unknown action {name:?}"))
    }
}

fn read_step(step: &Node, options: &Options) -> Result<Step, String> {
    check_name(&step.name)?;
    if is_palette_command(&step.name) {
        return PaletteCommand::from_node(step).map(Step::Palette);
    }
    let node = editor::to_kdl(step, &[])?;
    crate::kdl::action::from_kdl((&node, options))
        .map(|action| Step::Action(Box::new(action)))
        .map_err(|error| format!("{}: {}", step.name, editor::validation_error(error)))
}

/// Nothing can follow a step that waits for the user in the palette. `Err` also says which step
/// does.
fn check_order<'a>(
    steps: impl ExactSizeIterator<Item = Option<&'a Step>>,
) -> Result<(), (usize, String)> {
    let last = steps.len().saturating_sub(1);
    let opens = |step: Option<&Step>| step.is_some_and(Step::opens_palette);
    match steps.take(last).position(opens) {
        Some(index) => Err((
            index,
            "A command that opens a palette page must be the last one. Give it a name to run it at once, if it takes one"
                .into(),
        )),
        None => Ok(()),
    }
}

#[derive(Default)]
struct Placeholders {
    all: HashSet<String>,
    /// Those that are a value by themselves. Braces within a longer text can mean anything.
    whole: HashSet<String>,
}

fn placeholders(step: &Node) -> Placeholders {
    fn collect(node: &Node, found: &mut Placeholders) {
        for text in node
            .arguments
            .iter()
            .chain(node.properties.values())
            .filter_map(Value::as_str)
        {
            let parts: Vec<_> = split(text).collect();
            if let [Part::Name(name)] = parts.as_slice() {
                found.whole.insert((*name).to_owned());
            }
            found.all.extend(parts.iter().filter_map(|part| match part {
                Part::Name(name) => Some((*name).to_owned()),
                Part::Text(_) => None,
            }));
        }
        for child in &node.children {
            collect(child, found);
        }
    }
    let mut found = Placeholders::default();
    collect(step, &mut found);
    found
}

enum Part<'a> {
    Text(&'a str),
    /// What stands between braces, if it could name an argument.
    Name(&'a str),
}

fn split(mut text: &str) -> impl Iterator<Item = Part<'_>> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        if let Some(name) = text
            .strip_prefix('{')
            .and_then(|rest| rest.split_once('}'))
            .map(|(name, _)| name)
            .filter(|name| is_arg_name(name))
        {
            text = &text[name.len() + 2..];
            return Some(Part::Name(name));
        }
        // A brace that opens no name is text, and the next one may still open one.
        let end = text
            .char_indices()
            .skip(1)
            .find(|(_, c)| *c == '{')
            .map_or(text.len(), |(index, _)| index);
        let (part, rest) = text.split_at(end);
        text = rest;
        Some(Part::Text(part))
    })
}

/// A value of a step: its position, or the name of its property or line.
#[derive(Clone, Copy)]
enum Place<'a> {
    Argument(usize),
    Named(&'a str),
}

/// Whether an action reads a whole number here. It reads every other value as text, and refuses
/// or ignores a number there.
fn takes_number(action: &str, place: Place<'_>) -> bool {
    match place {
        Place::Argument(index) => match action {
            "Write" | "PaneNameInput" | "TabNameInput" | "SearchInput" => true,
            "GoToTab" | "GoToTabInGroup" | "SwitchTabGroup" | "CloseTabGroup"
            | "RenameTabGroup" | "ShowFloatingPanes" | "HideFloatingPanes" | "MessagePluginId" => {
                index == 0
            },
            _ => false,
        },
        Place::Named(name) => {
            action == "SwitchSession" && matches!(name, "tab_position" | "pane_id")
        },
    }
}

/// `values` holds the text of each argument and whether it is a number. Braces around any other
/// name stay, and so do braces that come from a value.
fn fill(step: &Node, values: &BTreeMap<&str, (String, bool)>) -> Node {
    fill_node(step, values, &|place| takes_number(&step.name, place))
}

fn fill_node(
    node: &Node,
    values: &BTreeMap<&str, (String, bool)>,
    takes_number: &dyn Fn(Place<'_>) -> bool,
) -> Node {
    let value = |value: &Value, place: Place<'_>| {
        let Value::String(text) = value else {
            return value.clone();
        };
        let parts: Vec<_> = split(text).collect();
        if let [Part::Name(name)] = parts.as_slice()
            && let Some((number, true)) = values.get(name)
            && takes_number(place)
            && let Ok(number) = number.parse::<i64>()
        {
            return number.into();
        }
        let mut filled = String::new();
        for part in parts {
            match part {
                Part::Text(text) => filled.push_str(text),
                Part::Name(name) => match values.get(name) {
                    Some((value, _)) => filled.push_str(value),
                    None => {
                        filled.push('{');
                        filled.push_str(name);
                        filled.push('}');
                    },
                },
            }
        }
        Value::String(filled)
    };
    Node {
        name: node.name.clone(),
        arguments: node
            .arguments
            .iter()
            .enumerate()
            .map(|(index, v)| value(v, Place::Argument(index)))
            .collect(),
        properties: node
            .properties
            .iter()
            .map(|(key, v)| (key.clone(), value(v, Place::Named(key))))
            .collect(),
        children: node
            .children
            .iter()
            .map(|child| {
                // A line in the block of an action is another way to write a property.
                fill_node(child, values, &|_| takes_number(Place::Named(&child.name)))
            })
            .collect(),
    }
}

/// Read the `macros` block. A later file replaces a macro of the same name.
pub(crate) fn from_kdl(block: &KdlNode, options: &Options) -> Result<Macros, ConfigError> {
    let at = |node: &KdlNode, error: String| {
        ConfigError::new_kdl_error(error, node.span().offset(), node.span().len())
    };
    if !block.entries().is_empty() {
        return Err(at(block, "macros accepts only a block of macros".into()));
    }
    let mut macros = Macros::new();
    for node in block.children().into_iter().flat_map(|c| c.nodes()) {
        let name = checked_name(node.name().value()).map_err(|error| at(node, error))?;
        if !node.entries().is_empty() {
            return Err(at(
                node,
                format!(
                    "Put the description, arguments and commands of macro {name:?} in its block"
                ),
            ));
        }
        let lines = node.children().map(|c| c.nodes()).unwrap_or_default();
        let read = Macro::from_nodes(lines, options)
            .map_err(|(index, error)| at(&lines[index], format!("macro {name:?}: {error}")))?
            .ok_or_else(|| at(node, format!("macro {name:?} has no commands")))?;
        if macros.insert(name.clone(), read).is_some() {
            return Err(at(node, format!("macro {name:?} is there twice")));
        }
    }
    Ok(macros)
}

pub(crate) fn to_kdl(macros: &Macros) -> Result<Option<KdlNode>, String> {
    if macros.is_empty() {
        return Ok(None);
    }
    let node = Node {
        children: macros.iter().map(|(name, it)| it.to_node(name)).collect(),
        ..line(SECTION, [])
    };
    editor::to_kdl(&node, &[]).map(Some)
}

/// A configuration fragment that stores `definition` under `name`, or that only removes the macro
/// `replaces`. It is saved to `config.d/yinz-managed.kdl`, so it also changes macros of the files
/// that are read before that one. A file that is read later still wins.
pub fn edit_fragment(
    replaces: Option<&str>,
    definition: Option<(&str, &Macro)>,
) -> Result<String, String> {
    let patch = |name: &str, node| Patch {
        reset: false,
        path: vec![SECTION.to_owned(), name.to_owned()],
        node,
    };
    let removed = replaces
        .filter(|old| definition.is_none_or(|(name, _)| name != *old))
        .map(|old| patch(old, None));
    let stored = definition.map(|(name, it)| patch(name, Some(it.to_node(name))));
    let patches: Vec<_> = removed.into_iter().chain(stored).collect();
    editor::patches_to_kdl(&patches).map(|node| node.to_string())
}

/// The macros that a configuration fragment defines, changes or removes.
#[derive(Debug, Default)]
pub struct EditedMacros {
    /// Whether an edit replaces the whole section.
    all: bool,
    names: BTreeSet<String>,
}

impl EditedMacros {
    pub fn read(fragment: &str) -> Result<Self, String> {
        let document: KdlDocument = fragment
            .parse()
            .map_err(|error: ::kdl::KdlError| error.to_string())?;
        let mut edited = Self::default();
        let blocks = document
            .nodes()
            .iter()
            .filter(|node| node.name().value() == SECTION);
        for node in blocks.flat_map(|block| block.children().into_iter().flat_map(|c| c.nodes())) {
            edited.add(node.name().value());
        }
        let patches = document
            .get(editor::EDITS_BLOCK)
            .map(editor::patches_from_kdl)
            .transpose()
            .map_err(|error| error.to_string())?;
        for patch in patches.into_iter().flatten() {
            match patch.path.as_slice() {
                [section] if section == SECTION => edited.all = true,
                [section, name, ..] if section == SECTION => edited.add(name),
                _ => {},
            }
        }
        Ok(edited)
    }

    fn add(&mut self, name: &str) {
        let name = checked_name(name).unwrap_or_else(|_| name.to_owned());
        self.names.insert(name);
    }

    /// Give the edited macros in `live` the value that they have in `saved`, or remove them if
    /// they are not there.
    pub fn take_from(&self, saved: &Macros, live: &mut Macros) {
        if self.all {
            live.clone_from(saved);
            return;
        }
        for name in &self.names {
            match saved.get(name) {
                Some(it) => live.insert(name.clone(), it.clone()),
                None => live.remove(name),
            };
        }
    }
}

#[cfg(test)]
#[path = "macros/unit/macros.rs"]
mod tests;
