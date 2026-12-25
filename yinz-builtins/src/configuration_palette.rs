use crate::{
    configuration_drafts::{
        entries_at, holds_bindings, is_chord_node, key, startup_only, Commit, Draft, Layer, NodeId,
        Pending, PendingChange, Replacement, Scalar,
    },
    session_palette::single_line,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt::Display,
    rc::Rc,
};
use yinz_plugin_sdk::{
    palette::{
        self, choice, escape_literal, ActionList, Choice, Field, Form, Input, Outcome, Page,
        Request, Response, Root, Source, Values,
    },
    types::configuration::{
        ActionPropertyValue, ConfigurationSetting, ConfigurationSnapshot, Destination, Edit, Node,
    },
    Capabilities, Error, Host, Plugin, PluginCommand, TypedReply,
};

const RESULTS: usize = 100;
/// More fields than this open from a list, one per page.
const FORM_FIELDS: usize = 16;
const LABEL_CHARS: usize = 180;
/// Escaping can grow each character to five bytes. This stays below the 256 KiB reply limit.
const DETAIL_CHARS: usize = 40_000;

/// The form shows its fields below these, so they stay short.
const LEFT_OUT_LINES: usize = 3;
const LEFT_OUT_CHARS: usize = 70;

const SESSION: &str = "Apply to session";
const PERMANENT: &str = "Save permanently";
/// The theme picker owns these.
const THEME_SETTINGS: [&str; 6] = [
    "theme",
    "theme_dark",
    "theme_light",
    "theme_dir",
    "explicit_theme_hue",
    "agent_theme_mapping",
];

type ArgumentSlots = BTreeMap<usize, Rc<()>>;

/// Every page of one open editor edits the same draft. Nothing is written until the user
/// picks a destination. Never hold a borrow across a host call.
struct EditorDraft {
    model: RefCell<Draft>,
    // An Argument page can only correct its own slot, even when adjacent values are equal.
    arguments: RefCell<BTreeMap<NodeId, ArgumentSlots>>,
}

type Shared = Rc<EditorDraft>;

fn shared_draft(draft: Draft) -> Shared {
    Rc::new(EditorDraft {
        model: RefCell::new(draft),
        arguments: RefCell::default(),
    })
}

/// Finds settings, sections and key bindings, and edits them through [`Draft`].
#[derive(Default)]
pub struct ConfigurationPalette;

impl Plugin for ConfigurationPalette {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let mut root = action("configuration", "Configuration…", |_, _| {
            Ok(list("Configuration", "", |host, request| {
                let snapshot = inspect(host)?;
                let client = request.context.client_id.to_string();
                Ok(discover(&snapshot, &client, &request.query))
            }))
        });
        root.aliases = vec!["settings".into()];
        let root = Root::Static(vec![root]);
        if let Err(error) = palette::register(host, "configuration", "Configuration", root) {
            host.log(&error.to_string());
        }
    }
}

struct Entry {
    /// The full text. The displayed label can be clipped.
    search: String,
    choice: Choice,
}

