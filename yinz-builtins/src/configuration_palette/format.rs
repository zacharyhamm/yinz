//! Configuration values and paths as text.

use super::{text, themes};
use crate::{
    configuration_drafts::{holds_bindings, is_chord_node, key, ordered, Layer},
    session_palette::single_line,
};
use serde_json::Value;
use yinz_plugin_sdk::{palette::escape_literal, types::configuration::Node};

const LABEL_CHARS: usize = 180;
/// Escaping can grow each character to five bytes. This stays below the 256 KiB reply limit.
pub(super) const DETAIL_CHARS: usize = 40_000;

pub(super) fn scalar(value: &Value) -> bool {
    value.is_string() || value.is_boolean() || value.is_number()
}

pub(super) fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The host refuses other control characters in a field.
pub(super) fn can_show(text: &str) -> bool {
    !text.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t'))
}

pub(super) fn chords(node: &Node) -> String {
    let chords: Vec<_> = node.arguments.iter().map(scalar_text).collect();
    chords.join(" ")
}

/// Whether a value with this name is not for a list or a message, as others can see those.
pub(super) fn secret(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let anywhere = [
        "TOKEN",
        "SECRET",
        "PASSW",
        "PASSPHRASE",
        "CREDENTIAL",
        "APIKEY",
    ];
    let words = name.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    anywhere.iter().any(|word| name.contains(word))
        || words
            .iter()
            .any(|word| ["KEY", "PASS", "PAT"].contains(word))
        // On its own this is the current folder.
        || words.len() > 1 && words.contains(&"PWD")
}

/// The entry with each secret value replaced.
fn masked(node: &Node) -> Node {
    let mut masked = node.clone();
    let hide = |value: &mut Value| *value = Value::from("(hidden)");
    if secret(&node.name) {
        masked.arguments.iter_mut().for_each(hide);
    }
    let properties = masked.properties.iter_mut();
    let hidden = properties.filter(|(name, _)| secret(name));
    hidden.for_each(|(_, value)| hide(value));
    masked.children = node.children.iter().map(self::masked).collect();
    masked
}

/// An entry's values without its name. `runs` is whether its children are actions.
pub(super) fn value(node: &Node, runs: bool) -> String {
    let nested = |separator| {
        let nested: Vec<_> = node
            .children
            .iter()
            .map(|child| {
                format!("{} {}", child.name, value(child, false))
                    .trim_end()
                    .to_owned()
            })
            .collect();
        nested.join(separator)
    };
    let quoted = |value: &Value| match value {
        Value::String(text) if !text.is_empty() && !text.contains(char::is_whitespace) => {
            text.clone()
        },
        other => other.to_string(),
    };
    let properties = node.properties.iter();
    let properties = properties.map(|(name, value)| format!("{name}={}", quoted(value)));
    if runs {
        let actions = node.children.iter().map(text::action_label);
        return actions.chain(properties).collect::<Vec<_>>().join(", ");
    }
    let mut parts: Vec<_> = node.arguments.iter().map(quoted).collect();
    parts.extend(properties);
    if !node.children.is_empty() {
        parts.push(format!("{{ {} }}", nested("; ")));
    }
    parts.join(" ")
}

/// The values of an action that is an entry of its own, with the first one as messages call it.
fn action_value(path: &[String], node: &Node) -> Option<String> {
    let action = match path {
        [root, _, _] => root == "context_menu",
        [mode @ .., _, _] => holds_bindings(mode),
        _ => false,
    };
    let first = node.arguments.first().filter(|_| action)?.as_str()?;
    let first = text::first_value(&node.name, first)?;
    let others = Node {
        arguments: node.arguments[1..].to_vec(),
        ..node.clone()
    };
    Some(
        format!("{first} {}", value(&others, false))
            .trim_end()
            .into(),
    )
}

/// The entries at a path with their values, or only their names. The order of the names is a value
/// too where it means something.
fn section_value(node: &Node, path: &[String], names: bool) -> String {
    let entries = node.children.iter().map(|child| {
        let label = entry_label(path, &key(child));
        let path = [path, &[key(child)]].concat();
        let value = describe_values(std::slice::from_ref(child), &path, false);
        if names || value.is_empty() {
            label
        } else {
            format!("{label}: {value}")
        }
    });
    let entries: Vec<_> = entries.collect();
    if !names {
        return entries.join("; ");
    }
    let entries = entries.join(", ");
    if ordered(path) {
        return format!("in the order {entries}");
    }
    entries
}

