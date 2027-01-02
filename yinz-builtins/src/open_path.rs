//! Opens paths named by terminal output, for the plugins that offer them.

use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::data::{FileToOpen, MessageToPlugin, NewPluginArgs, PaneInfo},
    Host, PluginCommand, TypedReply,
};

/// Whether a pane's output comes from another machine, whose paths mean nothing here.
pub(crate) fn is_remote(pane: &PaneInfo) -> bool {
    // The host is known only once the remote process starts. Until then, or if it never does,
    // the launch target says that the pane's output comes from elsewhere.
    pane.process.host.is_some() || pane.process.target.is_remote()
}

/// Makes every path on this machine reachable and returns the environment that [`open`] expands
/// variables from. Call it once, while the plugin loads.
pub(crate) fn prepare(host: &mut Host<'_>) -> BTreeMap<String, String> {
    // Panes can be anywhere, so `/host` has to name the filesystem root.
    send(host, PluginCommand::ChangeHostFolder("/".into()));
    host.call(
        PluginCommand::GetSessionEnvironmentVariables,
        |reply| match reply {
            TypedReply::StringMap(environment) => Some(environment),
            _ => None,
        },
    )
    .inspect_err(|error| host.log(&error.to_string()))
    .unwrap_or_default()
}

/// Opens the file or directory that `matched` names in a local pane whose folder is `cwd`.
pub(crate) fn open(
    matched: &str,
    cwd: Option<&str>,
    environment: &BTreeMap<String, String>,
    host: &mut Host<'_>,
) {
    let (text, line_number) = path_and_line(matched);
    let expanded = expand(text.trim(), environment);
    let path = match cwd {
        Some(cwd) if !cwd.is_empty() && !expanded.starts_with('/') => join(cwd, &expanded),
        _ => expanded,
    };
    let metadata = host.call(
        PluginCommand::FsMetadata {
            path: host_path(&path).into(),
            follow_symlinks: true,
        },
        |reply| match reply {
            TypedReply::FsMetadata(metadata) => Some(metadata),
            _ => None,
        },
    );
    // Highlights match any text shaped like a path, so a missing target is ordinary.
    let Ok(Some(metadata)) = metadata else {
        return;
    };
    let command = if metadata.is_dir {
        browse(path)
    } else {
        PluginCommand::OpenFileFloating(
            FileToOpen {
                path: path.into(),
                line_number,
                cwd: None,
            },
            None,
            BTreeMap::new(),
        )
    };
    send(host, command);
}

pub(crate) fn send(host: &mut Host<'_>, command: PluginCommand) -> bool {
    host.command(command)
        .inspect_err(|error| host.log(&error.to_string()))
        .is_ok()
}

pub(crate) fn browse(path: String) -> PluginCommand {
    PluginCommand::MessageToPlugin(MessageToPlugin {
        plugin_url: Some("filepicker".into()),
        plugin_config: BTreeMap::from([("caller_cwd".into(), path.clone())]),
        message_name: "filepicker".into(),
        message_args: BTreeMap::from([("open_directly".into(), "true".into())]),
        new_plugin_args: Some(NewPluginArgs {
            pane_title: Some(format!("Browse: {path}")),
            cwd: Some(path.into()),
            should_focus: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn join(parent: &str, child: &str) -> String {
    let separator = if parent.ends_with('/') { "" } else { "/" };
    format!("{parent}{separator}{child}")
}

/// The plugin's name for a path on the host, whose root is mounted at `/host`.
pub(crate) fn host_path(path: &str) -> String {
    if path.starts_with('/') {
        format!("/host{path}")
    } else {
        join("/host", path)
    }
}

/// Strips every trailing `:NUMBER`. The leftmost one is the line; a column can follow it.
pub(crate) fn path_and_line(text: &str) -> (&str, Option<usize>) {
    let mut path = text;
    let mut line = None;
    while let Some((rest, suffix)) = path.rsplit_once(':') {
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        line = suffix.parse::<u32>().ok().map(|line| line as usize);
        path = rest;
    }
    (path, line)
}

/// Expands a leading `~`, then `$NAME` and `${NAME}`. Unknown or malformed variables stay as
/// written, because they can be part of a file name.
fn expand(path: &str, environment: &BTreeMap<String, String>) -> String {
    let home = environment
        .get("HOME")
        .filter(|_| path == "~" || path.starts_with("~/"));
    let path = match home {
        Some(home) => format!("{home}{}", &path[1..]),
        None => path.to_owned(),
    };
    let mut expanded = String::new();
    let mut rest = path.as_str();
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        rest = &rest[dollar..];
        let (name, length) = match variable(&rest[1..]) {
            Some(variable) => variable,
            None => {
                expanded.push('$');
                rest = &rest[1..];
                continue;
            },
        };
        let (reference, after) = rest.split_at(length + 1);
        expanded.push_str(environment.get(name).map_or(reference, String::as_str));
        rest = after;
    }
    expanded + rest
}

/// The variable name after a `$` and the length of its whole spelling, braces included.
fn variable(text: &str) -> Option<(&str, usize)> {
    if let Some(braced) = text.strip_prefix('{') {
        let end = braced.find('}')?;
        return Some((&braced[..end], end + 2));
    }
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if text.bytes().next().is_none_or(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let end = text
        .bytes()
        .position(|byte| !word(byte))
        .unwrap_or(text.len());
    (end > 0).then(|| (&text[..end], end))
}
