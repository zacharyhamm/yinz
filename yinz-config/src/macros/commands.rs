//! The command palette's own actions as commands with arguments.
//!
//! [`COMMANDS`] is the one list of them. The palette takes the names of its rows from it, and a
//! macro step that starts with a lowercase letter names one of its entries. [`PaletteCommand`] is
//! such a step with its arguments read.
use serde_json::Value;
use std::collections::BTreeMap;
use yinz_types::configuration::Node;
use yinz_types::geometry::Direction;

/// What the values that follow a command's name mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Positional {
    /// The command takes none.
    None,
    /// One value for the first argument.
    First,
    /// A program and its arguments, to run in the pane.
    Program,
}

#[derive(Debug)]
pub struct CommandSpec {
    pub id: &'static str,
    /// The palette row. An ellipsis says that the row opens a page.
    pub label: &'static str,
    /// Other words that find the row.
    pub aliases: &'static [&'static str],
    pub positional: Positional,
    /// Names of the arguments, which are all optional unless the command says otherwise.
    pub args: &'static [&'static str],
}

const fn spec(
    id: &'static str,
    label: &'static str,
    aliases: &'static [&'static str],
    positional: Positional,
    args: &'static [&'static str],
) -> CommandSpec {
    CommandSpec {
        id,
        label,
        aliases,
        positional,
        args,
    }
}

use Positional::{First, None as Nothing, Program};

/// Every command, in the order that the palette lists them.
#[rustfmt::skip]
pub const COMMANDS: &[CommandSpec] = &[
    spec("new-pane", "New pane", &["create terminal"], Program, &["placement", "name", "cwd"]),
    spec("new-tab", "New tab", &["create tab"], First, &["name", "cwd"]),
    spec("switch-project", "Switch current project…", &["project context"], First, &["name"]),
    spec("create-project", "Create new project…", &["new init git repository folder"], Nothing, &[]),
    spec("adopt-project", "Adopt existing project…", &["remember project add existing folder directory repository"], Nothing, &[]),
    spec("agents", "Agents…", &["find live agents"], Nothing, &[]),
    spec("archived-agents", "Archived agents…", &["history resume"], Nothing, &[]),
    spec("resume-past-agent", "Resume past agent…", &["resume agent", "search agent history", "continue conversation"], Nothing, &[]),
    spec("resume-agent-by-worktree", "Resume agent by worktree…", &["resume past agent by directory", "checkout folder"], Nothing, &[]),
    spec("agent-filters", "Agent filters…", &["filter agents"], Nothing, &[]),
    spec("floating", "New floating pane", &["create floating terminal"], Program, &["name", "cwd"]),
    spec("split-right", "Split right", &["vertical split"], Program, &["name", "cwd"]),
    spec("split-down", "Split down", &["horizontal split"], Program, &["name", "cwd"]),
    spec("rename-pane", "Rename pane…", &[], First, &["name"]),
    spec("rename-tab", "Rename tab…", &[], First, &["name"]),
    spec("close-pane", "Close pane…", &[], Nothing, &[]),
    spec("close-tab", "Close tab…", &[], Nothing, &[]),
    spec("new-tab-group", "New tab group", &["create group workspace"], Nothing, &[]),
    spec("switch-tab-group", "Switch tab group…", &["workspace"], First, &["name"]),
    spec("rename-tab-group", "Rename tab group…", &[], First, &["name"]),
    spec("close-tab-group", "Close tab group…", &[], Nothing, &[]),
    spec("fullscreen", "Fullscreen/restore pane", &[], Nothing, &[]),
    spec("float", "Float/embed pane", &[], Nothing, &[]),
    spec("floating-visible", "Show/hide floating panes", &[], Nothing, &[]),
    spec("move-pane-new", "Move pane to new tab", &[], Nothing, &[]),
    spec("move-pane-previous", "Move pane to previous tab", &[], Nothing, &[]),
    spec("move-pane-next", "Move pane to next tab", &[], Nothing, &[]),
    spec("move-tab-left", "Move tab left", &[], Nothing, &[]),
    spec("move-tab-right", "Move tab right", &[], Nothing, &[]),
    spec("detach", "Detach", &[], Nothing, &[]),
    spec("spawn-agent", "Spawn agent", &[], First, &["kind", "in"]),
    spec("duplicate-agent", "Duplicate focused agent", &["duplicate agent"], Nothing, &[]),
    spec("fork-agent", "Fork focused agent…", &["fork agent"], Nothing, &[]),
    spec("change-theme", "Change theme…", &["colors appearance"], First, &["name", "save"]),
    spec("warp-tab", "Warp tab…", &[], Nothing, &[]),
    spec("warp-pane", "Warp pane…", &[], Nothing, &[]),
    spec("create-macro", "Create macro…", &["new shortcut custom command"], Nothing, &[]),
    spec("edit-macro", "Edit macro…", &["change rename delete macro"], Nothing, &[]),
    spec("plugin-action", "Plugin action", &[], Nothing, &["provider", "action"]),
];

