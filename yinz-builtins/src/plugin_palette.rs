use crate::session_palette::{single_line, subsequence};
use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, rc::Rc};
use yinz_plugin_sdk::{
    palette::{
        self, choice, escape_literal, file, multiline, sanitize, text, ActionList, Choice, Form,
        Input, Outcome, Page, Request, Response, Root, Source, Values,
    },
    types::{
        data::{PluginInfo, SessionInfo},
        internal_ids::PluginId,
        pane_id::PaneId,
    },
    Capabilities, Error, Host, Plugin, PluginCommand, TypedReply,
};

/// Two page actions must fit beside these in a reply of at most 100 actions.
const PAGE: usize = 98;
const LABEL_CHARS: usize = 180;
const DESCRIPTION_CHARS: usize = 256;
/// Escaping can grow each character to five bytes. This stays below the 256 KiB reply limit.
const DETAIL_CHARS: usize = 16_384;

/// Configuration for one load form. Its file form and configuration views share it.
type Draft = Rc<RefCell<BTreeMap<String, String>>>;
type Collect = Rc<dyn Fn(&mut Host<'_>) -> Result<Vec<Entry>, Error>>;

/// Lists, loads, focuses, reloads and closes plugins. Nothing is cached: callbacks
/// keep a plugin's ID and look it up again when they run.
#[derive(Default)]
pub struct PluginPalette;

struct Entry {
    /// The full text. The displayed label and description can be clipped.
    search: String,
    choice: Choice,
}

#[derive(Clone, Copy)]
enum Operation {
    Focus,
    Reload,
    Close,
    Details,
}

impl Plugin for PluginPalette {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let mut roots: Vec<_> = [
            ("plugins", "Plugins…", None),
            ("focus", "Focus plugin…", Some(Operation::Focus)),
            ("reload", "Reload plugin…", Some(Operation::Reload)),
            ("close", "Close plugin…", Some(Operation::Close)),
        ]
        .into_iter()
        .map(|(id, label, operation)| {
            action(id, label, move |_, _| Ok(inventory(label, operation)))
        })
        .collect();
        roots.push(action("load", "Load plugin…", |_, _| {
            load_form(false, &Values::new(), &Draft::default())
        }));
        if let Err(error) = palette::register(host, "plugins", "Plugins", Root::Static(roots)) {
            host.log(&error.to_string());
        }
    }
}