/// The values of the entries at a path, or `not set`.
pub(super) fn describe_values(nodes: &[Node], path: &[String], section: bool) -> String {
    let runs = |node: &Node| match path {
        [root, _] => root == "context_menu",
        [parent @ .., _] => holds_bindings(parent) && is_chord_node(&node.name),
        [] => false,
    };
    let mut values: Vec<_> = nodes
        .iter()
        .map(|node| match path {
            [root] if *root == node.name => section_value(node, path, section),
            _ if section => section_value(node, path, true),
            // An empty name turns a hook off.
            [root, _] if root == "hooks" && node.arguments == [""] => "None".into(),
            _ => {
                let node = masked(node);
                action_value(path, &node).unwrap_or_else(|| value(&node, runs(&node)))
            },
        })
        .collect();
    if nodes.is_empty() {
        values.push("not set".into());
    }
    values.retain(|value| !value.is_empty());
    values.join("; ")
}

pub(super) fn layer_name(layer: &Layer) -> String {
    match layer {
        Layer::Saved => "saved configuration".into(),
        Layer::Client(id) => format!("client {id}"),
    }
}

/// What users call an entry inside `parent`.
pub(super) fn entry_label(parent: &[String], name: &str) -> String {
    let named = match parent {
        [] => return text::section(name).map_or_else(|| name.into(), |it| it.label.into()),
        [root] if root == "keybinds" => text::mode(name),
        [root] if root == "hooks" => text::hook(name),
        [root] if root == "themes" => None,
        [root, _] if root == "themes" => themes::part(name),
        [root] if root == "context_menu" && name == "separator" => {
            return "Separator".into();
        },
        [root, _, rest @ ..]
            if root == "context_menu" || root == "keybinds" && !rest.is_empty() =>
        {
            match text::action(name) {
                None if name != "cwd" => return text::words(name),
                action => action,
            }
        },
        _ => None,
    };
    if let Some(named) = named {
        return named.label.into();
    }
    let chords = name.strip_prefix("bind:").and_then(|chords| {
        let chords: Vec<String> = serde_json::from_str(chords).ok()?;
        (!chords.is_empty()).then(|| chords.join(", "))
    });
    match chords {
        Some(chords) => chords,
        // An alias can have the name of a binding.
        None if parent.len() == 1 => name.trim_end_matches(":[]").into(),
        None => match name {
            "cwd" => "Folder".into(),
            "env" => "Environment".into(),
            name => name.into(),
        },
    }
}

/// A path as text, without the section that the page already names: `Normal / Ctrl b`.
pub(super) fn title(path: &[String]) -> String {
    let start = usize::from(path.len() > 1);
    let parts = (start..path.len()).map(|index| entry_label(&path[..index], &path[index]));
    parts.collect::<Vec<_>>().join(" / ")
}

pub(super) fn clip(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

pub(super) fn clip_marked(text: &str, chars: usize) -> String {
    let shown = clip(text, chars);
    if shown.len() == text.len() {
        return shown.into();
    }
    format!("{shown}…")
}

/// Assign IDs before filtering so a narrower result keeps the same identity.
/// Keep ordinary IDs readable, but bound their total length to 75 KiB for 100 rows.
/// Reserve # for compact IDs and distinguish even colliding hashes in list order.
pub(super) fn prepare_ids<'a>(ids: impl Iterator<Item = &'a mut String>) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    const MAX_ID_BYTES: usize = 768;
    let mut counts = std::collections::HashMap::new();
    for id in ids {
        if id.len() > MAX_ID_BYTES
            || id.starts_with('#')
            || id.contains(char::is_control)
            || id.trim().is_empty()
        {
            let mut hasher = DefaultHasher::new();
            id.hash(&mut hasher);
            let hash = hasher.finish();
            let count = counts.entry(hash).or_insert(0usize);
            *id = format!("#{hash:016x}:{count}");
            *count += 1;
        }
    }
}

/// One line of plain text for a table cell.
pub(super) fn plain(text: &str) -> String {
    clip(&single_line(text), LABEL_CHARS).to_owned()
}

/// One escaped line. The host rejects blank labels.
pub(super) fn display(text: &str) -> String {
    let line = plain(text);
    if line.trim().is_empty() {
        return "(blank)".into();
    }
    escape_literal(&line)
}

/// A message for the footer. A closed palette shows it as a notification without Markdown, so
/// this escapes only what would change the text.
pub(super) fn notice(text: &str) -> String {
    let mut escaped = String::new();
    for c in single_line(text).chars() {
        if "\\`*_[]<>&~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// `1 entry`, `3 entries`.
pub(super) fn count(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}