pub fn spec_of(id: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.id == id)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// Floating over floating panes, and otherwise wherever a tiled pane fits best.
    #[default]
    Automatic,
    Tiled,
    Right,
    Down,
    Floating,
}

impl Placement {
    const NAMES: [(&'static str, Self); 5] = [
        ("automatic", Self::Automatic),
        ("tiled", Self::Tiled),
        ("right", Self::Right),
        ("down", Self::Down),
        ("floating", Self::Floating),
    ];
}

/// Where `spawn-agent` starts the agent, with the end of the palette row that does it.
const AGENT_PLACES: [&str; 5] = [
    "directory",
    "project",
    "worktree",
    "new-tab",
    "new-tab-group",
];

/// One palette action, ready to run on the focused pane and tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    NewPane {
        placement: Placement,
        name: Option<String>,
        cwd: Option<String>,
        program: Vec<String>,
    },
    NewTab {
        name: Option<String>,
        cwd: Option<String>,
    },
    RenamePane(String),
    RenameTab(String),
    RenameTabGroup(String),
    ClosePane,
    CloseTab,
    CloseTabGroup,
    NewTabGroup,
    SwitchTabGroup(String),
    SwitchProject(String),
    ToggleFullscreen,
    ToggleFloating,
    ToggleFloatingVisible,
    /// To a tab of its own, or to the tab on a side.
    MovePane(Option<Direction>),
    MoveTab(Direction),
    Detach,
    ChangeTheme {
        name: String,
        save: bool,
    },
    /// Open the palette and choose the row with this ID.
    Open(String),
    /// Open the palette at an action that a plugin provides.
    PluginAction {
        provider: String,
        action: String,
    },
}

impl PaletteCommand {
    /// Whether the command leaves the palette open for the user, so nothing can follow it.
    pub fn opens_palette(&self) -> bool {
        matches!(self, Self::Open(_) | Self::PluginAction { .. })
    }

    /// Read a macro step whose placeholders are filled in.
    pub fn from_node(node: &Node) -> Result<Self, String> {
        let spec = spec_of(&node.name).ok_or_else(|| unknown_command(&node.name))?;
        let mut args = Args::read(spec, node)?;
        let open = |id: &str| Self::Open(id.to_owned());
        // A command without the value that it needs asks for it on its palette page.
        let named = |args: &mut Args, command: fn(String) -> Self| {
            args.text("name").map_or_else(|| open(spec.id), command)
        };
        let command = match spec.id {
            "new-pane" => Self::NewPane {
                placement: args.choice("placement", &Placement::NAMES)?,
                name: args.text("name"),
                cwd: args.text("cwd"),
                program: args.program,
            },
            "floating" | "split-right" | "split-down" => Self::NewPane {
                placement: match spec.id {
                    "floating" => Placement::Floating,
                    "split-right" => Placement::Right,
                    _ => Placement::Down,
                },
                name: args.text("name"),
                cwd: args.text("cwd"),
                program: args.program,
            },
            "new-tab" => Self::NewTab {
                name: args.text("name"),
                cwd: args.text("cwd"),
            },
            "switch-project" => named(&mut args, Self::SwitchProject),
            "rename-pane" => named(&mut args, Self::RenamePane),
            "rename-tab" => named(&mut args, Self::RenameTab),
            "rename-tab-group" => named(&mut args, Self::RenameTabGroup),
            "switch-tab-group" => named(&mut args, Self::SwitchTabGroup),
            "close-pane" => Self::ClosePane,
            "close-tab" => Self::CloseTab,
            "close-tab-group" => Self::CloseTabGroup,
            "new-tab-group" => Self::NewTabGroup,
            "fullscreen" => Self::ToggleFullscreen,
            "float" => Self::ToggleFloating,
            "floating-visible" => Self::ToggleFloatingVisible,
            "move-pane-new" => Self::MovePane(None),
            "move-pane-previous" => Self::MovePane(Some(Direction::Left)),
            "move-pane-next" => Self::MovePane(Some(Direction::Right)),
            "move-tab-left" => Self::MoveTab(Direction::Left),
            "move-tab-right" => Self::MoveTab(Direction::Right),
            "detach" => Self::Detach,
            "change-theme" => {
                let save = args.choice("save", &[("false", false), ("true", true)])?;
                match args.text("name") {
                    Some(name) => Self::ChangeTheme { name, save },
                    None if save => return Err("change-theme needs a name to save".into()),
                    None => open(spec.id),
                }
            },
            "spawn-agent" => {
                let kind = args.required("kind")?;
                let places = AGENT_PLACES.map(|place| (place, place));
                let place = match args.text("in") {
                    Some(place) => one_of(spec.id, "in", &place, &places)?,
                    None => AGENT_PLACES[0],
                };
                Self::Open(agent_entry(&kind, place))
            },
            "duplicate-agent" => open("agent:duplicate"),
            "fork-agent" => open("agent:fork"),
            "plugin-action" => Self::PluginAction {
                provider: args.required("provider")?,
                action: args.required("action")?,
            },
            _ => open(spec.id),
        };
        Ok(command)
    }
}