/// Every callback goes through here, [`list`] or [`form`], so users see the host's own words.
fn action(
    id: &str,
    label: &str,
    run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Choice {
    Choice::new(id, &display(label), move |host, request| {
        run(host, request).map_err(Error::into_user)
    })
}

fn entry(
    id: &str,
    label: &str,
    run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
) -> Entry {
    Entry {
        search: label.into(),
        choice: action(id, label, run),
    }
}

/// A list that reads its entries again for each query.
fn list(
    title: &str,
    description: &str,
    collect: impl Fn(&mut Host<'_>, &Request) -> Result<Vec<Entry>, Error> + 'static,
) -> Outcome {
    let source = Source::new(move |host, request| {
        let mut found = collect(host, &request).map_err(Error::into_user)?;
        found.retain(|entry| matches(&request.query, &entry.search, &entry.choice.aliases));
        found.truncate(RESULTS);
        Ok(Outcome::Actions(
            found.into_iter().map(|entry| entry.choice).collect(),
        ))
    });
    Outcome::View(Page::Actions(ActionList {
        title: display(title),
        description: description.into(),
        source: Some(source),
        ..Default::default()
    }))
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

fn matches(query: &str, label: &str, aliases: &[String]) -> bool {
    let text = format!("{label} {}", aliases.join(" ")).to_lowercase();
    let query = query.to_lowercase();
    query.split_whitespace().all(|word| text.contains(word))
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

/// What a discovered entry opens. The indices are its position in the inspected section.
#[derive(Clone, Debug)]
enum Target {
    Setting(String),
    Section(String),
    Position(String, Vec<usize>),
}

fn discover(snapshot: &Rc<ConfigurationSnapshot>, client: &str, query: &str) -> Vec<Entry> {
    let nodes = snapshot.clients.get(client).unwrap_or(&snapshot.saved);
    let section = |name: &str| nodes.iter().find(|node| node.name == name);
    let mut found = vec![];
    // The default configuration has hundreds of bindings. Build callbacks for matches only.
    let mut add = |id: &str, label: &str, aliases: Vec<String>, target: Target| {
        let mut aliases: Vec<_> = aliases.iter().map(|alias| single_line(alias)).collect();
        aliases.retain(|alias| !alias.trim().is_empty());
        if found.len() == RESULTS || !matches(query, label, &aliases) {
            return;
        }
        let (snapshot, client) = (snapshot.clone(), client.to_owned());
        let id = single_line(id);
        let mut choice = action(clip(&id, LABEL_CHARS), label, move |host, _| {
            open(host, &snapshot, &client, &target)
        });
        choice.aliases = aliases;
        found.push(Entry {
            search: label.into(),
            choice,
        });
    };
    for setting in &snapshot.catalog {
        if THEME_SETTINGS.contains(&setting.name.as_str()) {
            continue;
        }
        let mut aliases = vec![setting.name.clone(), "configuration settings".into()];
        if setting.name.starts_with("copy_") {
            aliases.push("clipboard".into());
        }
        let target = Target::Setting(setting.name.clone());
        add(
            &setting.name,
            &format!("{}…", setting.label),
            aliases,
            target,
        );
    }
    for name in snapshot.sections.iter().filter(|name| *name != "themes") {
        let mut aliases = vec![name.clone(), "configuration settings".into()];
        if name == "keybinds" {
            aliases.push("keybindings".into());
        }
        let label = format!("{}…", name.replace('_', " "));
        add(name, &label, aliases, Target::Section(name.clone()));
        let children = section(name).map_or(&[][..], |node| &node.children);
        for (index, child) in children.iter().enumerate() {
            add(
                &format!("{name}:{index}:{}", child.name),
                &format!("{name}: {}…", child.name),
                vec![format!("{name} {}", child.name)],
                Target::Position(name.clone(), vec![index]),
            );
        }
    }
    let modes = section("keybinds").map_or(&[][..], |node| &node.children);
    for (mode_index, mode) in modes.iter().enumerate() {
        for (index, binding) in mode.children.iter().enumerate() {
            if binding.name != "bind" {
                continue;
            }
            let mut aliases = vec!["keybindings keybinds".to_owned()];
            aliases.extend(binding.children.iter().map(|action| action.name.clone()));
            add(
                &format!(
                    "keybinds:{mode_index}:{}:{index}:{}",
                    mode.name,
                    key(binding)
                ),
                &format!("keybinding {}: {}…", mode.name, chords(binding)),
                aliases,
                Target::Position("keybinds".into(), vec![mode_index, index]),
            );
        }
    }
    found
}

fn open(
    host: &mut Host<'_>,
    shown: &ConfigurationSnapshot,
    client: &str,
    target: &Target,
) -> Response {
    let fresh = inspect(host)?;
    match target {
        Target::Setting(name) => {
            let draft = Draft::open(fresh, client, name).map_err(message)?;
            show(setting_form(&draft)?)
        },
        Target::Section(name) => {
            let draft = Draft::open(fresh, client, name).map_err(message)?;
            let section = section_id(&draft)?;
            entries(&shared_draft(draft), section)
        },
        Target::Position(name, indices) => {
            if fresh.revision != shown.revision {
                return Err(message(
                    "Configuration changed. Search again before selecting an entry.",
                ));
            }
            let draft = Draft::open(fresh, client, name).map_err(message)?;
            let id = draft
                .resolve_opening_position(shown, client, name, indices)
                .map_err(message)?;
            entry_menu(&shared_draft(draft), id)
        },
    }
}

fn section_id(draft: &Draft) -> Result<NodeId, Error> {
    let root = draft.root();
    root.map(|root| root.id())
        .ok_or_else(|| message("The section was removed from this draft"))
}

type Prepare = Rc<dyn Fn(&Values) -> Result<Draft, Error>>;

/// Pick a destination and write. `prepare` gives the draft for the form's current values.
fn commit_form(draft: &Draft, mut fields: Vec<Field>, prepare: Prepare) -> Result<Form, Error> {
    let snapshot = draft.snapshot();
    let timing = match draft.setting() {
        Some(setting) => Some(&setting.timing),
        None => snapshot.section_timing.get(draft.name()),
    };
    let destinations = if timing.is_some_and(|timing| startup_only(timing)) {
        vec![PERMANENT.into()]
    } else {
        vec![SESSION.into(), PERMANENT.into()]
    };
    let destination = choice("destination", "Destination", destinations, None);
    fields.push(destination.map_err(Error::Message)?);
    let submitted = prepare.clone();
    let title = draft.name().replace('_', " ");
    let mut form = form(&title, fields, move |host, request| {
        let values = request.values.unwrap_or_default();
        let permanent = values
            .get("destination")
            .is_some_and(|destination| destination == PERMANENT);
        let destination = if permanent {
            Destination::Permanent
        } else {
            Destination::Session
        };
        submit(host, &submitted(&values)?, destination)
    });
    form.description = match draft.setting() {
        Some(setting) => setting.help.clone(),
        None => section_help(draft.name()).into(),
    };
    form.submit_label = "Apply change".into();
    form.actions = vec![action(
        "reload",
        "Reload configuration (keep draft)",
        move |host, request| {
            let draft = prepare(&request.values.unwrap_or_default())?;
            let draft = draft.rebase(inspect(host)?).map_err(message)?;
            show(confirm(
                "Configuration reloaded. Reapply this draft to the current configuration?",
                move |_| {
                    // Show the value again, because the current one can differ from it.
                    if draft.sets_value() {
                        return show(setting_form(&draft)?);
                    }
                    show(review(draft.clone())?)
                },
            ))
        },
    )];
    Ok(form)
}

/// The commit form for a finished draft.
fn review(draft: Draft) -> Result<Form, Error> {
    let shown = draft.clone();
    let mut form = commit_form(&shown, vec![], Rc::new(move |_| Ok(draft.clone())))?;
    // Submitting reports why a draft cannot be saved, so this does not keep the form closed.
    let left_out = shown.left_out().unwrap_or_default();
    if !left_out.is_empty() {
        let values = left_out.iter().map(named_value);
        let values = joined(values, LEFT_OUT_LINES, LEFT_OUT_CHARS);
        let note = format!(
            "\n{PERMANENT} leaves out these session changes unless you confirm a wider save:\n{values}"
        );
        form.description = format!("{}{}", form.description, escape_literal(&note));
    }
    Ok(form)
}

fn submit(host: &mut Host<'_>, draft: &Draft, destination: Destination) -> Response {
    let commit = prepare_commit(host, draft, destination)?;
    let replaces = replaced_values(commit.replaces())?;
    let edit = commit.into_edit();
    if replaces.is_empty() {
        return write(host, edit);
    }
    let mut form = confirm(
        "This change also replaces these values. Continue?",
        move |host| write(host, edit.clone()),
    );
    form.description = replaces;
    show(form)
}

/// Ask the host what the edit does until that is known. Nothing is written.
fn prepare_commit(
    host: &mut Host<'_>,
    draft: &Draft,
    destination: Destination,
) -> Result<Commit, Error> {
    let mut pending = draft.commit(destination).map_err(message)?;
    loop {
        let preview = match pending {
            Pending::Ready(commit) => return Ok(commit),
            Pending::Preview(preview) => preview,
        };
        pending = match send(host, preview.request()) {
            Ok(result) => preview.finish(&result).map_err(message)?,
            Err(error) => preview.refused().map_err(message)?.ok_or(error)?,
        };
    }
}

fn write(host: &mut Host<'_>, edit: Edit) -> Response {
    Ok(Outcome::Complete {
        notification: send(host, edit)?.notice,
        view: None,
    })
}

/// One line for each value, such as `keybinds / normal / Ctrl b, client 2: Detach`.
fn replaced_values(replaces: &[Replacement]) -> Result<String, Error> {
    let lines = replaces.iter().map(|replacement| {
        let layer = match &replacement.layer {
            Layer::Saved => "saved configuration".into(),
            Layer::Client(id) => format!("client {id}"),
        };
        let (path, mut value) = named_value(replacement);
        if let Some(nodes) = &replacement.effective {
            let result = describe_values(nodes, replacement);
            let result = if result.is_empty() {
                "present"
            } else {
                &result
            };
            let label = if replacement.layer == Layer::Saved {
                "after saving"
            } else {
                "after applying"
            };
            value.push_str(&format!(" ({label}: {result})"));
        }
        (format!("{path}, {layer}"), value)
    });
    let mut text = String::new();
    for (name, value) in lines {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&single_line(&format!("{name}: {value}")));
        if text.len() > DETAIL_CHARS {
            return Err(message(
                "Too many replacement details to show. Nothing was written. Apply smaller changes.",
            ));
        }
    }
    Ok(escape_literal(&text))
}

/// The entry and its current value, or `not set`.
fn named_value(replacement: &Replacement) -> (String, String) {
    (
        title(&replacement.path),
        describe_values(&replacement.current, replacement),
    )
}

fn describe_values(nodes: &[Node], replacement: &Replacement) -> String {
    let mode = matches!(replacement.path.as_slice(), [parent @ .., _] if holds_bindings(parent));
    let mut values: Vec<_> = match nodes {
        [] => vec!["not set".to_owned()],
        nodes if replacement.section => nodes.iter().map(section_value).collect(),
        nodes => nodes.iter().map(|node| value(node, mode)).collect(),
    };
    values.retain(|value| !value.is_empty());
    values.join("; ")
}

/// Values as lines of at most `chars` characters. The last line counts those that do not fit.
fn joined(
    values: impl ExactSizeIterator<Item = (String, String)>,
    lines: usize,
    chars: usize,
) -> String {
    let count = values.len();
    let mut text = String::new();
    for (index, (name, value)) in values.enumerate() {
        let line = clip_marked(&single_line(&format!("{name}: {value}")), chars);
        if index == lines || text.len() + line.len() > DETAIL_CHARS {
            return format!("{text}\n…and {} more values", count - index);
        }
        if index > 0 {
            text.push('\n');
        }
        text.push_str(&line);
    }
    text
}

fn setting_form(draft: &Draft) -> Result<Form, Error> {
    let setting = draft
        .setting()
        .ok_or_else(|| message("Select a catalog setting"))?
        .clone();
    let root = section_id(draft)?;
    let edited = draft.clone();
    let prepare = move |values: &Values| {
        let mut draft = edited.clone();
        let value = values.get("value").map_or("", String::as_str);
        draft.set_scalar(value).map_err(message)?;
        Ok(draft)
    };
    let mut form = commit_form(
        draft,
        vec![setting_field(draft, &setting)?],
        Rc::new(prepare),
    )?;
    form.title = display(&setting.label);
    let details = format!(
        "{}\n{}\n{}",
        setting.help,
        setting.timing,
        escape_literal(&layer_values(
            draft.snapshot(),
            std::slice::from_ref(&setting.name)
        ))
    );
    let label = setting.label.clone();
    let (unset, reset) = (draft.clone(), draft.clone());
    form.actions.extend([
        action(
            "state",
            "Current values and effect timing…",
            move |_, _| {
                Ok(Outcome::View(Page::Text {
                    title: display(&label),
                    text: details.clone(),
                }))
            },
        ),
        action("unset", "Remove configured value…", move |_, _| {
            let mut draft = unset.clone();
            draft.remove(root).map_err(message)?;
            show(confirm(
                "Remove this configured value? The setting's automatic behavior will apply.",
                move |_| show(review(draft.clone())?),
            ))
        }),
        action("reset", "Reset override…", move |_, _| {
            show(review(reset.reset_only(root).map_err(message)?)?)
        }),
    ]);
    Ok(form)
}

fn setting_field(draft: &Draft, setting: &ConfigurationSetting) -> Result<Field, Error> {
    let current = draft.root().and_then(|root| root.node().arguments.pop());
    let number = setting.kind == "number";
    let value = match current {
        Some(Value::String(text)) if number => {
            let digits = text.trim_end_matches('%');
            digits
                .parse::<i64>()
                .map_or_else(|_| json!(text), Value::from)
        },
        Some(value) if !value.is_null() => value,
        _ if number => json!(setting.minimum.unwrap_or(0)),
        _ if setting.kind == "boolean" => json!(false),
        _ => json!(""),
    };
    let choices = if setting.kind == "boolean" {
        &[][..]
    } else {
        &setting.choices[..]
    };
    let bound = |limit: Option<u64>| limit.and_then(|limit| i64::try_from(limit).ok());
    let limits = (bound(setting.minimum), bound(setting.maximum));
    value_field(
        "value",
        &setting.label,
        &value,
        &setting.kind,
        choices,
        limits,
    )
}

type InputField = fn(&str, &str, Input) -> Result<Field, String>;

/// The field type follows the value's own type before `kind`.
fn value_field(
    id: &str,
    label: &str,
    value: &Value,
    kind: &str,
    choices: &[String],
    (minimum, maximum): (Option<i64>, Option<i64>),
) -> Result<Field, Error> {
    let label = display(label);
    let text = scalar_text(value);
    if let Value::Bool(enabled) = value {
        let options = ["Enabled", "Disabled"].map(String::from);
        let initial = options[usize::from(!enabled)].clone();
        return choice(id, &label, options.into(), Some(initial)).map_err(Error::Message);
    }
    if !choices.is_empty() {
        let mut options = choices.to_vec();
        if !text.is_empty() && !options.contains(&text) {
            options.insert(0, text.clone());
        }
        let initial = (!text.is_empty()).then_some(text);
        return choice(id, &label, options, initial).map_err(Error::Message);
    }
    let number = kind == "number" || value.is_number();
    let (field, help): (InputField, _) = match kind {
        _ if number => (palette::number, ""),
        "file" => (palette::file, ""),
        "directory" => (palette::directory, ""),
        "key" => (
            palette::key,
            "Type a chord, or press F2 then the desired key. Tab moves to the next field.",
        ),
        _ => (
            palette::multiline,
            "Shift+Enter inserts a newline. Whitespace is preserved.",
        ),
    };
    // Editing a cleaned copy would change the stored text, so this keeps the exact value.
    let input = Input {
        initial_value: text,
        help: Some(help.into()),
        minimum,
        maximum,
        ..Default::default()
    };
    field(id, &label, input).map_err(Error::Message)
}

fn parse_value(text: &str, old: &Value) -> Result<Value, Error> {
    let kind = match old {
        Value::Bool(_) => Scalar::Boolean,
        Value::Number(_) => Scalar::Integer {
            minimum: None,
            maximum: None,
        },
        _ => Scalar::Text,
    };
    kind.parse(text).map_err(message)
}

/// The entries below a section or another entry.
fn entries(draft: &Shared, parent: NodeId) -> Response {
    let path = draft.model.borrow().path(parent).map_err(message)?;
    let shared = draft.clone();
    Ok(list(&title(&path), section_help(&path[0]), move |_, _| {
        let (add, reset) = (shared.clone(), shared.clone());
        let mut found = vec![
            save(&shared),
            entry("add", "Add entry…", move |_, _| {
                Ok(templates(&add, parent))
            }),
            entry("reset", "Reset override…", move |_, _| {
                let draft = reset.model.borrow();
                let reset = draft.reset_only(parent).map_err(message)?;
                let target = title(&reset.path(parent).map_err(message)?);
                let mut form = review(reset)?;
                form.title = display(&format!("Reset {target}"));
                if draft.has_edits() {
                    form.description = format!(
                        "Applying this reset discards other draft edits. Go back to save them first.\n{}",
                        form.description
                    );
                }
                show(form)
            }),
        ];
        let draft = shared.model.borrow();
        let children = draft.entry(parent).map_err(message)?.children();
        for (index, child) in children.iter().enumerate() {
            let node = child.node();
            let mut label = format!("{}. {}", index + 1, node.name);
            if node.name == "bind" {
                label.push_str(&format!(" {}", chords(&node)));
            }
            let (shared, id) = (shared.clone(), child.id());
            found.push(entry(&format!("entry:{index}"), &label, move |_, _| {
                entry_menu(&shared, id)
            }));
        }
        Ok(found)
    }))
}

fn save(draft: &Shared) -> Entry {
    let draft = draft.clone();
    entry("save", "Review and apply draft…", move |_, _| {
        show(review(draft.model.borrow().clone())?)
    })
}

fn templates(draft: &Shared, parent: NodeId) -> Outcome {
    let shared = draft.clone();
    list("Choose entry", "", move |_, _| {
        let found = {
            let draft = shared.model.borrow();
            let name = draft.entry(parent).map_err(message)?.node().name;
            let path = draft.path(parent).map_err(message)?;
            let snapshot = draft.snapshot();
            snapshot
                .action_children
                .get(&name)
                .or_else(|| {
                    let mut patterns = snapshot.templates.iter();
                    patterns
                        .find(|(pattern, _)| covers(pattern, &path))
                        .map(|(_, nodes)| nodes)
                })
                .cloned()
                .unwrap_or_else(|| {
                    vec![Node {
                        name: "entry".into(),
                        arguments: vec![json!("")],
                        properties: BTreeMap::new(),
                        children: vec![],
                    }]
                })
        };
        Ok(found
            .into_iter()
            .enumerate()
            .map(|(index, node)| {
                let (shared, label) = (shared.clone(), node.name.clone());
                entry(&format!("template:{index}"), &label, move |_, _| {
                    node_form(&shared, Local::new(Place::Below(parent), node.clone()))
                })
            })
            .collect())
    })
}

/// Match a path against a pattern such as `keybinds/*`.
fn covers(pattern: &str, path: &[String]) -> bool {
    let parts: Vec<_> = pattern.split('/').collect();
    let mut pairs = parts.iter().zip(path);
    parts.len() == path.len() && pairs.all(|(part, name)| *part == "*" || part == name)
}

/// Runs an entry action that changes the draft, then shows the list around the entry.
fn change_entry(
    draft: &Shared,
    id: NodeId,
    change: impl FnOnce(&mut Draft, NodeId) -> Result<(), Error>,
) -> Response {
    let parent = draft.model.borrow().parent(id).map_err(message)?;
    change(&mut draft.model.borrow_mut(), parent)?;
    entries(draft, parent)
}

fn entry_menu(draft: &Shared, id: NodeId) -> Response {
    let path = draft.model.borrow().path(id).map_err(message)?;
    let shared = draft.clone();
    Ok(list(&title(&path), section_help(&path[0]), move |_, _| {
        // The entry can have been removed or renamed on another page.
        let path = shared.model.borrow().path(id).map_err(message)?;
        let run = |run: fn(&Shared, NodeId) -> Response| {
            let shared = shared.clone();
            move |_: &mut Host<'_>, _: Request| run(&shared, id)
        };
        let mut found = vec![
            entry("state", "Current values…", run(entry_state)),
            entry("edit", "Edit fields…", run(edit_entry)),
            entry("children", "Edit nested entries / actions…", run(entries)),
            entry("remove", "Remove entry…", run(remove_entry)),
        ];
        if path[0] == "hooks" {
            found.push(entry("disable", "Disable hook", run(disable_hook)));
        }
        found.extend([
            entry(
                "up",
                "Move earlier",
                run(|draft, id| move_entry(draft, id, -1)),
            ),
            entry(
                "down",
                "Move later",
                run(|draft, id| move_entry(draft, id, 1)),
            ),
            save(&shared),
        ]);
        Ok(found)
    }))
}

fn entry_state(draft: &Shared, id: NodeId) -> Response {
    let draft = draft.model.borrow();
    let path = draft.path(id).map_err(message)?;
    Ok(Outcome::View(Page::Text {
        title: display(&title(&path)),
        text: escape_literal(&layer_values(draft.snapshot(), &path)),
    }))
}

fn edit_entry(draft: &Shared, id: NodeId) -> Response {
    let node = draft.model.borrow().entry(id).map_err(message)?.node();
    node_form(draft, Local::new(Place::At(id), node))
}

fn remove_entry(draft: &Shared, id: NodeId) -> Response {
    let name = draft.model.borrow().entry(id).map_err(message)?.node().name;
    let draft = draft.clone();
    show(confirm(
        &format!("Remove {name} from this draft?"),
        move |_| change_entry(&draft, id, |draft, _| draft.remove(id).map_err(message)),
    ))
}

fn disable_hook(draft: &Shared, id: NodeId) -> Response {
    change_entry(draft, id, |draft, _| {
        let hook = draft.entry(id).map_err(message)?;
        let children: Vec<_> = hook.children().iter().map(|child| child.id()).collect();
        let properties = hook.node().properties;
        draft
            .replace_fields(id, vec![json!("")], properties)
            .map_err(message)?;
        for child in children {
            draft.remove(child).map_err(message)?;
        }
        Ok(())
    })
}

fn move_entry(draft: &Shared, id: NodeId, by: isize) -> Response {
    change_entry(draft, id, |draft, parent| {
        let siblings = draft.entry(parent).map_err(message)?.children();
        let target = siblings
            .iter()
            .position(|sibling| sibling.id() == id)
            .and_then(|index| index.checked_add_signed(by))
            .filter(|index| *index < siblings.len());
        match target {
            Some(index) => draft.move_child(parent, id, index).map_err(message),
            None => Ok(()),
        }
    })
}

/// Where a node form puts its result.
#[derive(Clone, Copy)]
enum Place {
    At(NodeId),
    Below(NodeId),
}

#[derive(Clone)]
enum Slot {
    Name,
    Argument(usize),
    Property(String),
}

/// The values on one node page. Leaving the page drops them.
#[derive(Clone)]
struct Local {
    place: Rc<Cell<Place>>,
    keeps: Rc<Cell<usize>>,
    added: ArgumentSlots,
    removed_from: Option<usize>,
    node: Node,
    /// The values when the page opened or was last kept. Where `node` differs, this page
    /// changed them. Where the draft differs, another page did.
    opened: Node,
}

impl Local {
    fn new(place: Place, node: Node) -> Self {
        Self {
            place: Rc::new(Cell::new(place)),
            keeps: Rc::default(),
            added: BTreeMap::new(),
            removed_from: None,
            opened: node.clone(),
            node,
        }
    }

    /// Take over what other pages have kept in the draft, and leave this page's own edits.
    fn refresh(&mut self, draft: &Draft) -> Result<(), Error> {
        let Place::At(id) = self.place.get() else {
            return Ok(());
        };
        let now = draft.entry(id).map_err(message)?.node();
        self.node = self.merged(&now)?;
        self.opened = now;
        Ok(())
    }

    fn merged(&self, now: &Node) -> Result<Node, Error> {
        let (opened, node) = (&self.opened, &self.node);
        let mut merged = now.clone();
        merged.name = merge(&opened.name, &node.name, &now.name)?;
        merged.arguments = merge_arguments(&opened.arguments, &node.arguments, &now.arguments)?;
        for name in opened.properties.keys().chain(node.properties.keys()) {
            let [opened, node, now] = [opened, node, now].map(|node| node.properties.get(name));
            match merge(&opened, &node, &now)? {
                Some(value) => merged.properties.insert(name.clone(), value.clone()),
                None => merged.properties.remove(name),
            };
        }
        Ok(merged)
    }
}

/// The page's value if only the page changed it, otherwise the draft's.
fn merge<T: Clone + PartialEq>(opened: &T, page: &T, now: &T) -> Result<T, Error> {
    if page == opened || page == now {
        return Ok(now.clone());
    }
    if now == opened {
        return Ok(page.clone());
    }
    Err(message(
        "Another page changed the same values. Go back and open the fields of this entry again.",
    ))
}

/// Arguments have no names, so two pages can only combine edits that keep their positions.
fn merge_arguments(
    opened: &Vec<Value>,
    page: &Vec<Value>,
    now: &Vec<Value>,
) -> Result<Vec<Value>, Error> {
    let whole = merge(opened, page, now);
    let length = opened.len();
    if whole.is_ok() || page.len() < length || now.len() < length {
        return whole;
    }
    // Back can restore a form whose additions are already part of the kept arguments.
    if page.len() > length && now.len() > length {
        return whole;
    }
    let shared = (0..length).map(|i| merge(&opened[i], &page[i], &now[i]));
    let added = now[length..].iter().chain(&page[length..]).cloned();
    shared.chain(added.map(Ok)).collect()
}

type NodePage = Rc<RefCell<Local>>;

/// Edit one entry's own values.
fn node_form(draft: &Shared, mut local: Local) -> Response {
    let path = {
        let draft = draft.model.borrow();
        local.refresh(&draft)?;
        match local.place.get() {
            Place::At(id) => draft.path(id).map_err(message)?,
            Place::Below(parent) => {
                let mut path = draft.path(parent).map_err(message)?;
                path.push(key(&local.node));
                path
            },
        }
    };
    let help = section_help(&path[0]);
    let fields = node_fields(&local.node)?;
    let page = Rc::new(RefCell::new(local));
    if fields.len() > FORM_FIELDS {
        return Ok(field_list(draft, page, &title(&path), help));
    }
    let slots: Rc<Vec<_>> = Rc::new(fields.iter().map(|(slot, ..)| slot.clone()).collect());
    let fields = fields.into_iter().map(|(.., field)| field).collect();
    // Each action starts from what the user typed so far.
    let typed = {
        let page = page.clone();
        move |request: Request| {
            let values = request.values.unwrap_or_default();
            assign(&page.borrow().node, &*slots, &values)
        }
    };
    let (shared, kept, submitted) = (draft.clone(), page.clone(), typed.clone());
    let mut form = form(&title(&path), fields, move |_, request| {
        let node = submitted(request)?;
        keep(&shared, node, &kept)
    });
    form.description = help.into();
    form.submit_label = "Keep in draft".into();
    let with_typed = |id, label, run: fn(&Shared, Local) -> Response| {
        let (draft, page, typed) = (draft.clone(), page.clone(), typed.clone());
        action(id, label, move |_, request| {
            let node = typed(request)?;
            let mut local = Local {
                node,
                ..page.borrow().clone()
            };
            local.refresh(&draft.model.borrow())?;
            run(&draft, local)
        })
    };
    form.actions = vec![
        with_typed("add-argument", "Add argument…", add_argument),
        with_typed("add-property", "Add property…", add_property),
        with_typed(
            "remove-value",
            "Remove argument or property…",
            |draft, local| Ok(remove_value(draft, local)),
        ),
    ];
    show(form)
}

/// Edit an entry with many values one at a time. The field pages share the list's values, so
/// each one adds to what the others kept.
fn field_list(draft: &Shared, page: NodePage, title: &str, help: &'static str) -> Outcome {
    let draft = draft.clone();
    list(title, help, move |_, _| {
        page.borrow_mut().refresh(&draft.model.borrow())?;
        let fields = node_fields(&page.borrow().node)?;
        let entries = fields.into_iter().map(|(slot, label, field)| {
            let id = field.id().to_owned();
            let (draft, page, name) = (draft.clone(), page.clone(), label.clone());
            entry(&id, &label, move |_, _| {
                let (draft, page, slot) = (draft.clone(), page.clone(), slot.clone());
                let mut form = form(&name, vec![field.clone()], move |_, request| {
                    let values = request.values.unwrap_or_default();
                    let node = assign(&page.borrow().node, [&slot], &values)?;
                    keep(&draft, node, &page)
                });
                form.description = help.into();
                show(form)
            })
        });
        Ok(entries.collect())
    })
}

fn node_fields(node: &Node) -> Result<Vec<(Slot, String, Field)>, Error> {
    let name = Input {
        initial_value: node.name.clone(),
        ..Default::default()
    };
    let name = palette::text("name", "Name", name).map_err(Error::Message)?;
    let mut fields = vec![(Slot::Name, "Name".to_owned(), name)];
    let kind = match node.name.as_str() {
        "bind" => "key",
        "cwd" => "directory",
        _ => "",
    };
    let arguments = node.arguments.iter().enumerate().map(|(index, value)| {
        let label = if node.name == "bind" {
            "Key chord".into()
        } else {
            format!("Value {}", index + 1)
        };
        (Slot::Argument(index), label, value, kind)
    });
    let properties = node
        .properties
        .iter()
        .map(|(name, value)| (Slot::Property(name.clone()), name.clone(), value, ""));
    for (slot, label, value, kind) in arguments.chain(properties) {
        // A value that no field can show keeps its place in the entry.
        if scalar(value) {
            let field = value_field(&slot_id(&slot), &label, value, kind, &[], (None, None))?;
            fields.push((slot, label, field));
        }
    }
    Ok(fields)
}

fn slot_id(slot: &Slot) -> String {
    match slot {
        Slot::Name => "name".into(),
        Slot::Argument(index) => format!("arg:{index}"),
        Slot::Property(name) => format!("prop:{}", escape_controls(name)),
    }
}

/// The host rejects IDs with controls.
fn escape_controls(text: &str) -> String {
    let mut escaped = String::new();
    for c in text.chars() {
        if c.is_control() {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}

fn assign<'a>(
    node: &Node,
    slots: impl IntoIterator<Item = &'a Slot>,
    values: &Values,
) -> Result<Node, Error> {
    let mut node = node.clone();
    for slot in slots {
        let Some(text) = values.get(&slot_id(slot)) else {
            continue;
        };
        let value = match slot {
            Slot::Name if text.trim().is_empty() => return Err(message("Name is required")),
            Slot::Name => {
                node.name.clone_from(text);
                continue;
            },
            Slot::Argument(index) => node.arguments.get_mut(*index),
            Slot::Property(name) => node.properties.get_mut(name),
        };
        if let Some(value) = value {
            *value = parse_value(text, value)?;
        }
    }
    Ok(node)
}

enum Change {
    Fields {
        id: NodeId,
        current: Node,
        node: Node,
    },
    Entry(PendingChange),
}

/// Put a page's values into the draft, after asking about what they replace there.
/// [`submit`] names the values they replace in other layers.
fn keep(draft: &Shared, typed: Node, page: &NodePage) -> Response {
    let mut local = Local {
        node: typed.clone(),
        ..page.borrow().clone()
    };
    local.refresh(&draft.model.borrow())?;
    let (place, node) = (local.place.get(), local.node);
    let chord = is_chord_node(&node.name) && {
        let draft = draft.model.borrow();
        let parent = match place {
            Place::Below(parent) => parent,
            Place::At(id) => draft.parent(id).map_err(message)?,
        };
        holds_bindings(&draft.path(parent).map_err(message)?)
    };
    let binding = chord && node.name == "bind";
    let label = if chord {
        chords(&node)
    } else {
        node.name.clone()
    };
    let (change, existing) = {
        let draft = draft.model.borrow();
        let mut existing = vec![];
        let change = match place {
            Place::Below(parent) => {
                let end = draft.entry(parent).map_err(message)?.children().len();
                Change::Entry(draft.stage_insert(parent, end, node).map_err(message)?)
            },
            Place::At(id) => {
                let current = draft.entry(id).map_err(message)?.node();
                if binding {
                    existing.push(current.clone());
                }
                if key(&current) == key(&node) {
                    Change::Fields { id, current, node }
                } else {
                    Change::Entry(draft.stage_replace(id, node).map_err(message)?)
                }
            },
        };
        if let Change::Entry(change) = &change {
            existing.extend(change.collisions().iter().map(|(_, node)| node.clone()));
        }
        (change, existing)
    };
    let (draft, page) = (draft.clone(), page.clone());
    let finish = move || {
        let id = apply(&mut draft.model.borrow_mut(), &change)?;
        let mut page = page.borrow_mut();
        let mut arguments = draft.arguments.borrow_mut();
        let slots = arguments.entry(id).or_default();
        let removed = page.removed_from.take();
        if matches!(place, Place::Below(_)) {
            slots.clear();
        } else if let Some(index) = removed {
            slots.retain(|&i, _| i < index);
        }
        slots.append(&mut page.added);
        page.keeps.set(page.keeps.get() + 1);
        // Back can restore this form after an insert. Further edits belong to that entry.
        page.place.set(Place::At(id));
        page.node = typed.clone();
        page.opened = typed.clone();
        // The draft can spell a chord in another way than the user typed it.
        let kept = draft.model.borrow().entry(id).map_err(message)?.node();
        if chord && kept.arguments.len() == typed.arguments.len() {
            page.opened.arguments = kept.arguments;
        }
        match place {
            Place::At(id) => entry_menu(&draft, id),
            Place::Below(parent) => entries(&draft, parent),
        }
    };
    if !binding && existing.is_empty() {
        return finish();
    }
    let values: Vec<_> = existing
        .iter()
        .map(|node| value(node, chord))
        .filter(|value| !value.is_empty())
        .collect();
    let values = if values.is_empty() {
        "none".into()
    } else {
        values.join(", ")
    };
    let question = if chord {
        format!("Replace binding {label}? Existing actions: {values}")
    } else {
        format!("Replace {label}? Existing entry: {values}")
    };
    if single_line(&question).chars().count() > DETAIL_CHARS {
        return Err(message(
            "The replacement details are too long to show. The draft is unchanged.",
        ));
    }
    show(confirm(&question, move |_| finish()))
}

/// Returns the ID of the changed or added entry.
fn apply(draft: &mut Draft, change: &Change) -> Result<NodeId, Error> {
    match change {
        Change::Fields { id, current, node } => {
            if draft.entry(*id).map_err(message)?.node() != *current {
                return Err(message(
                    "The entry changed. Go back and review the replacement again.",
                ));
            }
            let (arguments, properties) = (node.arguments.clone(), node.properties.clone());
            let changed = draft.replace_fields(*id, arguments, properties);
            changed.map(|()| *id)
        },
        Change::Entry(change) => draft.apply(change.clone(), true),
    }
    .map_err(message)
}

fn add_argument(draft: &Shared, local: Local) -> Response {
    let draft = draft.clone();
    let opened = local.keeps.get();
    let slot = Rc::new(());
    show(new_value("Argument", move |_, value| {
        let mut local = local.clone();
        // Back to this Argument after Keep corrects its slot. A fresh Add opens a new one.
        if let Place::At(id) = local.place.get()
            && local.keeps.get() != opened
        {
            let index = local.node.arguments.len();
            let slots = draft.arguments.borrow();
            let current = slots.get(&id).and_then(|slots| slots.get(&index));
            if !current.is_some_and(|current| Rc::ptr_eq(current, &slot)) {
                return Err(message(
                    "The arguments changed. Go back and open the fields of this entry again.",
                ));
            }
            let kept = draft.model.borrow().entry(id).map_err(message)?.node();
            local.opened = kept.clone();
            local.node = kept;
            local.added.clear();
            local.removed_from = None;
            let argument = local
                .node
                .arguments
                .get_mut(index)
                .ok_or_else(|| message("The argument is no longer in this entry"))?;
            *argument = value;
        } else {
            local.added.insert(local.node.arguments.len(), slot.clone());
            local.node.arguments.push(value);
        }
        node_form(&draft, local)
    })?)
}

fn add_property(draft: &Shared, local: Local) -> Response {
    let known = draft
        .model
        .borrow()
        .snapshot()
        .action_properties
        .get(&local.node.name)
        .cloned();
    let draft = draft.clone();
    let Some(known) = known else {
        return show(new_value("Property", move |name, value| {
            if name.is_empty() {
                return Err(message("A property needs a name"));
            }
            let mut local = local.clone();
            local.node.properties.insert(name, value);
            node_form(&draft, local)
        })?);
    };
    Ok(list("Action properties", "", move |_, _| {
        Ok(known
            .iter()
            .map(|(name, initial)| {
                let initial = match initial {
                    ActionPropertyValue::String(value) => json!(value),
                    ActionPropertyValue::Number(value) => json!(value),
                    ActionPropertyValue::Bool(value) => json!(value),
                };
                let (draft, local, property) = (draft.clone(), local.clone(), name.clone());
                entry(name, name, move |_, _| {
                    let current = local.node.properties.get(&property).unwrap_or(&initial);
                    let field = value_field("value", &property, current, "", &[], (None, None))?;
                    let title = format!("{}: {property}", local.node.name);
                    let (draft, local) = (draft.clone(), local.clone());
                    let (property, initial) = (property.clone(), initial.clone());
                    show(form(&title, vec![field], move |_, request| {
                        let values = request.values.unwrap_or_default();
                        let text = values.get("value").map_or("", String::as_str);
                        let mut local = local.clone();
                        let value = parse_value(text, &initial)?;
                        local.node.properties.insert(property.clone(), value);
                        node_form(&draft, local)
                    }))
                })
            })
            .collect())
    }))
}

fn remove_value(draft: &Shared, local: Local) -> Outcome {
    let draft = draft.clone();
    list("Remove value", "", move |_, _| {
        let remove = |slot: Slot, label: &str| {
            let (draft, local, id) = (draft.clone(), local.clone(), slot_id(&slot));
            entry(&id, label, move |_, _| {
                let mut local = local.clone();
                match &slot {
                    Slot::Argument(index) => {
                        local.node.arguments.remove(*index);
                        local.added.retain(|&i, _| i < *index);
                        local.removed_from =
                            Some(local.removed_from.map_or(*index, |i| i.min(*index)));
                    },
                    Slot::Property(name) => drop(local.node.properties.remove(name)),
                    Slot::Name => {},
                }
                node_form(&draft, local)
            })
        };
        let arguments = (0..local.node.arguments.len())
            .map(|index| remove(Slot::Argument(index), &format!("Argument {}", index + 1)));
        let properties = local.node.properties.keys();
        let properties = properties.map(|name| remove(Slot::Property(name.clone()), name));
        Ok(arguments.chain(properties).collect())
    })
}

fn new_value(
    title: &str,
    done: impl Fn(String, Value) -> Response + 'static,
) -> Result<Form, Error> {
    let name = Input {
        initial_value: "value".into(),
        ..Default::default()
    };
    let value = Input {
        help: Some("Shift+Enter inserts a newline. Boolean values are true or false.".into()),
        ..Default::default()
    };
    let kinds = ["Text", "Number", "Boolean"].map(String::from).into();
    let fields = [
        palette::text("name", "Name", name),
        choice("type", "Type", kinds, None),
        palette::multiline("value", "Value", value),
    ];
    let fields = fields
        .into_iter()
        .collect::<Result<_, _>>()
        .map_err(Error::Message)?;
    Ok(form(title, fields, move |_, request| {
        let mut values = request.values.unwrap_or_default();
        let text = values.remove("value").unwrap_or_default();
        let value = match values.get("type").map(String::as_str) {
            Some("Boolean") => match text.as_str() {
                "true" => json!(true),
                "false" => json!(false),
                _ => return Err(message("Enter true or false")),
            },
            Some("Number") => parse_value(&text, &json!(0))?,
            _ => json!(text),
        };
        done(values.remove("name").unwrap_or_default(), value)
    }))
}

/// What each layer holds at this path.
fn layer_values(snapshot: &ConfigurationSnapshot, path: &[String]) -> String {
    let arguments = |nodes: &[Node]| {
        let found: Vec<_> = nodes
            .iter()
            .flat_map(|node| entries_at(Some(node), path))
            .collect();
        match &found[..] {
            [] => json!("unset").to_string(),
            [node] => json!(node.arguments).to_string(),
            _ => found
                .iter()
                .enumerate()
                .map(|(i, node)| format!("{}. {}", i + 1, json!(node.arguments)))
                .collect::<Vec<_>>()
                .join("; "),
        }
    };
    let mut lines = vec![format!("Saved: {}", arguments(&snapshot.saved))];
    let clients = snapshot.clients.iter();
    lines.extend(clients.map(|(id, nodes)| format!("Client {id}: {}", arguments(nodes))));
    let mut overrides = snapshot.overrides.iter();
    let overridden = overrides
        .any(|patch| patch.path.starts_with(path) || path.starts_with(patch.path.as_slice()));
    let overridden = if overridden { "Yes" } else { "No" };
    lines.push(format!("Session override: {overridden}"));
    let text = lines
        .iter()
        .map(|line| clip_marked(&single_line(line), DETAIL_CHARS / 4));
    clip_marked(&text.collect::<Vec<_>>().join("\n"), DETAIL_CHARS)
}

fn scalar(value: &Value) -> bool {
    value.is_string() || value.is_boolean() || value.is_number()
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn chords(node: &Node) -> String {
    let chords: Vec<_> = node.arguments.iter().map(scalar_text).collect();
    chords.join(" ")
}

/// An entry's values without its name. A binding's value is its actions.
fn value(node: &Node, in_mode: bool) -> String {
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
    if in_mode && is_chord_node(&node.name) {
        return nested(", ");
    }
    let quoted = |value: &Value| match value {
        Value::String(text) if !text.is_empty() && !text.contains(char::is_whitespace) => {
            text.clone()
        },
        other => other.to_string(),
    };
    let mut parts: Vec<_> = node.arguments.iter().map(quoted).collect();
    let properties = node.properties.iter();
    parts.extend(properties.map(|(name, value)| format!("{name}={}", quoted(value))));
    if !node.children.is_empty() {
        parts.push(format!("{{ {} }}", nested("; ")));
    }
    parts.join(" ")
}

/// A section's own values and the order of its entries.
fn section_value(node: &Node) -> String {
    let own = value(
        &Node {
            children: vec![],
            ..node.clone()
        },
        false,
    );
    let names: Vec<_> = node
        .children
        .iter()
        .map(|child| child.name.as_str())
        .collect();
    format!("{own} order {}", names.join(", "))
        .trim()
        .to_owned()
}

/// A path as text. A chord stands for its binding.
fn title(path: &[String]) -> String {
    let parts: Vec<_> = path
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if index == 1
                && path[0] == "plugins"
                && matches!(part.as_str(), "bind:[]" | "unbind:[]")
            {
                return part.trim_end_matches(":[]").to_owned();
            }
            let chords = part.strip_prefix("bind:").and_then(|chords| {
                let chords: Vec<String> = serde_json::from_str(chords).ok()?;
                (!chords.is_empty()).then(|| chords.join(" "))
            });
            chords.unwrap_or_else(|| part.clone())
        })
        .collect();
    parts.join(" / ")
}

fn section_help(name: &str) -> &'static str {
    match name {
        "keybinds" => "Assign keyboard shortcuts to actions in each input mode.",
        "env" => {
            "Set environment variables for panes. Changes take effect when the next session starts."
        },
        "plugins" => "Define plugin aliases and their default configuration.",
        "load_plugins" => "Choose plugins to load in the background when a session starts.",
        "overlay_tab_plugins" => "Choose and order the plugin tabs in the shared overlay.",
        "plugin_text_sizes" => {
            "Set the default text size of a plugin's tiled and floating panes in native windows: compact, normal or 50% to 300%."
        },
        "hooks" => "Run commands when session events occur, such as a pane opening or closing.",
        "context_menu" => "Choose and order the actions shown in the pane context menu.",
        "ui" => "Customize pane frame corners and whether frames show the session name.",
        _ => "",
    }
}

fn clip(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

fn clip_marked(text: &str, chars: usize) -> String {
    let shown = clip(text, chars);
    if shown.len() == text.len() {
        return shown.into();
    }
    format!("{shown}…")
}

/// One escaped line. The host rejects blank labels.
fn display(text: &str) -> String {
    let line = single_line(text);
    let shown = clip(&line, LABEL_CHARS);
    if shown.trim().is_empty() {
        return "(blank)".into();
    }
    escape_literal(shown)
}

fn message(text: impl Display) -> Error {
    Error::Message(text.to_string())
}

#[cfg(test)]
#[path = "unit/configuration_palette.rs"]
mod tests;
