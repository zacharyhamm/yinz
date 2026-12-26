//! Writes a draft from the buttons of a form: what to ask first, what to do if the
//! configuration changed meanwhile, and what to say afterwards.

use super::{
    action, confirm, form,
    format::{clip_marked, describe_values, layer_name, notice, title, DETAIL_CHARS},
    inspect, message, send,
    setting::{default_text, shown},
    show, text,
};
use crate::{
    configuration_drafts::{
        add_patch, entries_at, ChangeKind, Commit, Draft, Layer, Newer, Pending, Replacement,
    },
    session_palette::single_line,
};
use std::rc::Rc;
use yinz_plugin_sdk::{
    palette::{escape_literal, Field, Form, Outcome, Request, Response, Values},
    types::configuration::{
        timing, ConfigurationSetting, ConfigurationSnapshot, Destination, Edit, Node, Patch,
        MISSING_PLUGIN,
    },
    Error, Host,
};

pub(super) const SESSION: &str = "Apply to this session";
pub(super) const PERMANENT: &str = "Save permanently";
pub(super) const NO_CHANGE: &str = "No change";

/// The name of the plugin that shows these pages.
const THIS_PLUGIN: &str = "configuration-palette";
/// How often another writer can get in between before this gives up.
const ATTEMPTS: usize = 4;
/// A question names both values if each has at most this many characters.
const QUESTION_CHARS: usize = 40;