/// Every callback goes through here, [source] or [form], so users see the host's own words.
fn action(
    id: &str,
    label: &str,
    run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Choice {
    Choice::new(id, &display(label, LABEL_CHARS), move |host, request| {
        run(host, request).map_err(Error::into_user)
    })
}

fn source(run: impl Fn(&mut Host<'_>, Request) -> Response + 'static) -> Source {
    Source::new(move |host, request| run(host, request).map_err(Error::into_user))
}

fn form(
    title: &str,
    fields: Vec<palette::Field>,
    submit_label: &str,
    submit: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Form {
    let mut form = Form::new(title, fields, move |host, request| {
        submit(host, request).map_err(Error::into_user)
    });
    form.submit_label = submit_label.into();
    form
}

fn entry(
    id: &str,
    label: &str,
    description: &str,
    run: impl Fn(&mut Host<'_>) -> Response + 'static,
) -> Entry {
    let mut choice = action(id, label, move |host, _| run(host));
    choice.description = display(description, DESCRIPTION_CHARS);
    Entry {
        search: format!("{label} {description}"),
        choice,
    }
}

fn results(title: &str, collect: &Collect, page: usize, previous_query: &str) -> ActionList {
    let (name, query, collect) = (title.to_owned(), previous_query.to_owned(), collect.clone());
    ActionList {
        title: title.into(),
        initial_query: previous_query.into(),
        source: Some(source(move |host, request| {
            discover(host, &name, &collect, page, &query, &request.query)
        })),
        ..Default::default()
    }
}

fn discover(
    host: &mut Host<'_>,
    title: &str,
    collect: &Collect,
    page: usize,
    previous_query: &str,
    query: &str,
) -> Response {
    let wanted = query.to_lowercase();
    let mut found = collect(host)?;
    found.retain(|entry| subsequence(&wanted, &entry.search.to_lowercase()));
    // A new query starts at its first page. A shrunken list keeps its last page.
    let page = if query == previous_query {
        page.min(found.len().div_ceil(PAGE).saturating_sub(1))
    } else {
        0
    };
    let more = (page + 1) * PAGE < found.len();
    let mut actions: Vec<_> = found
        .into_iter()
        .skip(page * PAGE)
        .take(PAGE)
        .map(|entry| entry.choice)
        .collect();
    let turn = |id, label, page| {
        let (title, query, collect) = (title.to_owned(), query.to_owned(), collect.clone());
        action(id, label, move |_, _| {
            let results = results(&title, &collect, page, &query);
            Ok(Outcome::View(Page::Actions(results)))
        })
    };
    if page > 0 {
        actions.push(turn("page:previous", "Previous results…", page - 1));
    }
    if more {
        actions.push(turn("page:next", "More results…", page + 1));
    }
    Ok(Outcome::Actions(actions))
}

/// List plugins. Choosing one runs the operation, or opens its actions without one.
fn inventory(title: &str, operation: Option<Operation>) -> Outcome {
    let collect: Collect = Rc::new(move |host| {
        let session = current_session(host)?;
        let entries = session
            .plugins
            .iter()
            // Most running plugins are headless and have nothing to focus.
            .filter(|(id, _)| {
                !matches!(operation, Some(Operation::Focus)) || has_pane(&session, **id)
            })
            .map(|(&id, info)| {
                let (label, tab) = (plugin_label(id, info), tab_label(&session, id));
                entry(&id.to_string(), &label, &tab, move |host| match operation {
                    Some(operation) => operate(host, id, operation),
                    None => plugin_actions(host, id),
                })
            })
            .collect();
        Ok(entries)
    });
    Outcome::View(Page::Actions(results(title, &collect, 0, "")))
}

fn plugin_actions(host: &mut Host<'_>, id: PluginId) -> Response {
    let session = current_session(host)?;
    let title = display(&plugin_label(id, plugin(&session, id)?), LABEL_CHARS);
    let mut operations = vec![
        ("reload", "Reload plugin", Operation::Reload),
        ("close", "Close plugin…", Operation::Close),
        ("details", "Plugin details…", Operation::Details),
    ];
    if has_pane(&session, id) {
        operations.insert(0, ("focus", "Focus plugin", Operation::Focus));
    }
    let actions = operations
        .into_iter()
        .map(|(name, label, operation)| {
            action(name, label, move |host, _| operate(host, id, operation))
        })
        .collect();
    Ok(Outcome::View(Page::Actions(ActionList {
        title,
        actions,
        ..Default::default()
    })))
}

fn operate(host: &mut Host<'_>, id: PluginId, operation: Operation) -> Response {
    let session = current_session(host)?;
    let info = plugin(&session, id)?;
    match operation {
        Operation::Focus if !has_pane(&session, id) => Err(message(
            "This plugin runs headless: it has no pane to focus",
        )),
        Operation::Focus => {
            acknowledge(host, PluginCommand::FocusPluginPane(id, true, false))?;
            complete("Plugin focus requested")
        },
        Operation::Reload => {
            acknowledge(host, PluginCommand::ReloadPlugin(id))?;
            complete("Plugin reload requested")
        },
        Operation::Close => Ok(Outcome::View(Page::Form(close_form(id, info.clone())))),
        Operation::Details => Ok(Outcome::View(Page::Text {
            title: format!("Plugin {id}"),
            text: details(&session, id, info),
        })),
    }
}

fn close_form(id: PluginId, shown: PluginInfo) -> Form {
    let description = escape_literal(&single_line(&shown.location));
    let mut form = form(
        &format!("Close plugin {id}?"),
        vec![],
        "Close plugin",
        move |host, _| {
            if *plugin(&current_session(host)?, id)? != shown {
                return Err(message("Plugin changed; select it again"));
            }
            acknowledge(host, PluginCommand::ClosePluginPane(id))?;
            complete("Plugin close requested")
        },
    );
    form.description = description;
    form.confirmation = true;
    form
}

fn details(session: &SessionInfo, id: PluginId, info: &PluginInfo) -> String {
    let mut lines = vec![
        info.location.clone(),
        tab_label(session, id),
        String::new(),
        "Configuration:".into(),
    ];
    if info.configuration.is_empty() {
        lines.push("(none)".into());
    }
    lines.extend(
        info.configuration
            .iter()
            .map(|(key, value)| format!("{key}: {value}")),
    );
    let text = sanitize(&lines.join("  \n"));
    let shown = clip(&text, DETAIL_CHARS);
    if shown.len() == text.len() {
        return escape_literal(shown);
    }
    escape_literal(&format!(
        "{shown}\n\n[Details truncated; plugin configuration is unchanged.]"
    ))
}

fn current_session(host: &mut Host<'_>) -> Result<SessionInfo, Error> {
    let sessions = host.call(PluginCommand::GetSessionList, |reply| match reply {
        TypedReply::SessionList(sessions) => Some(sessions.live_sessions),
        _ => None,
    })?;
    sessions
        .into_iter()
        .find(|session| session.is_current_session)
        .ok_or_else(|| message("Current session is no longer available"))
}

fn plugin(session: &SessionInfo, id: PluginId) -> Result<&PluginInfo, Error> {
    session
        .plugins
        .get(&id)
        .ok_or_else(|| message("Plugin no longer exists"))
}

/// A plugin that declares no pane runs headless.
fn has_pane(session: &SessionInfo, id: PluginId) -> bool {
    let panes = session.panes.panes.values().flatten();
    panes.into_iter().any(|pane| pane.id == PaneId::Plugin(id))
}

fn tab_label(session: &SessionInfo, id: PluginId) -> String {
    let tab = session.tabs.iter().find(|tab| {
        let panes = session.panes.panes.get(&tab.position);
        panes.is_some_and(|panes| panes.iter().any(|pane| pane.id == PaneId::Plugin(id)))
    });
    tab.map_or_else(
        || "Background / no tab".into(),
        |tab| format!("Tab: {}", tab.name),
    )
}

fn plugin_label(id: PluginId, info: &PluginInfo) -> String {
    format!("[plugin_{id}] {}", info.location)
}

fn configuration(draft: &Draft) -> Outcome {
    let entries = draft.clone();
    let collect: Collect = Rc::new(move |_| {
        let draft = entries.clone();
        let mut found = vec![entry("add", "Add entry…", "", move |_| {
            configuration_form(&draft, None)
        })];
        found.extend(entries.borrow().iter().map(|(key, value)| {
            let label = if key.is_empty() {
                "(empty key)"
            } else if clip(&single_line(key), LABEL_CHARS).trim().is_empty() {
                "(blank key)"
            } else {
                key
            };
            let (draft, edited) = (entries.clone(), key.clone());
            entry(&key_id(key), label, value, move |_| {
                configuration_form(&draft, Some(&edited))
            })
        }));
        Ok(found)
    });
    let mut results = results("Plugin configuration", &collect, 0, "");
    results.description =
        "Changes apply when you load the plugin. Esc returns to the load form.".into();
    Outcome::View(Page::Actions(results))
}

/// Edit the named entry, or add one.
fn configuration_form(draft: &Draft, edited: Option<&str>) -> Response {
    let initial_value = edited
        .and_then(|key| draft.borrow().get(key).cloned())
        .unwrap_or_default();
    let fields = vec![
        field(text(
            "key",
            "Key",
            Input {
                initial_value: edited.unwrap_or_default().into(),
                ..Default::default()
            },
        ))?,
        field(multiline(
            "value",
            "Value",
            Input {
                initial_value,
                help: Some("Shift+Enter inserts a newline.".into()),
                ..Default::default()
            },
        ))?,
    ];
    let title = if edited.is_some() {
        "Edit plugin configuration"
    } else {
        "Add plugin configuration"
    };
    let (target, old) = (draft.clone(), edited.map(str::to_owned));
    let mut form = form(title, fields, "Save entry", move |_, request| {
        let mut values = request.values.unwrap_or_default();
        let key = values.remove("key").unwrap_or_default();
        let value = values.remove("value").unwrap_or_default();
        save_entry(&mut target.borrow_mut(), old.as_deref(), key, value)?;
        Ok(configuration(&target))
    });
    if let Some(key) = edited {
        let (draft, key) = (draft.clone(), key.to_owned());
        form.actions = vec![action("remove", "Remove entry", move |_, _| {
            draft.borrow_mut().remove(&key);
            Ok(configuration(&draft))
        })];
    }
    Ok(Outcome::View(Page::Form(form)))
}

fn save_entry(
    entries: &mut BTreeMap<String, String>,
    old: Option<&str>,
    key: String,
    value: String,
) -> Result<(), Error> {
    if old != Some(key.as_str()) && entries.contains_key(&key) {
        return Err(message("This configuration key already exists"));
    }
    if let Some(old) = old {
        entries.remove(old);
    }
    entries.insert(key, value);
    Ok(())
}

fn load_form(from_file: bool, values: &Values, draft: &Draft) -> Response {
    let input = Input {
        initial_value: values.get("location").cloned().unwrap_or_default(),
        ..Default::default()
    };
    let location = if from_file {
        file("location", "Plugin file", input)
    } else {
        text("location", "Plugin URL or alias", input)
    };
    let placement = choice(
        "placement",
        "Placement",
        vec!["Foreground".into(), "Background".into()],
        values.get("placement").cloned(),
    );
    let title = if from_file {
        "Load plugin from file"
    } else {
        "Load plugin"
    };
    let submitted = draft.clone();
    let mut form = form(
        title,
        vec![field(location)?, field(placement)?],
        "Load plugin",
        move |host, request| load_plugin(host, request, from_file, &submitted),
    );
    // Choice fields carry no help line, so the placement note is the form's description.
    form.description = "Foreground opens a pane only for plugins that declare one.".into();
    let edited = draft.clone();
    form.actions = vec![action(
        "configuration",
        "Edit configuration…",
        move |_, _| Ok(configuration(&edited)),
    )];
    if !from_file {
        let draft = draft.clone();
        form.actions
            .push(action("file", "Load from file…", move |_, request| {
                let mut values = request.values.unwrap_or_default();
                values.remove("location");
                load_form(true, &values, &draft)
            }));
    }
    Ok(Outcome::View(Page::Form(form)))
}

fn load_plugin(host: &mut Host<'_>, request: Request, from_file: bool, draft: &Draft) -> Response {
    let values = request.values.unwrap_or_default();
    let location = values.get("location").map_or("", String::as_str);
    if location.trim().is_empty() {
        return Err(message("Enter a plugin location"));
    }
    let cwd = match request.context.pane_id {
        PaneId::Terminal(_) => Some(pane_directory(host, request.context.pane_id)?),
        // The host resolves against the palette's own directory.
        PaneId::Plugin(_) => None,
    };
    let config = draft.borrow().clone();
    let command = PluginCommand::LoadNewPlugin {
        url: if from_file {
            file_url(location)
        } else {
            location.into()
        },
        config,
        load_in_background: values
            .get("placement")
            .is_some_and(|placement| placement == "Background"),
        skip_plugin_cache: true,
        cwd,
    };
    acknowledge(host, command)?;
    complete("Plugin load requested")
}

/// The invoking terminal's directory now, not where its shell started.
fn pane_directory(host: &mut Host<'_>, pane_id: PaneId) -> Result<PathBuf, Error> {
    let command = PluginCommand::GetPaneCwd { pane_id };
    let directory = host.call(command, |reply| match reply {
        TypedReply::String(directory) => Some(directory),
        _ => None,
    })?;
    // The host sends an empty path for a directory that is not UTF-8. Loading with it would
    // resolve a relative location against the wrong directory.
    if directory.is_empty() {
        return Err(message("The terminal's current directory is unavailable"));
    }
    Ok(directory.into())
}

/// Relative and `~` paths stay as typed for the host to resolve.
fn file_url(path: &str) -> String {
    if !path.starts_with('/') {
        return format!("file:{path}");
    }
    let encoded = path
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F");
    format!("file:{encoded}")
}

/// The host rejects IDs with controls, and JSON leaves DEL and C1 controls raw.
fn key_id(key: &str) -> String {
    let mut id = String::new();
    for c in serde_json::json!([key]).to_string().chars() {
        if c.is_control() {
            id.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            id.push(c);
        }
    }
    id
}

fn clip(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

fn display(text: &str, chars: usize) -> String {
    escape_literal(clip(&single_line(text), chars))
}

fn message(text: &str) -> Error {
    Error::Message(text.into())
}

fn field(field: Result<palette::Field, String>) -> Result<palette::Field, Error> {
    field.map_err(Error::Message)
}

fn acknowledge(host: &mut Host<'_>, command: PluginCommand) -> Result<(), Error> {
    host.call(command, |reply| match reply {
        TypedReply::Unit(()) => Some(()),
        _ => None,
    })
}

/// These commands only acknowledge dispatch, so notifications say `requested`.
fn complete(notification: &str) -> Response {
    Ok(Outcome::Complete {
        notification: notification.into(),
        view: None,
    })
}

#[cfg(test)]
#[path = "unit/plugin_palette.rs"]
mod tests;