/// The ID of the palette row that starts an agent of this kind.
pub fn agent_entry(kind: &str, place: &str) -> String {
    format!("agent:{kind}:{place}")
}

fn unknown_command(name: &str) -> String {
    let closest = COMMANDS
        .iter()
        .map(|spec| (strsim::osa_distance(name, spec.id), spec.id))
        .min()
        .filter(|(distance, _)| *distance <= 3);
    match closest {
        Some((_, id)) => format!("Unknown command {name:?}. Did you mean {id:?}?"),
        None => format!("Unknown command {name:?}"),
    }
}

fn one_of<T: Copy>(
    command: &str,
    arg: &str,
    value: &str,
    choices: &[(&str, T)],
) -> Result<T, String> {
    let found = choices.iter().find(|(name, _)| *name == value);
    found.map(|(_, choice)| *choice).ok_or_else(|| {
        let names: Vec<_> = choices.iter().map(|(name, _)| *name).collect();
        format!(
            "{command} {arg} must be one of {}, not {value:?}",
            names.join(", ")
        )
    })
}

/// The arguments of one step. An empty value counts as absent, so an optional macro argument can
/// be left blank.
struct Args {
    command: &'static str,
    values: BTreeMap<&'static str, String>,
    program: Vec<String>,
}

impl Args {
    fn read(spec: &'static CommandSpec, node: &Node) -> Result<Self, String> {
        let text = |value: &Value| match value {
            Value::String(value) => Ok(value.clone()),
            Value::Bool(value) => Ok(value.to_string()),
            Value::Number(value) => Ok(value.to_string()),
            _ => Err(format!("{} takes text values", spec.id)),
        };
        if !node.children.is_empty() {
            return Err(format!(
                "{} takes its arguments on one line, such as {} {}=\"…\"",
                spec.id,
                spec.id,
                spec.args.first().unwrap_or(&"name")
            ));
        }
        let mut args = Self {
            command: spec.id,
            values: BTreeMap::new(),
            program: vec![],
        };
        for (name, value) in &node.properties {
            let Some(name) = spec.args.iter().find(|arg| *arg == name) else {
                return Err(if spec.args.is_empty() {
                    format!("{} takes no arguments", spec.id)
                } else {
                    format!(
                        "{} has no argument {name:?}. It takes {}",
                        spec.id,
                        spec.args.join(", ")
                    )
                });
            };
            args.values.insert(name, text(value)?);
        }
        let positional = node
            .arguments
            .iter()
            .map(text)
            .collect::<Result<Vec<_>, _>>()?;
        match (spec.positional, positional.as_slice()) {
            (_, []) => {},
            (Positional::Program, [program, ..]) => {
                if program.trim().is_empty() {
                    return Err(format!("{} needs a program to run", spec.id));
                }
                args.program = positional;
            },
            (Positional::First, [value]) => {
                let first = spec.args[0];
                if args.values.insert(first, value.clone()).is_some() {
                    return Err(format!("{} has two values for {first}", spec.id));
                }
            },
            (Positional::First, _) => {
                return Err(format!("{} takes one value without a name", spec.id));
            },
            (Positional::None, _) => {
                return Err(format!("{} takes no value without a name", spec.id));
            },
        }
        args.values.retain(|_, value| !value.is_empty());
        Ok(args)
    }

    fn text(&mut self, name: &str) -> Option<String> {
        self.values.remove(name)
    }

    fn required(&mut self, name: &str) -> Result<String, String> {
        self.text(name)
            .ok_or_else(|| format!("{} needs {name}", self.command))
    }

    /// The first choice is the default.
    fn choice<T: Copy>(&mut self, name: &str, choices: &[(&str, T)]) -> Result<T, String> {
        match self.text(name) {
            Some(value) => one_of(self.command, name, &value, choices),
            None => Ok(choices[0].1),
        }
    }
}
