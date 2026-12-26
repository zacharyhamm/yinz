//! Plugin runners: programs that run the plugins which ask for them by name.

use super::{
    actions::bare,
    format::{can_show, plain, scalar_text},
    input, message,
    plugins::read_name,
    root_id,
    search::Searched,
    section::{put, Changed, Opened, Site},
    show,
    table::{self, Row},
    typed,
    variables::wrong_name,
    write::Question,
};
use crate::configuration_drafts::{key, Draft, DraftNode};
use serde_json::{json, Value};
use yinz_plugin_sdk::{
    palette::{self, Response, Values},
    types::configuration::Node,
    Error, Host,
};

/// Names that a manifest uses for the runners in Yinz itself.
const RESERVED: [&str; 4] = ["steel", "exec", "bind", "unbind"];

pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[("Runner", Some(24), 1), ("Program and arguments", None, 2)],
        move |host| {
            let site = &opened;
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            let add = site.clone();
            let help = "Name a program that can run plugins.";
            rows.push(Row::top(
                "add",
                "Add plugin runner…",
                help,
                move |host, request| form(&add.open(host, request.scope().view)?, None),
            ));
            for entry in opened.entries() {
                let node = entry.node();
                let command = command(&node.arguments);
                let (site, name) = (site.clone(), key(&node));
                rows.push(Row::entry(
                    &format!("runner:{}", node.name),
                    &[&node.name, &command],
                    Searched::new(&node.name, &[], &[&command], ""),
                    move |host, request| {
                        let opened = site.open(host, request.scope().view)?;
                        let entry = opened.entry(&name);
                        let gone = || message("The plugin runner is no longer there");
                        form(&opened, Some(entry.ok_or_else(gone)?))
                    },
                ));
            }
            Ok(rows)
        },
    )
}

/// The command with quotes where a part has spaces, so that each part is clear.
fn command(arguments: &[Value]) -> String {
    let parts = arguments.iter().map(|part| {
        let part = scalar_text(part);
        if part.is_empty() || part.contains(char::is_whitespace) {
            json!(part).to_string()
        } else {
            part
        }
    });
    parts.collect::<Vec<_>>().join(" ")
}

pub(super) fn form(opened: &Opened, entry: Option<&DraftNode>) -> Response {
    let old = entry.map_or_else(|| bare(""), DraftNode::node);
    let mut texts = old.arguments.iter().map(scalar_text);
    let program = texts.next().unwrap_or_default();
    let arguments: Vec<_> = texts.collect();
    let environment: Vec<_> = old
        .children
        .iter()
        .filter(|child| child.name == "env")
        .flat_map(|env| &env.children)
        .map(|variable| {
            let value = variable.arguments.first().map(scalar_text);
            format!("{}={}", variable.name, value.unwrap_or_default())
        })
        .collect();
    // Each of these has a line of its own in its field.
    let lines = arguments.iter().chain(&environment);
    if lines
        .clone()
        .any(|line| line.contains('\n') || line.is_empty() || !can_show(line))
    {
        return Err(message(format!(
            "{} has values that this form cannot show. Use the advanced editor.",
            old.name
        )));
    }
    let fields = vec![
        input(
            palette::text,
            "name",
            "Name",
            &old.name,
            "Required. The name that plugins ask for in their plugin.kdl file.",
        )?,
        input(
            palette::file,
            "program",
            "Program",
            &program,
            "Required. Full path, or a name to find in PATH.",
        )?,
        input(
            palette::multiline,
            "arguments",
            "Arguments",
            &arguments.join("\n"),
            "One on each line. The plugin's file comes after them.",
        )?,
        input(
            palette::multiline,
            "environment",
            "Environment",
            &environment.join("\n"),
            "One variable on each line, as its name, = and its value.",
        )?,
    ];
    let change = {
        let (old, new) = (old.clone(), entry.is_none());
        move |draft: &mut Draft, values: &Values| {
            let name = read_name(values, "Name")?;
            if RESERVED.contains(&name.as_str()) {
                let wrong = format!("Name cannot be {name}. Choose another one.");
                return Err(message(wrong));
            }
            let node = read(&name, values)?;
            let root = root_id(draft)?;
            let command = command(&node.arguments);
            let same = node.arguments == old.arguments && node.children == old.children;
            let taken = put(draft, root, (!new).then_some(old.name.as_str()), node)?;
            let changed = Changed::new(format!("{name}: {command}"));
            if same && taken.is_empty() {
                return Ok(changed);
            }
            let mut lines = vec![format!("Command: {command}")];
            if !taken.is_empty() {
                let now = self::command(&taken[0].arguments);
                lines.push(format!("This replaces {name}: {now}"));
            }
            let title = "Yinz will run this program for plugins. Save it?";
            Ok(Changed {
                question: Question::new(title, lines)?,
                ..changed
            })
        }
    };
    let Some(entry) = entry else {
        return show(opened.form(&opened.site.title(&["add runner"]), fields, change));
    };
    let buttons = vec![opened.remove_button(entry.id(), &plain(&old.name), None)];
    let title = opened.site.title(&[&old.name]);
    show(opened.entry_form(entry.id(), &title, "", fields, buttons, change)?)
}

fn read(name: &str, values: &Values) -> Result<Node, Error> {
    let program = typed(values, "program");
    if program.is_empty() {
        return Err(message("Program is required"));
    }
    if [".", ".."].contains(&program) || program.contains(['\0', '\n']) {
        return Err(message(format!("Program: {program:?} is not a program")));
    }
    let lines = |id: &str| {
        let text = values.get(id).map_or("", String::as_str);
        text.lines().filter(|line| !line.trim().is_empty())
    };
    let mut arguments = vec![json!(program)];
    arguments.extend(lines("arguments").map(Value::from));
    let mut variables: Vec<Node> = vec![];
    for line in lines("environment") {
        let Some((variable, value)) = line.split_once('=') else {
            return Err(message(format!("Environment: {line:?} has no = sign")));
        };
        let variable = variable.trim();
        if variable.is_empty() {
            return Err(message(format!("Environment: {line:?} has no name")));
        }
        if let Some(wrong) = wrong_name(variable) {
            let wrong = format!("Environment: the name {variable:?} {wrong}");
            return Err(message(wrong));
        }
        if variables.iter().any(|other| other.name == variable) {
            let twice = format!("Environment: {variable} is there twice");
            return Err(message(twice));
        }
        variables.push(Node {
            arguments: vec![json!(value)],
            ..bare(variable)
        });
    }
    let environment = (!variables.is_empty()).then(|| Node {
        children: variables,
        ..bare("env")
    });
    Ok(Node {
        arguments,
        children: environment.into_iter().collect(),
        ..bare(name)
    })
}