/// Names what a write changed, such as `Pane frames: Disabled`.
pub(super) type Changed = Rc<dyn Fn(&ConfigurationSnapshot) -> String>;
/// What else to say about the result, if there is anything.
pub(super) type More = Rc<dyn Fn(&ConfigurationSnapshot) -> Option<String>>;
/// What else to do once the change is written, with what the host then holds.
pub(super) type Done = Rc<dyn Fn(&Write, &ConfigurationSnapshot)>;
/// Patches for other entries that the change needs, from the configuration that it applies to.
pub(super) type Also =
    Rc<dyn Fn(&mut Host<'_>, &ConfigurationSnapshot) -> Result<Vec<Patch>, Error>>;
/// The change that a button makes with the form's values, or `None` without one.
pub(super) type Prepare =
    Rc<dyn Fn(&mut Host<'_>, &Values, Destination) -> Result<Option<Write>, Error>>;

/// One change on its way to the host.
#[derive(Clone)]
pub(super) struct Write {
    pub draft: Draft,
    pub destination: Destination,
    /// The list to go back to.
    pub to: u64,
    pub changed: Changed,
    /// Follows [`Self::changed`]: `this session`, `saved`.
    pub place: &'static str,
    pub more: More,
    pub also: Also,
    /// What to ask before anything else.
    pub first: Vec<Question>,
    /// Entries that the page named. Saving them replaces their saved values without a question.
    pub named: Vec<Vec<String>>,
    /// Runs when the host holds the draft, with what it then holds.
    pub done: Done,
    approved: Vec<Question>,
}

#[derive(Clone, PartialEq)]
pub(super) struct Question {
    title: String,
    description: String,
}

/// A form with a button for each place that can take the change.
pub(super) fn write_form(
    title: &str,
    fields: Vec<Field>,
    permanent_only: bool,
    to: u64,
    prepare: Prepare,
) -> Form {
    destination_form(
        title,
        fields,
        permanent_only,
        move |host, values, destination| match prepare(host, values, destination)? {
            Some(write) => write.run(host, None),
            None => Ok(back(to, NO_CHANGE)),
        },
    )
}

pub(super) fn destination_form(
    title: &str,
    fields: Vec<Field>,
    permanent_only: bool,
    submit: impl Fn(&mut Host<'_>, &Values, Destination) -> Response + 'static,
) -> Form {
    let submit = Rc::new(submit);
    let button = |destination: Destination| {
        let submit = submit.clone();
        move |host: &mut Host<'_>, request: Request| {
            let values = request.values.unwrap_or_default();
            submit(host, &values, destination.clone())
        }
    };
    let save = button(Destination::Permanent);
    if permanent_only {
        let mut form = form(title, fields, save);
        form.submit_label = PERMANENT.into();
        return form;
    }
    let mut form = form(title, fields, button(Destination::Session));
    form.submit_label = SESSION.into();
    form.actions = vec![action("save", PERMANENT, save)];
    form
}

/// Go back to the list at `to`, which reads the configuration again.
pub(super) fn back(to: u64, text: &str) -> Outcome {
    Outcome::Return {
        to,
        notification: Some(notice(text)),
        view: None,
    }
}

impl Write {
    pub fn new(draft: Draft, destination: Destination, to: u64, changed: Changed) -> Self {
        let place = match destination {
            Destination::Session => "this session",
            Destination::Permanent => "saved",
        };
        Self {
            draft,
            destination,
            to,
            changed,
            place,
            more: Rc::new(|_| None),
            also: Rc::new(|_, _| Ok(vec![])),
            first: vec![],
            named: vec![],
            done: Rc::new(|_, _| {}),
            approved: vec![],
        }
    }

    /// Write the draft, or `commit` if the user has approved it.
    pub fn run(mut self, host: &mut Host<'_>, mut commit: Option<Commit>) -> Response {
        for _ in 0..ATTEMPTS {
            let error = match self.attempt(host, commit.take()) {
                Ok(outcome) => return Ok(outcome),
                Err(error) => error,
            };
            // Nothing was written. Apply the user's change to a newer configuration, if there
            // is one. The draft stays the first one, so that a question can name what changed.
            let Ok(fresh) = inspect(host) else {
                return Err(error);
            };
            if fresh.revision == self.draft.snapshot().revision {
                return Err(error);
            }
            self.draft = self.draft.rebase(fresh).map_err(message)?;
        }
        Err(message(
            "The configuration keeps changing. Nothing was written. Try again.",
        ))
    }

    fn attempt(&self, host: &mut Host<'_>, approved: Option<Commit>) -> Response {
        let open = |question: &Question| !self.approved.contains(question);
        if let Some(question) = self.first.iter().find(|question| open(question)) {
            return show(self.ask(question.clone(), None));
        }
        let commit = match approved {
            Some(commit) => commit,
            None => {
                let commit = prepare_commit(host, &self.draft, self.destination.clone())?;
                if let Some(question) = self.question(&commit)?.filter(open) {
                    return show(self.ask(question, Some(commit)));
                }
                commit
            },
        };
        let overridden = commit.overridden().to_vec();
        let mut edit = commit.into_edit();
        for patch in (self.also)(host, self.draft.snapshot())? {
            add_patch(&mut edit, patch);
        }
        if edit.patches.is_empty() && edit.reset.is_empty() {
            (self.done)(self, self.draft.snapshot());
            return Ok(back(self.to, NO_CHANGE));
        }
        if let Some(question) = warning(host, &self.draft, &edit)?.filter(open) {
            return show(self.ask(question, None));
        }
        let written = send(host, edit)?;
        (self.done)(self, &written);
        Ok(back(self.to, &self.report(&written, &overridden)))
    }

    /// `Port: 8080 (saved). Applies when the next session starts.`
    fn report(&self, written: &ConfigurationSnapshot, overridden: &[Vec<String>]) -> String {
        let mut report = vec![format!("{} ({})", (self.changed)(written), self.place)];
        report.extend((self.more)(written));
        let missing = written.notice.contains(MISSING_PLUGIN);
        report.extend(missing.then(|| MISSING_PLUGIN.to_owned()));
        if !overridden.is_empty() {
            let paths: Vec<_> = overridden.iter().map(|path| title(path)).collect();
            let paths = clip_marked(&paths.join(", "), 200);
            report.push(format!("Another configuration file still decides {paths}"));
        }
        // Open windows change with this save, so there is nothing to wait for.
        let later = self.draft.timing().filter(|it| *it != timing::OPEN_WINDOWS);
        report.extend(later.and_then(text::applies));
        let end = if report.len() > 1 { "." } else { "" };
        report.join(". ") + end
    }

    fn ask(&self, question: Question, commit: Option<Commit>) -> Form {
        let mut write = self.clone();
        write.approved.push(question.clone());
        question.form(move |host| write.clone().run(host, commit.clone()))
    }

    /// What to ask before the write, if it replaces values that the user did not see.
    fn question(&self, commit: &Commit) -> Result<Option<Question>, Error> {
        let mut newer = self.draft.newer(&self.destination).map_err(message)?;
        // A draft of the saved configuration belongs to no client.
        newer.retain(|newer| !matches!(&newer.layer, Layer::Client(id) if id.is_empty()));
        let asked = |layer: &Layer, path: &[String]| {
            newer
                .iter()
                .any(|newer| newer.layer == *layer && newer.path == path)
        };
        let changes = self.draft.change_list();
        let resets = changes
            .iter()
            .any(|change| change.kind == ChangeKind::Reset);
        // The button that forgets a saved setting already says that this value goes.
        let forgets = resets && self.draft.setting().is_some();
        let replaces = commit.replaces().iter();
        let replaces = replaces.filter(|value| {
            let named = || self.named.iter().any(|path| value.path.starts_with(path));
            let known = value.layer == Layer::Saved && (forgets || named());
            let asked = asked(&value.layer, &value.path);
            match &value.effective {
                // The line about the newer value has the user's own one as well.
                Some(after) => !asked || *after != self.mine(&value.path),
                None => !known && !asked,
            }
        });
        let mut lines: Vec<_> = match self.draft.setting() {
            Some(setting) => replaces
                .map(|value| layer_line(setting, &value.layer, &value.current))
                .collect(),
            None => replaces.map(replaced_value).collect(),
        };
        let Some(first) = newer.first() else {
            return if lines.is_empty() {
                Ok(None)
            } else {
                Question::new("This change also replaces these values. Continue?", lines)
            };
        };
        let Some(setting) = self.draft.setting() else {
            let mine = newer.iter().map(|value| self.newer_line(value));
            lines.splice(0..0, mine);
            return Question::new(
                "Someone else changed these values. Replace them with yours?",
                lines,
            );
        };
        let value = |nodes: &[Node]| setting_value(setting, nodes);
        // The session comes first. The saved value needs a line only if it is another one.
        for other in &newer[1..] {
            if other.now != first.now {
                lines.insert(0, layer_line(setting, &other.layer, &other.now));
            }
        }
        let mine = self.draft.root().filter(|_| self.draft.sets_value());
        let mine = mine.map(|root| root.node());
        let values = [value(&first.now), value(mine.as_slice())];
        let [now, mine] = &values;
        let short = |value: &String| value.chars().count() <= QUESTION_CHARS;
        if !values.iter().all(short) {
            lines.splice(0..0, [format!("Now: {now}"), format!("Yours: {mine}")]);
            let title = format!(
                "{} changed meanwhile. Replace the new value?",
                setting.label
            );
            return Question::new(&title, lines);
        }
        let title = if resets {
            format!(
                "{} changed to {now} meanwhile. Drop this value?",
                setting.label
            )
        } else {
            format!(
                "{} changed to {now} meanwhile. Change it to {mine}?",
                setting.label
            )
        };
        Question::new(&title, lines)
    }

    /// What the draft has at this path.
    fn mine(&self, path: &[String]) -> Vec<Node> {
        let mine = self.draft.root().map(|root| root.node());
        let mine = entries_at(mine.as_ref(), path).into_iter();
        mine.cloned().collect()
    }

    /// `plugins / a, client 1: location=theirs (yours: location=mine)`
    fn newer_line(&self, newer: &Newer) -> String {
        let mine = self.mine(&newer.path);
        let [now, mine] =
            [&newer.now, &mine].map(|nodes| describe_values(nodes, &newer.path, false));
        format!(
            "{}, {}: {now} (yours: {mine})",
            title(&newer.path),
            layer_name(&newer.layer)
        )
    }
}

impl Question {
    pub fn new(title: &str, lines: Vec<String>) -> Result<Option<Self>, Error> {
        let lines: Vec<_> = lines.iter().map(|line| single_line(line)).collect();
        let description = lines.join("\n");
        if description.len() > DETAIL_CHARS {
            return Err(message(
                "Too many replacement details to show. Nothing was written. Apply smaller changes.",
            ));
        }
        Ok(Some(Self {
            title: title.into(),
            description,
        }))
    }

    pub fn form(&self, run: impl Fn(&mut Host<'_>) -> Response + 'static) -> Form {
        let mut form = confirm(&self.title, run);
        form.description = escape_literal(&self.description);
        form
    }
}

/// The palette shows these pages, so ask before a change that makes them hard to reach.
fn warning(host: &mut Host<'_>, draft: &Draft, edit: &Edit) -> Result<Option<Question>, Error> {
    let section = draft.name();
    let Some((title, reaches)) = reach(section).filter(|_| draft.setting().is_none()) else {
        return Ok(None);
    };
    let before = draft.snapshot();
    let find = |nodes: &[Node]| {
        let mut nodes = nodes.iter();
        nodes.find(|node| node.name == section).is_some_and(reaches)
    };
    let saves = edit.destination == Destination::Permanent;
    let (saved, clients) = (saves && find(&before.saved), before.clients.iter());
    let clients: Vec<_> = clients.filter(|(_, nodes)| find(nodes)).collect();
    if !saved && clients.is_empty() {
        return Ok(None);
    }
    let preview = Edit {
        preview: true,
        ..edit.clone()
    };
    let after = send(host, preview)?;
    let kept = |id: &String| after.clients.get(id).is_none_or(|nodes| find(nodes));
    if (!saved || find(&after.saved)) && clients.iter().all(|(id, _)| kept(id)) {
        return Ok(None);
    }
    let lines = vec!["You can still change it back in the configuration file.".into()];
    Question::new(title, lines)
}

type Reaches = fn(&Node) -> bool;

/// The question to ask when a section stops leading to these pages, and how to tell.
fn reach(section: &str) -> Option<(&'static str, Reaches)> {
    let names_plugin = |node: &Node| {
        let mut entries = node.children.iter();
        entries.any(|entry| entry.name.trim_start_matches("yinz:") == THIS_PLUGIN)
    };
    Some(match section {
        "keybinds" => (
            "No key in Normal mode will open the command palette. Continue?",
            |node| {
                let mut modes = node.children.iter();
                let normal = modes.find(|mode| mode.name == "normal");
                let bindings = normal.into_iter().flat_map(|mode| &mode.children);
                bindings
                    .flat_map(|binding| &binding.children)
                    .any(|action| action.name == "ToggleCommandPalette")
            },
        ),
        "load_plugins" => (
            "These configuration pages stop working without this plugin. Continue?",
            names_plugin,
        ),
        "plugins" => (
            "These configuration pages stop working without this plugin. Continue?",
            |node| {
                let mut entries = node.children.iter();
                let alias = entries.find(|entry| entry.name == THIS_PLUGIN);
                let location = alias.and_then(|alias| alias.properties.get("location"));
                location.is_some_and(|location| *location == format!("yinz:{THIS_PLUGIN}"))
            },
        ),
        _ => return None,
    })
}

/// `Client 2: Disabled`
fn layer_line(setting: &ConfigurationSetting, layer: &Layer, nodes: &[Node]) -> String {
    let layer = match layer {
        Layer::Saved => "Saved".into(),
        Layer::Client(id) => format!("Client {id}"),
    };
    format!("{layer}: {}", setting_value(setting, nodes))
}

fn setting_value(setting: &ConfigurationSetting, nodes: &[Node]) -> String {
    match nodes {
        [] => default_text(setting),
        nodes => {
            let values = nodes.iter().map(|node| shown(setting, node));
            values.collect::<Vec<_>>().join("; ")
        },
    }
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

/// `keybinds / normal / Ctrl b, client 2: Detach`
pub(super) fn replaced_value(replacement: &Replacement) -> String {
    let Replacement {
        layer,
        path,
        current,
        effective,
        section,
    } = replacement;
    let mut line = format!(
        "{}, {}: {}",
        title(path),
        layer_name(layer),
        describe_values(current, path, *section)
    );
    if let Some(nodes) = effective {
        let result = match describe_values(nodes, path, *section) {
            result if result.is_empty() => "present".into(),
            result => result,
        };
        let when = if *layer == Layer::Saved {
            "after saving"
        } else {
            "after applying"
        };
        line.push_str(&format!(" ({when}: {result})"));
    }
    line
}
